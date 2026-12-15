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
/// alone does not check extra map keys). Missing defaulted fields remain legal;
/// types decoded here must not use `skip_serializing_if` on valid empty inputs.
pub fn decode_exact<T: DeserializeOwned + serde::Serialize>(
    bytes: &[u8],
    limit: usize,
) -> Result<T, BoundedJsonError> {
    let value: T = decode(bytes, limit)?;
    if !bytes.contains(&b'{') && !bytes.contains(&b'[') {
        value
            .serialize(exact_check::SinkSerializer)
            .map_err(|_| BoundedJsonError::Invalid)?;
        return Ok(value);
    }
    let (arena, root) =
        exact_check::ShapeArena::parse(bytes).map_err(|_| BoundedJsonError::Invalid)?;
    value
        .serialize(exact_check::ShapeCheckSerializer {
            arena: &arena,
            node: root,
        })
        .map_err(|_| BoundedJsonError::Invalid)?;
    Ok(value)
}

/// Bounds the serialized representation while pre-sizing the output buffer up to `limit`.
pub fn encode_with_capacity<T: serde::Serialize>(
    value: &T,
    limit: usize,
    initial_capacity: usize,
) -> Result<Vec<u8>, BoundedJsonError> {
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
        bytes: Vec::with_capacity(initial_capacity.min(limit)),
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

mod exact_check {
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
        fn serialize_element<T: ?Sized + Serialize>(
            &mut self,
            value: &T,
        ) -> Result<(), ExactError> {
            self.push(value)
        }
        fn end(self) -> Result<(), ExactError> {
            self.finish()
        }
    }

    impl SerializeTuple for SeqChecker<'_, '_> {
        type Ok = ();
        type Error = ExactError;
        fn serialize_element<T: ?Sized + Serialize>(
            &mut self,
            value: &T,
        ) -> Result<(), ExactError> {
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
    }
}
