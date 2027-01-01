//! Send-safe indexed VM heap arena with exact byte accounting and mark-and-sweep GC.
use crate::{
    error::{ScriptError, SourceSpan},
    limits::Limits,
    regex::CompiledRegex,
    value::{
        ArrId, Binding, Closure, ClosureId, ElemId, Env, EnvBindings, EnvId, JsElement, JsObject,
        ObjId, Value,
    },
};
use std::sync::Arc;

const OBJECT_BASE_BYTES: usize = 96;
const ENTRY_OVERHEAD_BYTES: usize = 48;
const ARRAY_BASE_BYTES: usize = 48;
const VALUE_SLOT_BYTES: usize = 32;
const ENV_BASE_BYTES: usize = 64;
const CLOSURE_BYTES: usize = 64;
const ELEMENT_BASE_BYTES: usize = 64;
const STRING_OVERHEAD_BYTES: usize = 24;

#[derive(Debug)]
struct Arena<T> {
    slots: Vec<Option<T>>,
    free: Vec<usize>,
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> Arena<T> {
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
            objects: Arena::default(),
            arrays: Arena::default(),
            envs: Arena::default(),
            free_env_bindings: Vec::new(),
            closures: Arena::default(),
            elements: Arena::default(),
            heap_bytes: 0,
            limits,
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::new(self.limits);
    }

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

    fn charge_str_bytes(&mut self, len: usize) -> Result<(), ScriptError> {
        if len > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        self.charge_bytes(len.saturating_add(STRING_OVERHEAD_BYTES))
    }

    fn check_len(&self, len: usize) -> Result<(), ScriptError> {
        if len > self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        Ok(())
    }

    pub(crate) fn alloc_str(&mut self, s: &str) -> Result<Arc<str>, ScriptError> {
        self.charge_str_bytes(s.len())?;
        Ok(Arc::from(s))
    }

    pub(crate) fn alloc_string(&mut self, s: impl Into<String>) -> Result<Arc<str>, ScriptError> {
        let s = s.into();
        self.charge_str_bytes(s.len())?;
        Ok(Arc::from(s))
    }

    pub(crate) fn alloc_arc_str(&mut self, s: Arc<str>) -> Result<Arc<str>, ScriptError> {
        self.charge_str_bytes(s.len())?;
        Ok(s)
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
        let cost = OBJECT_BASE_BYTES
            .saturating_add(obj.len().saturating_mul(ENTRY_OVERHEAD_BYTES))
            .saturating_add(obj.key_bytes());
        self.charge_bytes(cost)?;
        Ok(ObjId(self.objects.alloc(obj)))
    }

    pub(crate) fn alloc_array(&mut self, items: Vec<Value>) -> Result<ArrId, ScriptError> {
        self.check_len(items.len())?;
        let cost = ARRAY_BASE_BYTES.saturating_add(items.len().saturating_mul(VALUE_SLOT_BYTES));
        self.charge_bytes(cost)?;
        Ok(ArrId(self.arrays.alloc(items)))
    }

    pub(crate) fn alloc_env(
        &mut self,
        parent: Option<EnvId>,
        is_function_scope: bool,
    ) -> Result<EnvId, ScriptError> {
        self.charge_bytes(ENV_BASE_BYTES)?;
        let env = Env {
            parent,
            is_function_scope,
            bindings: self
                .free_env_bindings
                .pop()
                .unwrap_or_else(EnvBindings::new),
            escaped: false,
        };
        Ok(EnvId(self.envs.alloc(env)))
    }

    pub(crate) fn alloc_closure(&mut self, closure: Closure) -> Result<ClosureId, ScriptError> {
        self.charge_bytes(CLOSURE_BYTES)?;
        self.mark_env_escaped(closure.env);
        Ok(ClosureId(self.closures.alloc(closure)))
    }

    /// Mark `env` and all of its lexical ancestors as captured/escaped so they cannot be
    /// reclaimed eagerly when their enclosing statement or call returns.
    pub(crate) fn mark_env_escaped(&mut self, env: EnvId) {
        let mut cur = Some(env);
        while let Some(id) = cur {
            let env_ref = self.envs.get_mut(id.0);
            if env_ref.escaped {
                break;
            }
            env_ref.escaped = true;
            cur = env_ref.parent;
        }
    }

    pub(crate) fn env_is_escaped(&self, env: EnvId) -> bool {
        self.envs.get(env.0).escaped
    }

    /// Reclaim a scope environment immediately on scope exit if no closure ever captured it
    /// (or any descendant environment), refunding its accounted bytes and recycling its slot.
    pub(crate) fn release_env_if_unescaped(&mut self, env: EnvId) {
        let Some(existing) = self.envs.slots[env.0].as_ref() else {
            return;
        };
        if existing.escaped {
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
        let cost =
            ELEMENT_BASE_BYTES.saturating_add(elem.children.len().saturating_mul(VALUE_SLOT_BYTES));
        self.charge_bytes(cost)?;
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
        if crate::validate::is_forbidden_property(&key) {
            return Err(ScriptError::forbidden_prop(key.as_ref(), span));
        }
        if !self.obj(id).contains_key(&key) {
            self.check_len(self.obj(id).len().saturating_add(1))?;
            self.charge_bytes(key.len().saturating_add(ENTRY_OVERHEAD_BYTES))?;
        }
        self.obj_mut(id).set_arc(key, value, span)?;
        Ok(())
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
        if let Some(existing) = self.envs.get_mut(env.0).bindings.get_mut(&name) {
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

    pub(crate) fn env_contains_own(&self, env: EnvId, name: &str) -> bool {
        self.envs.get(env.0).bindings.contains_key(name)
    }

    pub(crate) fn env_find_function_scope(&self, mut env: EnvId) -> EnvId {
        loop {
            let cur = self.envs.get(env.0);
            if cur.is_function_scope {
                return env;
            }
            match cur.parent {
                Some(p) => env = p,
                None => return env,
            }
        }
    }

    pub(crate) fn env_get(&self, mut env: EnvId, name: &str) -> Option<Value> {
        loop {
            let cur = self.envs.get(env.0);
            if let Some(binding) = cur.bindings.get(name) {
                return Some(binding.value.clone());
            }
            env = cur.parent?;
        }
    }

    #[inline(always)]
    fn env_with_mutable<T>(
        &mut self,
        mut env: EnvId,
        name: &str,
        ref_error: bool,
        missing_span: Option<SourceSpan>,
        const_span: Option<SourceSpan>,
        f: impl FnOnce(&mut Binding) -> T,
    ) -> Result<T, ScriptError> {
        loop {
            let cur = self.envs.get_mut(env.0);
            if let Some(binding) = cur.bindings.get_mut(name) {
                if !binding.mutable {
                    return Err(ScriptError::runtime(
                        format!("cannot assign to `const` variable `{name}`"),
                        const_span,
                    ));
                }
                return Ok(f(binding));
            }
            match cur.parent {
                Some(p) => env = p,
                None => {
                    let msg = if ref_error {
                        format!("ReferenceError: `{name}` is not defined")
                    } else {
                        format!("undeclared variable `{name}`")
                    };
                    return Err(ScriptError::runtime(msg, missing_span));
                }
            }
        }
    }

    pub(crate) fn env_assign(
        &mut self,
        env: EnvId,
        name: &str,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        self.env_with_mutable(env, name, false, span, span, |b| b.value = value)
    }

    pub(crate) fn env_update_number(
        &mut self,
        env: EnvId,
        name: &str,
        delta: f64,
        prefix: bool,
        ident_span: SourceSpan,
        op_span: SourceSpan,
    ) -> Result<f64, ScriptError> {
        self.env_with_mutable(env, name, true, Some(ident_span), Some(op_span), |b| {
            let old_n = b.value.to_number();
            let new_n = old_n + delta;
            b.value = Value::Number(new_n);
            if prefix { new_n } else { old_n }
        })
    }

    /// Reclaim unreachable heap slots between top-level invocations and recompute exact live bytes.
    pub(crate) fn collect_garbage(&mut self, root_envs: &[EnvId], root_values: &[Value]) {
        let mut mark_obj = vec![false; self.objects.slots.len()];
        let mut mark_arr = vec![false; self.arrays.slots.len()];
        let mut mark_env = vec![false; self.envs.slots.len()];
        let mut mark_clo = vec![false; self.closures.slots.len()];
        let mut mark_elm = vec![false; self.elements.slots.len()];

        enum Work {
            Obj(ObjId),
            Arr(ArrId),
            Env(EnvId),
            Clo(ClosureId),
            Elm(ElemId),
        }

        let mut stack: Vec<Work> = root_envs.iter().copied().map(Work::Env).collect();
        let push_val = |v: &Value, stack: &mut Vec<Work>| match v {
            Value::Object(id) => stack.push(Work::Obj(*id)),
            Value::Array(id) => stack.push(Work::Arr(*id)),
            Value::Closure(id) => stack.push(Work::Clo(*id)),
            Value::Element(id) => stack.push(Work::Elm(*id)),
            _ => {}
        };
        for val in root_values {
            push_val(val, &mut stack);
        }

        while let Some(item) = stack.pop() {
            match item {
                Work::Obj(ObjId(i)) if !mark_obj[i] => {
                    mark_obj[i] = true;
                    if let Some(obj) = &self.objects.slots[i] {
                        for (_, v) in obj.iter() {
                            push_val(v, &mut stack);
                        }
                    }
                }
                Work::Arr(ArrId(i)) if !mark_arr[i] => {
                    mark_arr[i] = true;
                    if let Some(arr) = &self.arrays.slots[i] {
                        for v in arr {
                            push_val(v, &mut stack);
                        }
                    }
                }
                Work::Env(EnvId(i)) if !mark_env[i] => {
                    mark_env[i] = true;
                    if let Some(env) = &self.envs.slots[i] {
                        if let Some(parent) = env.parent {
                            stack.push(Work::Env(parent));
                        }
                        env.bindings
                            .for_each_entry(|_, b| push_val(&b.value, &mut stack));
                    }
                }
                Work::Clo(ClosureId(i)) if !mark_clo[i] => {
                    mark_clo[i] = true;
                    if let Some(clo) = &self.closures.slots[i] {
                        stack.push(Work::Env(clo.env));
                        if let Some(this_val) = &clo.captured_this {
                            push_val(this_val, &mut stack);
                        }
                    }
                }
                Work::Elm(ElemId(i)) if !mark_elm[i] => {
                    mark_elm[i] = true;
                    if let Some(elm) = &self.elements.slots[i] {
                        stack.push(Work::Obj(elm.props));
                        for child in &elm.children {
                            push_val(child, &mut stack);
                        }
                    }
                }
                _ => {}
            }
        }

        let count_val_str = |v: &Value| match v {
            Value::String(s) => s.len().saturating_add(STRING_OVERHEAD_BYTES),
            Value::Regex(re) => re.estimated_bytes(),
            _ => 0,
        };
        self.heap_bytes = self
            .objects
            .sweep(&mark_obj, |obj| {
                obj.iter().fold(OBJECT_BASE_BYTES, |acc, (k, v)| {
                    acc.saturating_add(ENTRY_OVERHEAD_BYTES)
                        .saturating_add(k.len())
                        .saturating_add(count_val_str(v))
                })
            })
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
            .saturating_add(self.closures.sweep(&mark_clo, |_| CLOSURE_BYTES))
            .saturating_add(self.elements.sweep(&mark_elm, |elm| {
                elm.children.iter().fold(
                    ELEMENT_BASE_BYTES
                        .saturating_add(elm.children.len().saturating_mul(VALUE_SLOT_BYTES)),
                    |acc, c| acc.saturating_add(count_val_str(c)),
                )
            }));
    }
}
