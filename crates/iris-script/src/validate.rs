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

/// Ambient globals statically and dynamically blocked inside the Iris script sandbox.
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

/// Prototype-escape property names statically and dynamically blocked everywhere.
#[inline]
pub(crate) fn is_forbidden_property(name: &str) -> bool {
    if !matches!(name.as_bytes().first(), Some(b'_' | b'p' | b'c')) {
        return false;
    }
    matches!(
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

const MAX_VALIDATE_DEPTH: usize = 96;

fn check_depth(depth: usize, span: SourceSpan) -> Result<(), ScriptError> {
    if depth > MAX_VALIDATE_DEPTH {
        return Err(ScriptError::syntax(
            "AST nesting depth exceeds validation limit",
            span,
        ));
    }
    Ok(())
}

pub(crate) fn validate_program(program: &Program) -> Result<ValidationSummary, ScriptError> {
    let mut export_set = BTreeSet::new();
    let mut entry_set = BTreeSet::new();

    for item in &program.body {
        match item {
            ModuleItem::Stmt(stmt) => validate_stmt(stmt, 0)?,
            ModuleItem::ExportDecl(ExportDecl::Var(_, decls)) => {
                for decl in decls {
                    validate_declarator(decl, 0)?;
                    collect_pattern_names(&decl.pattern, &mut |name, span| {
                        register_export(name, span, &mut export_set, &mut entry_set)
                    })?;
                }
            }
            ModuleItem::ExportDecl(ExportDecl::Fn(func)) => {
                validate_fn(func, 0)?;
                if let Some(name) = &func.name {
                    register_export(name, func.span, &mut export_set, &mut entry_set)?;
                }
            }
            ModuleItem::ExportDefault(ExportDefault::Fn(func)) => {
                validate_fn(func, 0)?;
                register_export("default", func.span, &mut export_set, &mut entry_set)?;
            }
            ModuleItem::ExportDefault(ExportDefault::Expr(expr, span)) => {
                validate_expr(expr, 0)?;
                register_export("default", *span, &mut export_set, &mut entry_set)?;
            }
            ModuleItem::ExportNamed(specs) => {
                for spec in specs {
                    check_ident(&spec.local, spec.span)?;
                    check_property_name(&spec.exported, spec.span)?;
                    register_export(&spec.exported, spec.span, &mut export_set, &mut entry_set)?;
                }
            }
        }
    }

    Ok(ValidationSummary {
        entry_exports: entry_set.into_iter().collect(),
        export_names: export_set.into_iter().collect(),
    })
}

fn register_export(
    name: &str,
    span: SourceSpan,
    export_set: &mut BTreeSet<String>,
    entry_set: &mut BTreeSet<EntryExport>,
) -> Result<(), ScriptError> {
    if !export_set.insert(name.to_owned()) {
        return Err(ScriptError::syntax(
            format!("duplicate export `{name}`"),
            span,
        ));
    }
    if let Some(entry) = EntryExport::from_name(name) {
        entry_set.insert(entry);
    }
    Ok(())
}

fn check_ident(name: &str, span: SourceSpan) -> Result<(), ScriptError> {
    if is_forbidden_global(name) {
        return Err(ScriptError::forbidden_global(name, Some(span)));
    }
    check_property_name(name, span)
}

fn check_property_name(name: &str, span: SourceSpan) -> Result<(), ScriptError> {
    if is_forbidden_property(name) {
        return Err(ScriptError::forbidden_prop(name, Some(span)));
    }
    Ok(())
}

fn validate_prop_key(key: &PropKey, depth: usize) -> Result<(), ScriptError> {
    match key {
        PropKey::Ident(name, span) | PropKey::Str(name, span) => check_property_name(name, *span),
        PropKey::Num(_, _) => Ok(()),
        PropKey::Computed(expr, span) => {
            check_static_computed_prop(expr, *span)?;
            validate_expr(expr, depth + 1)
        }
    }
}

fn check_static_computed_prop(expr: &Expr, fallback_span: SourceSpan) -> Result<(), ScriptError> {
    if let Expr::String(s, sspan) = expr {
        check_property_name(s, *sspan)?;
    } else if let Expr::Template { parts, .. } = expr
        && parts.len() == 1
        && let TemplatePart::Literal(s) = &parts[0]
    {
        check_property_name(s, fallback_span)?;
    }
    Ok(())
}

fn validate_member_prop(
    prop: &MemberProp,
    span: SourceSpan,
    depth: usize,
) -> Result<(), ScriptError> {
    match prop {
        MemberProp::Ident(name, nspan) => check_property_name(name, *nspan),
        MemberProp::Computed(expr) => {
            check_static_computed_prop(expr, span)?;
            validate_expr(expr, depth + 1)
        }
    }
}

fn validate_pattern(pattern: &Pattern, depth: usize) -> Result<(), ScriptError> {
    match pattern {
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
            for elem in elements.iter().flatten() {
                validate_pattern(&elem.pattern, depth + 1)?;
                validate_opt_expr(elem.default.as_ref(), depth + 1)?;
            }
            rest.as_deref()
                .map_or(Ok(()), |(p, _)| validate_pattern(p, depth + 1))
        }
        Pattern::Object { props, rest, span } => {
            check_depth(depth, *span)?;
            for prop in props {
                validate_prop_key(&prop.key, depth + 1)?;
                validate_pattern(&prop.value, depth + 1)?;
                validate_opt_expr(prop.default.as_ref(), depth + 1)?;
            }
            rest.as_deref()
                .map_or(Ok(()), |(name, s)| check_ident(name, *s))
        }
    }
}

fn collect_pattern_names(
    pattern: &Pattern,
    f: &mut impl FnMut(&str, SourceSpan) -> Result<(), ScriptError>,
) -> Result<(), ScriptError> {
    match pattern {
        Pattern::Ident(name, span) => f(name, *span),
        Pattern::Array { elements, rest, .. } => {
            for elem in elements.iter().flatten() {
                collect_pattern_names(&elem.pattern, f)?;
            }
            if let Some(rest_pair) = rest {
                collect_pattern_names(&rest_pair.0, f)?;
            }
            Ok(())
        }
        Pattern::Object { props, rest, .. } => {
            for prop in props {
                collect_pattern_names(&prop.value, f)?;
            }
            if let Some(rest_pair) = rest {
                f(&rest_pair.0, rest_pair.1)?;
            }
            Ok(())
        }
    }
}

fn validate_opt_expr(expr: Option<&Expr>, depth: usize) -> Result<(), ScriptError> {
    if let Some(e) = expr {
        validate_expr(e, depth)?;
    }
    Ok(())
}

fn validate_stmts(stmts: &[Stmt], depth: usize) -> Result<(), ScriptError> {
    for stmt in stmts {
        validate_stmt(stmt, depth)?;
    }
    Ok(())
}

fn validate_decls(decls: &[VarDeclarator], depth: usize) -> Result<(), ScriptError> {
    for decl in decls {
        validate_declarator(decl, depth)?;
    }
    Ok(())
}

fn validate_declarator(decl: &VarDeclarator, depth: usize) -> Result<(), ScriptError> {
    validate_pattern(&decl.pattern, depth + 1)?;
    validate_opt_expr(decl.init.as_ref(), depth + 1)
}

fn validate_fn(func: &FnDecl, depth: usize) -> Result<(), ScriptError> {
    check_depth(depth, func.span)?;
    if let Some(name) = &func.name {
        check_ident(name, func.span)?;
    }
    for param in &func.params {
        validate_pattern(&param.pattern, depth + 1)?;
        validate_opt_expr(param.default.as_ref(), depth + 1)?;
    }
    match &func.body {
        FnBody::Block(stmts) => validate_stmts(stmts, depth + 1),
        FnBody::Expr(expr) => validate_expr(expr, depth + 1),
    }
}

fn validate_stmt(stmt: &Stmt, depth: usize) -> Result<(), ScriptError> {
    check_depth(depth, SourceSpan::new(1, 1))?;
    match stmt {
        Stmt::Empty | Stmt::Break(_) | Stmt::Continue(_) => Ok(()),
        Stmt::Block(stmts) => validate_stmts(stmts, depth + 1),
        Stmt::Var(_, decls) => validate_decls(decls, depth + 1),
        Stmt::Fn(func) => validate_fn(func, depth + 1),
        Stmt::Expr(expr) | Stmt::Throw(expr) => validate_expr(expr, depth + 1),
        Stmt::Return(expr) => validate_opt_expr(expr.as_deref(), depth + 1),
        Stmt::If(if_stmt) => {
            validate_expr(&if_stmt.cond, depth + 1)?;
            validate_stmt(&if_stmt.then_branch, depth + 1)?;
            if_stmt
                .else_branch
                .as_deref()
                .map_or(Ok(()), |e| validate_stmt(e, depth + 1))
        }
        Stmt::While { cond, body, .. } | Stmt::DoWhile { body, cond, .. } => {
            validate_expr(cond, depth + 1)?;
            validate_stmt(body, depth + 1)
        }
        Stmt::For(for_stmt) => {
            match &for_stmt.init {
                Some(ForInit::Var(_, decls)) => validate_decls(decls, depth + 1)?,
                Some(ForInit::Expr(e)) => validate_expr(e, depth + 1)?,
                None => {}
            }
            validate_opt_expr(for_stmt.cond.as_ref(), depth + 1)?;
            validate_opt_expr(for_stmt.update.as_ref(), depth + 1)?;
            validate_stmt(&for_stmt.body, depth + 1)
        }
        Stmt::ForOf(fe) | Stmt::ForIn(fe) => {
            let (ForEachLeft::Var(_, pat) | ForEachLeft::Target(pat)) = &fe.left;
            validate_pattern(pat, depth + 1)?;
            validate_expr(&fe.right, depth + 1)?;
            validate_stmt(&fe.body, depth + 1)
        }
        Stmt::Switch(sw) => {
            validate_expr(&sw.discriminant, depth + 1)?;
            for c in &sw.cases {
                validate_opt_expr(c.test.as_ref(), depth + 1)?;
                validate_stmts(&c.body, depth + 1)?;
            }
            Ok(())
        }
        Stmt::Try(tr) => {
            if let Some(pat) = &tr.catch_param {
                validate_pattern(pat, depth + 1)?;
            }
            for s in tr
                .block
                .iter()
                .chain(tr.catch_block.iter().flatten())
                .chain(tr.finally_block.iter().flatten())
            {
                validate_stmt(s, depth + 1)?;
            }
            Ok(())
        }
        Stmt::Labeled { body, .. } => validate_stmt(body, depth + 1),
    }
}

fn validate_call_args(args: &[CallArg], depth: usize) -> Result<(), ScriptError> {
    for arg in args {
        match arg {
            CallArg::Expr(e) | CallArg::Spread(e) => validate_expr(e, depth + 1)?,
        }
    }
    Ok(())
}

fn validate_expr(expr: &Expr, depth: usize) -> Result<(), ScriptError> {
    check_depth(depth, expr.span())?;
    match expr {
        Expr::Undefined(_)
        | Expr::Null(_)
        | Expr::Bool(_, _)
        | Expr::Number(_, _)
        | Expr::String(_, _)
        | Expr::Regex { .. }
        | Expr::This(_) => Ok(()),
        Expr::Template { parts, .. } => {
            for p in parts {
                if let TemplatePart::Expr(e) = p {
                    validate_expr(e, depth + 1)?;
                }
            }
            Ok(())
        }
        Expr::Ident(name, span) => check_ident(name, *span),
        Expr::Array { elements, .. } => {
            for el in elements {
                if let ArrayElem::Expr(e) | ArrayElem::Spread(e) = el {
                    validate_expr(e, depth + 1)?;
                }
            }
            Ok(())
        }
        Expr::Object { props, .. } => {
            for p in props {
                match p {
                    ObjProp::KeyValue { key, value, .. } => {
                        validate_prop_key(key, depth + 1)?;
                        validate_expr(value, depth + 1)?;
                    }
                    ObjProp::Spread(e, _) => validate_expr(e, depth + 1)?,
                }
            }
            Ok(())
        }
        Expr::Fn(func) => validate_fn(func, depth + 1),
        Expr::Unary { expr, .. } | Expr::Await { expr, .. } | Expr::Update { target: expr, .. } => {
            validate_expr(expr, depth + 1)
        }
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            validate_expr(left, depth + 1)?;
            validate_expr(right, depth + 1)
        }
        Expr::Conditional {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            validate_expr(cond, depth + 1)?;
            validate_expr(then_expr, depth + 1)?;
            validate_expr(else_expr, depth + 1)
        }
        Expr::Assign { target, value, .. } => {
            match target.as_ref() {
                AssignTarget::Ident(name, span) => check_ident(name, *span)?,
                AssignTarget::Member {
                    object,
                    property,
                    span,
                } => {
                    validate_expr(object, depth + 1)?;
                    validate_member_prop(property, *span, depth + 1)?;
                }
                AssignTarget::Pattern(pat) => validate_pattern(pat, depth + 1)?,
            }
            validate_expr(value, depth + 1)
        }
        Expr::Sequence { exprs, .. } => {
            for e in exprs {
                validate_expr(e, depth + 1)?;
            }
            Ok(())
        }
        Expr::Member {
            object,
            property,
            span,
            ..
        } => {
            validate_expr(object, depth + 1)?;
            validate_member_prop(property, *span, depth + 1)
        }
        Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
            validate_expr(callee, depth + 1)?;
            validate_call_args(args, depth + 1)
        }
        Expr::OptionalChain { base, steps, .. } => {
            validate_expr(base, depth + 1)?;
            for step in steps {
                match step {
                    ChainStep::Member { property, span, .. } => {
                        validate_member_prop(property, *span, depth + 1)?;
                    }
                    ChainStep::Call { args, .. } => validate_call_args(args, depth + 1)?,
                }
            }
            Ok(())
        }
    }
}
