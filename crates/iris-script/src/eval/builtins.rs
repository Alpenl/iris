//! Safe, fuel-metered built-in functions and prototype methods (zero ambient OS/net/fs access).
use super::Vm;
use crate::{
    error::{ScriptError, SourceSpan},
    regex::CompiledRegex,
    types::HostBridge,
    validate::is_forbidden_property,
    value::{
        ArrId, ArrayOp, JsObject, MathOp, NativeFn, NumberOp, ObjectOp, RegexOp, StringOp, Value,
        format_js_number, to_int32, to_uint32,
    },
};

impl Vm {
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
            NativeFn::UiButtonHelper => self.native_ui_button_helper(args, span, host),

            // Host bridge methods
            NativeFn::CommandsRun => {
                self.check_budget(host)?;
                let cmd = match args.first() {
                    Some(Value::String(s)) => s.clone(),
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "commands.run requires a string command id".into(),
                            span,
                        });
                    }
                };
                self.charge_command()?;
                host.run_command(&cmd)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?;
                Ok(Value::Undefined)
            }
            NativeFn::MediaGet => {
                self.check_budget(host)?;
                let key = match args.first() {
                    Some(Value::String(s)) => s.clone(),
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "state.media.get requires a string key".into(),
                            span,
                        });
                    }
                };
                let got = host
                    .media_get(&key)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?;
                match got {
                    Some(json) => self.json_to_value(&json, 0, span, host),
                    None => Ok(args.get(1).cloned().unwrap_or(Value::Undefined)),
                }
            }
            NativeFn::MediaSet => {
                self.check_budget(host)?;
                let key = match args.first() {
                    Some(Value::String(s)) => s.clone(),
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "state.media.set requires a string key".into(),
                            span,
                        });
                    }
                };
                let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                let json = self.value_to_json(&val, span, host)?;
                host.media_set(&key, json)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?;
                Ok(Value::Undefined)
            }
            NativeFn::MediaUpdate => {
                self.check_budget(host)?;
                let key = match args.first() {
                    Some(Value::String(s)) => s.clone(),
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "state.media.update requires a string key".into(),
                            span,
                        });
                    }
                };
                let (initial, updater) = match (args.get(1), args.get(2)) {
                    (Some(init), Some(func)) if func.is_callable() => (init.clone(), func.clone()),
                    (Some(func), None) if func.is_callable() => (Value::Undefined, func.clone()),
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "state.media.update requires an updater function".into(),
                            span,
                        });
                    }
                };
                let current = match host
                    .media_get(&key)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?
                {
                    Some(json) => self.json_to_value(&json, 0, span, host)?,
                    None => initial,
                };
                let next = self.call_value(updater, Value::Undefined, &[current], span, host)?;
                self.check_budget(host)?;
                let next_json = self.value_to_json(&next, span, host)?;
                host.media_set(&key, next_json)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?;
                Ok(next)
            }
            NativeFn::UiToast => {
                self.check_budget(host)?;
                let text = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => String::new(),
                };
                if text.len() > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                self.charge_command()?;
                host.toast(&text)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?;
                Ok(Value::Undefined)
            }
            NativeFn::ResourceReadText => {
                self.check_budget(host)?;
                let requested = match args.first() {
                    None | Some(Value::Undefined | Value::Null) => self.limits.max_string_bytes,
                    Some(Value::Number(n)) if n.is_finite() && *n >= 0.0 => *n as usize,
                    Some(Value::Object(oid)) => match self.heap.obj(*oid).get("maxBytes") {
                        None | Some(Value::Undefined | Value::Null) => self.limits.max_string_bytes,
                        Some(Value::Number(n)) if n.is_finite() && *n >= 0.0 => *n as usize,
                        _ => {
                            return Err(ScriptError::Runtime {
                                message: "resource.readText maxBytes must be a non-negative number"
                                    .into(),
                                span,
                            });
                        }
                    },
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "resource.readText expects an optional options object".into(),
                            span,
                        });
                    }
                };
                let bounded = requested.min(self.limits.max_string_bytes);
                let text = host
                    .read_text(bounded)
                    .map_err(|e| ScriptError::from_host(e, self.limits.timeout))?;
                Ok(Value::String(self.heap.alloc_string(text)?))
            }

            // Global constructors / coercions
            NativeFn::ArrayCtor => {
                if args.len() == 1
                    && let Value::Number(n) = args[0]
                {
                    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 {
                        return Err(ScriptError::Runtime {
                            message: "Invalid array length".into(),
                            span,
                        });
                    }
                    let len = n as usize;
                    if len > self.limits.max_collection_len {
                        return Err(ScriptError::CollectionLimitExceeded {
                            limit: self.limits.max_collection_len,
                        });
                    }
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
                let s = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => String::new(),
                };
                Ok(Value::String(self.heap.alloc_string(s)?))
            }
            NativeFn::NumberCtor => {
                let n = args.first().map_or(0.0, Value::to_number);
                Ok(Value::Number(n))
            }
            NativeFn::BooleanCtor => Ok(Value::Bool(args.first().is_some_and(Value::is_truthy))),
            NativeFn::ErrorCtor(kind) => {
                let msg = match args.first() {
                    Some(Value::Undefined) | None => String::new(),
                    Some(v) => self.value_to_string(v, host)?,
                };
                let mut obj = JsObject::new();
                obj.error_tag = true;
                obj.set(
                    "name".into(),
                    Value::String(self.heap.alloc_string(kind)?),
                    span,
                )?;
                obj.set(
                    "message".into(),
                    Value::String(self.heap.alloc_string(msg)?),
                    span,
                )?;
                Ok(Value::Object(self.heap.alloc_object(obj)?))
            }
            NativeFn::RegExpCtor => {
                let pattern = match args.first() {
                    None | Some(Value::Undefined) => String::new(),
                    Some(Value::Regex(re)) => re.pattern.clone(),
                    Some(v) => self.value_to_string(v, host)?,
                };
                let flags = match args.get(1) {
                    None | Some(Value::Undefined) => match args.first() {
                        Some(Value::Regex(re)) => re.flags.clone(),
                        _ => String::new(),
                    },
                    Some(v) => self.value_to_string(v, host)?,
                };
                let compiled = CompiledRegex::compile(&pattern, &flags, span)?;
                Ok(Value::Regex(self.heap.alloc_regex(compiled)?))
            }
            NativeFn::ParseInt => {
                let s = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => return Ok(Value::Number(f64::NAN)),
                };
                let radix = args.get(1).map(|v| to_int32(v.to_number())).unwrap_or(0);
                Ok(Value::Number(js_parse_int(&s, radix)))
            }
            NativeFn::ParseFloat => {
                let s = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => return Ok(Value::Number(f64::NAN)),
                };
                Ok(Value::Number(js_parse_float(&s)))
            }
            NativeFn::IsNaN => {
                let n = args.first().map_or(f64::NAN, Value::to_number);
                Ok(Value::Bool(n.is_nan()))
            }
            NativeFn::IsFinite => {
                let n = args.first().map_or(f64::NAN, Value::to_number);
                Ok(Value::Bool(n.is_finite()))
            }
            NativeFn::EncodeUriComponent => {
                let s = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let mut out = String::new();
                for &b in s.as_bytes() {
                    if b.is_ascii_alphanumeric()
                        || matches!(
                            b,
                            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
                        )
                    {
                        out.push(b as char);
                    } else {
                        const HEX: &[u8; 16] = b"0123456789ABCDEF";
                        out.push('%');
                        out.push(HEX[(b >> 4) as usize] as char);
                        out.push(HEX[(b & 0xF) as usize] as char);
                    }
                    if out.len() > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            NativeFn::DecodeUriComponent => {
                let s = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let bytes = s.as_bytes();
                let mut out = Vec::with_capacity(bytes.len());
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'%' {
                        if i + 2 >= bytes.len() {
                            return Err(ScriptError::Runtime {
                                message: "URI malformed".into(),
                                span,
                            });
                        }
                        let hi = (bytes[i + 1] as char).to_digit(16);
                        let lo = (bytes[i + 2] as char).to_digit(16);
                        match (hi, lo) {
                            (Some(h), Some(l)) => out.push(((h << 4) | l) as u8),
                            _ => {
                                return Err(ScriptError::Runtime {
                                    message: "URI malformed".into(),
                                    span,
                                });
                            }
                        }
                        i += 3;
                    } else {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
                let decoded = String::from_utf8(out).map_err(|_| ScriptError::Runtime {
                    message: "URI malformed".into(),
                    span,
                })?;
                Ok(Value::String(self.heap.alloc_string(decoded)?))
            }

            // Static methods
            NativeFn::ArrayIsArray => {
                Ok(Value::Bool(matches!(args.first(), Some(Value::Array(_)))))
            }
            NativeFn::ArrayOf => Ok(Value::Array(self.heap.alloc_array(args.to_vec())?)),
            NativeFn::ArrayFrom => {
                let mut items = match args.first() {
                    Some(Value::Array(aid)) => self.heap.arr(*aid).to_vec(),
                    Some(Value::String(s)) => {
                        let mut chars = Vec::new();
                        for ch in s.chars() {
                            if chars.len() >= self.limits.max_collection_len {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            chars.push(Value::String(self.heap.alloc_string(ch.to_string())?));
                        }
                        chars
                    }
                    _ => Vec::new(),
                };
                if let Some(mapper) = args.get(1)
                    && !matches!(mapper, Value::Undefined)
                {
                    if !mapper.is_callable() {
                        return Err(ScriptError::Runtime {
                            message: "Array.from mapper must be a function".into(),
                            span,
                        });
                    }
                    for (idx, slot) in items.iter_mut().enumerate() {
                        self.step(host)?;
                        *slot = self.call_value(
                            mapper.clone(),
                            Value::Undefined,
                            &[slot.clone(), Value::Number(idx as f64)],
                            span,
                            host,
                        )?;
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(items)?))
            }
            NativeFn::ObjectKeys => {
                let keys = self.own_keys(args.first(), span)?;
                let mut out = Vec::with_capacity(keys.len());
                for k in keys {
                    out.push(Value::String(self.heap.alloc_string(k)?));
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            NativeFn::ObjectValues => {
                let vals = match args.first() {
                    Some(Value::Object(oid)) => {
                        self.heap.obj(*oid).iter().map(|(_, v)| v.clone()).collect()
                    }
                    Some(Value::Array(aid)) => self.heap.arr(*aid).to_vec(),
                    Some(Value::Undefined | Value::Null) | None => {
                        return Err(ScriptError::Runtime {
                            message: "Cannot convert undefined or null to object".into(),
                            span,
                        });
                    }
                    _ => Vec::new(),
                };
                Ok(Value::Array(self.heap.alloc_array(vals)?))
            }
            NativeFn::ObjectEntries => {
                let pairs: Vec<(String, Value)> = match args.first() {
                    Some(Value::Object(oid)) => self
                        .heap
                        .obj(*oid)
                        .iter()
                        .map(|(k, v)| (k.to_owned(), v.clone()))
                        .collect(),
                    Some(Value::Array(aid)) => self
                        .heap
                        .arr(*aid)
                        .iter()
                        .enumerate()
                        .map(|(i, v)| (i.to_string(), v.clone()))
                        .collect(),
                    Some(Value::Undefined | Value::Null) | None => {
                        return Err(ScriptError::Runtime {
                            message: "Cannot convert undefined or null to object".into(),
                            span,
                        });
                    }
                    _ => Vec::new(),
                };
                let mut out = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let k_val = Value::String(self.heap.alloc_string(k)?);
                    let pair = self.heap.alloc_array(vec![k_val, v])?;
                    out.push(Value::Array(pair));
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            NativeFn::ObjectAssign => {
                let Some(Value::Object(target_id)) = args.first().cloned() else {
                    return Err(ScriptError::Runtime {
                        message: "Object.assign target must be an object".into(),
                        span,
                    });
                };
                for src in args.iter().skip(1) {
                    if let Value::Object(src_id) = src {
                        let entries: Vec<(String, Value)> = self
                            .heap
                            .obj(*src_id)
                            .iter()
                            .map(|(k, v)| (k.to_owned(), v.clone()))
                            .collect();
                        for (k, v) in entries {
                            self.step(host)?;
                            self.heap.obj_set(target_id, k, v, span)?;
                        }
                    }
                }
                Ok(Value::Object(target_id))
            }
            NativeFn::ObjectFromEntries => {
                let Some(Value::Array(aid)) = args.first() else {
                    return Err(ScriptError::Runtime {
                        message: "Object.fromEntries requires an array of [key, value] pairs"
                            .into(),
                        span,
                    });
                };
                let entries = self.heap.arr(*aid).to_vec();
                let mut obj = JsObject::new();
                for entry in entries {
                    self.step(host)?;
                    let Value::Array(pair_id) = entry else {
                        return Err(ScriptError::Runtime {
                            message: "Object.fromEntries entry must be a [key, value] array".into(),
                            span,
                        });
                    };
                    let pair = self.heap.arr(pair_id).to_vec();
                    let key_val = pair.first().cloned().unwrap_or(Value::Undefined);
                    let val = pair.get(1).cloned().unwrap_or(Value::Undefined);
                    let key = self.value_to_string(&key_val, host)?;
                    if obj.len() >= self.limits.max_collection_len {
                        return Err(ScriptError::CollectionLimitExceeded {
                            limit: self.limits.max_collection_len,
                        });
                    }
                    obj.set(key, val, span)?;
                    if obj.key_bytes() > self.limits.max_heap_bytes {
                        return Err(ScriptError::HeapLimitExceeded {
                            limit: self.limits.max_heap_bytes,
                        });
                    }
                }
                Ok(Value::Object(self.heap.alloc_object(obj)?))
            }
            NativeFn::ObjectHasOwn => {
                let key = match args.get(1) {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                if is_forbidden_property(&key) {
                    return Err(ScriptError::ForbiddenProperty { name: key, span });
                }
                let has = match args.first() {
                    Some(Value::Object(oid)) => self.heap.obj(*oid).contains_key(&key),
                    Some(Value::Array(aid)) => {
                        key == "length"
                            || key
                                .parse::<usize>()
                                .is_ok_and(|i| i < self.heap.arr(*aid).len())
                    }
                    _ => false,
                };
                Ok(Value::Bool(has))
            }
            NativeFn::ObjectFreeze => Ok(args.first().cloned().unwrap_or(Value::Undefined)),
            NativeFn::StringFromCharCode => {
                let mut out = String::new();
                for arg in args {
                    let code = to_uint32(arg.to_number()) & 0xFFFF;
                    let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
                    out.push(ch);
                    if out.len() > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            NativeFn::NumberIsFinite => Ok(Value::Bool(
                matches!(args.first(), Some(Value::Number(n)) if n.is_finite()),
            )),
            NativeFn::NumberIsNaN => Ok(Value::Bool(
                matches!(args.first(), Some(Value::Number(n)) if n.is_nan()),
            )),
            NativeFn::NumberIsInteger => Ok(Value::Bool(
                matches!(args.first(), Some(Value::Number(n)) if n.is_finite() && n.fract() == 0.0),
            )),
            NativeFn::NumberIsSafeInteger => Ok(Value::Bool(
                matches!(args.first(), Some(Value::Number(n)) if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0),
            )),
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
                let key = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                if is_forbidden_property(&key) {
                    return Err(ScriptError::ForbiddenProperty { name: key, span });
                }
                let has = match this_val {
                    Value::Object(oid) => self.heap.obj(oid).contains_key(&key),
                    Value::Array(aid) => {
                        key == "length"
                            || key
                                .parse::<usize>()
                                .is_ok_and(|i| i < self.heap.arr(aid).len())
                    }
                    _ => false,
                };
                Ok(Value::Bool(has))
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
            return Err(ScriptError::Runtime {
                message: "Number method called on non-number".into(),
                span,
            });
        };
        let s = match op {
            NumberOp::Fixed => {
                let digits = args.first().map_or(0, |v| to_int32(v.to_number()));
                if !(0..=20).contains(&digits) {
                    return Err(ScriptError::Runtime {
                        message: "toFixed() digits argument must be between 0 and 20".into(),
                        span,
                    });
                }
                if !n.is_finite() {
                    format_js_number(n)
                } else {
                    format!("{:.*}", digits as usize, n)
                }
            }
            NumberOp::RadixString => {
                let radix = args
                    .first()
                    .filter(|v| !matches!(v, Value::Undefined))
                    .map_or(10, |v| to_int32(v.to_number()));
                if !(2..=36).contains(&radix) {
                    return Err(ScriptError::Runtime {
                        message: "toString() radix must be between 2 and 36".into(),
                        span,
                    });
                }
                if radix == 10 || !n.is_finite() || n.fract() != 0.0 {
                    format_js_number(n)
                } else {
                    format_int_radix(n as i128, radix as u32)
                }
            }
            NumberOp::Precision => {
                let Some(arg) = args.first().filter(|v| !matches!(v, Value::Undefined)) else {
                    return Ok(Value::String(self.heap.alloc_string(format_js_number(n))?));
                };
                let p = to_int32(arg.to_number());
                if !(1..=21).contains(&p) {
                    return Err(ScriptError::Runtime {
                        message: "toPrecision() argument must be between 1 and 21".into(),
                        span,
                    });
                }
                if !n.is_finite() {
                    format_js_number(n)
                } else {
                    format!("{:.*}", (p as usize).saturating_sub(1), n)
                }
            }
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
            return Err(ScriptError::Runtime {
                message: "RegExp method called on non-regex".into(),
                span,
            });
        };
        let input = match args.first() {
            Some(v) => self.value_to_string(v, host)?,
            None => "undefined".into(),
        };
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
            return Err(ScriptError::Runtime {
                message: "String method called on non-string".into(),
                span,
            });
        };
        match op {
            StringOp::Trim => Ok(Value::String(self.heap.alloc_string(s.trim())?)),
            StringOp::TrimStart => Ok(Value::String(self.heap.alloc_string(s.trim_start())?)),
            StringOp::TrimEnd => Ok(Value::String(self.heap.alloc_string(s.trim_end())?)),
            StringOp::ToLowerCase => Ok(Value::String(self.heap.alloc_string(s.to_lowercase())?)),
            StringOp::ToUpperCase => Ok(Value::String(self.heap.alloc_string(s.to_uppercase())?)),
            StringOp::Slice => {
                let units: Vec<u16> = s.encode_utf16().collect();
                let len = units.len() as isize;
                let start = normalize_index(args.first(), len, 0);
                let end = normalize_index(args.get(1), len, len);
                let sliced = if start < end {
                    String::from_utf16_lossy(&units[start..end])
                } else {
                    String::new()
                };
                Ok(Value::String(self.heap.alloc_string(sliced)?))
            }
            StringOp::Substring => {
                let units: Vec<u16> = s.encode_utf16().collect();
                let len = units.len();
                let raw_a = args.first().map_or(0.0, Value::to_number);
                let raw_b = args
                    .get(1)
                    .filter(|v| !matches!(v, Value::Undefined))
                    .map_or(len as f64, Value::to_number);
                let a = clamp_usize(raw_a, len);
                let b = clamp_usize(raw_b, len);
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                Ok(Value::String(
                    self.heap
                        .alloc_string(String::from_utf16_lossy(&units[lo..hi]))?,
                ))
            }
            StringOp::Split => {
                let limit = match args.get(1) {
                    None | Some(Value::Undefined) => self.limits.max_collection_len,
                    Some(v) => {
                        (to_uint32(v.to_number()) as usize).min(self.limits.max_collection_len)
                    }
                };
                if limit == 0 {
                    return Ok(Value::Array(self.heap.alloc_array(Vec::new())?));
                }
                let mut parts = Vec::new();
                match args.first() {
                    None | Some(Value::Undefined) => {
                        parts.push(Value::String(s));
                    }
                    Some(Value::Regex(re)) => {
                        let mut last = 0usize;
                        let mut search = 0usize;
                        while search <= s.len() {
                            self.step(host)?;
                            let Some((m_start, m_end)) =
                                re.find_from(&s, search, || self.step(host))?
                            else {
                                break;
                            };
                            if m_start == m_end && m_end == last {
                                if let Some(ch) = s[search..].chars().next() {
                                    search += ch.len_utf8();
                                    continue;
                                } else {
                                    break;
                                }
                            }
                            if parts.len() >= limit {
                                break;
                            }
                            parts.push(Value::String(self.heap.alloc_string(&s[last..m_start])?));
                            last = m_end;
                            search = if m_end > search {
                                m_end
                            } else if let Some(ch) = s[m_end..].chars().next() {
                                m_end + ch.len_utf8()
                            } else {
                                s.len() + 1
                            };
                        }
                        if parts.len() < limit {
                            parts.push(Value::String(self.heap.alloc_string(&s[last..])?));
                        }
                    }
                    Some(sep_val) => {
                        let sep = self.value_to_string(sep_val, host)?;
                        if sep.is_empty() {
                            for ch in s.chars().take(limit) {
                                self.step(host)?;
                                parts.push(Value::String(self.heap.alloc_string(ch.to_string())?));
                            }
                        } else {
                            for piece in s.split(&sep).take(limit) {
                                self.step(host)?;
                                parts.push(Value::String(self.heap.alloc_string(piece)?));
                            }
                        }
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(parts)?))
            }
            StringOp::Includes => {
                let needle = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let start = args
                    .get(1)
                    .map_or(0, |v| clamp_usize(v.to_number(), s.len()));
                let byte_start = utf16_offset_to_byte(&s, start);
                Ok(Value::Bool(s[byte_start..].contains(&needle)))
            }
            StringOp::StartsWith => {
                let needle = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let start = args
                    .get(1)
                    .map_or(0, |v| clamp_usize(v.to_number(), s.len()));
                let byte_start = utf16_offset_to_byte(&s, start);
                Ok(Value::Bool(s[byte_start..].starts_with(&needle)))
            }
            StringOp::EndsWith => {
                let needle = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let end_u16 = args
                    .get(1)
                    .filter(|v| !matches!(v, Value::Undefined))
                    .map_or(usize::MAX, |v| clamp_usize(v.to_number(), s.len()));
                let byte_end = utf16_offset_to_byte(&s, end_u16);
                Ok(Value::Bool(s[..byte_end].ends_with(&needle)))
            }
            StringOp::IndexOf => {
                let needle = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let start = args
                    .get(1)
                    .map_or(0, |v| clamp_usize(v.to_number(), s.len()));
                let byte_start = utf16_offset_to_byte(&s, start);
                let found = s[byte_start..]
                    .find(&needle)
                    .map(|rel| s[..byte_start + rel].encode_utf16().count() as f64);
                Ok(Value::Number(found.unwrap_or(-1.0)))
            }
            StringOp::LastIndexOf => {
                let needle = match args.first() {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let found = s
                    .rfind(&needle)
                    .map(|pos| s[..pos].encode_utf16().count() as f64);
                Ok(Value::Number(found.unwrap_or(-1.0)))
            }
            StringOp::Replace | StringOp::ReplaceAll => {
                let replace_all = op == StringOp::ReplaceAll;
                let replacement = match args.get(1) {
                    Some(v) => self.value_to_string(v, host)?,
                    None => "undefined".into(),
                };
                let result = match args.first() {
                    Some(Value::Regex(re)) => {
                        let global = replace_all || re.global;
                        let mut out = String::new();
                        let mut last = 0usize;
                        let mut search = 0usize;
                        loop {
                            self.step(host)?;
                            let Some((ms, me)) = re.find_from(&s, search, || self.step(host))?
                            else {
                                break;
                            };
                            out.push_str(&s[last..ms]);
                            out.push_str(&replacement);
                            if out.len() > self.limits.max_string_bytes {
                                return Err(ScriptError::StringLimitExceeded {
                                    limit: self.limits.max_string_bytes,
                                });
                            }
                            last = me;
                            if !global {
                                break;
                            }
                            if me == ms {
                                if let Some(ch) = s[me..].chars().next() {
                                    out.push(ch);
                                    last = me + ch.len_utf8();
                                    search = last;
                                } else {
                                    break;
                                }
                            } else {
                                search = me;
                            }
                        }
                        out.push_str(&s[last..]);
                        out
                    }
                    other => {
                        let needle = match other {
                            Some(v) => self.value_to_string(v, host)?,
                            None => "undefined".into(),
                        };
                        if replace_all {
                            if needle.is_empty() {
                                let mut out = String::new();
                                out.push_str(&replacement);
                                for ch in s.chars() {
                                    self.step(host)?;
                                    out.push(ch);
                                    out.push_str(&replacement);
                                    if out.len() > self.limits.max_string_bytes {
                                        return Err(ScriptError::StringLimitExceeded {
                                            limit: self.limits.max_string_bytes,
                                        });
                                    }
                                }
                                out
                            } else {
                                let mut out = String::new();
                                let mut rest = &*s;
                                while let Some(pos) = rest.find(&needle) {
                                    self.step(host)?;
                                    out.push_str(&rest[..pos]);
                                    out.push_str(&replacement);
                                    if out.len() > self.limits.max_string_bytes {
                                        return Err(ScriptError::StringLimitExceeded {
                                            limit: self.limits.max_string_bytes,
                                        });
                                    }
                                    rest = &rest[pos + needle.len()..];
                                }
                                out.push_str(rest);
                                out
                            }
                        } else if let Some(pos) = s.find(&needle) {
                            let mut out = String::with_capacity(
                                s.len()
                                    .saturating_sub(needle.len())
                                    .saturating_add(replacement.len()),
                            );
                            out.push_str(&s[..pos]);
                            out.push_str(&replacement);
                            out.push_str(&s[pos + needle.len()..]);
                            out
                        } else {
                            s.to_string()
                        }
                    }
                };
                Ok(Value::String(self.heap.alloc_string(result)?))
            }
            StringOp::Match => {
                let re = match args.first() {
                    Some(Value::Regex(re)) => re.clone(),
                    other => {
                        let pat = match other {
                            Some(v) => self.value_to_string(v, host)?,
                            None => String::new(),
                        };
                        let compiled = CompiledRegex::compile(&pat, "", span)?;
                        self.heap.alloc_regex(compiled)?
                    }
                };
                if re.global {
                    let mut matches = Vec::new();
                    let mut search = 0usize;
                    while search <= s.len() {
                        self.step(host)?;
                        let Some((ms, me)) = re.find_from(&s, search, || self.step(host))? else {
                            break;
                        };
                        if matches.len() >= self.limits.max_collection_len {
                            return Err(ScriptError::CollectionLimitExceeded {
                                limit: self.limits.max_collection_len,
                            });
                        }
                        matches.push(Value::String(self.heap.alloc_string(&s[ms..me])?));
                        search = if me > ms {
                            me
                        } else if let Some(ch) = s[me..].chars().next() {
                            me + ch.len_utf8()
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
                            let m = Value::String(self.heap.alloc_string(&s[ms..me])?);
                            Ok(Value::Array(self.heap.alloc_array(vec![m])?))
                        }
                    }
                }
            }
            StringOp::Search => {
                let re = match args.first() {
                    Some(Value::Regex(re)) => re.clone(),
                    other => {
                        let pat = match other {
                            Some(v) => self.value_to_string(v, host)?,
                            None => String::new(),
                        };
                        let compiled = CompiledRegex::compile(&pat, "", span)?;
                        self.heap.alloc_regex(compiled)?
                    }
                };
                match re.find_from(&s, 0, || self.step(host))? {
                    None => Ok(Value::Number(-1.0)),
                    Some((ms, _)) => Ok(Value::Number(s[..ms].encode_utf16().count() as f64)),
                }
            }
            StringOp::Repeat => {
                let raw = args.first().map_or(0.0, Value::to_number);
                if raw.is_nan() || raw == 0.0 {
                    return Ok(Value::String(self.heap.alloc_string("")?));
                }
                if raw < 0.0 || !raw.is_finite() {
                    return Err(ScriptError::Runtime {
                        message: "Invalid count value for String.repeat".into(),
                        span,
                    });
                }
                let count = raw.trunc() as usize;
                let total = s.len().saturating_mul(count);
                if total > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                Ok(Value::String(self.heap.alloc_string(s.repeat(count))?))
            }
            StringOp::PadStart | StringOp::PadEnd => {
                let target_len = args.first().map_or(0, |v| {
                    clamp_usize(v.to_number(), self.limits.max_string_bytes)
                });
                let cur_u16 = s.encode_utf16().count();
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
                let fill_units: Vec<u16> = fill.encode_utf16().collect();
                if need.saturating_mul(2).saturating_add(s.len()) > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                let mut pad_units = Vec::with_capacity(need);
                while pad_units.len() < need {
                    let take = (need - pad_units.len()).min(fill_units.len());
                    pad_units.extend_from_slice(&fill_units[..take]);
                }
                let pad_str = String::from_utf16_lossy(&pad_units);
                let out = if op == StringOp::PadStart {
                    format!("{pad_str}{s}")
                } else {
                    format!("{s}{pad_str}")
                };
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            StringOp::Concat => {
                let mut out = s.to_string();
                for arg in args {
                    let piece = self.value_to_string(arg, host)?;
                    if out.len().saturating_add(piece.len()) > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                    out.push_str(&piece);
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            StringOp::CharAt => {
                let idx = args.first().map_or(0.0, Value::to_number);
                let units: Vec<u16> = s.encode_utf16().collect();
                if !idx.is_finite() || idx < 0.0 || (idx as usize) >= units.len() {
                    return Ok(Value::String(self.heap.alloc_string("")?));
                }
                let ch = String::from_utf16_lossy(&units[idx as usize..idx as usize + 1]);
                Ok(Value::String(self.heap.alloc_string(ch)?))
            }
            StringOp::CharCodeAt => {
                let idx = args.first().map_or(0.0, Value::to_number);
                let units: Vec<u16> = s.encode_utf16().collect();
                if !idx.is_finite() || idx < 0.0 || (idx as usize) >= units.len() {
                    return Ok(Value::Number(f64::NAN));
                }
                Ok(Value::Number(f64::from(units[idx as usize])))
            }
            StringOp::At => {
                let units: Vec<u16> = s.encode_utf16().collect();
                let len = units.len() as isize;
                let idx = args.first().map_or(0, |v| to_int32(v.to_number()) as isize);
                let actual = if idx < 0 { len + idx } else { idx };
                if actual < 0 || actual >= len {
                    return Ok(Value::Undefined);
                }
                let ch = String::from_utf16_lossy(&units[actual as usize..actual as usize + 1]);
                Ok(Value::String(self.heap.alloc_string(ch)?))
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
            return Err(ScriptError::Runtime {
                message: "Array method called on non-array".into(),
                span,
            });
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
                let new_len = self.heap.arr(aid).len().saturating_add(args.len());
                if new_len > self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
                self.heap.charge_bytes(args.len().saturating_mul(32))?;
                let arr = self.heap.arr_mut(aid);
                for (i, v) in args.iter().enumerate() {
                    arr.insert(i, v.clone());
                }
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
                let insert_items = if args.len() > 2 { &args[2..] } else { &[] };
                let final_len = (len as usize) - delete_count + insert_items.len();
                if final_len > self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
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
                            if out.len().saturating_add(slice.len())
                                > self.limits.max_collection_len
                            {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            out.extend_from_slice(slice);
                        }
                        other => {
                            if out.len() >= self.limits.max_collection_len {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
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
            ArrayOp::Includes => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                let items = self.heap.arr(aid);
                let start = normalize_index(args.get(1), items.len() as isize, 0);
                let found = items[start..].iter().any(|v| {
                    v.strict_eq(&target)
                        || matches!((v, &target), (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan())
                });
                Ok(Value::Bool(found))
            }
            ArrayOp::IndexOf => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                let items = self.heap.arr(aid);
                let start = normalize_index(args.get(1), items.len() as isize, 0);
                let found = items[start..]
                    .iter()
                    .position(|v| v.strict_eq(&target))
                    .map(|p| (start + p) as f64)
                    .unwrap_or(-1.0);
                Ok(Value::Number(found))
            }
            ArrayOp::LastIndexOf => {
                let target = args.first().cloned().unwrap_or(Value::Undefined);
                let items = self.heap.arr(aid);
                let found = items
                    .iter()
                    .rposition(|v| v.strict_eq(&target))
                    .map(|p| p as f64)
                    .unwrap_or(-1.0);
                Ok(Value::Number(found))
            }
            ArrayOp::At => {
                let items = self.heap.arr(aid);
                let len = items.len() as isize;
                let idx = args.first().map_or(0, |v| to_int32(v.to_number()) as isize);
                let actual = if idx < 0 { len + idx } else { idx };
                if actual < 0 || actual >= len {
                    Ok(Value::Undefined)
                } else {
                    Ok(items[actual as usize].clone())
                }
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
            ArrayOp::FlatMap => {
                let cb = require_callback(args.first(), "flatMap", span)?;
                let items = self.heap.arr(aid).to_vec();
                let mut out = Vec::new();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let mapped = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item, Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    match mapped {
                        Value::Array(inner) => {
                            let slice = self.heap.arr(inner);
                            if out.len().saturating_add(slice.len())
                                > self.limits.max_collection_len
                            {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            out.extend_from_slice(slice);
                        }
                        other => {
                            if out.len() >= self.limits.max_collection_len {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            out.push(other);
                        }
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            ArrayOp::Map => {
                let cb = require_callback(args.first(), "map", span)?;
                let items = self.heap.arr(aid).to_vec();
                let mut out = Vec::with_capacity(items.len());
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let mapped = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item, Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    out.push(mapped);
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            ArrayOp::Filter => {
                let cb = require_callback(args.first(), "filter", span)?;
                let items = self.heap.arr(aid).to_vec();
                let mut out = Vec::new();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let keep = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item.clone(), Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    if keep.is_truthy() {
                        out.push(item);
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(out)?))
            }
            ArrayOp::Reduce | ArrayOp::ReduceRight => {
                let cb = require_callback(args.first(), "reduce", span)?;
                let items = self.heap.arr(aid).to_vec();
                let indices: Vec<usize> = if op == ArrayOp::Reduce {
                    (0..items.len()).collect()
                } else {
                    (0..items.len()).rev().collect()
                };
                let mut iter = indices.into_iter();
                let mut acc = if args.len() >= 2 {
                    args[1].clone()
                } else if let Some(first_idx) = iter.next() {
                    items[first_idx].clone()
                } else {
                    return Err(ScriptError::Runtime {
                        message: "Reduce of empty array with no initial value".into(),
                        span,
                    });
                };
                for idx in iter {
                    self.step(host)?;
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
            ArrayOp::Find => {
                let cb = require_callback(args.first(), "find", span)?;
                let items = self.heap.arr(aid).to_vec();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let hit = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item.clone(), Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    if hit.is_truthy() {
                        return Ok(item);
                    }
                }
                Ok(Value::Undefined)
            }
            ArrayOp::FindIndex => {
                let cb = require_callback(args.first(), "findIndex", span)?;
                let items = self.heap.arr(aid).to_vec();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let hit = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item, Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    if hit.is_truthy() {
                        return Ok(Value::Number(i as f64));
                    }
                }
                Ok(Value::Number(-1.0))
            }
            ArrayOp::Some => {
                let cb = require_callback(args.first(), "some", span)?;
                let items = self.heap.arr(aid).to_vec();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let hit = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item, Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    if hit.is_truthy() {
                        return Ok(Value::Bool(true));
                    }
                }
                Ok(Value::Bool(false))
            }
            ArrayOp::Every => {
                let cb = require_callback(args.first(), "every", span)?;
                let items = self.heap.arr(aid).to_vec();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    let hit = self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item, Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                    if !hit.is_truthy() {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            ArrayOp::ForEach => {
                let cb = require_callback(args.first(), "forEach", span)?;
                let items = self.heap.arr(aid).to_vec();
                for (i, item) in items.into_iter().enumerate() {
                    self.step(host)?;
                    self.call_value(
                        cb.clone(),
                        Value::Undefined,
                        &[item, Value::Number(i as f64), Value::Array(aid)],
                        span,
                        host,
                    )?;
                }
                Ok(Value::Undefined)
            }
            ArrayOp::Sort => {
                let cmp = match args.first() {
                    None | Some(Value::Undefined) => None,
                    Some(v) if v.is_callable() => Some(v.clone()),
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "Array.sort comparator must be a function".into(),
                            span,
                        });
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
                let arr = self.heap.arr_mut(aid);
                for slot in &mut arr[start..end] {
                    *slot = fill_val.clone();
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
                if out.len() >= self.limits.max_collection_len {
                    return Err(ScriptError::CollectionLimitExceeded {
                        limit: self.limits.max_collection_len,
                    });
                }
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

    pub(super) fn own_keys(
        &self,
        val: Option<&Value>,
        span: Option<SourceSpan>,
    ) -> Result<Vec<String>, ScriptError> {
        match val {
            Some(Value::Object(oid)) => Ok(self
                .heap
                .obj(*oid)
                .iter()
                .map(|(k, _)| k.to_owned())
                .collect()),
            Some(Value::Array(aid)) => Ok((0..self.heap.arr(*aid).len())
                .map(|i| i.to_string())
                .collect()),
            Some(Value::Undefined | Value::Null) | None => Err(ScriptError::Runtime {
                message: "Cannot convert undefined or null to object".into(),
                span,
            }),
            _ => Ok(Vec::new()),
        }
    }
}

fn require_callback(
    arg: Option<&Value>,
    method: &str,
    span: Option<SourceSpan>,
) -> Result<Value, ScriptError> {
    match arg {
        Some(v) if v.is_callable() => Ok(v.clone()),
        _ => Err(ScriptError::Runtime {
            message: format!("Array.{method} requires a callback function"),
            span,
        }),
    }
}

fn normalize_index(arg: Option<&Value>, len: isize, default: isize) -> usize {
    let raw = match arg {
        None | Some(Value::Undefined) => return default.clamp(0, len) as usize,
        Some(v) => v.to_number(),
    };
    if raw.is_nan() {
        return 0;
    }
    if raw == f64::INFINITY {
        return len as usize;
    }
    if raw == f64::NEG_INFINITY {
        return 0;
    }
    let idx = raw.trunc() as isize;
    let resolved = if idx < 0 { len + idx } else { idx };
    resolved.clamp(0, len) as usize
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

fn utf16_offset_to_byte(s: &str, u16_offset: usize) -> usize {
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= u16_offset {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

fn format_int_radix(mut n: i128, radix: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let neg = n < 0;
    if neg {
        n = -n;
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut chars = Vec::new();
    while n > 0 {
        let rem = (n % i128::from(radix)) as usize;
        chars.push(DIGITS[rem] as char);
        n /= i128::from(radix);
    }
    if neg {
        chars.push('-');
    }
    chars.into_iter().rev().collect()
}

fn js_parse_int(s: &str, radix: i32) -> f64 {
    let mut trimmed = s.trim_start();
    let mut neg = false;
    if let Some(rest) = trimmed.strip_prefix('-') {
        neg = true;
        trimmed = rest;
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        trimmed = rest;
    }
    let r = if radix == 0 {
        if let Some(rest) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            trimmed = rest;
            16
        } else {
            10
        }
    } else if !(2..=36).contains(&radix) {
        return f64::NAN;
    } else {
        if radix == 16
            && let Some(rest) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
        {
            trimmed = rest;
        }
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
    let mut i = 0;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let mut has_digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digits = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digits = true;
            i += 1;
        }
    }
    if !has_digits {
        return f64::NAN;
    }
    let before_exp = i;
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exp_digits_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_digits_start {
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
        MathOp::Round => {
            if a.is_nan() || a.is_infinite() || a == 0.0 {
                a
            } else {
                (a + 0.5).floor()
            }
        }
        MathOp::Trunc => a.trunc(),
        MathOp::Min => {
            let mut acc = f64::INFINITY;
            for arg in args {
                let n = arg.to_number();
                if n.is_nan() {
                    return f64::NAN;
                }
                if n < acc || (n == 0.0 && acc == 0.0 && n.is_sign_negative()) {
                    acc = n;
                }
            }
            acc
        }
        MathOp::Max => {
            let mut acc = f64::NEG_INFINITY;
            for arg in args {
                let n = arg.to_number();
                if n.is_nan() {
                    return f64::NAN;
                }
                if n > acc || (n == 0.0 && acc == 0.0 && n.is_sign_positive()) {
                    acc = n;
                }
            }
            acc
        }
        MathOp::Pow => a.powf(b),
        MathOp::Sqrt => a.sqrt(),
        MathOp::Cbrt => a.cbrt(),
        MathOp::Sign => {
            if a.is_nan() || a == 0.0 {
                a
            } else if a > 0.0 {
                1.0
            } else {
                -1.0
            }
        }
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
            let mut sum = 0.0;
            for arg in args {
                let n = arg.to_number();
                if n.is_infinite() {
                    return f64::INFINITY;
                }
                sum += n * n;
            }
            sum.sqrt()
        }
    }
}
