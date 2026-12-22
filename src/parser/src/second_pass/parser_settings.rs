use crate::first_pass::frameparser::StartEndOffset;
use crate::first_pass::parser::FirstPassOutput;
use crate::first_pass::prop_controller::PropController;
use crate::first_pass::read_bits::DemoParserError;
use crate::first_pass::sendtables::Serializer;
use crate::first_pass::stringtables::StringTable;
use crate::first_pass::stringtables::UserInfo;
use crate::maps::BUTTONMAP;
use crate::second_pass::collect_data::ProjectileRecord;
use crate::second_pass::decoder::QfMapper;
use crate::second_pass::entities::Entity;
use crate::second_pass::entities::PlayerMetaData;
use crate::second_pass::game_events::GameEvent;
use crate::second_pass::other_netmessages::Class;
use crate::second_pass::parser::SecondPassOutput;
use crate::second_pass::path_ops::FieldPath;
use crate::second_pass::variants::PropColumn;
use ahash::AHashMap;
use ahash::AHashSet;
use ahash::HashMap;
use ahash::RandomState;
use csgoproto::csvc_msg_game_event_list::DescriptorT;
use csgoproto::CsgoUserCmdPb;
use csgoproto::CsvcMsgVoiceData;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
const HUF_LOOKUPTABLE_MAXVALUE: u32 = (1 << 17) - 1;
const DEFAULT_MAX_ENTITY_ID: usize = 1024;

/// Two most recent sampled positions of a player, used to derive velocity.
///
/// Upstream read these two rows back out of the accumulated `output` columns.
/// To make sure they were adjacent ticks, `event_with_velocity` disabled tick
/// filtering entirely in `collect_entities`, so asking for velocity on any event
/// materialised the whole tick table. Measured on a 492 MB demo: one
/// `parseEvents` call went from 645 MB to 1634 MB peak RSS purely because three
/// velocity props were requested, and the cost did not depend on how many events
/// were asked for. Keeping just the two rows removes that.
#[derive(Debug, Clone, Copy, Default)]
pub struct VelocitySample {
    pub prev: Option<[f32; 3]>,
    pub last: Option<[f32; 3]>,
    pawn_lifetime_start: Option<i32>,
    last_tick: Option<i32>,
}

impl VelocitySample {
    #[inline]
    pub fn push(&mut self, tick: i32, xyz: Option<[f32; 3]>, pawn_lifetime_start: Option<i32>) {
        // Only consecutive ticks in the same life give a one-tick velocity.
        self.prev = if self.last_tick == tick.checked_sub(1) && self.pawn_lifetime_start == pawn_lifetime_start {
            self.last
        } else {
            None
        };
        self.last_tick = Some(tick);
        self.last = xyz;
        self.pawn_lifetime_start = pawn_lifetime_start;
    }
}

pub struct SecondPassParser<'a> {
    /// Per-player position history used by `collect_velocity`, by controller entity (bots all
    /// have steamid 0).
    pub velocity_history: AHashMap<i32, VelocitySample>,
    pub start_end_offset: Option<StartEndOffset>,
    pub qf_mapper: &'a QfMapper,
    pub prop_controller: &'a PropController,
    pub cls_by_id: &'a Vec<Class>,
    pub stringtable_players: BTreeMap<i32, UserInfo>,
    pub net_tick: u32,
    pub parse_inventory: bool,
    pub paths: Vec<FieldPath>,
    /// Needed-props mode: per class, the last field path any needed prop can live at
    /// (None inside = class has no needed fields). Outer None = not computed yet.
    pub class_bounds: Vec<Option<Option<crate::second_pass::entities::PathBound>>>,
    /// Prop ids that must be decoded for the requested output; see entities::compute_needed.
    pub needed_ids: crate::second_pass::entities::NeededSet,
    /// Needed-props mode on (off in debug / list_props mode).
    pub needed_mode: bool,
    /// Per class: how collect_projectiles treats it (cached from the class name).
    pub projectile_class_cache: std::cell::RefCell<Vec<Option<crate::second_pass::collect_data::ProjectileClassKind>>>,
    pub ptr: usize,
    pub parse_all_packets: bool,
    pub ge_list: &'a AHashMap<i32, DescriptorT>,
    pub serializers: AHashMap<String, Serializer, RandomState>,
    pub cls_bits: Option<u32>,
    pub entities: Vec<Option<Entity>>,
    pub tick: i32,
    pub players: BTreeMap<i32, PlayerMetaData>,
    pub teams: Teams,
    pub huffman_lookup_table: &'a [(u8, u8)],
    pub game_events: Vec<GameEvent>,
    pub string_tables: Vec<StringTable>,
    pub rules_entity_id: Option<i32>,
    pub c4_entity_id: Option<i32>,
    pub game_events_counter: AHashSet<String>,
    pub uniq_prop_names: AHashSet<String>,
    pub baselines: AHashMap<u32, Vec<u8>, RandomState>,
    pub projectiles: BTreeSet<i32>,
    /// Entity ids of every weapon entity (guns, knives, grenades as items, c4). parse_weapons only.
    pub weapons: BTreeSet<i32>,
    pub fullpackets_parsed: u32,
    pub wanted_players: AHashSet<u64>,
    pub wanted_ticks: AHashSet<i32>,
    // Output from parsing
    pub projectile_records: Vec<ProjectileRecord>,
    pub voice_data: Vec<(i32, CsvcMsgVoiceData)>,
    pub output: AHashMap<u32, PropColumn, RandomState>,
    pub header: HashMap<String, String>,
    pub skins: Vec<EconItem>,
    pub item_drops: Vec<EconItem>,
    pub convars: AHashMap<String, String>,
    pub chat_messages: Vec<ChatMessageRecord>,
    pub player_end_data: Vec<PlayerEndMetaData>,
    // Settings
    pub wanted_events: Vec<String>,
    pub parse_entities: bool,
    pub parse_projectiles: bool,
    pub parse_grenades: bool,
    pub parse_weapons: bool,
    pub is_debug_mode: bool,
    pub df_per_player: AHashMap<u64, AHashMap<u32, PropColumn>>,
    pub order_by_steamid: bool,
    pub last_tick: i32,
    pub parse_usercmd: bool,
    pub usercmd_baselines: AHashMap<i32, CsgoUserCmdPb>,
    pub list_props: bool,
}
#[derive(Debug, Clone)]
pub struct Teams {
    pub team1_entid: Option<i32>,
    pub team2_entid: Option<i32>,
    pub team3_entid: Option<i32>,
}
impl Teams {
    pub fn new() -> Self {
        Teams {
            team1_entid: None,
            team2_entid: None,
            team3_entid: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatMessageRecord {
    pub entity_idx: Option<i32>,
    pub param1: Option<String>,
    pub param2: Option<String>,
    pub param3: Option<String>,
    pub param4: Option<String>,
}
#[derive(Debug, Clone)]
pub struct EconItem {
    pub account_id: Option<u32>,
    pub item_id: Option<u64>,
    pub def_index: Option<u32>,
    pub paint_index: Option<u32>,
    pub rarity: Option<u32>,
    pub quality: Option<u32>,
    pub paint_wear: Option<u32>,
    pub paint_seed: Option<u32>,
    pub quest_id: Option<u32>,
    pub dropreason: Option<u32>,
    pub custom_name: Option<String>,
    pub inventory: Option<u32>,
    pub ent_idx: Option<i32>,
    pub steamid: Option<u64>,
    pub item_name: Option<String>,
    pub skin_name: Option<String>,
}
#[derive(Debug, Clone)]
pub struct PlayerEndMetaData {
    pub steamid: Option<u64>,
    pub name: Option<String>,
    pub team_number: Option<i32>,
}

impl<'a> SecondPassParser<'a> {
    pub fn create_output(self) -> SecondPassOutput {
        SecondPassOutput {
            voice_data: self.voice_data,
            chat_messages: self.chat_messages,
            convars: self.convars,
            df: self.output,
            game_events: self.game_events,
            skins: self.skins,
            item_drops: self.item_drops,
            header: None,
            player_md: self.player_end_data,
            roster: self
                .players
                .values()
                .map(|p| PlayerEndMetaData {
                    steamid: p.steamid,
                    name: p.name.clone(),
                    team_number: p.team_num.map(|t| t as i32),
                })
                .collect(),
            game_events_counter: self.game_events_counter,
            uniq_prop_names: self.uniq_prop_names,
            prop_info: PropController::new(vec![], vec![], AHashMap::default(), AHashMap::default(), false, &["none".to_string()], false, false, false),
            projectiles: self.projectile_records,
            ptr: self.ptr,
            df_per_player: self.df_per_player,
            entities: self.entities,
            last_tick: self.tick,
        }
    }
    pub fn new(
        first_pass_output: FirstPassOutput<'a>,
        offset: usize,
        parse_all_packets: bool,
        start_end_offset: Option<StartEndOffset>,
    ) -> Result<Self, DemoParserError> {
        first_pass_output
            .settings
            .wanted_player_props
            .clone()
            .extend(vec!["tick".to_owned(), "steamid".to_owned(), "name".to_owned()]);
        let args: Vec<String> = env::args().collect();
        let debug = if args.len() > 2 { args[2] == "true" } else { false };

        Ok(SecondPassParser {
            velocity_history: AHashMap::default(),
            uniq_prop_names: AHashSet::default(),
            parse_usercmd: contains_usercmd_prop(&first_pass_output.settings.wanted_player_props),
            usercmd_baselines: AHashMap::default(),
            last_tick: 0,
            start_end_offset: start_end_offset,
            order_by_steamid: first_pass_output.order_by_steamid,
            df_per_player: AHashMap::default(),
            voice_data: vec![],
            class_bounds: vec![],
            needed_ids: crate::second_pass::entities::compute_needed(&first_pass_output.prop_controller, &first_pass_output.settings),
            needed_mode: !debug && !first_pass_output.list_props,
            projectile_class_cache: std::cell::RefCell::new(vec![]),
            paths: vec![
                FieldPath {
                    last: 0,
                    path: [0, 0, 0, 0, 0, 0, 0],
                };
                8192
            ],
            parse_inventory: first_pass_output.prop_controller.wanted_player_props.contains(&"inventory".to_string()),
            net_tick: 0,
            c4_entity_id: None,
            stringtable_players: first_pass_output.stringtable_players,
            is_debug_mode: debug,
            projectile_records: vec![],
            parse_all_packets: parse_all_packets,
            wanted_players: first_pass_output.wanted_players.clone(),
            wanted_ticks: first_pass_output.wanted_ticks.clone(),
            prop_controller: &first_pass_output.prop_controller,
            qf_mapper: &first_pass_output.qfmap,
            fullpackets_parsed: 0,
            serializers: AHashMap::default(),
            ptr: offset,
            ge_list: first_pass_output.ge_list,
            cls_by_id: &first_pass_output.cls_by_id,
            entities: vec![None; DEFAULT_MAX_ENTITY_ID],
            cls_bits: None,
            tick: -99999,
            players: BTreeMap::default(),
            output: AHashMap::default(),
            game_events: vec![],
            wanted_events: first_pass_output.settings.wanted_events.clone(),
            parse_entities: first_pass_output.settings.parse_ents,
            projectiles: BTreeSet::default(),
            weapons: BTreeSet::default(),
            baselines: first_pass_output.baselines.clone(),
            string_tables: first_pass_output.string_tables.clone(),
            teams: Teams::new(),
            game_events_counter: AHashSet::default(),
            parse_projectiles: first_pass_output.settings.parse_projectiles,
            parse_grenades: first_pass_output.settings.parse_grenades,
            parse_weapons: first_pass_output.settings.parse_weapons,
            rules_entity_id: None,
            convars: AHashMap::default(),
            chat_messages: vec![],
            item_drops: vec![],
            skins: vec![],
            player_end_data: vec![],
            huffman_lookup_table: &first_pass_output.settings.huffman_lookup_table,
            header: HashMap::default(),
            list_props: first_pass_output.list_props,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SpecialIDs {
    pub teamnum: Option<u32>,
    pub player_name: Option<u32>,
    pub steamid: Option<u32>,
    pub player_pawn: Option<u32>,

    pub player_team_pointer: Option<u32>,
    pub weapon_owner_pointer: Option<u32>,
    pub team_team_num: Option<u32>,

    pub cell_x_player: Option<u32>,
    pub cell_y_player: Option<u32>,
    pub cell_z_player: Option<u32>,

    pub cell_x_offset_player: Option<u32>,
    pub cell_y_offset_player: Option<u32>,
    pub cell_z_offset_player: Option<u32>,
    pub active_weapon: Option<u32>,
    pub item_def: Option<u32>,

    pub m_vec_x_grenade: Option<u32>,
    pub m_vec_y_grenade: Option<u32>,
    pub m_vec_z_grenade: Option<u32>,

    pub m_cell_x_grenade: Option<u32>,
    pub m_cell_y_grenade: Option<u32>,
    pub m_cell_z_grenade: Option<u32>,

    pub grenade_owner_id: Option<u32>,
    pub buttons: Option<u32>,
    pub eye_angles: Option<u32>,

    pub orig_own_low: Option<u32>,
    pub orig_own_high: Option<u32>,
    pub life_state: Option<u32>,
    pub pawn_lifetime_start: Option<u32>,

    pub h_owner_entity: Option<u32>,
    pub weapon_prev_owner: Option<u32>,
    pub agent_skin_idx: Option<u32>,
    pub total_rounds_played: Option<u32>,

    pub round_win_reason: Option<u32>,
    pub round_start_count: Option<u32>,
    pub round_end_count: Option<u32>,
    pub match_end_count: Option<u32>,

    pub is_incendiary_grenade: Option<u32>,
    pub sellback_entry_def_idx: Option<u32>,
    pub sellback_entry_n_cost: Option<u32>,
    pub sellback_entry_prev_armor: Option<u32>,
    pub sellback_entry_prev_helmet: Option<u32>,
    pub sellback_entry_h_item: Option<u32>,

    pub weapon_purchase_count: Option<u32>,
    pub in_buy_zone: Option<u32>,
    pub custom_name: Option<u32>,

    pub is_airborn: Option<u32>,
    pub stamina: Option<u32>,
    pub initial_velocity: Option<u32>,
}

impl SpecialIDs {
    /// Every prop id the parser reads internally (bookkeeping, custom props, events).
    pub fn all(&self) -> Vec<u32> {
        [
            self.teamnum,
            self.player_name,
            self.steamid,
            self.player_pawn,
            self.player_team_pointer,
            self.weapon_owner_pointer,
            self.team_team_num,
            self.cell_x_player,
            self.cell_y_player,
            self.cell_z_player,
            self.cell_x_offset_player,
            self.cell_y_offset_player,
            self.cell_z_offset_player,
            self.active_weapon,
            self.item_def,
            self.m_vec_x_grenade,
            self.m_vec_y_grenade,
            self.m_vec_z_grenade,
            self.m_cell_x_grenade,
            self.m_cell_y_grenade,
            self.m_cell_z_grenade,
            self.grenade_owner_id,
            self.buttons,
            self.eye_angles,
            self.orig_own_low,
            self.orig_own_high,
            self.life_state,
            self.pawn_lifetime_start,
            self.h_owner_entity,
            self.weapon_prev_owner,
            self.agent_skin_idx,
            self.total_rounds_played,
            self.round_win_reason,
            self.round_start_count,
            self.round_end_count,
            self.match_end_count,
            self.is_incendiary_grenade,
            self.sellback_entry_def_idx,
            self.sellback_entry_n_cost,
            self.sellback_entry_prev_armor,
            self.sellback_entry_prev_helmet,
            self.sellback_entry_h_item,
            self.weapon_purchase_count,
            self.in_buy_zone,
            self.custom_name,
            self.is_airborn,
            self.stamina,
            self.initial_velocity,
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

impl SpecialIDs {
    pub fn new() -> Self {
        SpecialIDs {
            weapon_prev_owner: None,
            round_start_count: None,
            round_end_count: None,
            match_end_count: None,
            round_win_reason: None,
            total_rounds_played: None,
            h_owner_entity: None,
            teamnum: None,
            player_name: None,
            steamid: None,
            player_pawn: None,
            player_team_pointer: None,
            weapon_owner_pointer: None,
            team_team_num: None,
            cell_x_player: None,
            cell_y_player: None,
            cell_z_player: None,
            cell_x_offset_player: None,
            cell_y_offset_player: None,
            cell_z_offset_player: None,
            active_weapon: None,
            item_def: None,
            m_cell_x_grenade: None,
            m_cell_y_grenade: None,
            m_cell_z_grenade: None,
            m_vec_x_grenade: None,
            m_vec_y_grenade: None,
            m_vec_z_grenade: None,
            grenade_owner_id: None,
            buttons: None,
            eye_angles: None,
            orig_own_high: None,
            orig_own_low: None,
            life_state: None,
            pawn_lifetime_start: None,
            agent_skin_idx: None,
            is_incendiary_grenade: None,
            sellback_entry_def_idx: None,
            sellback_entry_h_item: None,
            sellback_entry_n_cost: None,
            sellback_entry_prev_armor: None,
            sellback_entry_prev_helmet: None,
            weapon_purchase_count: None,
            in_buy_zone: None,
            custom_name: None,
            is_airborn: None,
            stamina: None,
            initial_velocity: None,
        }
    }
}

pub fn create_huffman_lookup_table() -> Vec<(u8, u8)> {
    let buf = include_bytes!("huf.b");
    let mut huf2 = Vec::with_capacity(HUF_LOOKUPTABLE_MAXVALUE as usize);
    for chunk in buf.chunks_exact(2) {
        huf2.push((chunk[0], chunk[1]));
    }
    huf2.push((0, 0));
    return huf2;
}

pub(crate) fn contains_usercmd_prop(names: &[String]) -> bool {
    names.iter().any(|name| name.contains("usercmd") || BUTTONMAP.get(name.as_str()).is_some())
}
