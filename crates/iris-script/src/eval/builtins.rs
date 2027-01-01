//! Safe, fuel-metered built-in functions and prototype methods (zero ambient OS/net/fs access).
use super::{Vm, check_forbidden_prop, parse_array_index, parse_array_length};
use crate::{
    error::{HostError, ScriptError, SourceSpan},
    regex::{CompiledRegex, RegexScratch, RegexText},
    types::HostBridge,
    value::{
        ArrId, ArrayOp, JsObject, MathOp, NativeFn, NumberOp, ObjectOp, RegexOp, StringOp, Value,
        format_js_number, to_int32, to_uint32,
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
    fn host_err(&self, err: HostError) -> ScriptError {
        ScriptError::from_host(err, self.limits.timeout)
    }

    fn require_str_arg(
        args: &[Value],
        msg: &'static str,
        span: Option<SourceSpan>,
    ) -> Result<Arc<str>, ScriptError> {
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
            Some(v) => self.value_to_string(v, host),
            None => Ok(default.to_owned()),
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
        let compiled = CompiledRegex::compile(&pat, "", span)?;
        self.heap.alloc_regex(compiled)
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
        match func {
            NativeFn::CreateElement => self.native_create_element(args, span, host),
            NativeFn::UiComponent(kind) => self.native_ui_component(kind, args, span, host),
            NativeFn::UiListHelper => self.native_ui_list_helper(args, span, host),
            NativeFn::UiTextHelper => self.native_ui_text_helper(args, span, host),

            // Host bridge methods
            NativeFn::CommandsRun => {
                self.check_budget(host)?;
                let cmd =
                    Self::require_str_arg(args, "commands.run requires a string command id", span)?;
                self.charge_command()?;
                host.run_command(&cmd).map_err(|e| self.host_err(e))?;
                Ok(Value::Undefined)
            }
            NativeFn::MediaGet => {
                self.check_budget(host)?;
                let key =
                    Self::require_str_arg(args, "state.media.get requires a string key", span)?;
                match host.media_get(&key).map_err(|e| self.host_err(e))? {
                    Some(json) => self.json_to_value(&json, 0, span, host),
                    None => Ok(args.get(1).cloned().unwrap_or(Value::Undefined)),
                }
            }
            NativeFn::MediaSet => {
                self.check_budget(host)?;
                let key =
                    Self::require_str_arg(args, "state.media.set requires a string key", span)?;
                let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                let json = self.value_to_json(&val, span, host)?;
                host.media_set(&key, json).map_err(|e| self.host_err(e))?;
                Ok(Value::Undefined)
            }
            NativeFn::MediaUpdate => {
                self.check_budget(host)?;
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
                let current = match host.media_get(&key).map_err(|e| self.host_err(e))? {
                    Some(json) => self.json_to_value(&json, 0, span, host)?,
                    None => initial,
                };
                let next = self.call_value(updater, Value::Undefined, &[current], span, host)?;
                self.check_budget(host)?;
                let next_json = self.value_to_json(&next, span, host)?;
                host.media_set(&key, next_json)
                    .map_err(|e| self.host_err(e))?;
                Ok(next)
            }
            NativeFn::UiToast => {
                self.check_budget(host)?;
                let text = self.arg_str(args, 0, "", host)?;
                if text.len() > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                self.charge_command()?;
                host.toast(&text).map_err(|e| self.host_err(e))?;
                Ok(Value::Undefined)
            }
            NativeFn::ResourceReadText => {
                self.check_budget(host)?;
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
                let text = host
                    .read_text(requested.min(max_bytes))
                    .map_err(|e| self.host_err(e))?;
                Ok(Value::String(self.heap.alloc_string(text)?))
            }

            // Global constructors / coercions
            NativeFn::ArrayCtor => {
                if args.len() == 1
                    && let Value::Number(n) = args[0]
                {
                    let len = parse_array_length(n, span)?;
                    self.check_collection_len(len)?;
                    return Ok(Value::Array(
                        self.heap.alloc_array(vec![Value::Undefined; len])?,
                    ));
                }
                Ok(Value::Array(self.heap.alloc_array(args.to_vec())?))
            }
            NativeFn::ObjectCtor => {
                if let Some(val @ (Value::Object(_) | Value::Array(_))) = args.first() {
                    return Ok(val.clone());
                }
                Ok(Value::Object(self.heap.alloc_object(JsObject::new())?))
            }
            NativeFn::StringCtor => {
                let s = self.arg_str(args, 0, "", host)?;
                Ok(Value::String(self.heap.alloc_string(s)?))
            }
            NativeFn::NumberCtor => Ok(Value::Number(args.first().map_or(0.0, Value::to_number))),
            NativeFn::BooleanCtor => Ok(Value::Bool(args.first().is_some_and(Value::is_truthy))),
            NativeFn::ErrorCtor(kind) => {
                let msg = match args.first() {
                    Some(Value::Undefined) | None => String::new(),
                    Some(v) => self.value_to_string(v, host)?,
                };
                self.alloc_error(kind, msg, span)
            }
            NativeFn::RegExpCtor => {
                let (pattern, default_flags) = match args.first() {
                    None | Some(Value::Undefined) => (String::new(), String::new()),
                    Some(Value::Regex(re)) => (re.pattern.clone(), re.flags.clone()),
                    Some(v) => (self.value_to_string(v, host)?, String::new()),
                };
                let flags = match args.get(1) {
                    None | Some(Value::Undefined) => default_flags,
                    Some(v) => self.value_to_string(v, host)?,
                };
                let compiled = CompiledRegex::compile(&pattern, &flags, span)?;
                Ok(Value::Regex(self.heap.alloc_regex(compiled)?))
            }
            NativeFn::ParseInt | NativeFn::ParseFloat => match args.first() {
                Some(v) => {
                    let s = self.value_to_string(v, host)?;
                    let n = if func == NativeFn::ParseInt {
                        js_parse_int(&s, args.get(1).map_or(0, |r| to_int32(r.to_number())))
                    } else {
                        js_parse_float(&s)
                    };
                    Ok(Value::Number(n))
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
                let mut out = String::new();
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
                    let slice = &buf[..if unescaped { 1 } else { 3 }];
                    self.push_bounded(&mut out, std::str::from_utf8(slice).unwrap_or(""))?;
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            NativeFn::DecodeUriComponent => {
                let s = self.arg_str(args, 0, "undefined", host)?;
                let bytes = s.as_bytes();
                let mut out = Vec::with_capacity(bytes.len());
                let mut i = 0;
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

            // Static methods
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
                if let Some(mapper) = args.get(1)
                    && !matches!(mapper, Value::Undefined)
                {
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
                        NativeFn::ObjectKeys => Value::String(self.heap.alloc_arc_str(k)?),
                        NativeFn::ObjectValues => v,
                        _ => {
                            let k_val = Value::String(self.heap.alloc_arc_str(k)?);
                            Value::Array(self.heap.alloc_array(vec![k_val, v])?)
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
                for src in args.iter().skip(1) {
                    if let Value::Object(src_id) = src {
                        let entries: Vec<(Arc<str>, Value)> = self
                            .heap
                            .obj(*src_id)
                            .iter_arc()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        for (k, v) in entries {
                            self.step(host)?;
                            self.heap.obj_set_arc(target_id, k, v, span)?;
                        }
                    }
                }
                Ok(Value::Object(target_id))
            }
            NativeFn::ObjectFromEntries => {
                let Some(Value::Array(aid)) = args.first() else {
                    return Err(ScriptError::runtime(
                        "Object.fromEntries requires an array of [key, value] pairs",
                        span,
                    ));
                };
                let entries = self.heap.arr(*aid).to_vec();
                let mut obj = JsObject::with_capacity(entries.len().min(64));
                for entry in entries {
                    self.step(host)?;
                    let Value::Array(pair_id) = entry else {
                        return Err(ScriptError::runtime(
                            "Object.fromEntries entry must be a [key, value] array",
                            span,
                        ));
                    };
                    let pair = self.heap.arr(pair_id).to_vec();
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
                let mut out = String::new();
                let mut buf = [0u8; 4];
                for arg in args {
                    self.step(host)?;
                    let code = to_uint32(arg.to_number()) & 0xFFFF;
                    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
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

            // Instance methods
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
        let s = match op {
            NumberOp::Fixed => {
                let d = arg.map_or(0, |v| to_int32(v.to_number()));
                if !(0..=20).contains(&d) {
                    return Err(ScriptError::runtime(
                        "toFixed() digits argument must be between 0 and 20",
                        span,
                    ));
                }
                if n.is_finite() {
                    format!("{:.*}", d as usize, n)
                } else {
                    format_js_number(n)
                }
            }
            NumberOp::RadixString => {
                let r = arg.map_or(10, |v| to_int32(v.to_number()));
                if !(2..=36).contains(&r) {
                    return Err(ScriptError::runtime(
                        "toString() radix must be between 2 and 36",
                        span,
                    ));
                }
                if r == 10 || !n.is_finite() || n.fract() != 0.0 || n.abs() >= 1e38 {
                    format_js_number(n)
                } else {
                    format_int_radix(n as i128, r as u32)
                }
            }
            NumberOp::Precision => match arg {
                None => format_js_number(n),
                Some(v) => {
                    let p = to_int32(v.to_number());
                    if !(1..=21).contains(&p) {
                        return Err(ScriptError::runtime(
                            "toPrecision() argument must be between 1 and 21",
                            span,
                        ));
                    }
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
        let input = self.arg_str(args, 0, "undefined", host)?;
        let found = re.find_from(&input, 0, || self.step(host))?;
        match op {
            RegexOp::Test => Ok(Value::Bool(found.is_some())),
            RegexOp::Exec => match found {
                None => Ok(Value::Null),
                Some((s, e)) => {
                    let matched = Value::String(self.heap.alloc_string(&input[s..e])?);
                    Ok(Value::Array(self.heap.alloc_array(vec![matched])?))
                }
            },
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
            StringOp::Trim => Ok(Value::String(self.heap.alloc_str(s.trim())?)),
            StringOp::TrimStart => Ok(Value::String(self.heap.alloc_str(s.trim_start())?)),
            StringOp::TrimEnd => Ok(Value::String(self.heap.alloc_str(s.trim_end())?)),
            StringOp::ToLowerCase => Ok(Value::String(self.heap.alloc_string(s.to_lowercase())?)),
            StringOp::ToUpperCase => Ok(Value::String(self.heap.alloc_string(s.to_uppercase())?)),
            StringOp::Slice | StringOp::Substring => {
                let is_slice = op == StringOp::Slice;
                let units = (!s.is_ascii()).then(|| s.encode_utf16().collect::<Vec<u16>>());
                let len = units.as_ref().map_or(s.len(), Vec::len);
                let (lo, hi) = if is_slice {
                    let start = normalize_index(args.first(), len as isize, 0);
                    let end = normalize_index(args.get(1), len as isize, len as isize);
                    (start, end)
                } else {
                    let a = clamp_usize(args.first().map_or(0.0, Value::to_number), len);
                    let b = args
                        .get(1)
                        .filter(|v| !matches!(v, Value::Undefined))
                        .map_or(len, |v| clamp_usize(v.to_number(), len));
                    if a <= b { (a, b) } else { (b, a) }
                };
                let sliced = if let Some(units) = units {
                    let out = if lo < hi {
                        String::from_utf16_lossy(&units[lo..hi])
                    } else {
                        String::new()
                    };
                    self.heap.alloc_string(out)?
                } else {
                    self.heap.alloc_str(if lo < hi { &s[lo..hi] } else { "" })?
                };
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
            StringOp::Includes | StringOp::StartsWith | StringOp::IndexOf => {
                let needle = self.arg_str(args, 0, "undefined", host)?;
                let start = args
                    .get(1)
                    .map_or(0, |v| clamp_usize(v.to_number(), s.len()));
                let byte_start = utf16_offset_to_byte(&s, start);
                let tail = &s[byte_start..];
                Ok(match op {
                    StringOp::Includes => Value::Bool(tail.contains(&needle)),
                    StringOp::StartsWith => Value::Bool(tail.starts_with(&needle)),
                    _ => Value::Number(tail.find(&needle).map_or(-1.0, |rel| {
                        byte_offset_to_utf16(&s, byte_start + rel) as f64
                    })),
                })
            }
            StringOp::EndsWith => {
                let needle = self.arg_str(args, 0, "undefined", host)?;
                let end_u16 = args
                    .get(1)
                    .filter(|v| !matches!(v, Value::Undefined))
                    .map_or(usize::MAX, |v| clamp_usize(v.to_number(), s.len()));
                let byte_end = utf16_offset_to_byte(&s, end_u16);
                Ok(Value::Bool(s[..byte_end].ends_with(&needle)))
            }
            StringOp::LastIndexOf => {
                let needle = self.arg_str(args, 0, "undefined", host)?;
                let u16_len = str_utf16_len(&s);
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
                let max_start_byte = utf16_offset_to_byte_floor(&s, pos_u16);
                let mut search_end = max_start_byte.saturating_add(needle.len()).min(s.len());
                // Every UTF-8 match starting at `<= max_start_byte` ends on a char boundary
                // `<= max_start_byte + needle.len()`, so snapping down is exact.
                while search_end > 0 && !s.is_char_boundary(search_end) {
                    search_end -= 1;
                }
                let found = s[..search_end]
                    .rfind(&needle)
                    .map(|pos| byte_offset_to_utf16(&s, pos) as f64);
                Ok(Value::Number(found.unwrap_or(-1.0)))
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
                        loop {
                            self.step(host)?;
                            let Some((ms, me)) =
                                re.find_in(&indexed, search, &mut scratch, || self.step(host))?
                            else {
                                break;
                            };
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
                                let mut rest = &*s;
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
                            let new_len = s
                                .len()
                                .saturating_sub(needle.len())
                                .saturating_add(replacement.len());
                            if new_len > self.limits.max_string_bytes {
                                return Err(ScriptError::StringLimitExceeded {
                                    limit: self.limits.max_string_bytes,
                                });
                            }
                            let mut out = String::with_capacity(new_len);
                            out.push_str(&s[..pos]);
                            out.push_str(&replacement);
                            out.push_str(&s[pos + needle.len()..]);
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
                if re.global {
                    let indexed = RegexText::new(&s);
                    let mut scratch = RegexScratch::default();
                    let mut matches = Vec::new();
                    let mut search = 0usize;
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
                } else {
                    match re.find_from(&s, 0, || self.step(host))? {
                        None => Ok(Value::Null),
                        Some((ms, me)) => {
                            let m = Value::String(self.heap.alloc_str(&s[ms..me])?);
                            Ok(Value::Array(self.heap.alloc_array(vec![m])?))
                        }
                    }
                }
            }
            StringOp::Search => {
                let re = self.arg_regex(args.first(), span, host)?;
                Ok(Value::Number(
                    re.find_from(&s, 0, || self.step(host))?
                        .map_or(-1.0, |(ms, _)| byte_offset_to_utf16(&s, ms) as f64),
                ))
            }
            StringOp::Repeat => {
                let raw = args.first().map_or(0.0, Value::to_number);
                let count_f = if raw.is_nan() { 0.0 } else { raw.trunc() };
                if count_f == 0.0 {
                    return Ok(Value::String(self.heap.alloc_str("")?));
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
                // Clamp to `max_string_bytes + 1` so oversize requests trip `StringLimitExceeded`
                // instead of silently truncating to `max_string_bytes`.
                let max_bytes = self.limits.max_string_bytes;
                let target_len = args.first().map_or(0, |v| {
                    clamp_usize(v.to_number(), max_bytes.saturating_add(1))
                });
                let cur_u16 = str_utf16_len(&s);
                if target_len <= cur_u16 {
                    return Ok(Value::String(s));
                }
                let fill = match args.get(1) {
                    None | Some(Value::Undefined) => " ".to_owned(),
                    Some(v) => self.value_to_string(v, host)?,
                };
                if fill.is_empty() {
                    return Ok(Value::String(s));
                }
                let need = target_len - cur_u16;
                let max_pad = max_bytes.saturating_sub(s.len());
                let pad_str = if s.is_ascii() && fill.is_ascii() {
                    if need > max_pad {
                        return Err(ScriptError::StringLimitExceeded { limit: max_bytes });
                    }
                    let mut p = String::with_capacity(need);
                    while p.len() < need {
                        p.push_str(&fill[..(need - p.len()).min(fill.len())]);
                    }
                    p
                } else {
                    // Enforce exact UTF-8 byte bound while filling UTF-16 code units.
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
                let (first, second) = if op == StringOp::PadStart {
                    (pad_str.as_str(), s.as_ref())
                } else {
                    (s.as_ref(), pad_str.as_str())
                };
                Ok(Value::String(
                    self.heap.alloc_string([first, second].concat())?,
                ))
            }
            StringOp::Concat => {
                let mut out = s.to_string();
                for arg in args {
                    let piece = self.value_to_string(arg, host)?;
                    self.push_bounded(&mut out, &piece)?;
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            StringOp::CharAt | StringOp::CharCodeAt => {
                let raw = args.first().map_or(0.0, Value::to_number);
                let idx = if raw.is_nan() { 0.0 } else { raw.trunc() };
                let valid = (idx.is_finite() && idx >= 0.0).then_some(idx as usize);
                if op == StringOp::CharAt {
                    let ch = valid.and_then(|i| utf16_unit_str(&s, i));
                    Ok(Value::String(
                        self.heap.alloc_str(ch.as_deref().unwrap_or(""))?,
                    ))
                } else {
                    Ok(Value::Number(
                        valid
                            .and_then(|i| utf16_unit_at(&s, i))
                            .map_or(f64::NAN, f64::from),
                    ))
                }
            }
            StringOp::At => {
                let Some(actual) = resolve_at_index(args.first(), str_utf16_len(&s)) else {
                    return Ok(Value::Undefined);
                };
                Ok(match utf16_unit_str(&s, actual) {
                    Some(ch) => Value::String(self.heap.alloc_str(&ch)?),
                    None => Value::Undefined,
                })
            }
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
            ArrayOp::Pop => Ok(self.heap.arr_mut(aid).pop().unwrap_or(Value::Undefined)),
            ArrayOp::Shift => {
                let arr = self.heap.arr_mut(aid);
                if arr.is_empty() {
                    Ok(Value::Undefined)
                } else {
                    Ok(arr.remove(0))
                }
            }
            ArrayOp::Unshift => {
                self.check_collection_len(self.heap.arr(aid).len().saturating_add(args.len()))?;
                self.heap.charge_bytes(args.len().saturating_mul(32))?;
                let arr = self.heap.arr_mut(aid);
                arr.splice(0..0, args.iter().cloned());
                Ok(Value::Number(arr.len() as f64))
            }
            ArrayOp::Slice => {
                let items = self.heap.arr(aid);
                let len = items.len() as isize;
                let start = normalize_index(args.first(), len, 0);
                let end = normalize_index(args.get(1), len, len);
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
                let delete_count = match args.get(1) {
                    None => (len as usize).saturating_sub(start),
                    Some(v) => clamp_usize(v.to_number(), (len as usize).saturating_sub(start)),
                };
                let insert_items = args.get(2..).unwrap_or(&[]);
                self.check_collection_len(
                    ((len as usize) - delete_count).saturating_add(insert_items.len()),
                )?;
                self.heap
                    .charge_bytes(insert_items.len().saturating_mul(32))?;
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
                let sep = match args.first() {
                    None | Some(Value::Undefined) => ",".to_owned(),
                    Some(v) => self.value_to_string(v, host)?,
                };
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
                    let pos = items[start..]
                        .iter()
                        .position(|v| v.strict_eq(&target))
                        .map_or(-1.0, |p| (start + p) as f64);
                    Ok(Value::Number(pos))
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
                let found = if end < 0 {
                    -1.0
                } else {
                    items[..=end as usize]
                        .iter()
                        .rposition(|v| v.strict_eq(&target))
                        .map_or(-1.0, |p| p as f64)
                };
                Ok(Value::Number(found))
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
                let method = match op {
                    ArrayOp::FlatMap => "flatMap",
                    ArrayOp::Map => "map",
                    ArrayOp::Filter => "filter",
                    ArrayOp::Find => "find",
                    ArrayOp::FindIndex => "findIndex",
                    ArrayOp::Some => "some",
                    ArrayOp::Every => "every",
                    ArrayOp::ForEach => "forEach",
                    _ => unreachable!(),
                };
                let cb = require_callback(args.first(), method, span)?;
                let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
                let items = self.heap.arr(aid).to_vec();
                let mut out = if matches!(op, ArrayOp::Map) {
                    Vec::with_capacity(items.len())
                } else {
                    Vec::new()
                };
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let res = self.call_value(
                        cb.clone(),
                        this_arg.clone(),
                        &[item.clone(), Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    match op {
                        ArrayOp::Map => out.push(res),
                        ArrayOp::Filter => {
                            if res.is_truthy() {
                                out.push(item);
                            }
                        }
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
                let items = self.heap.arr(aid).to_vec();
                let forward = op == ArrayOp::Reduce;
                let len = items.len();
                let mut step_idx = 0usize;
                let mut acc = if args.len() >= 2 {
                    args[1].clone()
                } else if len > 0 {
                    step_idx = 1;
                    items[if forward { 0 } else { len - 1 }].clone()
                } else {
                    return Err(ScriptError::runtime(
                        "Reduce of empty array with no initial value",
                        span,
                    ));
                };
                for k in step_idx..len {
                    self.step(host)?;
                    let idx = if forward { k } else { len - 1 - k };
                    acc = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[
                            acc,
                            items[idx].clone(),
                            Value::Number(idx as f64),
                            Value::Array(aid),
                        ],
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
                let items = self.heap.arr(aid).to_vec();
                let sorted = self.bounded_merge_sort(items, cmp.as_ref(), span, host)?;
                *self.heap.arr_mut(aid) = sorted;
                Ok(Value::Array(aid))
            }
            ArrayOp::Fill => {
                let fill_val = args.first().cloned().unwrap_or(Value::Undefined);
                let len = self.heap.arr(aid).len() as isize;
                let start = normalize_index(args.get(1), len, 0);
                let end = normalize_index(args.get(2), len, len);
                if start < end {
                    let arr = self.heap.arr_mut(aid);
                    for slot in &mut arr[start..end] {
                        *slot = fill_val.clone();
                    }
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
        let items = self.heap.arr(aid).to_vec();
        for item in items {
            self.step(host)?;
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

    fn bounded_merge_sort(
        &mut self,
        items: Vec<Value>,
        cmp: Option<&Value>,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Vec<Value>, ScriptError> {
        if items.len() <= 1 {
            return Ok(items);
        }
        let mid = items.len() / 2;
        let left = self.bounded_merge_sort(items[..mid].to_vec(), cmp, span, host)?;
        let right = self.bounded_merge_sort(items[mid..].to_vec(), cmp, span, host)?;
        let mut out = Vec::with_capacity(left.len() + right.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < left.len() && j < right.len() {
            self.step(host)?;
            let ord = self.compare_sort_values(&left[i], &right[j], cmp, span, host)?;
            if ord <= 0.0 {
                out.push(left[i].clone());
                i += 1;
            } else {
                out.push(right[j].clone());
                j += 1;
            }
        }
        out.extend_from_slice(&left[i..]);
        out.extend_from_slice(&right[j..]);
        Ok(out)
    }

    fn compare_sort_values(
        &mut self,
        a: &Value,
        b: &Value,
        cmp: Option<&Value>,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<f64, ScriptError> {
        if matches!(a, Value::Undefined) && matches!(b, Value::Undefined) {
            return Ok(0.0);
        }
        if matches!(a, Value::Undefined) {
            return Ok(1.0);
        }
        if matches!(b, Value::Undefined) {
            return Ok(-1.0);
        }
        if let Some(func) = cmp {
            let res = self.call_value(
                func.clone(),
                Value::Undefined,
                &[a.clone(), b.clone()],
                span,
                host,
            )?;
            let n = res.to_number();
            Ok(if n.is_nan() { 0.0 } else { n })
        } else {
            let sa = self.value_to_string(a, host)?;
            let sb = self.value_to_string(b, host)?;
            Ok(match sa.cmp(&sb) {
                std::cmp::Ordering::Less => -1.0,
                std::cmp::Ordering::Equal => 0.0,
                std::cmp::Ordering::Greater => 1.0,
            })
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
        return 0;
    }
    if raw == f64::INFINITY {
        return len as usize;
    }
    let idx = raw.trunc() as isize;
    (if idx < 0 { len + idx } else { idx }).clamp(0, len) as usize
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

pub(super) fn str_utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

pub(super) fn utf16_unit_at(s: &str, idx: usize) -> Option<u16> {
    if s.is_ascii() {
        return s.as_bytes().get(idx).map(|&b| u16::from(b));
    }
    let mut u16_pos = 0usize;
    let mut buf = [0u16; 2];
    for ch in s.chars() {
        let units = ch.encode_utf16(&mut buf);
        if idx < u16_pos + units.len() {
            return Some(units[idx - u16_pos]);
        }
        u16_pos += units.len();
    }
    None
}

pub(super) fn utf16_unit_str(s: &str, idx: usize) -> Option<std::borrow::Cow<'_, str>> {
    if s.is_ascii() {
        return (idx < s.len()).then(|| std::borrow::Cow::Borrowed(&s[idx..idx + 1]));
    }
    let code = utf16_unit_at(s, idx)?;
    Some(std::borrow::Cow::Owned(String::from_utf16_lossy(&[code])))
}

fn byte_offset_to_utf16(s: &str, byte_offset: usize) -> usize {
    if s.is_ascii() {
        byte_offset.min(s.len())
    } else {
        s[..byte_offset].encode_utf16().count()
    }
}

fn utf16_offset_to_byte(s: &str, u16_offset: usize) -> usize {
    if s.is_ascii() {
        return u16_offset.min(s.len());
    }
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= u16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

fn utf16_offset_to_byte_floor(s: &str, u16_offset: usize) -> usize {
    if s.is_ascii() {
        return u16_offset.min(s.len());
    }
    let mut last_byte = 0usize;
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos > u16_offset {
            return last_byte;
        }
        last_byte = byte_idx;
        u16_pos += ch.len_utf16();
    }
    if u16_offset >= u16_pos {
        s.len()
    } else {
        last_byte
    }
}

fn format_int_radix(n: i128, radix: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let neg = n < 0;
    let mut val = n.unsigned_abs();
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut chars = Vec::new();
    while val > 0 {
        let rem = (val % u128::from(radix)) as usize;
        chars.push(DIGITS[rem] as char);
        val /= u128::from(radix);
    }
    if neg {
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
    let prefix = if n.is_sign_negative() { "-" } else { "" };
    let abs = n.abs();
    let sci = format!("{:.*e}", p - 1, abs);
    let (mantissa, raw_exp) = sci.split_once('e').unwrap();
    let exp_val: i32 = raw_exp.parse().unwrap_or(0);
    if exp_val < -6 || exp_val >= p as i32 {
        if exp_val >= 0 {
            format!("{prefix}{mantissa}e+{exp_val}")
        } else {
            format!("{prefix}{mantissa}e{exp_val}")
        }
    } else {
        let frac = ((p as i32) - 1 - exp_val).max(0) as usize;
        format!("{prefix}{:.*}", frac, abs)
    }
}

fn js_parse_int(s: &str, radix: i32) -> f64 {
    let mut trimmed = s.trim_start();
    let neg = if let Some(rest) = trimmed.strip_prefix('-') {
        trimmed = rest;
        true
    } else {
        if let Some(rest) = trimmed.strip_prefix('+') {
            trimmed = rest;
        }
        false
    };
    if radix != 0 && !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let hex_stripped = (radix == 0 || radix == 16)
        && if let Some(rest) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            trimmed = rest;
            true
        } else {
            false
        };
    let r = if radix == 0 {
        if hex_stripped { 16 } else { 10 }
    } else {
        radix as u32
    };
    let mut acc = 0f64;
    let mut any = false;
    for ch in trimmed.chars() {
        let Some(d) = ch.to_digit(r) else {
            break;
        };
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
    let mut i = usize::from(bytes.first().is_some_and(|b| matches!(b, b'+' | b'-')));
    let d0 = i;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    let mut has_digits = i > d0;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let d1 = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        has_digits |= i > d1;
    }
    if !has_digits {
        return f64::NAN;
    }
    let before_exp = i;
    if bytes.get(i).is_some_and(|b| matches!(b, b'e' | b'E')) {
        i += 1;
        i += usize::from(bytes.get(i).is_some_and(|b| matches!(b, b'+' | b'-')));
        let exp_start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exp_start {
            i = before_exp;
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
                return f64::NAN;
            }
            if max_abs == 0.0 {
                return 0.0;
            }
            let sum: f64 = args.iter().map(|v| (v.to_number() / max_abs).powi(2)).sum();
            max_abs * sum.sqrt()
        }
    }
}
