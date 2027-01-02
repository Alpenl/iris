//! Keep duplicate object members and silently ignored fields from changing
//! the meaning of a declaration before the public validators see it.
use super::{Diagnostic, Position};
use iris_api::v2::JSON_DEPTH_LIMIT;
use serde::{
    Serialize,
    de::{DeserializeOwned, DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::fmt;

struct Node(usize);

impl<'de> DeserializeSeed<'de> for Node {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, decoder: D) -> Result<Value, D::Error> {
        decoder.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Node {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a bounded JSON declaration")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut items: M) -> Result<Value, M::Error> {
        if self.0 >= JSON_DEPTH_LIMIT {
            return Err(M::Error::custom("object nesting"));
        }
        let mut out = Map::new();
        while let Some(key) = items.next_key::<String>()? {
            if out.contains_key(&key) {
                return Err(M::Error::custom("duplicate key"));
            }
            out.insert(key, items.next_value_seed(Node(self.0 + 1))?);
        }
        Ok(Value::Object(out))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        if self.0 >= JSON_DEPTH_LIMIT {
            return Err(A::Error::custom("array nesting"));
        }
        let mut out = Vec::new();
        while let Some(item) = items.next_element_seed(Node(self.0 + 1))? {
            out.push(item);
        }
        Ok(Value::Array(out))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        if !value.is_finite() {
            return Err(E::custom("non-finite value"));
        }
        Ok(value.into())
    }
}

fn invalid(file: &str, field: &str, err: serde_json::Error) -> Diagnostic {
    let mut problem = Diagnostic::new(
        file,
        field,
        "IRIS-PLUGIN-003",
        "invalid JSON, duplicate key, excessive nesting or incompatible field",
        "Check the field spelling, value type and nesting against the declared API.",
    );
    if err.line() != 0 {
        problem.position = Some(Position {
            line: err.line(),
            column: err.column().max(1),
        });
    }
    problem
}

pub(super) fn parse(file: &str, data: &[u8]) -> Result<Value, Diagnostic> {
    let mut decoder = serde_json::Deserializer::from_slice(data);
    let value = Node(0)
        .deserialize(&mut decoder)
        .map_err(|e| invalid(file, "$", e))?;
    decoder.end().map_err(|e| invalid(file, "$", e))?;
    Ok(value)
}

fn retained(input: &Value, shape: &shape_ser::Shape) -> bool {
    use shape_ser::Shape;
    match shape {
        Shape::Object(entries) => input.as_object().is_some_and(|map| {
            map.iter().all(|(name, v)| {
                entries
                    .binary_search_by(|(k, _)| k.as_ref().cmp(name.as_str()))
                    .is_ok_and(|idx| retained(v, &entries[idx].1))
            })
        }),
        Shape::Skipped => match input {
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
            Value::Array(items) => items.is_empty(),
            Value::Object(map) => map
                .values()
                .all(|v| !matches!(v, Value::Array(_) | Value::Object(_))),
        },
        Shape::Array(expected) => input.as_array().is_some_and(|list| {
            expected.len() == list.len()
                && list
                    .iter()
                    .zip(expected)
                    .all(|(item, shape)| retained(item, shape))
        }),
        Shape::ScalarArray(len) => input.as_array().is_some_and(|list| {
            list.len() == *len
                && list
                    .iter()
                    .all(|item| !matches!(item, Value::Array(_) | Value::Object(_)))
        }),
        Shape::Scalar => !matches!(input, Value::Array(_) | Value::Object(_)),
    }
}

pub(super) fn typed<T: DeserializeOwned + Serialize>(
    file: &str,
    field: &str,
    data: &[u8],
    wire: &Value,
) -> Result<T, Diagnostic> {
    let decoded: T = serde_json::from_slice(data).map_err(|e| invalid(file, field, e))?;
    // Internally tagged unit variants can otherwise discard unknown members, while
    // explicit empty/null values for `skip_serializing_if` fields remain legal.
    if !decoded
        .serialize(shape_ser::ShapeSerializer)
        .is_ok_and(|shape| retained(wire, &shape))
    {
        return Err(Diagnostic::new(
            file,
            field,
            "IRIS-PLUGIN-003",
            "unrecognized member",
            "Remove fields not defined by the selected declaration type.",
        ));
    }
    Ok(decoded)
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

#[cfg(test)]
mod tests {
    use super::{parse, typed};
    use iris_api::v2::Manifest;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum Tagged {
        Unit,
        Data { count: u32 },
    }

    #[test]
    fn typed_preserves_skip_serializing_if_fields_and_rejects_tagged_unit_extras() {
        let raw = br#"{
            "id": "demo.exact",
            "name": "Exact",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["ui_dock_panel"],
            "subscribe_events": ["dock_panel"],
            "dock_panels": [{"id": "notes", "title": "Notes", "speech": null}],
            "dependencies": [],
            "delivery_contracts": [],
            "viewport_gestures": {}
        }"#;
        let wire = parse("plugin.json", raw).unwrap();
        let manifest: Manifest = typed("plugin.json", "$", raw, &wire).unwrap();
        assert_eq!(manifest.dock_panels.len(), 1);
        assert!(manifest.dock_panels[0].speech.is_none());
        assert!(manifest.dependencies.is_empty());
        assert!(manifest.delivery_contracts.is_empty());
        assert!(manifest.viewport_gestures.is_empty());

        let extra_unit = br#"{"kind":"unit","unexpected":1}"#;
        let wire_extra = parse("view.json", extra_unit).unwrap();
        assert!(typed::<Tagged>("view.json", "$", extra_unit, &wire_extra).is_err());

        let ok_unit = br#"{"kind":"unit"}"#;
        let wire_ok = parse("view.json", ok_unit).unwrap();
        assert_eq!(
            typed::<Tagged>("view.json", "$", ok_unit, &wire_ok).unwrap(),
            Tagged::Unit
        );
    }
}
