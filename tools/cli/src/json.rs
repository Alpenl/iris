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

fn retained(input: &Value, decoded: &Value) -> bool {
    match input {
        Value::Object(map) => map
            .iter()
            .all(|(name, v)| decoded.get(name).is_some_and(|d| retained(v, d))),
        Value::Array(items) => decoded.as_array().is_some_and(|list| {
            items.len() == list.len() && items.iter().zip(list).all(|(a, b)| retained(a, b))
        }),
        _ => true,
    }
}

pub(super) fn typed<T: DeserializeOwned + Serialize>(
    file: &str,
    field: &str,
    data: &[u8],
    wire: &Value,
) -> Result<T, Diagnostic> {
    let decoded: T = serde_json::from_slice(data).map_err(|e| invalid(file, field, e))?;
    // Internally tagged unit variants can otherwise discard unknown members.
    if !serde_json::to_value(&decoded).is_ok_and(|normalized| retained(wire, &normalized)) {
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
