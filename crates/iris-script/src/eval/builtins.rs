//! Safe, fuel-metered built-in functions and prototype methods (zero ambient OS/net/fs access).
use super::{Vm, check_forbidden_prop, parse_array_index, parse_array_length};
use crate::{
    error::{HostError, ScriptError, SourceSpan},
    heap::{STRING_OVERHEAD_BYTES, VALUE_SLOT_BYTES},
    regex::{CompiledRegex, RegexScratch, RegexText},
    types::HostBridge,
    value::{
        ArrId, ArrayOp, JsObject, JsStr, MathOp, NativeFn, NumberOp, ObjectOp, RegexOp, StringOp,
        Value, format_js_number, to_int32, to_uint32,
    },
};
use std::sync::Arc;

impl Vm {
    #[inline]
    pub(super) fn check_collection_len(&self, next: usize) -> Result<(), ScriptError> {
        if next > self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        Ok(())
    }

    #[inline]
    pub(super) fn push_bounded(&self, out: &mut String, piece: &str) -> Result<(), ScriptError> {
        if out.len().saturating_add(piece.len()) > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        out.push_str(piece);
        Ok(())
    }

    #[inline]
    fn call_host<T>(&self, res: Result<T, HostError>) -> Result<T, ScriptError> {
        res.map_err(|err| ScriptError::from_host(err, self.limits.timeout))
    }

    fn require_str_arg(
        args: &[Value],
        msg: &'static str,
        span: Option<SourceSpan>,
    ) -> Result<JsStr, ScriptError> {
        match args.first() {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(ScriptError::runtime(msg, span)),
        }
    }

    fn arg_str(
        &mut self,
        args: &[Value],
        idx: usize,
        default: &str,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        match args.get(idx) {
            Some(Value::String(s)) => Ok(s.to_string()),
            Some(v) => self.value_to_string(v, host),
            None => Ok(default.to_owned()),
        }
    }

    fn opt_arg_str(
        &mut self,
        arg: Option<&Value>,
        default: &str,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        match arg {
            None | Some(Value::Undefined) => Ok(default.to_owned()),
            Some(Value::String(s)) => Ok(s.to_string()),
            Some(v) => self.value_to_string(v, host),
        }
    }

    fn arg_regex(
        &mut self,
        arg: Option<&Value>,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Arc<CompiledRegex>, ScriptError> {
        if let Some(Value::Regex(re)) = arg {
            return Ok(re.clone());
        }
        let pat = match arg {
            Some(v) => self.value_to_string(v, host)?,
            None => String::new(),
        };
        self.heap
            .alloc_regex(CompiledRegex::compile(&pat, "", span)?)
    }

    fn alloc_single_match(&mut self, matched: &str) -> Result<Value, ScriptError> {
        let m = Value::String(self.heap.alloc_str(matched)?);
        Ok(Value::Array(self.heap.alloc_array(vec![m])?))
    }

    pub(super) fn call_native(
        &mut self,
        func: NativeFn,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.step(host)?;
        if matches!(
            func,
            NativeFn::CommandsRun
                | NativeFn::MediaGet
                | NativeFn::MediaSet
                | NativeFn::MediaUpdate
                | NativeFn::UiToast
                | NativeFn::ResourceReadText
        ) {
            self.check_budget(host)?;
        }
        match func {
            NativeFn::CreateElement => self.native_create_element(args, span, host),
            NativeFn::UiComponent(kind) => self.native_ui_component(kind, args, span, host),
            NativeFn::UiListHelper => self.native_ui_list_helper(args, span, host),
            NativeFn::UiTextHelper => self.native_ui_text_helper(args, span, host),

            NativeFn::CommandsRun => {
                let cmd =
                    Self::require_str_arg(args, "commands.run requires a string command id", span)?;
                self.charge_command()?;
                self.call_host(host.run_command(&cmd))
                    .map(|()| Value::Undefined)
            }
            NativeFn::MediaGet => {
                let key =
                    Self::require_str_arg(args, "state.media.get requires a string key", span)?;
                match self.call_host(host.media_get(&key))? {
                    Some(json) => self.json_to_value(&json, 0, span, host),
                    None => Ok(args.get(1).cloned().unwrap_or(Value::Undefined)),
                }
            }
            NativeFn::MediaSet => {
                let key =
                    Self::require_str_arg(args, "state.media.set requires a string key", span)?;
                let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                let json = self.value_to_json(&val, span, host)?;
                self.call_host(host.media_set(&key, json))
                    .map(|()| Value::Undefined)
            }
            NativeFn::MediaUpdate => {
                let key =
                    Self::require_str_arg(args, "state.media.update requires a string key", span)?;
                let (initial, updater) = match (args.get(1), args.get(2)) {
                    (Some(init), Some(func)) if func.is_callable() => (init.clone(), func.clone()),
                    (Some(func), None) if func.is_callable() => (Value::Undefined, func.clone()),
                    _ => {
                        return Err(ScriptError::runtime(
                            "state.media.update requires an updater function",
                            span,
                        ));
                    }
                };
                let current = match self.call_host(host.media_get(&key))? {
                    Some(json) => self.json_to_value(&json, 0, span, host)?,
                    None => initial,
                };
                let next = self.call_value(updater, Value::Undefined, &[current], span, host)?;
                self.check_budget(host)?;
                let next_json = self.value_to_json(&next, span, host)?;
                self.call_host(host.media_set(&key, next_json))
                    .map(|()| next)
            }
            NativeFn::UiToast => {
                let text = self.arg_str(args, 0, "", host)?;
                if text.len() > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                self.charge_command()?;
                self.call_host(host.toast(&text)).map(|()| Value::Undefined)
            }
            NativeFn::ResourceReadText => {
                let max_bytes = self.limits.max_string_bytes;
                let parse_limit = |v: Option<&Value>, msg: &str| match v {
                    None | Some(Value::Undefined | Value::Null) => Ok(max_bytes),
                    Some(Value::Number(n)) if n.is_finite() && *n >= 0.0 => Ok(*n as usize),
                    _ => Err(ScriptError::runtime(msg, span)),
                };
                let requested = match args.first() {
                    Some(Value::Object(oid)) => parse_limit(
                        self.heap.obj(*oid).get("maxBytes"),
                        "resource.readText maxBytes must be a non-negative number",
                    )?,
                    other => parse_limit(
                        other,
                        "resource.readText expects an optional options object",
                    )?,
                };
                let text = self.call_host(host.read_text(requested.min(max_bytes)))?;
                Ok(Value::String(self.heap.alloc_string(text)?))
            }

            NativeFn::ArrayCtor => {
                if let [Value::Number(n)] = args {
                    let len = parse_array_length(*n, span)?;
                    self.check_collection_len(len)?;
                    return Ok(Value::Array(
                        self.heap.alloc_array(vec![Value::Undefined; len])?,
                    ));
                }
                Ok(Value::Array(self.heap.alloc_array(args.to_vec())?))
            }
            NativeFn::ObjectCtor => match args.first() {
                Some(val @ (Value::Object(_) | Value::Array(_))) => Ok(val.clone()),
                _ => Ok(Value::Object(self.heap.alloc_object(JsObject::new())?)),
            },
            NativeFn::StringCtor => match args.first() {
                None => Ok(Value::String(JsStr::empty())),
                Some(Value::String(s)) => Ok(Value::String(s.clone())),
                Some(v) => {
                    let s = self.value_to_string(v, host)?;
                    Ok(Value::String(self.heap.alloc_string(s)?))
                }
            },
            NativeFn::NumberCtor => Ok(Value::Number(args.first().map_or(0.0, Value::to_number))),
            NativeFn::BooleanCtor => Ok(Value::Bool(args.first().is_some_and(Value::is_truthy))),
            NativeFn::ErrorCtor(kind) => {
                let msg = self.opt_arg_str(args.first(), "", host)?;
                self.alloc_error(kind, msg, span)
            }
            NativeFn::RegExpCtor => {
                let (pattern, default_flags) = match args.first() {
                    None | Some(Value::Undefined) => (String::new(), String::new()),
                    Some(Value::Regex(re)) => (re.pattern.clone(), re.flags.clone()),
                    Some(v) => (self.value_to_string(v, host)?, String::new()),
                };
                let flags = self.opt_arg_str(args.get(1), &default_flags, host)?;
                let compiled = CompiledRegex::compile(&pattern, &flags, span)?;
                Ok(Value::Regex(self.heap.alloc_regex(compiled)?))
            }
            NativeFn::ParseInt | NativeFn::ParseFloat => match args.first() {
                Some(v) => {
                    let s = self.value_to_string(v, host)?;
                    Ok(Value::Number(if func == NativeFn::ParseInt {
                        js_parse_int(&s, args.get(1).map_or(0, |r| to_int32(r.to_number())))
                    } else {
                        js_parse_float(&s)
                    }))
                }
                None => Ok(Value::Number(f64::NAN)),
            },
            NativeFn::IsNaN | NativeFn::IsFinite => {
                let n = args.first().map_or(f64::NAN, Value::to_number);
                Ok(Value::Bool(if func == NativeFn::IsNaN {
                    n.is_nan()
                } else {
                    n.is_finite()
                }))
            }
            NativeFn::EncodeUriComponent => {
                let s = self.arg_str(args, 0, "undefined", host)?;
                let mut out = String::with_capacity(s.len());
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                for (i, &b) in s.as_bytes().iter().enumerate() {
                    if (i & 0xFF) == 0 {
                        self.step(host)?;
                    }
                    let unescaped = b.is_ascii_alphanumeric()
                        || matches!(
                            b,
                            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
                        );
                    let buf = if unescaped {
                        [b, 0, 0]
                    } else {
                        [b'%', HEX[(b >> 4) as usize], HEX[(b & 0xF) as usize]]
                    };
                    let len = if unescaped { 1 } else { 3 };
                    self.push_bounded(&mut out, std::str::from_utf8(&buf[..len]).unwrap_or(""))?;
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            NativeFn::DecodeUriComponent => {
                let s = self.arg_str(args, 0, "undefined", host)?;
                let bytes = s.as_bytes();
                let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
                while i < bytes.len() {
                    if (i & 0xFF) == 0 {
                        self.step(host)?;
                    }
                    if bytes[i] == b'%' {
                        let hex = |off| bytes.get(i + off).and_then(|&b| (b as char).to_digit(16));
                        let (h, l) = hex(1)
                            .zip(hex(2))
                            .ok_or_else(|| ScriptError::runtime("URI malformed", span))?;
                        out.push(((h << 4) | l) as u8);
                        i += 3;
                    } else {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
                let decoded = String::from_utf8(out)
                    .map_err(|_| ScriptError::runtime("URI malformed", span))?;
                Ok(Value::String(self.heap.alloc_string(decoded)?))
            }

            NativeFn::ArrayIsArray => {
                Ok(Value::Bool(matches!(args.first(), Some(Value::Array(_)))))
            }
            NativeFn::ArrayOf => Ok(Value::Array(self.heap.alloc_array(args.to_vec())?)),
            NativeFn::ArrayFrom => {
                let mut items = match args.first() {
                    Some(v @ (Value::Array(_) | Value::String(_))) => {
                        self.value_to_iterable(v, span, host)?
                    }
                    _ => Vec::new(),
                };
                if let Some(mapper) = args.get(1).filter(|m| !matches!(m, Value::Undefined)) {
                    let mapper = require_callback(Some(mapper), "from", span)?;
                    let this_arg = args.get(2).cloned().unwrap_or(Value::Undefined);
                    for (idx, slot) in items.iter_mut().enumerate() {
                        self.step(host)?;
                        *slot = self.call_value(
                            mapper.clone(),
                            this_arg.clone(),
                            &[slot.clone(), Value::Number(idx as f64)],
                            span,
                            host,
                        )?;
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(items)?))
            }
            NativeFn::ObjectKeys | NativeFn::ObjectValues | NativeFn::ObjectEntries => {
                let entries = self.own_entries(args.first(), span)?;
                let mut out = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    out.push(match func {
                        NativeFn::ObjectKeys => Value::String(self.heap.alloc_arc_str(&k)?),
                        NativeFn::ObjectValues => v,
                        _ => {
                            let kv = Value::String(self.heap.alloc_arc_str(&k)?);
                            Value::Array(self.heap.alloc_array(vec![kv, v])?)
                        }
                    });
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            NativeFn::ObjectAssign => {
                let Some(Value::Object(target_id)) = args.first().cloned() else {
                    return Err(ScriptError::runtime(
                        "Object.assign target must be an object",
                        span,
                    ));
                };
                for src in &args[1..] {
                    let Value::Object(src_id) = *src else {
                        continue;
                    };
                    if src_id == target_id {
                        continue;
                    }
                    let entries: Vec<_> = self
                        .heap
                        .obj(src_id)
                        .iter_arc()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    for (k, v) in entries {
                        self.step(host)?;
                        self.heap.obj_set_arc(target_id, k, v, span)?;
                    }
                }
                Ok(Value::Object(target_id))
            }
            NativeFn::ObjectFromEntries => {
                let Some(&Value::Array(aid)) = args.first() else {
                    return Err(ScriptError::runtime(
                        "Object.fromEntries requires an array of [key, value] pairs",
                        span,
                    ));
                };
                let len = self.heap.arr(aid).len();
                let mut obj = JsObject::with_capacity(len.min(64));
                for i in 0..len {
                    self.step(host)?;
                    let Value::Array(pair_id) = self.heap.arr(aid)[i] else {
                        return Err(ScriptError::runtime(
                            "Object.fromEntries entry must be a [key, value] array",
                            span,
                        ));
                    };
                    let pair = self.heap.arr(pair_id);
                    let key_val = pair.first().cloned().unwrap_or(Value::Undefined);
                    let val = pair.get(1).cloned().unwrap_or(Value::Undefined);
                    let key = self.value_to_string(&key_val, host)?;
                    if key.len() > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                    self.insert_obj_prop(&mut obj, Arc::from(key), val, span)?;
                }
                Ok(Value::Object(self.heap.alloc_object(obj)?))
            }
            NativeFn::ObjectHasOwn => self.has_own_property(args.first(), args.get(1), span, host),
            NativeFn::ObjectFreeze => Ok(args.first().cloned().unwrap_or(Value::Undefined)),
            NativeFn::StringFromCharCode => {
                let (mut out, mut buf) = (String::with_capacity(args.len()), [0u8; 4]);
                for arg in args {
                    self.step(host)?;
                    let ch =
                        char::from_u32(to_uint32(arg.to_number()) & 0xFFFF).unwrap_or('\u{FFFD}');
                    self.push_bounded(&mut out, ch.encode_utf8(&mut buf))?;
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            NativeFn::NumberIsFinite
            | NativeFn::NumberIsNaN
            | NativeFn::NumberIsInteger
            | NativeFn::NumberIsSafeInteger => Ok(Value::Bool(match (func, args.first()) {
                (NativeFn::NumberIsFinite, Some(Value::Number(n))) => n.is_finite(),
                (NativeFn::NumberIsNaN, Some(Value::Number(n))) => n.is_nan(),
                (NativeFn::NumberIsInteger, Some(Value::Number(n))) => {
                    n.is_finite() && n.fract() == 0.0
                }
                (NativeFn::NumberIsSafeInteger, Some(Value::Number(n))) => {
                    n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0
                }
                _ => false,
            })),
            NativeFn::JsonParse => self.native_json_parse(args, span, host),
            NativeFn::JsonStringify => self.native_json_stringify(args, span, host),
            NativeFn::Math(op) => Ok(Value::Number(eval_math(op, args))),

            NativeFn::StringMethod(op) => self.call_string_method(op, this_val, args, span, host),
            NativeFn::ArrayMethod(op) => self.call_array_method(op, this_val, args, span, host),
            NativeFn::NumberMethod(op) => self.call_number_method(op, this_val, args, span),
            NativeFn::RegexMethod(op) => self.call_regex_method(op, this_val, args, span, host),
            NativeFn::ObjectMethod(op) => self.call_object_method(op, this_val, args, span, host),
        }
    }

    fn has_own_property(
        &mut self,
        target: Option<&Value>,
        key_arg: Option<&Value>,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let key = match key_arg {
            Some(v) => self.value_to_string(v, host)?,
            None => "undefined".into(),
        };
        check_forbidden_prop(&key, span)?;
        let has = match target {
            Some(Value::Object(oid)) => self.heap.obj(*oid).contains_key(&key),
            Some(Value::Array(aid)) => {
                key == "length"
                    || parse_array_index(&key).is_some_and(|i| i < self.heap.arr(*aid).len())
            }
            _ => false,
        };
        Ok(Value::Bool(has))
    }

    fn call_object_method(
        &mut self,
        op: ObjectOp,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        match op {
            ObjectOp::ToString => {
                let s = self.value_to_string(&this_val, host)?;
                Ok(Value::String(self.heap.alloc_string(s)?))
            }
            ObjectOp::ValueOf => Ok(this_val),
            ObjectOp::HasOwnProperty => {
                self.has_own_property(Some(&this_val), args.first(), span, host)
            }
        }
    }

    fn call_number_method(
        &mut self,
        op: NumberOp,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        let Value::Number(n) = this_val else {
            return Err(ScriptError::runtime(
                "Number method called on non-number",
                span,
            ));
        };
        let arg = args.first().filter(|v| !matches!(v, Value::Undefined));
        let check_range = |val: i32, range: std::ops::RangeInclusive<i32>, msg: &'static str| {
            range
                .contains(&val)
                .then_some(val)
                .ok_or_else(|| ScriptError::runtime(msg, span))
        };
        let s = match op {
            NumberOp::Fixed => {
                let d = check_range(
                    arg.map_or(0, |v| to_int32(v.to_number())),
                    0..=20,
                    "toFixed() digits argument must be between 0 and 20",
                )?;
                if n.is_finite() {
                    format!("{:.*}", d as usize, n)
                } else {
                    format_js_number(n)
                }
            }
            NumberOp::RadixString => {
                let r = check_range(
                    arg.map_or(10, |v| to_int32(v.to_number())),
                    2..=36,
                    "toString() radix must be between 2 and 36",
                )?;
                if r == 10 || !n.is_finite() || n.fract() != 0.0 || n.abs() >= 1e38 {
                    format_js_number(n)
                } else {
                    format_int_radix(n as i128, r as u32)
                }
            }
            NumberOp::Precision => match arg {
                None => format_js_number(n),
                Some(v) => {
                    let p = check_range(
                        to_int32(v.to_number()),
                        1..=21,
                        "toPrecision() argument must be between 1 and 21",
                    )?;
                    if n.is_finite() {
                        format_js_precision(n, p as usize)
                    } else {
                        format_js_number(n)
                    }
                }
            },
        };
        Ok(Value::String(self.heap.alloc_string(s)?))
    }

    fn call_regex_method(
        &mut self,
        op: RegexOp,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let Value::Regex(re) = this_val else {
            return Err(ScriptError::runtime(
                "RegExp method called on non-regex",
                span,
            ));
        };
        let owned;
        let input: &str = match args.first() {
            Some(Value::String(s)) => s.as_str(),
            Some(v) => {
                owned = self.value_to_string(v, host)?;
                owned.as_str()
            }
            None => "undefined",
        };
        let found = re.find_from(input, 0, || self.step(host))?;
        match (op, found) {
            (RegexOp::Test, _) => Ok(Value::Bool(found.is_some())),
            (RegexOp::Exec, None) => Ok(Value::Null),
            (RegexOp::Exec, Some((s, e))) => self.alloc_single_match(&input[s..e]),
        }
    }

    fn call_string_method(
        &mut self,
        op: StringOp,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let Value::String(s) = this_val else {
            return Err(ScriptError::runtime(
                "String method called on non-string",
                span,
            ));
        };
        match op {
            StringOp::Trim | StringOp::TrimStart | StringOp::TrimEnd => {
                let sub = match op {
                    StringOp::Trim => s.trim(),
                    StringOp::TrimStart => s.trim_start(),
                    _ => s.trim_end(),
                };
                Ok(Value::String(self.heap.alloc_str(sub)?))
            }
            StringOp::ToLowerCase | StringOp::ToUpperCase => {
                let mapped = if op == StringOp::ToLowerCase {
                    s.to_lowercase()
                } else {
                    s.to_uppercase()
                };
                Ok(Value::String(self.heap.alloc_string(mapped)?))
            }
            StringOp::Slice | StringOp::Substring => {
                let len = s.utf16_len();
                let (lo, hi) = if op == StringOp::Slice {
                    (
                        normalize_index(args.first(), len as isize, 0),
                        normalize_index(args.get(1), len as isize, len as isize),
                    )
                } else {
                    let a = clamp_usize(args.first().map_or(0.0, Value::to_number), len);
                    let b = args
                        .get(1)
                        .filter(|v| !matches!(v, Value::Undefined))
                        .map_or(len, |v| clamp_usize(v.to_number(), len));
                    if a <= b { (a, b) } else { (b, a) }
                };
                let sliced = s.slice_utf16(lo, hi);
                if sliced.len() > 1 {
                    self.heap
                        .charge_bytes(sliced.len().saturating_add(STRING_OVERHEAD_BYTES))?;
                }
                Ok(Value::String(sliced))
            }
            StringOp::Split => {
                let limit = args
                    .get(1)
                    .filter(|v| !matches!(v, Value::Undefined))
                    .map_or(self.limits.max_collection_len, |v| {
                        (to_uint32(v.to_number()) as usize).min(self.limits.max_collection_len)
                    });
                if limit == 0 {
                    return Ok(Value::Array(self.heap.alloc_array(Vec::new())?));
                }
                let mut parts = Vec::new();
                match args.first() {
                    None | Some(Value::Undefined) => parts.push(Value::String(s)),
                    Some(Value::Regex(re)) => {
                        let indexed = RegexText::new(&s);
                        let mut scratch = RegexScratch::default();
                        let (mut last, mut search) = (0usize, 0usize);
                        while search <= s.len() {
                            self.step(host)?;
                            let Some((ms, me)) =
                                re.find_in_unsticky(&indexed, search, &mut scratch, || {
                                    self.step(host)
                                })?
                            else {
                                break;
                            };
                            if ms == me && me == last {
                                let Some(next) = next_char_pos(&s, search) else {
                                    break;
                                };
                                search = next;
                                continue;
                            }
                            if parts.len() >= limit {
                                break;
                            }
                            parts.push(Value::String(self.heap.alloc_str(&s[last..ms])?));
                            last = me;
                            search = if me > search {
                                me
                            } else {
                                next_char_pos(&s, me).unwrap_or(s.len() + 1)
                            };
                        }
                        if parts.len() < limit {
                            parts.push(Value::String(self.heap.alloc_str(&s[last..])?));
                        }
                    }
                    Some(sep_val) => {
                        let sep = self.value_to_string(sep_val, host)?;
                        if sep.is_empty() {
                            let mut buf = [0u8; 4];
                            for ch in s.chars().take(limit) {
                                self.step(host)?;
                                parts.push(Value::String(
                                    self.heap.alloc_str(ch.encode_utf8(&mut buf))?,
                                ));
                            }
                        } else {
                            for piece in s.split(&sep).take(limit) {
                                self.step(host)?;
                                parts.push(Value::String(self.heap.alloc_str(piece)?));
                            }
                        }
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(parts)?))
            }
            StringOp::Includes | StringOp::StartsWith | StringOp::EndsWith | StringOp::IndexOf => {
                let needle = self.arg_str(args, 0, "undefined", host)?;
                let u16_len = s.utf16_len();
                if op == StringOp::EndsWith {
                    let end_u16 = args
                        .get(1)
                        .filter(|v| !matches!(v, Value::Undefined))
                        .map_or(u16_len, |v| clamp_usize(v.to_number(), u16_len));
                    let hit = needle.is_empty()
                        || s.utf16_to_byte_exact(end_u16)
                            .is_ok_and(|byte_end| s[..byte_end].ends_with(&needle));
                    return Ok(Value::Bool(hit));
                }
                let start = args
                    .get(1)
                    .map_or(0, |v| clamp_usize(v.to_number(), u16_len));
                if needle.is_empty() {
                    return Ok(if op == StringOp::IndexOf {
                        Value::Number(start as f64)
                    } else {
                        Value::Bool(true)
                    });
                }
                if op == StringOp::StartsWith {
                    return Ok(Value::Bool(
                        s.utf16_to_byte_exact(start)
                            .is_ok_and(|b| s[b..].starts_with(&needle)),
                    ));
                }
                let byte_start = s.utf16_to_byte_ceil(start);
                let tail = &s[byte_start..];
                Ok(if op == StringOp::Includes {
                    Value::Bool(tail.contains(&needle))
                } else {
                    Value::Number(
                        tail.find(&needle)
                            .map_or(-1.0, |rel| s.byte_to_utf16(byte_start + rel) as f64),
                    )
                })
            }
            StringOp::LastIndexOf => {
                let needle = self.arg_str(args, 0, "undefined", host)?;
                let u16_len = s.utf16_len();
                let pos_u16 = match args.get(1) {
                    None | Some(Value::Undefined) => u16_len,
                    Some(v) => {
                        let raw = v.to_number();
                        if raw.is_nan() {
                            u16_len
                        } else {
                            clamp_usize(raw, u16_len)
                        }
                    }
                };
                if needle.is_empty() {
                    return Ok(Value::Number(pos_u16 as f64));
                }
                let mut search_end = s
                    .utf16_to_byte_floor(pos_u16)
                    .saturating_add(needle.len())
                    .min(s.len());
                while search_end > 0 && !s.is_char_boundary(search_end) {
                    search_end -= 1;
                }
                Ok(Value::Number(
                    s[..search_end]
                        .rfind(&needle)
                        .map_or(-1.0, |pos| s.byte_to_utf16(pos) as f64),
                ))
            }
            StringOp::Replace | StringOp::ReplaceAll => {
                let replace_all = op == StringOp::ReplaceAll;
                let replacement = self.arg_str(args, 1, "undefined", host)?;
                let result = match args.first() {
                    Some(Value::Regex(re)) => {
                        let global = replace_all || re.global;
                        let indexed = RegexText::new(&s);
                        let mut scratch = RegexScratch::default();
                        let mut out = String::new();
                        let (mut last, mut search) = (0usize, 0usize);
                        while let Some((ms, me)) = {
                            self.step(host)?;
                            re.find_in(&indexed, search, &mut scratch, || self.step(host))?
                        } {
                            self.push_bounded(&mut out, &s[last..ms])?;
                            self.push_bounded(&mut out, &replacement)?;
                            last = me;
                            if !global {
                                break;
                            }
                            if me == ms {
                                let Some(next) = next_char_pos(&s, me) else {
                                    break;
                                };
                                self.push_bounded(&mut out, &s[me..next])?;
                                last = next;
                                search = next;
                            } else {
                                search = me;
                            }
                        }
                        self.push_bounded(&mut out, &s[last..])?;
                        out
                    }
                    other => {
                        let needle = match other {
                            Some(v) => self.value_to_string(v, host)?,
                            None => "undefined".into(),
                        };
                        if replace_all {
                            let mut out = String::new();
                            if needle.is_empty() {
                                self.push_bounded(&mut out, &replacement)?;
                                let mut buf = [0u8; 4];
                                for ch in s.chars() {
                                    self.step(host)?;
                                    self.push_bounded(&mut out, ch.encode_utf8(&mut buf))?;
                                    self.push_bounded(&mut out, &replacement)?;
                                }
                            } else {
                                let mut rest: &str = &s;
                                while let Some(pos) = rest.find(&needle) {
                                    self.step(host)?;
                                    self.push_bounded(&mut out, &rest[..pos])?;
                                    self.push_bounded(&mut out, &replacement)?;
                                    rest = &rest[pos + needle.len()..];
                                }
                                self.push_bounded(&mut out, rest)?;
                            }
                            out
                        } else if let Some(pos) = s.find(&needle) {
                            let mut out = String::new();
                            self.push_bounded(&mut out, &s[..pos])?;
                            self.push_bounded(&mut out, &replacement)?;
                            self.push_bounded(&mut out, &s[pos + needle.len()..])?;
                            out
                        } else {
                            return Ok(Value::String(s));
                        }
                    }
                };
                Ok(Value::String(self.heap.alloc_string(result)?))
            }
            StringOp::Match => {
                let re = self.arg_regex(args.first(), span, host)?;
                if !re.global {
                    return match re.find_from(&s, 0, || self.step(host))? {
                        None => Ok(Value::Null),
                        Some((ms, me)) => self.alloc_single_match(&s[ms..me]),
                    };
                }
                let indexed = RegexText::new(&s);
                let mut scratch = RegexScratch::default();
                let (mut matches, mut search) = (Vec::new(), 0usize);
                while search <= s.len() {
                    self.step(host)?;
                    let Some((ms, me)) =
                        re.find_in(&indexed, search, &mut scratch, || self.step(host))?
                    else {
                        break;
                    };
                    self.check_collection_len(matches.len().saturating_add(1))?;
                    matches.push(Value::String(self.heap.alloc_str(&s[ms..me])?));
                    search = if me > ms {
                        me
                    } else if let Some(next) = next_char_pos(&s, me) {
                        next
                    } else {
                        break;
                    };
                }
                if matches.is_empty() {
                    Ok(Value::Null)
                } else {
                    Ok(Value::Array(self.heap.alloc_array(matches)?))
                }
            }
            StringOp::Search => {
                let re = self.arg_regex(args.first(), span, host)?;
                Ok(Value::Number(
                    re.find_from(&s, 0, || self.step(host))?
                        .map_or(-1.0, |(ms, _)| s.byte_to_utf16(ms) as f64),
                ))
            }
            StringOp::Repeat => {
                let raw = args.first().map_or(0.0, Value::to_number);
                let count_f = if raw.is_nan() { 0.0 } else { raw.trunc() };
                if count_f == 0.0 {
                    return Ok(Value::String(JsStr::empty()));
                }
                if count_f < 0.0 || !count_f.is_finite() {
                    return Err(ScriptError::runtime(
                        "Invalid count value for String.repeat",
                        span,
                    ));
                }
                if s.is_empty() {
                    return Ok(Value::String(s));
                }
                let count = count_f as usize;
                if s.len().saturating_mul(count) > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                Ok(Value::String(self.heap.alloc_string(s.repeat(count))?))
            }
            StringOp::PadStart | StringOp::PadEnd => {
                let max_bytes = self.limits.max_string_bytes;
                let target_len = args.first().map_or(0, |v| {
                    clamp_usize(v.to_number(), max_bytes.saturating_add(1))
                });
                let cur_u16 = s.utf16_len();
                if target_len <= cur_u16 {
                    return Ok(Value::String(s));
                }
                let fill = self.opt_arg_str(args.get(1), " ", host)?;
                if fill.is_empty() {
                    return Ok(Value::String(s));
                }
                let (need, max_pad) = (target_len - cur_u16, max_bytes.saturating_sub(s.len()));
                let pad_str = if s.is_ascii_fast() && fill.is_ascii() {
                    if need > max_pad {
                        return Err(ScriptError::StringLimitExceeded { limit: max_bytes });
                    }
                    let mut p = String::with_capacity(need);
                    while p.len() < need {
                        p.push_str(&fill[..(need - p.len()).min(fill.len())]);
                    }
                    p
                } else {
                    let fill_u16: Vec<u16> = fill.encode_utf16().collect();
                    let mut pad_u16 = Vec::with_capacity(need.min(max_pad));
                    while pad_u16.len() < need {
                        let take = (need - pad_u16.len()).min(fill_u16.len());
                        pad_u16.extend_from_slice(&fill_u16[..take]);
                        if pad_u16.len() > max_pad {
                            return Err(ScriptError::StringLimitExceeded { limit: max_bytes });
                        }
                    }
                    let p = String::from_utf16_lossy(&pad_u16);
                    if p.len() > max_pad {
                        return Err(ScriptError::StringLimitExceeded { limit: max_bytes });
                    }
                    p
                };
                let joined = if op == StringOp::PadStart {
                    [pad_str.as_str(), s.as_str()].concat()
                } else {
                    [s.as_str(), pad_str.as_str()].concat()
                };
                Ok(Value::String(self.heap.alloc_string(joined)?))
            }
            StringOp::Concat => {
                let mut cur = s;
                for arg in args {
                    let piece = self.value_to_string(arg, host)?;
                    cur = self.heap.concat_js_str(cur, &piece)?;
                }
                Ok(Value::String(cur))
            }
            StringOp::CharAt | StringOp::CharCodeAt => {
                let raw = args.first().map_or(0.0, Value::to_number);
                let idx = if raw.is_nan() { 0.0 } else { raw.trunc() };
                let valid = (idx.is_finite() && idx >= 0.0).then_some(idx as usize);
                Ok(if op == StringOp::CharAt {
                    Value::String(
                        valid
                            .and_then(|i| s.utf16_unit_js_str(i))
                            .unwrap_or_else(JsStr::empty),
                    )
                } else {
                    Value::Number(
                        valid
                            .and_then(|i| s.utf16_unit_at(i))
                            .map_or(f64::NAN, f64::from),
                    )
                })
            }
            StringOp::At => Ok(resolve_at_index(args.first(), s.utf16_len())
                .and_then(|i| s.utf16_unit_js_str(i))
                .map_or(Value::Undefined, Value::String)),
        }
    }

    fn call_array_method(
        &mut self,
        op: ArrayOp,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let Value::Array(aid) = this_val else {
            return Err(ScriptError::runtime(
                "Array method called on non-array",
                span,
            ));
        };
        match op {
            ArrayOp::Push => {
                for arg in args {
                    self.heap.arr_push(aid, arg.clone())?;
                }
                Ok(Value::Number(self.heap.arr(aid).len() as f64))
            }
            ArrayOp::Pop => Ok(match self.heap.arr_mut(aid).pop() {
                Some(v) => {
                    self.heap.refund_slots(1);
                    v
                }
                None => Value::Undefined,
            }),
            ArrayOp::Shift => Ok(if self.heap.arr(aid).is_empty() {
                Value::Undefined
            } else {
                let v = self.heap.arr_mut(aid).remove(0);
                self.heap.refund_slots(1);
                v
            }),
            ArrayOp::Unshift => {
                self.check_collection_len(self.heap.arr(aid).len().saturating_add(args.len()))?;
                self.heap
                    .charge_bytes(args.len().saturating_mul(VALUE_SLOT_BYTES))?;
                let arr = self.heap.arr_mut(aid);
                arr.splice(0..0, args.iter().cloned());
                Ok(Value::Number(arr.len() as f64))
            }
            ArrayOp::Slice => {
                let items = self.heap.arr(aid);
                let len = items.len() as isize;
                let (start, end) = (
                    normalize_index(args.first(), len, 0),
                    normalize_index(args.get(1), len, len),
                );
                let out = if start < end {
                    items[start..end].to_vec()
                } else {
                    Vec::new()
                };
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            ArrayOp::Splice => {
                let len = self.heap.arr(aid).len() as isize;
                let start = normalize_index(args.first(), len, len);
                let rem_cap = (len as usize).saturating_sub(start);
                let delete_count = args
                    .get(1)
                    .map_or(rem_cap, |v| clamp_usize(v.to_number(), rem_cap));
                let insert_items = args.get(2..).unwrap_or(&[]);
                self.check_collection_len(
                    ((len as usize) - delete_count).saturating_add(insert_items.len()),
                )?;
                if insert_items.len() > delete_count {
                    self.heap.charge_bytes(
                        (insert_items.len() - delete_count).saturating_mul(VALUE_SLOT_BYTES),
                    )?;
                } else {
                    self.heap.refund_slots(delete_count - insert_items.len());
                }
                let removed: Vec<Value> = self
                    .heap
                    .arr_mut(aid)
                    .splice(start..start + delete_count, insert_items.iter().cloned())
                    .collect();
                Ok(Value::Array(self.heap.alloc_array(removed)?))
            }
            ArrayOp::Concat => {
                let mut out = self.heap.arr(aid).to_vec();
                for arg in args {
                    match arg {
                        Value::Array(other) => {
                            let slice = self.heap.arr(*other);
                            self.check_collection_len(out.len().saturating_add(slice.len()))?;
                            out.extend_from_slice(slice);
                        }
                        other => {
                            self.check_collection_len(out.len().saturating_add(1))?;
                            out.push(other.clone());
                        }
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            ArrayOp::Join => {
                let sep = self.opt_arg_str(args.first(), ",", host)?;
                let mut seen = std::collections::HashSet::new();
                let joined = self.join_array(aid, &sep, &mut seen, host)?;
                Ok(Value::String(self.heap.alloc_string(joined)?))
            }
            ArrayOp::Includes | ArrayOp::IndexOf => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                let items = self.heap.arr(aid);
                let start = normalize_index(args.get(1), items.len() as isize, 0);
                if op == ArrayOp::Includes {
                    let found = items[start..].iter().any(|v| {
                        v.strict_eq(&target)
                            || matches!((v, &target), (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan())
                    });
                    Ok(Value::Bool(found))
                } else {
                    Ok(Value::Number(
                        items[start..]
                            .iter()
                            .position(|v| v.strict_eq(&target))
                            .map_or(-1.0, |p| (start + p) as f64),
                    ))
                }
            }
            ArrayOp::LastIndexOf => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                let items = self.heap.arr(aid);
                if items.is_empty() {
                    return Ok(Value::Number(-1.0));
                }
                let len = items.len() as isize;
                let end = match args.get(1) {
                    None => len - 1,
                    Some(v) => match v.to_number() {
                        raw if raw.is_nan() => 0,
                        f64::INFINITY => len - 1,
                        f64::NEG_INFINITY => -1,
                        raw => {
                            let idx = raw.trunc() as isize;
                            if idx < 0 { len + idx } else { idx.min(len - 1) }
                        }
                    },
                };
                Ok(Value::Number(if end < 0 {
                    -1.0
                } else {
                    items[..=end as usize]
                        .iter()
                        .rposition(|v| v.strict_eq(&target))
                        .map_or(-1.0, |p| p as f64)
                }))
            }
            ArrayOp::At => {
                let items = self.heap.arr(aid);
                Ok(resolve_at_index(args.first(), items.len())
                    .map_or(Value::Undefined, |i| items[i].clone()))
            }
            ArrayOp::Reverse => {
                self.heap.arr_mut(aid).reverse();
                Ok(Value::Array(aid))
            }
            ArrayOp::Flat => {
                let depth = match args.first() {
                    None | Some(Value::Undefined) => 1usize,
                    Some(v) => clamp_usize(v.to_number(), 32),
                };
                let mut out = Vec::new();
                self.flatten_array(aid, depth, &mut out, host)?;
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            ArrayOp::FlatMap
            | ArrayOp::Map
            | ArrayOp::Filter
            | ArrayOp::Find
            | ArrayOp::FindIndex
            | ArrayOp::Some
            | ArrayOp::Every
            | ArrayOp::ForEach => {
                let cb = require_callback(args.first(), op.as_str(), span)?;
                let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
                let init_len = self.heap.arr(aid).len();
                let mut out = Vec::with_capacity(if op == ArrayOp::Map { init_len } else { 0 });
                for i in 0..init_len {
                    self.step(host)?;
                    let item = self
                        .heap
                        .arr(aid)
                        .get(i)
                        .cloned()
                        .unwrap_or(Value::Undefined);
                    let res = self.call_value(
                        cb.clone(),
                        this_arg.clone(),
                        &[item.clone(), Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    match op {
                        ArrayOp::Map => out.push(res),
                        ArrayOp::Filter if res.is_truthy() => out.push(item),
                        ArrayOp::FlatMap => match res {
                            Value::Array(inner) => {
                                let slice = self.heap.arr(inner);
                                self.check_collection_len(out.len().saturating_add(slice.len()))?;
                                out.extend_from_slice(slice);
                            }
                            other => {
                                self.check_collection_len(out.len().saturating_add(1))?;
                                out.push(other);
                            }
                        },
                        ArrayOp::Find if res.is_truthy() => return Ok(item),
                        ArrayOp::FindIndex if res.is_truthy() => {
                            return Ok(Value::Number(i as f64));
                        }
                        ArrayOp::Some if res.is_truthy() => return Ok(Value::Bool(true)),
                        ArrayOp::Every if !res.is_truthy() => return Ok(Value::Bool(false)),
                        _ => {}
                    }
                }
                match op {
                    ArrayOp::Map | ArrayOp::Filter | ArrayOp::FlatMap => {
                        Ok(Value::Array(self.heap.alloc_array(out)?))
                    }
                    ArrayOp::Find | ArrayOp::ForEach => Ok(Value::Undefined),
                    ArrayOp::FindIndex => Ok(Value::Number(-1.0)),
                    ArrayOp::Some => Ok(Value::Bool(false)),
                    ArrayOp::Every => Ok(Value::Bool(true)),
                    _ => unreachable!(),
                }
            }
            ArrayOp::Reduce | ArrayOp::ReduceRight => {
                let cb = require_callback(args.first(), "reduce", span)?;
                let (forward, len) = (op == ArrayOp::Reduce, self.heap.arr(aid).len());
                let mut start_k = 0usize;
                let mut acc = if args.len() >= 2 {
                    args[1].clone()
                } else if len > 0 {
                    start_k = 1;
                    self.heap.arr(aid)[if forward { 0 } else { len - 1 }].clone()
                } else {
                    return Err(ScriptError::runtime(
                        "Reduce of empty array with no initial value",
                        span,
                    ));
                };
                for k in start_k..len {
                    self.step(host)?;
                    let idx = if forward { k } else { len - 1 - k };
                    let elem = self
                        .heap
                        .arr(aid)
                        .get(idx)
                        .cloned()
                        .unwrap_or(Value::Undefined);
                    acc = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[acc, elem, Value::Number(idx as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                }
                Ok(acc)
            }
            ArrayOp::Sort => {
                let cmp = match args.first() {
                    None | Some(Value::Undefined) => None,
                    Some(v) if v.is_callable() => Some(v.clone()),
                    _ => {
                        return Err(ScriptError::runtime(
                            "Array.sort comparator must be a function",
                            span,
                        ));
                    }
                };
                let orig_len = self.heap.arr(aid).len();
                if orig_len <= 1 {
                    return Ok(Value::Array(aid));
                }
                let aux_slots = orig_len.saturating_mul(2);
                self.heap.charge_slots(aux_slots)?;
                let mut items = self.heap.arr(aid).to_vec();
                let mut scratch = vec![Value::Undefined; orig_len];
                let res =
                    self.merge_sort_in_place(&mut items, &mut scratch, cmp.as_ref(), span, host);
                drop(scratch);
                self.heap.refund_slots(aux_slots);
                res?;
                self.heap.arr_replace(aid, items)?;
                Ok(Value::Array(aid))
            }
            ArrayOp::Fill => {
                let fill_val = args.first().cloned().unwrap_or(Value::Undefined);
                let len = self.heap.arr(aid).len() as isize;
                let (start, end) = (
                    normalize_index(args.get(1), len, 0),
                    normalize_index(args.get(2), len, len),
                );
                if start < end {
                    self.heap.arr_mut(aid)[start..end].fill(fill_val);
                }
                Ok(Value::Array(aid))
            }
        }
    }

    fn flatten_array(
        &mut self,
        aid: ArrId,
        depth: usize,
        out: &mut Vec<Value>,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        let len = self.heap.arr(aid).len();
        for i in 0..len {
            self.step(host)?;
            let item = self.heap.arr(aid)[i].clone();
            if depth > 0
                && let Value::Array(inner) = item
            {
                self.flatten_array(inner, depth - 1, out, host)?;
            } else {
                self.check_collection_len(out.len().saturating_add(1))?;
                out.push(item);
            }
        }
        Ok(())
    }

    fn merge_sort_in_place(
        &mut self,
        items: &mut [Value],
        scratch: &mut [Value],
        cmp: Option<&Value>,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        let len = items.len();
        if len <= 1 {
            return Ok(());
        }
        let mid = len / 2;
        self.merge_sort_in_place(&mut items[..mid], &mut scratch[..mid], cmp, span, host)?;
        self.merge_sort_in_place(&mut items[mid..], &mut scratch[mid..], cmp, span, host)?;
        let (mut i, mut j, mut k) = (0usize, mid, 0usize);
        while i < mid && j < len {
            self.step(host)?;
            if self.compare_sort_values(&items[i], &items[j], cmp, span, host)? <= 0.0 {
                scratch[k] = items[i].clone();
                i += 1;
            } else {
                scratch[k] = items[j].clone();
                j += 1;
            }
            k += 1;
        }
        scratch[k..k + (mid - i)].clone_from_slice(&items[i..mid]);
        k += mid - i;
        scratch[k..k + (len - j)].clone_from_slice(&items[j..len]);
        items.clone_from_slice(&scratch[..len]);
        Ok(())
    }

    fn compare_sort_values(
        &mut self,
        a: &Value,
        b: &Value,
        cmp: Option<&Value>,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<f64, ScriptError> {
        match (matches!(a, Value::Undefined), matches!(b, Value::Undefined)) {
            (true, true) => return Ok(0.0),
            (true, false) => return Ok(1.0),
            (false, true) => return Ok(-1.0),
            (false, false) => {}
        }
        if let Some(func) = cmp {
            let n = self
                .call_value(
                    func.clone(),
                    Value::Undefined,
                    &[a.clone(), b.clone()],
                    span,
                    host,
                )?
                .to_number();
            Ok(if n.is_nan() { 0.0 } else { n })
        } else {
            let sa = self.value_to_string(a, host)?;
            let sb = self.value_to_string(b, host)?;
            Ok(f64::from(sa.cmp(&sb) as i8))
        }
    }

    pub(super) fn own_entries(
        &self,
        val: Option<&Value>,
        span: Option<SourceSpan>,
    ) -> Result<Vec<(Arc<str>, Value)>, ScriptError> {
        match val {
            Some(Value::Object(oid)) => Ok(self
                .heap
                .obj(*oid)
                .iter_arc()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()),
            Some(Value::Array(aid)) => Ok(self
                .heap
                .arr(*aid)
                .iter()
                .enumerate()
                .map(|(i, v)| (Arc::from(i.to_string()), v.clone()))
                .collect()),
            Some(Value::Undefined | Value::Null) | None => Err(ScriptError::runtime(
                "Cannot convert undefined or null to object",
                span,
            )),
            _ => Ok(Vec::new()),
        }
    }
}

fn next_char_pos(s: &str, pos: usize) -> Option<usize> {
    s[pos..].chars().next().map(|ch| pos + ch.len_utf8())
}

fn require_callback(
    arg: Option<&Value>,
    method: &str,
    span: Option<SourceSpan>,
) -> Result<Value, ScriptError> {
    match arg {
        Some(v) if v.is_callable() => Ok(v.clone()),
        _ => Err(ScriptError::runtime(
            format!("Array.{method} requires a callback function"),
            span,
        )),
    }
}

fn resolve_at_index(arg: Option<&Value>, len: usize) -> Option<usize> {
    let raw = arg.map_or(0.0, Value::to_number);
    let idx = if raw.is_nan() { 0.0 } else { raw.trunc() };
    if !idx.is_finite() {
        return None;
    }
    let resolved = if idx < 0.0 { len as f64 + idx } else { idx };
    (resolved >= 0.0 && resolved < len as f64).then_some(resolved as usize)
}

fn normalize_index(arg: Option<&Value>, len: isize, default: isize) -> usize {
    let raw = match arg {
        None | Some(Value::Undefined) => return default.clamp(0, len) as usize,
        Some(v) => v.to_number(),
    };
    if raw.is_nan() || raw == f64::NEG_INFINITY {
        0
    } else if raw == f64::INFINITY {
        len as usize
    } else {
        let idx = raw.trunc() as isize;
        (if idx < 0 { len + idx } else { idx }).clamp(0, len) as usize
    }
}

fn clamp_usize(n: f64, max: usize) -> usize {
    if n.is_nan() || n <= 0.0 {
        0
    } else if !n.is_finite() || (n as usize) > max {
        max
    } else {
        n.trunc() as usize
    }
}

fn format_int_radix(n: i128, radix: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let (mut val, mut chars) = (n.unsigned_abs(), Vec::new());
    while val > 0 {
        chars.push(DIGITS[(val % u128::from(radix)) as usize] as char);
        val /= u128::from(radix);
    }
    if n < 0 {
        chars.push('-');
    }
    chars.into_iter().rev().collect()
}

fn format_js_precision(n: f64, p: usize) -> String {
    if n == 0.0 {
        return if p == 1 {
            "0".into()
        } else {
            format!("0.{}", "0".repeat(p - 1))
        };
    }
    let (prefix, abs) = (if n.is_sign_negative() { "-" } else { "" }, n.abs());
    let sci = format!("{:.*e}", p - 1, abs);
    let (mantissa, raw_exp) = sci.split_once('e').unwrap();
    let exp_val: i32 = raw_exp.parse().unwrap_or(0);
    if exp_val < -6 || exp_val >= p as i32 {
        let sign = if exp_val >= 0 { "+" } else { "" };
        format!("{prefix}{mantissa}e{sign}{exp_val}")
    } else {
        format!(
            "{prefix}{:.*}",
            ((p as i32) - 1 - exp_val).max(0) as usize,
            abs
        )
    }
}

fn js_parse_int(s: &str, radix: i32) -> f64 {
    if radix != 0 && !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let trimmed = s.trim_start();
    let (neg, mut rest) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let hex_stripped = (radix == 0 || radix == 16)
        && if let Some(tail) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            rest = tail;
            true
        } else {
            false
        };
    let r = if radix == 0 {
        if hex_stripped { 16 } else { 10 }
    } else {
        radix as u32
    };
    let (mut acc, mut any) = (0f64, false);
    for ch in rest.chars() {
        let Some(d) = ch.to_digit(r) else { break };
        any = true;
        acc = acc * f64::from(r) + f64::from(d);
    }
    if !any {
        f64::NAN
    } else if neg {
        -acc
    } else {
        acc
    }
}

fn js_parse_float(s: &str) -> f64 {
    let trimmed = s.trim_start();
    if trimmed.starts_with("Infinity") || trimmed.starts_with("+Infinity") {
        return f64::INFINITY;
    }
    if trimmed.starts_with("-Infinity") {
        return f64::NEG_INFINITY;
    }
    let bytes = trimmed.as_bytes();
    let scan_digits = |mut idx: usize| {
        let start = idx;
        while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
            idx += 1;
        }
        (idx, idx > start)
    };
    let i0 = usize::from(bytes.first().is_some_and(|b| matches!(b, b'+' | b'-')));
    let (mut i, mut has_digits) = scan_digits(i0);
    if bytes.get(i) == Some(&b'.') {
        let (next, frac_digits) = scan_digits(i + 1);
        i = next;
        has_digits |= frac_digits;
    }
    if !has_digits {
        return f64::NAN;
    }
    if bytes.get(i).is_some_and(|b| matches!(b, b'e' | b'E')) {
        let exp_sign = usize::from(bytes.get(i + 1).is_some_and(|b| matches!(b, b'+' | b'-')));
        let (end, exp_digits) = scan_digits(i + 1 + exp_sign);
        if exp_digits {
            i = end;
        }
    }
    trimmed[..i].parse::<f64>().unwrap_or(f64::NAN)
}

fn eval_math(op: MathOp, args: &[Value]) -> f64 {
    let a = args.first().map_or(f64::NAN, Value::to_number);
    let b = args.get(1).map_or(f64::NAN, Value::to_number);
    match op {
        MathOp::Abs => a.abs(),
        MathOp::Ceil => a.ceil(),
        MathOp::Floor => a.floor(),
        MathOp::Round if a.is_nan() || a.is_infinite() || a == 0.0 => a,
        MathOp::Round => (a + 0.5).floor(),
        MathOp::Trunc => a.trunc(),
        MathOp::Min | MathOp::Max => {
            let is_min = op == MathOp::Min;
            let mut acc = if is_min {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
            for arg in args {
                let n = arg.to_number();
                if n.is_nan() {
                    return f64::NAN;
                }
                let better = if is_min {
                    n < acc || (n == 0.0 && acc == 0.0 && n.is_sign_negative())
                } else {
                    n > acc || (n == 0.0 && acc == 0.0 && n.is_sign_positive())
                };
                if better {
                    acc = n;
                }
            }
            acc
        }
        MathOp::Pow => a.powf(b),
        MathOp::Sqrt => a.sqrt(),
        MathOp::Cbrt => a.cbrt(),
        MathOp::Sign if a.is_nan() || a == 0.0 => a,
        MathOp::Sign => a.signum(),
        MathOp::Clz32 => f64::from(to_uint32(a).leading_zeros()),
        MathOp::Imul => f64::from(to_int32(a).wrapping_mul(to_int32(b))),
        MathOp::Log => a.ln(),
        MathOp::Log2 => a.log2(),
        MathOp::Log10 => a.log10(),
        MathOp::Exp => a.exp(),
        MathOp::Sin => a.sin(),
        MathOp::Cos => a.cos(),
        MathOp::Tan => a.tan(),
        MathOp::Asin => a.asin(),
        MathOp::Acos => a.acos(),
        MathOp::Atan => a.atan(),
        MathOp::Atan2 => a.atan2(b),
        MathOp::Hypot => {
            let (mut max_abs, mut has_nan) = (0.0_f64, false);
            for arg in args {
                let n = arg.to_number();
                if n.is_infinite() {
                    return f64::INFINITY;
                }
                has_nan |= n.is_nan();
                if !n.is_nan() {
                    max_abs = max_abs.max(n.abs());
                }
            }
            if has_nan {
                f64::NAN
            } else if max_abs == 0.0 {
                0.0
            } else {
                max_abs
                    * args
                        .iter()
                        .map(|v| (v.to_number() / max_abs).powi(2))
                        .sum::<f64>()
                        .sqrt()
            }
        }
    }
}
