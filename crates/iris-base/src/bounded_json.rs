//! Bounded JSON validation and serialization shared by host stores, updater, and protocol-2 runtime.
//! Validates nesting depth, byte size, finite floats, and duplicate keys in a single pass.

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use std::borrow::{Borrow, Cow};
use std::collections::BTreeSet;
use std::fmt;
use std::marker::PhantomData;

pub const JSON_DEPTH_LIMIT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundedJsonError {
    QuotaExceeded,
    Invalid,
}

impl fmt::Display for BoundedJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QuotaExceeded => f.write_str("JSON size limit exceeded"),
            Self::Invalid => f.write_str("invalid or malformed JSON"),
        }
    }
}

impl std::error::Error for BoundedJsonError {}

/// Borrows unescaped JSON object keys directly from the input slice, avoiding
/// per-key heap allocations during duplicate-key validation.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct BorrowedKey<'de>(Cow<'de, str>);

impl Borrow<str> for BorrowedKey<'_> {
    fn borrow(&self) -> &str {
        self.0.as_ref()
    }
}

impl<'de> de::Deserialize<'de> for BorrowedKey<'de> {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = BorrowedKey<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON object key")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(BorrowedKey(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

const INLINE_KEY_CAP: usize = 8;

enum KeySet<'de> {
    Inline {
        len: usize,
        keys: [BorrowedKey<'de>; INLINE_KEY_CAP],
    },
    Spilled(BTreeSet<BorrowedKey<'de>>),
}

impl<'de> KeySet<'de> {
    fn new() -> Self {
        Self::Inline {
            len: 0,
            keys: [const { BorrowedKey(Cow::Borrowed("")) }; INLINE_KEY_CAP],
        }
    }

    fn contains(&self, key: &str) -> bool {
        match self {
            Self::Inline { len, keys } => keys[..*len].iter().any(|k| k.0.as_ref() == key),
            Self::Spilled(set) => set.contains(key),
        }
    }

    fn insert(&mut self, key: BorrowedKey<'de>) -> bool {
        match self {
            Self::Inline { len, keys } => {
                if keys[..*len].iter().any(|k| k.0 == key.0) {
                    return false;
                }
                if *len < INLINE_KEY_CAP {
                    keys[*len] = key;
                    *len += 1;
                    return true;
                }
                let mut set = BTreeSet::new();
                for slot in keys.iter_mut() {
                    set.insert(std::mem::replace(slot, BorrowedKey(Cow::Borrowed(""))));
                }
                let inserted = set.insert(key);
                *self = Self::Spilled(set);
                inserted
            }
            Self::Spilled(set) => set.insert(key),
        }
    }
}

enum KeyStr<'de, 'a> {
    Borrowed(&'de str),
    Owned(&'a str),
}

impl KeyStr<'_, '_> {
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}

struct KeyDeserializer<'de, 'a, E> {
    key: KeyStr<'de, 'a>,
    _err: PhantomData<fn() -> E>,
}

impl<'de, 'a, E: de::Error> KeyDeserializer<'de, 'a, E> {
    fn borrowed(s: &'de str) -> Self {
        Self {
            key: KeyStr::Borrowed(s),
            _err: PhantomData,
        }
    }

    fn owned(s: &'a str) -> Self {
        Self {
            key: KeyStr::Owned(s),
            _err: PhantomData,
        }
    }

    fn parse_int<T: std::str::FromStr>(&self, expected: &dyn de::Expected) -> Result<T, E> {
        let s = self.key.as_str();
        if s.starts_with('+') || s.trim() != s {
            return Err(E::invalid_value(de::Unexpected::Str(s), expected));
        }
        s.parse::<T>()
            .map_err(|_| E::invalid_value(de::Unexpected::Str(s), expected))
    }

    fn parse_float(&self, expected: &dyn de::Expected) -> Result<f64, E> {
        let s = self.key.as_str();
        if s.is_empty() || s.trim() != s {
            return Err(E::invalid_value(de::Unexpected::Str(s), expected));
        }
        let mut d = serde_json::Deserializer::from_str(s);
        let v = <f64 as de::Deserialize>::deserialize(&mut d)
            .map_err(|_| E::invalid_value(de::Unexpected::Str(s), expected))?;
        d.end()
            .map_err(|_| E::invalid_value(de::Unexpected::Str(s), expected))?;
        if !v.is_finite() {
            return Err(E::custom("non-finite value"));
        }
        Ok(v)
    }
}

macro_rules! forward_key_to_str {
    ($($method:ident),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                self.deserialize_str(visitor)
            }
        )*
    };
}

macro_rules! key_int_deserializers {
    ($(($method:ident, $ty:ty, $visit:ident)),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                let v: $ty = self.parse_int(&visitor)?;
                visitor.$visit(v)
            }
        )*
    };
}

impl<'de, 'a, E: de::Error> de::Deserializer<'de> for KeyDeserializer<'de, 'a, E> {
    type Error = E;

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.key {
            KeyStr::Borrowed(s) => visitor.visit_borrowed_str(s),
            KeyStr::Owned(s) => visitor.visit_str(s),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.key.as_str() {
            "true" => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            other => Err(E::invalid_value(de::Unexpected::Str(other), &visitor)),
        }
    }

    key_int_deserializers!(
        (deserialize_i8, i8, visit_i8),
        (deserialize_i16, i16, visit_i16),
        (deserialize_i32, i32, visit_i32),
        (deserialize_i64, i64, visit_i64),
        (deserialize_i128, i128, visit_i128),
        (deserialize_u8, u8, visit_u8),
        (deserialize_u16, u16, visit_u16),
        (deserialize_u32, u32, visit_u32),
        (deserialize_u64, u64, visit_u64),
        (deserialize_u128, u128, visit_u128),
    );

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let v = self.parse_float(&visitor)? as f32;
        if !v.is_finite() {
            return Err(E::custom("non-finite value"));
        }
        visitor.visit_f32(v)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let v = self.parse_float(&visitor)?;
        visitor.visit_f64(v)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.key {
            KeyStr::Borrowed(s) => visitor.visit_enum(de::value::BorrowedStrDeserializer::new(s)),
            KeyStr::Owned(s) => visitor.visit_enum(de::value::StrDeserializer::new(s)),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_str(visitor)
    }

    forward_key_to_str!(
        deserialize_any,
        deserialize_char,
        deserialize_string,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_unit,
        deserialize_seq,
        deserialize_map,
        deserialize_identifier,
    );
}

struct ValidatingDeserializer<D> {
    inner: D,
    depth: usize,
}

struct ValidatingSeed<T> {
    inner: T,
    depth: usize,
}

impl<'de, T: DeserializeSeed<'de>> DeserializeSeed<'de> for ValidatingSeed<T> {
    type Value = T::Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        if self.depth > JSON_DEPTH_LIMIT {
            return Err(de::Error::custom("JSON nesting limit"));
        }
        self.inner.deserialize(ValidatingDeserializer {
            inner: deserializer,
            depth: self.depth,
        })
    }
}

struct ValidatingVisitor<V> {
    inner: V,
    depth: usize,
}

impl<'de, V: Visitor<'de>> Visitor<'de> for ValidatingVisitor<V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(f)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        self.inner.visit_bool(v)
    }

    fn visit_i8<E: de::Error>(self, v: i8) -> Result<Self::Value, E> {
        self.inner.visit_i8(v)
    }

    fn visit_i16<E: de::Error>(self, v: i16) -> Result<Self::Value, E> {
        self.inner.visit_i16(v)
    }

    fn visit_i32<E: de::Error>(self, v: i32) -> Result<Self::Value, E> {
        self.inner.visit_i32(v)
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        self.inner.visit_i64(v)
    }

    fn visit_i128<E: de::Error>(self, v: i128) -> Result<Self::Value, E> {
        self.inner.visit_i128(v)
    }

    fn visit_u8<E: de::Error>(self, v: u8) -> Result<Self::Value, E> {
        self.inner.visit_u8(v)
    }

    fn visit_u16<E: de::Error>(self, v: u16) -> Result<Self::Value, E> {
        self.inner.visit_u16(v)
    }

    fn visit_u32<E: de::Error>(self, v: u32) -> Result<Self::Value, E> {
        self.inner.visit_u32(v)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        self.inner.visit_u64(v)
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<Self::Value, E> {
        self.inner.visit_u128(v)
    }

    fn visit_f32<E: de::Error>(self, v: f32) -> Result<Self::Value, E> {
        if v.is_finite() {
            self.inner.visit_f32(v)
        } else {
            Err(E::custom("non-finite value"))
        }
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        if v.is_finite() {
            self.inner.visit_f64(v)
        } else {
            Err(E::custom("non-finite value"))
        }
    }

    fn visit_char<E: de::Error>(self, v: char) -> Result<Self::Value, E> {
        self.inner.visit_char(v)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        self.inner.visit_str(v)
    }

    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        self.inner.visit_borrowed_str(v)
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        self.inner.visit_string(v)
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        self.inner.visit_bytes(v)
    }

    fn visit_borrowed_bytes<E: de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {
        self.inner.visit_borrowed_bytes(v)
    }

    fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
        self.inner.visit_byte_buf(v)
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_none()
    }

    fn visit_some<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.visit_some(ValidatingDeserializer {
            inner: deserializer,
            depth: self.depth,
        })
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.inner.visit_unit()
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.inner.visit_newtype_struct(ValidatingDeserializer {
            inner: deserializer,
            depth: self.depth,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        if self.depth >= JSON_DEPTH_LIMIT {
            return Err(de::Error::custom("JSON nesting limit"));
        }
        self.inner.visit_seq(ValidatingSeqAccess {
            inner: seq,
            depth: self.depth + 1,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        if self.depth >= JSON_DEPTH_LIMIT {
            return Err(de::Error::custom("JSON nesting limit"));
        }
        self.inner.visit_map(ValidatingMapAccess {
            inner: map,
            depth: self.depth + 1,
            keys: KeySet::new(),
        })
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.inner.visit_enum(ValidatingEnumAccess {
            inner: data,
            depth: self.depth,
        })
    }
}

struct ValidatingSeqAccess<A> {
    inner: A,
    depth: usize,
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for ValidatingSeqAccess<A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.inner.next_element_seed(ValidatingSeed {
            inner: seed,
            depth: self.depth,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

struct ValidatingMapAccess<'de, A> {
    inner: A,
    depth: usize,
    keys: KeySet<'de>,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for ValidatingMapAccess<'de, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some(key) = self.inner.next_key::<BorrowedKey<'de>>()? else {
            return Ok(None);
        };
        match key.0 {
            Cow::Borrowed(s) => {
                if !self.keys.insert(BorrowedKey(Cow::Borrowed(s))) {
                    return Err(de::Error::custom("duplicate key"));
                }
                seed.deserialize(KeyDeserializer::borrowed(s)).map(Some)
            }
            Cow::Owned(s) => {
                if self.keys.contains(&s) {
                    return Err(de::Error::custom("duplicate key"));
                }
                let out = seed.deserialize(KeyDeserializer::owned(&s))?;
                self.keys.insert(BorrowedKey(Cow::Owned(s)));
                Ok(Some(out))
            }
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.next_value_seed(ValidatingSeed {
            inner: seed,
            depth: self.depth,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

struct ValidatingEnumAccess<A> {
    inner: A,
    depth: usize,
}

impl<'de, A: EnumAccess<'de>> EnumAccess<'de> for ValidatingEnumAccess<A> {
    type Error = A::Error;
    type Variant = ValidatingVariantAccess<A::Variant>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (val, variant) = self.inner.variant_seed(seed)?;
        Ok((
            val,
            ValidatingVariantAccess {
                inner: variant,
                depth: self.depth,
            },
        ))
    }
}

struct ValidatingVariantAccess<V> {
    inner: V,
    depth: usize,
}

impl<'de, V: VariantAccess<'de>> VariantAccess<'de> for ValidatingVariantAccess<V> {
    type Error = V::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.inner.unit_variant()
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        if self.depth >= JSON_DEPTH_LIMIT {
            return Err(de::Error::custom("JSON nesting limit"));
        }
        self.inner.newtype_variant_seed(ValidatingSeed {
            inner: seed,
            depth: self.depth + 1,
        })
    }

    fn tuple_variant<Vis: Visitor<'de>>(
        self,
        len: usize,
        visitor: Vis,
    ) -> Result<Vis::Value, Self::Error> {
        if self.depth >= JSON_DEPTH_LIMIT {
            return Err(de::Error::custom("JSON nesting limit"));
        }
        self.inner.tuple_variant(
            len,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth + 1,
            },
        )
    }

    fn struct_variant<Vis: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: Vis,
    ) -> Result<Vis::Value, Self::Error> {
        if self.depth >= JSON_DEPTH_LIMIT {
            return Err(de::Error::custom("JSON nesting limit"));
        }
        self.inner.struct_variant(
            fields,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth + 1,
            },
        )
    }
}

macro_rules! wrap_deserializer_methods {
    ($($method:ident),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                self.inner.$method(ValidatingVisitor {
                    inner: visitor,
                    depth: self.depth,
                })
            }
        )*
    };
}

impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de> for ValidatingDeserializer<D> {
    type Error = D::Error;

    wrap_deserializer_methods!(
        deserialize_any,
        deserialize_bool,
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_i128,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_u128,
        deserialize_f32,
        deserialize_f64,
        deserialize_char,
        deserialize_str,
        deserialize_string,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_option,
        deserialize_unit,
        deserialize_seq,
        deserialize_map,
        deserialize_identifier,
    );

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        // Must NOT delegate to `inner.deserialize_ignored_any`, which skips
        // duplicate-key, nesting-depth, and float validation inside ignored values.
        self.inner.deserialize_any(ValidatingVisitor {
            inner: visitor,
            depth: self.depth,
        })
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit_struct(
            name,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth,
            },
        )
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_newtype_struct(
            name,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth,
            },
        )
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_tuple(
            len,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth,
            },
        )
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_tuple_struct(
            name,
            len,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth,
            },
        )
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_struct(
            name,
            fields,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth,
            },
        )
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_enum(
            name,
            variants,
            ValidatingVisitor {
                inner: visitor,
                depth: self.depth,
            },
        )
    }

    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, BoundedJsonError> {
    if bytes.len() > limit {
        return Err(BoundedJsonError::QuotaExceeded);
    }
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let value = T::deserialize(ValidatingDeserializer {
        inner: &mut d,
        depth: 0,
    })
    .map_err(|_| BoundedJsonError::Invalid)?;
    d.end().map_err(|_| BoundedJsonError::Invalid)?;
    Ok(value)
}

/// Bounds the serialized representation, including escaping, before allocating it.
pub fn encode<T: serde::Serialize>(value: &T, limit: usize) -> Result<Vec<u8>, BoundedJsonError> {
    struct Writer {
        bytes: Vec<u8>,
        limit: usize,
        exceeded: bool,
    }
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                self.exceeded = true;
                return Err(std::io::ErrorKind::OutOfMemory.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer {
        bytes: Vec::with_capacity(limit.min(256)),
        limit,
        exceeded: false,
    };
    if serde_json::to_writer(&mut writer, value).is_err() {
        return Err(if writer.exceeded {
            BoundedJsonError::QuotaExceeded
        } else {
            BoundedJsonError::Invalid
        });
    }
    Ok(writer.bytes)
}

/// Strict bounded JSON decoding that also rejects unknown keys ignored by
/// serde's internally-tagged unit variants (where `#[serde(deny_unknown_fields)]`
/// alone does not check extra map keys). Missing defaults and explicit empty
/// values for fields reported via `SerializeStruct::skip_field` remain legal.
pub fn decode_exact<T: DeserializeOwned + serde::Serialize>(
    bytes: &[u8],
    limit: usize,
) -> Result<T, BoundedJsonError> {
    let wire: serde_json::Value = decode(bytes, limit)?;
    let value: T = decode(bytes, limit)?;
    let shape = value
        .serialize(shape_ser::ShapeSerializer)
        .map_err(|_| BoundedJsonError::Invalid)?;
    fn known(input: &serde_json::Value, shape: &shape_ser::Shape) -> bool {
        use shape_ser::Shape;
        match (input, shape) {
            (serde_json::Value::Object(a), Shape::Object(b)) => a
                .iter()
                .all(|(k, v)| b.get(k).is_some_and(|other| known(v, other))),
            (serde_json::Value::Array(a), Shape::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| known(x, y))
            }
            (serde_json::Value::Array(a), Shape::Skipped) => a.is_empty(),
            (serde_json::Value::Object(a), Shape::Skipped) => a.values().all(|v| {
                !matches!(
                    v,
                    serde_json::Value::Object(_) | serde_json::Value::Array(_)
                )
            }),
            (serde_json::Value::Object(_) | serde_json::Value::Array(_), _) => false,
            _ => true,
        }
    }
    known(&wire, &shape)
        .then_some(value)
        .ok_or(BoundedJsonError::Invalid)
}

mod shape_ser {
    use serde::ser::{
        self, Impossible, Serialize, SerializeMap, SerializeSeq, SerializeStruct,
        SerializeStructVariant, SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
        Serializer,
    };
    use std::collections::BTreeMap;
    use std::fmt;

    pub(super) enum Shape {
        Scalar,
        Skipped,
        Array(Vec<Shape>),
        Object(BTreeMap<String, Shape>),
    }

    #[derive(Debug)]
    pub(super) struct ShapeError;
    impl fmt::Display for ShapeError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("invalid JSON shape")
        }
    }
    impl std::error::Error for ShapeError {}
    impl ser::Error for ShapeError {
        fn custom<T: fmt::Display>(_: T) -> Self {
            Self
        }
    }

    pub(super) struct ShapeSerializer;

    macro_rules! scalar_fns {
        ($($m:ident($t:ty)),+ $(,)?) => {
            $(fn $m(self, _: $t) -> Result<Self::Ok, ShapeError> { Ok(Shape::Scalar) })+
        };
    }

    impl Serializer for ShapeSerializer {
        type Ok = Shape;
        type Error = ShapeError;
        type SerializeSeq = ShapeSeq;
        type SerializeTuple = ShapeSeq;
        type SerializeTupleStruct = ShapeSeq;
        type SerializeTupleVariant = ShapeTupleVariant;
        type SerializeMap = ShapeMap;
        type SerializeStruct = ShapeMap;
        type SerializeStructVariant = ShapeStructVariant;

        scalar_fns!(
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

        fn serialize_bytes(self, v: &[u8]) -> Result<Shape, ShapeError> {
            Ok(Shape::Array(
                std::iter::repeat_with(|| Shape::Scalar)
                    .take(v.len())
                    .collect(),
            ))
        }
        fn serialize_none(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Scalar)
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<Shape, ShapeError> {
            v.serialize(self)
        }
        fn serialize_unit(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Scalar)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Shape, ShapeError> {
            Ok(Shape::Scalar)
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<Shape, ShapeError> {
            Ok(Shape::Scalar)
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<Shape, ShapeError> {
            v.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            v: &T,
        ) -> Result<Shape, ShapeError> {
            Ok(Shape::Object(BTreeMap::from([(
                variant.to_owned(),
                v.serialize(self)?,
            )])))
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<ShapeSeq, ShapeError> {
            Ok(ShapeSeq(Vec::with_capacity(len.unwrap_or(0))))
        }
        fn serialize_tuple(self, len: usize) -> Result<ShapeSeq, ShapeError> {
            Ok(ShapeSeq(Vec::with_capacity(len)))
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            len: usize,
        ) -> Result<ShapeSeq, ShapeError> {
            Ok(ShapeSeq(Vec::with_capacity(len)))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<ShapeTupleVariant, ShapeError> {
            Ok(ShapeTupleVariant {
                variant,
                items: Vec::with_capacity(len),
            })
        }
        fn serialize_map(self, _: Option<usize>) -> Result<ShapeMap, ShapeError> {
            Ok(ShapeMap::default())
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<ShapeMap, ShapeError> {
            Ok(ShapeMap::default())
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<ShapeStructVariant, ShapeError> {
            Ok(ShapeStructVariant {
                variant,
                entries: BTreeMap::new(),
            })
        }
    }

    pub(super) struct ShapeSeq(Vec<Shape>);
    impl SerializeSeq for ShapeSeq {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            self.0.push(v.serialize(ShapeSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Array(self.0))
        }
    }
    impl SerializeTuple for ShapeSeq {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            SerializeSeq::serialize_element(self, v)
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Array(self.0))
        }
    }
    impl SerializeTupleStruct for ShapeSeq {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            SerializeSeq::serialize_element(self, v)
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Array(self.0))
        }
    }

    pub(super) struct ShapeTupleVariant {
        variant: &'static str,
        items: Vec<Shape>,
    }
    impl SerializeTupleVariant for ShapeTupleVariant {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            self.items.push(v.serialize(ShapeSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Object(BTreeMap::from([(
                self.variant.to_owned(),
                Shape::Array(self.items),
            )])))
        }
    }

    #[derive(Default)]
    pub(super) struct ShapeMap {
        entries: BTreeMap<String, Shape>,
        next_key: Option<String>,
    }
    impl SerializeMap for ShapeMap {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), ShapeError> {
            self.next_key = Some(k.serialize(MapKeyStr)?);
            Ok(())
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            let key = self.next_key.take().ok_or(ShapeError)?;
            self.entries.insert(key, v.serialize(ShapeSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Object(self.entries))
        }
    }
    impl SerializeStruct for ShapeMap {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), ShapeError> {
            self.entries
                .insert(key.to_owned(), value.serialize(ShapeSerializer)?);
            Ok(())
        }
        fn skip_field(&mut self, key: &'static str) -> Result<(), ShapeError> {
            self.entries.insert(key.to_owned(), Shape::Skipped);
            Ok(())
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Object(self.entries))
        }
    }

    pub(super) struct ShapeStructVariant {
        variant: &'static str,
        entries: BTreeMap<String, Shape>,
    }
    impl SerializeStructVariant for ShapeStructVariant {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), ShapeError> {
            self.entries
                .insert(key.to_owned(), value.serialize(ShapeSerializer)?);
            Ok(())
        }
        fn skip_field(&mut self, key: &'static str) -> Result<(), ShapeError> {
            self.entries.insert(key.to_owned(), Shape::Skipped);
            Ok(())
        }
        fn end(self) -> Result<Shape, ShapeError> {
            Ok(Shape::Object(BTreeMap::from([(
                self.variant.to_owned(),
                Shape::Object(self.entries),
            )])))
        }
    }

    struct MapKeyStr;
    macro_rules! key_to_str {
        ($($m:ident($t:ty)),+ $(,)?) => {
            $(fn $m(self, v: $t) -> Result<String, ShapeError> { Ok(v.to_string()) })+
        };
    }
    impl Serializer for MapKeyStr {
        type Ok = String;
        type Error = ShapeError;
        type SerializeSeq = Impossible<String, ShapeError>;
        type SerializeTuple = Impossible<String, ShapeError>;
        type SerializeTupleStruct = Impossible<String, ShapeError>;
        type SerializeTupleVariant = Impossible<String, ShapeError>;
        type SerializeMap = Impossible<String, ShapeError>;
        type SerializeStruct = Impossible<String, ShapeError>;
        type SerializeStructVariant = Impossible<String, ShapeError>;

        key_to_str!(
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
            serialize_char(char),
            serialize_str(&str),
        );
        fn serialize_f32(self, _: f32) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_f64(self, _: f64) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_none(self) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<String, ShapeError> {
            v.serialize(self)
        }
        fn serialize_unit(self) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
        ) -> Result<String, ShapeError> {
            Ok(variant.to_owned())
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<String, ShapeError> {
            v.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<String, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, ShapeError> {
            Err(ShapeError)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, ShapeError> {
            Err(ShapeError)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BoundedJsonError, JSON_DEPTH_LIMIT, decode, decode_exact, encode};
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictManifestLike {
        id: String,
        #[serde(default)]
        sensitive_keys: Vec<String>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
    enum StrictTaggedCommand {
        TogglePlayback,
        SetSpeed { speed: f64 },
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct PermissiveStruct {
        keep: i32,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum ExternalEnum {
        Unit,
        Newtype(Box<ExternalEnum>),
        Struct { x: i32 },
        Tuple(i32, i32),
    }

    #[test]
    fn only_unescaped_map_keys_can_borrow_input() {
        let borrowed = |bytes| {
            BTreeMap::<&str, u8>::deserialize(super::ValidatingDeserializer {
                inner: &mut serde_json::Deserializer::from_slice(bytes),
                depth: 0,
            })
        };
        let plain = br#"{"abc":1}"#;
        let map = borrowed(plain).unwrap();
        assert_eq!(map.keys().next().unwrap().as_ptr(), plain[2..].as_ptr());
        let escaped = br#"{"a\u0062c":1}"#;
        assert!(borrowed(escaped).is_err());
        let owned = decode::<BTreeMap<String, u8>>(escaped, escaped.len()).unwrap();
        assert_eq!(owned["abc"], 1);
    }

    #[test]
    fn rejects_duplicate_keys_depth_and_escaped_overflow() {
        assert_eq!(
            decode::<serde_json::Value>(br#"{"x":{"a":1,"a":2}}"#, 65536),
            Err(BoundedJsonError::Invalid)
        );
        // Escaped duplicate key matches unescaped key via owned Cow fallback.
        assert_eq!(
            decode::<serde_json::Value>(br#"{"a":1,"\u0061":2}"#, 65536),
            Err(BoundedJsonError::Invalid)
        );
        // Duplicate key beyond the 8-key inline fast path triggers BTreeSet spill.
        assert_eq!(
            decode::<serde_json::Value>(
                br#"{"k1":1,"k2":2,"k3":3,"k4":4,"k5":5,"k6":6,"k7":7,"k8":8,"k9":9,"k1":10}"#,
                65536
            ),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode::<serde_json::Value>(
                br#"{"k1":1,"k2":2,"k3":3,"k4":4,"k5":5,"k6":6,"k7":7,"k8":8,"k9":9,"\u006b9":10}"#,
                65536
            ),
            Err(BoundedJsonError::Invalid)
        );
        // Duplicate key inside an ignored struct field is still rejected in single-pass decode.
        assert_eq!(
            decode::<PermissiveStruct>(br#"{"keep":1,"ignored":{"a":1,"a":2}}"#, 65536),
            Err(BoundedJsonError::Invalid)
        );
        // Excess depth inside an ignored struct field is still rejected in single-pass decode.
        let deep_ignored = format!(
            r#"{{"keep":1,"ignored":{}0{}}}"#,
            "[".repeat(JSON_DEPTH_LIMIT),
            "]".repeat(JSON_DEPTH_LIMIT)
        );
        assert_eq!(
            decode::<PermissiveStruct>(deep_ignored.as_bytes(), 65536),
            Err(BoundedJsonError::Invalid)
        );
        // Exact depth limit boundary: 32 nested arrays succeed, 33 fail.
        let max_depth = format!(
            "{}0{}",
            "[".repeat(JSON_DEPTH_LIMIT),
            "]".repeat(JSON_DEPTH_LIMIT)
        );
        assert!(decode::<serde_json::Value>(max_depth.as_bytes(), 65536).is_ok());
        let deep = format!(
            "{}0{}",
            "[".repeat(JSON_DEPTH_LIMIT + 1),
            "]".repeat(JSON_DEPTH_LIMIT + 1)
        );
        assert_eq!(
            decode::<serde_json::Value>(deep.as_bytes(), 65536),
            Err(BoundedJsonError::Invalid)
        );
        // Trailing data and non-finite/overflowing floats fail.
        assert_eq!(
            decode::<serde_json::Value>(b"{} {}", 65536),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode::<serde_json::Value>(b"1e999", 65536),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(encode(&"\0\0", 13), Err(BoundedJsonError::QuotaExceeded));
        assert_eq!(encode(&"\0\0", 14).unwrap(), br#""\u0000\u0000""#);
    }

    #[test]
    fn enforces_depth_and_duplicate_keys_on_enums_and_typed_map_keys() {
        // Externally-tagged enum nesting respects exact JSON_DEPTH_LIMIT.
        let mut ok_enum = String::from("\"Unit\"");
        for _ in 0..JSON_DEPTH_LIMIT {
            ok_enum = format!("{{\"Newtype\":{ok_enum}}}");
        }
        assert!(decode::<ExternalEnum>(ok_enum.as_bytes(), 65536).is_ok());
        let too_deep = format!("{{\"Newtype\":{ok_enum}}}");
        assert_eq!(
            decode::<ExternalEnum>(too_deep.as_bytes(), 65536),
            Err(BoundedJsonError::Invalid)
        );

        // Typed integer map keys work and reject duplicates.
        let map: BTreeMap<u32, String> = decode(br#"{"1":"a","2":"b"}"#, 4096).unwrap();
        assert_eq!(map.get(&1).map(String::as_str), Some("a"));
        assert_eq!(
            decode::<BTreeMap<u32, String>>(br#"{"1":"a","1":"b"}"#, 4096),
            Err(BoundedJsonError::Invalid)
        );
    }

    #[test]
    fn decode_exact_accepts_explicit_empty_defaults_and_rejects_unknown_fields() {
        let explicit_empty: StrictManifestLike =
            decode_exact(br#"{"id":"demo","sensitive_keys":[]}"#, 4096).unwrap();
        assert_eq!(
            explicit_empty,
            StrictManifestLike {
                id: "demo".into(),
                sensitive_keys: Vec::new(),
            }
        );
        assert_eq!(
            decode_exact::<StrictManifestLike>(br#"{"id":"demo","extra":true}"#, 4096),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode_exact::<StrictTaggedCommand>(br#"{"command":"toggle_playback"}"#, 4096).unwrap(),
            StrictTaggedCommand::TogglePlayback
        );
        assert_eq!(
            decode_exact::<StrictTaggedCommand>(
                br#"{"command":"toggle_playback","extra":1}"#,
                4096
            ),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode_exact::<StrictTaggedCommand>(
                br#"{"command":"set_speed","speed":1.5,"extra":1}"#,
                4096
            ),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode_exact::<PermissiveStruct>(br#"{"keep":1,"extra":2}"#, 4096),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode_exact::<ExternalEnum>(br#"{"Struct":{"x":7}}"#, 4096).unwrap(),
            ExternalEnum::Struct { x: 7 }
        );
        assert_eq!(
            decode_exact::<ExternalEnum>(br#"{"Tuple":[1,2]}"#, 4096).unwrap(),
            ExternalEnum::Tuple(1, 2)
        );

        // Single-pass shape recorder preserves duplicate-key rejection inside ignored fields,
        // nested externally-tagged enums, options, escaped keys, and large out-of-order maps (> 64 keys).
        assert_eq!(
            decode_exact::<PermissiveStruct>(br#"{"keep":1,"ignored":{"dup":1,"dup":2}}"#, 4096),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode_exact::<Option<ExternalEnum>>(br#"{"Newtype":{"Struct":{"x":42}}}"#, 4096)
                .unwrap(),
            Some(ExternalEnum::Newtype(Box::new(ExternalEnum::Struct {
                x: 42
            })))
        );
        assert_eq!(
            decode_exact::<StrictManifestLike>(br#"{"\u0069\u0064":"escaped"}"#, 4096).unwrap(),
            StrictManifestLike {
                id: "escaped".into(),
                sensitive_keys: Vec::new(),
            }
        );
        let mut reverse_entries = Vec::with_capacity(120);
        for i in (0..120).rev() {
            reverse_entries.push(format!("\"key_{i:03}\":{i}"));
        }
        let reverse_json = format!("{{{}}}", reverse_entries.join(","));
        let catalog: BTreeMap<String, i32> = decode_exact(reverse_json.as_bytes(), 65536).unwrap();
        assert_eq!(catalog.len(), 120);
        assert_eq!(catalog["key_000"], 0);
        assert_eq!(catalog["key_119"], 119);

        // `#[serde(default, skip_serializing_if = ...)]` fields accept explicit empty/null/false
        // wire values on structs and internally-tagged enum struct variants while still rejecting
        // unknown keys on unit and struct variants.
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct PlainStyle {
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            bold: bool,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            italic: bool,
        }
        impl PlainStyle {
            fn is_plain(&self) -> bool {
                !self.bold && !self.italic
            }
        }

        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
        enum SkipFieldCommand {
            Ping,
            OpenEntry {
                id: String,
                #[serde(default, skip_serializing_if = "Option::is_none")]
                start: Option<u64>,
                #[serde(default, skip_serializing_if = "Vec::is_empty")]
                variants: Vec<String>,
                #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
                gestures: BTreeMap<String, String>,
                #[serde(default, skip_serializing_if = "PlainStyle::is_plain")]
                style: PlainStyle,
            },
        }

        assert_eq!(
            decode_exact::<SkipFieldCommand>(
                br#"{"op":"open_entry","id":"e1","start":null,"variants":[],"gestures":{},"style":{"bold":false}}"#,
                4096,
            )
            .unwrap(),
            SkipFieldCommand::OpenEntry {
                id: "e1".into(),
                start: None,
                variants: Vec::new(),
                gestures: BTreeMap::new(),
                style: PlainStyle::default(),
            }
        );
        assert_eq!(
            decode_exact::<SkipFieldCommand>(
                br#"{"op":"open_entry","id":"e1","style":{"bold":true,"italic":false}}"#,
                4096,
            )
            .unwrap(),
            SkipFieldCommand::OpenEntry {
                id: "e1".into(),
                start: None,
                variants: Vec::new(),
                gestures: BTreeMap::new(),
                style: PlainStyle {
                    bold: true,
                    italic: false,
                },
            }
        );
        assert_eq!(
            decode_exact::<SkipFieldCommand>(br#"{"op":"ping","start":null}"#, 4096),
            Err(BoundedJsonError::Invalid)
        );
        assert_eq!(
            decode_exact::<SkipFieldCommand>(
                br#"{"op":"open_entry","id":"e1","unknown":null}"#,
                4096,
            ),
            Err(BoundedJsonError::Invalid)
        );
    }
}
