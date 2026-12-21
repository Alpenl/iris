//! Exact-shape serializer used by decode_exact to reject unknown keys in internally-tagged enums.

use super::BorrowedKey;
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
use std::borrow::Cow;
use std::fmt;

const SCALAR: u32 = 0;

#[derive(Clone, Copy)]
pub(super) enum ShapeNode {
    Scalar,
    Seq { start: u32, len: u32 },
    Map { start: u32, len: u32 },
}

pub(super) struct ShapeArena<'de> {
    nodes: Vec<ShapeNode>,
    seq_elems: Vec<u32>,
    map_entries: Vec<(Cow<'de, str>, u32)>,
}

impl<'de> ShapeArena<'de> {
    pub(super) fn parse(bytes: &'de [u8]) -> Result<(Self, u32), serde_json::Error> {
        let mut arena = Self {
            nodes: vec![ShapeNode::Scalar],
            seq_elems: Vec::new(),
            map_entries: Vec::new(),
        };
        let mut d = serde_json::Deserializer::from_slice(bytes);
        let root = ShapeSeed(&mut arena).deserialize(&mut d)?;
        d.end()?;
        Ok((arena, root))
    }

    fn node(&self, id: u32) -> ShapeNode {
        self.nodes[id as usize]
    }

    fn seq_slice(&self, start: u32, len: u32) -> &[u32] {
        let s = start as usize;
        &self.seq_elems[s..s + len as usize]
    }

    fn map_slice(&self, start: u32, len: u32) -> &[(Cow<'de, str>, u32)] {
        let s = start as usize;
        &self.map_entries[s..s + len as usize]
    }
}

struct ShapeSeed<'a, 'de>(&'a mut ShapeArena<'de>);

impl<'de> DeserializeSeed<'de> for ShapeSeed<'_, 'de> {
    type Value = u32;

    fn deserialize<D: serde::de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ShapeSeed<'_, 'de> {
    type Value = u32;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON shape")
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<u32, E> {
        Ok(SCALAR)
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<u32, E> {
        Ok(SCALAR)
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<u32, E> {
        Ok(SCALAR)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<u32, E> {
        Ok(SCALAR)
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<u32, E> {
        Ok(SCALAR)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<u32, E> {
        Ok(SCALAR)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u32, A::Error> {
        let mut inline = [0u32; 8];
        let mut inline_len = 0usize;
        let mut spilled: Vec<u32> = Vec::new();
        while let Some(child) = seq.next_element_seed(ShapeSeed(self.0))? {
            if spilled.is_empty() && inline_len < inline.len() {
                inline[inline_len] = child;
                inline_len += 1;
            } else {
                if spilled.is_empty() {
                    spilled.reserve(16);
                    spilled.extend_from_slice(&inline[..inline_len]);
                }
                spilled.push(child);
            }
        }
        let start = self.0.seq_elems.len() as u32;
        let len = if spilled.is_empty() {
            self.0.seq_elems.extend_from_slice(&inline[..inline_len]);
            inline_len as u32
        } else {
            let n = spilled.len() as u32;
            self.0.seq_elems.extend_from_slice(&spilled);
            n
        };
        let id = self.0.nodes.len() as u32;
        self.0.nodes.push(ShapeNode::Seq { start, len });
        Ok(id)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u32, A::Error> {
        let mut inline: [(Cow<'de, str>, u32); 8] = [const { (Cow::Borrowed(""), 0) }; 8];
        let mut inline_len = 0usize;
        let mut spilled: Vec<(Cow<'de, str>, u32)> = Vec::new();
        while let Some(key) = map.next_key::<BorrowedKey<'de>>()? {
            let child = map.next_value_seed(ShapeSeed(self.0))?;
            if spilled.is_empty() && inline_len < inline.len() {
                inline[inline_len] = (key.0, child);
                inline_len += 1;
            } else {
                if spilled.is_empty() {
                    spilled.reserve(16);
                    for slot in inline[..inline_len].iter_mut() {
                        spilled.push(std::mem::replace(slot, (Cow::Borrowed(""), 0)));
                    }
                }
                spilled.push((key.0, child));
            }
        }
        let start = self.0.map_entries.len() as u32;
        let len = if spilled.is_empty() {
            for slot in inline[..inline_len].iter_mut() {
                self.0
                    .map_entries
                    .push(std::mem::replace(slot, (Cow::Borrowed(""), 0)));
            }
            inline_len as u32
        } else {
            let n = spilled.len() as u32;
            self.0.map_entries.extend(spilled);
            n
        };
        let id = self.0.nodes.len() as u32;
        self.0.nodes.push(ShapeNode::Map { start, len });
        Ok(id)
    }
}

#[derive(Debug)]
pub(super) struct ExactError;

impl fmt::Display for ExactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("exact JSON shape mismatch")
    }
}

impl std::error::Error for ExactError {}

impl ser::Error for ExactError {
    fn custom<T: fmt::Display>(_msg: T) -> Self {
        Self
    }
}

/// Validates that a defaulted or unmatched value serializes cleanly (matching `serde_json::to_value`).
#[derive(Clone, Copy)]
pub(super) struct SinkSerializer;

macro_rules! sink_scalars {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method(self, _: $ty) -> Result<(), ExactError> {
                Ok(())
            }
        )*
    };
}

impl Serializer for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    sink_scalars!(
        serialize_bool(bool),
        serialize_i8(i8),
        serialize_i16(i16),
        serialize_i32(i32),
        serialize_i64(i64),
        serialize_i128(i128),
        serialize_u8(u8),
        serialize_u16(u16),
        serialize_u32(u32),
        serialize_u64(u64),
        serialize_u128(u128),
        serialize_f32(f32),
        serialize_f64(f64),
        serialize_char(char),
        serialize_str(&str),
        serialize_bytes(&[u8]),
    );

    fn serialize_none(self) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<(), ExactError> {
        v.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        v.serialize(self)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self, ExactError> {
        Ok(self)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self, ExactError> {
        Ok(self)
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self, ExactError> {
        Ok(self)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self, ExactError> {
        Ok(self)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self, ExactError> {
        Ok(self)
    }
    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self, ExactError> {
        Ok(self)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self, ExactError> {
        Ok(self)
    }
}

impl SerializeSeq for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

impl SerializeTuple for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

impl SerializeTupleStruct for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

impl SerializeTupleVariant for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

impl SerializeMap for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), ExactError> {
        key.serialize(MapKeySink)
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

impl SerializeStruct for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

impl SerializeStructVariant for SinkSerializer {
    type Ok = ();
    type Error = ExactError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        v.serialize(*self)
    }
    fn end(self) -> Result<(), ExactError> {
        Ok(())
    }
}

struct MapKeySink;

impl Serializer for MapKeySink {
    type Ok = ();
    type Error = ExactError;
    type SerializeSeq = ser::Impossible<(), ExactError>;
    type SerializeTuple = ser::Impossible<(), ExactError>;
    type SerializeTupleStruct = ser::Impossible<(), ExactError>;
    type SerializeTupleVariant = ser::Impossible<(), ExactError>;
    type SerializeMap = ser::Impossible<(), ExactError>;
    type SerializeStruct = ser::Impossible<(), ExactError>;
    type SerializeStructVariant = ser::Impossible<(), ExactError>;

    fn serialize_bool(self, _: bool) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_i8(self, _: i8) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_i16(self, _: i16) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_i32(self, _: i32) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_i64(self, _: i64) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_i128(self, _: i128) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_u8(self, _: u8) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_u16(self, _: u16) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_u32(self, _: u32) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_u64(self, _: u64) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_u128(self, _: u128) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_f32(self, _: f32) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_f64(self, _: f64) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_char(self, _: char) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_str(self, _: &str) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_none(self) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_unit(self) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<(), ExactError> {
        Ok(())
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), ExactError> {
        Err(ExactError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ExactError> {
        Err(ExactError)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ExactError> {
        Err(ExactError)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, ExactError> {
        Err(ExactError)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExactError> {
        Err(ExactError)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExactError> {
        Err(ExactError)
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExactError> {
        Err(ExactError)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExactError> {
        Err(ExactError)
    }
}

struct MapKeyMatcher<'a, 'de> {
    entries: &'a [(Cow<'de, str>, u32)],
}

impl<'a, 'de> MapKeyMatcher<'a, 'de> {
    fn find_str(self, key: &str) -> Result<Option<(usize, u32)>, ExactError> {
        Ok(self
            .entries
            .iter()
            .enumerate()
            .find(|(_, (k, _))| k.as_ref() == key)
            .map(|(idx, (_, child))| (idx, *child)))
    }
}

impl<'a, 'de> Serializer for MapKeyMatcher<'a, 'de> {
    type Ok = Option<(usize, u32)>;
    type Error = ExactError;
    type SerializeSeq = ser::Impossible<Self::Ok, ExactError>;
    type SerializeTuple = ser::Impossible<Self::Ok, ExactError>;
    type SerializeTupleStruct = ser::Impossible<Self::Ok, ExactError>;
    type SerializeTupleVariant = ser::Impossible<Self::Ok, ExactError>;
    type SerializeMap = ser::Impossible<Self::Ok, ExactError>;
    type SerializeStruct = ser::Impossible<Self::Ok, ExactError>;
    type SerializeStructVariant = ser::Impossible<Self::Ok, ExactError>;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, ExactError> {
        self.find_str(if v { "true" } else { "false" })
    }
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, ExactError> {
        self.find_str(&v.to_string())
    }
    fn serialize_f32(self, _: f32) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_f64(self, _: f64) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_char(self, v: char) -> Result<Self::Ok, ExactError> {
        let mut buf = [0u8; 4];
        self.find_str(v.encode_utf8(&mut buf))
    }
    fn serialize_str(self, v: &str) -> Result<Self::Ok, ExactError> {
        self.find_str(v)
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_none(self) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_unit(self) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, ExactError> {
        self.find_str(variant)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<Self::Ok, ExactError> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<Self::Ok, ExactError> {
        Err(ExactError)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ExactError> {
        Err(ExactError)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ExactError> {
        Err(ExactError)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, ExactError> {
        Err(ExactError)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExactError> {
        Err(ExactError)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExactError> {
        Err(ExactError)
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExactError> {
        Err(ExactError)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExactError> {
        Err(ExactError)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ShapeCheckSerializer<'a, 'de> {
    pub(super) arena: &'a ShapeArena<'de>,
    pub(super) node: u32,
}

pub(super) enum SeqChecker<'a, 'de> {
    Sink,
    Check {
        arena: &'a ShapeArena<'de>,
        children: &'a [u32],
        idx: usize,
    },
}

impl<'a, 'de> SeqChecker<'a, 'de> {
    fn new(arena: &'a ShapeArena<'de>, node: u32) -> Self {
        match arena.node(node) {
            ShapeNode::Seq { start, len } => Self::Check {
                arena,
                children: arena.seq_slice(start, len),
                idx: 0,
            },
            _ => Self::Sink,
        }
    }

    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        match self {
            Self::Sink => value.serialize(SinkSerializer),
            Self::Check {
                arena,
                children,
                idx,
            } => {
                let Some(&child) = children.get(*idx) else {
                    return Err(ExactError);
                };
                *idx += 1;
                value.serialize(ShapeCheckSerializer { arena, node: child })
            }
        }
    }

    fn finish(self) -> Result<(), ExactError> {
        match self {
            Self::Sink => Ok(()),
            Self::Check { children, idx, .. } => {
                if idx == children.len() {
                    Ok(())
                } else {
                    Err(ExactError)
                }
            }
        }
    }
}

pub(super) enum MatchedTracker {
    Bits { mask: u64, expected: u64 },
    Large(Vec<bool>),
}

impl MatchedTracker {
    fn new(len: usize) -> Self {
        if len <= 64 {
            let expected = if len == 64 {
                u64::MAX
            } else {
                (1u64 << len) - 1
            };
            Self::Bits { mask: 0, expected }
        } else {
            Self::Large(vec![false; len])
        }
    }

    fn mark(&mut self, idx: usize) {
        match self {
            Self::Bits { mask, .. } => *mask |= 1u64 << idx,
            Self::Large(flags) => flags[idx] = true,
        }
    }

    fn all_matched(&self) -> bool {
        match self {
            Self::Bits { mask, expected } => *mask == *expected,
            Self::Large(flags) => flags.iter().all(|&b| b),
        }
    }
}

pub(super) enum MapChecker<'a, 'de> {
    Sink,
    Check {
        arena: &'a ShapeArena<'de>,
        entries: &'a [(Cow<'de, str>, u32)],
        matched: MatchedTracker,
        pending_child: Option<u32>,
    },
}

impl<'a, 'de> MapChecker<'a, 'de> {
    fn new(arena: &'a ShapeArena<'de>, node: u32) -> Self {
        match arena.node(node) {
            ShapeNode::Map { start, len } => {
                let entries = arena.map_slice(start, len);
                Self::Check {
                    arena,
                    entries,
                    matched: MatchedTracker::new(entries.len()),
                    pending_child: None,
                }
            }
            _ => Self::Sink,
        }
    }

    fn match_static_key<T: ?Sized + Serialize>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), ExactError> {
        match self {
            Self::Sink => value.serialize(SinkSerializer),
            Self::Check {
                arena,
                entries,
                matched,
                ..
            } => {
                if let Some((idx, (_, child))) = entries
                    .iter()
                    .enumerate()
                    .find(|(_, (k, _))| k.as_ref() == key)
                {
                    matched.mark(idx);
                    value.serialize(ShapeCheckSerializer {
                        arena,
                        node: *child,
                    })
                } else {
                    value.serialize(SinkSerializer)
                }
            }
        }
    }

    fn finish(self) -> Result<(), ExactError> {
        match self {
            Self::Sink => Ok(()),
            Self::Check { matched, .. } => {
                if matched.all_matched() {
                    Ok(())
                } else {
                    Err(ExactError)
                }
            }
        }
    }
}

impl<'a, 'de> ShapeCheckSerializer<'a, 'de> {
    fn enter_variant_object(&self, variant: &'static str) -> Result<Option<u32>, ExactError> {
        match self.arena.node(self.node) {
            ShapeNode::Map { start, len } => {
                let entries = self.arena.map_slice(start, len);
                if entries.is_empty() {
                    Ok(None)
                } else if entries.len() == 1 && entries[0].0.as_ref() == variant {
                    Ok(Some(entries[0].1))
                } else {
                    Err(ExactError)
                }
            }
            _ => Ok(None),
        }
    }
}

impl<'a, 'de> Serializer for ShapeCheckSerializer<'a, 'de> {
    type Ok = ();
    type Error = ExactError;
    type SerializeSeq = SeqChecker<'a, 'de>;
    type SerializeTuple = SeqChecker<'a, 'de>;
    type SerializeTupleStruct = SeqChecker<'a, 'de>;
    type SerializeTupleVariant = SeqChecker<'a, 'de>;
    type SerializeMap = MapChecker<'a, 'de>;
    type SerializeStruct = MapChecker<'a, 'de>;
    type SerializeStructVariant = MapChecker<'a, 'de>;

    sink_scalars!(
        serialize_bool(bool),
        serialize_i8(i8),
        serialize_i16(i16),
        serialize_i32(i32),
        serialize_i64(i64),
        serialize_i128(i128),
        serialize_u8(u8),
        serialize_u16(u16),
        serialize_u32(u32),
        serialize_u64(u64),
        serialize_u128(u128),
        serialize_f32(f32),
        serialize_f64(f64),
        serialize_char(char),
        serialize_str(&str),
    );

    fn serialize_bytes(self, v: &[u8]) -> Result<(), ExactError> {
        if let ShapeNode::Seq { len, .. } = self.arena.node(self.node)
            && v.len() != len as usize
        {
            return Err(ExactError);
        }
        Ok(())
    }

    fn serialize_none(self) -> Result<(), ExactError> {
        Ok(())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<(), ExactError> {
        v.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), ExactError> {
        Ok(())
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), ExactError> {
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<(), ExactError> {
        Ok(())
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        v.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        v: &T,
    ) -> Result<(), ExactError> {
        match self.enter_variant_object(variant)? {
            Some(child) => v.serialize(ShapeCheckSerializer {
                arena: self.arena,
                node: child,
            }),
            None => v.serialize(SinkSerializer),
        }
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ExactError> {
        Ok(SeqChecker::new(self.arena, self.node))
    }

    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ExactError> {
        Ok(SeqChecker::new(self.arena, self.node))
    }

    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, ExactError> {
        Ok(SeqChecker::new(self.arena, self.node))
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExactError> {
        Ok(match self.enter_variant_object(variant)? {
            Some(child) => SeqChecker::new(self.arena, child),
            None => SeqChecker::Sink,
        })
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExactError> {
        Ok(MapChecker::new(self.arena, self.node))
    }

    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExactError> {
        Ok(MapChecker::new(self.arena, self.node))
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExactError> {
        Ok(match self.enter_variant_object(variant)? {
            Some(child) => MapChecker::new(self.arena, child),
            None => MapChecker::Sink,
        })
    }
}

impl SerializeSeq for SeqChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        self.push(value)
    }
    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

impl SerializeTuple for SeqChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        self.push(value)
    }
    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

impl SerializeTupleStruct for SeqChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        self.push(value)
    }
    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

impl SerializeTupleVariant for SeqChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        self.push(value)
    }
    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

impl SerializeMap for MapChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), ExactError> {
        match self {
            Self::Sink => key.serialize(MapKeySink),
            Self::Check {
                entries,
                matched,
                pending_child,
                ..
            } => {
                *pending_child = match key.serialize(MapKeyMatcher { entries })? {
                    Some((idx, child)) => {
                        matched.mark(idx);
                        Some(child)
                    }
                    None => None,
                };
                Ok(())
            }
        }
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        match self {
            Self::Sink => value.serialize(SinkSerializer),
            Self::Check {
                arena,
                pending_child,
                ..
            } => match pending_child.take() {
                Some(child) => value.serialize(ShapeCheckSerializer { arena, node: child }),
                None => value.serialize(SinkSerializer),
            },
        }
    }

    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

impl SerializeStruct for MapChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), ExactError> {
        self.match_static_key(key, value)
    }

    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

impl SerializeStructVariant for MapChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), ExactError> {
        self.match_static_key(key, value)
    }

    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}
