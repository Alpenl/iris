//! Bounded JSON parsing, stringification, and JS <-> serde_json conversions.
use super::Vm;
use crate::{
    error::{ScriptError, SourceSpan},
    types::HostBridge,
    validate::is_forbidden_property,
    value::{ArrId, JsObject, ObjId, Value},
};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use std::{collections::HashSet, io};

const MAX_JSON_DEPTH: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum JsonBudgetError {
    StringLimit(usize),
    HeapLimit(usize),
}

impl JsonBudgetError {
    fn into_error(self) -> ScriptError {
        match self {
            Self::StringLimit(limit) => ScriptError::StringLimitExceeded { limit },
            Self::HeapLimit(limit) => ScriptError::HeapLimitExceeded { limit },
        }
    }
}

struct JsonBudget {
    used: usize,
    limit: usize,
    error: JsonBudgetError,
}

impl JsonBudget {
    fn charge(&mut self, bytes: usize) -> Result<(), ScriptError> {
        let next = self.used.saturating_add(bytes);
        if next > self.limit {
            return Err(self.error.into_error());
        }
        self.used = next;
        Ok(())
    }
}

struct BoundedWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl io::Write for BoundedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("string limit exceeded"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Vm {
    pub(super) fn json_to_value(
        &mut self,
        json: &JsonValue,
        depth: usize,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.step(host)?;
        if depth > MAX_JSON_DEPTH {
            return Err(ScriptError::Runtime {
                message: "JSON nesting depth exceeded".into(),
                span,
            });
        }
        match json {
            JsonValue::Null => Ok(Value::Null),
            JsonValue::Bool(b) => Ok(Value::Bool(*b)),
            JsonValue::Number(n) => Ok(Value::Number(n.as_f64().unwrap_or(f64::NAN))),
            JsonValue::String(s) => Ok(Value::String(self.heap.alloc_string(s.clone())?)),
            JsonValue::Array(items) => {
                if items.len() > self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.json_to_value(item, depth + 1, span, host)?);
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            JsonValue::Object(map) => {
                if map.len() > self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                let mut obj = JsObject::new();
                for (k, v) in map {
                    if is_forbidden_property(k) {
                        return Err(ScriptError::ForbiddenProperty {
                            name: k.clone(),
                            span,
                        });
                    }
                    if k.len() > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                    let val = self.json_to_value(v, depth + 1, span, host)?;
                    obj.set(k.clone(), val, span)?;
                    if obj.key_bytes() > self.limits.max_heap_bytes {
                        return Err(ScriptError::HeapLimitExceeded {
                            limit: self.limits.max_heap_bytes,
                        });
                    }
                }
                Ok(Value::Object(self.heap.alloc_object(obj)?))
            }
        }
    }

    pub(super) fn value_to_json(
        &mut self,
        val: &Value,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<JsonValue, ScriptError> {
        let limit = self.limits.max_heap_bytes.min(self.limits.max_string_bytes);
        self.value_to_json_bounded(
            val,
            limit,
            JsonBudgetError::HeapLimit(self.limits.max_heap_bytes),
            span,
            host,
        )
    }

    fn value_to_json_bounded(
        &mut self,
        val: &Value,
        byte_limit: usize,
        error: JsonBudgetError,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<JsonValue, ScriptError> {
        let mut seen_objs = HashSet::new();
        let mut seen_arrs = HashSet::new();
        let mut budget = JsonBudget {
            used: 0,
            limit: byte_limit,
            error,
        };
        self.value_to_json_inner(
            val,
            0,
            &mut seen_objs,
            &mut seen_arrs,
            &mut budget,
            span,
            host,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn value_to_json_inner(
        &mut self,
        val: &Value,
        depth: usize,
        seen_objs: &mut HashSet<ObjId>,
        seen_arrs: &mut HashSet<ArrId>,
        budget: &mut JsonBudget,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<JsonValue, ScriptError> {
        self.step(host)?;
        if depth > MAX_JSON_DEPTH {
            return Err(ScriptError::Runtime {
                message: "JSON serialization depth exceeded".into(),
                span,
            });
        }
        match val {
            Value::Undefined | Value::Null => {
                budget.charge(4)?;
                Ok(JsonValue::Null)
            }
            Value::Bool(b) => {
                budget.charge(if *b { 4 } else { 5 })?;
                Ok(JsonValue::Bool(*b))
            }
            Value::Number(n) => {
                budget.charge(8)?;
                if !n.is_finite() {
                    Ok(JsonValue::Null)
                } else if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 {
                    Ok(JsonValue::Number(JsonNumber::from(*n as i64)))
                } else {
                    Ok(JsonNumber::from_f64(*n)
                        .map(JsonValue::Number)
                        .unwrap_or(JsonValue::Null))
                }
            }
            Value::String(s) => {
                budget.charge(s.len().saturating_add(2))?;
                Ok(JsonValue::String(s.to_string()))
            }
            Value::Array(arr_id) => {
                if !seen_arrs.insert(*arr_id) {
                    return Err(ScriptError::Runtime {
                        message: "cannot serialize cyclic array to JSON".into(),
                        span,
                    });
                }
                let items: Vec<Value> = self.heap.arr(*arr_id).to_vec();
                budget.charge(2usize.saturating_add(items.len().saturating_sub(1)))?;
                let mut out = Vec::with_capacity(items.len());
                for item in &items {
                    if matches!(
                        item,
                        Value::Undefined | Value::Closure(_) | Value::Native(_)
                    ) {
                        budget.charge(4)?;
                        out.push(JsonValue::Null);
                    } else {
                        out.push(self.value_to_json_inner(
                            item,
                            depth + 1,
                            seen_objs,
                            seen_arrs,
                            budget,
                            span,
                            host,
                        )?);
                    }
                }
                seen_arrs.remove(arr_id);
                Ok(JsonValue::Array(out))
            }
            Value::Object(obj_id) => {
                if !seen_objs.insert(*obj_id) {
                    return Err(ScriptError::Runtime {
                        message: "cannot serialize cyclic object to JSON".into(),
                        span,
                    });
                }
                let entries: Vec<(String, Value)> = self
                    .heap
                    .obj(*obj_id)
                    .iter()
                    .map(|(k, v)| (k.to_owned(), v.clone()))
                    .collect();
                budget.charge(2)?;
                let mut map = JsonMap::with_capacity(entries.len());
                for (k, v) in &entries {
                    if matches!(v, Value::Undefined | Value::Closure(_) | Value::Native(_)) {
                        continue;
                    }
                    budget.charge(k.len().saturating_add(4))?;
                    let jv = self.value_to_json_inner(
                        v,
                        depth + 1,
                        seen_objs,
                        seen_arrs,
                        budget,
                        span,
                        host,
                    )?;
                    map.insert(k.clone(), jv);
                }
                seen_objs.remove(obj_id);
                Ok(JsonValue::Object(map))
            }
            Value::Closure(_)
            | Value::Native(_)
            | Value::Namespace(_)
            | Value::Regex(_)
            | Value::Element(_) => {
                budget.charge(2)?;
                Ok(JsonValue::Object(JsonMap::new()))
            }
        }
    }

    pub(super) fn native_json_parse(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let input = match args.first() {
            Some(v) => self.value_to_string(v, host)?,
            None => {
                return Err(ScriptError::Runtime {
                    message: "JSON.parse requires a string argument".into(),
                    span,
                });
            }
        };
        if input.len() > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        let parsed: JsonValue =
            serde_json::from_str(&input).map_err(|err| ScriptError::Runtime {
                message: format!("JSON.parse failed: {err}"),
                span,
            })?;
        self.json_to_value(&parsed, 0, span, host)
    }

    pub(super) fn native_json_stringify(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let Some(first) = args.first() else {
            return Ok(Value::Undefined);
        };
        if matches!(
            first,
            Value::Undefined | Value::Closure(_) | Value::Native(_)
        ) {
            return Ok(Value::Undefined);
        }
        let max_bytes = self.limits.max_string_bytes;
        let json = self.value_to_json_bounded(
            first,
            max_bytes,
            JsonBudgetError::StringLimit(max_bytes),
            span,
            host,
        )?;
        let indent = match args.get(2) {
            Some(Value::Number(n)) if n.is_finite() && *n > 0.0 => {
                let count = (*n as usize).min(10);
                Some(" ".repeat(count))
            }
            Some(Value::String(s)) if !s.is_empty() => Some(s.chars().take(10).collect::<String>()),
            _ => None,
        };
        let mut writer = BoundedWriter::new(max_bytes);
        let ser_res = if let Some(indent) = indent {
            let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
            let mut ser = serde_json::Serializer::with_formatter(&mut writer, formatter);
            serde::Serialize::serialize(&json, &mut ser)
        } else {
            let mut ser = serde_json::Serializer::new(&mut writer);
            serde::Serialize::serialize(&json, &mut ser)
        };
        if writer.exceeded {
            return Err(ScriptError::StringLimitExceeded { limit: max_bytes });
        }
        ser_res.map_err(|err| ScriptError::Runtime {
            message: format!("JSON.stringify failed: {err}"),
            span,
        })?;
        let raw = String::from_utf8(writer.buf).map_err(|_| ScriptError::Runtime {
            message: "JSON.stringify produced invalid UTF-8".into(),
            span,
        })?;
        Ok(Value::String(self.heap.alloc_string(raw)?))
    }
}
