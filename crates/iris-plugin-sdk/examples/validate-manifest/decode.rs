//! Structured exact JSON decoding for the standalone package validator.
//!
//! Drives `serde::Deserialize` over a pre-validated `serde_json::Value` tree with a
//! custom `serde::de::Error` implementation so unknown/missing/duplicate field names
//! are captured structurally from `serde_derive` rather than parsed from error strings.

use std::fmt;

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, IntoDeserializer, MapAccess,
    SeqAccess, VariantAccess, Visitor,
};
use serde::{Serialize, forward_to_deserialize_any};
use serde_json::{Map, Number, Value};

use super::hints::Report;

pub(crate) enum DecodeError {
    TooLarge(usize),
    Malformed(String),
    Schema { field: String, message: String },
    UnknownKey(String),
}

#[derive(Debug)]
struct StructuredDeError {
    field: Option<String>,
    message: String,
}

impl fmt::Display for StructuredDeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for StructuredDeError {}

impl de::Error for StructuredDeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self {
            field: None,
            message: msg.to_string(),
        }
    }

    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Self {
        let message = if expected.is_empty() {
            format!("unknown field `{field}`, there are no fields")
        } else {
            format!("unknown field `{field}`, expected one of {:?}", expected)
        };
        Self {
            field: Some(field.to_owned()),
            message,
        }
    }

    fn missing_field(field: &'static str) -> Self {
        Self {
            field: Some(field.to_owned()),
            message: format!("missing field `{field}`"),
        }
    }

    fn duplicate_field(field: &'static str) -> Self {
        Self {
            field: Some(field.to_owned()),
            message: format!("duplicate field `{field}`"),
        }
    }
}

struct ValueDeserializer<'de>(&'de Value);

fn visit_number<'de, V: Visitor<'de>>(
    n: &Number,
    visitor: V,
) -> Result<V::Value, StructuredDeError> {
    if let Some(u) = n.as_u64() {
        visitor.visit_u64(u)
    } else if let Some(i) = n.as_i64() {
        visitor.visit_i64(i)
    } else if let Some(f) = n.as_f64() {
        visitor.visit_f64(f)
    } else {
        Err(de::Error::custom("number out of range"))
    }
}

impl<'de> Deserializer<'de> for ValueDeserializer<'de> {
    type Error = StructuredDeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_unit(),
            Value::Bool(b) => visitor.visit_bool(*b),
            Value::Number(n) => visit_number(n, visitor),
            Value::String(s) => visitor.visit_borrowed_str(s),
            Value::Array(items) => visitor.visit_seq(ValueSeqAccess(items.iter())),
            Value::Object(map) => visitor.visit_map(ValueMapAccess {
                iter: map.iter(),
                value: None,
            }),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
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
        match self.0 {
            Value::String(s) => visitor.visit_enum(s.as_str().into_deserializer()),
            Value::Object(map) => visitor.visit_enum(ValueEnumAccess(map)),
            other => Err(de::Error::invalid_type(unexpected(other), &"string or map")),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier
    }
}

fn unexpected(value: &Value) -> de::Unexpected<'_> {
    match value {
        Value::Null => de::Unexpected::Unit,
        Value::Bool(b) => de::Unexpected::Bool(*b),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                de::Unexpected::Unsigned(u)
            } else if let Some(i) = n.as_i64() {
                de::Unexpected::Signed(i)
            } else if let Some(f) = n.as_f64() {
                de::Unexpected::Float(f)
            } else {
                de::Unexpected::Other("number")
            }
        }
        Value::String(s) => de::Unexpected::Str(s),
        Value::Array(_) => de::Unexpected::Seq,
        Value::Object(_) => de::Unexpected::Map,
    }
}

struct ValueSeqAccess<'de>(std::slice::Iter<'de, Value>);

impl<'de> SeqAccess<'de> for ValueSeqAccess<'de> {
    type Error = StructuredDeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.0
            .next()
            .map(|v| seed.deserialize(ValueDeserializer(v)))
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct ValueMapAccess<'de> {
    iter: serde_json::map::Iter<'de>,
    value: Option<&'de Value>,
}

impl<'de> MapAccess<'de> for ValueMapAccess<'de> {
    type Error = StructuredDeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some((k, v)) = self.iter.next() else {
            return Ok(None);
        };
        self.value = Some(v);
        seed.deserialize(k.as_str().into_deserializer()).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let v = self
            .value
            .take()
            .ok_or_else(|| de::Error::custom("value is missing"))?;
        seed.deserialize(ValueDeserializer(v))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

struct ValueEnumAccess<'de>(&'de Map<String, Value>);

impl<'de> EnumAccess<'de> for ValueEnumAccess<'de> {
    type Error = StructuredDeError;
    type Variant = ValueVariantAccess<'de>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let mut iter = self.0.iter();
        let Some((key, val)) = iter.next() else {
            return Err(de::Error::invalid_value(
                de::Unexpected::Map,
                &"map with a single key",
            ));
        };
        if iter.next().is_some() {
            return Err(de::Error::invalid_value(
                de::Unexpected::Map,
                &"map with a single key",
            ));
        }
        let variant = seed.deserialize(key.as_str().into_deserializer())?;
        Ok((variant, ValueVariantAccess(val)))
    }
}

struct ValueVariantAccess<'de>(&'de Value);

impl<'de> VariantAccess<'de> for ValueVariantAccess<'de> {
    type Error = StructuredDeError;

    fn unit_variant(self) -> Result<(), Self::Error> {
        match self.0 {
            Value::Null => Ok(()),
            other => Err(de::Error::invalid_type(unexpected(other), &"unit variant")),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        seed.deserialize(ValueDeserializer(self.0))
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        ValueDeserializer(self.0).deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        ValueDeserializer(self.0).deserialize_map(visitor)
    }
}

/// Strict exact decoding: bounded duplicate-key/depth/finite check via the SDK's shared
/// validator, typed decode with structured error capture, then round-trip key parity so keys
/// silently ignored by serde (internally tagged unit variants) are rejected exactly like
/// `iris-base::bounded_json::decode_exact`.
pub(crate) fn decode_exact<T: DeserializeOwned + Serialize>(
    bytes: &[u8],
    limit: usize,
) -> Result<(T, Value), DecodeError> {
    if bytes.len() > limit {
        return Err(DecodeError::TooLarge(limit));
    }
    let wire: Value = match iris_plugin_sdk::json::decode(bytes, limit) {
        Ok(v) => v,
        Err(_) => {
            return Err(DecodeError::Malformed(
                match serde_json::from_slice::<Value>(bytes) {
                    Err(e) => format!("invalid JSON: {e}"),
                    Ok(_) => "duplicate object key, nesting deeper than 32, or non-finite number"
                        .to_owned(),
                },
            ));
        }
    };
    let value = T::deserialize(ValueDeserializer(&wire)).map_err(|err| DecodeError::Schema {
        field: err.field.unwrap_or_default(),
        message: err.message,
    })?;
    let normalized = serde_json::to_value(&value)
        .map_err(|e| DecodeError::Malformed(format!("cannot normalize: {e}")))?;
    if let Some(path) = first_unknown_key(&wire, &normalized, "") {
        return Err(DecodeError::UnknownKey(path));
    }
    Ok((value, wire))
}

fn first_unknown_key(input: &Value, normalized: &Value, path: &str) -> Option<String> {
    match (input, normalized) {
        (Value::Object(a), Value::Object(b)) => a.iter().find_map(|(key, value)| {
            let child = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match b.get(key) {
                None => Some(child),
                Some(other) => first_unknown_key(value, other, &child),
            }
        }),
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Some(path.to_owned());
            }
            a.iter()
                .zip(b)
                .enumerate()
                .find_map(|(i, (x, y))| first_unknown_key(x, y, &format!("{path}[{i}]")))
        }
        _ => None,
    }
}

pub(crate) fn report_decode_error(report: &mut Report, file: &str, err: DecodeError) {
    match err {
        DecodeError::TooLarge(limit) => report.push_file(
            file,
            "too_large",
            format!("file exceeds {limit} bytes"),
            "split or simplify the document",
        ),
        DecodeError::Malformed(message) => report.push_file(
            file,
            "malformed_json",
            message,
            "fix the JSON syntax; duplicate keys are rejected",
        ),
        DecodeError::Schema { field, message } => report.push(
            file,
            None,
            &field,
            "schema",
            message,
            "match the field names and value types of the Plugin API schema exactly",
        ),
        DecodeError::UnknownKey(path) => report.push(
            file,
            None,
            &path,
            "unknown_key",
            format!("unknown key `{path}` is not part of the Plugin API schema"),
            "remove the key; unknown keys are rejected rather than ignored",
        ),
    }
}
