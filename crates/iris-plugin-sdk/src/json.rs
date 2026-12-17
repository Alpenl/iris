//! Validate while decoding: serde_json alone silently accepts duplicate keys.
use iris_api::v2::{ErrorCode, JSON_DEPTH_LIMIT};
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use std::borrow::{Borrow, Cow};
use std::collections::BTreeSet;
use std::fmt;
use std::marker::PhantomData;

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

pub fn decode<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, ErrorCode> {
    if bytes.len() > limit {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let value = T::deserialize(ValidatingDeserializer {
        inner: &mut d,
        depth: 0,
    })
    .map_err(|_| ErrorCode::InvalidArgument)?;
    d.end().map_err(|_| ErrorCode::InvalidArgument)?;
    Ok(value)
}

/// Bound the serialized representation, including escaping, before allocating it.
pub fn encode<T: serde::Serialize>(value: &T, limit: usize) -> Result<Vec<u8>, ErrorCode> {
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
            ErrorCode::QuotaExceeded
        } else {
            ErrorCode::InvalidArgument
        });
    }
    Ok(writer.bytes)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};
    use iris_api::v2::{ErrorCode, HostCommand, Id};

    #[test]
    fn rejects_duplicate_nested_keys_and_noncanonical_integers() {
        for invalid in [
            r#"{"x":{"a":1,"a":2}}"#,
            r#"{"a":1,"\u0061":2}"#,
            "1e999",
            "{} {}",
        ] {
            assert!(decode::<serde_json::Value>(invalid.as_bytes(), 65536).is_err());
        }
        for invalid in [
            "1",
            "\"01\"",
            "\"+1\"",
            "\"-1\"",
            "\"18446744073709551616\"",
        ] {
            assert!(decode::<Id>(invalid.as_bytes(), 65536).is_err());
        }
        assert_eq!(
            decode::<Id>(b"\"18446744073709551615\"", 65536).unwrap().0,
            u64::MAX
        );
    }

    #[test]
    fn rejects_excess_depth_and_size_before_decode() {
        let deep = format!("{}0{}", "[".repeat(33), "]".repeat(33));
        assert!(decode::<serde_json::Value>(deep.as_bytes(), 65536).is_err());
        assert_eq!(
            decode::<Id>(b"\"1\"", 2).unwrap_err(),
            ErrorCode::QuotaExceeded
        );
    }

    #[test]
    fn encoding_budget_counts_escaped_bytes() {
        assert_eq!(encode(&"\0\0", 13), Err(ErrorCode::QuotaExceeded));
        assert_eq!(encode(&"\0\0", 14).unwrap(), br#""\u0000\u0000""#);
    }

    #[test]
    fn v2_commands_require_decimal_ids_and_reject_unknown_fields() {
        let valid = br#"{"command":"provide_source_page","request_id":"18446744073709551615","page":{"source_id":"s","title":"t","entries":[{"id":"e","name":"n","kind":"video","size":"9007199254740993","modified_secs":"0"}]}}"#;
        let command: HostCommand = decode(valid, 65536).unwrap();
        let wire = encode(&command, 65536).unwrap();
        assert!(
            String::from_utf8(wire)
                .unwrap()
                .contains("\"9007199254740993\"")
        );
        let numeric = String::from_utf8(valid.to_vec())
            .unwrap()
            .replace("\"9007199254740993\"", "9007199254740993");
        assert!(decode::<HostCommand>(numeric.as_bytes(), 65536).is_err());
        let unknown =
            br#"{"command":"source_error","request_id":"1","message":"none","extra":"nope"}"#;
        assert!(decode::<HostCommand>(unknown, 65536).is_err());
        let unknown_nested_variant = br#"{"command":"provide_source_page","request_id":"1","page":{"source_id":"s","folder_id":null,"parent_id":null,"title":"t","entries":[{"id":"e","name":"n","kind":"video","size":null,"modified_secs":null,"duration":null,"subtitle":null,"variants":[{"id":"v1","label":"1080P","extra":1}],"thumbnail":null}],"next_page":null,"auth_hint":null}}"#;
        assert!(decode::<HostCommand>(unknown_nested_variant, 65536).is_err());
        let resolver = std::collections::BTreeSet::from([iris_api::v2::Capability::UrlResolver]);
        assert!(!command.authorized(&resolver));
        let response: HostCommand = decode(
            br#"{"command":"source_error","request_id":"1","message":"none"}"#,
            65536,
        )
        .unwrap();
        assert!(response.authorized(&resolver));
    }
}
