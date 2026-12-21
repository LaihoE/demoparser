use super::read_bits::Bitreader;
use super::read_bits::DemoParserError;
use crate::first_pass::parser_settings::needs_velocity;
use crate::first_pass::parser_settings::FirstPassParser;
use crate::first_pass::prop_controller::FLASHBANG_AMMO_ID;
use crate::first_pass::prop_controller::GRENADE_AMMO_ID;
use crate::first_pass::prop_controller::PropController;
use crate::first_pass::prop_controller::FLATTENED_VEC_MAX_LEN;
use crate::first_pass::prop_controller::GLOVE_PAINT_ID;
use crate::first_pass::prop_controller::ITEM_PURCHASE_COST;
use crate::first_pass::prop_controller::ITEM_PURCHASE_COUNT;
use crate::first_pass::prop_controller::ITEM_PURCHASE_DEF_IDX;
use crate::first_pass::prop_controller::ITEM_PURCHASE_HANDLE;
use crate::first_pass::prop_controller::ITEM_PURCHASE_NEW_DEF_IDX;
use crate::first_pass::prop_controller::MY_WEAPONS_OFFSET;
use crate::first_pass::prop_controller::WEAPON_SKIN_ID;
use crate::maps::BASETYPE_DECODERS;
use crate::second_pass::decoder::Decoder;
use crate::second_pass::decoder::Decoder::*;
use crate::second_pass::decoder::QfMapper;
use crate::second_pass::decoder::QuantalizedFloat;
use crate::second_pass::path_ops::FieldPath;
use ahash::AHashMap;
use csgoproto::CsvcMsgFlattenedSerializer;
use csgoproto::ProtoFlattenedSerializerFieldT;
use csgoproto::ProtoFlattenedSerializerT;
use lazy_static::lazy_static;
use prost::Message;
use regex::Regex;

lazy_static! {
    static ref RE: Regex = Regex::new(r"([^<\[\*]+)(<\s(.*)\s>)?(\*)?(\[(.*)\])?").unwrap();
}

// Majority of this file is implemented based on how clarity does it: https://github.com/skadistats/clarity
// Majority of this file is implemented based on how clarity does it: https://github.com/skadistats/clarity

#[derive(Debug, Clone)]
pub struct Serializer {
    pub name: String,
    pub fields: Vec<Field>,
}
#[derive(Debug, Clone, Copy)]
pub struct FieldInfo {
    pub decoder: Decoder,
    pub should_parse: bool,
    pub prop_id: u32,
    /// Element index when the update is one element of a collected array/vector
    /// (see ValueField::collect_vec); the whole list is kept under prop_id.
    pub vec_index: Option<u32>,
    /// The update is the element count of a collected vector.
    pub vec_size: bool,
    /// Collected elements are uint8 (Variant::Bytes).
    pub vec_bytes: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldCategory {
    Pointer,
    Vector,
    Array,
    Value,
}
#[derive(Debug, Clone)]
pub struct ConstructorField {
    pub var_name: String,
    pub var_type: String,
    pub send_node: String,
    pub serializer_name: Option<String>,
    /// Serializers a polymorphic pointer can point to besides its own (e.g. the game mode
    /// rules of deathmatch), in sendtable order.
    pub polymorphic_types: Vec<String>,
    pub encoder: String,
    pub encode_flags: i32,
    pub bitcount: i32,
    pub low_value: f32,
    pub high_value: f32,
    pub field_type: FieldType,

    pub decoder: Decoder,
    pub category: FieldCategory,
    pub field_enum_type: Option<Field>,
    pub serializer: Option<Serializer>,
    pub base_decoder: Option<Decoder>,
    pub child_decoder: Option<Decoder>,
}
impl<'a> FirstPassParser<'a> {
    pub fn parse_sendtable(&mut self) -> Result<(AHashMap<String, Serializer>, QfMapper, PropController), DemoParserError> {
        let tables = match &self.sendtable_message {
            Some(table) => table,
            None => return Err(DemoParserError::NoSendTableMessage),
        };

        let mut bitreader = Bitreader::new(tables.data());
        let n_bytes = bitreader.read_varint()?;
        let bytes = bitreader.read_n_bytes(n_bytes as usize)?;
        let serializer_msg = match CsvcMsgFlattenedSerializer::decode(bytes.as_slice()) {
            Ok(msg) => msg,
            Err(_) => return Err(DemoParserError::MalformedMessage),
        };
        // TODO MOVE
        if needs_velocity(&self.wanted_player_props) {
            let new_props = vec!["X".to_string(), "Y".to_string(), "Z".to_string()];
            for prop in new_props {
                if !self.wanted_player_props.contains(&prop) {
                    self.added_temp_props.push(prop.to_string());
                    self.wanted_player_props.push(prop.to_string());
                }
            }
        }
        let mut prop_controller = PropController::new(
            self.wanted_player_props.clone(),
            self.wanted_other_props.clone(),
            self.wanted_prop_states.clone(),
            self.real_name_to_og_name.clone(),
            needs_velocity(&self.wanted_player_props),
            &self.wanted_events,
            self.parse_projectiles,
            self.parse_weapons,
            self.vector_props_as_lists,
        );
        // Quantalized floats have their own helper struct
        let mut qf_mapper = QfMapper {
            idx: 0,
            map: AHashMap::default(),
        };
        let serializers = self.create_fields(&serializer_msg, &mut qf_mapper, &mut prop_controller)?;
        Ok((serializers, qf_mapper, prop_controller))
    }
    fn create_fields(
        &mut self,
        serializer_msg: &CsvcMsgFlattenedSerializer,
        qf_mapper: &mut QfMapper,
        prop_controller: &mut PropController,
    ) -> Result<AHashMap<String, Serializer>, DemoParserError> {
        let mut fields: Vec<Option<ConstructorField>> = vec![None; serializer_msg.fields.len()];
        let mut field_type_map = AHashMap::default();
        let mut serializers: AHashMap<String, Serializer> = AHashMap::default();

        // Creates fields
        for (idx, field) in fields.iter_mut().enumerate() {
            if let Some(f) = &serializer_msg.fields.get(idx) {
                *field = Some(self.generate_field_data(f, &serializer_msg, &mut field_type_map, qf_mapper)?);
            }
        }
        // Creates serializers
        for serializer in &serializer_msg.serializers {
            let mut ser = self.generate_serializer(&serializer, &mut fields, serializer_msg, &mut serializers)?;
            if ser.name.contains("Player")
                || ser.name.contains("Controller")
                || ser.name.contains("Team")
                || ser.name.contains("Weapon")
                || ser.name.contains("AK")
                || ser.name.contains("cell")
                || ser.name.contains("vec")
                || ser.name.contains("Projectile")
                || ser.name.contains("Knife")
                || ser.name.contains("CDEagle")
                || ser.name.contains("Rules")
                || ser.name.contains("C4")
                || ser.name.contains("Grenade")
                || ser.name.contains("Flash")
                || ser.name.contains("Molo")
                || ser.name.contains("Inc")
                || ser.name.contains("Infer")
            {
                // Assign id to each prop and other metadata things.
                // When collecting values we use the id as key.
                prop_controller.find_prop_name_paths(&mut ser);
            }
            serializers.insert(ser.name.clone(), ser);
        }
        // Related to prop collection
        prop_controller.set_custom_propinfos();
        Ok(serializers)
    }
    fn generate_serializer(
        &mut self,
        serializer_msg: &ProtoFlattenedSerializerT,
        field_data: &mut Vec<Option<ConstructorField>>,
        big: &CsvcMsgFlattenedSerializer,
        serializers: &AHashMap<String, Serializer>,
    ) -> Result<Serializer, DemoParserError> {
        let sid = match big.symbols.get(serializer_msg.serializer_name_sym() as usize) {
            Some(sid) => sid,
            None => return Err(DemoParserError::MalformedMessage),
        };

        // TODO
        // This loop could probably just be an iterator over serializer_msg.fields_index that returns
        // a Field::None by default but could also return whatever is the found field (which
        // currently overwrites the entry) and then collect that iterator into a vec
        let mut fields_this_ser: Vec<Field> = vec![Field::None; serializer_msg.fields_index.len()];
        for (idx, field_this_ser) in fields_this_ser.iter_mut().enumerate() {
            let fi = match serializer_msg.fields_index.get(idx) {
                Some(i) => *i as usize,
                None => continue,
            };

            let f = match field_data.get_mut(fi) {
                Some(Some(f)) => f,
                _ => continue,
            };

            if f.field_enum_type.is_none() {
                f.field_enum_type = Some(create_field(&sid, f, serializers, &mut self.qf_mapper)?)
            }
            if let Some(Some(f)) = &field_data.get(fi) {
                if let Some(field) = &f.field_enum_type {
                    *field_this_ser = field.clone()
                }
            }
        }

        Ok(Serializer {
            name: sid.clone(),
            fields: fields_this_ser,
        })
    }

    fn generate_field_data(
        &mut self,
        msg: &ProtoFlattenedSerializerFieldT,
        big: &CsvcMsgFlattenedSerializer,
        field_type_map: &mut AHashMap<String, FieldType>,
        qf_mapper: &mut QfMapper,
    ) -> Result<ConstructorField, DemoParserError> {
        let name = match big.symbols.get(msg.var_type_sym() as usize) {
            Some(name) => name,
            None => return Err(DemoParserError::MalformedMessage),
        };
        let ft = find_field_type(name, field_type_map)?;
        let mut field = field_from_msg(&msg, &big, ft.clone())?;

        field.category = find_category(&mut field);
        field.decoder = field.find_decoder(qf_mapper);

        match field.var_name.as_str() {
            "m_PredFloatVariables" | "m_OwnerOnlyPredNetFloatVariables" => field.decoder = NoscaleDecoder,
            "m_OwnerOnlyPredNetVectorVariables" | "m_PredVectorVariables" => field.decoder = VectorNoscaleDecoder,
            "m_pGameModeRules" => field.decoder = PolymorphicPointerDecoder,
            _ => {}
        };
        if field.encoder == "qangle_precise" {
            field.decoder = QanglePresDecoder;
        }
        // CS2 14197 (2026-11-11) sends 8-bit fields (uint8, int8, 8-bit enums, also inside
        // arrays and vectors) with the "fixed8" encoder: one raw byte instead of a varint.
        // Only the element decoder changes; vector lengths stay varints (VectorField always uses UnsignedDecoder).
        if field.encoder == "fixed8" {
            field.decoder = match field.decoder {
                SignedDecoder => Fixed8SignedDecoder,
                Unsigned64Decoder => Fixed8Unsigned64Decoder,
                _ => Fixed8Decoder,
            };
        }
        field.field_type = ft;
        Ok(field)
    }
}

// Design from https://github.com/skadistats/clarity
#[derive(Debug, Clone)]
pub enum Field {
    Array(ArrayField),
    Vector(VectorField),
    Serializer(SerializerField),
    Pointer(PointerField),
    Value(ValueField),
    None,
}

impl Field {
    #[inline(always)]
    pub fn get_inner(&self, idx: usize) -> Result<&Field, DemoParserError> {
        match self {
            Field::Array(inner) => Ok(&inner.field_enum),
            Field::Vector(inner) => Ok(&inner.field_enum),
            Field::Serializer(inner) => match inner.serializer.fields.get(idx) {
                Some(f) => Ok(f),
                None => Err(DemoParserError::IllegalPathOp),
            },
            Field::Pointer(inner) => match inner.serializer.fields.get(idx) {
                Some(f) => Ok(f),
                None => Err(DemoParserError::IllegalPathOp),
            },
            // Illegal
            Field::Value(_) => Err(DemoParserError::IllegalPathOp),
            Field::None => Err(DemoParserError::IllegalPathOp),
        }
    }
    #[inline(always)]
    pub fn get_inner_mut(&mut self, idx: usize) -> Result<&mut Field, DemoParserError> {
        match self {
            Field::Array(inner) => Ok(&mut inner.field_enum),
            Field::Vector(inner) => Ok(&mut inner.field_enum),
            Field::Serializer(inner) => match inner.serializer.fields.get_mut(idx) {
                Some(f) => Ok(f),
                None => Err(DemoParserError::IllegalPathOp),
            },
            Field::Pointer(inner) => match inner.serializer.fields.get_mut(idx) {
                Some(f) => Ok(f),
                None => Err(DemoParserError::IllegalPathOp),
            }, // Illegal
            Field::Value(_) => Err(DemoParserError::IllegalPathOp),
            Field::None => Err(DemoParserError::IllegalPathOp),
        }
    }
    #[inline(always)]
    pub fn get_decoder(&self) -> Option<Decoder> {
        match self {
            Field::Value(inner) => Some(inner.decoder),
            Field::Vector(_) => Some(UnsignedDecoder),
            Field::Pointer(inner) => Some(inner.decoder),
            // Illegal
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArrayField {
    pub field_enum: Box<Field>,
    pub length: usize,
    /// Base type of the elements ("uint8", "Vector", ...)
    pub element_base: String,
}
#[derive(Debug, Clone)]
pub struct VectorField {
    pub field_enum: Box<Field>,
    pub decoder: Decoder,
    /// Base type of the elements ("uint8", "CHandle", ...)
    pub element_base: String,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ValueField {
    pub decoder: Decoder,
    pub name: String,
    pub should_parse: bool,
    pub prop_id: u32,
    pub full_name: String,
    /// Position in the field path that holds the element index when this value is an
    /// element of an array or vector (None for plain values).
    pub vec_depth: Option<u8>,
    /// Keep every element of the array/vector as Variant::List instead of letting the
    /// elements overwrite each other. Only set for props the user asked for.
    pub collect_vec: bool,
    /// The collected elements are uint8: keep them as Variant::Bytes (compact) instead of a List.
    pub vec_bytes: bool,
}

#[derive(Debug, Clone)]
pub struct SerializerField {
    pub serializer: Serializer,
}
#[derive(Debug, Clone)]
pub struct PointerField {
    pub decoder: Decoder,
    pub serializer: Serializer,
    /// Other serializers a polymorphic pointer can point to. With the pointer comes a type
    /// index: 0 is `serializer`, i is `polymorphic_types[i - 1]`. Empty for normal pointers.
    pub polymorphic_types: Vec<Serializer>,
}

impl ArrayField {
    pub fn new(field_enum: Field, length: usize, element_base: String) -> ArrayField {
        ArrayField {
            field_enum: Box::new(field_enum),
            length,
            element_base,
        }
    }
}
impl PointerField {
    pub fn new(serializer: &Serializer, polymorphic_types: Vec<Serializer>) -> PointerField {
        let decoder = if !polymorphic_types.is_empty() || serializer.name == "CCSGameModeRules" {
            Decoder::PolymorphicPointerDecoder
        } else {
            Decoder::BooleanDecoder
        };
        PointerField {
            serializer: serializer.clone(),
            decoder,
            polymorphic_types,
        }
    }
    pub fn is_polymorphic(&self) -> bool {
        !self.polymorphic_types.is_empty()
    }
    /// Serializer for a type index read with the pointer.
    pub fn serializer_for(&self, type_index: u32) -> Result<&Serializer, DemoParserError> {
        match type_index {
            0 => Ok(&self.serializer),
            i => self.polymorphic_types.get(i as usize - 1).ok_or(DemoParserError::IllegalPathOp),
        }
    }
}
impl SerializerField {
    pub fn new(serializer: &Serializer) -> SerializerField {
        SerializerField {
            serializer: serializer.clone(),
        }
    }
}
impl ValueField {
    pub fn new(decoder: Decoder, name: &str) -> ValueField {
        ValueField {
            decoder,
            name: name.to_string(),
            prop_id: 0,
            should_parse: false,
            full_name: "".to_string() + name,
            vec_depth: None,
            collect_vec: false,
            vec_bytes: false,
        }
    }
}
impl VectorField {
    pub fn new(field_enum: Field, element_base: String) -> VectorField {
        VectorField {
            field_enum: Box::new(field_enum),
            decoder: UnsignedDecoder,
            element_base,
        }
    }
}
pub fn field_from_msg(
    field: &ProtoFlattenedSerializerFieldT,
    serializer_msg: &CsvcMsgFlattenedSerializer,
    ft: FieldType,
) -> Result<ConstructorField, DemoParserError> {
    let ser_name = match field.field_serializer_name_sym.is_some() {
        true => match serializer_msg.symbols.get(field.field_serializer_name_sym() as usize) {
            Some(entry) => Some(entry.clone()),
            None => return Err(DemoParserError::MalformedMessage),
        },
        false => None,
    };
    let enc_name = match field.var_encoder_sym.is_some() {
        true => match serializer_msg.symbols.get(field.var_encoder_sym() as usize) {
            Some(enc_name) => enc_name.to_owned(),
            None => return Err(DemoParserError::MalformedMessage),
        },
        false => "".to_string(),
    };
    let var_name = match serializer_msg.symbols.get(field.var_name_sym() as usize) {
        Some(entry) => entry.clone(),
        None => return Err(DemoParserError::MalformedMessage),
    };
    let var_type = match serializer_msg.symbols.get(field.var_type_sym() as usize) {
        Some(entry) => entry.clone(),
        None => return Err(DemoParserError::MalformedMessage),
    };
    let send_node = match serializer_msg.symbols.get(field.send_node_sym() as usize) {
        Some(entry) => entry.clone(),
        None => return Err(DemoParserError::MalformedMessage),
    };
    let mut polymorphic_types = Vec::with_capacity(field.polymorphic_types.len());
    for t in &field.polymorphic_types {
        match serializer_msg.symbols.get(t.polymorphic_field_serializer_name_sym() as usize) {
            Some(name) => polymorphic_types.push(name.clone()),
            None => return Err(DemoParserError::MalformedMessage),
        }
    }

    let f = ConstructorField {
        field_enum_type: None,
        bitcount: field.bit_count(),
        var_name,
        var_type,
        send_node,
        serializer_name: ser_name,
        polymorphic_types,
        encoder: enc_name,
        encode_flags: field.encode_flags(),
        low_value: field.low_value(),
        high_value: field.high_value(),

        field_type: ft,
        serializer: None,
        decoder: BaseDecoder,
        base_decoder: None,
        child_decoder: None,

        category: FieldCategory::Value,
    };

    Ok(f)
}
#[inline(always)]
pub fn find_field<'b>(fp: &FieldPath, ser: &'b Serializer) -> Result<&'b Field, DemoParserError> {
    let f = match ser.fields.get(fp.path[0] as usize) {
        Some(entry) => entry,
        None => return Err(DemoParserError::IllegalPathOp),
    };
    match fp.last {
        0 => Ok(f),
        1 => Ok(f.get_inner(fp.path[1] as usize)?),
        2 => Ok(f.get_inner(fp.path[1] as usize)?.get_inner(fp.path[2] as usize)?),
        3 => Ok(f
            .get_inner(fp.path[1] as usize)?
            .get_inner(fp.path[2] as usize)?
            .get_inner(fp.path[3] as usize)?),
        4 => Ok(f
            .get_inner(fp.path[1] as usize)?
            .get_inner(fp.path[2] as usize)?
            .get_inner(fp.path[3] as usize)?
            .get_inner(fp.path[4] as usize)?),
        5 => Ok(f
            .get_inner(fp.path[1] as usize)?
            .get_inner(fp.path[2] as usize)?
            .get_inner(fp.path[3] as usize)?
            .get_inner(fp.path[4] as usize)?
            .get_inner(fp.path[5] as usize)?),
        _ => return Err(DemoParserError::IllegalPathOp),
    }
}
/// Like `find_field`, but also says whether the field's parent is an Array or Vector. If so, the
/// last path index is just an element index: every sibling path with the same prefix resolves to
/// this same field (get_inner ignores the index for Array/Vector).
#[inline(always)]
pub fn find_field_with_parent<'b>(fp: &FieldPath, ser: &'b Serializer) -> Result<(&'b Field, bool), DemoParserError> {
    if fp.last > 5 {
        return Err(DemoParserError::IllegalPathOp);
    }
    let mut f = match ser.fields.get(fp.path[0] as usize) {
        Some(entry) => entry,
        None => return Err(DemoParserError::IllegalPathOp),
    };
    let mut parent_is_container = false;
    for i in 1..=fp.last as usize {
        parent_is_container = matches!(f, Field::Array(_) | Field::Vector(_));
        f = f.get_inner(fp.path[i] as usize)?;
    }
    Ok((f, parent_is_container))
}

/// The type an entity's polymorphic pointer currently points to: `path` is the path of the
/// pointer field, `type_index` the index sent with it (see `PointerField`).
#[derive(Debug, Clone, Copy)]
pub struct PolymorphicChoice {
    pub path: FieldPath,
    pub type_index: u32,
}

impl PolymorphicChoice {
    /// Records the type sent with the pointer at `path`; None (null pointer) forgets it.
    pub fn set(choices: &mut Vec<PolymorphicChoice>, path: &FieldPath, type_index: Option<u32>) {
        choices.retain(|c| !same_path(&c.path, path));
        if let Some(type_index) = type_index {
            choices.push(PolymorphicChoice { path: *path, type_index });
        }
    }
}

fn same_path(a: &FieldPath, b: &FieldPath) -> bool {
    a.last == b.last && a.path[..=a.last] == b.path[..=b.last]
}

/// `find_field_with_parent` for classes with polymorphic pointers: fields below such a pointer
/// are looked up in the serializer the entity's pointer currently points to.
pub fn find_field_polymorphic<'b>(fp: &FieldPath, ser: &'b Serializer, choices: &[PolymorphicChoice]) -> Result<(&'b Field, bool), DemoParserError> {
    if fp.last > 5 {
        return Err(DemoParserError::IllegalPathOp);
    }
    let mut f = match ser.fields.get(fp.path[0] as usize) {
        Some(entry) => entry,
        None => return Err(DemoParserError::IllegalPathOp),
    };
    let mut parent_is_container = false;
    for i in 1..=fp.last {
        parent_is_container = matches!(f, Field::Array(_) | Field::Vector(_));
        f = match f {
            Field::Pointer(p) if p.is_polymorphic() => {
                let type_index = choices
                    .iter()
                    .find(|c| c.path.last == i - 1 && c.path.path[..i] == fp.path[..i])
                    .map_or(0, |c| c.type_index);
                match p.serializer_for(type_index)?.fields.get(fp.path[i] as usize) {
                    Some(f) => f,
                    None => return Err(DemoParserError::IllegalPathOp),
                }
            }
            _ => f.get_inner(fp.path[i] as usize)?,
        };
    }
    Ok((f, parent_is_container))
}

/// Whether any field of the serializer (nested ones included) is a polymorphic pointer.
pub fn has_polymorphic_pointer(ser: &Serializer) -> bool {
    fn field_has(f: &Field) -> bool {
        match f {
            Field::Pointer(p) => p.is_polymorphic() || has_polymorphic_pointer(&p.serializer),
            Field::Serializer(s) => has_polymorphic_pointer(&s.serializer),
            Field::Array(a) => field_has(&a.field_enum),
            Field::Vector(v) => field_has(&v.field_enum),
            Field::Value(_) | Field::None => false,
        }
    }
    ser.fields.iter().any(field_has)
}

pub fn get_decoder_from_field(field: &Field) -> Result<Decoder, DemoParserError> {
    let decoder = match field {
        Field::Value(inner) => inner.decoder,
        Field::Vector(_) => UnsignedDecoder,
        Field::Pointer(inner) => inner.decoder,
        _ => return Err(DemoParserError::FieldNoDecoder),
    };
    Ok(decoder)
}

pub fn get_propinfo(field: &Field, path: &FieldPath) -> Option<FieldInfo> {
    let mut fi = match field {
        Field::Value(v) => FieldInfo {
            decoder: v.decoder,
            should_parse: v.should_parse,
            prop_id: v.prop_id,
            // Element of a collected array/vector: the path reaches the index position
            vec_index: match (v.collect_vec, v.vec_depth) {
                (true, Some(d)) if (d as usize) <= path.last => Some(path.path[d as usize] as u32),
                _ => None,
            },
            vec_size: false,
            vec_bytes: v.vec_bytes,
        },
        Field::Vector(v) => match field.get_inner(0) {
            Ok(Field::Value(inner)) => FieldInfo {
                decoder: v.decoder,
                should_parse: inner.should_parse,
                prop_id: inner.prop_id,
                vec_index: None,
                // Path stops at the vector itself: this update is its element count
                vec_size: inner.collect_vec && inner.vec_depth.map_or(false, |d| path.last + 1 == d as usize),
                vec_bytes: inner.vec_bytes,
            },
            _ => return None,
        },
        _ => return None,
    };

    // Flatten vector props
    if fi.prop_id == MY_WEAPONS_OFFSET {
        if path.last == 1 {
            // TODO
            // Why is this part here?
        } else {
            fi.prop_id = MY_WEAPONS_OFFSET + path.path[2] as u32 + 1;
        }
    }
    if fi.prop_id == WEAPON_SKIN_ID {
        fi.prop_id = WEAPON_SKIN_ID + path.path[1] as u32;
    }
    if fi.prop_id == GLOVE_PAINT_ID {
        fi.prop_id = GLOVE_PAINT_ID + path.path[1] as u32;
    }
    // index 14 seems to be for flashbang ammo...
    if fi.prop_id == GRENADE_AMMO_ID && path.path[2] == 14{
        fi.prop_id = FLASHBANG_AMMO_ID;
    }

    if path.path[1] != 1 {
        if fi.prop_id >= ITEM_PURCHASE_COUNT && fi.prop_id < ITEM_PURCHASE_COUNT + FLATTENED_VEC_MAX_LEN {
            fi.prop_id = ITEM_PURCHASE_COUNT + path.path[2] as u32;
        }
        if fi.prop_id >= ITEM_PURCHASE_DEF_IDX && fi.prop_id < ITEM_PURCHASE_DEF_IDX + FLATTENED_VEC_MAX_LEN {
            fi.prop_id = ITEM_PURCHASE_DEF_IDX + path.path[2] as u32;
        }
        if fi.prop_id >= ITEM_PURCHASE_COST && fi.prop_id < ITEM_PURCHASE_COST + FLATTENED_VEC_MAX_LEN {
            fi.prop_id = ITEM_PURCHASE_COST + path.path[2] as u32;
        }
        if fi.prop_id >= ITEM_PURCHASE_HANDLE && fi.prop_id < ITEM_PURCHASE_HANDLE + FLATTENED_VEC_MAX_LEN {
            fi.prop_id = ITEM_PURCHASE_HANDLE + path.path[2] as u32;
        }
        if fi.prop_id >= ITEM_PURCHASE_NEW_DEF_IDX && fi.prop_id < ITEM_PURCHASE_NEW_DEF_IDX + FLATTENED_VEC_MAX_LEN {
            fi.prop_id = ITEM_PURCHASE_NEW_DEF_IDX + path.path[2] as u32;
        }
    }
    return Some(fi);
}

fn create_field(
    _sid: &String,
    fd: &mut ConstructorField,
    serializers: &AHashMap<String, Serializer>,
    _qf_mapper: &mut QfMapper,
) -> Result<Field, DemoParserError> {
    let element_type = match fd.category {
        FieldCategory::Array => fd.field_type.element_type.clone(),
        FieldCategory::Vector => fd.field_type.generic_type.clone(),
        _ => Some(Box::new(fd.field_type.clone())),
    };

    let element_field = match fd.serializer_name.as_ref() {
        Some(name) => {
            let ser = match serializers.get(name.as_str()) {
                Some(ser) => ser,
                None => return Err(DemoParserError::MalformedMessage),
            };
            if fd.category == FieldCategory::Pointer {
                let mut polymorphic_types = Vec::with_capacity(fd.polymorphic_types.len());
                for name in &fd.polymorphic_types {
                    match serializers.get(name.as_str()) {
                        Some(ser) => polymorphic_types.push(ser.clone()),
                        None => return Err(DemoParserError::MalformedMessage),
                    }
                }
                Field::Pointer(PointerField::new(ser, polymorphic_types))
            } else {
                Field::Serializer(SerializerField::new(ser))
            }
        }
        None => Field::Value(ValueField::new(fd.decoder, &fd.var_name)),
    };

    let element_base = element_type.as_ref().map(|t| t.base_type.clone()).unwrap_or_default();
    let element_field = match fd.category {
        FieldCategory::Array => Field::Array(ArrayField::new(element_field, fd.field_type.count.unwrap_or(0) as usize, element_base)),
        FieldCategory::Vector => Field::Vector(VectorField::new(element_field, element_base)),
        _ => return Ok(element_field),
    };
    Ok(element_field)
}

fn find_field_type(name: &str, field_type_map: &mut AHashMap<String, FieldType>) -> Result<FieldType, DemoParserError> {
    let captures = match RE.captures(name) {
        Some(captures) => captures,
        None => return Err(DemoParserError::MalformedMessage),
    };
    let base_type = match captures.get(1) {
        Some(s) => s.as_str().to_owned(),
        None => "".to_string(),
    };

    let pointer = match captures.get(4) {
        Some(s) => {
            if s.as_str() == "*" {
                true
            } else {
                if POINTER_TYPES.contains(&name) {
                    true
                } else {
                    false
                }
            }
        }
        None => {
            if POINTER_TYPES.contains(&name) {
                true
            } else {
                false
            }
        }
    };

    let mut ft = FieldType {
        base_type,
        pointer,
        generic_type: None,
        count: None,
        element_type: None,
    };

    ft.generic_type = match captures.get(3) {
        Some(generic) => Some(Box::new(find_field_type(generic.as_str(), field_type_map)?)),
        None => None,
    };
    ft.count = match captures.get(6) {
        Some(n) => Some(n.as_str().parse::<i32>().unwrap_or(0)),
        None => None,
    };
    if ft.count.is_some() {
        ft.element_type = Some(Box::new(for_string(field_type_map, to_string(&ft, true))?));
    }
    return Ok(ft);
}

impl ConstructorField {
    pub fn find_decoder(&self, qf_map: &mut QfMapper) -> Decoder {
        if self.var_name == "m_iClip1" {
            return Decoder::AmmoDecoder;
        }
        let dec = match BASETYPE_DECODERS.get(&self.field_type.base_type) {
            Some(decoder) => decoder.clone(),
            None => {
                let name = if let Some(generic_type) = &self.field_type.generic_type {
                    generic_type.base_type.as_str()
                } else {
                    &self.field_type.base_type
                };
                let dc = match name {
                    "float32" => self.find_float_decoder(qf_map),
                    "Vector" => self.find_vector_type(3, qf_map),
                    "Vector2D" => self.find_vector_type(2, qf_map),
                    "VectorWS" => self.find_vector_type(3, qf_map),
                    "Vector4D" => self.find_vector_type(4, qf_map),
                    "uint64" => self.find_uint_decoder(),
                    "QAngle" => self.find_qangle_decoder(),
                    "CHandle" => UnsignedDecoder,
                    "CNetworkedQuantizedFloat" => self.find_float_decoder(qf_map),
                    "CStrongHandle" => self.find_uint_decoder(),
                    "CEntityHandle" => self.find_uint_decoder(),
                    "ResourceId_t" => self.find_uint_decoder(),
                    _ => {
                        let name = if let Some(generic_type) = &self.field_type.generic_type {
                            generic_type.base_type.as_str()
                        } else {
                            &self.field_type.base_type
                        };
                        let dec = match BASETYPE_DECODERS.get(name) {
                            Some(d) => d.clone(),
                            None => Decoder::UnsignedDecoder,
                        };
                        dec
                    }
                };
                dc
            }
        };
        dec
    }
    pub fn find_qangle_decoder(&self) -> Decoder {
        match self.var_name.as_str() {
            "m_angEyeAngles" => Decoder::QanglePitchYawDecoder,
            _ => {
                if self.bitcount != 0 {
                    Decoder::Qangle3Decoder(self.bitcount as u8)
                } else {
                    Decoder::QangleVarDecoder
                }
            }
        }
    }
    pub fn find_float_decoder(&self, qf_map: &mut QfMapper) -> Decoder {
        match self.var_name.as_str() {
            "m_flSimulationTime" => return Decoder::FloatSimulationTimeDecoder,
            "m_flAnimTime" => return Decoder::FloatSimulationTimeDecoder,
            _ => {}
        }
        match self.encoder.as_str() {
            "coord" => Decoder::FloatCoordDecoder,
            "m_flSimulationTime" => Decoder::FloatSimulationTimeDecoder,
            _ => {
                if self.bitcount <= 0 || self.bitcount >= 32 {
                    return Decoder::NoscaleDecoder;
                } else {
                    let qf = QuantalizedFloat::new(self.bitcount as u32, Some(self.encode_flags), Some(self.low_value), Some(self.high_value));
                    let idx = qf_map.idx;
                    qf_map.map.insert(idx, qf);
                    qf_map.idx += 1;
                    return Decoder::QuantalizedFloatDecoder(idx as u8);
                }
            }
        }
    }

    pub fn find_uint_decoder(&self) -> Decoder {
        match self.encoder.as_str() {
            "fixed64" => Decoder::Fixed64Decoder,
            _ => Decoder::Unsigned64Decoder,
        }
    }
    pub fn find_vector_type(&self, n: u32, qf_map: &mut QfMapper) -> Decoder {
        if n == 3 && self.encoder == "normal" {
            return Decoder::VectorNormalDecoder;
        }
        let float_type = self.find_float_decoder(qf_map);
        match float_type {
            NoscaleDecoder => return VectorNoscaleDecoder,
            FloatCoordDecoder => return VectorFloatCoordDecoder,
            // This one should not happen
            _ => return Decoder::VectorNormalDecoder,
        }
    }
}

pub fn find_category(field: &mut ConstructorField) -> FieldCategory {
    if is_pointer(&field) {
        return FieldCategory::Pointer;
    }
    if is_vector(&field) {
        return FieldCategory::Vector;
    }
    if is_array(&field) {
        return FieldCategory::Array;
    }
    FieldCategory::Value
}
pub fn is_pointer(field: &ConstructorField) -> bool {
    if field.field_type.pointer {
        return true;
    }

    matches!(
        field.field_type.base_type.as_str(),
        "CBodyComponent" | "CLightComponent" | "CPhysicsComponent" | "CRenderComponent" | "CPlayerLocalData"
    )
}
pub fn is_vector(field: &ConstructorField) -> bool {
    if field.serializer_name.is_some() {
        return true;
    }

    matches!(field.field_type.base_type.as_str(), "CUtlVector" | "CNetworkUtlVectorBase")
}
pub fn is_array(field: &ConstructorField) -> bool {
    if field.field_type.count.is_some() {
        if field.field_type.base_type != "char" {
            return true;
        }
    }
    false
}
fn for_string(field_type_map: &mut AHashMap<String, FieldType>, field_type_string: String) -> Result<FieldType, DemoParserError> {
    match field_type_map.get(&field_type_string) {
        Some(s) => return Ok(s.clone()),
        None => {
            let result = find_field_type(&field_type_string, field_type_map)?;
            field_type_map.insert(field_type_string, result.clone());
            Ok(result.clone())
        }
    }
}
fn to_string(ft: &FieldType, omit_count: bool) -> String {
    // Function is rarely called
    let mut s = "".to_string();

    s = s + &ft.base_type;

    if let Some(gt) = &ft.generic_type {
        s += "< ";
        s += &to_string(&gt, true);
        s += "< ";
    }
    if ft.pointer {
        s += "*";
    }
    if !omit_count && ft.count.is_some() {
        if let Some(c) = ft.count {
            s += "[";
            s += &c.to_string();
            s += "]";
        }
    }
    s
}
pub const POINTER_TYPES: &'static [&'static str] = &["CBodyComponent", "CLightComponent", "CPhysicsComponent", "CRenderComponent", "CPlayerLocalData"];
#[derive(Debug, Clone)]
pub struct FieldType {
    pub base_type: String,
    pub generic_type: Option<Box<FieldType>>,
    pub pointer: bool,
    pub count: Option<i32>,
    pub element_type: Option<Box<FieldType>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoder_for(var_type: &str, encoder: &str) -> Decoder {
        let mut field_type_map = AHashMap::default();
        let field = ConstructorField {
            field_enum_type: None,
            bitcount: 0,
            var_name: "m_primaryGraphId".to_string(),
            var_type: var_type.to_string(),
            send_node: "".to_string(),
            serializer_name: None,
            polymorphic_types: vec![],
            encoder: encoder.to_string(),
            encode_flags: 0,
            low_value: 0.0,
            high_value: 0.0,
            field_type: find_field_type(var_type, &mut field_type_map).unwrap(),
            serializer: None,
            decoder: BaseDecoder,
            base_decoder: None,
            child_decoder: None,
            category: FieldCategory::Value,
        };
        let mut qf_map = QfMapper { idx: 0, map: AHashMap::default() };
        field.find_decoder(&mut qf_map)
    }

    /// ResourceId_t is a 64-bit resource hash (CDynamicProp's m_primaryGraphId). Read as a
    /// 32-bit varint (at most 5 bytes), a hash above 35 bits leaves its last bytes to be read
    /// as the next fields, and the entity stream goes out of step (EntityNotFound).
    #[test]
    fn resource_id_is_decoded_as_64_bit() {
        assert_eq!(decoder_for("ResourceId_t", ""), Unsigned64Decoder);
        assert_eq!(decoder_for("ResourceId_t", "fixed64"), Fixed64Decoder);
    }
}
