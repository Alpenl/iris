//! Zero-execution static sandbox validator and export inventory extractor.
use crate::{
    ast::{
        ArrayElem, AssignTarget, CallArg, ChainStep, ExportDecl, ExportDefault, Expr, FnBody,
        FnDecl, ForEachLeft, ForInit, MemberProp, ModuleItem, ObjProp, Pattern, Program, PropKey,
        Stmt, TemplatePart, VarDeclarator,
    },
    error::{ScriptError, SourceSpan},
    types::{EntryExport, StaticHostUsage},
};
use std::collections::BTreeSet;

const MAX_VALIDATE_DEPTH: usize = 96;

pub(crate) fn is_forbidden_global(name: &str) -> bool {
    matches!(
        name,
        "Deno"
            | "process"
            | "require"
            | "globalThis"
            | "window"
            | "self"
            | "fetch"
            | "WebSocket"
            | "Worker"
            | "eval"
            | "Function"
            | "Proxy"
            | "Reflect"
            | "SharedArrayBuffer"
            | "Atomics"
            | "WebAssembly"
    )
}

#[inline]
pub(crate) fn is_forbidden_property(name: &str) -> bool {
    matches!(name.as_bytes().first(), Some(b'_' | b'p' | b'c'))
        && matches!(
            name,
            "__proto__"
                | "prototype"
                | "constructor"
                | "__defineGetter__"
                | "__defineSetter__"
                | "__lookupGetter__"
                | "__lookupSetter__"
        )
}

pub(crate) struct ValidationSummary {
    pub entry_exports: Vec<EntryExport>,
    pub export_names: Vec<String>,
    pub host_usage: StaticHostUsage,
}

fn static_str(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::String(s, _) => Some(s.as_str()),
        Expr::Template { parts, .. } => match parts.as_slice() {
            [TemplatePart::Literal(s)] => Some(s.as_str()),
            _ => None,
        },
        _ => None,
    }
}

fn member_name(prop: &MemberProp) -> Option<&str> {
    match prop {
        MemberProp::Ident(name, _) => Some(name.as_ref()),
        MemberProp::Computed(expr) => static_str(expr),
    }
}

fn is_media_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Ident(name, _) => name.as_ref() == "media",
        Expr::Member { property, .. } => member_name(property) == Some("media"),
        Expr::OptionalChain { steps, .. } => matches!(
            steps.last(),
            Some(ChainStep::Member { property, .. }) if member_name(property) == Some("media")
        ),
        _ => false,
    }
}

fn record_method_call(usage: &mut StaticHostUsage, method: Option<&str>, media_receiver: bool) {
    match method {
        Some("toast") => usage.notifications = true,
        Some("get" | "set" | "update") if media_receiver => usage.read_state = true,
        _ => {}
    }
}

fn record_chain_call(usage: &mut StaticHostUsage, base: &Expr, prefix: &[ChainStep]) {
    if let Some(ChainStep::Member { property, .. }) = prefix.last() {
        let media_rx = if prefix.len() >= 2 {
            matches!(
                &prefix[prefix.len() - 2],
                ChainStep::Member { property: prev, .. } if member_name(prev) == Some("media")
            )
        } else {
            is_media_expr(base)
        };
        record_method_call(usage, member_name(property), media_rx);
    }
}

fn record_callee_expr(usage: &mut StaticHostUsage, callee: &Expr) {
    match callee {
        Expr::Member {
            object, property, ..
        } => record_method_call(usage, member_name(property), is_media_expr(object)),
        Expr::OptionalChain { base, steps, .. } => record_chain_call(usage, base, steps),
        _ => {}
    }
}

fn check_depth(depth: usize, span: SourceSpan) -> Result<(), ScriptError> {
    if depth > MAX_VALIDATE_DEPTH {
        Err(ScriptError::syntax(
            "AST nesting depth exceeds validation limit",
            span,
        ))
    } else {
        Ok(())
    }
}

fn check_prop(name: &str, span: SourceSpan) -> Result<(), ScriptError> {
    if is_forbidden_property(name) {
        Err(ScriptError::forbidden_prop(name, Some(span)))
    } else {
        Ok(())
    }
}

fn check_ident(name: &str, span: SourceSpan) -> Result<(), ScriptError> {
    if is_forbidden_global(name) {
        return Err(ScriptError::forbidden_global(name, Some(span)));
    }
    check_prop(name, span)
}

pub(crate) fn validate_program(program: &Program) -> Result<ValidationSummary, ScriptError> {
    let (mut exports, mut entries) = (BTreeSet::new(), BTreeSet::new());
    let mut v = Validator(StaticHostUsage::default());
    let mut reg = |name: &str, span: SourceSpan| -> Result<(), ScriptError> {
        if !exports.insert(name.to_owned()) {
            return Err(ScriptError::syntax(
                format!("duplicate export `{name}`"),
                span,
            ));
        }
        if let Some(entry) = EntryExport::from_name(name) {
            entries.insert(entry);
        }
        Ok(())
    };
    for item in &program.body {
        match item {
            ModuleItem::Stmt(stmt) => v.stmt(stmt, 0)?,
            ModuleItem::ExportDecl(ExportDecl::Var(_, decls)) => {
                for decl in decls {
                    v.decl(decl, 0)?;
                    for_each_pat_ident(&decl.pattern, &mut reg)?;
                }
            }
            ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                v.func(func, 0)?;
                if let Some(name) = &func.name {
                    reg(name, func.span)?;
                }
            }
            ModuleItem::ExportDefault(ExportDefault::Fn(func)) => {
                v.func(func, 0)?;
                reg("default", func.span)?;
            }
            ModuleItem::ExportDefault(ExportDefault::Expr(expr, span)) => {
                v.expr(expr, 0)?;
                reg("default", *span)?;
            }
            ModuleItem::ExportNamed(specs) => {
                for s in specs {
                    check_ident(&s.local, s.span)?;
                    check_prop(&s.exported, s.span)?;
                    reg(&s.exported, s.span)?;
                }
            }
        }
    }
    Ok(ValidationSummary {
        entry_exports: entries.into_iter().collect(),
        export_names: exports.into_iter().collect(),
        host_usage: v.0,
    })
}

fn for_each_pat_ident(
    pat: &Pattern,
    f: &mut impl FnMut(&str, SourceSpan) -> Result<(), ScriptError>,
) -> Result<(), ScriptError> {
    match pat {
        Pattern::Ident(name, span) => f(name, *span),
        Pattern::Array { elements, rest, .. } => {
            for e in elements.iter().flatten() {
                for_each_pat_ident(&e.pattern, f)?;
            }
            rest.as_deref()
                .map_or(Ok(()), |(p, _)| for_each_pat_ident(p, f))
        }
        Pattern::Object { props, rest, .. } => {
            for p in props {
                for_each_pat_ident(&p.value, f)?;
            }
            rest.as_deref().map_or(Ok(()), |(name, s)| f(name, *s))
        }
    }
}

struct Validator(StaticHostUsage);

impl Validator {
    fn computed(&mut self, expr: &Expr, span: SourceSpan, d: usize) -> Result<(), ScriptError> {
        if let Some(s) = static_str(expr) {
            check_prop(s, span)?;
        }
        self.expr(expr, d + 1)
    }

    fn prop_key(&mut self, key: &PropKey, d: usize) -> Result<(), ScriptError> {
        match key {
            PropKey::Ident(name, s) | PropKey::Str(name, s) => check_prop(name, *s),
            PropKey::Num(_, _) => Ok(()),
            PropKey::Computed(expr, s) => self.computed(expr, *s, d),
        }
    }

    fn member_prop(
        &mut self,
        p: &MemberProp,
        span: SourceSpan,
        d: usize,
    ) -> Result<(), ScriptError> {
        match p {
            MemberProp::Ident(name, s) => check_prop(name, *s),
            MemberProp::Computed(expr) => self.computed(expr, span, d),
        }
    }

    fn pattern(&mut self, pat: &Pattern, d: usize) -> Result<(), ScriptError> {
        match pat {
            Pattern::Ident(name, span) => {
                check_depth(d, *span)?;
                check_ident(name, *span)
            }
            Pattern::Array {
                elements,
                rest,
                span,
            } => {
                check_depth(d, *span)?;
                for e in elements.iter().flatten() {
                    self.pattern(&e.pattern, d + 1)?;
                    if let Some(def) = &e.default {
                        self.expr(def, d + 1)?;
                    }
                }
                rest.as_deref()
                    .map_or(Ok(()), |(p, _)| self.pattern(p, d + 1))
            }
            Pattern::Object { props, rest, span } => {
                check_depth(d, *span)?;
                for p in props {
                    self.prop_key(&p.key, d + 1)?;
                    self.pattern(&p.value, d + 1)?;
                    if let Some(def) = &p.default {
                        self.expr(def, d + 1)?;
                    }
                }
                rest.as_deref()
                    .map_or(Ok(()), |(name, s)| check_ident(name, *s))
            }
        }
    }

    fn decl(&mut self, decl: &VarDeclarator, d: usize) -> Result<(), ScriptError> {
        self.pattern(&decl.pattern, d + 1)?;
        decl.init.as_ref().map_or(Ok(()), |e| self.expr(e, d + 1))
    }

    fn func(&mut self, func: &FnDecl, d: usize) -> Result<(), ScriptError> {
        check_depth(d, func.span)?;
        if let Some(name) = &func.name {
            check_ident(name, func.span)?;
        }
        for param in &func.params {
            self.pattern(&param.pattern, d + 1)?;
            if let Some(def) = &param.default {
                self.expr(def, d + 1)?;
            }
        }
        match &func.body {
            FnBody::Block(stmts) => stmts.iter().try_for_each(|s| self.stmt(s, d + 1)),
            FnBody::Expr(expr) => self.expr(expr, d + 1),
        }
    }

    fn stmt(&mut self, stmt: &Stmt, d: usize) -> Result<(), ScriptError> {
        check_depth(d, SourceSpan::new(1, 1))?;
        let next = d + 1;
        match stmt {
            Stmt::Empty | Stmt::Break(_) | Stmt::Continue(_) => Ok(()),
            Stmt::Block(stmts) => stmts.iter().try_for_each(|s| self.stmt(s, next)),
            Stmt::Var(_, decls) => decls.iter().try_for_each(|decl| self.decl(decl, next)),
            Stmt::Fn(func) => self.func(func, next),
            Stmt::Expr(expr) | Stmt::Throw(expr) => self.expr(expr, next),
            Stmt::Return(expr) => expr.as_deref().map_or(Ok(()), |e| self.expr(e, next)),
            Stmt::If(i) => {
                self.expr(&i.cond, next)?;
                self.stmt(&i.then_branch, next)?;
                i.else_branch
                    .as_deref()
                    .map_or(Ok(()), |e| self.stmt(e, next))
            }
            Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
                self.expr(cond, next)?;
                self.stmt(body, next)
            }
            Stmt::For(f) => {
                match &f.init {
                    Some(ForInit::Var(_, decls)) => {
                        decls.iter().try_for_each(|decl| self.decl(decl, next))?
                    }
                    Some(ForInit::Expr(e)) => self.expr(e, next)?,
                    None => {}
                }
                if let Some(c) = &f.cond {
                    self.expr(c, next)?;
                }
                if let Some(up) = &f.update {
                    self.expr(up, next)?;
                }
                self.stmt(&f.body, next)
            }
            Stmt::ForOf(fe) | Stmt::ForIn(fe) => {
                let (ForEachLeft::Var(_, pat) | ForEachLeft::Target(pat)) = &fe.left;
                self.pattern(pat, next)?;
                self.expr(&fe.right, next)?;
                self.stmt(&fe.body, next)
            }
            Stmt::Switch(sw) => {
                self.expr(&sw.discriminant, next)?;
                for c in &sw.cases {
                    if let Some(t) = &c.test {
                        self.expr(t, next)?;
                    }
                    c.body.iter().try_for_each(|s| self.stmt(s, next))?;
                }
                Ok(())
            }
            Stmt::Try(tr) => {
                if let Some(pat) = &tr.catch_param {
                    self.pattern(pat, next)?;
                }
                tr.block
                    .iter()
                    .chain(tr.catch_block.iter().flatten())
                    .chain(tr.finally_block.iter().flatten())
                    .try_for_each(|s| self.stmt(s, next))
            }
            Stmt::Labeled { body, .. } => self.stmt(body, next),
        }
    }

    fn call_args(&mut self, args: &[CallArg], d: usize) -> Result<(), ScriptError> {
        args.iter().try_for_each(|a| match a {
            CallArg::Expr(e) | CallArg::Spread(e) => self.expr(e, d + 1),
        })
    }

    fn record_str(&mut self, s: &str) {
        match s {
            "bookmark.add" => self.0.annotations_cmd = true,
            "playback.toggle" | "playback.play" | "playback.pause" | "playback.seek" => {
                self.0.playback_cmd = true;
            }
            _ => {}
        }
    }

    fn expr(&mut self, expr: &Expr, d: usize) -> Result<(), ScriptError> {
        check_depth(d, expr.span())?;
        let next = d + 1;
        match expr {
            Expr::Undefined(_)
            | Expr::Null(_)
            | Expr::Bool(_, _)
            | Expr::Number(_, _)
            | Expr::Regex { .. }
            | Expr::This(_) => Ok(()),
            Expr::String(s, _) => {
                self.record_str(s);
                Ok(())
            }
            Expr::Template { parts, .. } => {
                if let [TemplatePart::Literal(s)] = parts.as_slice() {
                    self.record_str(s);
                }
                parts.iter().try_for_each(|p| match p {
                    TemplatePart::Expr(e) => self.expr(e, next),
                    TemplatePart::Literal(_) => Ok(()),
                })
            }
            Expr::Ident(name, span) => check_ident(name, *span),
            Expr::Array { elements, .. } => elements.iter().try_for_each(|el| match el {
                ArrayElem::Expr(e) | ArrayElem::Spread(e) => self.expr(e, next),
                ArrayElem::Hole => Ok(()),
            }),
            Expr::Object { props, .. } => props.iter().try_for_each(|p| match p {
                ObjProp::KeyValue { key, value, .. } => {
                    self.prop_key(key, next)?;
                    self.expr(value, next)
                }
                ObjProp::Spread(e, _) => self.expr(e, next),
            }),
            Expr::Fn(func) => self.func(func, next),
            Expr::Unary { expr, .. }
            | Expr::Await { expr, .. }
            | Expr::Update { target: expr, .. } => self.expr(expr, next),
            Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
                self.expr(left, next)?;
                self.expr(right, next)
            }
            Expr::Conditional {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                self.expr(cond, next)?;
                self.expr(then_expr, next)?;
                self.expr(else_expr, next)
            }
            Expr::Assign { target, value, .. } => {
                match target.as_ref() {
                    AssignTarget::Ident(name, span) => check_ident(name, *span)?,
                    AssignTarget::Member {
                        object,
                        property,
                        span,
                    } => {
                        self.expr(object, next)?;
                        self.member_prop(property, *span, next)?;
                    }
                    AssignTarget::Pattern(pat) => self.pattern(pat, next)?,
                }
                self.expr(value, next)
            }
            Expr::Sequence { exprs, .. } => exprs.iter().try_for_each(|e| self.expr(e, next)),
            Expr::Member {
                object,
                property,
                span,
            } => {
                self.expr(object, next)?;
                self.member_prop(property, *span, next)
            }
            Expr::Call { callee, args, .. } => {
                record_callee_expr(&mut self.0, callee);
                self.expr(callee, next)?;
                self.call_args(args, next)
            }
            Expr::New { callee, args, .. } => {
                self.expr(callee, next)?;
                self.call_args(args, next)
            }
            Expr::OptionalChain { base, steps, .. } => {
                self.expr(base, next)?;
                for (idx, step) in steps.iter().enumerate() {
                    match step {
                        ChainStep::Member { property, span, .. } => {
                            self.member_prop(property, *span, next)?;
                        }
                        ChainStep::Call { args, .. } => {
                            if idx == 0 {
                                record_callee_expr(&mut self.0, base);
                            } else {
                                record_chain_call(&mut self.0, base, &steps[..idx]);
                            }
                            self.call_args(args, next)?;
                        }
                    }
                }
                Ok(())
            }
        }
    }
}
