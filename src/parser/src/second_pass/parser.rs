use crate::entity_handle::entity_handle_index;
use crate::first_pass::parser::Frame;
use crate::first_pass::parser::HEADER_ENDS_AT_BYTE;
use crate::first_pass::parser_settings::FirstPassParser;
use crate::first_pass::prop_controller::PropController;
use crate::first_pass::prop_controller::*;
use crate::first_pass::read_bits::read_varint;
use crate::first_pass::read_bits::Bitreader;
use crate::first_pass::read_bits::DemoParserError;
use crate::first_pass::stringtables::apply_full_packet_string_tables;
use crate::maps::demo_cmd_type_from_int;
use crate::second_pass::collect_data::ProjectileRecord;
use crate::second_pass::entities::Entity;
use crate::second_pass::game_events::GameEvent;
use crate::second_pass::parser_settings::SecondPassParser;
use crate::second_pass::parser_settings::*;
use crate::second_pass::variants::PropColumn;
use crate::second_pass::variants::Variant;
use ahash::AHashMap;
use ahash::AHashSet;
use csgoproto::message_type::NetMessageType::{self, *};
use csgoproto::CDemoFullPacket;
use csgoproto::CDemoPacket;
use csgoproto::CnetMsgTick;
use csgoproto::CsgoUserCmdPb;
use csgoproto::CsvcMsgServerInfo;
use csgoproto::CsvcMsgUserCommands;
use csgoproto::CsvcMsgVoiceData;
use csgoproto::EDemoCommands::*;
use prost::Message;
use snap::raw::decompress_len;
use snap::raw::Decoder as SnapDecoder;

use super::variants::{InputHistory, UserCmdSubtickMove};
use super::usercmd_delta::apply_delta;

const OUTER_BUF_DEFAULT_LEN: usize = 400_000;
const INNER_BUF_DEFAULT_LEN: usize = 8192 * 15;

fn button_state_masks(state1: u64, state2: u64, state3: u64) -> (u64, u64, u64) {
    (state1, state3 | (state1 & state2), state3 | (!state1 & state2))
}

// --- env-gated phase profiling (CS2_PROF=1) ---------------------------------
#[inline]
pub(crate) fn prof_on() -> bool {
    static PROF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PROF.get_or_init(|| std::env::var("CS2_PROF").is_ok())
}
thread_local! {
    static PROF_ENTS_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PROF_COLLECT_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static PROF_PATHS_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static PROF_DECODE_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Debug)]
pub struct SecondPassOutput {
    pub df: AHashMap<u32, PropColumn>,
    pub game_events: Vec<GameEvent>,
    pub skins: Vec<EconItem>,
    pub item_drops: Vec<EconItem>,
    pub chat_messages: Vec<ChatMessageRecord>,
    pub convars: AHashMap<String, String>,
    pub header: Option<AHashMap<String, String>>,
    pub player_md: Vec<PlayerEndMetaData>,
    /// Live player roster from CCSPlayerController entities (final per-player state).
    /// Populated even when CCSUsrMsg_EndOfMatchAllPlayersData is absent (community/casual
    /// demos), where `player_md` ends up empty. Use as a fallback when `player_md` is empty.
    pub roster: Vec<PlayerEndMetaData>,
    pub game_events_counter: AHashSet<String>,
    pub uniq_prop_names: AHashSet<String>,
    pub prop_info: PropController,
    pub projectiles: Vec<ProjectileRecord>,
    pub ptr: usize,
    pub voice_data: Vec<(i32, CsvcMsgVoiceData)>,
    pub df_per_player: AHashMap<u64, AHashMap<u32, PropColumn>>,
    pub entities: Vec<Option<Entity>>,
    pub last_tick: i32,
}
impl<'a> SecondPassParser<'a> {
    pub fn start(&mut self, demo_bytes: &'a [u8]) -> Result<(), DemoParserError> {
        if prof_on() {
            PROF_ENTS_NS.with(|c| c.set(0));
            PROF_COLLECT_NS.with(|c| c.set(0));
            PROF_PATHS_NS.with(|c| c.set(0));
            PROF_DECODE_NS.with(|c| c.set(0));
        }
        let started_at = self.ptr;
        // re-use these to avoid allocation
        let mut buf = vec![0_u8; INNER_BUF_DEFAULT_LEN];
        let mut buf2 = vec![0_u8; OUTER_BUF_DEFAULT_LEN];

        loop {
            // Need at least a few bytes to read frame header (3 varints, minimum 1 byte each)
            if self.ptr + 3 > demo_bytes.len() {
                break;
            }
            let frame = match self.read_frame(demo_bytes) {
                Ok(f) => f,
                Err(DemoParserError::OutOfBytesError) => break,
                Err(e) => return Err(e),
            };
            if frame.demo_cmd == DemAnimationData || frame.demo_cmd == DemSendTables || frame.demo_cmd == DemStringTables {
                self.ptr += frame.size as usize;
                continue;
            }
            let bytes = match self.slice_packet_bytes(demo_bytes, frame.size) {
                Ok(b) => b,
                Err(_) => {
                    self.ptr += frame.size;
                    continue;
                }
            };
            let bytes = self.decompress_if_needed(&mut buf, bytes, &frame)?;
            self.ptr += frame.size;

            let ok = match frame.demo_cmd {
                DemSignonPacket => self.parse_packet(&bytes, &mut buf2),
                DemPacket => self.parse_packet(&bytes, &mut buf2),
                DemStop => break,
                DemUserCmd => Ok(()),
                DemFullPacket => {
                    if self.parse_full_packet_and_break_if_needed(&bytes, &mut buf2, started_at)? {
                        break;
                    }
                    Ok(())
                }
                _ => Ok(()),
            };
            ok?;
        }
        if prof_on() {
            let ents = PROF_ENTS_NS.with(|c| c.get());
            let coll = PROF_COLLECT_NS.with(|c| c.get());
            let paths = PROF_PATHS_NS.with(|c| c.get());
            let dec = PROF_DECODE_NS.with(|c| c.get());
            eprintln!(
                "[prof] parse_packet_ents: {:.3}s | collect_*: {:.3}s",
                ents as f64 / 1e9,
                coll as f64 / 1e9
            );
            eprintln!(
                "[prof]   within ents: parse_paths {:.3}s | decode_entity_update {:.3}s",
                paths as f64 / 1e9,
                dec as f64 / 1e9
            );
        }
        Ok(())
    }
    fn parse_full_packet_and_break_if_needed(&mut self, bytes: &[u8], buf: &mut Vec<u8>, started_at: usize) -> Result<bool, DemoParserError> {
        if let Some(start_end_offset) = self.start_end_offset {
            if self.ptr > start_end_offset.end {
                return Ok(true);
            } else {
                self.parse_full_packet(&bytes, true, buf)?;
                return Ok(false);
            }
        }
        match self.parse_all_packets {
            true => {
                self.parse_full_packet(&bytes, false, buf)?;
            }
            false => {
                if self.fullpackets_parsed == 0 && started_at != HEADER_ENDS_AT_BYTE {
                    self.parse_full_packet(&bytes, true, buf)?;
                    self.fullpackets_parsed += 1;
                } else {
                    return Ok(true);
                }
            }
        }
        return Ok(false);
    }
    fn read_frame(&mut self, demo_bytes: &[u8]) -> Result<Frame, DemoParserError> {
        let frame_starts_at = self.ptr;
        let cmd = read_varint(demo_bytes, &mut self.ptr)?;
        let tick = read_varint(demo_bytes, &mut self.ptr)?;
        let size = read_varint(demo_bytes, &mut self.ptr)?;
        self.tick = tick as i32;

        let msg_type = cmd & !64;
        let is_compressed = (cmd & 64) == 64;
        let demo_cmd = demo_cmd_type_from_int(msg_type as i32)?;

        Ok(Frame {
            size: size as usize,
            frame_starts_at,
            is_compressed,
            demo_cmd,
            tick: self.tick,
        })
    }
    fn slice_packet_bytes(&mut self, demo_bytes: &'a [u8], frame_size: usize) -> Result<&'a [u8], DemoParserError> {
        if self.ptr + frame_size as usize >= demo_bytes.len() {
            return Err(DemoParserError::MalformedMessage);
        }
        Ok(&demo_bytes[self.ptr..self.ptr + frame_size])
    }
    fn decompress_if_needed<'b>(&mut self, buf: &'b mut Vec<u8>, possibly_uncompressed_bytes: &'b [u8], frame: &Frame) -> Result<&'b [u8], DemoParserError> {
        match frame.is_compressed {
            true => {
                FirstPassParser::resize_if_needed(buf, decompress_len(possibly_uncompressed_bytes))?;
                match SnapDecoder::new().decompress(possibly_uncompressed_bytes, buf) {
                    Ok(idx) => Ok(&buf[..idx]),
                    Err(e) => return Err(DemoParserError::DecompressionFailure(format!("{}", e))),
                }
            }
            false => Ok(possibly_uncompressed_bytes),
        }
    }
    pub fn resize_if_needed(buf: &mut Vec<u8>, needed_len: Result<usize, snap::Error>) -> Result<(), DemoParserError> {
        match needed_len {
            Ok(len) => {
                if buf.len() < len {
                    buf.resize(len, 0)
                }
            }
            Err(e) => return Err(DemoParserError::DecompressionFailure(e.to_string())),
        };
        Ok(())
    }

    pub fn parse_packet(&mut self, bytes: &[u8], buf: &mut Vec<u8>) -> Result<(), DemoParserError> {
        let msg = match CDemoPacket::decode(bytes) {
            Err(_) => return Err(DemoParserError::MalformedMessage),
            Ok(msg) => msg,
        };
        let mut bitreader = Bitreader::new(msg.data());
        self.parse_packet_from_bitreader(&mut bitreader, buf, true, false)?;
        Ok(())
    }

    pub fn parse_packet_from_bitreader(
        &mut self,
        bitreader: &mut Bitreader,
        buf: &mut Vec<u8>,
        should_parse_entities: bool,
        is_fullpacket: bool,
    ) -> Result<(), DemoParserError> {
        let mut wrong_order_events = vec![];

        while bitreader.bits_remaining().unwrap_or(0) > 8 {
            let msg_type = bitreader.read_u_bit_var()?;
            let size = bitreader.read_varint()?;
            bitreader.check_bytes_left(size as usize)?;
            if buf.len() < size as usize {
                buf.resize(size as usize, 0)
            }
            bitreader.read_n_bytes_mut(size as usize, buf)?;
            let msg_bytes = &buf[..size as usize];
            let ok = match NetMessageType::from(msg_type as i32) {
                svc_PacketEntities => {
                    if should_parse_entities {
                        let _pt = prof_on().then(std::time::Instant::now);
                        self.parse_packet_ents(msg_bytes, is_fullpacket)?;
                        if let Some(t) = _pt { PROF_ENTS_NS.with(|c| c.set(c.get() + t.elapsed().as_nanos() as u64)); }
                        if !is_fullpacket {
                            let _ct = prof_on().then(std::time::Instant::now);
                            self.collect_entities();
                            if let Some(t) = _ct { PROF_COLLECT_NS.with(|c| c.set(c.get() + t.elapsed().as_nanos() as u64)); }
                        }
                    }
                    Ok(())
                }
                svc_CreateStringTable => self.parse_create_stringtable(msg_bytes),
                svc_UpdateStringTable => self.update_string_table(msg_bytes),
                svc_ServerInfo => self.parse_server_info(msg_bytes),
                CS_UM_SendPlayerItemDrops => self.parse_item_drops(msg_bytes),
                CS_UM_EndOfMatchAllPlayersData => self.parse_player_end_msg(msg_bytes),
                UM_SayText2 => self.create_custom_event_chat_message(msg_bytes),
                UM_SayText => self.create_custom_event_server_message(msg_bytes),
                net_SetConVar => self.create_custom_event_parse_convars(msg_bytes),
                CS_UM_PlayerStatsUpdate => self.parse_player_stats_update(msg_bytes),
                CS_UM_ServerRankUpdate => self.create_custom_event_rank_update(msg_bytes),
                net_Tick => self.parse_net_tick(msg_bytes),
                svc_ClearAllStringTables => self.clear_stringtables(),
                svc_VoiceData => self.parse_voice_data(msg_bytes),
                GE_Source1LegacyGameEvent => self.parse_game_event(msg_bytes, &mut wrong_order_events),
                svc_UserCmds => self.parse_user_cmd(msg_bytes, is_fullpacket),
                GE_FireBulletsId => self.create_custom_event_fire_bullets(msg_bytes),
                GE_PlayerBulletHitId => self.create_custom_event_player_bullet_hit(msg_bytes),
                _ => Ok(()),
            };
            ok?
        }
        if !wrong_order_events.is_empty() {
            self.resolve_wrong_order_event(&mut wrong_order_events)?;
        }
        Ok(())
    }
    pub fn parse_user_cmd(&mut self, bytes: &[u8], is_fullpacket: bool) -> Result<(), DemoParserError> {
        // We simply inject the values into the entities as if they came from packet_ents like any other val.

        // This method is quite expensive so early exit it if not needed.
        if !self.parse_usercmd {
            return Ok(());
        }

        let msg = match CsvcMsgUserCommands::decode(bytes) {
            Ok(m) => m,
            _ => return Ok(()),
        };
        for cmd in msg.commands {
            let player_slot = cmd.player_slot();
            // A fullpacket carries the live commands, tv_delay ahead of the replayed ones the next deltas build on.
            if player_slot < 0 || is_fullpacket && self.usercmd_baselines.contains_key(&player_slot) {
                continue;
            }
            let data = cmd.data.as_ref().filter(|data| !data.is_empty());
            let delta_data = cmd.delta_data.as_ref().filter(|data| !data.is_empty());
            let mut next = if let Some(data) = data {
                match CsgoUserCmdPb::decode(data.as_ref()) {
                    Ok(command) => Some(command),
                    Err(_) => continue,
                }
            } else if delta_data.is_some() {
                self.usercmd_baselines.get(&player_slot).cloned()
            } else {
                continue;
            };

            if let Some(delta_data) = delta_data {
                next = next.as_ref().and_then(|baseline| apply_delta(baseline, delta_data.as_ref()));
            }
            let Some(next) = next else {
                continue;
            };
            self.usercmd_baselines.insert(player_slot, next.clone());
            self.apply_user_cmd(&next);
        }
        Ok(())
    }

    fn apply_user_cmd(&mut self, user_cmd: &CsgoUserCmdPb) {
        let Some(base) = user_cmd.base.as_ref() else {
            return;
        };
        let entity_id = entity_handle_index(base.pawn_entity_handle());
        let Some(Some(ent)) = self.entities.get_mut(entity_id as usize) else {
            return;
        };

        let history = user_cmd
            .input_history
            .iter()
            .map(|input| {
                let view_angles = input.view_angles.clone().unwrap_or_default();
                InputHistory {
                    player_tick_count: input.player_tick_count(),
                    player_tick_fraction: input.player_tick_fraction(),
                    render_tick_count: input.render_tick_count(),
                    render_tick_fraction: input.render_tick_fraction(),
                    x: view_angles.x(),
                    y: view_angles.y(),
                    z: view_angles.z(),
                }
            })
            .collect();
        ent.props.insert(USERCMD_INPUT_HISTORY_BASEID, Variant::InputHistory(history));
        let subtick_moves = base
            .subtick_moves
            .iter()
            .map(|subtick| UserCmdSubtickMove {
                when: subtick.when(),
                button: subtick.button(),
                pressed: subtick.pressed(),
                analog_forward: subtick.analog_forward_delta(),
                analog_left: subtick.analog_left_delta(),
                pitch_delta: subtick.pitch_delta(),
                yaw_delta: subtick.yaw_delta(),
            })
            .collect();
        ent.props
            .insert(USERCMD_SUBTICK_MOVES_BASEID, Variant::UserCmdSubtickMoves(subtick_moves));
        ent.props.insert(USERCMD_LEFTMOVE, Variant::F32(base.leftmove()));
        ent.props.insert(USERCMD_FORWARDMOVE, Variant::F32(base.forwardmove()));
        ent.props.insert(USERCMD_IMPULSE, Variant::I32(base.impulse()));
        ent.props.insert(USERCMD_MOUSE_DX, Variant::I32(base.mousedx()));
        ent.props.insert(USERCMD_MOUSE_DY, Variant::I32(base.mousedy()));
        ent.props.insert(USERCMD_WEAPON_SELECT, Variant::I32(base.weaponselect()));
        ent.props.insert(USERCMD_SUBTICK_LEFT_HAND_DESIRED, Variant::Bool(user_cmd.left_hand_desired()));
        if let Some(viewangles) = base.viewangles.as_ref() {
            ent.props.insert(USERCMD_VIEWANGLE_X, Variant::F32(viewangles.x()));
            ent.props.insert(USERCMD_VIEWANGLE_Y, Variant::F32(viewangles.y()));
            ent.props.insert(USERCMD_VIEWANGLE_Z, Variant::F32(viewangles.z()));
        }
        if let Some(buttons_pb) = base.buttons_pb.as_ref() {
            let state1 = buttons_pb.buttonstate1();
            let state2 = buttons_pb.buttonstate2();
            let state3 = buttons_pb.buttonstate3();
            let (held, pressed, released) = button_state_masks(state1, state2, state3);
            ent.props.insert(USERCMD_BUTTONSTATE_1, Variant::U64(state1));
            ent.props.insert(USERCMD_BUTTONSTATE_2, Variant::U64(state2));
            ent.props.insert(USERCMD_BUTTONSTATE_3, Variant::U64(state3));
            ent.props.insert(USERCMD_BUTTONS_HELD, Variant::U64(held));
            ent.props.insert(USERCMD_BUTTONS_PRESSED, Variant::U64(pressed));
            ent.props.insert(USERCMD_BUTTONS_RELEASED, Variant::U64(released));
        }
        ent.props
            .insert(USERCMD_CONSUMED_SERVER_ANGLE_CHANGES, Variant::U32(base.consumed_server_angle_changes()));
    }

    pub fn parse_voice_data(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        if let Ok(m) = CsvcMsgVoiceData::decode(bytes) {
            self.voice_data.push((self.tick, m));
        }
        Ok(())
    }
    pub fn parse_game_event(&mut self, bytes: &[u8], wrong_order_events: &mut Vec<GameEvent>) -> Result<(), DemoParserError> {
        match self.parse_event(bytes) {
            Ok(Some(event)) => {
                wrong_order_events.push(event);
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(e) => return Err(e),
        }
    }

    pub fn parse_net_tick(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        let message = match CnetMsgTick::decode(bytes) {
            Ok(message) => message,
            Err(_) => return Err(DemoParserError::MalformedMessage),
        };
        self.net_tick = message.tick();
        Ok(())
    }

    pub fn parse_full_packet(&mut self, bytes: &[u8], should_parse_entities: bool, buf: &mut Vec<u8>) -> Result<(), DemoParserError> {
        let full_packet = match CDemoFullPacket::decode(bytes) {
            Err(_e) => return Err(DemoParserError::MalformedMessage),
            Ok(p) => p,
        };
        self.parse_full_packet_stringtables(&full_packet);
        if let Some(packet) = full_packet.packet {
            let mut bitreader = Bitreader::new(packet.data());
            self.parse_packet_from_bitreader(&mut bitreader, buf, should_parse_entities, true)
        } else {
            Ok(())
        }
    }

    pub fn parse_full_packet_stringtables(&mut self, full_packet: &CDemoFullPacket) {
        if let Some(snapshot) = &full_packet.string_table {
            apply_full_packet_string_tables(snapshot, &mut self.string_tables, &mut self.baselines, &mut self.stringtable_players);
        }
    }
    fn clear_stringtables(&mut self) -> Result<(), DemoParserError> {
        self.string_tables = vec![];
        Ok(())
    }
    pub fn parse_server_info(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        let server_info = match CsvcMsgServerInfo::decode(bytes) {
            Err(_e) => return Err(DemoParserError::MalformedMessage),
            Ok(p) => p,
        };
        let class_count = server_info.max_classes();
        self.cls_bits = Some((class_count as f32 + 1.).log2().ceil() as u32);
        Ok(())
    }
    pub fn parse_user_command_cmd(&mut self, _data: &[u8]) -> Result<(), DemoParserError> {
        // Only in pov demos. Maybe implement sometime. Includes buttons etc.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::button_state_masks;

    #[test]
    fn reconstructs_all_button_state_sequences() {
        let expected = [
            (false, false, false),
            (true, false, false),
            (false, false, true),
            (true, true, false),
            (false, true, true),
            (true, true, true),
            (false, true, true),
            (true, true, true),
        ];
        let bit = 1 << 5;

        for (code, expected) in expected.into_iter().enumerate() {
            let state1 = u64::from(code & 1 != 0) * bit;
            let state2 = u64::from(code & 2 != 0) * bit;
            let state3 = u64::from(code & 4 != 0) * bit;
            let (held, pressed, released) = button_state_masks(state1, state2, state3);
            assert_eq!((held != 0, pressed != 0, released != 0), expected, "button state {code}");
        }
    }
}

#[cfg(test)]
mod message_size_tests {
    use crate::first_pass::parser_settings::{FirstPassParser, ParserInputs};
    use crate::first_pass::read_bits::{Bitreader, DemoParserError};
    use crate::second_pass::parser_settings::SecondPassParser;
    use std::sync::Arc;

    /// A net_Tick (4) that says it is 512 MB long, and then the end of the packet. The size was
    /// allocated (and zeroed) before it was checked: up to 4 GB for one 6-byte message.
    #[test]
    fn message_larger_than_the_packet_is_rejected_before_allocating() {
        let settings = ParserInputs {
            real_name_to_og_name: Default::default(),
            wanted_players: vec![],
            wanted_player_props: vec![],
            wanted_other_props: vec![],
            wanted_prop_states: Default::default(),
            wanted_ticks: vec![],
            wanted_events: vec![],
            parse_ents: true,
            parse_projectiles: false,
            parse_grenades: false,
            parse_weapons: false,
            vector_props_as_lists: false,
            only_header: false,
            only_convars: false,
            huffman_lookup_table: &vec![],
            order_by_steamid: false,
            list_props: false,
            fallback_bytes: None,
        };
        let mut first_pass = FirstPassParser::new(&settings);
        first_pass.cls_by_id = Some(Arc::new(vec![]));
        let mut parser = SecondPassParser::new(first_pass.create_first_pass_output().unwrap(), 0, false, None).unwrap();

        // The type in 6 bits, then the size as a varint.
        let packet = (4u64 | 0x02_80_80_80_80 << 6).to_le_bytes();
        let mut buf = vec![];
        let result = parser.parse_packet_from_bitreader(&mut Bitreader::new(&packet), &mut buf, true, false);
        assert!(matches!(result, Err(DemoParserError::FailedByteRead(_))), "{result:?}");
        assert_eq!(buf.capacity(), 0);
    }
}
