//! Fuel-metered, cancellation-polled ES JavaScript tree-walking evaluator.
mod builtins;
mod json;
mod ui;

use crate::{
    ast::{
        ArrayElem, AssignOp, AssignTarget, BinOp, CallArg, ChainStep, ExportDecl, ExportDefault,
        Expr, FnBody, FnDecl, ForEachLeft, ForInit, LogicalOp, MemberProp, ModuleItem, ObjProp,
        Pattern, Program, PropKey, Stmt, SwitchStmt, TemplatePart, UnaryOp, UpdateOp,
        VarDeclarator, VarKind, collect_pat_names,
    },
    error::{CallbackId, ScriptError, SourceSpan},
    heap::{Heap, VALUE_SLOT_BYTES},
    limits::Limits,
    types::{HostBridge, PanelOutput, ViewerOutput},
    validate::{is_forbidden_global, is_forbidden_property},
    value::{
        ArrId, ArrayOp, BuiltinNamespace, Closure, ClosureId, EnvId, JsObject, MathOp, NativeFn,
        NumberOp, ObjectOp, RegexOp, StringOp, UiKind, Value, format_js_number, to_int32,
        to_uint32,
    },
};
use std::{borrow::Cow, collections::BTreeMap, sync::Arc, time::Instant};

enum Flow {
    Normal(Value),
    Return(Value),
    Break(Option<String>),
    Continue(Option<String>),
}

enum LoopFlow {
    Continue,
    Break,
    Return(Flow),
}

#[inline]
fn classify_loop_flow(flow: Flow, label: Option<&str>) -> LoopFlow {
    match flow {
        Flow::Normal(_) | Flow::Continue(None) => LoopFlow::Continue,
        Flow::Continue(Some(ref l)) if label == Some(l.as_str()) => LoopFlow::Continue,
        Flow::Break(None) => LoopFlow::Break,
        Flow::Break(Some(ref l)) if label == Some(l.as_str()) => LoopFlow::Break,
        other => LoopFlow::Return(other),
    }
}

#[derive(Clone, Copy)]
enum PatternMode {
    Define(VarKind),
    Assign,
}

#[derive(Clone, Copy)]
struct Frame<'a> {
    env: EnvId,
    this: &'a Value,
}

impl<'a> Frame<'a> {
    #[inline]
    const fn new(env: EnvId, this: &'a Value) -> Self {
        Self { env, this }
    }

    #[inline]
    const fn with_env(self, env: EnvId) -> Self {
        Self {
            env,
            this: self.this,
        }
    }
}

enum CallArgsBuf {
    Stack([Value; 4], usize),
    Heap(Vec<Value>),
}

impl CallArgsBuf {
    #[inline]
    fn as_slice(&self) -> &[Value] {
        match self {
            Self::Stack(arr, len) => &arr[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

fn format_primitive_str(val: &Value) -> Option<String> {
    Some(match val {
        Value::Undefined => "undefined".into(),
        Value::Null => "null".into(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(n) => format_js_number(*n),
        Value::String(s) => s.to_string(),
        _ => return None,
    })
}

pub(crate) struct Vm {
    pub(super) heap: Heap,
    pub(super) limits: Limits,
    global_env: EnvId,
    module_env: EnvId,
    exports: BTreeMap<String, Value>,
    pub(super) callbacks: BTreeMap<CallbackId, ClosureId>,
    pub(super) next_callback_id: u64,
    pub(super) steps: u64,
    call_depth: usize,
    commands: usize,
    pub(super) started: Instant,
    closed: bool,
    pending_throw: Option<Value>,
}

impl Vm {
    pub(crate) fn instantiate(
        program: &Program,
        limits: Limits,
        host: &mut dyn HostBridge,
    ) -> Result<Self, ScriptError> {
        let mut heap = Heap::new(limits);
        let global_env = heap.alloc_env(None, true)?;
        let module_env = heap.alloc_env(Some(global_env), true)?;
        heap.mark_env_escaped(module_env);
        let mut vm = Self {
            heap,
            limits,
            global_env,
            module_env,
            exports: BTreeMap::new(),
            callbacks: BTreeMap::new(),
            next_callback_id: 1,
            steps: 0,
            call_depth: 0,
            commands: 0,
            started: Instant::now(),
            closed: false,
            pending_throw: None,
        };
        vm.install_globals()?;
        vm.reset_invocation_budget(host)?;
        vm.eval_module(program, host)?;
        vm.gc();
        Ok(vm)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.pending_throw = None;
        self.callbacks.clear();
        self.exports.clear();
        self.heap.clear();
    }

    pub(crate) fn has_export(&self, name: &str) -> bool {
        !self.closed && self.exports.contains_key(name)
    }

    pub(crate) fn invoke_activate(&mut self, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.invoke_simple("activate", host)
    }

    pub(crate) fn invoke_run(&mut self, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.invoke_simple("run", host)
    }

    fn invoke_simple(&mut self, name: &str, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.ensure_open()?;
        self.reset_invocation_budget(host)?;
        let entry = self.require_export(name)?;
        let ctx = self.build_host_context(false)?;
        let res = self.call_value(entry, Value::Undefined, &[ctx], None, host);
        self.gc();
        res.map(|_| ())
    }

    pub(crate) fn invoke_panel(
        &mut self,
        host: &mut dyn HostBridge,
    ) -> Result<PanelOutput, ScriptError> {
        self.ensure_open()?;
        self.reset_invocation_budget(host)?;
        let entry = self.require_export("panel")?;
        let ui_id = self.build_ui_object(true)?;
        let ctx = self.build_host_context(false)?;
        self.invoke_extract(
            entry,
            &[Value::Object(ui_id), ctx],
            host,
            |vm, val, host| vm.extract_panel_output(val, host),
        )
    }

    pub(crate) fn invoke_callback(
        &mut self,
        id: CallbackId,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.ensure_open()?;
        let &closure_id = self
            .callbacks
            .get(&id)
            .ok_or(ScriptError::UnknownCallback { id })?;
        self.reset_invocation_budget(host)?;
        let res = self.call_closure(closure_id, Value::Undefined, &[], None, host);
        self.gc();
        res.map(|_| ())
    }

    pub(crate) fn invoke_viewer(
        &mut self,
        host: &mut dyn HostBridge,
    ) -> Result<ViewerOutput, ScriptError> {
        self.ensure_open()?;
        self.reset_invocation_budget(host)?;
        let entry = self.require_export("open")?;
        let view = self.build_host_context(true)?;
        self.invoke_extract(entry, &[view], host, |vm, val, host| {
            vm.extract_viewer_output(val, host)
        })
    }

    pub(crate) fn invoke_browse(
        &mut self,
        request: &serde_json::Value,
        host: &mut dyn HostBridge,
    ) -> Result<serde_json::Value, ScriptError> {
        self.ensure_open()?;
        self.reset_invocation_budget(host)?;
        let entry = self.require_export("browse")?;
        let input = self.json_to_value(request, 0, None, host)?;
        self.invoke_extract(entry, &[input], host, |vm, val, host| {
            vm.value_to_json(val, None, host)
        })
    }

    fn invoke_extract<T>(
        &mut self,
        entry: Value,
        args: &[Value],
        host: &mut dyn HostBridge,
        extract: impl FnOnce(&mut Self, &Value, &mut dyn HostBridge) -> Result<T, ScriptError>,
    ) -> Result<T, ScriptError> {
        self.callbacks.clear();
        let res = self
            .call_value(entry, Value::Undefined, args, None, host)
            .and_then(|val| extract(self, &val, host));
        if res.is_err() {
            self.callbacks.clear();
        }
        self.gc();
        res
    }

    fn ensure_open(&self) -> Result<(), ScriptError> {
        if self.closed {
            Err(ScriptError::Closed)
        } else {
            Ok(())
        }
    }

    fn require_export(&self, name: &str) -> Result<Value, ScriptError> {
        self.exports
            .get(name)
            .cloned()
            .ok_or_else(|| ScriptError::MissingExport {
                name: name.to_owned(),
            })
    }

    fn reset_invocation_budget(&mut self, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.steps = 0;
        self.call_depth = 0;
        self.commands = 0;
        self.pending_throw = None;
        self.started = Instant::now();
        self.check_budget(host)
    }

    pub(super) fn check_budget(&self, host: &dyn HostBridge) -> Result<(), ScriptError> {
        if self.started.elapsed() >= self.limits.timeout {
            return Err(ScriptError::Timeout {
                limit: self.limits.timeout,
            });
        }
        host.check_cancelled()
            .map_err(|e| ScriptError::from_host(e, self.limits.timeout))
    }

    #[inline]
    pub(super) fn step_parts(
        steps: &mut u64,
        limits: &Limits,
        started: Instant,
        host: &dyn HostBridge,
    ) -> Result<(), ScriptError> {
        *steps = steps.saturating_add(1);
        if *steps > limits.max_steps {
            return Err(ScriptError::StepLimitExceeded {
                limit: limits.max_steps,
            });
        }
        if (*steps & 0xFF) == 0 {
            if started.elapsed() >= limits.timeout {
                return Err(ScriptError::Timeout {
                    limit: limits.timeout,
                });
            }
            host.check_cancelled()
                .map_err(|e| ScriptError::from_host(e, limits.timeout))?;
        }
        Ok(())
    }

    #[inline]
    pub(super) fn step(&mut self, host: &dyn HostBridge) -> Result<(), ScriptError> {
        Self::step_parts(&mut self.steps, &self.limits, self.started, host)
    }

    pub(super) fn charge_command(&mut self) -> Result<(), ScriptError> {
        if self.commands >= self.limits.max_commands {
            return Err(ScriptError::CommandLimitExceeded {
                limit: self.limits.max_commands,
            });
        }
        self.commands += 1;
        Ok(())
    }

    fn gc(&mut self) {
        if self.closed {
            return;
        }
        let mut root_values = Vec::with_capacity(self.exports.len() + self.callbacks.len());
        root_values.extend(self.exports.values().cloned());
        root_values.extend(self.callbacks.values().copied().map(Value::Closure));
        self.heap
            .collect_garbage(&[self.global_env, self.module_env], &root_values);
    }

    fn install_globals(&mut self) -> Result<(), ScriptError> {
        use NativeFn::*;
        for (name, val) in [
            ("undefined", Value::Undefined),
            ("NaN", Value::Number(f64::NAN)),
            ("Infinity", Value::Number(f64::INFINITY)),
            ("createElement", Value::Native(CreateElement)),
            ("Fragment", Value::Native(UiComponent(UiKind::Fragment))),
            ("Array", Value::Native(ArrayCtor)),
            ("Object", Value::Native(ObjectCtor)),
            ("String", Value::Native(StringCtor)),
            ("Number", Value::Native(NumberCtor)),
            ("Boolean", Value::Native(BooleanCtor)),
            ("Error", Value::Native(ErrorCtor("Error"))),
            ("TypeError", Value::Native(ErrorCtor("TypeError"))),
            ("RangeError", Value::Native(ErrorCtor("RangeError"))),
            ("SyntaxError", Value::Native(ErrorCtor("SyntaxError"))),
            ("RegExp", Value::Native(RegExpCtor)),
            ("parseInt", Value::Native(ParseInt)),
            ("parseFloat", Value::Native(ParseFloat)),
            ("isNaN", Value::Native(IsNaN)),
            ("isFinite", Value::Native(IsFinite)),
            ("encodeURIComponent", Value::Native(EncodeUriComponent)),
            ("decodeURIComponent", Value::Native(DecodeUriComponent)),
            ("Math", Value::Namespace(BuiltinNamespace::Math)),
            ("JSON", Value::Namespace(BuiltinNamespace::Json)),
        ] {
            self.heap
                .env_define(self.global_env, Arc::from(name), val, false)?;
        }
        Ok(())
    }

    fn define_fn_closure(&mut self, func: &Arc<FnDecl>, env: EnvId) -> Result<(), ScriptError> {
        if let Some(name) = &func.name {
            let cid = self.heap.alloc_closure(Closure {
                decl: func.clone(),
                env,
                captured_this: None,
            })?;
            self.heap
                .env_define(env, name.clone(), Value::Closure(cid), true)?;
        }
        Ok(())
    }

    fn hoist_vars(&mut self, names: &[Arc<str>], env: EnvId) -> Result<(), ScriptError> {
        for name in names {
            if !self.heap.env_contains_own_arc(env, name) {
                self.heap
                    .env_define(env, name.clone(), Value::Undefined, true)?;
            }
        }
        Ok(())
    }

    fn eval_module(
        &mut self,
        program: &Program,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.hoist_vars(&program.hoisted_vars, self.module_env)?;
        for item in &program.body {
            match item {
                ModuleItem::Stmt(stmt) => {
                    if let Stmt::Fn(func) = stmt.as_ref() {
                        self.define_fn_closure(func, self.module_env)?;
                    }
                }
                ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                    self.define_fn_closure(func, self.module_env)?
                }
                _ => {}
            }
        }

        let mut pending_named_exports = Vec::new();
        let mod_frame = Frame::new(self.module_env, &Value::Undefined);
        for item in &program.body {
            self.step(host)?;
            match item {
                ModuleItem::Stmt(stmt) => {
                    if !matches!(self.eval_stmt(stmt, mod_frame, host)?, Flow::Normal(_)) {
                        return Err(ScriptError::runtime(
                            "illegal control flow at top level",
                            None,
                        ));
                    }
                }
                ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                    if let Some(name) = &func.name
                        && let Some(val) = self.heap.env_get_arc(self.module_env, name)
                    {
                        self.exports.insert(name.to_string(), val);
                    }
                }
                ModuleItem::ExportDecl(ExportDecl::Var(kind, decls)) => {
                    self.eval_var_decls(*kind, decls, mod_frame, host)?;
                    let mut names = Vec::new();
                    for decl in decls {
                        collect_pat_names(&decl.pattern, &mut names);
                    }
                    for name in names {
                        if let Some(val) = self.heap.env_get_arc(self.module_env, &name) {
                            self.exports.insert(name.to_string(), val);
                        }
                    }
                }
                ModuleItem::ExportDefault(ExportDefault::Fn(func)) => {
                    let cid = self.heap.alloc_closure(Closure {
                        decl: func.clone(),
                        env: self.module_env,
                        captured_this: None,
                    })?;
                    let val = Value::Closure(cid);
                    if let Some(name) = &func.name {
                        self.heap
                            .env_define(self.module_env, name.clone(), val.clone(), true)?;
                    }
                    self.exports.insert("default".into(), val);
                }
                ModuleItem::ExportDefault(ExportDefault::Expr(expr, _)) => {
                    let val = self.eval_expr(expr, mod_frame, host)?;
                    self.exports.insert("default".into(), val);
                }
                ModuleItem::ExportNamed(specs) => {
                    pending_named_exports.extend(specs.iter().cloned())
                }
            }
        }
        for spec in pending_named_exports {
            let val = self
                .heap
                .env_get_arc(self.module_env, &spec.local)
                .ok_or_else(|| {
                    ScriptError::runtime(
                        format!("exported binding `{}` is not defined", spec.local),
                        Some(spec.span),
                    )
                })?;
            self.exports.insert(spec.exported.to_string(), val);
        }
        Ok(())
    }

    fn eval_lexical_stmts(
        &mut self,
        stmts: &[Stmt],
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        if !stmts_need_lexical_env(stmts) {
            return self.eval_stmts(stmts, frame, host);
        }
        let block_env = self.heap.alloc_env(Some(frame.env), false)?;
        let res = self.eval_stmts(stmts, frame.with_env(block_env), host);
        self.heap.release_env_if_unescaped(block_env);
        res
    }

    fn eval_stmts(
        &mut self,
        stmts: &[Stmt],
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        if stmts.is_empty() {
            return Ok(Flow::Normal(Value::Undefined));
        }
        for stmt in stmts {
            if let Stmt::Fn(func) = stmt {
                self.define_fn_closure(func, frame.env)?;
            }
        }
        let mut last = Value::Undefined;
        for stmt in stmts {
            match self.eval_stmt(stmt, frame, host)? {
                Flow::Normal(v) => last = v,
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal(last))
    }

    fn eval_stmt(
        &mut self,
        stmt: &Stmt,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        self.step(host)?;
        match stmt {
            Stmt::Empty | Stmt::Fn(_) => Ok(Flow::Normal(Value::Undefined)),
            Stmt::Block(stmts) => self.eval_lexical_stmts(stmts, frame, host),
            Stmt::Var(kind, decls) => {
                self.eval_var_decls(*kind, decls, frame, host)?;
                Ok(Flow::Normal(Value::Undefined))
            }
            Stmt::Expr(expr) => Ok(Flow::Normal(self.eval_expr(expr, frame, host)?)),
            Stmt::If(if_stmt) => {
                if self.eval_expr(&if_stmt.cond, frame, host)?.is_truthy() {
                    self.eval_stmt(&if_stmt.then_branch, frame, host)
                } else if let Some(else_stmt) = &if_stmt.else_branch {
                    self.eval_stmt(else_stmt, frame, host)
                } else {
                    Ok(Flow::Normal(Value::Undefined))
                }
            }
            Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For(_)
            | Stmt::ForOf(_)
            | Stmt::ForIn(_) => self.eval_loop_stmt(stmt, None, frame, host),
            Stmt::Switch(sw) => self.eval_switch(sw, frame, host),
            Stmt::Break(label) => Ok(Flow::Break(label.clone())),
            Stmt::Continue(label) => Ok(Flow::Continue(label.clone())),
            Stmt::Return(expr) => Ok(Flow::Return(match expr {
                Some(e) => self.eval_expr(e, frame, host)?,
                None => Value::Undefined,
            })),
            Stmt::Throw(expr) => {
                let val = self.eval_expr(expr, frame, host)?;
                let message = self.value_to_string(&val, host)?;
                self.pending_throw = Some(val);
                Err(ScriptError::Thrown { message })
            }
            Stmt::Try(tr) => {
                let mut outcome = self.eval_lexical_stmts(&tr.block, frame, host);
                if let Err(err) = outcome {
                    if !err.is_catchable() {
                        self.pending_throw = None;
                        return Err(err);
                    }
                    outcome = if let Some(cblock) = &tr.catch_block {
                        let thrown_val = self.pending_throw.take();
                        if let Some(pat) = &tr.catch_param {
                            let err_val = match thrown_val {
                                Some(v) => v,
                                None => self.error_to_js_value(&err)?,
                            };
                            let catch_env = self.heap.alloc_env(Some(frame.env), false)?;
                            let cframe = frame.with_env(catch_env);
                            let res = self
                                .apply_pattern(
                                    pat,
                                    err_val,
                                    PatternMode::Define(VarKind::Let),
                                    cframe,
                                    host,
                                )
                                .and_then(|()| self.eval_stmts(cblock, cframe, host));
                            self.heap.release_env_if_unescaped(catch_env);
                            res
                        } else {
                            self.eval_lexical_stmts(cblock, frame, host)
                        }
                    } else {
                        Err(err)
                    };
                }
                if let Err(ref err) = outcome
                    && !err.is_catchable()
                {
                    self.pending_throw = None;
                    return outcome;
                }
                if let Some(fblock) = &tr.finally_block {
                    let saved_throw = self.pending_throw.take();
                    match self.eval_lexical_stmts(fblock, frame, host) {
                        Ok(Flow::Normal(_)) => self.pending_throw = saved_throw,
                        Err(err) if !err.is_catchable() => {
                            self.pending_throw = None;
                            return Err(err);
                        }
                        other => return other,
                    }
                }
                outcome
            }
            Stmt::Labeled { label, body } => match body.as_ref() {
                Stmt::While { .. }
                | Stmt::DoWhile { .. }
                | Stmt::For(_)
                | Stmt::ForOf(_)
                | Stmt::ForIn(_) => self.eval_loop_stmt(body, Some(label), frame, host),
                other => match self.eval_stmt(other, frame, host)? {
                    Flow::Break(Some(ref l)) if l == label => Ok(Flow::Normal(Value::Undefined)),
                    flow => Ok(flow),
                },
            },
        }
    }

    fn eval_loop_stmt(
        &mut self,
        stmt: &Stmt,
        label: Option<&str>,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        match stmt {
            Stmt::While { cond, body } => {
                loop {
                    self.step(host)?;
                    if !self.eval_expr(cond, frame, host)?.is_truthy() {
                        break;
                    }
                    match classify_loop_flow(self.eval_stmt(body, frame, host)?, label) {
                        LoopFlow::Continue => {}
                        LoopFlow::Break => break,
                        LoopFlow::Return(other) => return Ok(other),
                    }
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            Stmt::DoWhile { body, cond } => {
                loop {
                    self.step(host)?;
                    match classify_loop_flow(self.eval_stmt(body, frame, host)?, label) {
                        LoopFlow::Continue => {}
                        LoopFlow::Break => break,
                        LoopFlow::Return(other) => return Ok(other),
                    }
                    if !self.eval_expr(cond, frame, host)?.is_truthy() {
                        break;
                    }
                }
                Ok(Flow::Normal(Value::Undefined))
            }
            Stmt::For(f) => self.eval_for(f, label, frame, host),
            Stmt::ForOf(fe) => {
                let iterable = self.eval_expr(&fe.right, frame, host)?;
                let need_env =
                    matches!(fe.left, ForEachLeft::Var(VarKind::Let | VarKind::Const, _))
                        || stmt_needs_lexical_env(&fe.body);
                if let Value::Array(aid) = iterable {
                    let mut idx = 0usize;
                    while idx < self.heap.arr(aid).len() {
                        let item = self.heap.arr(aid)[idx].clone();
                        idx += 1;
                        if let Some(flow) = self.run_for_each_body(
                            &fe.left, item, &fe.body, need_env, label, frame, host,
                        )? {
                            return Ok(flow);
                        }
                    }
                    return Ok(Flow::Normal(Value::Undefined));
                }
                let items = self.value_to_iterable(&iterable, Some(fe.span), host)?;
                self.eval_for_each_items(&fe.left, items, &fe.body, need_env, label, frame, host)
            }
            Stmt::ForIn(fe) => {
                let target = self.eval_expr(&fe.right, frame, host)?;
                if target.is_nullish() {
                    return Ok(Flow::Normal(Value::Undefined));
                }
                let entries = self.own_entries(Some(&target), Some(fe.span))?;
                let mut items = Vec::with_capacity(entries.len());
                for (k, _) in entries {
                    self.step(host)?;
                    items.push(Value::String(self.heap.alloc_arc_str(&k)?));
                }
                let need_env =
                    matches!(fe.left, ForEachLeft::Var(VarKind::Let | VarKind::Const, _))
                        || stmt_needs_lexical_env(&fe.body);
                self.eval_for_each_items(&fe.left, items, &fe.body, need_env, label, frame, host)
            }
            _ => unreachable!(),
        }
    }

    fn eval_switch(
        &mut self,
        sw: &SwitchStmt,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let disc = self.eval_expr(&sw.discriminant, frame, host)?;
        let need_env = sw.cases.iter().any(|c| stmts_need_lexical_env(&c.body));
        let switch_env = if need_env {
            self.heap.alloc_env(Some(frame.env), false)?
        } else {
            frame.env
        };
        let sframe = frame.with_env(switch_env);
        let res = (|| {
            let (mut matched, mut default_idx) = (None, None);
            for (i, case) in sw.cases.iter().enumerate() {
                if let Some(test) = &case.test {
                    if disc.strict_eq(&self.eval_expr(test, sframe, host)?) {
                        matched = Some(i);
                        break;
                    }
                } else if default_idx.is_none() {
                    default_idx = Some(i);
                }
            }
            if let Some(start) = matched.or(default_idx) {
                for case in &sw.cases[start..] {
                    match self.eval_stmts(&case.body, sframe, host)? {
                        Flow::Normal(_) => {}
                        Flow::Break(None) => break,
                        other => return Ok(other),
                    }
                }
            }
            Ok(Flow::Normal(Value::Undefined))
        })();
        if need_env {
            self.heap.release_env_if_unescaped(switch_env);
        }
        res
    }

    fn eval_for(
        &mut self,
        f: &crate::ast::ForStmt,
        label: Option<&str>,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let need_loop_env = matches!(f.init, Some(ForInit::Var(VarKind::Let | VarKind::Const, _)))
            || matches!(
                f.body.as_ref(),
                Stmt::Var(VarKind::Let | VarKind::Const, _) | Stmt::Fn(_)
            );
        let mut cur = if need_loop_env {
            frame.with_env(self.heap.alloc_env(Some(frame.env), false)?)
        } else {
            frame
        };
        let res = (|| {
            let (mut per_iter_names, mut per_iter_mutable) = (Vec::new(), true);
            match &f.init {
                Some(ForInit::Var(kind, decls)) => {
                    self.eval_var_decls(*kind, decls, cur, host)?;
                    if matches!(kind, VarKind::Let | VarKind::Const) {
                        per_iter_mutable = *kind == VarKind::Let;
                        for d in decls {
                            collect_pat_names(&d.pattern, &mut per_iter_names);
                        }
                    }
                }
                Some(ForInit::Expr(e)) => {
                    self.eval_expr(e, cur, host)?;
                }
                None => {}
            }
            loop {
                self.step(host)?;
                if let Some(c) = &f.cond
                    && !self.eval_expr(c, cur, host)?.is_truthy()
                {
                    break;
                }
                match classify_loop_flow(self.eval_stmt(&f.body, cur, host)?, label) {
                    LoopFlow::Continue => {}
                    LoopFlow::Break => break,
                    LoopFlow::Return(other) => return Ok(other),
                }
                if !per_iter_names.is_empty() && self.heap.env_is_escaped(cur.env) {
                    let next_env = self.heap.alloc_env(Some(frame.env), false)?;
                    for name in &per_iter_names {
                        let val = self
                            .heap
                            .env_get_arc(cur.env, name)
                            .unwrap_or(Value::Undefined);
                        if let Err(err) =
                            self.heap
                                .env_define(next_env, name.clone(), val, per_iter_mutable)
                        {
                            self.heap.release_env_if_unescaped(next_env);
                            return Err(err);
                        }
                    }
                    self.heap.release_env_if_unescaped(cur.env);
                    cur = frame.with_env(next_env);
                }
                if let Some(u) = &f.update {
                    self.eval_expr(u, cur, host)?;
                }
            }
            Ok(Flow::Normal(Value::Undefined))
        })();
        if need_loop_env {
            self.heap.release_env_if_unescaped(cur.env);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_for_each_items(
        &mut self,
        left: &ForEachLeft,
        items: Vec<Value>,
        body: &Stmt,
        need_env: bool,
        label: Option<&str>,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        for item in items {
            if let Some(flow) =
                self.run_for_each_body(left, item, body, need_env, label, frame, host)?
            {
                return Ok(flow);
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_for_each_body(
        &mut self,
        left: &ForEachLeft,
        item: Value,
        body: &Stmt,
        need_env: bool,
        label: Option<&str>,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Option<Flow>, ScriptError> {
        self.step(host)?;
        let iter_frame = if need_env {
            frame.with_env(self.heap.alloc_env(Some(frame.env), false)?)
        } else {
            frame
        };
        let res = match left {
            ForEachLeft::Var(k, pat) => {
                self.apply_pattern(pat, item, PatternMode::Define(*k), iter_frame, host)
            }
            ForEachLeft::Target(pat) => {
                self.apply_pattern(pat, item, PatternMode::Assign, frame, host)
            }
        }
        .and_then(|()| self.eval_stmt(body, iter_frame, host));
        if need_env {
            self.heap.release_env_if_unescaped(iter_frame.env);
        }
        Ok(match classify_loop_flow(res?, label) {
            LoopFlow::Continue => None,
            LoopFlow::Break => Some(Flow::Normal(Value::Undefined)),
            LoopFlow::Return(other) => Some(other),
        })
    }

    fn eval_var_decls(
        &mut self,
        kind: VarKind,
        decls: &[VarDeclarator],
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        for decl in decls {
            let val = match &decl.init {
                Some(expr) => self.eval_expr(expr, frame, host)?,
                None => Value::Undefined,
            };
            self.apply_pattern(&decl.pattern, val, PatternMode::Define(kind), frame, host)?;
        }
        Ok(())
    }

    fn bind_ident(
        &mut self,
        name: &Arc<str>,
        span: SourceSpan,
        value: Value,
        mode: PatternMode,
        env: EnvId,
    ) -> Result<(), ScriptError> {
        if is_forbidden_global(name) {
            return Err(ScriptError::forbidden_global(name.as_ref(), Some(span)));
        }
        check_forbidden_prop(name, Some(span))?;
        match mode {
            PatternMode::Define(kind) => {
                let target_env = if kind == VarKind::Var {
                    self.heap.env_find_function_scope(env)
                } else {
                    env
                };
                self.heap
                    .env_define(target_env, name.clone(), value, kind != VarKind::Const)
            }
            PatternMode::Assign => self.heap.env_assign_arc(env, name, value, Some(span)),
        }
    }

    fn apply_pattern(
        &mut self,
        pattern: &Pattern,
        value: Value,
        mode: PatternMode,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        match pattern {
            Pattern::Ident(name, span) => self.bind_ident(name, *span, value, mode, frame.env),
            Pattern::Array {
                elements,
                rest,
                span,
            } => {
                let items = self.value_to_iterable(&value, Some(*span), host)?;
                for (idx, elem_opt) in elements.iter().enumerate() {
                    let Some(elem) = elem_opt else { continue };
                    let mut v = items.get(idx).cloned().unwrap_or(Value::Undefined);
                    if matches!(v, Value::Undefined)
                        && let Some(def) = &elem.default
                    {
                        v = self.eval_expr(def, frame, host)?;
                    }
                    self.apply_pattern(&elem.pattern, v, mode, frame, host)?;
                }
                if let Some(rest_pair) = rest {
                    let tail = items.get(elements.len()..).unwrap_or(&[]).to_vec();
                    let arr = Value::Array(self.heap.alloc_array(tail)?);
                    self.apply_pattern(&rest_pair.0, arr, mode, frame, host)?;
                }
                Ok(())
            }
            Pattern::Object { props, rest, span } => {
                if value.is_nullish() {
                    return Err(ScriptError::runtime(
                        "Cannot destructure property of null or undefined",
                        Some(*span),
                    ));
                }
                let mut used_keys =
                    Vec::with_capacity(if rest.is_some() { props.len() } else { 0 });
                for prop in props {
                    let key = self.eval_prop_key(&prop.key, frame, host)?;
                    if rest.is_some() {
                        used_keys.push(key.clone());
                    }
                    let mut v = self.get_property(&value, &key, Some(prop.span))?;
                    if matches!(v, Value::Undefined)
                        && let Some(def) = &prop.default
                    {
                        v = self.eval_expr(def, frame, host)?;
                    }
                    self.apply_pattern(&prop.value, v, mode, frame, host)?;
                }
                if let Some(rest_pair) = rest {
                    let (rest_name, rspan) = (&rest_pair.0, rest_pair.1);
                    let mut rest_obj = JsObject::new();
                    if let Value::Object(oid) = value {
                        for (k, v) in self.heap.obj(oid).iter_arc() {
                            Self::step_parts(&mut self.steps, &self.limits, self.started, host)?;
                            if !used_keys
                                .iter()
                                .any(|u| Arc::ptr_eq(u, k) || u.as_ref() == k.as_ref())
                            {
                                self.insert_obj_prop(
                                    &mut rest_obj,
                                    k.clone(),
                                    v.clone(),
                                    Some(rspan),
                                )?;
                            }
                        }
                    }
                    let rest_val = Value::Object(self.heap.alloc_object(rest_obj)?);
                    self.bind_ident(rest_name, rspan, rest_val, mode, frame.env)?;
                }
                Ok(())
            }
        }
    }

    fn value_to_iterable(
        &mut self,
        value: &Value,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Vec<Value>, ScriptError> {
        match value {
            Value::Array(aid) => Ok(self.heap.arr(*aid).to_vec()),
            Value::String(s) => {
                let (mut out, mut buf) = (Vec::with_capacity(s.len().min(64)), [0u8; 4]);
                for ch in s.chars() {
                    self.step(host)?;
                    self.check_collection_len(out.len().saturating_add(1))?;
                    out.push(Value::String(
                        self.heap.alloc_str(ch.encode_utf8(&mut buf))?,
                    ));
                }
                Ok(out)
            }
            _ => Err(ScriptError::runtime("value is not iterable", span)),
        }
    }

    fn eval_prop_key(
        &mut self,
        key: &PropKey,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Arc<str>, ScriptError> {
        let (k, span): (Arc<str>, SourceSpan) = match key {
            PropKey::Ident(s, sp) | PropKey::Str(s, sp) => (s.clone(), *sp),
            PropKey::Num(n, sp) => (Arc::from(format_js_number(*n)), *sp),
            PropKey::Computed(expr, sp) => {
                let v = self.eval_expr(expr, frame, host)?;
                (Arc::from(self.value_to_string(&v, host)?), *sp)
            }
        };
        check_forbidden_prop(&k, Some(span))?;
        Ok(k)
    }

    fn eval_member_prop<'a>(
        &mut self,
        prop: &'a MemberProp,
        frame: Frame<'_>,
        span: SourceSpan,
        host: &mut dyn HostBridge,
    ) -> Result<Cow<'a, str>, ScriptError> {
        let key = match prop {
            MemberProp::Ident(name, _) => Cow::Borrowed(name.as_ref()),
            MemberProp::Computed(expr) => {
                let v = self.eval_expr(expr, frame, host)?;
                Cow::Owned(self.value_to_string(&v, host)?)
            }
        };
        check_forbidden_prop(&key, Some(span))?;
        Ok(key)
    }

    fn eval_member_prop_arc(
        &mut self,
        prop: &MemberProp,
        frame: Frame<'_>,
        span: SourceSpan,
        host: &mut dyn HostBridge,
    ) -> Result<Arc<str>, ScriptError> {
        if let MemberProp::Ident(name, _) = prop {
            check_forbidden_prop(name, Some(span))?;
            return Ok(name.clone());
        }
        Ok(Arc::from(
            self.eval_member_prop(prop, frame, span, host)?.as_ref(),
        ))
    }

    pub(super) fn insert_obj_prop(
        &self,
        obj: &mut JsObject,
        key: Arc<str>,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        if !obj.contains_key_arc(&key) {
            self.check_collection_len(obj.len().saturating_add(1))?;
        }
        obj.set_arc(key, value, span)?;
        if obj.key_bytes() > self.limits.max_heap_bytes {
            return Err(ScriptError::HeapLimitExceeded {
                limit: self.limits.max_heap_bytes,
            });
        }
        Ok(())
    }

    fn delete_on_value(
        &mut self,
        obj_val: Value,
        key: &str,
        span: SourceSpan,
    ) -> Result<bool, ScriptError> {
        match obj_val {
            Value::Undefined | Value::Null => Err(ScriptError::runtime(
                format!("Cannot convert undefined or null to object when deleting `{key}`"),
                Some(span),
            )),
            Value::Object(oid) => self.heap.obj_mut(oid).delete(key, Some(span)),
            Value::Array(aid) => {
                if key == "length" {
                    return Ok(false);
                }
                if let Some(idx) = parse_array_index(key)
                    && idx < self.heap.arr(aid).len()
                {
                    self.heap.arr_mut(aid)[idx] = Value::Undefined;
                }
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    fn eval_optional_chain(
        &mut self,
        base: &Expr,
        steps: &[ChainStep],
        delete_tail: bool,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let (mut recv, mut cur) = if matches!(steps.first(), Some(ChainStep::Call { .. })) {
            self.eval_callee(base, frame, host)?
        } else {
            (Value::Undefined, self.eval_expr(base, frame, host)?)
        };
        let last_idx = steps.len().saturating_sub(1);
        for (i, step) in steps.iter().enumerate() {
            let (optional, sspan, null_msg) = match step {
                ChainStep::Member { optional, span, .. } => (
                    *optional,
                    *span,
                    "Cannot read properties of null or undefined",
                ),
                ChainStep::Call { optional, span, .. } => {
                    (*optional, *span, "value is not a function")
                }
            };
            if cur.is_nullish() {
                return if optional {
                    Ok(if delete_tail {
                        Value::Bool(true)
                    } else {
                        Value::Undefined
                    })
                } else {
                    Err(ScriptError::runtime(null_msg, Some(sspan)))
                };
            }
            match step {
                ChainStep::Member { property, .. } => {
                    let key = self.eval_member_prop(property, frame, sspan, host)?;
                    if delete_tail && i == last_idx {
                        return Ok(Value::Bool(self.delete_on_value(cur, &key, sspan)?));
                    }
                    recv = cur.clone();
                    cur = self.get_property_prop(&cur, &key, property, Some(sspan))?;
                }
                ChainStep::Call { args, .. } => {
                    let evaluated = self.eval_call_args(args, frame, sspan, host)?;
                    cur = self.call_value(cur, recv, evaluated.as_slice(), Some(sspan), host)?;
                    recv = Value::Undefined;
                }
            }
        }
        Ok(if delete_tail { Value::Bool(true) } else { cur })
    }

    fn eval_delete_expr(
        &mut self,
        target: &Expr,
        span: SourceSpan,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<bool, ScriptError> {
        match target {
            Expr::Member {
                object, property, ..
            } => {
                let obj_val = self.eval_expr(object, frame, host)?;
                let key = self.eval_member_prop(property, frame, span, host)?;
                self.delete_on_value(obj_val, &key, span)
            }
            Expr::OptionalChain { base, steps, .. } if !steps.is_empty() => Ok(matches!(
                self.eval_optional_chain(base, steps, true, frame, host)?,
                Value::Bool(true)
            )),
            Expr::Ident(_, _) => Ok(false),
            other => self.eval_expr(other, frame, host).map(|_| true),
        }
    }

    fn eval_expr(
        &mut self,
        expr: &Expr,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.step(host)?;
        match expr {
            Expr::Undefined(_) => Ok(Value::Undefined),
            Expr::Null(_) => Ok(Value::Null),
            Expr::Bool(b, _) => Ok(Value::Bool(*b)),
            Expr::Number(n, _) => Ok(Value::Number(*n)),
            Expr::String(s, _) => {
                if s.len() > self.limits.max_string_bytes {
                    return Err(ScriptError::StringLimitExceeded {
                        limit: self.limits.max_string_bytes,
                    });
                }
                Ok(Value::String(s.clone()))
            }
            Expr::Regex { regex, .. } => {
                self.heap.charge_regex(regex)?;
                Ok(Value::Regex(regex.clone()))
            }
            Expr::Template { parts, .. } => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        TemplatePart::Literal(s) => self.push_bounded(&mut out, s)?,
                        TemplatePart::Expr(e) => {
                            let v = self.eval_expr(e, frame, host)?;
                            let piece = self.value_to_string(&v, host)?;
                            self.push_bounded(&mut out, &piece)?;
                        }
                    }
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            Expr::Ident(name, span) => {
                debug_assert!(!is_forbidden_global(name) && !is_forbidden_property(name));
                self.heap.env_get_arc(frame.env, name).ok_or_else(|| {
                    ScriptError::runtime(
                        format!("ReferenceError: `{name}` is not defined"),
                        Some(*span),
                    )
                })
            }
            Expr::This(_) => Ok(frame.this.clone()),
            Expr::Array { elements, span } => {
                let mut items = Vec::with_capacity(elements.len());
                for elem in elements {
                    match elem {
                        ArrayElem::Hole => {
                            self.check_collection_len(items.len().saturating_add(1))?;
                            items.push(Value::Undefined);
                        }
                        ArrayElem::Expr(e) => {
                            let v = self.eval_expr(e, frame, host)?;
                            self.check_collection_len(items.len().saturating_add(1))?;
                            items.push(v);
                        }
                        ArrayElem::Spread(e) => {
                            let v = self.eval_expr(e, frame, host)?;
                            let spread = self.value_to_iterable(&v, Some(*span), host)?;
                            self.check_collection_len(items.len().saturating_add(spread.len()))?;
                            items.extend(spread);
                        }
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(items)?))
            }
            Expr::Object { props, .. } => {
                let mut obj = JsObject::with_capacity(props.len());
                for prop in props {
                    match prop {
                        ObjProp::KeyValue { key, value, span } => {
                            let k = self.eval_prop_key(key, frame, host)?;
                            let v = self.eval_expr(value, frame, host)?;
                            self.insert_obj_prop(&mut obj, k, v, Some(*span))?;
                        }
                        ObjProp::Spread(e, span) => {
                            if let Value::Object(src_id) = self.eval_expr(e, frame, host)? {
                                for (k, val) in self.heap.obj(src_id).iter_arc() {
                                    Self::step_parts(
                                        &mut self.steps,
                                        &self.limits,
                                        self.started,
                                        host,
                                    )?;
                                    self.insert_obj_prop(
                                        &mut obj,
                                        k.clone(),
                                        val.clone(),
                                        Some(*span),
                                    )?;
                                }
                            }
                        }
                    }
                }
                Ok(Value::Object(self.heap.alloc_object(obj)?))
            }
            Expr::Fn(decl) => {
                let cid = self.heap.alloc_closure(Closure {
                    decl: decl.clone(),
                    env: frame.env,
                    captured_this: decl.is_arrow.then(|| frame.this.clone()),
                })?;
                Ok(Value::Closure(cid))
            }
            Expr::Await { expr, .. } => self.eval_expr(expr, frame, host),
            Expr::Unary { op, expr, span } => {
                if *op == UnaryOp::Typeof
                    && let Expr::Ident(name, ispan) = expr.as_ref()
                {
                    if is_forbidden_global(name) {
                        return Err(ScriptError::forbidden_global(name.as_ref(), Some(*ispan)));
                    }
                    let ty = self
                        .heap
                        .env_get_arc(frame.env, name)
                        .map_or("undefined", |v| v.type_of());
                    return Ok(Value::String(self.heap.alloc_str(ty)?));
                }
                if *op == UnaryOp::Delete {
                    return Ok(Value::Bool(
                        self.eval_delete_expr(expr, *span, frame, host)?,
                    ));
                }
                let val = self.eval_expr(expr, frame, host)?;
                Ok(match op {
                    UnaryOp::Neg => Value::Number(-val.to_number()),
                    UnaryOp::Pos => Value::Number(val.to_number()),
                    UnaryOp::Not => Value::Bool(!val.is_truthy()),
                    UnaryOp::BitNot => Value::Number(f64::from(!to_int32(val.to_number()))),
                    UnaryOp::Typeof => Value::String(self.heap.alloc_str(val.type_of())?),
                    UnaryOp::Void => Value::Undefined,
                    UnaryOp::Delete => unreachable!(),
                })
            }
            Expr::Update {
                op,
                prefix,
                target,
                span,
            } => {
                let delta = if *op == UpdateOp::Inc { 1.0 } else { -1.0 };
                match target.as_ref() {
                    Expr::Ident(name, ispan) => {
                        Ok(Value::Number(self.heap.env_update_number_arc(
                            frame.env, name, delta, *prefix, *ispan, *span,
                        )?))
                    }
                    Expr::Member {
                        object, property, ..
                    } => {
                        let obj = self.eval_expr(object, frame, host)?;
                        let key = self.eval_member_prop_arc(property, frame, *span, host)?;
                        let old_n = self
                            .get_property_fast(&obj, &key, Some(&key), Some(*span))?
                            .to_number();
                        let new_n = old_n + delta;
                        self.set_property_arc(&obj, key, Value::Number(new_n), Some(*span))?;
                        Ok(Value::Number(if *prefix { new_n } else { old_n }))
                    }
                    _ => Err(ScriptError::runtime("invalid update target", Some(*span))),
                }
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => {
                let lv = self.eval_expr(left, frame, host)?;
                let rv = self.eval_expr(right, frame, host)?;
                self.eval_binary(*op, lv, rv, Some(*span), host)
            }
            Expr::Logical {
                op, left, right, ..
            } => {
                let lv = self.eval_expr(left, frame, host)?;
                let eval_right = match op {
                    LogicalOp::And => lv.is_truthy(),
                    LogicalOp::Or => !lv.is_truthy(),
                    LogicalOp::Nullish => lv.is_nullish(),
                };
                if eval_right {
                    self.eval_expr(right, frame, host)
                } else {
                    Ok(lv)
                }
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                if self.eval_expr(cond, frame, host)?.is_truthy() {
                    self.eval_expr(then_expr, frame, host)
                } else {
                    self.eval_expr(else_expr, frame, host)
                }
            }
            Expr::Assign {
                op,
                target,
                value,
                span,
            } => self.eval_assign(*op, target, value, *span, frame, host),
            Expr::Sequence { exprs, .. } => {
                let mut out = Value::Undefined;
                for e in exprs {
                    out = self.eval_expr(e, frame, host)?;
                }
                Ok(out)
            }
            Expr::Member {
                object,
                property,
                span,
            } => {
                let obj = self.eval_expr(object, frame, host)?;
                let key = self.eval_member_prop(property, frame, *span, host)?;
                self.get_property_prop(&obj, &key, property, Some(*span))
            }
            Expr::Call { callee, args, span } => {
                let (recv, func) = self.eval_callee(callee, frame, host)?;
                let evaluated_args = self.eval_call_args(args, frame, *span, host)?;
                self.call_value(func, recv, evaluated_args.as_slice(), Some(*span), host)
            }
            Expr::New { callee, args, span } => {
                let func = self.eval_expr(callee, frame, host)?;
                let evaluated_args = self.eval_call_args(args, frame, *span, host)?;
                match func {
                    Value::Native(
                        nf @ (NativeFn::ErrorCtor(_)
                        | NativeFn::RegExpCtor
                        | NativeFn::ArrayCtor
                        | NativeFn::ObjectCtor
                        | NativeFn::StringCtor
                        | NativeFn::NumberCtor
                        | NativeFn::BooleanCtor),
                    ) => self.call_native(
                        nf,
                        Value::Undefined,
                        evaluated_args.as_slice(),
                        Some(*span),
                        host,
                    ),
                    Value::Closure(cid) if !self.heap.closure(cid).decl.is_arrow => {
                        let instance = Value::Object(self.heap.alloc_object(JsObject::new())?);
                        let ret = self.call_closure(
                            cid,
                            instance.clone(),
                            evaluated_args.as_slice(),
                            Some(*span),
                            host,
                        )?;
                        Ok(
                            if matches!(ret, Value::Object(_) | Value::Array(_) | Value::Closure(_))
                            {
                                ret
                            } else {
                                instance
                            },
                        )
                    }
                    _ => Err(ScriptError::runtime(
                        "target is not a constructor",
                        Some(*span),
                    )),
                }
            }
            Expr::OptionalChain { base, steps, .. } => {
                self.eval_optional_chain(base, steps, false, frame, host)
            }
        }
    }

    fn eval_callee(
        &mut self,
        callee: &Expr,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<(Value, Value), ScriptError> {
        if let Expr::Member {
            object,
            property,
            span,
        } = callee
        {
            let obj = self.eval_expr(object, frame, host)?;
            let key = self.eval_member_prop(property, frame, *span, host)?;
            let func = self.get_property_prop(&obj, &key, property, Some(*span))?;
            Ok((obj, func))
        } else {
            Ok((Value::Undefined, self.eval_expr(callee, frame, host)?))
        }
    }

    fn eval_call_args(
        &mut self,
        args: &[CallArg],
        frame: Frame<'_>,
        span: SourceSpan,
        host: &mut dyn HostBridge,
    ) -> Result<CallArgsBuf, ScriptError> {
        if args.len() <= 4 && args.iter().all(|a| matches!(a, CallArg::Expr(_))) {
            let mut stack = [
                Value::Undefined,
                Value::Undefined,
                Value::Undefined,
                Value::Undefined,
            ];
            for (slot, arg) in stack.iter_mut().zip(args.iter()) {
                let CallArg::Expr(e) = arg else {
                    unreachable!()
                };
                *slot = self.eval_expr(e, frame, host)?;
            }
            return Ok(CallArgsBuf::Stack(stack, args.len()));
        }
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            match arg {
                CallArg::Expr(e) => out.push(self.eval_expr(e, frame, host)?),
                CallArg::Spread(e) => {
                    let v = self.eval_expr(e, frame, host)?;
                    let spread = self.value_to_iterable(&v, Some(span), host)?;
                    self.check_collection_len(out.len().saturating_add(spread.len()))?;
                    out.extend(spread);
                }
            }
        }
        Ok(CallArgsBuf::Heap(out))
    }

    fn eval_compound_rhs(
        &mut self,
        op: AssignOp,
        old: Value,
        value_expr: &Expr,
        span: SourceSpan,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Option<Value>, ScriptError> {
        let short_circuit = match op {
            AssignOp::AndAssign => !old.is_truthy(),
            AssignOp::OrAssign => old.is_truthy(),
            AssignOp::NullishAssign => !old.is_nullish(),
            other => {
                let rv = self.eval_expr(value_expr, frame, host)?;
                return Ok(Some(self.eval_binary(
                    assign_to_binop(other),
                    old,
                    rv,
                    Some(span),
                    host,
                )?));
            }
        };
        if short_circuit {
            Ok(None)
        } else {
            Ok(Some(self.eval_expr(value_expr, frame, host)?))
        }
    }

    fn eval_assign(
        &mut self,
        op: AssignOp,
        target: &AssignTarget,
        value_expr: &Expr,
        span: SourceSpan,
        frame: Frame<'_>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        match target {
            AssignTarget::Pattern(pat) => {
                let val = self.eval_expr(value_expr, frame, host)?;
                self.apply_pattern(pat, val.clone(), PatternMode::Assign, frame, host)?;
                Ok(val)
            }
            AssignTarget::Ident(name, ispan) => {
                let next = if op == AssignOp::Assign {
                    self.eval_expr(value_expr, frame, host)?
                } else {
                    let old = self.heap.env_get_arc(frame.env, name).ok_or_else(|| {
                        ScriptError::runtime(
                            format!("ReferenceError: `{name}` is not defined"),
                            Some(*ispan),
                        )
                    })?;
                    if op == AssignOp::AddAssign
                        && let Value::String(old_s) = old
                    {
                        let rv = self.eval_expr(value_expr, frame, host)?;
                        let rs = self.value_to_string(&rv, host)?;
                        return self.heap.env_add_assign_str(
                            frame.env,
                            name,
                            old_s,
                            &rs,
                            Some(*ispan),
                        );
                    }
                    let Some(v) =
                        self.eval_compound_rhs(op, old.clone(), value_expr, span, frame, host)?
                    else {
                        return Ok(old);
                    };
                    v
                };
                self.heap
                    .env_assign_arc(frame.env, name, next.clone(), Some(*ispan))?;
                Ok(next)
            }
            AssignTarget::Member {
                object,
                property,
                span: mspan,
            } => {
                let obj = self.eval_expr(object, frame, host)?;
                let key = self.eval_member_prop_arc(property, frame, *mspan, host)?;
                let next = if op == AssignOp::Assign {
                    self.eval_expr(value_expr, frame, host)?
                } else {
                    let old = self.get_property_fast(&obj, &key, Some(&key), Some(span))?;
                    let Some(v) =
                        self.eval_compound_rhs(op, old.clone(), value_expr, span, frame, host)?
                    else {
                        return Ok(old);
                    };
                    v
                };
                self.set_property_arc(&obj, key, next.clone(), Some(span))?;
                Ok(next)
            }
        }
    }

    fn eval_binary(
        &mut self,
        op: BinOp,
        left: Value,
        right: Value,
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        match op {
            BinOp::Add => match (left, right) {
                (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a + b)),
                (Value::String(ls), Value::String(rs)) => {
                    Ok(Value::String(self.heap.concat_js_str(ls, &rs)?))
                }
                (Value::String(ls), rv) => {
                    let rs = self.value_to_string(&rv, host)?;
                    Ok(Value::String(self.heap.concat_js_str(ls, &rs)?))
                }
                (lv, Value::String(rs)) => {
                    let ls = self.value_to_string(&lv, host)?;
                    let mut out = String::new();
                    self.push_bounded(&mut out, &ls)?;
                    self.push_bounded(&mut out, &rs)?;
                    Ok(Value::String(self.heap.alloc_string(out)?))
                }
                (lv, rv) => Ok(Value::Number(lv.to_number() + rv.to_number())),
            },
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                let (l, r) = (left.to_number(), right.to_number());
                Ok(Value::Number(match op {
                    BinOp::Sub => l - r,
                    BinOp::Mul => l * r,
                    BinOp::Div => l / r,
                    BinOp::Mod => l % r,
                    _ => l.powf(r),
                }))
            }
            BinOp::StrictEq => Ok(Value::Bool(left.strict_eq(&right))),
            BinOp::StrictNeq => Ok(Value::Bool(!left.strict_eq(&right))),
            BinOp::Eq => Ok(Value::Bool(left.abstract_eq(&right))),
            BinOp::Neq => Ok(Value::Bool(!left.abstract_eq(&right))),
            BinOp::Lt | BinOp::Lte | BinOp::Gt | BinOp::Gte => {
                Ok(Value::Bool(compare_values(op, &left, &right)))
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                let (l, r) = (to_int32(left.to_number()), to_int32(right.to_number()));
                let shift = (r as u32) & 0x1F;
                Ok(Value::Number(f64::from(match op {
                    BinOp::BitAnd => l & r,
                    BinOp::BitOr => l | r,
                    BinOp::BitXor => l ^ r,
                    BinOp::Shl => l.wrapping_shl(shift),
                    _ => l.wrapping_shr(shift),
                })))
            }
            BinOp::Ushr => Ok(Value::Number(f64::from(
                to_uint32(left.to_number()).wrapping_shr(to_uint32(right.to_number()) & 0x1F),
            ))),
            BinOp::In => {
                let key = self.value_to_string(&left, host)?;
                check_forbidden_prop(&key, span)?;
                let hit = match right {
                    Value::Object(oid) => self.heap.obj(oid).contains_key(&key),
                    Value::Array(aid) => {
                        key == "length"
                            || parse_array_index(&key).is_some_and(|i| i < self.heap.arr(aid).len())
                    }
                    _ => {
                        return Err(ScriptError::runtime(
                            "right-hand side of `in` must be an object",
                            span,
                        ));
                    }
                };
                Ok(Value::Bool(hit))
            }
            BinOp::Instanceof => {
                let hit = match (&left, &right) {
                    (Value::Array(_), Value::Native(NativeFn::ArrayCtor))
                    | (Value::Regex(_), Value::Native(NativeFn::RegExpCtor))
                    | (Value::Object(_) | Value::Array(_), Value::Native(NativeFn::ObjectCtor)) => {
                        true
                    }
                    (Value::Object(oid), Value::Native(NativeFn::ErrorCtor(kind))) => {
                        let obj = self.heap.obj(*oid);
                        obj.error_tag
                            && (*kind == "Error"
                                || matches!(obj.get("name"), Some(Value::String(s)) if s.as_str() == *kind))
                    }
                    _ => false,
                };
                Ok(Value::Bool(hit))
            }
        }
    }

    pub(super) fn call_value(
        &mut self,
        callee: Value,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        match callee {
            Value::Closure(cid) => self.call_closure(cid, this_val, args, span, host),
            Value::Native(nf) => self.call_native(nf, this_val, args, span, host),
            _ => Err(ScriptError::runtime("value is not a function", span)),
        }
    }

    pub(super) fn call_closure(
        &mut self,
        cid: ClosureId,
        this_val: Value,
        args: &[Value],
        _span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.call_depth += 1;
        if self.call_depth > self.limits.max_call_depth {
            self.call_depth -= 1;
            return Err(ScriptError::CallDepthExceeded {
                limit: self.limits.max_call_depth,
            });
        }
        let (decl, parent_env, effective_this) = {
            let closure = self.heap.closure(cid);
            let this = if closure.decl.is_arrow {
                closure.captured_this.clone().unwrap_or(Value::Undefined)
            } else {
                this_val
            };
            (Arc::clone(&closure.decl), closure.env, this)
        };
        let result = self
            .heap
            .alloc_env(Some(parent_env), true)
            .and_then(|fn_env| {
                let res = self.eval_closure_body(cid, &decl, fn_env, &effective_this, args, host);
                self.heap.release_env_if_unescaped(fn_env);
                res
            });
        self.call_depth -= 1;
        result
    }

    fn eval_closure_body(
        &mut self,
        cid: ClosureId,
        decl: &FnDecl,
        fn_env: EnvId,
        effective_this: &Value,
        args: &[Value],
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        if let Some(ref name) = decl.name
            && !decl.is_arrow
        {
            self.heap
                .env_define(fn_env, name.clone(), Value::Closure(cid), false)?;
        }

        let frame = Frame::new(fn_env, effective_this);
        for (i, param) in decl.params.iter().enumerate() {
            if param.is_rest {
                let arr = Value::Array(
                    self.heap
                        .alloc_array(args.get(i..).unwrap_or(&[]).to_vec())?,
                );
                self.apply_pattern(
                    &param.pattern,
                    arr,
                    PatternMode::Define(VarKind::Let),
                    frame,
                    host,
                )?;
                break;
            }
            let mut val = args.get(i).cloned().unwrap_or(Value::Undefined);
            if matches!(val, Value::Undefined)
                && let Some(def) = &param.default
            {
                val = self.eval_expr(def, frame, host)?;
            }
            if let Pattern::Ident(name, _) = &param.pattern {
                self.heap.env_define(fn_env, name.clone(), val, true)?;
            } else {
                self.apply_pattern(
                    &param.pattern,
                    val,
                    PatternMode::Define(VarKind::Let),
                    frame,
                    host,
                )?;
            }
        }

        match &decl.body {
            FnBody::Expr(expr) => self.eval_expr(expr, frame, host),
            FnBody::Block(stmts) => {
                if !decl.hoisted_vars.is_empty() {
                    self.hoist_vars(&decl.hoisted_vars, fn_env)?;
                }
                match self.eval_stmts(stmts, frame, host)? {
                    Flow::Return(v) => Ok(v),
                    Flow::Normal(_) => Ok(Value::Undefined),
                    Flow::Break(_) | Flow::Continue(_) => Err(ScriptError::runtime(
                        "illegal break or continue statement",
                        Some(decl.span),
                    )),
                }
            }
        }
    }

    #[inline]
    fn get_property_prop(
        &mut self,
        target: &Value,
        key: &str,
        prop: &MemberProp,
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        let arc_key = match prop {
            MemberProp::Ident(k, _) => Some(k),
            MemberProp::Computed(_) => None,
        };
        self.get_property_fast(target, key, arc_key, span)
    }

    #[inline]
    fn get_property_fast(
        &mut self,
        target: &Value,
        key: &str,
        arc_key: Option<&Arc<str>>,
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        if let (Value::Object(oid), Some(k)) = (target, arc_key) {
            check_forbidden_prop(key, span)?;
            if let Some(val) = self.heap.obj(*oid).get_arc(k) {
                return Ok(val.clone());
            }
        }
        self.get_property(target, key, span)
    }

    fn get_property(
        &mut self,
        target: &Value,
        key: &str,
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        use NativeFn::*;
        check_forbidden_prop(key, span)?;
        match target {
            Value::Undefined | Value::Null => Err(ScriptError::runtime(
                format!("Cannot read property `{key}` of null or undefined"),
                span,
            )),
            Value::Object(oid) => {
                if let Some(val) = self.heap.obj(*oid).get(key) {
                    return Ok(val.clone());
                }
                Ok(match key {
                    "toString" => Value::Native(ObjectMethod(ObjectOp::ToString)),
                    "valueOf" => Value::Native(ObjectMethod(ObjectOp::ValueOf)),
                    "hasOwnProperty" => Value::Native(ObjectMethod(ObjectOp::HasOwnProperty)),
                    _ => Value::Undefined,
                })
            }
            Value::Array(aid) => {
                if key == "length" {
                    return Ok(Value::Number(self.heap.arr(*aid).len() as f64));
                }
                if let Some(idx) = parse_array_index(key) {
                    return Ok(self
                        .heap
                        .arr(*aid)
                        .get(idx)
                        .cloned()
                        .unwrap_or(Value::Undefined));
                }
                Ok(ArrayOp::from_name(key)
                    .map(ArrayMethod)
                    .or_else(|| (key == "toString").then_some(ObjectMethod(ObjectOp::ToString)))
                    .map_or(Value::Undefined, Value::Native))
            }
            Value::String(s) => {
                if key == "length" {
                    return Ok(Value::Number(s.utf16_len() as f64));
                }
                if let Some(idx) = parse_array_index(key) {
                    return Ok(s
                        .utf16_unit_js_str(idx)
                        .map_or(Value::Undefined, Value::String));
                }
                Ok(StringOp::from_name(key)
                    .map(StringMethod)
                    .or_else(|| (key == "toString").then_some(ObjectMethod(ObjectOp::ToString)))
                    .map_or(Value::Undefined, Value::Native))
            }
            Value::Number(_) => Ok(match key {
                "toFixed" => Value::Native(NumberMethod(NumberOp::Fixed)),
                "toString" => Value::Native(NumberMethod(NumberOp::RadixString)),
                "toPrecision" => Value::Native(NumberMethod(NumberOp::Precision)),
                "valueOf" => Value::Native(ObjectMethod(ObjectOp::ValueOf)),
                _ => Value::Undefined,
            }),
            Value::Bool(_) => Ok(match key {
                "toString" => Value::Native(ObjectMethod(ObjectOp::ToString)),
                "valueOf" => Value::Native(ObjectMethod(ObjectOp::ValueOf)),
                _ => Value::Undefined,
            }),
            Value::Regex(re) => Ok(match key {
                "source" => Value::String(self.heap.alloc_str(&re.pattern)?),
                "flags" => Value::String(self.heap.alloc_str(&re.flags)?),
                "global" => Value::Bool(re.global),
                "ignoreCase" => Value::Bool(re.ignore_case),
                "multiline" => Value::Bool(re.multiline),
                "dotAll" => Value::Bool(re.dot_all),
                "sticky" => Value::Bool(re.sticky),
                "test" => Value::Native(RegexMethod(RegexOp::Test)),
                "exec" => Value::Native(RegexMethod(RegexOp::Exec)),
                _ => Value::Undefined,
            }),
            Value::Native(ArrayCtor) => Ok(match key {
                "isArray" => Value::Native(ArrayIsArray),
                "from" => Value::Native(ArrayFrom),
                "of" => Value::Native(ArrayOf),
                _ => Value::Undefined,
            }),
            Value::Native(ObjectCtor) => Ok(match key {
                "keys" => Value::Native(ObjectKeys),
                "values" => Value::Native(ObjectValues),
                "entries" => Value::Native(ObjectEntries),
                "assign" => Value::Native(ObjectAssign),
                "fromEntries" => Value::Native(ObjectFromEntries),
                "hasOwn" => Value::Native(ObjectHasOwn),
                "freeze" => Value::Native(ObjectFreeze),
                _ => Value::Undefined,
            }),
            Value::Native(StringCtor) => Ok(if key == "fromCharCode" {
                Value::Native(StringFromCharCode)
            } else {
                Value::Undefined
            }),
            Value::Native(NumberCtor) => Ok(match key {
                "isFinite" => Value::Native(NumberIsFinite),
                "isNaN" => Value::Native(NumberIsNaN),
                "isInteger" => Value::Native(NumberIsInteger),
                "isSafeInteger" => Value::Native(NumberIsSafeInteger),
                "parseInt" => Value::Native(ParseInt),
                "parseFloat" => Value::Native(ParseFloat),
                "MAX_SAFE_INTEGER" => Value::Number(9_007_199_254_740_991.0),
                "MIN_SAFE_INTEGER" => Value::Number(-9_007_199_254_740_991.0),
                "NaN" => Value::Number(f64::NAN),
                "POSITIVE_INFINITY" => Value::Number(f64::INFINITY),
                "NEGATIVE_INFINITY" => Value::Number(f64::NEG_INFINITY),
                "EPSILON" => Value::Number(f64::EPSILON),
                _ => Value::Undefined,
            }),
            Value::Namespace(BuiltinNamespace::Math) => Ok(match key {
                "PI" => Value::Number(std::f64::consts::PI),
                "E" => Value::Number(std::f64::consts::E),
                "LN2" => Value::Number(std::f64::consts::LN_2),
                "LN10" => Value::Number(std::f64::consts::LN_10),
                "LOG2E" => Value::Number(std::f64::consts::LOG2_E),
                "LOG10E" => Value::Number(std::f64::consts::LOG10_E),
                "SQRT2" => Value::Number(std::f64::consts::SQRT_2),
                "SQRT1_2" => Value::Number(std::f64::consts::FRAC_1_SQRT_2),
                _ => MathOp::from_name(key).map_or(Value::Undefined, |m| Value::Native(Math(m))),
            }),
            Value::Namespace(BuiltinNamespace::Json) => Ok(match key {
                "parse" => Value::Native(JsonParse),
                "stringify" => Value::Native(JsonStringify),
                _ => Value::Undefined,
            }),
            Value::Element(eid) => {
                let (kind, props) = {
                    let elem = self.heap.element(*eid);
                    (elem.kind, elem.props)
                };
                match key {
                    "role" | "type" => Ok(Value::String(self.heap.alloc_str(kind.role())?)),
                    "props" => Ok(Value::Object(props)),
                    _ => Ok(self
                        .heap
                        .obj(props)
                        .get(key)
                        .cloned()
                        .unwrap_or(Value::Undefined)),
                }
            }
            Value::Closure(_) | Value::Native(_) => Ok(Value::Undefined),
        }
    }

    fn set_property_arc(
        &mut self,
        target: &Value,
        key: Arc<str>,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        check_forbidden_prop(&key, span)?;
        match target {
            Value::Object(oid) => self.heap.obj_set_arc(*oid, key, value, span),
            Value::Array(aid) => {
                if key.as_ref() == "length" {
                    let new_len = parse_array_length(value.to_number(), span)?;
                    self.check_collection_len(new_len)?;
                    let cur = self.heap.arr(*aid).len();
                    if new_len > cur {
                        self.heap
                            .charge_bytes((new_len - cur).saturating_mul(VALUE_SLOT_BYTES))?;
                    } else if new_len < cur {
                        self.heap.refund_slots(cur - new_len);
                    }
                    self.heap.arr_mut(*aid).resize(new_len, Value::Undefined);
                    return Ok(());
                }
                if let Some(idx) = parse_array_index(&key) {
                    return self.heap.arr_set_index(*aid, idx, value);
                }
                Err(ScriptError::runtime(
                    format!("cannot set non-index property `{key}` on array"),
                    span,
                ))
            }
            _ => Err(ScriptError::runtime(
                format!("cannot set property `{key}` on primitive or non-object"),
                span,
            )),
        }
    }

    pub(super) fn value_to_string(
        &mut self,
        val: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        if let Some(s) = format_primitive_str(val) {
            return Ok(s);
        }
        let mut seen = std::collections::HashSet::new();
        self.value_to_string_inner(val, &mut seen, host)
    }

    pub(super) fn join_array(
        &mut self,
        aid: ArrId,
        sep: &str,
        seen: &mut std::collections::HashSet<ArrId>,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        if !seen.insert(aid) {
            return Ok(String::new());
        }
        if seen.len() > 32 {
            seen.remove(&aid);
            return Err(ScriptError::CallDepthExceeded { limit: 32 });
        }
        let len = self.heap.arr(aid).len();
        let res = (|| {
            let mut out = String::new();
            for i in 0..len {
                self.step(host)?;
                if i > 0 {
                    self.push_bounded(&mut out, sep)?;
                }
                let item = self
                    .heap
                    .arr(aid)
                    .get(i)
                    .cloned()
                    .unwrap_or(Value::Undefined);
                if !item.is_nullish() {
                    let piece = self.value_to_string_inner(&item, seen, host)?;
                    self.push_bounded(&mut out, &piece)?;
                }
            }
            Ok(out)
        })();
        seen.remove(&aid);
        res
    }

    fn value_to_string_inner(
        &mut self,
        val: &Value,
        seen: &mut std::collections::HashSet<ArrId>,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        if let Some(s) = format_primitive_str(val) {
            return Ok(s);
        }
        Ok(match val {
            Value::Array(aid) => self.join_array(*aid, ",", seen, host)?,
            Value::Object(oid) => {
                let obj = self.heap.obj(*oid);
                if obj.error_tag {
                    let name = match obj.get("name") {
                        Some(Value::String(s)) => s.as_str(),
                        _ => "Error",
                    };
                    let msg = match obj.get("message") {
                        Some(Value::String(s)) => s.as_str(),
                        _ => "",
                    };
                    if msg.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{name}: {msg}")
                    }
                } else {
                    "[object Object]".into()
                }
            }
            Value::Regex(re) => format!("/{}/{}", re.pattern, re.flags),
            Value::Closure(_) | Value::Native(_) => "[Function]".into(),
            Value::Namespace(BuiltinNamespace::Math) => "[object Math]".into(),
            Value::Namespace(BuiltinNamespace::Json) => "[object JSON]".into(),
            Value::Element(eid) => format!("[IrisElement {}]", self.heap.element(*eid).kind.role()),
            _ => unreachable!(),
        })
    }

    pub(super) fn alloc_error(
        &mut self,
        name: &str,
        msg: String,
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        let mut obj = JsObject::with_capacity(2);
        obj.error_tag = true;
        obj.set(
            "name".into(),
            Value::String(self.heap.alloc_str(name)?),
            span,
        )?;
        obj.set(
            "message".into(),
            Value::String(self.heap.alloc_string(msg)?),
            span,
        )?;
        Ok(Value::Object(self.heap.alloc_object(obj)?))
    }

    fn error_to_js_value(&mut self, err: &ScriptError) -> Result<Value, ScriptError> {
        let (name, msg) = match err {
            ScriptError::Thrown { message } => ("Error", message.clone()),
            ScriptError::Runtime { message, .. } => ("TypeError", message.clone()),
            other => ("Error", other.to_string()),
        };
        self.alloc_error(name, msg, None)
    }
}

#[inline]
pub(super) fn check_forbidden_prop(key: &str, span: Option<SourceSpan>) -> Result<(), ScriptError> {
    if is_forbidden_property(key) {
        return Err(ScriptError::forbidden_prop(key, span));
    }
    Ok(())
}

#[inline]
pub(super) fn parse_array_index(key: &str) -> Option<usize> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') || !bytes[0].is_ascii_digit() {
        return None;
    }
    key.parse::<usize>().ok()
}

pub(super) fn parse_array_length(n: f64, span: Option<SourceSpan>) -> Result<usize, ScriptError> {
    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n > f64::from(u32::MAX) {
        return Err(ScriptError::runtime("Invalid array length", span));
    }
    Ok(n as usize)
}

fn assign_to_binop(op: AssignOp) -> BinOp {
    use AssignOp::*;
    use BinOp::*;
    match op {
        AddAssign => Add,
        SubAssign => Sub,
        MulAssign => Mul,
        DivAssign => Div,
        ModAssign => Mod,
        PowAssign => Pow,
        ShlAssign => Shl,
        ShrAssign => Shr,
        UshrAssign => Ushr,
        BitAndAssign => BitAnd,
        BitOrAssign => BitOr,
        BitXorAssign => BitXor,
        Assign | AndAssign | OrAssign | NullishAssign => unreachable!(),
    }
}

fn compare_values(op: BinOp, left: &Value, right: &Value) -> bool {
    let ord = match (left, right) {
        (Value::String(a), Value::String(b)) => Some(if a.is_ascii_fast() && b.is_ascii_fast() {
            a.as_str().cmp(b.as_str())
        } else {
            a.encode_utf16().cmp(b.encode_utf16())
        }),
        _ => left.to_number().partial_cmp(&right.to_number()),
    };
    let Some(ord) = ord else { return false };
    match op {
        BinOp::Lt => ord.is_lt(),
        BinOp::Lte => ord.is_le(),
        BinOp::Gt => ord.is_gt(),
        BinOp::Gte => ord.is_ge(),
        _ => unreachable!(),
    }
}

fn stmts_need_lexical_env(stmts: &[Stmt]) -> bool {
    stmts.iter().any(stmt_needs_lexical_env)
}

fn stmt_needs_lexical_env(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Var(VarKind::Let | VarKind::Const, _) => true,
        Stmt::Fn(func) => func.name.is_some(),
        Stmt::If(if_stmt) => {
            stmt_needs_lexical_env(&if_stmt.then_branch)
                || if_stmt
                    .else_branch
                    .as_deref()
                    .is_some_and(stmt_needs_lexical_env)
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Labeled { body, .. } => {
            stmt_needs_lexical_env(body)
        }
        _ => false,
    }
}
