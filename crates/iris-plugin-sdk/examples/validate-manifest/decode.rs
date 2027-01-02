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
    let shape = value
        .serialize(shape_ser::ShapeSerializer)
        .map_err(|e| DecodeError::Malformed(format!("cannot normalize: {e}")))?;
    if let Some(path) = first_unknown_key(&wire, &shape, "") {
        return Err(DecodeError::UnknownKey(path));
    }
    Ok((value, wire))
}

fn join_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn first_unknown_key(input: &Value, shape: &shape_ser::Shape, path: &str) -> Option<String> {
    use shape_ser::Shape;
    match shape {
        Shape::Object(entries) => match input {
            Value::Object(map) => map.iter().find_map(|(key, value)| {
                let child = join_path(path, key);
                match entries.binary_search_by(|(k, _)| k.as_ref().cmp(key.as_str())) {
                    Err(_) => Some(child),
                    Ok(idx) => first_unknown_key(value, &entries[idx].1, &child),
                }
            }),
            _ => Some(path.to_owned()),
        },
        Shape::Skipped => match input {
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
            Value::Array(items) => (!items.is_empty()).then(|| path.to_owned()),
            Value::Object(map) => map.iter().find_map(|(key, value)| {
                matches!(value, Value::Array(_) | Value::Object(_)).then(|| join_path(path, key))
            }),
        },
        Shape::Array(expected) => match input {
            Value::Array(items) if items.len() == expected.len() => items
                .iter()
                .zip(expected)
                .enumerate()
                .find_map(|(i, (x, y))| first_unknown_key(x, y, &format!("{path}[{i}]"))),
            _ => Some(path.to_owned()),
        },
        Shape::ScalarArray(len) => match input {
            Value::Array(items) if items.len() == *len => {
                items.iter().enumerate().find_map(|(i, item)| {
                    matches!(item, Value::Array(_) | Value::Object(_))
                        .then(|| format!("{path}[{i}]"))
                })
            }
            _ => Some(path.to_owned()),
        },
        Shape::Scalar => {
            matches!(input, Value::Array(_) | Value::Object(_)).then(|| path.to_owned())
        }
    }
}

mod shape_ser {
    use serde::ser::{
        self, Impossible, Serialize, SerializeMap, SerializeSeq, SerializeStruct,
        SerializeStructVariant, SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
        Serializer,
    };
    use std::{borrow::Cow, fmt};

    type KeyStr = Cow<'static, str>;

    pub(super) enum Shape {
        Scalar,
        Skipped,
        ScalarArray(usize),
        Array(Vec<Shape>),
        Object(Vec<(KeyStr, Shape)>),
    }

    fn singleton(key: &'static str, value: Shape) -> Shape {
        Shape::Object(vec![(Cow::Borrowed(key), value)])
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
    macro_rules! const_ser_fns {
        ($ret:ty => $body:expr; $($m:ident($($t:ty),*)),+ $(,)?) => {
            $(fn $m(self, $(_: $t),*) -> Result<$ret, ShapeError> { $body })+
        };
    }
    macro_rules! forward_ser_fns {
        ($ret:ty; $($m:ident($($p:ty),*)),+ $(,)?) => {
            $(fn $m<T: ?Sized + Serialize>(self, $(_: $p,)* v: &T) -> Result<$ret, ShapeError> { v.serialize(self) })+
        };
    }

    impl Serializer for ShapeSerializer {
        type Ok = Shape;
        type Error = ShapeError;
        type SerializeSeq = ShapeSeq;
        type SerializeTuple = ShapeSeq;
        type SerializeTupleStruct = ShapeSeq;
        type SerializeTupleVariant = ShapeSeq;
        type SerializeMap = ShapeMap;
        type SerializeStruct = ShapeMap;
        type SerializeStructVariant = ShapeMap;

        const_ser_fns!(Shape => Ok(Shape::Scalar);
            serialize_bool(bool), serialize_i8(i8), serialize_i16(i16), serialize_i32(i32),
            serialize_i64(i64), serialize_i128(i128), serialize_u8(u8), serialize_u16(u16),
            serialize_u32(u32), serialize_u64(u64), serialize_u128(u128), serialize_f32(f32),
            serialize_f64(f64), serialize_char(char), serialize_str(&str), serialize_none(),
            serialize_unit(), serialize_unit_struct(&'static str),
            serialize_unit_variant(&'static str, u32, &'static str),
        );
        const_ser_fns!(ShapeSeq => Ok(ShapeSeq(None, SeqKind::Scalars(0)));
            serialize_seq(Option<usize>), serialize_tuple(usize),
            serialize_tuple_struct(&'static str, usize),
        );
        forward_ser_fns!(Shape; serialize_some(), serialize_newtype_struct(&'static str));

        fn serialize_bytes(self, v: &[u8]) -> Result<Shape, ShapeError> {
            Ok(Shape::ScalarArray(v.len()))
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            v: &T,
        ) -> Result<Shape, ShapeError> {
            Ok(singleton(variant, v.serialize(self)?))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            _: usize,
        ) -> Result<ShapeSeq, ShapeError> {
            Ok(ShapeSeq(Some(variant), SeqKind::Scalars(0)))
        }
        fn serialize_map(self, len: Option<usize>) -> Result<ShapeMap, ShapeError> {
            Ok(ShapeMap::new(None, len.unwrap_or(0)))
        }
        fn serialize_struct(self, _: &'static str, len: usize) -> Result<ShapeMap, ShapeError> {
            Ok(ShapeMap::new(None, len))
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            variant: &'static str,
            len: usize,
        ) -> Result<ShapeMap, ShapeError> {
            Ok(ShapeMap::new(Some(variant), len))
        }
    }

    fn wrap_variant(variant: Option<&'static str>, inner: Shape) -> Result<Shape, ShapeError> {
        Ok(match variant {
            Some(v) => singleton(v, inner),
            None => inner,
        })
    }

    enum SeqKind {
        Scalars(usize),
        Mixed(Vec<Shape>),
    }
    pub(super) struct ShapeSeq(Option<&'static str>, SeqKind);
    impl ShapeSeq {
        fn push<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            match (&mut self.1, v.serialize(ShapeSerializer)?) {
                (SeqKind::Scalars(n), Shape::Scalar) => *n += 1,
                (slot @ SeqKind::Scalars(_), other) => {
                    let SeqKind::Scalars(n) = *slot else {
                        unreachable!()
                    };
                    let mut items = Vec::with_capacity(n + 1);
                    items.extend((0..n).map(|_| Shape::Scalar));
                    items.push(other);
                    *slot = SeqKind::Mixed(items);
                }
                (SeqKind::Mixed(items), other) => items.push(other),
            }
            Ok(())
        }
        fn finish(self) -> Result<Shape, ShapeError> {
            wrap_variant(
                self.0,
                match self.1 {
                    SeqKind::Scalars(n) => Shape::ScalarArray(n),
                    SeqKind::Mixed(items) => Shape::Array(items),
                },
            )
        }
    }
    macro_rules! impl_seq_ser {
        ($($tr:ident::$f:ident),+ $(,)?) => {
            $(impl $tr for ShapeSeq {
                type Ok = Shape;
                type Error = ShapeError;
                fn $f<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> { self.push(v) }
                fn end(self) -> Result<Shape, ShapeError> { self.finish() }
            })+
        };
    }
    impl_seq_ser!(
        SerializeSeq::serialize_element,
        SerializeTuple::serialize_element,
        SerializeTupleStruct::serialize_field,
        SerializeTupleVariant::serialize_field,
    );

    pub(super) struct ShapeMap(Option<&'static str>, Vec<(KeyStr, Shape)>, Option<KeyStr>);
    impl ShapeMap {
        fn new(variant: Option<&'static str>, len: usize) -> Self {
            Self(variant, Vec::with_capacity(len), None)
        }
        fn finish(mut self) -> Result<Shape, ShapeError> {
            self.1.reverse();
            self.1.sort_by(|a, b| a.0.cmp(&b.0));
            self.1.dedup_by(|next, kept| next.0 == kept.0);
            wrap_variant(self.0, Shape::Object(self.1))
        }
    }
    impl SerializeMap for ShapeMap {
        type Ok = Shape;
        type Error = ShapeError;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), ShapeError> {
            self.2 = Some(k.serialize(MapKeyStr)?);
            Ok(())
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), ShapeError> {
            let key = self.2.take().ok_or(ShapeError)?;
            self.1.push((key, v.serialize(ShapeSerializer)?));
            Ok(())
        }
        fn end(self) -> Result<Shape, ShapeError> {
            self.finish()
        }
    }
    macro_rules! impl_struct_ser {
        ($($tr:ident),+ $(,)?) => {
            $(impl $tr for ShapeMap {
                type Ok = Shape;
                type Error = ShapeError;
                fn serialize_field<T: ?Sized + Serialize>(&mut self, k: &'static str, v: &T) -> Result<(), ShapeError> {
                    self.1.push((Cow::Borrowed(k), v.serialize(ShapeSerializer)?));
                    Ok(())
                }
                fn skip_field(&mut self, k: &'static str) -> Result<(), ShapeError> {
                    self.1.push((Cow::Borrowed(k), Shape::Skipped));
                    Ok(())
                }
                fn end(self) -> Result<Shape, ShapeError> { self.finish() }
            })+
        };
    }
    impl_struct_ser!(SerializeStruct, SerializeStructVariant);

    struct MapKeyStr;
    macro_rules! key_to_str {
        ($($m:ident($t:ty)),+ $(,)?) => {
            $(fn $m(self, v: $t) -> Result<KeyStr, ShapeError> { Ok(Cow::Owned(v.to_string())) })+
        };
    }
    impl Serializer for MapKeyStr {
        type Ok = KeyStr;
        type Error = ShapeError;
        type SerializeSeq = Impossible<KeyStr, ShapeError>;
        type SerializeTuple = Impossible<KeyStr, ShapeError>;
        type SerializeTupleStruct = Impossible<KeyStr, ShapeError>;
        type SerializeTupleVariant = Impossible<KeyStr, ShapeError>;
        type SerializeMap = Impossible<KeyStr, ShapeError>;
        type SerializeStruct = Impossible<KeyStr, ShapeError>;
        type SerializeStructVariant = Impossible<KeyStr, ShapeError>;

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
        const_ser_fns!(KeyStr => Err(ShapeError);
            serialize_f32(f32), serialize_f64(f64), serialize_bytes(&[u8]),
            serialize_none(), serialize_unit(), serialize_unit_struct(&'static str),
        );
        const_ser_fns!(Impossible<KeyStr, ShapeError> => Err(ShapeError);
            serialize_seq(Option<usize>), serialize_tuple(usize),
            serialize_tuple_struct(&'static str, usize),
            serialize_tuple_variant(&'static str, u32, &'static str, usize),
            serialize_map(Option<usize>), serialize_struct(&'static str, usize),
            serialize_struct_variant(&'static str, u32, &'static str, usize),
        );
        forward_ser_fns!(KeyStr; serialize_some(), serialize_newtype_struct(&'static str));
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            v: &'static str,
        ) -> Result<KeyStr, ShapeError> {
            Ok(Cow::Borrowed(v))
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<KeyStr, ShapeError> {
            Err(ShapeError)
        }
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
