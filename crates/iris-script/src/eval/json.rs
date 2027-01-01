//! Single-pass streaming JSON parsing, direct bounded stringification, and JS <-> serde_json conversions.
use super::Vm;
use crate::{
    error::{ScriptError, SourceSpan},
    heap::Heap,
    limits::Limits,
    types::HostBridge,
    validate::is_forbidden_property,
    value::{ArrId, JsObject, ObjId, Value},
};
use serde::{
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    ser::{Serialize, SerializeMap, SerializeSeq, Serializer},
};
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use std::{borrow::Cow, cell::RefCell, fmt, io, sync::Arc, time::Instant};

const MAX_JSON_DEPTH: usize = 64;
const I64_UPPER_BOUND: f64 = 9_223_372_036_854_775_808.0;

#[derive(Clone, Copy)]
enum JsonBudgetError {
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
    #[inline]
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

impl io::Write for BoundedWriter {
    #[inline]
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

struct VmParseCtx<'a> {
    vm: &'a mut Vm,
    host: &'a mut dyn HostBridge,
    span: Option<SourceSpan>,
    abort: Option<ScriptError>,
}

impl VmParseCtx<'_> {
    #[inline]
    fn fail<E: de::Error>(&mut self, err: ScriptError) -> E {
        self.abort = Some(err);
        E::custom("sandbox trap")
    }
}

struct VmValueSeed<'a, 'ctx> {
    ctx: &'a mut VmParseCtx<'ctx>,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for VmValueSeed<'_, '_> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        if let Err(err) = self.ctx.vm.step(self.ctx.host) {
            return Err(self.ctx.fail(err));
        }
        if self.depth > MAX_JSON_DEPTH {
            return Err(self.ctx.fail(ScriptError::runtime(
                "JSON nesting depth exceeded",
                self.ctx.span,
            )));
        }
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for VmValueSeed<'_, '_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
        Ok(Value::Bool(b))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v as f64))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v as f64))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Value::Number(v))
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<Value, E> {
        self.ctx
            .vm
            .heap
            .alloc_str(s)
            .map(Value::String)
            .map_err(|e| self.ctx.fail(e))
    }

    fn visit_string<E: de::Error>(self, s: String) -> Result<Value, E> {
        self.ctx
            .vm
            .heap
            .alloc_string(s)
            .map(Value::String)
            .map_err(|e| self.ctx.fail(e))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(64));
        while let Some(elem) = seq.next_element_seed(VmValueSeed {
            ctx: self.ctx,
            depth: self.depth + 1,
        })? {
            if let Err(e) = self.ctx.vm.check_collection_len(items.len() + 1) {
                return Err(self.ctx.fail(e));
            }
            items.push(elem);
        }
        self.ctx
            .vm
            .heap
            .alloc_array(items)
            .map(Value::Array)
            .map_err(|e| self.ctx.fail(e))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
        let mut obj = JsObject::with_capacity(map.size_hint().unwrap_or(0).min(32));
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if is_forbidden_property(&key) {
                return Err(self
                    .ctx
                    .fail(ScriptError::forbidden_prop(key.as_ref(), self.ctx.span)));
            }
            if key.len() > self.ctx.vm.limits.max_string_bytes {
                let limit = self.ctx.vm.limits.max_string_bytes;
                return Err(self.ctx.fail(ScriptError::StringLimitExceeded { limit }));
            }
            let span = self.ctx.span;
            let val = map.next_value_seed(VmValueSeed {
                ctx: self.ctx,
                depth: self.depth + 1,
            })?;
            if let Err(e) =
                self.ctx
                    .vm
                    .insert_obj_prop(&mut obj, Arc::from(key.as_ref()), val, span)
            {
                return Err(self.ctx.fail(e));
            }
        }
        self.ctx
            .vm
            .heap
            .alloc_object(obj)
            .map(Value::Object)
            .map_err(|e| self.ctx.fail(e))
    }
}

struct DirectStringifyState<'a> {
    steps: u64,
    seen_objs: Vec<ObjId>,
    seen_arrs: Vec<ArrId>,
    budget: JsonBudget,
    abort: Option<ScriptError>,
    host: &'a dyn HostBridge,
}

struct DirectJsonNode<'a, 'h> {
    heap: &'a Heap,
    limits: &'a Limits,
    started: Instant,
    span: Option<SourceSpan>,
    state: &'a RefCell<DirectStringifyState<'h>>,
    val: &'a Value,
    depth: usize,
}

impl DirectJsonNode<'_, '_> {
    fn step_and_charge<S: Serializer>(&self, bytes: usize) -> Result<(), S::Error> {
        use serde::ser::Error;
        let mut st = self.state.borrow_mut();
        let host = st.host;
        if let Err(e) = Vm::step_parts(&mut st.steps, self.limits, self.started, host) {
            st.abort = Some(e);
            return Err(S::Error::custom("sandbox trap"));
        }
        if self.depth > MAX_JSON_DEPTH {
            st.abort = Some(ScriptError::runtime(
                "JSON serialization depth exceeded",
                self.span,
            ));
            return Err(S::Error::custom("depth"));
        }
        if let Err(e) = st.budget.charge(bytes) {
            st.abort = Some(e);
            return Err(S::Error::custom("budget"));
        }
        Ok(())
    }
}

impl Serialize for DirectJsonNode<'_, '_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error;
        match self.val {
            Value::Undefined | Value::Null => {
                self.step_and_charge::<S>(4)?;
                serializer.serialize_unit()
            }
            Value::Closure(_) | Value::Native(_) if self.depth > 0 => {
                self.step_and_charge::<S>(4)?;
                serializer.serialize_unit()
            }
            Value::Bool(b) => {
                self.step_and_charge::<S>(if *b { 4 } else { 5 })?;
                serializer.serialize_bool(*b)
            }
            Value::Number(n) => {
                self.step_and_charge::<S>(8)?;
                if !n.is_finite() {
                    serializer.serialize_unit()
                } else if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n < I64_UPPER_BOUND {
                    serializer.serialize_i64(*n as i64)
                } else {
                    serializer.serialize_f64(*n)
                }
            }
            Value::String(s) => {
                self.step_and_charge::<S>(s.len().saturating_add(2))?;
                serializer.serialize_str(s)
            }
            Value::Array(arr_id) => {
                let items = self.heap.arr(*arr_id);
                self.step_and_charge::<S>(2usize.saturating_add(items.len().saturating_sub(1)))?;
                {
                    let mut st = self.state.borrow_mut();
                    if st.seen_arrs.contains(arr_id) {
                        st.abort = Some(ScriptError::runtime(
                            "cannot serialize cyclic array to JSON",
                            self.span,
                        ));
                        return Err(S::Error::custom("cycle"));
                    }
                    st.seen_arrs.push(*arr_id);
                }
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    if let Err(err) = seq.serialize_element(&Self {
                        val: item,
                        depth: self.depth + 1,
                        ..*self
                    }) {
                        self.state.borrow_mut().seen_arrs.pop();
                        return Err(err);
                    }
                }
                self.state.borrow_mut().seen_arrs.pop();
                seq.end()
            }
            Value::Object(obj_id) => {
                self.step_and_charge::<S>(2)?;
                {
                    let mut st = self.state.borrow_mut();
                    if st.seen_objs.contains(obj_id) {
                        st.abort = Some(ScriptError::runtime(
                            "cannot serialize cyclic object to JSON",
                            self.span,
                        ));
                        return Err(S::Error::custom("cycle"));
                    }
                    st.seen_objs.push(*obj_id);
                }
                let mut map = serializer.serialize_map(None)?;
                for (k, v) in self.heap.obj(*obj_id).iter() {
                    if matches!(v, Value::Undefined | Value::Closure(_) | Value::Native(_)) {
                        continue;
                    }
                    if let Err(e) = self
                        .state
                        .borrow_mut()
                        .budget
                        .charge(k.len().saturating_add(4))
                    {
                        let mut st = self.state.borrow_mut();
                        st.seen_objs.pop();
                        st.abort = Some(e);
                        return Err(S::Error::custom("budget"));
                    }
                    if let Err(err) = map.serialize_entry(
                        k,
                        &Self {
                            val: v,
                            depth: self.depth + 1,
                            ..*self
                        },
                    ) {
                        self.state.borrow_mut().seen_objs.pop();
                        return Err(err);
                    }
                }
                self.state.borrow_mut().seen_objs.pop();
                map.end()
            }
            _ => {
                self.step_and_charge::<S>(2)?;
                serializer.serialize_map(Some(0))?.end()
            }
        }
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
            return Err(ScriptError::runtime("JSON nesting depth exceeded", span));
        }
        match json {
            JsonValue::Null => Ok(Value::Null),
            JsonValue::Bool(b) => Ok(Value::Bool(*b)),
            JsonValue::Number(n) => Ok(Value::Number(n.as_f64().unwrap_or(f64::NAN))),
            JsonValue::String(s) => Ok(Value::String(self.heap.alloc_str(s)?)),
            JsonValue::Array(items) => {
                self.check_collection_len(items.len())?;
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.json_to_value(item, depth + 1, span, host)?);
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            JsonValue::Object(map) => {
                self.check_collection_len(map.len())?;
                let mut obj = JsObject::with_capacity(map.len());
                for (k, v) in map {
                    if is_forbidden_property(k) {
                        return Err(ScriptError::forbidden_prop(k, span));
                    }
                    if k.len() > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                    let val = self.json_to_value(v, depth + 1, span, host)?;
                    obj.insert_new(Arc::from(k.as_str()), val);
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

    fn serialize_with_budget<R>(
        &mut self,
        val: &Value,
        limit: usize,
        error: JsonBudgetError,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
        run: impl FnOnce(&DirectJsonNode<'_, '_>) -> Result<R, serde_json::Error>,
    ) -> Result<R, ScriptError> {
        let state = RefCell::new(DirectStringifyState {
            steps: self.steps,
            seen_objs: Vec::new(),
            seen_arrs: Vec::new(),
            budget: JsonBudget {
                used: 0,
                limit,
                error,
            },
            abort: None,
            host,
        });
        let root = DirectJsonNode {
            heap: &self.heap,
            limits: &self.limits,
            started: self.started,
            span,
            state: &state,
            val,
            depth: 0,
        };
        let res = run(&root);
        let finished = state.into_inner();
        self.steps = finished.steps;
        if let Some(trap) = finished.abort {
            return Err(trap);
        }
        res.map_err(|err| ScriptError::runtime(format!("JSON serialization failed: {err}"), span))
    }

    pub(super) fn value_to_json(
        &mut self,
        val: &Value,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<JsonValue, ScriptError> {
        let limit = self.limits.max_heap_bytes.min(self.limits.max_string_bytes);
        match val {
            Value::Undefined | Value::Null if limit >= 4 => {
                self.step(host)?;
                return Ok(JsonValue::Null);
            }
            Value::Bool(b) if limit >= 5 => {
                self.step(host)?;
                return Ok(JsonValue::Bool(*b));
            }
            Value::Number(n) if limit >= 8 => {
                self.step(host)?;
                return Ok(if !n.is_finite() {
                    JsonValue::Null
                } else if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n < I64_UPPER_BOUND {
                    JsonValue::Number(JsonNumber::from(*n as i64))
                } else {
                    JsonNumber::from_f64(*n).map_or(JsonValue::Null, JsonValue::Number)
                });
            }
            Value::String(s) if s.len().saturating_add(2) <= limit => {
                self.step(host)?;
                return Ok(JsonValue::String(s.to_string()));
            }
            Value::Closure(_)
            | Value::Native(_)
            | Value::Regex(_)
            | Value::Element(_)
            | Value::Namespace(_)
                if limit >= 2 =>
            {
                self.step(host)?;
                return Ok(JsonValue::Object(JsonMap::new()));
            }
            _ => {}
        }
        let heap_lim = self.limits.max_heap_bytes;
        self.serialize_with_budget(
            val,
            limit,
            JsonBudgetError::HeapLimit(heap_lim),
            span,
            host,
            |root| serde_json::to_value(root),
        )
    }

    pub(super) fn native_json_parse(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let first = args
            .first()
            .ok_or_else(|| ScriptError::runtime("JSON.parse requires a string argument", span))?;
        let owned;
        let input: &str = match first {
            Value::String(s) => s.as_str(),
            other => {
                owned = self.value_to_string(other, host)?;
                owned.as_str()
            }
        };
        if input.len() > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        let mut de = serde_json::Deserializer::from_str(input);
        let mut ctx = VmParseCtx {
            vm: self,
            host,
            span,
            abort: None,
        };
        let value = match (VmValueSeed {
            ctx: &mut ctx,
            depth: 0,
        })
        .deserialize(&mut de)
        {
            Ok(val) => val,
            Err(err) => {
                return Err(ctx.abort.unwrap_or_else(|| {
                    ScriptError::runtime(format!("JSON.parse failed: {err}"), span)
                }));
            }
        };
        de.end()
            .map_err(|err| ScriptError::runtime(format!("JSON.parse failed: {err}"), span))?;
        Ok(value)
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
        let indent = match args.get(2) {
            Some(Value::Number(n)) if n.is_finite() && *n > 0.0 => {
                Some(" ".repeat((*n as usize).min(10)))
            }
            Some(Value::String(s)) if !s.is_empty() => Some(s.chars().take(10).collect()),
            _ => None,
        };
        let mut writer = BoundedWriter {
            buf: Vec::with_capacity(128.min(max_bytes)),
            limit: max_bytes,
            exceeded: false,
        };
        let res = self.serialize_with_budget(
            first,
            max_bytes,
            JsonBudgetError::StringLimit(max_bytes),
            span,
            host,
            |root| {
                if let Some(ref indent) = indent {
                    let fmt = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
                    root.serialize(&mut serde_json::Serializer::with_formatter(
                        &mut writer,
                        fmt,
                    ))
                } else {
                    root.serialize(&mut serde_json::Serializer::new(&mut writer))
                }
            },
        );
        if writer.exceeded {
            return Err(ScriptError::StringLimitExceeded { limit: max_bytes });
        }
        res?;
        let raw = String::from_utf8(writer.buf)
            .map_err(|_| ScriptError::runtime("JSON.stringify produced invalid UTF-8", span))?;
        Ok(Value::String(self.heap.alloc_string(raw)?))
    }
}
