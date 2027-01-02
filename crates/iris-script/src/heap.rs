//! Send-safe indexed VM heap arena with exact byte accounting and mark-and-sweep GC.
use crate::{
    error::{ScriptError, SourceSpan},
    limits::Limits,
    regex::CompiledRegex,
    validate::is_forbidden_property,
    value::{
        ArrId, Binding, Closure, ClosureId, ElemId, Env, EnvBindings, EnvId, JsElement, JsObject,
        JsStr, ObjId, Value,
    },
};
use std::{collections::HashSet, sync::Arc};

const OBJECT_BASE_BYTES: usize = 96;
const ENTRY_OVERHEAD_BYTES: usize = 48;
const ARRAY_BASE_BYTES: usize = 48;
pub(crate) const VALUE_SLOT_BYTES: usize = 32;
const ENV_BASE_BYTES: usize = 64;
const CLOSURE_BYTES: usize = 64;
const ELEMENT_BASE_BYTES: usize = 64;
pub(crate) const STRING_OVERHEAD_BYTES: usize = 24;

#[derive(Debug)]
struct Arena<T> {
    slots: Vec<Option<T>>,
    free: Vec<usize>,
}

impl<T> Arena<T> {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }

    #[inline(always)]
    fn alloc(&mut self, val: T) -> usize {
        if let Some(slot) = self.free.pop() {
            self.slots[slot] = Some(val);
            slot
        } else {
            let slot = self.slots.len();
            self.slots.push(Some(val));
            slot
        }
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> &T {
        self.slots[idx].as_ref().expect("live heap slot")
    }

    #[inline(always)]
    fn get_mut(&mut self, idx: usize) -> &mut T {
        self.slots[idx].as_mut().expect("live heap slot")
    }

    fn sweep(&mut self, marks: &[bool], mut bytes_of: impl FnMut(&T) -> usize) -> usize {
        let mut live = 0usize;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if !marks[i] {
                if slot.take().is_some() {
                    self.free.push(i);
                }
            } else if let Some(item) = slot {
                live = live.saturating_add(bytes_of(item));
            }
        }
        live
    }
}

#[derive(Debug)]
pub(crate) struct Heap {
    objects: Arena<JsObject>,
    arrays: Arena<Vec<Value>>,
    envs: Arena<Env>,
    free_env_bindings: Vec<EnvBindings>,
    closures: Arena<Closure>,
    elements: Arena<JsElement>,
    heap_bytes: usize,
    limits: Limits,
}

impl Heap {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            objects: Arena::new(),
            arrays: Arena::new(),
            envs: Arena::new(),
            free_env_bindings: Vec::new(),
            closures: Arena::new(),
            elements: Arena::new(),
            heap_bytes: 0,
            limits,
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::new(self.limits);
    }

    #[inline]
    pub(crate) fn charge_bytes(&mut self, bytes: usize) -> Result<(), ScriptError> {
        let next = self.heap_bytes.saturating_add(bytes);
        if next > self.limits.max_heap_bytes {
            return Err(ScriptError::HeapLimitExceeded {
                limit: self.limits.max_heap_bytes,
            });
        }
        self.heap_bytes = next;
        Ok(())
    }

    #[inline]
    pub(crate) fn charge_slots(&mut self, slots: usize) -> Result<(), ScriptError> {
        self.charge_bytes(slots.saturating_mul(VALUE_SLOT_BYTES))
    }

    #[inline]
    pub(crate) fn refund_slots(&mut self, slots: usize) {
        self.heap_bytes = self
            .heap_bytes
            .saturating_sub(slots.saturating_mul(VALUE_SLOT_BYTES));
    }

    pub(crate) fn arr_replace(&mut self, id: ArrId, items: Vec<Value>) -> Result<(), ScriptError> {
        let cur_len = self.arr(id).len();
        let new_len = items.len();
        if new_len > cur_len {
            self.charge_slots(new_len - cur_len)?;
        } else if cur_len > new_len {
            self.refund_slots(cur_len - new_len);
        }
        *self.arr_mut(id) = items;
        Ok(())
    }

    #[inline]
    fn charge_str_bytes(&mut self, len: usize) -> Result<(), ScriptError> {
        if len > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        if len <= 1 {
            Ok(())
        } else {
            self.charge_bytes(len.saturating_add(STRING_OVERHEAD_BYTES))
        }
    }

    #[inline]
    fn check_len(&self, len: usize) -> Result<(), ScriptError> {
        if len > self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        Ok(())
    }

    pub(crate) fn alloc_str(&mut self, s: &str) -> Result<JsStr, ScriptError> {
        self.charge_str_bytes(s.len())?;
        Ok(JsStr::from_str(s))
    }

    pub(crate) fn alloc_string(&mut self, s: impl Into<String>) -> Result<JsStr, ScriptError> {
        let s = s.into();
        self.charge_str_bytes(s.len())?;
        Ok(JsStr::from_string(s))
    }

    pub(crate) fn alloc_arc_str(&mut self, s: &Arc<str>) -> Result<JsStr, ScriptError> {
        self.alloc_str(s.as_ref())
    }

    /// Append `rhs` onto `lhs` (mutating in-place when `lhs` is uniquely owned).
    pub(crate) fn concat_js_str(
        &mut self,
        mut lhs: JsStr,
        rhs: &str,
    ) -> Result<JsStr, ScriptError> {
        if rhs.is_empty() {
            return Ok(lhs);
        }
        let new_len = lhs.len().saturating_add(rhs.len());
        if new_len > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        if self.heap_bytes.saturating_add(rhs.len()) <= self.limits.max_heap_bytes
            && lhs.try_append_in_place(rhs)
        {
            self.heap_bytes += rhs.len();
            return Ok(lhs);
        }
        self.charge_bytes(new_len.saturating_add(STRING_OVERHEAD_BYTES))?;
        let mut out = String::with_capacity(new_len);
        out.push_str(&lhs);
        out.push_str(rhs);
        Ok(JsStr::from_string(out))
    }

    pub(crate) fn alloc_regex(
        &mut self,
        regex: CompiledRegex,
    ) -> Result<Arc<CompiledRegex>, ScriptError> {
        self.charge_bytes(regex.estimated_bytes())?;
        Ok(Arc::new(regex))
    }

    pub(crate) fn charge_regex(&mut self, regex: &CompiledRegex) -> Result<(), ScriptError> {
        self.charge_bytes(regex.estimated_bytes())
    }

    pub(crate) fn alloc_object(&mut self, obj: JsObject) -> Result<ObjId, ScriptError> {
        self.check_len(obj.len())?;
        self.charge_bytes(
            OBJECT_BASE_BYTES
                .saturating_add(obj.len().saturating_mul(ENTRY_OVERHEAD_BYTES))
                .saturating_add(obj.key_bytes()),
        )?;
        Ok(ObjId(self.objects.alloc(obj)))
    }

    pub(crate) fn alloc_array(&mut self, items: Vec<Value>) -> Result<ArrId, ScriptError> {
        self.check_len(items.len())?;
        self.charge_bytes(
            ARRAY_BASE_BYTES.saturating_add(items.len().saturating_mul(VALUE_SLOT_BYTES)),
        )?;
        Ok(ArrId(self.arrays.alloc(items)))
    }

    pub(crate) fn alloc_env(
        &mut self,
        parent: Option<EnvId>,
        is_function_scope: bool,
    ) -> Result<EnvId, ScriptError> {
        self.charge_bytes(ENV_BASE_BYTES)?;
        let bindings = self
            .free_env_bindings
            .pop()
            .unwrap_or_else(EnvBindings::new);
        Ok(EnvId(self.envs.alloc(Env {
            parent,
            is_function_scope,
            bindings,
            escaped: false,
        })))
    }

    pub(crate) fn alloc_closure(&mut self, closure: Closure) -> Result<ClosureId, ScriptError> {
        self.charge_bytes(CLOSURE_BYTES)?;
        self.mark_env_escaped(closure.env);
        Ok(ClosureId(self.closures.alloc(closure)))
    }

    pub(crate) fn mark_env_escaped(&mut self, env: EnvId) {
        let mut cur = Some(env);
        while let Some(id) = cur {
            let env_ref = self.envs.get_mut(id.0);
            if std::mem::replace(&mut env_ref.escaped, true) {
                break;
            }
            cur = env_ref.parent;
        }
    }

    pub(crate) fn env_is_escaped(&self, env: EnvId) -> bool {
        self.envs.get(env.0).escaped
    }

    pub(crate) fn release_env_if_unescaped(&mut self, env: EnvId) {
        if self.envs.slots[env.0].as_ref().is_none_or(|e| e.escaped) {
            return;
        }
        if let Some(mut removed) = self.envs.slots[env.0].take() {
            let mut freed = ENV_BASE_BYTES;
            removed.bindings.for_each_entry(|name, _| {
                freed = freed
                    .saturating_add(name.len())
                    .saturating_add(ENTRY_OVERHEAD_BYTES);
            });
            self.heap_bytes = self.heap_bytes.saturating_sub(freed);
            self.envs.free.push(env.0);
            if self.free_env_bindings.len() < 32 {
                removed.bindings.clear();
                self.free_env_bindings.push(removed.bindings);
            }
        }
    }

    pub(crate) fn alloc_element(&mut self, elem: JsElement) -> Result<ElemId, ScriptError> {
        self.check_len(elem.children.len())?;
        self.charge_bytes(
            ELEMENT_BASE_BYTES.saturating_add(elem.children.len().saturating_mul(VALUE_SLOT_BYTES)),
        )?;
        Ok(ElemId(self.elements.alloc(elem)))
    }

    #[inline(always)]
    pub(crate) fn obj(&self, id: ObjId) -> &JsObject {
        self.objects.get(id.0)
    }

    #[inline(always)]
    pub(crate) fn obj_mut(&mut self, id: ObjId) -> &mut JsObject {
        self.objects.get_mut(id.0)
    }

    pub(crate) fn obj_set_arc(
        &mut self,
        id: ObjId,
        key: Arc<str>,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        if is_forbidden_property(&key) {
            return Err(ScriptError::forbidden_prop(key.as_ref(), span));
        }
        if !self.obj(id).contains_key_arc(&key) {
            self.check_len(self.obj(id).len().saturating_add(1))?;
            self.charge_bytes(key.len().saturating_add(ENTRY_OVERHEAD_BYTES))?;
        }
        self.obj_mut(id).set_arc(key, value, span).map(|_| ())
    }

    #[inline(always)]
    pub(crate) fn arr(&self, id: ArrId) -> &[Value] {
        self.arrays.get(id.0)
    }

    #[inline(always)]
    pub(crate) fn arr_mut(&mut self, id: ArrId) -> &mut Vec<Value> {
        self.arrays.get_mut(id.0)
    }

    pub(crate) fn arr_push(&mut self, id: ArrId, value: Value) -> Result<(), ScriptError> {
        self.check_len(self.arr(id).len().saturating_add(1))?;
        self.charge_bytes(VALUE_SLOT_BYTES)?;
        self.arr_mut(id).push(value);
        Ok(())
    }

    pub(crate) fn arr_set_index(
        &mut self,
        id: ArrId,
        index: usize,
        value: Value,
    ) -> Result<(), ScriptError> {
        self.check_len(index.saturating_add(1))?;
        let len = self.arr(id).len();
        if index >= len {
            self.charge_bytes((index + 1 - len).saturating_mul(VALUE_SLOT_BYTES))?;
            self.arr_mut(id).resize(index + 1, Value::Undefined);
        }
        self.arr_mut(id)[index] = value;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn closure(&self, id: ClosureId) -> &Closure {
        self.closures.get(id.0)
    }

    #[inline(always)]
    pub(crate) fn element(&self, id: ElemId) -> &JsElement {
        self.elements.get(id.0)
    }

    pub(crate) fn env_define(
        &mut self,
        env: EnvId,
        name: Arc<str>,
        value: Value,
        mutable: bool,
    ) -> Result<(), ScriptError> {
        if let Some(existing) = self.envs.get_mut(env.0).bindings.get_mut_arc(&name) {
            *existing = Binding { value, mutable };
            return Ok(());
        }
        self.charge_bytes(name.len().saturating_add(ENTRY_OVERHEAD_BYTES))?;
        self.envs
            .get_mut(env.0)
            .bindings
            .insert_new(name, Binding { value, mutable });
        Ok(())
    }

    pub(crate) fn env_contains_own_arc(&self, env: EnvId, name: &Arc<str>) -> bool {
        self.envs.get(env.0).bindings.contains_key_arc(name)
    }

    pub(crate) fn env_find_function_scope(&self, mut env: EnvId) -> EnvId {
        while !self.envs.get(env.0).is_function_scope
            && let Some(p) = self.envs.get(env.0).parent
        {
            env = p;
        }
        env
    }

    #[inline]
    pub(crate) fn env_get_arc(&self, mut env: EnvId, name: &Arc<str>) -> Option<Value> {
        loop {
            let cur = self.envs.get(env.0);
            if let Some(binding) = cur.bindings.get_arc(name) {
                return Some(binding.value.clone());
            }
            env = cur.parent?;
        }
    }

    #[inline(always)]
    fn env_with_mutable_arc<T>(
        &mut self,
        mut env: EnvId,
        name: &Arc<str>,
        ref_error: bool,
        missing_span: Option<SourceSpan>,
        const_span: Option<SourceSpan>,
        f: impl FnOnce(&mut Binding) -> T,
    ) -> Result<T, ScriptError> {
        loop {
            let cur = self.envs.get_mut(env.0);
            if let Some(binding) = cur.bindings.get_mut_arc(name) {
                if !binding.mutable {
                    return Err(ScriptError::runtime(
                        format!("cannot assign to `const` variable `{name}`"),
                        const_span,
                    ));
                }
                return Ok(f(binding));
            }
            let Some(p) = cur.parent else {
                let msg = if ref_error {
                    format!("ReferenceError: `{name}` is not defined")
                } else {
                    format!("undeclared variable `{name}`")
                };
                return Err(ScriptError::runtime(msg, missing_span));
            };
            env = p;
        }
    }

    pub(crate) fn env_assign_arc(
        &mut self,
        env: EnvId,
        name: &Arc<str>,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        self.env_with_mutable_arc(env, name, false, span, span, |b| b.value = value)
    }

    pub(crate) fn env_add_assign_str(
        &mut self,
        mut env: EnvId,
        name: &Arc<str>,
        old_s: JsStr,
        rhs: &str,
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        let target = loop {
            let cur = self.envs.get(env.0);
            if let Some(b) = cur.bindings.get_arc(name) {
                if !b.mutable {
                    return Err(ScriptError::runtime(
                        format!("cannot assign to `const` variable `{name}`"),
                        span,
                    ));
                }
                break env.0;
            }
            env = cur.parent.ok_or_else(|| {
                ScriptError::runtime(format!("undeclared variable `{name}`"), span)
            })?;
        };
        let same = !rhs.is_empty()
            && old_s.strong_count() == 2
            && self.envs.get(target).bindings.get_arc(name).is_some_and(
                |b| matches!(&b.value, Value::String(s) if s.ptr_id() == old_s.ptr_id()),
            );
        if same {
            let new_len = old_s.len().saturating_add(rhs.len());
            if new_len > self.limits.max_string_bytes {
                return Err(ScriptError::StringLimitExceeded {
                    limit: self.limits.max_string_bytes,
                });
            }
            self.charge_bytes(rhs.len())?;
            drop(old_s);
            if let Some(b) = self.envs.get_mut(target).bindings.get_mut_arc(name)
                && let Value::String(cur_s) = &mut b.value
            {
                let ok = cur_s.try_append_in_place(rhs);
                debug_assert!(ok);
                return Ok(b.value.clone());
            }
            unreachable!()
        }
        let val = Value::String(self.concat_js_str(old_s, rhs)?);
        if let Some(b) = self.envs.get_mut(target).bindings.get_mut_arc(name) {
            b.value = val.clone();
        }
        Ok(val)
    }

    pub(crate) fn env_update_number_arc(
        &mut self,
        env: EnvId,
        name: &Arc<str>,
        delta: f64,
        prefix: bool,
        ident_span: SourceSpan,
        op_span: SourceSpan,
    ) -> Result<f64, ScriptError> {
        self.env_with_mutable_arc(env, name, true, Some(ident_span), Some(op_span), |b| {
            let old_n = b.value.to_number();
            let new_n = old_n + delta;
            b.value = Value::Number(new_n);
            if prefix { new_n } else { old_n }
        })
    }

    /// Reclaim unreachable heap slots between top-level invocations and recompute exact
    /// deduplicated live bytes across all roots (including `export default` and `captured_this`).
    pub(crate) fn collect_garbage(&mut self, root_envs: &[EnvId], root_values: &[Value]) {
        let mut mark_obj = vec![false; self.objects.slots.len()];
        let mut mark_arr = vec![false; self.arrays.slots.len()];
        let mut mark_env = vec![false; self.envs.slots.len()];
        let mut mark_clo = vec![false; self.closures.slots.len()];
        let mut mark_elm = vec![false; self.elements.slots.len()];

        enum Work {
            Obj(usize),
            Arr(usize),
            Env(usize),
            Clo(usize),
            Elm(usize),
        }

        let mut stack: Vec<Work> = root_envs.iter().map(|e| Work::Env(e.0)).collect();
        let push_val = |v: &Value, stack: &mut Vec<Work>| match v {
            Value::Object(id) => stack.push(Work::Obj(id.0)),
            Value::Array(id) => stack.push(Work::Arr(id.0)),
            Value::Closure(id) => stack.push(Work::Clo(id.0)),
            Value::Element(id) => stack.push(Work::Elm(id.0)),
            _ => {}
        };
        root_values.iter().for_each(|v| push_val(v, &mut stack));

        while let Some(item) = stack.pop() {
            match item {
                Work::Obj(i) if !std::mem::replace(&mut mark_obj[i], true) => {
                    if let Some(obj) = &self.objects.slots[i] {
                        obj.iter().for_each(|(_, v)| push_val(v, &mut stack));
                    }
                }
                Work::Arr(i) if !std::mem::replace(&mut mark_arr[i], true) => {
                    if let Some(arr) = &self.arrays.slots[i] {
                        arr.iter().for_each(|v| push_val(v, &mut stack));
                    }
                }
                Work::Env(i) if !std::mem::replace(&mut mark_env[i], true) => {
                    if let Some(env) = &self.envs.slots[i] {
                        if let Some(parent) = env.parent {
                            stack.push(Work::Env(parent.0));
                        }
                        env.bindings
                            .for_each_entry(|_, b| push_val(&b.value, &mut stack));
                    }
                }
                Work::Clo(i) if !std::mem::replace(&mut mark_clo[i], true) => {
                    if let Some(clo) = &self.closures.slots[i] {
                        stack.push(Work::Env(clo.env.0));
                        if let Some(this_val) = &clo.captured_this {
                            push_val(this_val, &mut stack);
                        }
                    }
                }
                Work::Elm(i) if !std::mem::replace(&mut mark_elm[i], true) => {
                    if let Some(elm) = &self.elements.slots[i] {
                        stack.push(Work::Obj(elm.props.0));
                        elm.children.iter().for_each(|c| push_val(c, &mut stack));
                    }
                }
                _ => {}
            }
        }

        let mut seen_ptrs = HashSet::new();
        let mut count_val_str = |v: &Value| -> usize {
            match v {
                Value::String(s) if s.len() > 1 && seen_ptrs.insert(s.ptr_id()) => {
                    s.len().saturating_add(STRING_OVERHEAD_BYTES)
                }
                Value::Regex(re) if seen_ptrs.insert(Arc::as_ptr(re) as usize) => {
                    re.estimated_bytes()
                }
                _ => 0,
            }
        };

        let root_str_bytes = root_values
            .iter()
            .fold(0usize, |acc, v| acc.saturating_add(count_val_str(v)));
        self.heap_bytes = root_str_bytes
            .saturating_add(self.objects.sweep(&mark_obj, |obj| {
                obj.iter().fold(OBJECT_BASE_BYTES, |acc, (k, v)| {
                    acc.saturating_add(ENTRY_OVERHEAD_BYTES)
                        .saturating_add(k.len())
                        .saturating_add(count_val_str(v))
                })
            }))
            .saturating_add(self.arrays.sweep(&mark_arr, |arr| {
                arr.iter().fold(
                    ARRAY_BASE_BYTES.saturating_add(arr.len().saturating_mul(VALUE_SLOT_BYTES)),
                    |acc, v| acc.saturating_add(count_val_str(v)),
                )
            }))
            .saturating_add(self.envs.sweep(&mark_env, |env| {
                let mut acc = ENV_BASE_BYTES;
                env.bindings.for_each_entry(|k, b| {
                    acc = acc
                        .saturating_add(ENTRY_OVERHEAD_BYTES)
                        .saturating_add(k.len())
                        .saturating_add(count_val_str(&b.value));
                });
                acc
            }))
            .saturating_add(self.closures.sweep(&mark_clo, |clo| {
                CLOSURE_BYTES
                    .saturating_add(clo.captured_this.as_ref().map_or(0, &mut count_val_str))
            }))
            .saturating_add(self.elements.sweep(&mark_elm, |elm| {
                elm.children.iter().fold(
                    ELEMENT_BASE_BYTES
                        .saturating_add(elm.children.len().saturating_mul(VALUE_SLOT_BYTES)),
                    |acc, c| acc.saturating_add(count_val_str(c)),
                )
            }));
    }
}
