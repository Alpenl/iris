//! Fuel-metered, cancellation-polled ES JavaScript tree-walking evaluator.
mod builtins;
mod json;
mod ui;

use crate::{
    ast::{
        ArrayElem, AssignOp, AssignTarget, BinOp, CallArg, ChainStep, ExportDecl, ExportDefault,
        Expr, FnBody, FnDecl, ForEachLeft, ForInit, LogicalOp, MemberProp, ModuleItem, ObjProp,
        Pattern, Program, PropKey, Stmt, SwitchStmt, TemplatePart, UnaryOp, UpdateOp,
        VarDeclarator, VarKind,
    },
    error::{CallbackId, ScriptError, SourceSpan},
    heap::Heap,
    limits::Limits,
    regex::CompiledRegex,
    types::{HostBridge, PanelOutput, ViewerOutput},
    validate::{is_forbidden_global, is_forbidden_property},
    value::{
        ArrayOp, BuiltinNamespace, Closure, ClosureId, EnvId, JsObject, MathOp, NativeFn, NumberOp,
        ObjectOp, RegexOp, StringOp, UiKind, Value, format_js_number, to_int32, to_uint32,
    },
};
use std::{collections::BTreeMap, time::Instant};

enum Flow {
    Normal(Value),
    Return(Value),
    Break(Option<String>),
    Continue(Option<String>),
}

pub(crate) struct Vm {
    pub(super) heap: Heap,
    pub(super) limits: Limits,
    global_env: EnvId,
    module_env: EnvId,
    exports: BTreeMap<String, Value>,
    pub(super) callbacks: BTreeMap<CallbackId, ClosureId>,
    pub(super) next_callback_id: u64,
    steps: u64,
    call_depth: usize,
    commands: usize,
    started: Instant,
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
        self.ensure_open()?;
        self.reset_invocation_budget(host)?;
        let entry = self.require_export("activate")?;
        let ctx = self.build_context_object()?;
        let res = self.call_value(entry, Value::Undefined, &[ctx], None, host);
        self.gc();
        res.map(|_| ())
    }

    pub(crate) fn invoke_run(&mut self, host: &mut dyn HostBridge) -> Result<(), ScriptError> {
        self.ensure_open()?;
        self.reset_invocation_budget(host)?;
        let entry = self.require_export("run")?;
        let ctx = self.build_context_object()?;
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
        let ctx = self.build_context_object()?;
        // Replace stale callbacks from any previous panel render.
        self.callbacks.clear();
        let value = match self.call_value(
            entry,
            Value::Undefined,
            &[Value::Object(ui_id), ctx],
            None,
            host,
        ) {
            Ok(v) => v,
            Err(err) => {
                self.gc();
                return Err(err);
            }
        };
        let output = self.extract_panel_output(&value, host);
        if output.is_err() {
            self.callbacks.clear();
        }
        self.gc();
        output
    }

    pub(crate) fn invoke_callback(
        &mut self,
        id: CallbackId,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.ensure_open()?;
        let Some(&closure_id) = self.callbacks.get(&id) else {
            return Err(ScriptError::UnknownCallback { id });
        };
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
        let view = self.build_view_object()?;
        self.callbacks.clear();
        let value = match self.call_value(entry, Value::Undefined, &[view], None, host) {
            Ok(v) => v,
            Err(err) => {
                self.gc();
                return Err(err);
            }
        };
        let output = self.extract_viewer_output(&value, host);
        if output.is_err() {
            self.callbacks.clear();
        }
        self.gc();
        output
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

    pub(super) fn step(&mut self, host: &dyn HostBridge) -> Result<(), ScriptError> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.limits.max_steps {
            return Err(ScriptError::StepLimitExceeded {
                limit: self.limits.max_steps,
            });
        }
        if (self.steps & 0xFF) == 0 {
            self.check_budget(host)?;
        }
        Ok(())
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
        let root_envs = [self.global_env, self.module_env];
        let mut root_values: Vec<Value> = self.exports.values().cloned().collect();
        for &cid in self.callbacks.values() {
            root_values.push(Value::Closure(cid));
        }
        self.heap.collect_garbage(&root_envs, &root_values);
    }

    fn install_globals(&mut self) -> Result<(), ScriptError> {
        let g = self.global_env;
        let bindings: [(&str, Value); 23] = [
            ("undefined", Value::Undefined),
            ("NaN", Value::Number(f64::NAN)),
            ("Infinity", Value::Number(f64::INFINITY)),
            ("createElement", Value::Native(NativeFn::CreateElement)),
            (
                "Fragment",
                Value::Native(NativeFn::UiComponent(UiKind::Fragment)),
            ),
            ("Array", Value::Native(NativeFn::ArrayCtor)),
            ("Object", Value::Native(NativeFn::ObjectCtor)),
            ("String", Value::Native(NativeFn::StringCtor)),
            ("Number", Value::Native(NativeFn::NumberCtor)),
            ("Boolean", Value::Native(NativeFn::BooleanCtor)),
            ("Error", Value::Native(NativeFn::ErrorCtor("Error"))),
            ("TypeError", Value::Native(NativeFn::ErrorCtor("TypeError"))),
            (
                "RangeError",
                Value::Native(NativeFn::ErrorCtor("RangeError")),
            ),
            (
                "SyntaxError",
                Value::Native(NativeFn::ErrorCtor("SyntaxError")),
            ),
            ("RegExp", Value::Native(NativeFn::RegExpCtor)),
            ("parseInt", Value::Native(NativeFn::ParseInt)),
            ("parseFloat", Value::Native(NativeFn::ParseFloat)),
            ("isNaN", Value::Native(NativeFn::IsNaN)),
            ("isFinite", Value::Native(NativeFn::IsFinite)),
            (
                "encodeURIComponent",
                Value::Native(NativeFn::EncodeUriComponent),
            ),
            (
                "decodeURIComponent",
                Value::Native(NativeFn::DecodeUriComponent),
            ),
            ("Math", Value::Namespace(BuiltinNamespace::Math)),
            ("JSON", Value::Namespace(BuiltinNamespace::Json)),
        ];
        for (name, val) in bindings {
            self.heap.env_define(g, name.into(), val, false)?;
        }
        Ok(())
    }

    fn eval_module(
        &mut self,
        program: &Program,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        // Hoist top-level function declarations & var declarations.
        for item in &program.body {
            match item {
                ModuleItem::Stmt(stmt) => match stmt.as_ref() {
                    Stmt::Fn(func) => {
                        if let Some(name) = &func.name {
                            let cid = self.heap.alloc_closure(Closure {
                                decl: func.clone(),
                                env: self.module_env,
                                captured_this: None,
                            })?;
                            self.heap.env_define(
                                self.module_env,
                                name.clone(),
                                Value::Closure(cid),
                                true,
                            )?;
                        }
                    }
                    Stmt::Var(VarKind::Var, decls) => {
                        for d in decls {
                            self.hoist_pattern(&d.pattern, self.module_env)?;
                        }
                    }
                    _ => {}
                },
                ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                    if let Some(name) = &func.name {
                        let cid = self.heap.alloc_closure(Closure {
                            decl: func.clone(),
                            env: self.module_env,
                            captured_this: None,
                        })?;
                        self.heap.env_define(
                            self.module_env,
                            name.clone(),
                            Value::Closure(cid),
                            true,
                        )?;
                    }
                }
                ModuleItem::ExportDecl(ExportDecl::Var(VarKind::Var, decls)) => {
                    for d in decls {
                        self.hoist_pattern(&d.pattern, self.module_env)?;
                    }
                }
                _ => {}
            }
        }

        let mut pending_named_exports = Vec::new();
        for item in &program.body {
            self.step(host)?;
            match item {
                ModuleItem::Stmt(stmt) => {
                    if let Flow::Return(_) | Flow::Break(_) | Flow::Continue(_) =
                        self.eval_stmt(stmt, self.module_env, Value::Undefined, host)?
                    {
                        return Err(ScriptError::Runtime {
                            message: "illegal control flow at top level".into(),
                            span: None,
                        });
                    }
                }
                ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                    if let Some(name) = &func.name
                        && let Some(val) = self.heap.env_get(self.module_env, name)
                    {
                        self.exports.insert(name.clone(), val);
                    }
                }
                ModuleItem::ExportDecl(ExportDecl::Var(kind, decls)) => {
                    self.eval_var_decls(*kind, decls, self.module_env, Value::Undefined, host)?;
                    for decl in decls {
                        let mut names = Vec::new();
                        collect_pat_names(&decl.pattern, &mut names);
                        for name in names {
                            if let Some(val) = self.heap.env_get(self.module_env, &name) {
                                self.exports.insert(name, val);
                            }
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
                    let val = self.eval_expr(expr, self.module_env, Value::Undefined, host)?;
                    self.exports.insert("default".into(), val);
                }
                ModuleItem::ExportNamed(specs) => {
                    pending_named_exports.extend(specs.iter().cloned());
                }
            }
        }
        for spec in pending_named_exports {
            let val = self
                .heap
                .env_get(self.module_env, &spec.local)
                .ok_or_else(|| ScriptError::Runtime {
                    message: format!("exported binding `{}` is not defined", spec.local),
                    span: Some(spec.span),
                })?;
            self.exports.insert(spec.exported, val);
        }
        Ok(())
    }

    fn hoist_block_stmts(&mut self, stmts: &[Stmt], env: EnvId) -> Result<(), ScriptError> {
        if stmts.is_empty() {
            return Ok(());
        }
        let mut fn_scope = None;
        for stmt in stmts {
            match stmt {
                Stmt::Fn(func) => {
                    if let Some(name) = &func.name {
                        let cid = self.heap.alloc_closure(Closure {
                            decl: func.clone(),
                            env,
                            captured_this: None,
                        })?;
                        self.heap
                            .env_define(env, name.clone(), Value::Closure(cid), true)?;
                    }
                }
                Stmt::Var(VarKind::Var, decls) => {
                    let target =
                        *fn_scope.get_or_insert_with(|| self.heap.env_find_function_scope(env));
                    for d in decls {
                        self.hoist_pattern(&d.pattern, target)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn hoist_pattern(&mut self, pat: &Pattern, env: EnvId) -> Result<(), ScriptError> {
        let mut names = Vec::new();
        collect_pat_names(pat, &mut names);
        for name in names {
            if self.heap.env_get(env, &name).is_none() {
                self.heap.env_define(env, name, Value::Undefined, true)?;
            }
        }
        Ok(())
    }

    fn eval_lexical_stmts(
        &mut self,
        stmts: &[Stmt],
        parent_env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        if !stmts_need_lexical_env(stmts) {
            return self.eval_stmts(stmts, parent_env, this_val, host);
        }
        let block_env = self.heap.alloc_env(Some(parent_env), false)?;
        let res = self.eval_stmts(stmts, block_env, this_val, host);
        self.heap.release_env_if_unescaped(block_env);
        res
    }

    fn eval_stmts(
        &mut self,
        stmts: &[Stmt],
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        if stmts.is_empty() {
            return Ok(Flow::Normal(Value::Undefined));
        }
        self.hoist_block_stmts(stmts, env)?;
        let mut last = Value::Undefined;
        for stmt in stmts {
            match self.eval_stmt(stmt, env, this_val.clone(), host)? {
                Flow::Normal(v) => last = v,
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal(last))
    }

    fn eval_stmt(
        &mut self,
        stmt: &Stmt,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        self.step(host)?;
        match stmt {
            Stmt::Empty | Stmt::Fn(_) => Ok(Flow::Normal(Value::Undefined)),
            Stmt::Block(stmts) => self.eval_lexical_stmts(stmts, env, this_val, host),
            Stmt::Var(kind, decls) => {
                self.eval_var_decls(*kind, decls, env, this_val, host)?;
                Ok(Flow::Normal(Value::Undefined))
            }
            Stmt::Expr(expr) => {
                let v = self.eval_expr(expr, env, this_val, host)?;
                Ok(Flow::Normal(v))
            }
            Stmt::If(if_stmt) => {
                let c = self.eval_expr(&if_stmt.cond, env, this_val.clone(), host)?;
                if c.is_truthy() {
                    self.eval_stmt(&if_stmt.then_branch, env, this_val, host)
                } else if let Some(else_stmt) = &if_stmt.else_branch {
                    self.eval_stmt(else_stmt, env, this_val, host)
                } else {
                    Ok(Flow::Normal(Value::Undefined))
                }
            }
            Stmt::While { cond, body, .. } => {
                self.eval_while(cond, body, None, env, this_val, host)
            }
            Stmt::DoWhile { body, cond, .. } => {
                self.eval_do_while(body, cond, None, env, this_val, host)
            }
            Stmt::For(for_stmt) => self.eval_for(
                for_stmt.init.as_ref(),
                for_stmt.cond.as_ref(),
                for_stmt.update.as_ref(),
                &for_stmt.body,
                None,
                env,
                this_val,
                host,
            ),
            Stmt::ForOf(fe) => self.eval_for_of(
                &fe.left, &fe.right, &fe.body, None, fe.span, env, this_val, host,
            ),
            Stmt::ForIn(fe) => self.eval_for_in(
                &fe.left, &fe.right, &fe.body, None, fe.span, env, this_val, host,
            ),
            Stmt::Switch(sw) => self.eval_switch(sw, env, this_val, host),
            Stmt::Break(label) => Ok(Flow::Break(label.clone())),
            Stmt::Continue(label) => Ok(Flow::Continue(label.clone())),
            Stmt::Return(expr) => {
                let v = match expr {
                    Some(e) => self.eval_expr(e, env, this_val, host)?,
                    None => Value::Undefined,
                };
                Ok(Flow::Return(v))
            }
            Stmt::Throw(expr) => {
                let val = self.eval_expr(expr, env, this_val, host)?;
                let msg = self.format_thrown_value(&val, host)?;
                self.pending_throw = Some(val);
                Err(ScriptError::Thrown { message: msg })
            }
            Stmt::Try(tr) => {
                let mut outcome = self.eval_lexical_stmts(&tr.block, env, this_val.clone(), host);
                if let Err(err) = outcome {
                    if err.is_catchable() {
                        if let Some(cblock) = &tr.catch_block {
                            let thrown_val = self.pending_throw.take();
                            if let Some(pat) = &tr.catch_param {
                                let err_val = match thrown_val {
                                    Some(v) => v,
                                    None => self.error_to_js_value(&err)?,
                                };
                                let catch_env = self.heap.alloc_env(Some(env), false)?;
                                let catch_res = (|| {
                                    self.bind_pattern(
                                        pat,
                                        err_val,
                                        VarKind::Let,
                                        catch_env,
                                        this_val.clone(),
                                        host,
                                    )?;
                                    self.eval_stmts(cblock, catch_env, this_val.clone(), host)
                                })();
                                self.heap.release_env_if_unescaped(catch_env);
                                outcome = catch_res;
                            } else {
                                outcome =
                                    self.eval_lexical_stmts(cblock, env, this_val.clone(), host);
                            }
                        } else {
                            outcome = Err(err);
                        }
                    } else {
                        // Sandbox limits, cancellation, timeouts, forbidden globals/properties,
                        // and host errors unwind IMMEDIATELY without entering catch or finally.
                        self.pending_throw = None;
                        return Err(err);
                    }
                }
                if let Err(ref err) = outcome
                    && !err.is_catchable()
                {
                    self.pending_throw = None;
                    return outcome;
                }
                if let Some(fblock) = &tr.finally_block {
                    match self.eval_lexical_stmts(fblock, env, this_val, host) {
                        Ok(Flow::Normal(_)) => {}
                        Err(err) if !err.is_catchable() => {
                            self.pending_throw = None;
                            return Err(err);
                        }
                        other => return other,
                    }
                }
                outcome
            }
            Stmt::Labeled { label, body, .. } => match body.as_ref() {
                Stmt::While { cond, body, .. } => {
                    self.eval_while(cond, body, Some(label), env, this_val, host)
                }
                Stmt::DoWhile { body, cond, .. } => {
                    self.eval_do_while(body, cond, Some(label), env, this_val, host)
                }
                Stmt::For(for_stmt) => self.eval_for(
                    for_stmt.init.as_ref(),
                    for_stmt.cond.as_ref(),
                    for_stmt.update.as_ref(),
                    &for_stmt.body,
                    Some(label),
                    env,
                    this_val,
                    host,
                ),
                Stmt::ForOf(fe) => self.eval_for_of(
                    &fe.left,
                    &fe.right,
                    &fe.body,
                    Some(label),
                    fe.span,
                    env,
                    this_val,
                    host,
                ),
                Stmt::ForIn(fe) => self.eval_for_in(
                    &fe.left,
                    &fe.right,
                    &fe.body,
                    Some(label),
                    fe.span,
                    env,
                    this_val,
                    host,
                ),
                other => match self.eval_stmt(other, env, this_val, host)? {
                    Flow::Break(Some(ref l)) if l == label => Ok(Flow::Normal(Value::Undefined)),
                    flow => Ok(flow),
                },
            },
        }
    }

    fn eval_while(
        &mut self,
        cond: &Expr,
        body: &Stmt,
        label: Option<&str>,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        loop {
            self.step(host)?;
            let c = self.eval_expr(cond, env, this_val.clone(), host)?;
            if !c.is_truthy() {
                break;
            }
            match self.eval_stmt(body, env, this_val.clone(), host)? {
                Flow::Normal(_) => {}
                Flow::Continue(None) => continue,
                Flow::Continue(Some(ref l)) if label == Some(l.as_str()) => continue,
                Flow::Break(None) => break,
                Flow::Break(Some(ref l)) if label == Some(l.as_str()) => break,
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    fn eval_do_while(
        &mut self,
        body: &Stmt,
        cond: &Expr,
        label: Option<&str>,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        loop {
            self.step(host)?;
            match self.eval_stmt(body, env, this_val.clone(), host)? {
                Flow::Normal(_) => {}
                Flow::Continue(None) => {}
                Flow::Continue(Some(ref l)) if label == Some(l.as_str()) => {}
                Flow::Break(None) => break,
                Flow::Break(Some(ref l)) if label == Some(l.as_str()) => break,
                other => return Ok(other),
            }
            let c = self.eval_expr(cond, env, this_val.clone(), host)?;
            if !c.is_truthy() {
                break;
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    fn eval_switch(
        &mut self,
        sw: &SwitchStmt,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let disc = self.eval_expr(&sw.discriminant, env, this_val.clone(), host)?;
        let need_switch_env = sw
            .cases
            .iter()
            .any(|case| stmts_need_lexical_env(&case.body));
        let switch_env = if need_switch_env {
            self.heap.alloc_env(Some(env), false)?
        } else {
            env
        };
        let res = self.eval_switch_cases(sw, &disc, switch_env, this_val, host);
        if need_switch_env {
            self.heap.release_env_if_unescaped(switch_env);
        }
        res
    }

    fn eval_switch_cases(
        &mut self,
        sw: &SwitchStmt,
        disc: &Value,
        switch_env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let mut matched_idx = None;
        let mut default_idx = None;
        for (i, case) in sw.cases.iter().enumerate() {
            if let Some(test) = &case.test {
                let tv = self.eval_expr(test, switch_env, this_val.clone(), host)?;
                if disc.strict_eq(&tv) {
                    matched_idx = Some(i);
                    break;
                }
            } else if default_idx.is_none() {
                default_idx = Some(i);
            }
        }
        if let Some(start) = matched_idx.or(default_idx) {
            for case in &sw.cases[start..] {
                match self.eval_stmts(&case.body, switch_env, this_val.clone(), host)? {
                    Flow::Normal(_) => {}
                    Flow::Break(None) => break,
                    other => return Ok(other),
                }
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_for(
        &mut self,
        init: Option<&ForInit>,
        cond: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        label: Option<&str>,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let body_has_lexical_decls = stmt_needs_lexical_env(body);
        let need_loop_env = matches!(init, Some(ForInit::Var(VarKind::Let | VarKind::Const, _)))
            || body_has_lexical_decls;
        let mut current_env = if need_loop_env {
            self.heap.alloc_env(Some(env), false)?
        } else {
            env
        };
        let res = self.eval_for_loop(
            init,
            cond,
            update,
            body,
            label,
            env,
            &mut current_env,
            body_has_lexical_decls,
            this_val,
            host,
        );
        if need_loop_env {
            self.heap.release_env_if_unescaped(current_env);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_for_loop(
        &mut self,
        init: Option<&ForInit>,
        cond: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        label: Option<&str>,
        parent_env: EnvId,
        current_env: &mut EnvId,
        body_has_lexical_decls: bool,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let mut per_iter_names = Vec::new();
        let mut per_iter_mutable = true;
        if let Some(init) = init {
            match init {
                ForInit::Var(kind, decls) => {
                    self.eval_var_decls(*kind, decls, *current_env, this_val.clone(), host)?;
                    if matches!(kind, VarKind::Let | VarKind::Const) {
                        per_iter_mutable = *kind == VarKind::Let;
                        for d in decls {
                            collect_pat_names(&d.pattern, &mut per_iter_names);
                        }
                    }
                }
                ForInit::Expr(e) => {
                    self.eval_expr(e, *current_env, this_val.clone(), host)?;
                }
            }
        }

        loop {
            self.step(host)?;
            if let Some(c) = cond {
                let cv = self.eval_expr(c, *current_env, this_val.clone(), host)?;
                if !cv.is_truthy() {
                    break;
                }
            }
            match self.eval_stmt(body, *current_env, this_val.clone(), host)? {
                Flow::Normal(_) => {}
                Flow::Continue(None) => {}
                Flow::Continue(Some(ref l)) if label == Some(l.as_str()) => {}
                Flow::Break(None) => break,
                Flow::Break(Some(ref l)) if label == Some(l.as_str()) => break,
                other => return Ok(other),
            }
            if !per_iter_names.is_empty()
                && (body_has_lexical_decls || self.heap.env_is_escaped(*current_env))
            {
                let next_env = self.heap.alloc_env(Some(parent_env), false)?;
                for name in &per_iter_names {
                    let val = self
                        .heap
                        .env_get(*current_env, name)
                        .unwrap_or(Value::Undefined);
                    if let Err(err) =
                        self.heap
                            .env_define(next_env, name.clone(), val, per_iter_mutable)
                    {
                        self.heap.release_env_if_unescaped(next_env);
                        return Err(err);
                    }
                }
                self.heap.release_env_if_unescaped(*current_env);
                *current_env = next_env;
            }
            if let Some(u) = update {
                self.eval_expr(u, *current_env, this_val.clone(), host)?;
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_for_each_iteration(
        &mut self,
        left: &ForEachLeft,
        item: Value,
        body: &Stmt,
        outer_env: EnvId,
        iter_env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        match left {
            ForEachLeft::Var(kind, pat) => {
                self.bind_pattern(pat, item, *kind, iter_env, this_val.clone(), host)?;
            }
            ForEachLeft::Target(pat) => {
                self.assign_pattern(pat, item, outer_env, this_val.clone(), host)?;
            }
        }
        self.eval_stmt(body, iter_env, this_val, host)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_for_of(
        &mut self,
        left: &ForEachLeft,
        right: &Expr,
        body: &Stmt,
        label: Option<&str>,
        span: SourceSpan,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let iterable = self.eval_expr(right, env, this_val.clone(), host)?;
        let items: Vec<Value> = match iterable {
            Value::Array(aid) => self.heap.arr(aid).to_vec(),
            Value::String(s) => {
                let mut out = Vec::new();
                for ch in s.chars() {
                    self.step(host)?;
                    out.push(Value::String(self.heap.alloc_string(ch.to_string())?));
                }
                out
            }
            _ => {
                return Err(ScriptError::Runtime {
                    message: "value is not iterable in for..of".into(),
                    span: Some(span),
                });
            }
        };
        let need_iter_env = matches!(left, ForEachLeft::Var(VarKind::Let | VarKind::Const, _))
            || stmt_needs_lexical_env(body);
        for item in items {
            self.step(host)?;
            let iter_env = if need_iter_env {
                self.heap.alloc_env(Some(env), false)?
            } else {
                env
            };
            let iter_res = self.eval_for_each_iteration(
                left,
                item,
                body,
                env,
                iter_env,
                this_val.clone(),
                host,
            );
            if need_iter_env {
                self.heap.release_env_if_unescaped(iter_env);
            }
            match iter_res? {
                Flow::Normal(_) => {}
                Flow::Continue(None) => continue,
                Flow::Continue(Some(ref l)) if label == Some(l.as_str()) => continue,
                Flow::Break(None) => break,
                Flow::Break(Some(ref l)) if label == Some(l.as_str()) => break,
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_for_in(
        &mut self,
        left: &ForEachLeft,
        right: &Expr,
        body: &Stmt,
        label: Option<&str>,
        span: SourceSpan,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Flow, ScriptError> {
        let target = self.eval_expr(right, env, this_val.clone(), host)?;
        if target.is_nullish() {
            return Ok(Flow::Normal(Value::Undefined));
        }
        let keys = self.own_keys(Some(&target), Some(span))?;
        let need_iter_env = matches!(left, ForEachLeft::Var(VarKind::Let | VarKind::Const, _))
            || stmt_needs_lexical_env(body);
        for k in keys {
            self.step(host)?;
            let val = Value::String(self.heap.alloc_string(k)?);
            let iter_env = if need_iter_env {
                self.heap.alloc_env(Some(env), false)?
            } else {
                env
            };
            let iter_res = self.eval_for_each_iteration(
                left,
                val,
                body,
                env,
                iter_env,
                this_val.clone(),
                host,
            );
            if need_iter_env {
                self.heap.release_env_if_unescaped(iter_env);
            }
            match iter_res? {
                Flow::Normal(_) => {}
                Flow::Continue(None) => continue,
                Flow::Continue(Some(ref l)) if label == Some(l.as_str()) => continue,
                Flow::Break(None) => break,
                Flow::Break(Some(ref l)) if label == Some(l.as_str()) => break,
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal(Value::Undefined))
    }

    fn eval_var_decls(
        &mut self,
        kind: VarKind,
        decls: &[VarDeclarator],
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        for decl in decls {
            let val = match &decl.init {
                Some(expr) => self.eval_expr(expr, env, this_val.clone(), host)?,
                None => Value::Undefined,
            };
            self.bind_pattern(&decl.pattern, val, kind, env, this_val.clone(), host)?;
        }
        Ok(())
    }

    fn bind_pattern(
        &mut self,
        pattern: &Pattern,
        value: Value,
        kind: VarKind,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        let target_env = if kind == VarKind::Var {
            self.heap.env_find_function_scope(env)
        } else {
            env
        };
        let mutable = kind != VarKind::Const;
        match pattern {
            Pattern::Ident(name, span) => {
                if is_forbidden_global(name) {
                    return Err(ScriptError::ForbiddenGlobal {
                        name: name.clone(),
                        span: Some(*span),
                    });
                }
                if is_forbidden_property(name) {
                    return Err(ScriptError::ForbiddenProperty {
                        name: name.clone(),
                        span: Some(*span),
                    });
                }
                self.heap
                    .env_define(target_env, name.clone(), value, mutable)
            }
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
                        v = self.eval_expr(def, env, this_val.clone(), host)?;
                    }
                    self.bind_pattern(&elem.pattern, v, kind, env, this_val.clone(), host)?;
                }
                if let Some(rest_pair) = rest {
                    let tail = if elements.len() < items.len() {
                        items[elements.len()..].to_vec()
                    } else {
                        Vec::new()
                    };
                    let arr = Value::Array(self.heap.alloc_array(tail)?);
                    self.bind_pattern(&rest_pair.0, arr, kind, env, this_val, host)?;
                }
                Ok(())
            }
            Pattern::Object { props, rest, span } => {
                if value.is_nullish() {
                    return Err(ScriptError::Runtime {
                        message: "Cannot destructure property of null or undefined".into(),
                        span: Some(*span),
                    });
                }
                let mut used_keys = Vec::new();
                for prop in props {
                    let key = self.eval_prop_key(&prop.key, env, this_val.clone(), host)?;
                    used_keys.push(key.clone());
                    let mut v = self.get_property(&value, &key, Some(prop.span))?;
                    if matches!(v, Value::Undefined)
                        && let Some(def) = &prop.default
                    {
                        v = self.eval_expr(def, env, this_val.clone(), host)?;
                    }
                    self.bind_pattern(&prop.value, v, kind, env, this_val.clone(), host)?;
                }
                if let Some(rest_pair) = rest {
                    let (rest_name, rspan) = (&rest_pair.0, &rest_pair.1);
                    let mut rest_obj = JsObject::new();
                    if let Value::Object(oid) = value {
                        let entries: Vec<(String, Value)> = self
                            .heap
                            .obj(oid)
                            .iter()
                            .filter(|(k, _)| !used_keys.iter().any(|u| u == k))
                            .map(|(k, v)| (k.to_owned(), v.clone()))
                            .collect();
                        for (k, v) in entries {
                            rest_obj.set(k, v, Some(*rspan))?;
                        }
                    }
                    let rest_val = Value::Object(self.heap.alloc_object(rest_obj)?);
                    self.heap
                        .env_define(target_env, rest_name.clone(), rest_val, mutable)?;
                }
                Ok(())
            }
        }
    }

    fn assign_pattern(
        &mut self,
        pattern: &Pattern,
        value: Value,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        match pattern {
            Pattern::Ident(name, span) => {
                if is_forbidden_global(name) {
                    return Err(ScriptError::ForbiddenGlobal {
                        name: name.clone(),
                        span: Some(*span),
                    });
                }
                self.heap.env_assign(env, name, value, Some(*span))
            }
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
                        v = self.eval_expr(def, env, this_val.clone(), host)?;
                    }
                    self.assign_pattern(&elem.pattern, v, env, this_val.clone(), host)?;
                }
                if let Some(rest_pair) = rest {
                    let tail = if elements.len() < items.len() {
                        items[elements.len()..].to_vec()
                    } else {
                        Vec::new()
                    };
                    let arr = Value::Array(self.heap.alloc_array(tail)?);
                    self.assign_pattern(&rest_pair.0, arr, env, this_val, host)?;
                }
                Ok(())
            }
            Pattern::Object { props, rest, span } => {
                if value.is_nullish() {
                    return Err(ScriptError::Runtime {
                        message: "Cannot destructure property of null or undefined".into(),
                        span: Some(*span),
                    });
                }
                let mut used_keys = Vec::new();
                for prop in props {
                    let key = self.eval_prop_key(&prop.key, env, this_val.clone(), host)?;
                    used_keys.push(key.clone());
                    let mut v = self.get_property(&value, &key, Some(prop.span))?;
                    if matches!(v, Value::Undefined)
                        && let Some(def) = &prop.default
                    {
                        v = self.eval_expr(def, env, this_val.clone(), host)?;
                    }
                    self.assign_pattern(&prop.value, v, env, this_val.clone(), host)?;
                }
                if let Some(rest_pair) = rest {
                    let (rest_name, rspan) = (&rest_pair.0, &rest_pair.1);
                    let mut rest_obj = JsObject::new();
                    if let Value::Object(oid) = value {
                        let entries: Vec<(String, Value)> = self
                            .heap
                            .obj(oid)
                            .iter()
                            .filter(|(k, _)| !used_keys.iter().any(|u| u == k))
                            .map(|(k, v)| (k.to_owned(), v.clone()))
                            .collect();
                        for (k, v) in entries {
                            rest_obj.set(k, v, Some(*rspan))?;
                        }
                    }
                    let rest_val = Value::Object(self.heap.alloc_object(rest_obj)?);
                    self.heap
                        .env_assign(env, rest_name, rest_val, Some(*rspan))?;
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
                let mut out = Vec::new();
                for ch in s.chars() {
                    self.step(host)?;
                    out.push(Value::String(self.heap.alloc_string(ch.to_string())?));
                }
                Ok(out)
            }
            _ => Err(ScriptError::Runtime {
                message: "value is not iterable".into(),
                span,
            }),
        }
    }

    fn eval_prop_key(
        &mut self,
        key: &PropKey,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        let (k, span) = match key {
            PropKey::Ident(s, sp) | PropKey::Str(s, sp) => (s.clone(), *sp),
            PropKey::Num(n, sp) => (format_js_number(*n), *sp),
            PropKey::Computed(expr, sp) => {
                let v = self.eval_expr(expr, env, this_val, host)?;
                (self.value_to_string(&v, host)?, *sp)
            }
        };
        if is_forbidden_property(&k) {
            return Err(ScriptError::ForbiddenProperty {
                name: k,
                span: Some(span),
            });
        }
        Ok(k)
    }

    fn eval_member_prop(
        &mut self,
        prop: &MemberProp,
        env: EnvId,
        this_val: Value,
        span: SourceSpan,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        let key = match prop {
            MemberProp::Ident(name, _) => name.clone(),
            MemberProp::Computed(expr) => {
                let v = self.eval_expr(expr, env, this_val, host)?;
                self.value_to_string(&v, host)?
            }
        };
        if is_forbidden_property(&key) {
            return Err(ScriptError::ForbiddenProperty {
                name: key,
                span: Some(span),
            });
        }
        Ok(key)
    }

    fn eval_expr(
        &mut self,
        expr: &Expr,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.step(host)?;
        match expr {
            Expr::Undefined(_) => Ok(Value::Undefined),
            Expr::Null(_) => Ok(Value::Null),
            Expr::Bool(b, _) => Ok(Value::Bool(*b)),
            Expr::Number(n, _) => Ok(Value::Number(*n)),
            Expr::String(s, _) => Ok(Value::String(self.heap.alloc_string(s.clone())?)),
            Expr::Regex { spec, span } => {
                let compiled = CompiledRegex::compile(&spec.0, &spec.1, Some(*span))?;
                Ok(Value::Regex(self.heap.alloc_regex(compiled)?))
            }
            Expr::Template { parts, .. } => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        TemplatePart::Literal(s) => out.push_str(s),
                        TemplatePart::Expr(e) => {
                            let v = self.eval_expr(e, env, this_val.clone(), host)?;
                            out.push_str(&self.value_to_string(&v, host)?);
                        }
                    }
                    if out.len() > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                }
                Ok(Value::String(self.heap.alloc_string(out)?))
            }
            Expr::Ident(name, span) => {
                if is_forbidden_global(name) {
                    return Err(ScriptError::ForbiddenGlobal {
                        name: name.clone(),
                        span: Some(*span),
                    });
                }
                if is_forbidden_property(name) {
                    return Err(ScriptError::ForbiddenProperty {
                        name: name.clone(),
                        span: Some(*span),
                    });
                }
                self.heap
                    .env_get(env, name)
                    .ok_or_else(|| ScriptError::Runtime {
                        message: format!("ReferenceError: `{name}` is not defined"),
                        span: Some(*span),
                    })
            }
            Expr::This(_) => Ok(this_val),
            Expr::Array { elements, span } => {
                let mut items = Vec::new();
                for elem in elements {
                    match elem {
                        ArrayElem::Hole => {
                            if items.len() >= self.limits.max_collection_len {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            items.push(Value::Undefined);
                        }
                        ArrayElem::Expr(e) => {
                            let v = self.eval_expr(e, env, this_val.clone(), host)?;
                            if items.len() >= self.limits.max_collection_len {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            items.push(v);
                        }
                        ArrayElem::Spread(e) => {
                            let v = self.eval_expr(e, env, this_val.clone(), host)?;
                            let spread = self.value_to_iterable(&v, Some(*span), host)?;
                            if items.len().saturating_add(spread.len())
                                > self.limits.max_collection_len
                            {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            items.extend(spread);
                        }
                    }
                }
                Ok(Value::Array(self.heap.alloc_array(items)?))
            }
            Expr::Object { props, .. } => {
                let mut obj = JsObject::new();
                for prop in props {
                    match prop {
                        ObjProp::KeyValue { key, value, span } => {
                            let k = self.eval_prop_key(key, env, this_val.clone(), host)?;
                            let v = self.eval_expr(value, env, this_val.clone(), host)?;
                            if obj.len() >= self.limits.max_collection_len && !obj.contains_key(&k)
                            {
                                return Err(ScriptError::CollectionLimitExceeded {
                                    limit: self.limits.max_collection_len,
                                });
                            }
                            obj.set(k, v, Some(*span))?;
                            if obj.key_bytes() > self.limits.max_heap_bytes {
                                return Err(ScriptError::HeapLimitExceeded {
                                    limit: self.limits.max_heap_bytes,
                                });
                            }
                        }
                        ObjProp::Spread(e, span) => {
                            let v = self.eval_expr(e, env, this_val.clone(), host)?;
                            if let Value::Object(src_id) = v {
                                let entries: Vec<(String, Value)> = self
                                    .heap
                                    .obj(src_id)
                                    .iter()
                                    .map(|(k, v)| (k.to_owned(), v.clone()))
                                    .collect();
                                for (k, val) in entries {
                                    if obj.len() >= self.limits.max_collection_len
                                        && !obj.contains_key(&k)
                                    {
                                        return Err(ScriptError::CollectionLimitExceeded {
                                            limit: self.limits.max_collection_len,
                                        });
                                    }
                                    obj.set(k, val, Some(*span))?;
                                    if obj.key_bytes() > self.limits.max_heap_bytes {
                                        return Err(ScriptError::HeapLimitExceeded {
                                            limit: self.limits.max_heap_bytes,
                                        });
                                    }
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
                    env,
                    captured_this: if decl.is_arrow { Some(this_val) } else { None },
                })?;
                Ok(Value::Closure(cid))
            }
            Expr::Await { expr, .. } => self.eval_expr(expr, env, this_val, host),
            Expr::Unary { op, expr, span } => {
                if *op == UnaryOp::Typeof
                    && let Expr::Ident(name, ispan) = expr.as_ref()
                {
                    if is_forbidden_global(name) {
                        return Err(ScriptError::ForbiddenGlobal {
                            name: name.clone(),
                            span: Some(*ispan),
                        });
                    }
                    let ty = self
                        .heap
                        .env_get(env, name)
                        .map_or("undefined", |v| v.type_of());
                    return Ok(Value::String(self.heap.alloc_string(ty)?));
                }
                if *op == UnaryOp::Delete {
                    if let Expr::Member {
                        object, property, ..
                    } = expr.as_ref()
                    {
                        let obj_val = self.eval_expr(object, env, this_val.clone(), host)?;
                        let key = self.eval_member_prop(property, env, this_val, *span, host)?;
                        let ok = match obj_val {
                            Value::Object(oid) => {
                                self.heap.obj_mut(oid).delete(&key, Some(*span))?
                            }
                            Value::Array(aid) => {
                                if let Ok(idx) = key.parse::<usize>()
                                    && idx < self.heap.arr(aid).len()
                                {
                                    self.heap.arr_mut(aid)[idx] = Value::Undefined;
                                }
                                true
                            }
                            _ => true,
                        };
                        return Ok(Value::Bool(ok));
                    }
                    return Ok(Value::Bool(true));
                }
                let val = self.eval_expr(expr, env, this_val, host)?;
                match op {
                    UnaryOp::Neg => Ok(Value::Number(-val.to_number())),
                    UnaryOp::Pos => Ok(Value::Number(val.to_number())),
                    UnaryOp::Not => Ok(Value::Bool(!val.is_truthy())),
                    UnaryOp::BitNot => Ok(Value::Number(f64::from(!to_int32(val.to_number())))),
                    UnaryOp::Typeof => Ok(Value::String(self.heap.alloc_string(val.type_of())?)),
                    UnaryOp::Void => Ok(Value::Undefined),
                    UnaryOp::Delete => unreachable!(),
                }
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
                        let old =
                            self.heap
                                .env_get(env, name)
                                .ok_or_else(|| ScriptError::Runtime {
                                    message: format!("ReferenceError: `{name}` is not defined"),
                                    span: Some(*ispan),
                                })?;
                        let old_n = old.to_number();
                        let new_n = old_n + delta;
                        self.heap
                            .env_assign(env, name, Value::Number(new_n), Some(*span))?;
                        Ok(Value::Number(if *prefix { new_n } else { old_n }))
                    }
                    Expr::Member {
                        object, property, ..
                    } => {
                        let obj = self.eval_expr(object, env, this_val.clone(), host)?;
                        let key = self.eval_member_prop(property, env, this_val, *span, host)?;
                        let old = self.get_property(&obj, &key, Some(*span))?;
                        let old_n = old.to_number();
                        let new_n = old_n + delta;
                        self.set_property(&obj, key, Value::Number(new_n), Some(*span))?;
                        Ok(Value::Number(if *prefix { new_n } else { old_n }))
                    }
                    _ => Err(ScriptError::Runtime {
                        message: "invalid update target".into(),
                        span: Some(*span),
                    }),
                }
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => {
                let lv = self.eval_expr(left, env, this_val.clone(), host)?;
                let rv = self.eval_expr(right, env, this_val, host)?;
                self.eval_binary(*op, lv, rv, Some(*span), host)
            }
            Expr::Logical {
                op, left, right, ..
            } => {
                let lv = self.eval_expr(left, env, this_val.clone(), host)?;
                match op {
                    LogicalOp::And => {
                        if lv.is_truthy() {
                            self.eval_expr(right, env, this_val, host)
                        } else {
                            Ok(lv)
                        }
                    }
                    LogicalOp::Or => {
                        if lv.is_truthy() {
                            Ok(lv)
                        } else {
                            self.eval_expr(right, env, this_val, host)
                        }
                    }
                    LogicalOp::Nullish => {
                        if lv.is_nullish() {
                            self.eval_expr(right, env, this_val, host)
                        } else {
                            Ok(lv)
                        }
                    }
                }
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                let cv = self.eval_expr(cond, env, this_val.clone(), host)?;
                if cv.is_truthy() {
                    self.eval_expr(then_expr, env, this_val, host)
                } else {
                    self.eval_expr(else_expr, env, this_val, host)
                }
            }
            Expr::Assign {
                op,
                target,
                value,
                span,
            } => self.eval_assign(*op, target, value, *span, env, this_val, host),
            Expr::Sequence { exprs, .. } => {
                let mut out = Value::Undefined;
                for e in exprs {
                    out = self.eval_expr(e, env, this_val.clone(), host)?;
                }
                Ok(out)
            }
            Expr::Member {
                object,
                property,
                optional,
                span,
            } => {
                let obj = self.eval_expr(object, env, this_val.clone(), host)?;
                if *optional && obj.is_nullish() {
                    return Ok(Value::Undefined);
                }
                let key = self.eval_member_prop(property, env, this_val, *span, host)?;
                self.get_property(&obj, &key, Some(*span))
            }
            Expr::Call {
                callee,
                args,
                optional,
                span,
            } => {
                let (recv, func) = self.eval_callee(callee, env, this_val.clone(), host)?;
                if *optional && func.is_nullish() {
                    return Ok(Value::Undefined);
                }
                let evaluated_args = self.eval_call_args(args, env, this_val, *span, host)?;
                self.call_value(func, recv, &evaluated_args, Some(*span), host)
            }
            Expr::New { callee, args, span } => {
                let func = self.eval_expr(callee, env, this_val.clone(), host)?;
                let evaluated_args = self.eval_call_args(args, env, this_val, *span, host)?;
                match func {
                    Value::Native(
                        nf @ (NativeFn::ErrorCtor(_)
                        | NativeFn::RegExpCtor
                        | NativeFn::ArrayCtor
                        | NativeFn::ObjectCtor
                        | NativeFn::StringCtor
                        | NativeFn::NumberCtor
                        | NativeFn::BooleanCtor),
                    ) => self.call_native(nf, Value::Undefined, &evaluated_args, Some(*span), host),
                    Value::Closure(cid) => {
                        let instance = Value::Object(self.heap.alloc_object(JsObject::new())?);
                        let ret = self.call_closure(
                            cid,
                            instance.clone(),
                            &evaluated_args,
                            Some(*span),
                            host,
                        )?;
                        if matches!(ret, Value::Object(_) | Value::Array(_) | Value::Closure(_)) {
                            Ok(ret)
                        } else {
                            Ok(instance)
                        }
                    }
                    _ => Err(ScriptError::Runtime {
                        message: "target is not a constructor".into(),
                        span: Some(*span),
                    }),
                }
            }
            Expr::OptionalChain { base, steps, .. } => {
                let mut cur = self.eval_expr(base, env, this_val.clone(), host)?;
                let mut recv = Value::Undefined;
                for step in steps {
                    match step {
                        ChainStep::Member {
                            property,
                            optional,
                            span,
                        } => {
                            if cur.is_nullish() {
                                if *optional {
                                    return Ok(Value::Undefined);
                                }
                                return Err(ScriptError::Runtime {
                                    message: "Cannot read properties of null or undefined".into(),
                                    span: Some(*span),
                                });
                            }
                            let key = self.eval_member_prop(
                                property,
                                env,
                                this_val.clone(),
                                *span,
                                host,
                            )?;
                            recv = cur.clone();
                            cur = self.get_property(&cur, &key, Some(*span))?;
                        }
                        ChainStep::Call {
                            args,
                            optional,
                            span,
                        } => {
                            if cur.is_nullish() {
                                if *optional {
                                    return Ok(Value::Undefined);
                                }
                                return Err(ScriptError::Runtime {
                                    message: "value is not a function".into(),
                                    span: Some(*span),
                                });
                            }
                            let evaluated =
                                self.eval_call_args(args, env, this_val.clone(), *span, host)?;
                            cur = self.call_value(cur, recv, &evaluated, Some(*span), host)?;
                            recv = Value::Undefined;
                        }
                    }
                }
                Ok(cur)
            }
        }
    }

    fn eval_callee(
        &mut self,
        callee: &Expr,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<(Value, Value), ScriptError> {
        if let Expr::Member {
            object,
            property,
            optional,
            span,
        } = callee
        {
            let obj = self.eval_expr(object, env, this_val.clone(), host)?;
            if *optional && obj.is_nullish() {
                return Ok((Value::Undefined, Value::Undefined));
            }
            let key = self.eval_member_prop(property, env, this_val, *span, host)?;
            let func = self.get_property(&obj, &key, Some(*span))?;
            Ok((obj, func))
        } else {
            let func = self.eval_expr(callee, env, this_val, host)?;
            Ok((Value::Undefined, func))
        }
    }

    fn eval_call_args(
        &mut self,
        args: &[CallArg],
        env: EnvId,
        this_val: Value,
        span: SourceSpan,
        host: &mut dyn HostBridge,
    ) -> Result<Vec<Value>, ScriptError> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            match arg {
                CallArg::Expr(e) => out.push(self.eval_expr(e, env, this_val.clone(), host)?),
                CallArg::Spread(e) => {
                    let v = self.eval_expr(e, env, this_val.clone(), host)?;
                    let spread = self.value_to_iterable(&v, Some(span), host)?;
                    if out.len().saturating_add(spread.len()) > self.limits.max_collection_len {
                        return Err(ScriptError::CollectionLimitExceeded {
                            limit: self.limits.max_collection_len,
                        });
                    }
                    out.extend(spread);
                }
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_assign(
        &mut self,
        op: AssignOp,
        target: &AssignTarget,
        value_expr: &Expr,
        span: SourceSpan,
        env: EnvId,
        this_val: Value,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        match target {
            AssignTarget::Pattern(pat) => {
                let val = self.eval_expr(value_expr, env, this_val.clone(), host)?;
                self.assign_pattern(pat, val.clone(), env, this_val, host)?;
                Ok(val)
            }
            AssignTarget::Ident(name, ispan) => {
                if op == AssignOp::Assign {
                    let val = self.eval_expr(value_expr, env, this_val, host)?;
                    self.heap.env_assign(env, name, val.clone(), Some(*ispan))?;
                    return Ok(val);
                }
                let old = self
                    .heap
                    .env_get(env, name)
                    .ok_or_else(|| ScriptError::Runtime {
                        message: format!("ReferenceError: `{name}` is not defined"),
                        span: Some(*ispan),
                    })?;
                let next = match op {
                    AssignOp::AndAssign => {
                        if !old.is_truthy() {
                            return Ok(old);
                        }
                        self.eval_expr(value_expr, env, this_val, host)?
                    }
                    AssignOp::OrAssign => {
                        if old.is_truthy() {
                            return Ok(old);
                        }
                        self.eval_expr(value_expr, env, this_val, host)?
                    }
                    AssignOp::NullishAssign => {
                        if !old.is_nullish() {
                            return Ok(old);
                        }
                        self.eval_expr(value_expr, env, this_val, host)?
                    }
                    other => {
                        let rv = self.eval_expr(value_expr, env, this_val, host)?;
                        self.eval_binary(assign_to_binop(other), old, rv, Some(span), host)?
                    }
                };
                self.heap
                    .env_assign(env, name, next.clone(), Some(*ispan))?;
                Ok(next)
            }
            AssignTarget::Member {
                object,
                property,
                span: mspan,
            } => {
                let obj = self.eval_expr(object, env, this_val.clone(), host)?;
                let key = self.eval_member_prop(property, env, this_val.clone(), *mspan, host)?;
                if op == AssignOp::Assign {
                    let val = self.eval_expr(value_expr, env, this_val, host)?;
                    self.set_property(&obj, key, val.clone(), Some(span))?;
                    return Ok(val);
                }
                let old = self.get_property(&obj, &key, Some(span))?;
                let next = match op {
                    AssignOp::AndAssign => {
                        if !old.is_truthy() {
                            return Ok(old);
                        }
                        self.eval_expr(value_expr, env, this_val, host)?
                    }
                    AssignOp::OrAssign => {
                        if old.is_truthy() {
                            return Ok(old);
                        }
                        self.eval_expr(value_expr, env, this_val, host)?
                    }
                    AssignOp::NullishAssign => {
                        if !old.is_nullish() {
                            return Ok(old);
                        }
                        self.eval_expr(value_expr, env, this_val, host)?
                    }
                    other => {
                        let rv = self.eval_expr(value_expr, env, this_val, host)?;
                        self.eval_binary(assign_to_binop(other), old, rv, Some(span), host)?
                    }
                };
                self.set_property(&obj, key, next.clone(), Some(span))?;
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
            BinOp::Add => {
                if matches!(left, Value::String(_)) || matches!(right, Value::String(_)) {
                    let ls = self.value_to_string(&left, host)?;
                    let rs = self.value_to_string(&right, host)?;
                    if ls.len().saturating_add(rs.len()) > self.limits.max_string_bytes {
                        return Err(ScriptError::StringLimitExceeded {
                            limit: self.limits.max_string_bytes,
                        });
                    }
                    let mut out = String::with_capacity(ls.len() + rs.len());
                    out.push_str(&ls);
                    out.push_str(&rs);
                    Ok(Value::String(self.heap.alloc_string(out)?))
                } else {
                    Ok(Value::Number(left.to_number() + right.to_number()))
                }
            }
            BinOp::Sub => Ok(Value::Number(left.to_number() - right.to_number())),
            BinOp::Mul => Ok(Value::Number(left.to_number() * right.to_number())),
            BinOp::Div => Ok(Value::Number(left.to_number() / right.to_number())),
            BinOp::Mod => Ok(Value::Number(left.to_number() % right.to_number())),
            BinOp::Pow => Ok(Value::Number(left.to_number().powf(right.to_number()))),
            BinOp::StrictEq => Ok(Value::Bool(left.strict_eq(&right))),
            BinOp::StrictNeq => Ok(Value::Bool(!left.strict_eq(&right))),
            BinOp::Eq => Ok(Value::Bool(left.abstract_eq(&right))),
            BinOp::Neq => Ok(Value::Bool(!left.abstract_eq(&right))),
            BinOp::Lt => Ok(Value::Bool(compare_values(
                &left,
                &right,
                |a, b| a < b,
                |a, b| a < b,
            ))),
            BinOp::Lte => Ok(Value::Bool(compare_values(
                &left,
                &right,
                |a, b| a <= b,
                |a, b| a <= b,
            ))),
            BinOp::Gt => Ok(Value::Bool(compare_values(
                &left,
                &right,
                |a, b| a > b,
                |a, b| a > b,
            ))),
            BinOp::Gte => Ok(Value::Bool(compare_values(
                &left,
                &right,
                |a, b| a >= b,
                |a, b| a >= b,
            ))),
            BinOp::BitAnd => Ok(Value::Number(f64::from(
                to_int32(left.to_number()) & to_int32(right.to_number()),
            ))),
            BinOp::BitOr => Ok(Value::Number(f64::from(
                to_int32(left.to_number()) | to_int32(right.to_number()),
            ))),
            BinOp::BitXor => Ok(Value::Number(f64::from(
                to_int32(left.to_number()) ^ to_int32(right.to_number()),
            ))),
            BinOp::Shl => {
                let shift = to_uint32(right.to_number()) & 0x1F;
                Ok(Value::Number(f64::from(
                    to_int32(left.to_number()).wrapping_shl(shift),
                )))
            }
            BinOp::Shr => {
                let shift = to_uint32(right.to_number()) & 0x1F;
                Ok(Value::Number(f64::from(
                    to_int32(left.to_number()).wrapping_shr(shift),
                )))
            }
            BinOp::Ushr => {
                let shift = to_uint32(right.to_number()) & 0x1F;
                Ok(Value::Number(f64::from(
                    to_uint32(left.to_number()).wrapping_shr(shift),
                )))
            }
            BinOp::In => {
                let key = self.value_to_string(&left, host)?;
                if is_forbidden_property(&key) {
                    return Err(ScriptError::ForbiddenProperty { name: key, span });
                }
                let hit = match right {
                    Value::Object(oid) => self.heap.obj(oid).contains_key(&key),
                    Value::Array(aid) => {
                        key == "length"
                            || key
                                .parse::<usize>()
                                .is_ok_and(|i| i < self.heap.arr(aid).len())
                    }
                    _ => {
                        return Err(ScriptError::Runtime {
                            message: "right-hand side of `in` must be an object".into(),
                            span,
                        });
                    }
                };
                Ok(Value::Bool(hit))
            }
            BinOp::Instanceof => {
                let hit = match (&left, &right) {
                    (Value::Array(_), Value::Native(NativeFn::ArrayCtor)) => true,
                    (Value::Regex(_), Value::Native(NativeFn::RegExpCtor)) => true,
                    (Value::Object(oid), Value::Native(NativeFn::ErrorCtor(kind))) => {
                        let obj = self.heap.obj(*oid);
                        obj.error_tag
                            && (*kind == "Error"
                                || matches!(obj.get("name"), Some(Value::String(s)) if s.as_ref() == *kind))
                    }
                    (Value::Object(_) | Value::Array(_), Value::Native(NativeFn::ObjectCtor)) => {
                        true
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
            _ => Err(ScriptError::Runtime {
                message: "value is not a function".into(),
                span,
            }),
        }
    }

    pub(super) fn call_closure(
        &mut self,
        cid: ClosureId,
        this_val: Value,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        self.call_depth += 1;
        if self.call_depth > self.limits.max_call_depth {
            self.call_depth -= 1;
            return Err(ScriptError::CallDepthExceeded {
                limit: self.limits.max_call_depth,
            });
        }
        let result = self.call_closure_inner(cid, this_val, args, span, host);
        self.call_depth -= 1;
        result
    }

    fn call_closure_inner(
        &mut self,
        cid: ClosureId,
        this_val: Value,
        args: &[Value],
        _span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let closure = self.heap.closure(cid).clone();
        let effective_this = if closure.decl.is_arrow {
            closure.captured_this.unwrap_or(Value::Undefined)
        } else {
            this_val
        };
        let fn_env = self.heap.alloc_env(Some(closure.env), true)?;
        let res = self.eval_closure_body(cid, &closure.decl, fn_env, effective_this, args, host);
        self.heap.release_env_if_unescaped(fn_env);
        res
    }

    fn eval_closure_body(
        &mut self,
        cid: ClosureId,
        decl: &FnDecl,
        fn_env: EnvId,
        effective_this: Value,
        args: &[Value],
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        if let Some(ref name) = decl.name
            && !decl.is_arrow
        {
            self.heap
                .env_define(fn_env, name.clone(), Value::Closure(cid), false)?;
        }

        for (i, param) in decl.params.iter().enumerate() {
            if param.is_rest {
                let rest_slice = if i < args.len() {
                    args[i..].to_vec()
                } else {
                    Vec::new()
                };
                let arr = Value::Array(self.heap.alloc_array(rest_slice)?);
                self.bind_pattern(
                    &param.pattern,
                    arr,
                    VarKind::Let,
                    fn_env,
                    effective_this.clone(),
                    host,
                )?;
                break;
            }
            let mut val = args.get(i).cloned().unwrap_or(Value::Undefined);
            if matches!(val, Value::Undefined)
                && let Some(def) = &param.default
            {
                val = self.eval_expr(def, fn_env, effective_this.clone(), host)?;
            }
            self.bind_pattern(
                &param.pattern,
                val,
                VarKind::Let,
                fn_env,
                effective_this.clone(),
                host,
            )?;
        }

        match &decl.body {
            FnBody::Expr(expr) => self.eval_expr(expr, fn_env, effective_this, host),
            FnBody::Block(stmts) => match self.eval_stmts(stmts, fn_env, effective_this, host)? {
                Flow::Return(v) => Ok(v),
                Flow::Normal(_) => Ok(Value::Undefined),
                Flow::Break(_) | Flow::Continue(_) => Err(ScriptError::Runtime {
                    message: "illegal break or continue statement".into(),
                    span: Some(decl.span),
                }),
            },
        }
    }

    fn get_property(
        &mut self,
        target: &Value,
        key: &str,
        span: Option<SourceSpan>,
    ) -> Result<Value, ScriptError> {
        if is_forbidden_property(key) {
            return Err(ScriptError::ForbiddenProperty {
                name: key.to_owned(),
                span,
            });
        }
        match target {
            Value::Undefined | Value::Null => Err(ScriptError::Runtime {
                message: format!("Cannot read property `{key}` of null or undefined"),
                span,
            }),
            Value::Object(oid) => {
                if let Some(val) = self.heap.obj(*oid).get(key) {
                    return Ok(val.clone());
                }
                Ok(match key {
                    "toString" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ToString)),
                    "valueOf" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ValueOf)),
                    "hasOwnProperty" => {
                        Value::Native(NativeFn::ObjectMethod(ObjectOp::HasOwnProperty))
                    }
                    _ => Value::Undefined,
                })
            }
            Value::Array(aid) => {
                if key == "length" {
                    return Ok(Value::Number(self.heap.arr(*aid).len() as f64));
                }
                if let Ok(idx) = key.parse::<usize>() {
                    return Ok(self
                        .heap
                        .arr(*aid)
                        .get(idx)
                        .cloned()
                        .unwrap_or(Value::Undefined));
                }
                Ok(match key {
                    "push" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Push)),
                    "pop" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Pop)),
                    "shift" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Shift)),
                    "unshift" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Unshift)),
                    "slice" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Slice)),
                    "splice" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Splice)),
                    "concat" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Concat)),
                    "join" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Join)),
                    "includes" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Includes)),
                    "indexOf" => Value::Native(NativeFn::ArrayMethod(ArrayOp::IndexOf)),
                    "lastIndexOf" => Value::Native(NativeFn::ArrayMethod(ArrayOp::LastIndexOf)),
                    "at" => Value::Native(NativeFn::ArrayMethod(ArrayOp::At)),
                    "reverse" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Reverse)),
                    "flat" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Flat)),
                    "flatMap" => Value::Native(NativeFn::ArrayMethod(ArrayOp::FlatMap)),
                    "map" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Map)),
                    "filter" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Filter)),
                    "reduce" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Reduce)),
                    "reduceRight" => Value::Native(NativeFn::ArrayMethod(ArrayOp::ReduceRight)),
                    "find" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Find)),
                    "findIndex" => Value::Native(NativeFn::ArrayMethod(ArrayOp::FindIndex)),
                    "some" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Some)),
                    "every" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Every)),
                    "forEach" => Value::Native(NativeFn::ArrayMethod(ArrayOp::ForEach)),
                    "sort" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Sort)),
                    "fill" => Value::Native(NativeFn::ArrayMethod(ArrayOp::Fill)),
                    "toString" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ToString)),
                    _ => Value::Undefined,
                })
            }
            Value::String(s) => {
                if key == "length" {
                    return Ok(Value::Number(s.encode_utf16().count() as f64));
                }
                if let Ok(idx) = key.parse::<usize>() {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    if idx < units.len() {
                        let ch = String::from_utf16_lossy(&units[idx..idx + 1]);
                        return Ok(Value::String(self.heap.alloc_string(ch)?));
                    }
                    return Ok(Value::Undefined);
                }
                Ok(match key {
                    "trim" => Value::Native(NativeFn::StringMethod(StringOp::Trim)),
                    "trimStart" | "trimLeft" => {
                        Value::Native(NativeFn::StringMethod(StringOp::TrimStart))
                    }
                    "trimEnd" | "trimRight" => {
                        Value::Native(NativeFn::StringMethod(StringOp::TrimEnd))
                    }
                    "toLowerCase" => Value::Native(NativeFn::StringMethod(StringOp::ToLowerCase)),
                    "toUpperCase" => Value::Native(NativeFn::StringMethod(StringOp::ToUpperCase)),
                    "slice" => Value::Native(NativeFn::StringMethod(StringOp::Slice)),
                    "substring" => Value::Native(NativeFn::StringMethod(StringOp::Substring)),
                    "split" => Value::Native(NativeFn::StringMethod(StringOp::Split)),
                    "includes" => Value::Native(NativeFn::StringMethod(StringOp::Includes)),
                    "startsWith" => Value::Native(NativeFn::StringMethod(StringOp::StartsWith)),
                    "endsWith" => Value::Native(NativeFn::StringMethod(StringOp::EndsWith)),
                    "indexOf" => Value::Native(NativeFn::StringMethod(StringOp::IndexOf)),
                    "lastIndexOf" => Value::Native(NativeFn::StringMethod(StringOp::LastIndexOf)),
                    "replace" => Value::Native(NativeFn::StringMethod(StringOp::Replace)),
                    "replaceAll" => Value::Native(NativeFn::StringMethod(StringOp::ReplaceAll)),
                    "match" => Value::Native(NativeFn::StringMethod(StringOp::Match)),
                    "search" => Value::Native(NativeFn::StringMethod(StringOp::Search)),
                    "repeat" => Value::Native(NativeFn::StringMethod(StringOp::Repeat)),
                    "padStart" => Value::Native(NativeFn::StringMethod(StringOp::PadStart)),
                    "padEnd" => Value::Native(NativeFn::StringMethod(StringOp::PadEnd)),
                    "concat" => Value::Native(NativeFn::StringMethod(StringOp::Concat)),
                    "charAt" => Value::Native(NativeFn::StringMethod(StringOp::CharAt)),
                    "charCodeAt" => Value::Native(NativeFn::StringMethod(StringOp::CharCodeAt)),
                    "at" => Value::Native(NativeFn::StringMethod(StringOp::At)),
                    "toString" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ToString)),
                    _ => Value::Undefined,
                })
            }
            Value::Number(_) => Ok(match key {
                "toFixed" => Value::Native(NativeFn::NumberMethod(NumberOp::Fixed)),
                "toString" => Value::Native(NativeFn::NumberMethod(NumberOp::RadixString)),
                "toPrecision" => Value::Native(NativeFn::NumberMethod(NumberOp::Precision)),
                "valueOf" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ValueOf)),
                _ => Value::Undefined,
            }),
            Value::Bool(_) => Ok(match key {
                "toString" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ToString)),
                "valueOf" => Value::Native(NativeFn::ObjectMethod(ObjectOp::ValueOf)),
                _ => Value::Undefined,
            }),
            Value::Regex(re) => match key {
                "source" => Ok(Value::String(self.heap.alloc_string(re.pattern.clone())?)),
                "flags" => Ok(Value::String(self.heap.alloc_string(re.flags.clone())?)),
                "global" => Ok(Value::Bool(re.global)),
                "ignoreCase" => Ok(Value::Bool(re.ignore_case)),
                "multiline" => Ok(Value::Bool(re.multiline)),
                "dotAll" => Ok(Value::Bool(re.dot_all)),
                "test" => Ok(Value::Native(NativeFn::RegexMethod(RegexOp::Test))),
                "exec" => Ok(Value::Native(NativeFn::RegexMethod(RegexOp::Exec))),
                _ => Ok(Value::Undefined),
            },
            Value::Native(NativeFn::ArrayCtor) => Ok(match key {
                "isArray" => Value::Native(NativeFn::ArrayIsArray),
                "from" => Value::Native(NativeFn::ArrayFrom),
                "of" => Value::Native(NativeFn::ArrayOf),
                _ => Value::Undefined,
            }),
            Value::Native(NativeFn::ObjectCtor) => Ok(match key {
                "keys" => Value::Native(NativeFn::ObjectKeys),
                "values" => Value::Native(NativeFn::ObjectValues),
                "entries" => Value::Native(NativeFn::ObjectEntries),
                "assign" => Value::Native(NativeFn::ObjectAssign),
                "fromEntries" => Value::Native(NativeFn::ObjectFromEntries),
                "hasOwn" => Value::Native(NativeFn::ObjectHasOwn),
                "freeze" => Value::Native(NativeFn::ObjectFreeze),
                _ => Value::Undefined,
            }),
            Value::Native(NativeFn::StringCtor) => Ok(match key {
                "fromCharCode" => Value::Native(NativeFn::StringFromCharCode),
                _ => Value::Undefined,
            }),
            Value::Native(NativeFn::NumberCtor) => Ok(match key {
                "isFinite" => Value::Native(NativeFn::NumberIsFinite),
                "isNaN" => Value::Native(NativeFn::NumberIsNaN),
                "isInteger" => Value::Native(NativeFn::NumberIsInteger),
                "isSafeInteger" => Value::Native(NativeFn::NumberIsSafeInteger),
                "parseInt" => Value::Native(NativeFn::ParseInt),
                "parseFloat" => Value::Native(NativeFn::ParseFloat),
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
                "abs" => Value::Native(NativeFn::Math(MathOp::Abs)),
                "ceil" => Value::Native(NativeFn::Math(MathOp::Ceil)),
                "floor" => Value::Native(NativeFn::Math(MathOp::Floor)),
                "round" => Value::Native(NativeFn::Math(MathOp::Round)),
                "trunc" => Value::Native(NativeFn::Math(MathOp::Trunc)),
                "min" => Value::Native(NativeFn::Math(MathOp::Min)),
                "max" => Value::Native(NativeFn::Math(MathOp::Max)),
                "pow" => Value::Native(NativeFn::Math(MathOp::Pow)),
                "sqrt" => Value::Native(NativeFn::Math(MathOp::Sqrt)),
                "cbrt" => Value::Native(NativeFn::Math(MathOp::Cbrt)),
                "sign" => Value::Native(NativeFn::Math(MathOp::Sign)),
                "clz32" => Value::Native(NativeFn::Math(MathOp::Clz32)),
                "imul" => Value::Native(NativeFn::Math(MathOp::Imul)),
                "log" => Value::Native(NativeFn::Math(MathOp::Log)),
                "log2" => Value::Native(NativeFn::Math(MathOp::Log2)),
                "log10" => Value::Native(NativeFn::Math(MathOp::Log10)),
                "exp" => Value::Native(NativeFn::Math(MathOp::Exp)),
                "sin" => Value::Native(NativeFn::Math(MathOp::Sin)),
                "cos" => Value::Native(NativeFn::Math(MathOp::Cos)),
                "tan" => Value::Native(NativeFn::Math(MathOp::Tan)),
                "asin" => Value::Native(NativeFn::Math(MathOp::Asin)),
                "acos" => Value::Native(NativeFn::Math(MathOp::Acos)),
                "atan" => Value::Native(NativeFn::Math(MathOp::Atan)),
                "atan2" => Value::Native(NativeFn::Math(MathOp::Atan2)),
                "hypot" => Value::Native(NativeFn::Math(MathOp::Hypot)),
                _ => Value::Undefined,
            }),
            Value::Namespace(BuiltinNamespace::Json) => Ok(match key {
                "parse" => Value::Native(NativeFn::JsonParse),
                "stringify" => Value::Native(NativeFn::JsonStringify),
                _ => Value::Undefined,
            }),
            Value::Element(eid) => {
                let elem = self.heap.element(*eid).clone();
                match key {
                    "role" | "type" => Ok(Value::String(self.heap.alloc_string(elem.kind.role())?)),
                    "props" => Ok(Value::Object(elem.props)),
                    _ => Ok(self
                        .heap
                        .obj(elem.props)
                        .get(key)
                        .cloned()
                        .unwrap_or(Value::Undefined)),
                }
            }
            Value::Closure(_) | Value::Native(_) => Ok(Value::Undefined),
        }
    }

    fn set_property(
        &mut self,
        target: &Value,
        key: String,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<(), ScriptError> {
        if is_forbidden_property(&key) {
            return Err(ScriptError::ForbiddenProperty { name: key, span });
        }
        match target {
            Value::Object(oid) => self.heap.obj_set(*oid, key, value, span),
            Value::Array(aid) => {
                if key == "length" {
                    let n = value.to_number();
                    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 {
                        return Err(ScriptError::Runtime {
                            message: "Invalid array length".into(),
                            span,
                        });
                    }
                    let new_len = n as usize;
                    if new_len > self.limits.max_collection_len {
                        return Err(ScriptError::CollectionLimitExceeded {
                            limit: self.limits.max_collection_len,
                        });
                    }
                    let cur = self.heap.arr(*aid).len();
                    if new_len > cur {
                        self.heap.charge_bytes((new_len - cur).saturating_mul(32))?;
                    }
                    self.heap.arr_mut(*aid).resize(new_len, Value::Undefined);
                    return Ok(());
                }
                if let Ok(idx) = key.parse::<usize>() {
                    return self.heap.arr_set_index(*aid, idx, value);
                }
                Err(ScriptError::Runtime {
                    message: format!("cannot set non-index property `{key}` on array"),
                    span,
                })
            }
            _ => Err(ScriptError::Runtime {
                message: format!("cannot set property `{key}` on primitive or non-object"),
                span,
            }),
        }
    }

    pub(super) fn value_to_string(
        &mut self,
        val: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        let mut seen = std::collections::HashSet::new();
        self.value_to_string_inner(val, &mut seen, host)
    }

    pub(super) fn join_array(
        &mut self,
        aid: crate::value::ArrId,
        sep: &str,
        seen: &mut std::collections::HashSet<crate::value::ArrId>,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        if !seen.insert(aid) {
            return Ok(String::new());
        }
        if seen.len() > 32 {
            seen.remove(&aid);
            return Err(ScriptError::CallDepthExceeded { limit: 32 });
        }
        let items = self.heap.arr(aid).to_vec();
        let mut out = String::new();
        for (i, item) in items.iter().enumerate() {
            self.step(host)?;
            if i > 0 {
                out.push_str(sep);
            }
            if !item.is_nullish() {
                out.push_str(&self.value_to_string_inner(item, seen, host)?);
            }
            if out.len() > self.limits.max_string_bytes {
                seen.remove(&aid);
                return Err(ScriptError::StringLimitExceeded {
                    limit: self.limits.max_string_bytes,
                });
            }
        }
        seen.remove(&aid);
        Ok(out)
    }

    fn value_to_string_inner(
        &mut self,
        val: &Value,
        seen: &mut std::collections::HashSet<crate::value::ArrId>,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        Ok(match val {
            Value::Undefined => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(true) => "true".into(),
            Value::Bool(false) => "false".into(),
            Value::Number(n) => format_js_number(*n),
            Value::String(s) => s.to_string(),
            Value::Array(aid) => self.join_array(*aid, ",", seen, host)?,
            Value::Object(oid) => {
                let obj = self.heap.obj(*oid);
                if obj.error_tag {
                    let name = match obj.get("name") {
                        Some(Value::String(s)) => s.as_ref(),
                        _ => "Error",
                    };
                    let msg = match obj.get("message") {
                        Some(Value::String(s)) => s.as_ref(),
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
        })
    }

    fn format_thrown_value(
        &mut self,
        val: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        self.value_to_string(val, host)
    }

    fn error_to_js_value(&mut self, err: &ScriptError) -> Result<Value, ScriptError> {
        let mut obj = JsObject::new();
        obj.error_tag = true;
        let (name, msg) = match err {
            ScriptError::Thrown { message } => ("Error", message.clone()),
            ScriptError::Runtime { message, .. } => ("TypeError", message.clone()),
            other => ("Error", other.to_string()),
        };
        obj.set(
            "name".into(),
            Value::String(self.heap.alloc_string(name)?),
            None,
        )?;
        obj.set(
            "message".into(),
            Value::String(self.heap.alloc_string(msg)?),
            None,
        )?;
        Ok(Value::Object(self.heap.alloc_object(obj)?))
    }
}

fn assign_to_binop(op: AssignOp) -> BinOp {
    match op {
        AssignOp::AddAssign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::ModAssign => BinOp::Mod,
        AssignOp::PowAssign => BinOp::Pow,
        AssignOp::ShlAssign => BinOp::Shl,
        AssignOp::ShrAssign => BinOp::Shr,
        AssignOp::UshrAssign => BinOp::Ushr,
        AssignOp::BitAndAssign => BinOp::BitAnd,
        AssignOp::BitOrAssign => BinOp::BitOr,
        AssignOp::BitXorAssign => BinOp::BitXor,
        AssignOp::Assign | AssignOp::AndAssign | AssignOp::OrAssign | AssignOp::NullishAssign => {
            unreachable!()
        }
    }
}

fn compare_values(
    left: &Value,
    right: &Value,
    cmp_num: impl FnOnce(f64, f64) -> bool,
    cmp_str: impl FnOnce(&str, &str) -> bool,
) -> bool {
    match (left, right) {
        (Value::String(a), Value::String(b)) => cmp_str(a, b),
        _ => {
            let a = left.to_number();
            let b = right.to_number();
            if a.is_nan() || b.is_nan() {
                false
            } else {
                cmp_num(a, b)
            }
        }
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
        Stmt::Empty
        | Stmt::Block(_)
        | Stmt::Var(VarKind::Var, _)
        | Stmt::Expr(_)
        | Stmt::For(_)
        | Stmt::ForOf(_)
        | Stmt::ForIn(_)
        | Stmt::Switch(_)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Return(_)
        | Stmt::Throw(_)
        | Stmt::Try(_) => false,
    }
}

fn collect_pat_names(pat: &Pattern, out: &mut Vec<String>) {
    match pat {
        Pattern::Ident(name, _) => out.push(name.clone()),
        Pattern::Array { elements, rest, .. } => {
            for elem in elements.iter().flatten() {
                collect_pat_names(&elem.pattern, out);
            }
            if let Some(rest_pair) = rest {
                collect_pat_names(&rest_pair.0, out);
            }
        }
        Pattern::Object { props, rest, .. } => {
            for prop in props {
                collect_pat_names(&prop.value, out);
            }
            if let Some(rest_pair) = rest {
                out.push(rest_pair.0.clone());
            }
        }
    }
}
