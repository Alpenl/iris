//! Exact-shape recorder and serializer used by `decode_exact` to reject unknown keys
//! (including on internally-tagged unit variants) in a single `serde_json` parse pass.

use super::BorrowedKey;
use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde::forward_to_deserialize_any;
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;

pub(super) const SCALAR: u32 = 0;

#[derive(Clone, Copy)]
enum ShapeNode {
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
    pub(super) fn with_capacity_for(byte_len: usize) -> Self {
        let est_containers = (byte_len / 24).clamp(4, 4096);
        let est_entries = (byte_len / 12).clamp(8, 8192);
        let mut nodes = Vec::with_capacity(1 + est_containers);
        nodes.push(ShapeNode::Scalar);
        Self {
            nodes,
            seq_elems: Vec::with_capacity(est_containers),
            map_entries: Vec::with_capacity(est_entries),
        }
    }

    fn push_single_map(&mut self, key: Cow<'de, str>, child: u32) -> u32 {
        let start = self.map_entries.len() as u32;
        self.map_entries.push((key, child));
        let id = self.nodes.len() as u32;
        self.nodes.push(ShapeNode::Map { start, len: 1 });
        id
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

/// Records the wire JSON shape into [`ShapeArena`] in the same pass as typed deserialization.
pub(super) struct ShapeRecordingDeserializer<'a, 'de, D> {
    pub(super) inner: D,
    pub(super) arena: &'a mut ShapeArena<'de>,
    pub(super) out_node: &'a mut u32,
}

struct ShapeRecordingSeed<'a, 'de, T> {
    inner: T,
    arena: &'a mut ShapeArena<'de>,
    out_node: &'a mut u32,
}

impl<'de, T: DeserializeSeed<'de>> DeserializeSeed<'de> for ShapeRecordingSeed<'_, 'de, T> {
    type Value = T::Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.deserialize(ShapeRecordingDeserializer {
            inner: deserializer,
            arena: self.arena,
            out_node: self.out_node,
        })
    }
}

struct ShapeRecordingVisitor<'a, 'de, V> {
    inner: V,
    arena: &'a mut ShapeArena<'de>,
    out_node: &'a mut u32,
}

macro_rules! record_scalar_visits {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method<E: de::Error>(self, v: $ty) -> Result<Self::Value, E> {
                *self.out_node = SCALAR;
                self.inner.$method(v)
            }
        )*
    };
}

impl<'de, V: Visitor<'de>> Visitor<'de> for ShapeRecordingVisitor<'_, 'de, V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(f)
    }

    record_scalar_visits!(
        visit_bool(bool),
        visit_i8(i8),
        visit_i16(i16),
        visit_i32(i32),
        visit_i64(i64),
        visit_i128(i128),
        visit_u8(u8),
        visit_u16(u16),
        visit_u32(u32),
        visit_u64(u64),
        visit_u128(u128),
        visit_f32(f32),
        visit_f64(f64),
        visit_char(char),
        visit_str(&str),
        visit_borrowed_str(&'de str),
        visit_string(String),
        visit_bytes(&[u8]),
        visit_borrowed_bytes(&'de [u8]),
        visit_byte_buf(Vec<u8>),
    );

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        *self.out_node = SCALAR;
        self.inner.visit_none()
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        *self.out_node = SCALAR;
        self.inner.visit_unit()
    }

    fn visit_some<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.inner.visit_some(ShapeRecordingDeserializer {
            inner: d,
            arena: self.arena,
            out_node: self.out_node,
        })
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        self.inner.visit_newtype_struct(ShapeRecordingDeserializer {
            inner: d,
            arena: self.arena,
            out_node: self.out_node,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        let mut buf = RecordingSeqBuf::new();
        let val = self.inner.visit_seq(RecordingSeqAccess {
            inner: seq,
            arena: self.arena,
            buf: &mut buf,
        })?;
        *self.out_node = buf.finish(self.arena);
        Ok(val)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let mut buf = RecordingMapBuf::new();
        let val = self.inner.visit_map(RecordingMapAccess {
            inner: map,
            arena: self.arena,
            buf: &mut buf,
            pending_key: None,
        })?;
        *self.out_node = buf.finish(self.arena);
        Ok(val)
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.inner.visit_enum(RecordingEnumAccess {
            inner: data,
            arena: self.arena,
            out_node: self.out_node,
        })
    }
}

struct RecordingSeqBuf {
    inline: [u32; 8],
    inline_len: usize,
    spilled: Vec<u32>,
}

impl RecordingSeqBuf {
    const fn new() -> Self {
        Self {
            inline: [0u32; 8],
            inline_len: 0,
            spilled: Vec::new(),
        }
    }

    fn push(&mut self, child: u32) {
        if self.spilled.is_empty() && self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = child;
            self.inline_len += 1;
        } else {
            if self.spilled.is_empty() {
                self.spilled.reserve(16);
                self.spilled
                    .extend_from_slice(&self.inline[..self.inline_len]);
            }
            self.spilled.push(child);
        }
    }

    fn finish(self, arena: &mut ShapeArena<'_>) -> u32 {
        let start = arena.seq_elems.len() as u32;
        let len = if self.spilled.is_empty() {
            arena
                .seq_elems
                .extend_from_slice(&self.inline[..self.inline_len]);
            self.inline_len as u32
        } else {
            let n = self.spilled.len() as u32;
            arena.seq_elems.extend_from_slice(&self.spilled);
            n
        };
        let id = arena.nodes.len() as u32;
        arena.nodes.push(ShapeNode::Seq { start, len });
        id
    }
}

struct RecordingSeqAccess<'a, 'de, A> {
    inner: A,
    arena: &'a mut ShapeArena<'de>,
    buf: &'a mut RecordingSeqBuf,
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for RecordingSeqAccess<'_, 'de, A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        let mut child = SCALAR;
        let Some(val) = self.inner.next_element_seed(ShapeRecordingSeed {
            inner: seed,
            arena: self.arena,
            out_node: &mut child,
        })?
        else {
            return Ok(None);
        };
        self.buf.push(child);
        Ok(Some(val))
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

struct RecordingMapBuf<'de> {
    inline: [(Cow<'de, str>, u32); 8],
    inline_len: usize,
    spilled: Vec<(Cow<'de, str>, u32)>,
}

impl<'de> RecordingMapBuf<'de> {
    const fn new() -> Self {
        Self {
            inline: [const { (Cow::Borrowed(""), 0) }; 8],
            inline_len: 0,
            spilled: Vec::new(),
        }
    }

    fn push(&mut self, key: Cow<'de, str>, child: u32) {
        if self.spilled.is_empty() && self.inline_len < self.inline.len() {
            self.inline[self.inline_len] = (key, child);
            self.inline_len += 1;
        } else {
            if self.spilled.is_empty() {
                self.spilled.reserve(16);
                for slot in self.inline[..self.inline_len].iter_mut() {
                    self.spilled
                        .push(std::mem::replace(slot, (Cow::Borrowed(""), 0)));
                }
            }
            self.spilled.push((key, child));
        }
    }

    fn finish(mut self, arena: &mut ShapeArena<'de>) -> u32 {
        let start = arena.map_entries.len() as u32;
        let len = if self.spilled.is_empty() {
            for slot in self.inline[..self.inline_len].iter_mut() {
                arena
                    .map_entries
                    .push(std::mem::replace(slot, (Cow::Borrowed(""), 0)));
            }
            self.inline_len as u32
        } else {
            let n = self.spilled.len() as u32;
            arena.map_entries.extend(self.spilled);
            n
        };
        let id = arena.nodes.len() as u32;
        arena.nodes.push(ShapeNode::Map { start, len });
        id
    }
}

struct CowStrDeserializer<'de, E>(Cow<'de, str>, PhantomData<fn() -> E>);

impl<'de, E: de::Error> de::Deserializer<'de> for CowStrDeserializer<'de, E> {
    type Error = E;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E> {
        self.deserialize_str(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, E> {
        match self.0 {
            Cow::Borrowed(s) => visitor.visit_borrowed_str(s),
            Cow::Owned(s) => visitor.visit_string(s),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct RecordingMapAccess<'a, 'de, A> {
    inner: A,
    arena: &'a mut ShapeArena<'de>,
    buf: &'a mut RecordingMapBuf<'de>,
    pending_key: Option<Cow<'de, str>>,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for RecordingMapAccess<'_, 'de, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some(bk) = self.inner.next_key::<BorrowedKey<'de>>()? else {
            return Ok(None);
        };
        let recorded = match &bk.0 {
            Cow::Borrowed(s) => Cow::Borrowed(*s),
            Cow::Owned(s) => Cow::Owned(s.clone()),
        };
        self.pending_key = Some(recorded);
        seed.deserialize(CowStrDeserializer(bk.0, PhantomData))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let mut child = SCALAR;
        let val = self.inner.next_value_seed(ShapeRecordingSeed {
            inner: seed,
            arena: self.arena,
            out_node: &mut child,
        })?;
        if let Some(key) = self.pending_key.take() {
            self.buf.push(key, child);
        }
        Ok(val)
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

struct RecordingEnumAccess<'a, 'de, A> {
    inner: A,
    arena: &'a mut ShapeArena<'de>,
    out_node: &'a mut u32,
}

impl<'a, 'de, A: EnumAccess<'de>> EnumAccess<'de> for RecordingEnumAccess<'a, 'de, A> {
    type Error = A::Error;
    type Variant = RecordingVariantAccess<'a, 'de, A::Variant>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (bk, variant) = self.inner.variant::<BorrowedKey<'de>>()?;
        let recorded = match &bk.0 {
            Cow::Borrowed(s) => Cow::Borrowed(*s),
            Cow::Owned(s) => Cow::Owned(s.clone()),
        };
        let val = seed.deserialize(CowStrDeserializer(bk.0, PhantomData))?;
        Ok((
            val,
            RecordingVariantAccess {
                inner: variant,
                arena: self.arena,
                out_node: self.out_node,
                variant_key: recorded,
            },
        ))
    }
}

struct RecordingVariantAccess<'a, 'de, V> {
    inner: V,
    arena: &'a mut ShapeArena<'de>,
    out_node: &'a mut u32,
    variant_key: Cow<'de, str>,
}

impl<'de, V: VariantAccess<'de>> VariantAccess<'de> for RecordingVariantAccess<'_, 'de, V> {
    type Error = V::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.inner.unit_variant()?;
        *self.out_node = SCALAR;
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        let mut child = SCALAR;
        let val = self.inner.newtype_variant_seed(ShapeRecordingSeed {
            inner: seed,
            arena: self.arena,
            out_node: &mut child,
        })?;
        *self.out_node = self.arena.push_single_map(self.variant_key, child);
        Ok(val)
    }

    fn tuple_variant<Vis: Visitor<'de>>(
        self,
        len: usize,
        visitor: Vis,
    ) -> Result<Vis::Value, Self::Error> {
        let mut child = SCALAR;
        let val = self.inner.tuple_variant(
            len,
            ShapeRecordingVisitor {
                inner: visitor,
                arena: self.arena,
                out_node: &mut child,
            },
        )?;
        *self.out_node = self.arena.push_single_map(self.variant_key, child);
        Ok(val)
    }

    fn struct_variant<Vis: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: Vis,
    ) -> Result<Vis::Value, Self::Error> {
        let mut child = SCALAR;
        let val = self.inner.struct_variant(
            fields,
            ShapeRecordingVisitor {
                inner: visitor,
                arena: self.arena,
                out_node: &mut child,
            },
        )?;
        *self.out_node = self.arena.push_single_map(self.variant_key, child);
        Ok(val)
    }
}

macro_rules! wrap_recording_de {
    ($($method:ident($($arg:ident : $ty:ty),*)),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(
                self,
                $($arg: $ty,)*
                visitor: V,
            ) -> Result<V::Value, Self::Error> {
                self.inner.$method(
                    $($arg,)*
                    ShapeRecordingVisitor {
                        inner: visitor,
                        arena: self.arena,
                        out_node: self.out_node,
                    },
                )
            }
        )*
    };
}

impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de>
    for ShapeRecordingDeserializer<'_, 'de, D>
{
    type Error = D::Error;

    wrap_recording_de!(
        deserialize_any(),
        deserialize_bool(),
        deserialize_i8(),
        deserialize_i16(),
        deserialize_i32(),
        deserialize_i64(),
        deserialize_i128(),
        deserialize_u8(),
        deserialize_u16(),
        deserialize_u32(),
        deserialize_u64(),
        deserialize_u128(),
        deserialize_f32(),
        deserialize_f64(),
        deserialize_char(),
        deserialize_str(),
        deserialize_string(),
        deserialize_bytes(),
        deserialize_byte_buf(),
        deserialize_option(),
        deserialize_unit(),
        deserialize_unit_struct(name: &'static str),
        deserialize_newtype_struct(name: &'static str),
        deserialize_seq(),
        deserialize_tuple(len: usize),
        deserialize_tuple_struct(name: &'static str, len: usize),
        deserialize_map(),
        deserialize_struct(name: &'static str, fields: &'static [&'static str]),
        deserialize_enum(name: &'static str, variants: &'static [&'static str]),
        deserialize_identifier(),
    );

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_any(ShapeRecordingVisitor {
            inner: visitor,
            arena: self.arena,
            out_node: self.out_node,
        })
    }

    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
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

macro_rules! sink_scalars {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method(self, _: $ty) -> Result<(), ExactError> {
                Ok(())
            }
        )*
    };
}

macro_rules! reject_non_string_map_keys {
    () => {
        type Error = ExactError;
        type SerializeSeq = ser::Impossible<Self::Ok, ExactError>;
        type SerializeTuple = ser::Impossible<Self::Ok, ExactError>;
        type SerializeTupleStruct = ser::Impossible<Self::Ok, ExactError>;
        type SerializeTupleVariant = ser::Impossible<Self::Ok, ExactError>;
        type SerializeMap = ser::Impossible<Self::Ok, ExactError>;
        type SerializeStruct = ser::Impossible<Self::Ok, ExactError>;
        type SerializeStructVariant = ser::Impossible<Self::Ok, ExactError>;

        fn serialize_f32(self, _: f32) -> Result<Self::Ok, ExactError> {
            Err(ExactError)
        }
        fn serialize_f64(self, _: f64) -> Result<Self::Ok, ExactError> {
            Err(ExactError)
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
    };
}

fn find_map_entry<'de>(
    entries: &[(Cow<'de, str>, u32)],
    cursor: &mut usize,
    sorted_idx: &mut Option<Box<[u32]>>,
    key: &str,
) -> Option<(usize, u32)> {
    if let Some((k, child)) = entries.get(*cursor)
        && k.as_ref() == key
    {
        let idx = *cursor;
        *cursor = idx + 1;
        return Some((idx, *child));
    }
    if entries.len() <= 16 {
        for (idx, (k, child)) in entries.iter().enumerate() {
            if k.as_ref() == key {
                *cursor = idx + 1;
                return Some((idx, *child));
            }
        }
        return None;
    }
    let order = sorted_idx.get_or_insert_with(|| {
        let mut indices: Vec<u32> = (0..entries.len() as u32).collect();
        indices.sort_unstable_by(|&a, &b| {
            entries[a as usize]
                .0
                .as_ref()
                .cmp(entries[b as usize].0.as_ref())
        });
        indices.into_boxed_slice()
    });
    let pos = order
        .binary_search_by(|&i| entries[i as usize].0.as_ref().cmp(key))
        .ok()?;
    let idx = order[pos] as usize;
    *cursor = idx + 1;
    Some((idx, entries[idx].1))
}

type MapMatchState<'a, 'de> = (
    &'a [(Cow<'de, str>, u32)],
    &'a mut usize,
    &'a mut Option<Box<[u32]>>,
);

struct MapKeyMatcher<'a, 'de> {
    state: Option<MapMatchState<'a, 'de>>,
}

impl MapKeyMatcher<'_, '_> {
    fn find_str(self, key: &str) -> Result<Option<(usize, u32)>, ExactError> {
        Ok(self.state.and_then(|(entries, cursor, sorted_idx)| {
            find_map_entry(entries, cursor, sorted_idx, key)
        }))
    }
}

macro_rules! match_int_keys {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method(self, v: $ty) -> Result<Self::Ok, ExactError> {
                if self.state.is_none() {
                    return Ok(None);
                }
                self.find_str(&v.to_string())
            }
        )*
    };
}

impl Serializer for MapKeyMatcher<'_, '_> {
    type Ok = Option<(usize, u32)>;
    reject_non_string_map_keys!();

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, ExactError> {
        self.find_str(if v { "true" } else { "false" })
    }
    match_int_keys!(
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
    );
    fn serialize_char(self, v: char) -> Result<Self::Ok, ExactError> {
        let mut buf = [0u8; 4];
        self.find_str(v.encode_utf8(&mut buf))
    }
    fn serialize_str(self, v: &str) -> Result<Self::Ok, ExactError> {
        self.find_str(v)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, ExactError> {
        self.find_str(variant)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ShapeCheckSerializer<'a, 'de> {
    arena: Option<&'a ShapeArena<'de>>,
    node: u32,
}

pub(super) struct SeqChecker<'a, 'de> {
    state: Option<(&'a ShapeArena<'de>, &'a [u32], usize)>,
}

impl<'a, 'de> SeqChecker<'a, 'de> {
    fn new(ser: ShapeCheckSerializer<'a, 'de>) -> Self {
        let state = match (ser.arena, ser.node_kind()) {
            (Some(arena), ShapeNode::Seq { start, len }) => {
                Some((arena, arena.seq_slice(start, len), 0))
            }
            _ => None,
        };
        Self { state }
    }

    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
        match &mut self.state {
            None => value.serialize(ShapeCheckSerializer::sink()),
            Some((arena, children, idx)) => {
                let Some(&child) = children.get(*idx) else {
                    return Err(ExactError);
                };
                *idx += 1;
                value.serialize(ShapeCheckSerializer::new(arena, child))
            }
        }
    }

    fn finish(self) -> Result<(), ExactError> {
        match self.state {
            None => Ok(()),
            Some((_, children, idx)) => (idx == children.len()).then_some(()).ok_or(ExactError),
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
        cursor: usize,
        sorted_idx: Option<Box<[u32]>>,
    },
}

impl<'a, 'de> MapChecker<'a, 'de> {
    fn new(ser: ShapeCheckSerializer<'a, 'de>) -> Self {
        match (ser.arena, ser.node_kind()) {
            (Some(arena), ShapeNode::Map { start, len }) => {
                let entries = arena.map_slice(start, len);
                Self::Check {
                    arena,
                    entries,
                    matched: MatchedTracker::new(entries.len()),
                    pending_child: None,
                    cursor: 0,
                    sorted_idx: None,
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
            Self::Sink => value.serialize(ShapeCheckSerializer::sink()),
            Self::Check {
                arena,
                entries,
                matched,
                cursor,
                sorted_idx,
                ..
            } => {
                if let Some((idx, child)) = find_map_entry(entries, cursor, sorted_idx, key) {
                    matched.mark(idx);
                    value.serialize(ShapeCheckSerializer::new(arena, child))
                } else {
                    value.serialize(ShapeCheckSerializer::sink())
                }
            }
        }
    }

    fn finish(self) -> Result<(), ExactError> {
        match self {
            Self::Sink => Ok(()),
            Self::Check { matched, .. } => matched.all_matched().then_some(()).ok_or(ExactError),
        }
    }
}

impl<'a, 'de> ShapeCheckSerializer<'a, 'de> {
    pub(super) const fn sink() -> Self {
        Self {
            arena: None,
            node: SCALAR,
        }
    }

    pub(super) const fn new(arena: &'a ShapeArena<'de>, node: u32) -> Self {
        Self {
            arena: Some(arena),
            node,
        }
    }

    fn node_kind(self) -> ShapeNode {
        self.arena
            .map_or(ShapeNode::Scalar, |arena| arena.node(self.node))
    }

    fn enter_variant_object(self, variant: &'static str) -> Result<Self, ExactError> {
        match (self.arena, self.node_kind()) {
            (Some(arena), ShapeNode::Map { start, len }) => {
                let entries = arena.map_slice(start, len);
                if entries.is_empty() {
                    Ok(Self::sink())
                } else if entries.len() == 1 && entries[0].0.as_ref() == variant {
                    Ok(Self::new(arena, entries[0].1))
                } else {
                    Err(ExactError)
                }
            }
            _ => Ok(Self::sink()),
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
        if let ShapeNode::Seq { len, .. } = self.node_kind()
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
        v.serialize(self.enter_variant_object(variant)?)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ExactError> {
        Ok(SeqChecker::new(self))
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ExactError> {
        Ok(SeqChecker::new(self))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, ExactError> {
        Ok(SeqChecker::new(self))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, ExactError> {
        Ok(SeqChecker::new(self.enter_variant_object(variant)?))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ExactError> {
        Ok(MapChecker::new(self))
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, ExactError> {
        Ok(MapChecker::new(self))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, ExactError> {
        Ok(MapChecker::new(self.enter_variant_object(variant)?))
    }
}

macro_rules! impl_checker_seq {
    ($($trait:ident :: $method:ident),* $(,)?) => {
        $(
            impl $trait for SeqChecker<'_, '_> {
                type Ok = ();
                type Error = ExactError;
                fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ExactError> {
                    self.push(value)
                }
                fn end(self) -> Result<(), ExactError> {
                    self.finish()
                }
            }
        )*
    };
}

impl_checker_seq!(
    SerializeSeq::serialize_element,
    SerializeTuple::serialize_element,
    SerializeTupleStruct::serialize_field,
    SerializeTupleVariant::serialize_field,
);

impl SerializeMap for MapChecker<'_, '_> {
    type Ok = ();
    type Error = ExactError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), ExactError> {
        match self {
            Self::Sink => key.serialize(MapKeyMatcher { state: None }).map(|_| ()),
            Self::Check {
                entries,
                matched,
                pending_child,
                cursor,
                sorted_idx,
                ..
            } => {
                *pending_child = match key.serialize(MapKeyMatcher {
                    state: Some((entries, cursor, sorted_idx)),
                })? {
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
            Self::Sink => value.serialize(ShapeCheckSerializer::sink()),
            Self::Check {
                arena,
                pending_child,
                ..
            } => match pending_child.take() {
                Some(child) => value.serialize(ShapeCheckSerializer::new(arena, child)),
                None => value.serialize(ShapeCheckSerializer::sink()),
            },
        }
    }

    fn end(self) -> Result<(), ExactError> {
        self.finish()
    }
}

macro_rules! impl_checker_struct {
    ($($trait:ident),* $(,)?) => {
        $(
            impl $trait for MapChecker<'_, '_> {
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
        )*
    };
}

impl_checker_struct!(SerializeStruct, SerializeStructVariant);
