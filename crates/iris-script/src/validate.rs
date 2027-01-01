//! Zero-execution static sandbox validator and export inventory extractor.
use crate::{
    ast::{
        ArrayElem, AssignTarget, CallArg, ChainStep, ExportDecl, ExportDefault, Expr, FnBody,
        FnDecl, ForEachLeft, ForInit, MemberProp, ModuleItem, ObjProp, Pattern, Program, PropKey,
        Stmt, TemplatePart, VarDeclarator,
    },
    error::{ScriptError, SourceSpan},
    types::EntryExport,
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
    let mut exports = BTreeSet::new();
    let mut entries = BTreeSet::new();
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
            ModuleItem::Stmt(stmt) => validate_stmt(stmt, 0)?,
            ModuleItem::ExportDecl(ExportDecl::Var(_, decls)) => {
                for decl in decls {
                    validate_decl(decl, 0)?;
                    for_each_pat_ident(&decl.pattern, &mut reg)?;
                }
            }
            ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                validate_fn(func, 0)?;
                if let Some(name) = &func.name {
                    reg(name, func.span)?;
                }
            }
            ModuleItem::ExportDefault(ExportDefault::Fn(func)) => {
                validate_fn(func, 0)?;
                reg("default", func.span)?;
            }
            ModuleItem::ExportDefault(ExportDefault::Expr(expr, span)) => {
                validate_expr(expr, 0)?;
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

fn check_computed_expr(expr: &Expr, span: SourceSpan, depth: usize) -> Result<(), ScriptError> {
    match expr {
        Expr::String(s, sspan) => check_prop(s, *sspan)?,
        Expr::Template { parts, .. } if parts.len() == 1 => {
            if let TemplatePart::Literal(s) = &parts[0] {
                check_prop(s, span)?;
            }
        }
        _ => {}
    }
    validate_expr(expr, depth + 1)
}

fn validate_prop_key(key: &PropKey, depth: usize) -> Result<(), ScriptError> {
    match key {
        PropKey::Ident(name, s) | PropKey::Str(name, s) => check_prop(name, *s),
        PropKey::Num(_, _) => Ok(()),
        PropKey::Computed(expr, s) => check_computed_expr(expr, *s, depth),
    }
}

fn validate_member_prop(
    prop: &MemberProp,
    span: SourceSpan,
    depth: usize,
) -> Result<(), ScriptError> {
    match prop {
        MemberProp::Ident(name, s) => check_prop(name, *s),
        MemberProp::Computed(expr) => check_computed_expr(expr, span, depth),
    }
}

fn validate_pattern(pat: &Pattern, depth: usize) -> Result<(), ScriptError> {
    match pat {
        Pattern::Ident(name, span) => {
            check_depth(depth, *span)?;
            check_ident(name, *span)
        }
        Pattern::Array {
            elements,
            rest,
            span,
        } => {
            check_depth(depth, *span)?;
            for e in elements.iter().flatten() {
                validate_pattern(&e.pattern, depth + 1)?;
                if let Some(d) = &e.default {
                    validate_expr(d, depth + 1)?;
                }
            }
            rest.as_deref()
                .map_or(Ok(()), |(p, _)| validate_pattern(p, depth + 1))
        }
        Pattern::Object { props, rest, span } => {
            check_depth(depth, *span)?;
            for p in props {
                validate_prop_key(&p.key, depth + 1)?;
                validate_pattern(&p.value, depth + 1)?;
                if let Some(d) = &p.default {
                    validate_expr(d, depth + 1)?;
                }
            }
            rest.as_deref()
                .map_or(Ok(()), |(name, s)| check_ident(name, *s))
        }
    }
}

fn validate_decl(decl: &VarDeclarator, depth: usize) -> Result<(), ScriptError> {
    validate_pattern(&decl.pattern, depth + 1)?;
    decl.init
        .as_ref()
        .map_or(Ok(()), |e| validate_expr(e, depth + 1))
}

fn validate_fn(func: &FnDecl, depth: usize) -> Result<(), ScriptError> {
    check_depth(depth, func.span)?;
    if let Some(name) = &func.name {
        check_ident(name, func.span)?;
    }
    for param in &func.params {
        validate_pattern(&param.pattern, depth + 1)?;
        if let Some(d) = &param.default {
            validate_expr(d, depth + 1)?;
        }
    }
    match &func.body {
        FnBody::Block(stmts) => stmts.iter().try_for_each(|s| validate_stmt(s, depth + 1)),
        FnBody::Expr(expr) => validate_expr(expr, depth + 1),
    }
}

fn validate_stmt(stmt: &Stmt, depth: usize) -> Result<(), ScriptError> {
    check_depth(depth, SourceSpan::new(1, 1))?;
    let next = depth + 1;
    match stmt {
        Stmt::Empty | Stmt::Break(_) | Stmt::Continue(_) => Ok(()),
        Stmt::Block(stmts) => stmts.iter().try_for_each(|s| validate_stmt(s, next)),
        Stmt::Var(_, decls) => decls.iter().try_for_each(|d| validate_decl(d, next)),
        Stmt::Fn(func) => validate_fn(func, next),
        Stmt::Expr(expr) | Stmt::Throw(expr) => validate_expr(expr, next),
        Stmt::Return(expr) => expr.as_deref().map_or(Ok(()), |e| validate_expr(e, next)),
        Stmt::If(i) => {
            validate_expr(&i.cond, next)?;
            validate_stmt(&i.then_branch, next)?;
            i.else_branch
                .as_deref()
                .map_or(Ok(()), |e| validate_stmt(e, next))
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            validate_expr(cond, next)?;
            validate_stmt(body, next)
        }
        Stmt::For(f) => {
            match &f.init {
                Some(ForInit::Var(_, decls)) => {
                    decls.iter().try_for_each(|d| validate_decl(d, next))?
                }
                Some(ForInit::Expr(e)) => validate_expr(e, next)?,
                None => {}
            }
            if let Some(c) = &f.cond {
                validate_expr(c, next)?;
            }
            if let Some(u) = &f.update {
                validate_expr(u, next)?;
            }
            validate_stmt(&f.body, next)
        }
        Stmt::ForOf(fe) | Stmt::ForIn(fe) => {
            let (ForEachLeft::Var(_, pat) | ForEachLeft::Target(pat)) = &fe.left;
            validate_pattern(pat, next)?;
            validate_expr(&fe.right, next)?;
            validate_stmt(&fe.body, next)
        }
        Stmt::Switch(sw) => {
            validate_expr(&sw.discriminant, next)?;
            for c in &sw.cases {
                if let Some(t) = &c.test {
                    validate_expr(t, next)?;
                }
                c.body.iter().try_for_each(|s| validate_stmt(s, next))?;
            }
            Ok(())
        }
        Stmt::Try(tr) => {
            if let Some(pat) = &tr.catch_param {
                validate_pattern(pat, next)?;
            }
            tr.block
                .iter()
                .chain(tr.catch_block.iter().flatten())
                .chain(tr.finally_block.iter().flatten())
                .try_for_each(|s| validate_stmt(s, next))
        }
        Stmt::Labeled { body, .. } => validate_stmt(body, next),
    }
}

fn validate_call_args(args: &[CallArg], depth: usize) -> Result<(), ScriptError> {
    args.iter().try_for_each(|a| match a {
        CallArg::Expr(e) | CallArg::Spread(e) => validate_expr(e, depth + 1),
    })
}

fn validate_expr(expr: &Expr, depth: usize) -> Result<(), ScriptError> {
    check_depth(depth, expr.span())?;
    let next = depth + 1;
    match expr {
        Expr::Undefined(_)
        | Expr::Null(_)
        | Expr::Bool(_, _)
        | Expr::Number(_, _)
        | Expr::String(_, _)
        | Expr::Regex { .. }
        | Expr::This(_) => Ok(()),
        Expr::Template { parts, .. } => parts.iter().try_for_each(|p| match p {
            TemplatePart::Expr(e) => validate_expr(e, next),
            TemplatePart::Literal(_) => Ok(()),
        }),
        Expr::Ident(name, span) => check_ident(name, *span),
        Expr::Array { elements, .. } => elements.iter().try_for_each(|el| match el {
            ArrayElem::Expr(e) | ArrayElem::Spread(e) => validate_expr(e, next),
            ArrayElem::Hole => Ok(()),
        }),
        Expr::Object { props, .. } => props.iter().try_for_each(|p| match p {
            ObjProp::KeyValue { key, value, .. } => {
                validate_prop_key(key, next)?;
                validate_expr(value, next)
            }
            ObjProp::Spread(e, _) => validate_expr(e, next),
        }),
        Expr::Fn(func) => validate_fn(func, next),
        Expr::Unary { expr, .. } | Expr::Await { expr, .. } | Expr::Update { target: expr, .. } => {
            validate_expr(expr, next)
        }
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            validate_expr(left, next)?;
            validate_expr(right, next)
        }
        Expr::Conditional {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            validate_expr(cond, next)?;
            validate_expr(then_expr, next)?;
            validate_expr(else_expr, next)
        }
        Expr::Assign { target, value, .. } => {
            match target.as_ref() {
                AssignTarget::Ident(name, span) => check_ident(name, *span)?,
                AssignTarget::Member {
                    object,
                    property,
                    span,
                } => {
                    validate_expr(object, next)?;
                    validate_member_prop(property, *span, next)?;
                }
                AssignTarget::Pattern(pat) => validate_pattern(pat, next)?,
            }
            validate_expr(value, next)
        }
        Expr::Sequence { exprs, .. } => exprs.iter().try_for_each(|e| validate_expr(e, next)),
        Expr::Member {
            object,
            property,
            span,
        } => {
            validate_expr(object, next)?;
            validate_member_prop(property, *span, next)
        }
        Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
            validate_expr(callee, next)?;
            validate_call_args(args, next)
        }
        Expr::OptionalChain { base, steps, .. } => {
            validate_expr(base, next)?;
            steps.iter().try_for_each(|step| match step {
                ChainStep::Member { property, span, .. } => {
                    validate_member_prop(property, *span, next)
                }
                ChainStep::Call { args, .. } => validate_call_args(args, next),
            })
        }
    }
}
