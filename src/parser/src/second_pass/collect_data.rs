use super::entities::PlayerMetaData;
use super::variants::Sticker;
use super::variants::Variant;
use crate::entity_handle::entity_handle_index;
use crate::entity_handle::INVALID_ENTITY_ID;
use crate::first_pass::prop_controller::*;
use crate::first_pass::read_bits::DemoParserError;
use crate::maps::BUTTONMAP;
use crate::maps::PLAYER_COLOR;
use crate::second_pass::entities::Entity;
use crate::second_pass::entities::EntityType;
use crate::second_pass::parser_settings::SecondPassParser;
use crate::second_pass::variants::PropColumn;
use csgoproto::maps::AGENTSMAP;
use csgoproto::maps::PAINTKITS;
use csgoproto::maps::STICKER_ID_TO_NAME;
use csgoproto::maps::WEAPINDICIES;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PropType {
    Team,
    Rules,
    Custom,
    Controller,
    Player,
    Weapon,
    Button,
    Name,
    Steamid,
    Tick,
    GameTime,
}

// DONT KNOW IF THESE ARE CORRECT. SEEMS TO GIVE CORRECT VALUES
// The weapon count comes from the file and is the loop bound; players hold about 10.
const MAX_INVENTORY_LEN: u32 = 1024;
const CELL_BITS: i32 = 9;
const MAX_COORD: f32 = (1 << 14) as f32;
// https://github.com/markus-wa/demoinfocs-golang/blob/master/pkg/demoinfocs/constants/constants.go#L11
const IS_AIRBORNE_CONST: u32 = 0xFFFFFF;

#[derive(Debug, Clone)]
pub struct ProjectileRecord {
    pub steamid: Option<u64>,
    pub name: Option<String>,
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub z: Option<f32>,
    pub tick: Option<i32>,
    pub grenade_type: Option<String>,
    pub entity_id: Option<i32>,
}
/// Per class, for collect_projectiles: thrown projectiles and the fire (CInferno) are collected
/// even when only projectiles are requested, and are the only ones with coordinates.
#[derive(Debug, Clone, Copy)]
pub struct ProjectileClassKind {
    pub always_collected: bool,
    pub has_coordinates: bool,
}
pub enum CoordinateAxis {
    X,
    Y,
    Z,
}

// This file collects the data that is converted into a dataframe in the end in parser.parse_ticks()

impl<'a> SecondPassParser<'a> {
    pub fn collect_entities(&mut self) {
        // Tick filtering used to be switched off whenever velocity was requested
        // together with events, because `collect_velocity` read the two previous
        // rows back out of `output` and they had to be adjacent ticks. The two
        // rows are now kept per player, so the filter always applies and the
        // history is updated on skipped ticks too.
        if !self.wanted_ticks.contains(&self.tick) && self.wanted_ticks.len() != 0 || self.wanted_events.len() != 0 {
            if self.prop_controller.needs_velocity && !self.parse_projectiles && !self.parse_weapons {
                self.update_velocity_history();
            }
            return;
        }
        if self.parse_weapons {
            self.collect_weapons();
            return;
        }
        if self.parse_projectiles {
            self.collect_projectiles();
            return;
        }
        // iterate every player and every wanted prop name
        // if either one is missing then push None to output
        'players: for (entity_id, player) in &self.players {
            // Player-constant work hoisted out of the per-prop loop: steamid, the wanted-player
            // filter (same verdict for every prop -> skip the whole player), and the df_per_player
            // bucket init. Behaviour-identical to the per-prop version.
            let player_steamid = player.steamid.unwrap_or(0);
            if !self.wanted_players.is_empty() && !self.wanted_players.contains(&player_steamid) {
                continue;
            }
            // Check the wanted prop states for this player only. If any state doesn't
            // match (or has no value), skip this player on this tick; other players are
            // unaffected. Game-wide props (e.g. game rules) have the same value for every
            // player, so for those this still excludes the whole tick.
            for wanted_prop_state_info in &self.prop_controller.wanted_prop_state_infos {
                match self.find_prop(&wanted_prop_state_info.base, entity_id, player) {
                    Ok(prop) => {
                        if prop != wanted_prop_state_info.wanted_prop_state {
                            continue 'players;
                        }
                    }
                    Err(_e) => continue 'players,
                }
            }
            let mut velocity_indicies: Option<Vec<usize>> = None;
            let mut button_mask: Option<Option<u64>> = None;
            if self.order_by_steamid {
                for prop_info in &self.prop_controller.prop_infos {
                    // find_prop borrows &self; resolve the value before the &mut df_per_player borrow.
                    let val = self.find_prop_with_collect_cache(prop_info, entity_id, player, &mut velocity_indicies, &mut button_mask);
                    self.df_per_player
                        .entry(player_steamid)
                        .or_default()
                        .entry(prop_info.id)
                        .or_insert_with(PropColumn::new)
                        .push(val);
                }
            } else {
                for prop_info in &self.prop_controller.prop_infos {
                    // Strings (names, places, weapon names, ...) repeat over many rows: they go into
                    // dictionary columns, borrowed where possible so no String is allocated per row.
                    if let Some(s) = Self::find_prop_str(&self.entities, prop_info, entity_id, player) {
                        self.output.entry(prop_info.id).or_insert_with(PropColumn::new).push_str(s);
                        continue;
                    }
                    let val = self.find_prop_with_collect_cache(prop_info, entity_id, player, &mut velocity_indicies, &mut button_mask);
                    let col = self.output.entry(prop_info.id).or_insert_with(PropColumn::new);
                    match val {
                        Some(Variant::String(s)) => col.push_str(Some(&s)),
                        val => col.push(val),
                    }
                }
            }
        }
        // After collection, not before: at the time `find_prop` computes velocity
        // the steamid column does not yet contain the current row (len(X) =
        // len(steamid) + 1), so velocity has always been the delta between the two
        // PREVIOUS rows. Preserve that.
        if self.prop_controller.needs_velocity {
            self.update_velocity_history();
        }
    }

    /// Borrowed string value of a prop, for props that are plain strings read straight from the
    /// player metadata or an entity: Some(value) if it is such a prop holding a string (or missing),
    /// None to go through find_prop.
    #[inline(always)]
    fn find_prop_str<'s>(entities: &'s [Option<Entity>], prop_info: &PropInfo, entity_id: &i32, player: &'s PlayerMetaData) -> Option<Option<&'s str>> {
        let ent_id = match prop_info.prop_type {
            PropType::Name => return Some(player.name.as_deref()),
            PropType::Player => *entity_id,
            PropType::Controller => player.controller_entid?,
            _ => return None,
        };
        match entities.get(ent_id as usize) {
            Some(Some(e)) => match e.props.get(&prop_info.id) {
                Some(Variant::String(s)) => Some(Some(s.as_str())),
                // Not a string: the normal path.
                Some(_) => None,
                None => Some(None),
            },
            _ => Some(None),
        }
    }

    #[inline(always)]
    fn find_prop_with_collect_cache(
        &self,
        prop_info: &PropInfo,
        entity_id: &i32,
        player: &PlayerMetaData,
        velocity_indicies: &mut Option<Vec<usize>>,
        button_mask: &mut Option<Option<u64>>,
    ) -> Option<Variant> {
        match prop_info.id {
            VELOCITY_ID => self.collect_velocity_cached(player, velocity_indicies).ok(),
            VELOCITY_X_ID => self.collect_velocity_axis_cached(player, CoordinateAxis::X, velocity_indicies).ok(),
            VELOCITY_Y_ID => self.collect_velocity_axis_cached(player, CoordinateAxis::Y, velocity_indicies).ok(),
            VELOCITY_Z_ID => self.collect_velocity_axis_cached(player, CoordinateAxis::Z, velocity_indicies).ok(),
            _ if prop_info.prop_type == PropType::Button => self.get_button_prop_cached(prop_info, entity_id, button_mask).ok(),
            _ => self.find_prop(prop_info, entity_id, player).ok(),
        }
    }

    pub fn find_prop(&self, prop_info: &PropInfo, entity_id: &i32, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        match prop_info.prop_type {
            PropType::Tick => return self.create_tick(),
            PropType::Name => return self.create_name(player),
            PropType::Steamid => return self.create_steamid(player),
            PropType::Player => return self.get_prop_from_ent(&prop_info.id, &entity_id),
            PropType::Team => return self.find_team_prop(&prop_info.id, &entity_id),
            PropType::Custom => self.create_custom_prop(prop_info, entity_id, player),
            PropType::Weapon => return self.find_weapon_prop(&prop_info.id, &entity_id),
            PropType::Button => return self.get_button_prop(&prop_info, &entity_id),
            PropType::Controller => return self.get_controller_prop(&prop_info.id, player),
            PropType::Rules => return self.get_rules_prop(prop_info),
            PropType::GameTime => return Ok(Variant::F32(self.net_tick as f32 / 64.0)),
        }
    }
    pub fn get_prop_from_ent(&self, prop_id: &u32, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        match self.entities.get(*entity_id as usize) {
            Some(Some(e)) => match e.props.get(&prop_id) {
                None => return Err(PropCollectionError::GetPropFromEntPropNotFound),
                Some(prop) => return Ok(prop.clone()),
            },
            _ => return Err(PropCollectionError::GetPropFromEntEntityNotFound),
        }
    }
    fn create_tick(&self) -> Result<Variant, PropCollectionError> {
        // This can't actually fail
        return Ok(Variant::I32(self.tick));
    }
    pub fn create_steamid(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        match player.steamid {
            Some(steamid) => return Ok(Variant::U64(steamid)),
            // Revisit this as it was related to pandas null support with u64's
            _ => return Ok(Variant::U64(0)),
        }
    }
    pub fn create_name(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        match &player.name {
            Some(name) => return Ok(Variant::String(name.to_string())),
            _ => return Err(PropCollectionError::PlayerMetaDataNameNone),
        }
    }
    pub fn get_button_prop(&self, prop_info: &PropInfo, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_button_mask(entity_id) {
            Some(button_mask) => match BUTTONMAP.get(&prop_info.prop_name) {
                Some(button_flag) => Ok(Variant::Bool(button_mask & button_flag != 0)),
                None => Err(PropCollectionError::ButtonsMapNoEntryFound),
            },
            None => Err(PropCollectionError::ButtonsSpecialIDNone),
        }
    }

    fn get_button_mask(&self, entity_id: &i32) -> Option<u64> {
        if let Some(button_id) = self.prop_controller.special_ids.buttons {
            if let Ok(Variant::U64(button_mask)) = self.get_prop_from_ent(&button_id, entity_id) {
                return Some(button_mask);
            }
        }

        self.get_prop_from_ent(&USERCMD_BUTTONSTATE_1, entity_id)
            .ok()
            .and_then(|value| match value {
                Variant::U64(button_mask) => Some(button_mask),
                _ => None,
            })
    }

    fn get_button_prop_cached(
        &self,
        prop_info: &PropInfo,
        entity_id: &i32,
        button_mask_cache: &mut Option<Option<u64>>,
    ) -> Result<Variant, PropCollectionError> {
        if button_mask_cache.is_none() {
            *button_mask_cache = Some(self.get_button_mask(entity_id));
        }
        match button_mask_cache.unwrap_or(None) {
            Some(button_mask) => match BUTTONMAP.get(&prop_info.prop_name) {
                Some(button_flag) => Ok(Variant::Bool(button_mask & button_flag != 0)),
                None => Err(PropCollectionError::ButtonsMapNoEntryFound),
            },
            None => Err(PropCollectionError::ButtonsSpecialIDNone),
        }
    }
    pub fn get_rules_prop(&self, prop_info: &PropInfo) -> Result<Variant, PropCollectionError> {
        match self.rules_entity_id {
            Some(entid) => return self.get_prop_from_ent(&prop_info.id, &entid),
            None => return Err(PropCollectionError::RulesEntityIdNotSet),
        }
    }
    pub fn get_controller_prop(&self, prop_id: &u32, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        match player.controller_entid {
            Some(entid) => {
                return self.get_prop_from_ent(prop_id, &entid)
            },
            None => return Err(PropCollectionError::ControllerEntityIdNotSet),
        }
    }
    fn find_owner_entid(&self, entity_id: &i32) -> Result<u32, PropCollectionError> {
        let owner_id = match self.prop_controller.special_ids.grenade_owner_id {
            Some(owner_id) => owner_id,
            None => return Err(PropCollectionError::GrenadeOwnerIdNotSet),
        };
        match self.get_prop_from_ent(&owner_id, entity_id) {
            Ok(Variant::U32(prop)) => Ok(entity_handle_index(prop) as u32),
            Ok(_) => return Err(PropCollectionError::GrenadeOwnerIdPropIncorrectVariant),
            Err(e) => return Err(e),
        }
    }
    pub fn find_player_metadata(&self, entity_id: i32) -> Result<&PlayerMetaData, PropCollectionError> {
        match self.players.get(&entity_id) {
            Some(metadata) => Ok(metadata),
            None => Err(PropCollectionError::PlayerNotFound),
        }
    }
    pub fn find_thrower_steamid(&self, entity_id: &i32) -> Result<u64, PropCollectionError> {
        let owner_entid = self.find_owner_entid(entity_id)?;
        let metadata = self.find_player_metadata(owner_entid as i32)?;
        match metadata.steamid {
            Some(s) => Ok(s),
            // Watch out
            None => Ok(0),
        }
    }
    pub fn find_thrower_name(&self, entity_id: &i32) -> Result<String, PropCollectionError> {
        let owner_entid = self.find_owner_entid(entity_id)?;
        let metadata = self.find_player_metadata(owner_entid as i32)?;
        match &metadata.name {
            Some(s) => Ok(s.to_owned()),
            None => Err(PropCollectionError::PlayerMetaDataNameNone),
        }
    }

    pub fn collect_projectiles(&mut self) {
        if self.projectiles.is_empty() {
            return;
        }
        // Taken out so the lookups below can borrow names from self while pushing.
        let mut output = std::mem::take(&mut self.output);
        const FIXED: [u32; 8] = [STEAMID_ID, NAME_ID, TICK_ID, GRENADE_TYPE_ID, ENTITY_ID_ID, GRENADE_X, GRENADE_Y, GRENADE_Z];
        let extra: Vec<u32> = self.prop_controller.prop_infos.iter().map(|p| p.id).filter(|id| !FIXED.contains(id)).collect();
        for projectile_entid in &self.projectiles {
            let (grenade_type, kind) = match self.entities.get(*projectile_entid as usize) {
                Some(Some(ent)) => match self.cls_by_id.get(ent.cls_id as usize) {
                    Some(cls) => (cls.name.as_str(), self.projectile_class_kind(ent.cls_id as usize, &cls.name)),
                    None => continue,
                },
                _ => continue,
            };
            if !kind.always_collected && !self.parse_grenades {
                continue;
            }
            let Ok(owner_entid) = self.find_owner_entid(projectile_entid) else { continue };
            let Ok(metadata) = self.find_player_metadata(owner_entid as i32) else { continue };
            let Some(name) = metadata.name.as_deref() else { continue };
            // Watch out
            let steamid = metadata.steamid.unwrap_or(0);
            // Projectiles (and the fire) are the only ones with coordinates, others map to 0.0, map them to None as it is clearer.
            let (x, y, z) = if kind.has_coordinates {
                let x = self.collect_cell_coordinate_grenade(CoordinateAxis::X, projectile_entid).ok();
                let y = self.collect_cell_coordinate_grenade(CoordinateAxis::Y, projectile_entid).ok();
                let z = self.collect_cell_coordinate_grenade(CoordinateAxis::Z, projectile_entid).ok();
                (x, y, z)
            } else {
                (None, None, None)
            };
            // Names and types repeat over many rows: dictionary columns, no allocation per row.
            output.entry(GRENADE_TYPE_ID).or_insert_with(PropColumn::new_str_dict).push_str(Some(grenade_type));
            output.entry(NAME_ID).or_insert_with(PropColumn::new_str_dict).push_str(Some(name));
            output.entry(STEAMID_ID).or_insert_with(PropColumn::new).push(Some(Variant::U64(steamid)));
            output.entry(TICK_ID).or_insert_with(PropColumn::new).push(Some(Variant::I32(self.tick)));
            output.entry(ENTITY_ID_ID).or_insert_with(PropColumn::new).push(Some(Variant::I32(*projectile_entid)));
            output.entry(GRENADE_X).or_insert_with(PropColumn::new).push(x);
            output.entry(GRENADE_Y).or_insert_with(PropColumn::new).push(y);
            output.entry(GRENADE_Z).or_insert_with(PropColumn::new).push(z);
            // Extra requested props, from the grenade entity.
            for id in &extra {
                let prop = self.get_prop_from_ent(id, projectile_entid).ok();
                output.entry(*id).or_insert_with(PropColumn::new).push(prop);
            }
        }
        self.output = output;
    }

    /// What collect_projectiles does with a class, from its name; cached per class.
    fn projectile_class_kind(&self, cls_id: usize, name: &str) -> ProjectileClassKind {
        let mut cache = self.projectile_class_cache.borrow_mut();
        if cache.len() <= cls_id {
            cache.resize(cls_id + 1, None);
        }
        *cache[cls_id].get_or_insert_with(|| ProjectileClassKind {
            always_collected: name.contains("Projectile") || name == "CInferno",
            has_coordinates: name.contains("Project") || name == "CInferno",
        })
    }

    /// Weapons lying on the ground this tick: dropped on death, thrown with the drop key
    /// or never picked up. A weapon with an owner is held (parented to the player, its
    /// coordinates are relative) and is skipped. steamid/name refer to the previous owner
    /// (m_hPrevOwner): the player who dropped it, None if it never had one.
    pub fn collect_weapons(&mut self) {
        let owner_id = match self.prop_controller.special_ids.h_owner_entity {
            Some(id) => id,
            None => return,
        };
        for weapon_entid in &self.weapons {
            match self.get_prop_from_ent(&owner_id, weapon_entid) {
                Ok(Variant::U32(handle)) => {
                    if entity_handle_index(handle) != INVALID_ENTITY_ID {
                        continue;
                    }
                }
                Ok(_) => continue,
                // Owner never sent: the entity has been ownerless since it was created
                Err(_) => {}
            }
            let (steamid, name) = self.find_weapon_prev_owner(weapon_entid);
            let weapon_name = self.find_weapon_name_from_weapon_entity(weapon_entid).ok();
            let x = self.collect_cell_coordinate_grenade(CoordinateAxis::X, weapon_entid).ok();
            let y = self.collect_cell_coordinate_grenade(CoordinateAxis::Y, weapon_entid).ok();
            let z = self.collect_cell_coordinate_grenade(CoordinateAxis::Z, weapon_entid).ok();

            // Insert these always
            let pairs = vec![
                (WEAPON_ENTITY_NAME_ID, weapon_name),
                (STEAMID_ID, steamid.map(Variant::U64)),
                (NAME_ID, name.map(Variant::String)),
                (TICK_ID, Some(Variant::I32(self.tick))),
                (ENTITY_ID_ID, Some(Variant::I32(*weapon_entid))),
                (GRENADE_X, x),
                (GRENADE_Y, y),
                (GRENADE_Z, z),
            ];
            for pair in pairs {
                self.output.entry(pair.0).or_insert_with(|| PropColumn::new()).push(pair.1);
            }
            // Extra props are read from the weapon entity itself
            for prop_info in &self.prop_controller.prop_infos {
                if prop_info.id == STEAMID_ID
                    || prop_info.id == NAME_ID
                    || prop_info.id == TICK_ID
                    || prop_info.id == WEAPON_ENTITY_NAME_ID
                    || prop_info.id == ENTITY_ID_ID
                    || prop_info.id == GRENADE_X
                    || prop_info.id == GRENADE_Y
                    || prop_info.id == GRENADE_Z
                {
                    continue;
                }
                let prop = self.get_prop_from_ent(&prop_info.id, weapon_entid).ok();
                self.output.entry(prop_info.id).or_insert_with(|| PropColumn::new()).push(prop);
            }
        }
    }
    /// Player who held the weapon last (m_hPrevOwner), if it maps to a known player
    fn find_weapon_prev_owner(&self, entity_id: &i32) -> (Option<u64>, Option<String>) {
        let prev_owner_id = match self.prop_controller.special_ids.weapon_prev_owner {
            Some(id) => id,
            None => return (None, None),
        };
        let pawn_entid = match self.get_prop_from_ent(&prev_owner_id, entity_id) {
            Ok(Variant::U32(handle)) => entity_handle_index(handle),
            _ => return (None, None),
        };
        match self.find_player_metadata(pawn_entid) {
            Ok(metadata) => (metadata.steamid, metadata.name.clone()),
            Err(_) => (None, None),
        }
    }
    /// Weapon name read directly from a weapon entity (find_weapon_name goes through a player)
    fn find_weapon_name_from_weapon_entity(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let item_def_id = match self.prop_controller.special_ids.item_def {
            Some(x) => x,
            None => return Err(PropCollectionError::SpecialidsItemDefNotSet),
        };
        match self.get_prop_from_ent(&item_def_id, entity_id) {
            Ok(Variant::U32(def_idx)) => match WEAPINDICIES.get(&def_idx) {
                Some(v) => Ok(Variant::String(v.to_string())),
                None => Err(PropCollectionError::WeaponIdxMappingNotFound),
            },
            Ok(_) => Err(PropCollectionError::WeaponDefVariantWrongType),
            Err(e) => Err(e),
        }
    }
    fn find_weapon_name(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let item_def_id = match self.prop_controller.special_ids.item_def {
            Some(x) => x,
            None => return Err(PropCollectionError::SpecialidsItemDefNotSet),
        };
        match self.find_weapon_prop(&item_def_id, entity_id) {
            Ok(Variant::U32(def_idx)) => {
                match WEAPINDICIES.get(&def_idx) {
                    Some(v) => return Ok(Variant::String(v.to_string())),
                    None => return Err(PropCollectionError::WeaponIdxMappingNotFound),
                };
            }
            Ok(_) => return Err(PropCollectionError::WeaponDefVariantWrongType),
            Err(e) => Err(e),
        }
    }
    pub fn collect_cell_coordinate_player(&self, axis: CoordinateAxis, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let coordinate = match axis {
            CoordinateAxis::X => {
                let x_prop_id = match self.prop_controller.special_ids.cell_x_player {
                    Some(x) => x,
                    None => return Err(PropCollectionError::PlayerSpecialIDCellXMissing),
                };
                let x_offset_id = match self.prop_controller.special_ids.cell_x_offset_player {
                    Some(x) => x,
                    None => return Err(PropCollectionError::PlayerSpecialIDOffsetXMissing),
                };
                let offset = self.get_prop_from_ent(&x_offset_id, entity_id);
                let cell = self.get_prop_from_ent(&x_prop_id, entity_id);
                coord_from_cell(cell, offset)
            }
            CoordinateAxis::Y => {
                let y_prop_id = match self.prop_controller.special_ids.cell_y_player {
                    Some(y) => y,
                    None => return Err(PropCollectionError::PlayerSpecialIDCellYMissing),
                };
                let y_offset_id = match self.prop_controller.special_ids.cell_y_offset_player {
                    Some(y) => y,
                    None => return Err(PropCollectionError::PlayerSpecialIDOffsetYMissing),
                };
                let offset = self.get_prop_from_ent(&y_offset_id, entity_id);
                let cell = self.get_prop_from_ent(&y_prop_id, entity_id);
                coord_from_cell(cell, offset)
            }
            CoordinateAxis::Z => {
                let z_prop_id = match self.prop_controller.special_ids.cell_z_player {
                    Some(z) => z,
                    None => return Err(PropCollectionError::PlayerSpecialIDCellZMissing),
                };
                let z_offset_id = match self.prop_controller.special_ids.cell_z_offset_player {
                    Some(z) => z,
                    None => return Err(PropCollectionError::PlayerSpecialIDOffsetZMissing),
                };
                let offset = self.get_prop_from_ent(&z_offset_id, entity_id);
                let cell = self.get_prop_from_ent(&z_prop_id, entity_id);
                coord_from_cell(cell, offset)
            }
        };
        Ok(Variant::F32(coordinate?))
    }
    pub fn collect_cell_coordinate_grenade(&self, axis: CoordinateAxis, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        // Todo rename to be consistent with player special ids
        let coordinate = match axis {
            CoordinateAxis::X => {
                let x_prop_id = match self.prop_controller.special_ids.m_cell_x_grenade {
                    Some(x) => x,
                    None => return Err(PropCollectionError::GrenadeSpecialIDCellXMissing),
                };
                let x_offset_id = match self.prop_controller.special_ids.m_vec_x_grenade {
                    Some(x) => x,
                    None => return Err(PropCollectionError::GrenadeSpecialIDOffsetXMissing),
                };
                let offset = self.get_prop_from_ent(&x_offset_id, entity_id);
                let cell = self.get_prop_from_ent(&x_prop_id, entity_id);
                coord_from_cell(cell, offset)
            }
            CoordinateAxis::Y => {
                let y_prop_id = match self.prop_controller.special_ids.m_cell_y_grenade {
                    Some(y) => y,
                    None => return Err(PropCollectionError::GrenadeSpecialIDCellYMissing),
                };
                let y_offset_id = match self.prop_controller.special_ids.m_vec_y_grenade {
                    Some(y) => y,
                    None => return Err(PropCollectionError::GrenadeSpecialIDOffsetYMissing),
                };

                let offset = self.get_prop_from_ent(&y_offset_id, entity_id);
                let cell = self.get_prop_from_ent(&y_prop_id, entity_id);
                coord_from_cell(cell, offset)
            }
            CoordinateAxis::Z => {
                let z_prop_id = match self.prop_controller.special_ids.m_cell_z_grenade {
                    Some(z) => z,
                    None => return Err(PropCollectionError::GrenadeSpecialIDCellZMissing),
                };
                let z_offset_id = match self.prop_controller.special_ids.m_vec_z_grenade {
                    Some(z) => z,
                    None => return Err(PropCollectionError::GrenadeSpecialIDOffsetZMissing),
                };
                let offset = self.get_prop_from_ent(&z_offset_id, entity_id);
                let cell = self.get_prop_from_ent(&z_prop_id, entity_id);
                coord_from_cell(cell, offset)
            }
        };
        Ok(Variant::F32(coordinate?))
    }
    fn find_pitch_or_yaw(&self, entity_id: &i32, idx: usize) -> Result<Variant, PropCollectionError> {
        match self.prop_controller.special_ids.eye_angles {
            Some(prop_id) => match self.get_prop_from_ent(&prop_id, entity_id) {
                Ok(Variant::VecXYZ(v)) => return Ok(Variant::F32(v[idx])),
                Ok(_) => return Err(PropCollectionError::EyeAnglesWrongVariant),
                Err(e) => return Err(e),
            },
            None => Err(PropCollectionError::SpecialidsEyeAnglesNotSet),
        }
    }
    pub fn create_custom_prop(&self, prop_info: &PropInfo, entity_id: &i32, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        match prop_info.id {
            PLAYER_X_ID => self.collect_cell_coordinate_player(CoordinateAxis::X, entity_id),
            PLAYER_Y_ID => self.collect_cell_coordinate_player(CoordinateAxis::Y, entity_id),
            PLAYER_Z_ID => self.collect_cell_coordinate_player(CoordinateAxis::Z, entity_id),
            VELOCITY_ID => self.collect_velocity(player),
            VELOCITY_X_ID => self.collect_velocity_axis(player, CoordinateAxis::X),
            VELOCITY_Y_ID => self.collect_velocity_axis(player, CoordinateAxis::Y),
            VELOCITY_Z_ID => self.collect_velocity_axis(player, CoordinateAxis::Z),
            PITCH_ID => self.find_pitch_or_yaw(entity_id, 0),
            YAW_ID => self.find_pitch_or_yaw(entity_id, 1),
            WEAPON_NAME_ID => self.find_weapon_name(entity_id),
            WEAPON_SKIN_NAME => self.find_weapon_skin_from_player(entity_id),
            WEAPON_SKIN_ID => self.find_weapon_skin_id_from_player(entity_id),
            WEAPON_PAINT_SEED => self.find_skin_paint_seed(player),
            WEAPON_FLOAT => self.find_skin_float(player),
            WEAPON_STICKERS_ID => self.find_stickers_from_active_weapon(player),
            WEAPON_ORIGINGAL_OWNER_ID => self.find_weapon_original_owner(entity_id),
            INVENTORY_ID => self.find_my_inventory(entity_id),
            INVENTORY_AS_IDS_ID => self.find_my_inventory_as_ids(entity_id),
            INVENTORY_AS_IDS_BITMASK => self.find_my_inventory_as_bitmask(entity_id),
            ENTITY_ID_ID => Ok(Variant::I32(*entity_id)),
            IS_ALIVE_ID => self.find_is_alive(entity_id),
            USERID_ID => self.get_userid(player),
            IS_AIRBORNE_ID => self.find_is_airborne(player),
            STAMINA_ID => {
                let id = self.prop_controller.special_ids.stamina.ok_or(PropCollectionError::GetPropFromEntPropNotFound)?;
                self.get_prop_from_ent(&id, entity_id)
            }
            AGENT_SKIN_ID => self.find_agent_skin(player),
            USERCMD_INPUT_HISTORY_BASEID => self.get_prop_from_ent(&USERCMD_INPUT_HISTORY_BASEID, entity_id),
            USERCMD_SUBTICK_MOVES_BASEID => self.get_prop_from_ent(&USERCMD_SUBTICK_MOVES_BASEID, entity_id),
            GLOVE_PAINT_ID => self.find_glove_skin_id(entity_id),
            GLOVE_SKIN => self.find_glove_skin(entity_id),
            GLOVE_PAINT_SEED => self.find_glove_paint_seed(entity_id),
            GLOVE_PAINT_FLOAT => self.find_glove_paint_float(entity_id),
            _ => match prop_info.prop_name.as_str() {
                "CCSPlayerPawn.m_bSpottedByMask" => self.find_spotted(entity_id, prop_info),
                "CCSPlayerController.m_iCompTeammateColor" => self.find_player_color(player, prop_info),
                _ => Err(PropCollectionError::UnknownCustomPropName),
            },
        }
    }
    pub fn get_userid(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        for (_, st_player) in &self.stringtable_players {
            if player.steamid == Some(st_player.steamid) {
                return Ok(Variant::I32(st_player.userid));
            }
        }
        Err(PropCollectionError::UseridNotFound)
    }
    pub fn find_player_color(&self, player: &PlayerMetaData, prop_info: &PropInfo) -> Result<Variant, PropCollectionError> {
        if let Ok(Variant::I32(v)) = self.get_controller_prop(&prop_info.id, player) {
            let color = if let Some(col) = PLAYER_COLOR.get(&v) {
                col.to_string()
            } else {
                v.to_string()
            };
            return Ok(Variant::String(color));
        }
        Err(PropCollectionError::UseridNotFound)
    }
    pub fn find_is_airborne(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        if let Some(player_entity_id) = &player.player_entity_id {
            if let Some(id) = self.prop_controller.special_ids.is_airborn {
                if let Ok(Variant::U32(airborn_h)) = self.get_prop_from_ent(&id, &player_entity_id) {
                    return Ok(Variant::Bool(airborn_h == IS_AIRBORNE_CONST));
                }
            }
        }
        Ok(Variant::Bool(false))
    }
    pub fn find_skin_float(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        if let Some(player_entity_id) = &player.player_entity_id {
            return self.find_weapon_prop(&WEAPON_FLOAT, &player_entity_id);
        }
        Err(PropCollectionError::PlayerNotFound)
    }
    pub fn find_stickers_from_active_weapon(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        let p = match self.prop_controller.special_ids.active_weapon {
            Some(p) => p,
            None => return Err(PropCollectionError::SpecialidsActiveWeaponNotSet),
        };
        if let Some(eid) = player.player_entity_id {
            return match self.get_prop_from_ent(&p, &eid) {
                Ok(Variant::U32(weap_handle)) => {
                    // Could be more specific
                    let weapon_entity_id = entity_handle_index(weap_handle);
                    self.find_stickers(&weapon_entity_id)
                }
                Ok(_) => Err(PropCollectionError::WeaponHandleIncorrectVariant),
                Err(e) => Err(e),
            };
        }
        Err(PropCollectionError::PlayerNotFound)
    }

    pub fn find_stickers(&self, weapon_entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let mut stickers = vec![];
        // indicies 0..4 info about skin. 4..24 info about stickers. 5 MAX STICKERS (4 idx per sticker),
        for idx in (4..25).step_by(4) {
            let sticker_id_id = WEAPON_SKIN_ID + idx;
            let sticker_wear_id = WEAPON_SKIN_ID + idx + 1;
            let sticker_x = WEAPON_SKIN_ID + idx + 2;
            let sticker_y = WEAPON_SKIN_ID + idx + 3;
            if let Some(sticker) = self.find_sticker(weapon_entity_id, sticker_id_id, sticker_wear_id, sticker_x, sticker_y) {
                stickers.push(sticker);
            }
        }
        return Ok(Variant::Stickers(stickers));
    }
    fn find_sticker(&self, entity_id: &i32, sticker_id_id: u32, sticker_wear_id: u32, sticker_x: u32, sticker_y: u32) -> Option<Sticker> {
        let id = self.get_prop_from_ent(&sticker_id_id, entity_id);
        let wear = self.get_prop_from_ent(&sticker_wear_id, entity_id);
        let sticker_x = self.get_prop_from_ent(&sticker_x, entity_id);
        let sticker_y = self.get_prop_from_ent(&sticker_y, entity_id);
        if let (Ok(Variant::F32(id)), Ok(Variant::F32(wear)), Ok(Variant::F32(sticker_x)), Ok(Variant::F32(sticker_y))) = (id, wear, sticker_x, sticker_y) {
            return Some(Sticker {
                id: id.to_bits(),
                name: STICKER_ID_TO_NAME.get(&id.to_bits()).unwrap_or(&"unknown").to_string(),
                wear: if wear < 0.0000000 { 0.0 } else { wear },
                x: sticker_x,
                y: sticker_y,
            });
        }
        None
    }
    pub fn find_skin_paint_seed(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        if let Some(player_entity_id) = &player.player_entity_id {
            if let Ok(Variant::F32(f)) = self.find_weapon_prop(&WEAPON_PAINT_SEED, &player_entity_id) {
                return Ok(Variant::U32(f as u32));
            }
        }
        return Ok(Variant::U32(0));
    }
    pub fn find_agent_skin(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        let id = match self.prop_controller.special_ids.agent_skin_idx {
            Some(i) => i,
            None => return Err(PropCollectionError::AgentSpecialIdNotSet),
        };
        match self.get_controller_prop(&id, player) {
            Ok(Variant::U32(agent_id)) => match AGENTSMAP.get(&agent_id) {
                Some(agent) => return Ok(Variant::String(agent.to_string())),
                None => return Err(PropCollectionError::AgentIdNotFound),
            },
            Ok(_) => return Err(PropCollectionError::AgentIncorrectVariant),
            Err(_) => return Err(PropCollectionError::AgentPropNotFound),
        }
    }
    /// Velocity from the two most recent sampled rows of the player.
    ///
    /// Previously these rows were found by scanning the whole accumulated `output`
    /// backwards (`find_wanted_indicies` over the steamid column), which is why
    /// `event_with_velocity` had to disable tick filtering: the whole table was
    /// materialised so that the two rows would be adjacent ticks. They are now
    /// kept directly, one small record per player.
    pub fn collect_velocity(&self, player: &PlayerMetaData) -> Result<Variant, PropCollectionError> {
        if let Some(s) = player.steamid {
            let x = self.velocity_from_history(s, CoordinateAxis::X)?;
            let y = self.velocity_from_history(s, CoordinateAxis::Y)?;
            if let (Variant::F32(x), Variant::F32(y)) = (x, y) {
                return Ok(Variant::F32((f32::powi(x, 2) + f32::powi(y, 2)).sqrt()));
            }
        }
        return Err(PropCollectionError::PlayerNotFound);
    }

    /// Same formula as the old `velocity_from_indicies`: difference between the
    /// two most recent sampled positions, scaled by the tick rate.
    fn velocity_from_history(&self, steamid: u64, axis: CoordinateAxis) -> Result<Variant, PropCollectionError> {
        let h = self.velocity_history.get(&steamid).ok_or(PropCollectionError::VelocityNotFound)?;
        let (last, prev) = match (h.last, h.prev) {
            (Some(l), Some(p)) => (l, p),
            _ => return Err(PropCollectionError::VelocityNotFound),
        };
        let i = match axis {
            CoordinateAxis::X => 0,
            CoordinateAxis::Y => 1,
            CoordinateAxis::Z => 2,
        };
        Ok(Variant::F32((last[i] * 64.0) - (prev[i] * 64.0)))
    }

    /// Updates the history. Called exactly once per tick, at the end of the tick,
    /// and on ticks skipped by wanted_ticks as well -- otherwise consecutive entries
    /// would no longer be consecutive ticks and velocity would change. Players
    /// excluded by the prop-state filter get no entry on that tick, just as they get
    /// no row in collect_entities.
    pub fn update_velocity_history(&mut self) {
        // Same player selection as the main collection loop: wanted_players first,
        // then the per-player prop-state filter.
        let mut updates = Vec::with_capacity(self.players.len());
        'players: for (entity_id, player) in &self.players {
            let steamid = player.steamid.unwrap_or(0);
            if !self.wanted_players.is_empty() && !self.wanted_players.contains(&steamid) {
                continue;
            }
            for wanted_prop_state_info in &self.prop_controller.wanted_prop_state_infos {
                match self.find_prop(&wanted_prop_state_info.base, entity_id, player) {
                    Ok(prop) => {
                        if prop != wanted_prop_state_info.wanted_prop_state {
                            continue 'players;
                        }
                    }
                    Err(_e) => continue 'players,
                }
            }
            let x = self.collect_cell_coordinate_player(CoordinateAxis::X, entity_id);
            let y = self.collect_cell_coordinate_player(CoordinateAxis::Y, entity_id);
            let z = self.collect_cell_coordinate_player(CoordinateAxis::Z, entity_id);
            let xyz = match (x, y, z) {
                (Ok(Variant::F32(x)), Ok(Variant::F32(y)), Ok(Variant::F32(z))) => Some([x, y, z]),
                _ => None,
            };
            let pawn_lifetime_start = self.prop_controller.special_ids.pawn_lifetime_start.and_then(|id| match self.get_controller_prop(&id, player) {
                Ok(Variant::I32(start)) => Some(start),
                _ => None,
            });
            updates.push((steamid, xyz, pawn_lifetime_start));
        }
        for (steamid, xyz, pawn_lifetime_start) in updates {
            self.velocity_history.entry(steamid).or_default().push(self.tick, xyz, pawn_lifetime_start);
        }
    }
    fn collect_velocity_cached(&self, player: &PlayerMetaData, _indicies_cache: &mut Option<Vec<usize>>) -> Result<Variant, PropCollectionError> {
        // The index cache is no longer needed: the history lookup is already O(1).
        self.collect_velocity(player)
    }
    pub fn collect_velocity_axis(&self, player: &PlayerMetaData, axis: CoordinateAxis) -> Result<Variant, PropCollectionError> {
        if let Some(s) = player.steamid {
            return self.velocity_from_history(s, axis);
        }
        return Err(PropCollectionError::PlayerNotFound);
    }
    fn collect_velocity_axis_cached(
        &self,
        player: &PlayerMetaData,
        axis: CoordinateAxis,
        _indicies_cache: &mut Option<Vec<usize>>,
    ) -> Result<Variant, PropCollectionError> {
        self.collect_velocity_axis(player, axis)
    }
    pub fn find_is_alive(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        match self.prop_controller.special_ids.life_state {
            Some(id) => match self.get_prop_from_ent(&id, entity_id) {
                Ok(Variant::U32(0)) => return Ok(Variant::Bool(true)),
                Ok(_) => {}
                Err(_) => {}
            },
            None => {}
        }
        Ok(Variant::Bool(false))
    }
    pub fn find_spotted(&self, entity_id: &i32, prop_info: &PropInfo) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&prop_info.id, entity_id) {
            Ok(Variant::U32(mask)) => {
                return Ok(Variant::U64Vec(self.steamids_from_mask(mask)));
            }
            Ok(_) => return Err(PropCollectionError::SpottedIncorrectVariant),
            Err(e) => return Err(e),
        }
    }
    fn steamids_from_mask(&self, uid: u32) -> Vec<u64> {
        let mut steamids = vec![];
        for i in 0..16 {
            if (uid & (1 << i)) != 0 {
                if let Some(user) = self.find_user_by_controller_id((i + 1) as i32) {
                    steamids.push(user.steamid.unwrap_or(0))
                }
            }
        }
        steamids
    }
    pub fn find_my_inventory(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let mut names = vec![];
        let mut unique_eids = vec![];

        match self.find_is_alive(entity_id) {
            Ok(Variant::Bool(true)) => {}
            _ => return Ok(Variant::StringVec(vec![])),
        };
        let inventory_max_len = match self.get_prop_from_ent(&(MY_WEAPONS_OFFSET as u32), entity_id) {
            Ok(Variant::U32(p)) if p <= MAX_INVENTORY_LEN => p,
            _ => return Err(PropCollectionError::InventoryMaxNotFound),
        };
        for i in 1..inventory_max_len + 1 {
            let prop_id = MY_WEAPONS_OFFSET + i;
            match self.get_prop_from_ent(&(prop_id as u32), entity_id) {
                Err(_e) => {}
                Ok(Variant::U32(x)) => {
                    let eid = entity_handle_index(x);
                    // Sometimes multiple references to same eid?
                    if unique_eids.contains(&eid) {
                        continue;
                    }
                    unique_eids.push(eid);

                    if let Some(item_def_id) = &self.prop_controller.special_ids.item_def {
                        let res = match self.get_prop_from_ent(item_def_id, &eid) {
                            Err(_e) => continue,
                            Ok(def) => def,
                        };
                        self.insert_equipment_name(&mut names, res, entity_id);
                    }
                }
                _ => {}
            }
        }
        Ok(Variant::StringVec(names))
    }
    pub fn find_my_inventory_as_ids(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let mut names = vec![];
        let mut unique_eids = vec![];

        match self.find_is_alive(entity_id) {
            Ok(Variant::Bool(true)) => {}
            _ => return Ok(Variant::U32Vec(vec![])),
        };
        let inventory_max_len = match self.get_prop_from_ent(&(MY_WEAPONS_OFFSET as u32), entity_id) {
            Ok(Variant::U32(p)) if p <= MAX_INVENTORY_LEN => p,
            _ => return Err(PropCollectionError::InventoryMaxNotFound),
        };

        for i in 1..inventory_max_len + 1 {
            let prop_id = MY_WEAPONS_OFFSET + i;
            match self.get_prop_from_ent(&(prop_id as u32), entity_id) {
                Err(_e) => {}
                Ok(Variant::U32(x)) => {
                    let eid = entity_handle_index(x);
                    // Sometimes multiple references to same eid?
                    if unique_eids.contains(&eid) {
                        continue;
                    }
                    unique_eids.push(eid);
                    if let Some(item_def_id) = &self.prop_controller.special_ids.item_def {
                        let res = match self.get_prop_from_ent(item_def_id, &eid) {
                            Err(_e) => continue,
                            Ok(def) => def,
                        };
                        self.insert_equipment_id(&mut names, res, entity_id);
                    }
                }
                _ => {}
            }
        }
        Ok(Variant::U32Vec(names))
    }
    pub fn find_my_inventory_as_bitmask(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let mut bitmask = 0;
        let mut unique_eids = vec![];

        match self.find_is_alive(entity_id) {
            Ok(Variant::Bool(true)) => {}
            _ => return Ok(Variant::U64(0)),
        };
        let inventory_max_len = match self.get_prop_from_ent(&(MY_WEAPONS_OFFSET as u32), entity_id) {
            Ok(Variant::U32(p)) if p <= MAX_INVENTORY_LEN => p,
            _ => return Err(PropCollectionError::InventoryMaxNotFound),
        };

        for i in 1..inventory_max_len + 1 {
            let prop_id = MY_WEAPONS_OFFSET + i;
            match self.get_prop_from_ent(&(prop_id as u32), entity_id) {
                Err(_e) => {}
                Ok(Variant::U32(x)) => {
                    let eid = entity_handle_index(x);
                    // Sometimes multiple references to same eid?
                    if unique_eids.contains(&eid) {
                        continue;
                    }
                    unique_eids.push(eid);
                    if let Some(item_def_id) = &self.prop_controller.special_ids.item_def {
                        let res = match self.get_prop_from_ent(item_def_id, &eid) {
                            Err(_e) => continue,
                            Ok(def) => def,
                        };
                        self.insert_equipment_id_bitmask(&mut bitmask, res, entity_id);
                    }
                }
                _ => {}
            }
        }
        Ok(Variant::U64(bitmask))
    }

    fn insert_equipment_id_bitmask(&self, bitmask: &mut u64, res: Variant, player_entid: &i32) {
        if let Variant::U32(def_idx) = res {
            match WEAPINDICIES.get(&def_idx) {
                None => return,
                Some(weap_name) => {
                    match weap_name {
                        // Check how many flashbangs player has (only prop that works like this)
                        &"Flashbang" => {
                            if let Ok(Variant::U32(2)) = self.get_prop_from_ent(&GRENADE_AMMO_ID, player_entid) {
                                *bitmask |= 1 << def_idx;
                            }
                            *bitmask |= 1 << def_idx;
                        }
                        // c4 seems bugged. Find c4 entity and check owner from it.
                        &"C4 Explosive" => {
                            if let Some(c4_owner_id) = self.find_c4_owner() {
                                if *player_entid == c4_owner_id {
                                    *bitmask |= 1 << def_idx;
                                }
                            }
                        }
                        _ => {
                            *bitmask |= 1 << def_idx;
                        }
                    }
                }
            };
        }
    }
    fn insert_equipment_id(&self, names: &mut Vec<u32>, res: Variant, player_entid: &i32) {
        if let Variant::U32(def_idx) = res {
            match WEAPINDICIES.get(&def_idx) {
                None => return,
                Some(weap_name) => {
                    match weap_name {
                        // Check how many flashbangs player has (only prop that works like this)
                        &"Flashbang" => {
                            if let Ok(Variant::U32(2)) = self.get_prop_from_ent(&FLASHBANG_AMMO_ID, player_entid) {
                                names.push(def_idx);
                            }
                            names.push(def_idx);
                        }
                        // c4 seems bugged. Find c4 entity and check owner from it.
                        &"C4 Explosive" => {
                            if let Some(c4_owner_id) = self.find_c4_owner() {
                                if *player_entid == c4_owner_id {
                                    names.push(def_idx);
                                }
                            }
                        }
                        _ => {
                            names.push(def_idx);
                        }
                    }
                }
            };
        }
    }

    fn insert_equipment_name(&self, names: &mut Vec<String>, res: Variant, player_entid: &i32) {
        if let Variant::U32(def_idx) = res {
            match WEAPINDICIES.get(&def_idx) {
                None => return,
                Some(weap_name) => {
                    match weap_name {
                        // Check how many flashbangs player has (only prop that works like this)
                        &"Flashbang" => {
                            if let Ok(Variant::U32(2)) = self.get_prop_from_ent(&FLASHBANG_AMMO_ID, player_entid) {
                                names.push(weap_name.to_string());
                            }
                            names.push(weap_name.to_string());
                        }
                        // c4 seems bugged. Find c4 entity and check owner from it.
                        &"C4 Explosive" => {
                            if let Some(c4_owner_id) = self.find_c4_owner() {
                                if *player_entid == c4_owner_id {
                                    names.push(weap_name.to_string());
                                }
                            }
                        }
                        _ => {
                            names.push(weap_name.to_string());
                        }
                    }
                }
            };
        }
    }
    fn find_c4_owner(&self) -> Option<i32> {
        if let Some(c4ent) = self.c4_entity_id {
            if let Some(id) = self.prop_controller.special_ids.h_owner_entity {
                if let Ok(Variant::U32(u)) = self.get_prop_from_ent(&id, &c4ent) {
                    return Some(entity_handle_index(u));
                }
            }
        }
        None
    }
    pub fn find_weapon_original_owner(&self, entity_id: &i32) -> Result<Variant, PropCollectionError> {
        let low_id = match self.prop_controller.special_ids.orig_own_low {
            Some(id) => id,
            None => return Err(PropCollectionError::OriginalOwnerXuidIdLowNotSet),
        };
        let high_id = match self.prop_controller.special_ids.orig_own_high {
            Some(id) => id,
            None => return Err(PropCollectionError::OriginalOwnerXuidIdHighNotSet),
        };
        let low_bits = match self.find_weapon_prop(&low_id, entity_id) {
            Ok(Variant::U32(val)) => val,
            Ok(_) => return Err(PropCollectionError::OriginalOwnerXuidlowIncorrectVariant),
            Err(_e) => return Err(PropCollectionError::OriginalOwnerXuidLowNotFound),
        };
        let high_bits = match self.find_weapon_prop(&high_id, entity_id) {
            Ok(Variant::U32(val)) => val,
            Ok(_) => return Err(PropCollectionError::OriginalOwnerXuidHighIncorrectVariant),
            Err(_e) => return Err(PropCollectionError::OriginalOwnerXuidHighNotFound),
        };
        let combined = (high_bits as u64) << 32 | (low_bits as u64);
        Ok(Variant::String(combined.to_string()))
    }

    pub fn find_weapon_skin(&self, weapon_entity_id: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&WEAPON_SKIN_ID, weapon_entity_id) {
            Ok(Variant::F32(f)) => {
                // The value is stored as a float for some reason
                if f.fract() == 0.0 && f >= 0.0 {
                    let idx = f as u32;
                    match PAINTKITS.get(&idx) {
                        Some(kit) => Ok(Variant::String(kit.to_string())),
                        None => Err(PropCollectionError::WeaponSkinNoSkinMapping),
                    }
                } else {
                    return Err(PropCollectionError::WeaponSkinFloatConvertionError);
                }
            }
            Ok(_) => return Err(PropCollectionError::WeaponSkinIdxIncorrectVariant),
            Err(e) => return Err(e),
        }
    }
    pub fn find_weapon_skin_id_from_player(&self, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        let p = match self.prop_controller.special_ids.active_weapon {
            Some(p) => p,
            None => return Err(PropCollectionError::SpecialidsActiveWeaponNotSet),
        };
        return match self.get_prop_from_ent(&p, player_entid) {
            Ok(Variant::U32(weap_handle)) => {
                let weapon_entity_id = entity_handle_index(weap_handle);
                self.find_weapon_skin_id(&weapon_entity_id)
            }
            Ok(_) => Err(PropCollectionError::WeaponHandleIncorrectVariant),
            Err(e) => Err(e),
        };
    }
    pub fn find_weapon_skin_id(&self, weapon_entity_id: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&WEAPON_SKIN_ID, weapon_entity_id) {
            Ok(Variant::F32(f)) => {
                // The value is stored as a float for some reason
                if f.fract() == 0.0 && f >= 0.0 {
                    return Ok(Variant::U32(f as u32));
                } else {
                    return Err(PropCollectionError::WeaponSkinFloatConvertionError);
                }
            }
            Ok(_) => return Err(PropCollectionError::WeaponSkinIdxIncorrectVariant),
            Err(e) => return Err(e),
        }
    }
    pub fn find_weapon_skin_from_player(&self, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        let p = match self.prop_controller.special_ids.active_weapon {
            Some(p) => p,
            None => return Err(PropCollectionError::SpecialidsActiveWeaponNotSet),
        };
        return match self.get_prop_from_ent(&p, player_entid) {
            Ok(Variant::U32(weap_handle)) => {
                let weapon_entity_id = entity_handle_index(weap_handle);
                self.find_weapon_skin(&weapon_entity_id)
            }
            Ok(_) => Err(PropCollectionError::WeaponHandleIncorrectVariant),
            Err(e) => Err(e),
        };
    }
    pub fn find_glove_skin_id(&self, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&GLOVE_PAINT_ID, player_entid) {
            Ok(Variant::F32(f)) => {
                // The value is stored as a float for some reason
                if f.fract() == 0.0 && f >= 0.0 {
                    return Ok(Variant::U32(f as u32));
                } else {
                    return Err(PropCollectionError::GloveSkinFloatConvertionError);
                }
            }
            Ok(_) => return Err(PropCollectionError::GloveSkinIdxIncorrectVariant),
            Err(e) => return Err(e),
        }
    }

    pub fn find_glove_skin(&self, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&GLOVE_PAINT_ID, player_entid) {
            Ok(Variant::F32(f)) => {
                // The value is stored as a float for some reason
                if f.fract() == 0.0 && f >= 0.0 {
                    let idx = f as u32;
                    match PAINTKITS.get(&idx) {
                        Some(kit) => Ok(Variant::String(kit.to_string())),
                        None => Err(PropCollectionError::GloveSkinNoSkinMapping),
                    }
                } else {
                    return Err(PropCollectionError::GloveSkinFloatConvertionError);
                }
            }
            Ok(_) => return Err(PropCollectionError::GloveSkinIdxIncorrectVariant),
            Err(e) => return Err(e),
        }
    }

    pub fn find_glove_paint_seed(&self, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&GLOVE_PAINT_SEED, player_entid) {
            Ok(p) => Ok(p),
            Err(e) => return Err(e),
        }
    }

    pub fn find_glove_paint_float(&self, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        match self.get_prop_from_ent(&GLOVE_PAINT_FLOAT, player_entid) {
            Ok(p) => Ok(p),
            Err(e) => return Err(e),
        }
    }

    pub fn find_weapon_prop(&self, prop: &u32, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        let p = match self.prop_controller.special_ids.active_weapon {
            Some(p) => p,
            None => return Err(PropCollectionError::SpecialidsActiveWeaponNotSet),
        };
        match self.get_prop_from_ent(&p, player_entid) {
            Ok(Variant::U32(weap_handle)) => {
                // Could be more specific
                let weapon_entity_id = entity_handle_index(weap_handle);
                match self.get_prop_from_ent(&prop, &weapon_entity_id) {
                    Ok(p) => Ok(p),
                    Err(e) => match e {
                        PropCollectionError::GetPropFromEntEntityNotFound => Err(PropCollectionError::WeaponEntityNotFound),
                        PropCollectionError::GetPropFromEntPropNotFound => Err(PropCollectionError::WeaponEntityWantedPropNotFound),
                        _ => Err(e),
                    },
                }
            }
            Ok(_) => Err(PropCollectionError::WeaponHandleIncorrectVariant),
            Err(e) => Err(e),
        }
    }
    pub fn find_team_prop(&self, prop: &u32, player_entid: &i32) -> Result<Variant, PropCollectionError> {
        match self.prop_controller.special_ids.player_team_pointer {
            None => return Err(PropCollectionError::SpecialidsPlayerTeamPointerNotSet),
            Some(p) => {
                match self.get_prop_from_ent(&p, player_entid) {
                    Ok(Variant::U32(team_num)) => {
                        let team_entid = match team_num {
                            // 1 should be spectator
                            1 => self.teams.team1_entid,
                            2 => self.teams.team2_entid,
                            3 => self.teams.team3_entid,
                            _ => return Err(PropCollectionError::IllegalTeamValue),
                        };
                        // Get prop from team entity
                        match team_entid {
                            Some(eid) => return self.get_prop_from_ent(prop, &eid),
                            None => return Err(PropCollectionError::TeamEntityIdNotSet),
                        }
                    }
                    Ok(_) => Err(PropCollectionError::TeamNumIncorrectVariant),
                    Err(e) => Err(e),
                }
            }
        }
    }
    pub fn gather_extra_info(&mut self, entity_id: &i32, is_baseline: bool) -> Result<(), DemoParserError> {
        // Boring stuff.. function does some bookkeeping
        let entity = match self.entities.get(*entity_id as usize) {
            Some(Some(entity)) => entity,
            _ => return Err(DemoParserError::EntityNotFound),
        };
        if !(entity.entity_type == EntityType::PlayerController || entity.entity_type == EntityType::Team) {
            return Ok(());
        }
        if entity.entity_type == EntityType::Team && !is_baseline {
            if let Some(team_num_id) = self.prop_controller.special_ids.team_team_num {
                if let Ok(Variant::U32(t)) = self.get_prop_from_ent(&team_num_id, entity_id) {
                    match t {
                        1 => self.teams.team1_entid = Some(*entity_id),
                        2 => self.teams.team2_entid = Some(*entity_id),
                        3 => self.teams.team3_entid = Some(*entity_id),
                        _ => {}
                    }
                }
            }
        }
        if entity.entity_type == EntityType::PlayerController {
            let team_num = match self.prop_controller.special_ids.teamnum {
                Some(team_num_id) => match self.get_prop_from_ent(&team_num_id, entity_id) {
                    Ok(Variant::U32(team_num)) => Some(team_num),
                    Ok(_) => return Err(DemoParserError::IncorrectMetaDataProp),
                    Err(_) => None,
                },
                _ => None,
            };
            let name = match self.prop_controller.special_ids.player_name {
                Some(id) => match self.get_prop_from_ent(&id, entity_id) {
                    Ok(Variant::String(name)) => Some(name),
                    Ok(_) => return Err(DemoParserError::IncorrectMetaDataProp),
                    Err(_) => None,
                },
                _ => None,
            };
            let steamid = match self.prop_controller.special_ids.steamid {
                Some(id) => match self.get_prop_from_ent(&id, entity_id) {
                    Ok(Variant::U64(sid)) => Some(sid),
                    Ok(_) => return Err(DemoParserError::IncorrectMetaDataProp),
                    Err(_) => None,
                },
                _ => None,
            };
            let player_entid = match self.prop_controller.special_ids.player_pawn {
                Some(id) => match self.get_prop_from_ent(&id, entity_id) {
                    Ok(Variant::U32(handle)) => Some(entity_handle_index(handle)),
                    Ok(_) => return Err(DemoParserError::IncorrectMetaDataProp),
                    Err(_) => None,
                },
                _ => None,
            };
            if let Some(e) = player_entid {
                if e != PLAYER_ENTITY_HANDLE_MISSING && steamid != Some(0) && team_num != Some(SPECTATOR_TEAM_NUM) {
                    match self.should_remove(steamid) {
                        Some(eid) => {
                            self.players.remove(&eid);
                        }
                        None => {}
                    }
                    self.players.insert(
                        e,
                        PlayerMetaData {
                            name,
                            team_num,
                            player_entity_id: player_entid,
                            steamid,
                            controller_entid: Some(*entity_id),
                        },
                    );
                }
            }
        }
        Ok(())
    }
    pub fn should_remove(&self, steamid: Option<u64>) -> Option<i32> {
        for (entid, player) in &self.players {
            if player.steamid == steamid {
                return Some(*entid);
            }
        }
        None
    }
}

fn coord_from_cell(cell: Result<Variant, PropCollectionError>, offset: Result<Variant, PropCollectionError>) -> Result<f32, PropCollectionError> {
    // Both cell and offset are needed for calculation
    match (offset, cell) {
        (Ok(Variant::F32(offset)), Ok(Variant::U32(cell))) => {
            let cell_coord = ((cell as f32 * (1 << CELL_BITS) as f32) - MAX_COORD) as f32;
            Ok(cell_coord + offset)
        }
        (Err(_), Err(_)) => Err(PropCollectionError::CoordinateBothNone),
        (Ok(Variant::F32(_offset)), Err(_)) => Err(PropCollectionError::CoordinateCellNone),
        (Err(_), Ok(Variant::U32(_cell))) => Err(PropCollectionError::CoordinateOffsetNone),
        (_, _) => Err(PropCollectionError::CoordinateIncorrectTypes),
    }
}
#[derive(Debug, PartialEq)]
pub enum PropCollectionError {
    PlayerSpecialIDCellXMissing,
    PlayerSpecialIDCellYMissing,
    PlayerSpecialIDCellZMissing,
    PlayerSpecialIDOffsetXMissing,
    PlayerSpecialIDOffsetYMissing,
    PlayerSpecialIDOffsetZMissing,
    GrenadeSpecialIDCellXMissing,
    GrenadeSpecialIDCellYMissing,
    GrenadeSpecialIDCellZMissing,
    GrenadeSpecialIDOffsetXMissing,
    GrenadeSpecialIDOffsetYMissing,
    GrenadeSpecialIDOffsetZMissing,
    CoordinateOffsetNone,
    CoordinateCellNone,
    CoordinateIncorrectTypes,
    CoordinateBothNone,
    GrenadeOffsetVariantNone,
    PlayerMetaDataNameNone,
    ButtonsSpecialIDNone,
    ButtonsMapNoEntryFound,
    GetPropFromEntEntityNotFound,
    GetPropFromEntPropNotFound,
    ButtonMaskNotU64Variant,
    RulesEntityIdNotSet,
    ControllerEntityIdNotSet,
    SpecialidsEyeAnglesNotSet,
    SpecialidsItemDefNotSet,
    EyeAnglesWrongVariant,
    WeaponIdxMappingNotFound,
    WeaponDefVariantWrongType,
    SpecialidsPlayerTeamPointerNotSet,
    TeamNumIncorrectVariant,
    IllegalTeamValue,
    TeamEntityIdNotSet,
    GrenadeOwnerIdNotSet,
    GrenadeOwnerIdPropIncorrectVariant,
    PlayerNotFound,
    SpecialidsActiveWeaponNotSet,
    WeaponHandleIncorrectVariant,
    UnknownCustomPropName,
    UnknownCoordinateAxis,
    WeaponEntityNotFound,
    WeaponEntityWantedPropNotFound,
    WeaponSkinFloatConvertionError,
    WeaponSkinNoSkinMapping,
    WeaponSkinIdxIncorrectVariant,
    OriginalOwnerXuidIdLowNotSet,
    OriginalOwnerXuidIdHighNotSet,
    OriginalOwnerXuidLowNotFound,
    OriginalOwnerXuidHighNotFound,
    OriginalOwnerXuidlowIncorrectVariant,
    OriginalOwnerXuidHighIncorrectVariant,
    SpottedIncorrectVariant,
    VelocityNotFound,
    AgentIdNotFound,
    AgentIncorrectVariant,
    AgentPropNotFound,
    AgentSpecialIdNotSet,
    UseridNotFound,
    InventoryMaxNotFound,
    GloveSkinFloatConvertionError,
    GloveSkinIdxIncorrectVariant,
    GloveSkinNoSkinMapping,
}
impl std::error::Error for PropCollectionError {}
impl fmt::Display for PropCollectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    use crate::first_pass::parser_settings::{FirstPassParser, ParserInputs};
    use crate::second_pass::entities::{Entity, EntityType};
    use std::sync::Arc;

    /// The loop over m_hMyWeapons runs to its count, which is a plain varint in the file: with
    /// 2^32 - 2 the inventory of one player on one tick took over 10 seconds.
    #[test]
    fn implausible_weapon_count_is_not_looped_over() {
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
        first_pass.prop_controller.special_ids.life_state = Some(1);
        let mut parser = SecondPassParser::new(first_pass.create_first_pass_output().unwrap(), 0, false, None).unwrap();
        let mut set_count = |count: u32| {
            parser.entities[7] = Some(Entity {
                cls_id: 0,
                entity_id: 7,
                props: [(1, Variant::U32(0)), (MY_WEAPONS_OFFSET, Variant::U32(count))].into_iter().collect(),
                entity_type: EntityType::Normal,
            });
            (
                parser.find_my_inventory(&7),
                parser.find_my_inventory_as_ids(&7),
                parser.find_my_inventory_as_bitmask(&7),
            )
        };
        let (names, ids, bitmask) = set_count(u32::MAX - 1);
        assert_eq!(names, Err(PropCollectionError::InventoryMaxNotFound));
        assert_eq!(ids, Err(PropCollectionError::InventoryMaxNotFound));
        assert_eq!(bitmask, Err(PropCollectionError::InventoryMaxNotFound));

        let (names, ids, bitmask) = set_count(64);
        assert_eq!(names, Ok(Variant::StringVec(vec![])));
        assert_eq!(ids, Ok(Variant::U32Vec(vec![])));
        assert_eq!(bitmask, Ok(Variant::U64(0)));
    }
}

// Prop-state filtering (wanted_prop_states), checked against manually filtering
// an unfiltered parse of the same demo.
#[cfg(test)]
mod prop_state_tests {
    use crate::first_pass::parser_settings::ParserInputs;
    use crate::first_pass::prop_controller::*;
    use crate::parse_demo::{DemoOutput, Parser, ParsingMode};
    use crate::second_pass::parser_settings::create_huffman_lookup_table;
    use crate::second_pass::variants::{VarVec, Variant};
    use ahash::AHashMap;
    use memmap2::MmapOptions;
    use std::fs::File;

    const PLAYER: u64 = 76561198244754626;
    const ALIVE: &str = "CCSPlayerController.m_bPawnIsAlive";
    const BOMB_PLANTED: &str = "CCSGameRulesProxy.CCSGameRules.m_bBombPlanted";

    /// (tick, steamid, X as bits) for one row.
    type Row = (Option<i32>, Option<u64>, Option<u32>);

    fn parse(wanted_players: Vec<u64>, wanted_player_props: Vec<String>, wanted_prop_states: AHashMap<String, Variant>) -> DemoOutput {
        let huf = create_huffman_lookup_table();
        let settings = ParserInputs {
            wanted_players,
            real_name_to_og_name: AHashMap::default(),
            wanted_player_props,
            wanted_events: vec![],
            wanted_other_props: vec![],
            parse_ents: true,
            wanted_ticks: vec![],
            parse_projectiles: false,
            parse_grenades: false,
            parse_weapons: false,
            vector_props_as_lists: false,
            only_header: false,
            list_props: false,
            only_convars: false,
            huffman_lookup_table: &huf,
            order_by_steamid: false,
            wanted_prop_states,
            fallback_bytes: None,
        };
        let mut parser = Parser::new(settings, ParsingMode::ForceSingleThreaded);
        let file = File::open("test_demo.dem").unwrap();
        let mmap = unsafe { MmapOptions::new().map(&file).unwrap() };
        parser.parse_demo(&mmap).unwrap()
    }

    fn state(prop: &str) -> AHashMap<String, Variant> {
        let mut states = AHashMap::default();
        states.insert(prop.to_string(), Variant::Bool(true));
        states
    }

    fn col(output: &DemoOutput, id: u32) -> Option<&VarVec> {
        output.df.get(&id).and_then(|c| c.data.as_ref())
    }

    fn prop_id(output: &DemoOutput, name: &str) -> u32 {
        output
            .prop_controller
            .prop_infos
            .iter()
            .find(|p| p.prop_name == name)
            .map(|p| p.id)
            .unwrap_or_else(|| panic!("{name} not in prop_infos"))
    }

    /// Rows as (tick, steamid, X), sorted so the order players are visited in
    /// within a tick doesn't matter. With `only_where_true`, keeps only rows
    /// where that bool column is Some(true), i.e. filters manually.
    fn rows(output: &DemoOutput, only_where_true: Option<&str>) -> Vec<Row> {
        let (Some(VarVec::I32(ticks)), Some(VarVec::U64(steamids)), Some(VarVec::F32(xs))) =
            (col(output, TICK_ID), col(output, STEAMID_ID), col(output, PLAYER_X_ID))
        else {
            return vec![];
        };
        let keep = only_where_true.map(|name| match col(output, prop_id(output, name)) {
            Some(VarVec::Bool(v)) => v,
            _ => panic!("{name} column missing or not bool"),
        });
        let mut rows: Vec<Row> = (0..xs.len())
            .filter(|&i| keep.map_or(true, |k| k[i] == Some(true)))
            .map(|i| (ticks[i], steamids[i], xs[i].map(f32::to_bits)))
            .collect();
        rows.sort();
        rows
    }

    /// Parses once without a filter (state prop requested as a column, filtered
    /// manually) and once with the prop-state filter, and compares the rows.
    fn assert_filter_matches_manual(wanted_players: Vec<u64>, state_prop: &str) {
        let unfiltered = parse(wanted_players.clone(), vec!["X".to_string(), state_prop.to_string()], AHashMap::default());
        let filtered = parse(wanted_players, vec!["X".to_string()], state(state_prop));

        let expected = rows(&unfiltered, Some(state_prop));
        let actual = rows(&filtered, None);

        assert!(!expected.is_empty(), "unfiltered parse has no matching rows (missing tick/steamid/X columns?)");
        assert_eq!(actual.len(), expected.len(), "row count differs from manual filtering");
        assert!(actual == expected, "rows differ from manual filtering");
    }

    /// Game-wide state with one wanted player (restores the test from #209).
    #[test]
    fn prop_state_filter_game_rules_prop() {
        assert_filter_matches_manual(vec![PLAYER], BOMB_PLANTED);
    }

    /// Player state with all players: each player is filtered on their own state,
    /// and other players' states don't affect them.
    #[test]
    fn prop_state_filter_player_prop_all_players() {
        assert_filter_matches_manual(vec![], ALIVE);
    }

    /// Player state with one wanted player: players that weren't requested must
    /// not affect the wanted player's rows.
    #[test]
    fn prop_state_filter_player_prop_one_wanted_player() {
        assert_filter_matches_manual(vec![PLAYER], ALIVE);
    }

    /// Derived (custom) prop used only as a filter, not requested as a column:
    /// the fields it's computed from must still be decoded.
    #[test]
    fn prop_state_filter_derived_prop_not_requested() {
        assert_filter_matches_manual(vec![], "is_alive");
    }
}
