//! Send-safe indexed VM heap arena with exact byte accounting and mark-and-sweep GC.
use crate::{
    error::{ScriptError, SourceSpan},
    limits::Limits,
    regex::CompiledRegex,
    value::{
        ArrId, Binding, Closure, ClosureId, ElemId, Env, EnvId, JsElement, JsObject, ObjId, Value,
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
pub(crate) struct Heap {
    objects: Vec<Option<JsObject>>,
    free_objects: Vec<usize>,
    arrays: Vec<Option<Vec<Value>>>,
    free_arrays: Vec<usize>,
    envs: Vec<Option<Env>>,
    free_envs: Vec<usize>,
    closures: Vec<Option<Closure>>,
    free_closures: Vec<usize>,
    elements: Vec<Option<JsElement>>,
    free_elements: Vec<usize>,
    heap_bytes: usize,
    limits: Limits,
}

impl Heap {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            objects: Vec::new(),
            free_objects: Vec::new(),
            arrays: Vec::new(),
            free_arrays: Vec::new(),
            envs: Vec::new(),
            free_envs: Vec::new(),
            closures: Vec::new(),
            free_closures: Vec::new(),
            elements: Vec::new(),
            free_elements: Vec::new(),
            heap_bytes: 0,
            limits,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.objects.clear();
        self.free_objects.clear();
        self.arrays.clear();
        self.free_arrays.clear();
        self.envs.clear();
        self.free_envs.clear();
        self.closures.clear();
        self.free_closures.clear();
        self.elements.clear();
        self.free_elements.clear();
        self.heap_bytes = 0;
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

    pub(crate) fn alloc_string(&mut self, s: impl Into<String>) -> Result<Arc<str>, ScriptError> {
        let s = s.into();
        if s.len() > self.limits.max_string_bytes {
            return Err(ScriptError::StringLimitExceeded {
                limit: self.limits.max_string_bytes,
            });
        }
        self.charge_bytes(s.len().saturating_add(STRING_OVERHEAD_BYTES))?;
        Ok(Arc::from(s))
    }

    pub(crate) fn alloc_regex(
        &mut self,
        regex: CompiledRegex,
    ) -> Result<Arc<CompiledRegex>, ScriptError> {
        self.charge_bytes(regex.estimated_bytes())?;
        Ok(Arc::new(regex))
    }

    pub(crate) fn alloc_object(&mut self, obj: JsObject) -> Result<ObjId, ScriptError> {
        if obj.len() > self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        let cost = OBJECT_BASE_BYTES
            .saturating_add(obj.len().saturating_mul(ENTRY_OVERHEAD_BYTES))
            .saturating_add(obj.key_bytes());
        self.charge_bytes(cost)?;
        let idx = if let Some(slot) = self.free_objects.pop() {
            self.objects[slot] = Some(obj);
            slot
        } else {
            let slot = self.objects.len();
            self.objects.push(Some(obj));
            slot
        };
        Ok(ObjId(idx))
    }

    pub(crate) fn alloc_array(&mut self, items: Vec<Value>) -> Result<ArrId, ScriptError> {
        if items.len() > self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        let cost = ARRAY_BASE_BYTES.saturating_add(items.len().saturating_mul(VALUE_SLOT_BYTES));
        self.charge_bytes(cost)?;
        let idx = if let Some(slot) = self.free_arrays.pop() {
            self.arrays[slot] = Some(items);
            slot
        } else {
            let slot = self.arrays.len();
            self.arrays.push(Some(items));
            slot
        };
        Ok(ArrId(idx))
    }

    pub(crate) fn alloc_env(
        &mut self,
        parent: Option<EnvId>,
        is_function_scope: bool,
    ) -> Result<EnvId, ScriptError> {
        self.charge_bytes(ENV_BASE_BYTES)?;
        let env = Env::new(parent, is_function_scope);
        let idx = if let Some(slot) = self.free_envs.pop() {
            self.envs[slot] = Some(env);
            slot
        } else {
            let slot = self.envs.len();
            self.envs.push(Some(env));
            slot
        };
        Ok(EnvId(idx))
    }

    pub(crate) fn alloc_closure(&mut self, closure: Closure) -> Result<ClosureId, ScriptError> {
        self.charge_bytes(CLOSURE_BYTES)?;
        self.mark_env_escaped(closure.env);
        let idx = if let Some(slot) = self.free_closures.pop() {
            self.closures[slot] = Some(closure);
            slot
        } else {
            let slot = self.closures.len();
            self.closures.push(Some(closure));
            slot
        };
        Ok(ClosureId(idx))
    }

    /// Mark `env` and all of its lexical ancestors as captured/escaped so they cannot be
    /// reclaimed eagerly when their enclosing statement or call returns.
    pub(crate) fn mark_env_escaped(&mut self, env: EnvId) {
        let mut cur = Some(env);
        while let Some(id) = cur {
            let env_ref = self.envs[id.0].as_mut().expect("live env");
            if env_ref.escaped {
                break;
            }
            env_ref.escaped = true;
            cur = env_ref.parent;
        }
    }

    pub(crate) fn env_is_escaped(&self, env: EnvId) -> bool {
        self.envs[env.0].as_ref().expect("live env").escaped
    }

    /// Reclaim a scope environment immediately on scope exit if no closure ever captured it
    /// (or any descendant environment), refunding its accounted bytes and recycling its slot.
    pub(crate) fn release_env_if_unescaped(&mut self, env: EnvId) {
        let Some(existing) = self.envs[env.0].as_ref() else {
            return;
        };
        if existing.escaped {
            return;
        }
        if let Some(removed) = self.envs[env.0].take() {
            let mut freed = ENV_BASE_BYTES;
            for name in removed.bindings.keys() {
                freed = freed
                    .saturating_add(name.len())
                    .saturating_add(ENTRY_OVERHEAD_BYTES);
            }
            self.heap_bytes = self.heap_bytes.saturating_sub(freed);
            self.free_envs.push(env.0);
        }
    }

    pub(crate) fn alloc_element(&mut self, elem: JsElement) -> Result<ElemId, ScriptError> {
        if elem.children.len() > self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        let cost =
            ELEMENT_BASE_BYTES.saturating_add(elem.children.len().saturating_mul(VALUE_SLOT_BYTES));
        self.charge_bytes(cost)?;
        let idx = if let Some(slot) = self.free_elements.pop() {
            self.elements[slot] = Some(elem);
            slot
        } else {
            let slot = self.elements.len();
            self.elements.push(Some(elem));
            slot
        };
        Ok(ElemId(idx))
    }

    pub(crate) fn obj(&self, id: ObjId) -> &JsObject {
        self.objects[id.0].as_ref().expect("live object id")
    }

    pub(crate) fn obj_mut(&mut self, id: ObjId) -> &mut JsObject {
        self.objects[id.0].as_mut().expect("live object id")
    }

    pub(crate) fn obj_set(
        &mut self,
        id: ObjId,
        key: String,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        let already = self.obj(id).contains_key(&key);
        if !already {
            if self.obj(id).len() >= self.limits.max_collection_len {
                return Err(ScriptError::CollectionLimitExceeded {
                    limit: self.limits.max_collection_len,
                });
            }
            self.charge_bytes(key.len().saturating_add(ENTRY_OVERHEAD_BYTES))?;
        }
        self.obj_mut(id).set(key, value, span)?;
        Ok(())
    }

    pub(crate) fn arr(&self, id: ArrId) -> &[Value] {
        self.arrays[id.0].as_deref().expect("live array id")
    }

    pub(crate) fn arr_mut(&mut self, id: ArrId) -> &mut Vec<Value> {
        self.arrays[id.0].as_mut().expect("live array id")
    }

    pub(crate) fn arr_push(&mut self, id: ArrId, value: Value) -> Result<(), ScriptError> {
        if self.arr(id).len() >= self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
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
        if index >= self.limits.max_collection_len {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        let len = self.arr(id).len();
        if index >= len {
            let grow = index + 1 - len;
            self.charge_bytes(grow.saturating_mul(VALUE_SLOT_BYTES))?;
            self.arr_mut(id).resize(index + 1, Value::Undefined);
        }
        self.arr_mut(id)[index] = value;
        Ok(())
    }

    pub(crate) fn closure(&self, id: ClosureId) -> &Closure {
        self.closures[id.0].as_ref().expect("live closure id")
    }

    pub(crate) fn element(&self, id: ElemId) -> &JsElement {
        self.elements[id.0].as_ref().expect("live element id")
    }

    pub(crate) fn env_define(
        &mut self,
        env: EnvId,
        name: String,
        value: Value,
        mutable: bool,
    ) -> Result<(), ScriptError> {
        let already = self.envs[env.0]
            .as_ref()
            .expect("live env")
            .bindings
            .contains_key(&name);
        if !already {
            self.charge_bytes(name.len().saturating_add(ENTRY_OVERHEAD_BYTES))?;
        }
        self.envs[env.0]
            .as_mut()
            .expect("live env")
            .bindings
            .insert(name, Binding { value, mutable });
        Ok(())
    }

    pub(crate) fn env_find_function_scope(&self, mut env: EnvId) -> EnvId {
        loop {
            let cur = self.envs[env.0].as_ref().expect("live env");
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
            let cur = self.envs[env.0].as_ref().expect("live env");
            if let Some(binding) = cur.bindings.get(name) {
                return Some(binding.value.clone());
            }
            env = cur.parent?;
        }
    }

    pub(crate) fn env_assign(
        &mut self,
        mut env: EnvId,
        name: &str,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        loop {
            let cur = self.envs[env.0].as_mut().expect("live env");
            if let Some(binding) = cur.bindings.get_mut(name) {
                if !binding.mutable {
                    return Err(ScriptError::Runtime {
                        message: format!("cannot assign to `const` variable `{name}`"),
                        span,
                    });
                }
                binding.value = value;
                return Ok(());
            }
            match cur.parent {
                Some(parent) => env = parent,
                None => {
                    return Err(ScriptError::Runtime {
                        message: format!("undeclared variable `{name}`"),
                        span,
                    });
                }
            }
        }
    }

    /// Reclaim unreachable heap slots between top-level invocations and recompute exact live bytes.
    pub(crate) fn collect_garbage(&mut self, root_envs: &[EnvId], root_values: &[Value]) {
        let mut mark_obj = vec![false; self.objects.len()];
        let mut mark_arr = vec![false; self.arrays.len()];
        let mut mark_env = vec![false; self.envs.len()];
        let mut mark_clo = vec![false; self.closures.len()];
        let mut mark_elm = vec![false; self.elements.len()];

        enum Work {
            Obj(ObjId),
            Arr(ArrId),
            Env(EnvId),
            Clo(ClosureId),
            Elm(ElemId),
        }

        let mut stack: Vec<Work> = Vec::new();
        for &env in root_envs {
            stack.push(Work::Env(env));
        }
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
                Work::Obj(ObjId(i)) => {
                    if mark_obj[i] {
                        continue;
                    }
                    mark_obj[i] = true;
                    if let Some(obj) = &self.objects[i] {
                        for (_, v) in obj.iter() {
                            push_val(v, &mut stack);
                        }
                    }
                }
                Work::Arr(ArrId(i)) => {
                    if mark_arr[i] {
                        continue;
                    }
                    mark_arr[i] = true;
                    if let Some(arr) = &self.arrays[i] {
                        for v in arr {
                            push_val(v, &mut stack);
                        }
                    }
                }
                Work::Env(EnvId(i)) => {
                    if mark_env[i] {
                        continue;
                    }
                    mark_env[i] = true;
                    if let Some(env) = &self.envs[i] {
                        if let Some(parent) = env.parent {
                            stack.push(Work::Env(parent));
                        }
                        for b in env.bindings.values() {
                            push_val(&b.value, &mut stack);
                        }
                    }
                }
                Work::Clo(ClosureId(i)) => {
                    if mark_clo[i] {
                        continue;
                    }
                    mark_clo[i] = true;
                    if let Some(clo) = &self.closures[i] {
                        stack.push(Work::Env(clo.env));
                        if let Some(this_val) = &clo.captured_this {
                            push_val(this_val, &mut stack);
                        }
                    }
                }
                Work::Elm(ElemId(i)) => {
                    if mark_elm[i] {
                        continue;
                    }
                    mark_elm[i] = true;
                    if let Some(elm) = &self.elements[i] {
                        stack.push(Work::Obj(elm.props));
                        for child in &elm.children {
                            push_val(child, &mut stack);
                        }
                    }
                }
            }
        }

        let mut live_bytes = 0usize;
        let count_val_str = |v: &Value| match v {
            Value::String(s) => s.len().saturating_add(STRING_OVERHEAD_BYTES),
            Value::Regex(re) => re.estimated_bytes(),
            _ => 0,
        };

        for (i, slot) in self.objects.iter_mut().enumerate() {
            if !mark_obj[i] {
                if slot.take().is_some() {
                    self.free_objects.push(i);
                }
            } else if let Some(obj) = slot {
                live_bytes = live_bytes.saturating_add(OBJECT_BASE_BYTES);
                for (k, v) in obj.iter() {
                    live_bytes = live_bytes
                        .saturating_add(ENTRY_OVERHEAD_BYTES)
                        .saturating_add(k.len())
                        .saturating_add(count_val_str(v));
                }
            }
        }
        for (i, slot) in self.arrays.iter_mut().enumerate() {
            if !mark_arr[i] {
                if slot.take().is_some() {
                    self.free_arrays.push(i);
                }
            } else if let Some(arr) = slot {
                live_bytes = live_bytes
                    .saturating_add(ARRAY_BASE_BYTES)
                    .saturating_add(arr.len().saturating_mul(VALUE_SLOT_BYTES));
                for v in arr {
                    live_bytes = live_bytes.saturating_add(count_val_str(v));
                }
            }
        }
        for (i, slot) in self.envs.iter_mut().enumerate() {
            if !mark_env[i] {
                if slot.take().is_some() {
                    self.free_envs.push(i);
                }
            } else if let Some(env) = slot {
                live_bytes = live_bytes.saturating_add(ENV_BASE_BYTES);
                for (k, b) in &env.bindings {
                    live_bytes = live_bytes
                        .saturating_add(ENTRY_OVERHEAD_BYTES)
                        .saturating_add(k.len())
                        .saturating_add(count_val_str(&b.value));
                }
            }
        }
        for (i, slot) in self.closures.iter_mut().enumerate() {
            if !mark_clo[i] {
                if slot.take().is_some() {
                    self.free_closures.push(i);
                }
            } else if slot.is_some() {
                live_bytes = live_bytes.saturating_add(CLOSURE_BYTES);
            }
        }
        for (i, slot) in self.elements.iter_mut().enumerate() {
            if !mark_elm[i] {
                if slot.take().is_some() {
                    self.free_elements.push(i);
                }
            } else if let Some(elm) = slot {
                live_bytes = live_bytes
                    .saturating_add(ELEMENT_BASE_BYTES)
                    .saturating_add(elm.children.len().saturating_mul(VALUE_SLOT_BYTES));
                for c in &elm.children {
                    live_bytes = live_bytes.saturating_add(count_val_str(c));
                }
            }
        }
        self.heap_bytes = live_bytes;
    }
}
