//! Bounded-depth recursive-descent parser for the sandboxed ES JavaScript subset.
use crate::{
    ast::{
        ArrayElem, ArrayPatElem, AssignOp, AssignTarget, BinOp, CallArg, ChainStep, ExportDecl,
        ExportDefault, ExportSpecifier, Expr, FnBody, FnDecl, ForEachLeft, ForEachStmt, ForInit,
        ForStmt, IfStmt, LogicalOp, MemberProp, ModuleItem, ObjProp, ObjectPatProp, Param, Pattern,
        Program, PropKey, Stmt, SwitchCase, SwitchStmt, TemplatePart, TryStmt, UnaryOp, UpdateOp,
        VarDeclarator, VarKind, collect_body_vars, collect_program_vars,
    },
    error::{ScriptError, SourceSpan},
    lexer::{Lexer, LexerCursor, Token, TokenKind},
    regex::CompiledRegex,
};
use std::{collections::HashSet, sync::Arc};

/// Hard AST nesting / spine-height bound so parsing, validation, evaluation, and `Drop`
/// remain far below the 1 MiB default thread stack even in unoptimized debug builds.
const MAX_PARSE_DEPTH: usize = 48;

type PResult<T> = Result<T, Box<ScriptError>>;
type ParserSnap = (LexerCursor, Token, Option<Token>, usize);

#[cold]
fn syntax_err(message: impl Into<String>, span: SourceSpan) -> Box<ScriptError> {
    Box::new(ScriptError::syntax(message, span))
}

#[cold]
fn forbidden_syntax(feature: impl Into<String>, span: SourceSpan) -> Box<ScriptError> {
    Box::new(ScriptError::ForbiddenSyntax {
        feature: feature.into(),
        span,
    })
}

fn make_fn_decl(
    name: Option<Arc<str>>,
    is_arrow: bool,
    params: Vec<Param>,
    body: FnBody,
    span: SourceSpan,
) -> FnDecl {
    let hoisted_vars = collect_body_vars(&body);
    FnDecl {
        name,
        is_arrow,
        hoisted_vars,
        params,
        body,
        span,
    }
}

pub(crate) fn parse_program(src: &str) -> Result<Program, ScriptError> {
    let iris_header = Lexer::extract_iris_header(src);
    let mut parser = Parser::new(src).map_err(|e| *e)?;
    let mut body = Vec::new();
    while !parser.at(TokenKind::Eof) {
        body.push(parser.parse_module_item().map_err(|e| *e)?);
    }
    let hoisted_vars = collect_program_vars(&body);
    Ok(Program {
        body,
        hoisted_vars,
        iris_header,
    })
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    cur: Token,
    peeked: Option<Token>,
    depth: usize,
    failed_arrow_starts: Option<HashSet<usize>>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> PResult<Self> {
        let mut lexer = Lexer::new(src);
        let cur = lexer.next_token().map_err(Box::new)?;
        Ok(Self {
            lexer,
            cur,
            peeked: None,
            depth: 0,
            failed_arrow_starts: None,
        })
    }

    fn snapshot(&self) -> ParserSnap {
        (
            self.lexer.cursor(),
            self.cur.clone(),
            self.peeked.clone(),
            self.depth,
        )
    }

    fn restore(&mut self, (cursor, cur, peeked, depth): ParserSnap) {
        self.lexer.set_cursor(cursor);
        self.cur = cur;
        self.peeked = peeked;
        self.depth = depth;
    }

    #[inline(always)]
    fn enter(&mut self) -> PResult<()> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(syntax_err(
                "nesting depth exceeds parser limit",
                self.cur.span,
            ));
        }
        Ok(())
    }

    #[inline(always)]
    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn bump(&mut self) -> PResult<Token> {
        let next = match self.peeked.take() {
            Some(tok) => tok,
            None => self.lexer.next_token().map_err(Box::new)?,
        };
        Ok(std::mem::replace(&mut self.cur, next))
    }

    #[inline(always)]
    fn at(&self, kind: TokenKind) -> bool {
        self.cur.kind == kind
    }

    #[inline(always)]
    fn eat(&mut self, kind: TokenKind) -> PResult<bool> {
        if self.cur.kind == kind {
            self.bump()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, kind: TokenKind, what: &str) -> PResult<Token> {
        if self.cur.kind == kind {
            self.bump()
        } else {
            Err(syntax_err(format!("expected {what}"), self.cur.span))
        }
    }

    fn expect_ident(&mut self) -> PResult<(Arc<str>, SourceSpan)> {
        let span = self.cur.span;
        match &self.cur.kind {
            TokenKind::Ident(_) => {
                let TokenKind::Ident(name) = self.bump()?.kind else {
                    unreachable!()
                };
                Ok((name, span))
            }
            TokenKind::KwAsync => {
                self.bump()?;
                Ok((self.lexer.intern_ident("async"), span))
            }
            _ => Err(syntax_err("expected identifier", span)),
        }
    }

    fn expect_property_name(&mut self) -> PResult<(Arc<str>, SourceSpan)> {
        let span = self.cur.span;
        if matches!(self.cur.kind, TokenKind::Ident(_)) {
            let TokenKind::Ident(s) = self.bump()?.kind else {
                unreachable!()
            };
            return Ok((s, span));
        }
        if let Some(kw) = self.cur.kind.as_keyword_str() {
            self.bump()?;
            return Ok((self.lexer.intern_ident(kw), span));
        }
        Err(syntax_err("expected property name", span))
    }

    fn consume_semicolon(&mut self) -> PResult<()> {
        if self.eat(TokenKind::Semicolon)?
            || self.cur.had_newline_before
            || matches!(self.cur.kind, TokenKind::RBrace | TokenKind::Eof)
        {
            Ok(())
        } else {
            Err(syntax_err("expected `;`", self.cur.span))
        }
    }

    fn peek_next(&mut self) -> PResult<&Token> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lexer.next_token().map_err(Box::new)?);
        }
        Ok(self.peeked.as_ref().unwrap())
    }

    fn is_contextual(&self, word: &str) -> bool {
        matches!(&self.cur.kind, TokenKind::Ident(s) if s.as_ref() == word)
    }

    fn parse_module_item(&mut self) -> PResult<ModuleItem> {
        if self.at(TokenKind::KwImport) {
            Err(forbidden_syntax("import", self.cur.span))
        } else if self.at(TokenKind::KwExport) {
            self.parse_export()
        } else {
            Ok(ModuleItem::Stmt(Box::new(self.parse_stmt()?)))
        }
    }

    #[inline(always)]
    fn parse_delimited<T>(
        &mut self,
        open: TokenKind,
        close: TokenKind,
        open_desc: &str,
        close_desc: &str,
        mut item: impl FnMut(&mut Self) -> PResult<(T, bool)>,
    ) -> PResult<Vec<T>> {
        self.expect(open, open_desc)?;
        let mut out = Vec::new();
        while self.cur.kind != close {
            let (val, stop) = item(self)?;
            out.push(val);
            if stop || !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        self.expect(close, close_desc)?;
        Ok(out)
    }

    fn parse_export(&mut self) -> PResult<ModuleItem> {
        let span = self.cur.span;
        self.bump()?;
        if self.at(TokenKind::Star) {
            return Err(forbidden_syntax("export * from", span));
        }
        if self.eat(TokenKind::KwDefault)? {
            if self.at_fn_decl()? {
                return Ok(ModuleItem::ExportDefault(ExportDefault::Fn(Arc::new(
                    self.parse_fn_decl(false)?,
                ))));
            }
            let expr = self.parse_assignment_expr(true)?;
            self.consume_semicolon()?;
            return Ok(ModuleItem::ExportDefault(ExportDefault::Expr(expr, span)));
        }
        if self.at(TokenKind::LBrace) {
            let specs =
                self.parse_delimited(TokenKind::LBrace, TokenKind::RBrace, "`{`", "`}`", |p| {
                    let (local, span) = p.expect_ident()?;
                    let exported = if p.is_contextual("as") {
                        p.bump()?;
                        p.expect_property_name()?.0
                    } else {
                        local.clone()
                    };
                    Ok((
                        ExportSpecifier {
                            local,
                            exported,
                            span,
                        },
                        false,
                    ))
                })?;
            if self.is_contextual("from") {
                return Err(forbidden_syntax("export ... from", self.cur.span));
            }
            self.consume_semicolon()?;
            return Ok(ModuleItem::ExportNamed(specs));
        }
        if var_kind_for(&self.cur.kind).is_some() {
            let (kind, decls) = self.parse_var_stmt_inner(true)?;
            self.consume_semicolon()?;
            return Ok(ModuleItem::ExportDecl(ExportDecl::Var(kind, decls)));
        }
        if self.at_fn_decl()? {
            return Ok(ModuleItem::ExportDecl(ExportDecl::Fn(Arc::new(
                self.parse_fn_decl(true)?,
            ))));
        }
        Err(syntax_err("unsupported export declaration", self.cur.span))
    }

    fn at_fn_decl(&mut self) -> PResult<bool> {
        Ok(self.at(TokenKind::KwFunction)
            || (self.at(TokenKind::KwAsync) && self.peek_is_function_same_line()?))
    }

    fn peek_is_function_same_line(&mut self) -> PResult<bool> {
        let next = self.peek_next()?;
        Ok(!next.had_newline_before && next.kind == TokenKind::KwFunction)
    }

    fn parse_stmt(&mut self) -> PResult<Stmt> {
        self.enter()?;
        let res = self.parse_stmt_inner();
        self.leave();
        res
    }

    fn parse_stmt_inner(&mut self) -> PResult<Stmt> {
        match &self.cur.kind {
            TokenKind::Semicolon => {
                self.bump()?;
                Ok(Stmt::Empty)
            }
            TokenKind::LBrace => Ok(Stmt::Block(self.parse_block_stmts()?)),
            TokenKind::KwConst | TokenKind::KwLet | TokenKind::KwVar => {
                let (kind, decls) = self.parse_var_stmt_inner(true)?;
                self.consume_semicolon()?;
                Ok(Stmt::Var(kind, decls))
            }
            TokenKind::KwFunction => Ok(Stmt::Fn(Arc::new(self.parse_fn_decl(true)?))),
            TokenKind::KwAsync | TokenKind::Ident(_) => {
                if self.cur.kind == TokenKind::KwAsync && self.peek_is_function_same_line()? {
                    Ok(Stmt::Fn(Arc::new(self.parse_fn_decl(true)?)))
                } else if self.peek_next()?.kind == TokenKind::Colon {
                    let label = self.expect_ident()?.0.to_string();
                    self.expect(TokenKind::Colon, "`:`")?;
                    Ok(Stmt::Labeled {
                        label,
                        body: Box::new(self.parse_stmt()?),
                    })
                } else {
                    let expr = self.parse_expr(true)?;
                    self.consume_semicolon()?;
                    Ok(Stmt::Expr(Box::new(expr)))
                }
            }
            TokenKind::KwIf => self.parse_if(),
            TokenKind::KwWhile => self.parse_while(),
            TokenKind::KwDo => self.parse_do_while(),
            TokenKind::KwFor => self.parse_for(),
            TokenKind::KwSwitch => self.parse_switch(),
            TokenKind::KwBreak | TokenKind::KwContinue => self.parse_break_or_continue(),
            TokenKind::KwReturn => {
                self.bump()?;
                let expr = if self.cur.had_newline_before
                    || matches!(
                        self.cur.kind,
                        TokenKind::Semicolon | TokenKind::RBrace | TokenKind::Eof
                    ) {
                    None
                } else {
                    Some(Box::new(self.parse_expr(true)?))
                };
                self.consume_semicolon()?;
                Ok(Stmt::Return(expr))
            }
            TokenKind::KwThrow => {
                let span = self.cur.span;
                self.bump()?;
                if self.cur.had_newline_before {
                    return Err(syntax_err("illegal newline after `throw`", span));
                }
                let expr = self.parse_expr(true)?;
                self.consume_semicolon()?;
                Ok(Stmt::Throw(Box::new(expr)))
            }
            TokenKind::KwTry => self.parse_try(),
            TokenKind::KwWith => Err(forbidden_syntax("with", self.cur.span)),
            TokenKind::KwImport => Err(forbidden_syntax("import", self.cur.span)),
            TokenKind::KwDebugger => {
                self.bump()?;
                self.consume_semicolon()?;
                Ok(Stmt::Empty)
            }
            _ => {
                let expr = self.parse_expr(true)?;
                self.consume_semicolon()?;
                Ok(Stmt::Expr(Box::new(expr)))
            }
        }
    }

    fn parse_break_or_continue(&mut self) -> PResult<Stmt> {
        let is_break = self.cur.kind == TokenKind::KwBreak;
        self.bump()?;
        let label = (!self.cur.had_newline_before
            && matches!(self.cur.kind, TokenKind::Ident(_) | TokenKind::KwAsync))
        .then(|| self.expect_ident().map(|(s, _)| s.to_string()))
        .transpose()?;
        self.consume_semicolon()?;
        Ok(if is_break {
            Stmt::Break(label)
        } else {
            Stmt::Continue(label)
        })
    }

    fn parse_block_stmts(&mut self) -> PResult<Vec<Stmt>> {
        self.expect(TokenKind::LBrace, "`{`")?;
        let mut stmts = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(TokenKind::RBrace, "`}`")?;
        Ok(stmts)
    }

    fn parse_var_stmt_inner(&mut self, allow_in: bool) -> PResult<(VarKind, Vec<VarDeclarator>)> {
        let kind = var_kind_for(&self.cur.kind)
            .ok_or_else(|| syntax_err("expected variable declaration", self.cur.span))?;
        self.bump()?;
        let mut decls = Vec::new();
        loop {
            let dspan = self.cur.span;
            let pattern = self.parse_pattern()?;
            let init = self.parse_opt_default(allow_in)?;
            if init.is_none() && kind == VarKind::Const {
                return Err(syntax_err(
                    "missing initializer in `const` declaration",
                    dspan,
                ));
            }
            decls.push(VarDeclarator { pattern, init });
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        Ok((kind, decls))
    }

    fn parse_opt_default(&mut self, allow_in: bool) -> PResult<Option<Expr>> {
        self.eat(TokenKind::Eq)?
            .then(|| self.parse_assignment_expr(allow_in))
            .transpose()
    }

    fn parse_fn_decl(&mut self, require_name: bool) -> PResult<FnDecl> {
        let span = self.cur.span;
        let _ = self.eat(TokenKind::KwAsync)?;
        self.expect(TokenKind::KwFunction, "`function`")?;
        let name = if matches!(self.cur.kind, TokenKind::Ident(_) | TokenKind::KwAsync) {
            Some(self.expect_ident()?.0)
        } else if require_name {
            return Err(syntax_err(
                "function declaration requires a name",
                self.cur.span,
            ));
        } else {
            None
        };
        let params = self.parse_param_list()?;
        let body = FnBody::Block(self.parse_block_stmts()?);
        Ok(make_fn_decl(name, false, params, body, span))
    }

    fn parse_param_list(&mut self) -> PResult<Vec<Param>> {
        self.parse_delimited(TokenKind::LParen, TokenKind::RParen, "`(`", "`)`", |p| {
            let is_rest = p.eat(TokenKind::DotDotDot)?;
            let pattern = p.parse_pattern()?;
            let default = if is_rest {
                None
            } else {
                p.parse_opt_default(true)?
            };
            Ok((
                Param {
                    pattern,
                    default,
                    is_rest,
                },
                is_rest,
            ))
        })
    }

    fn parse_pattern(&mut self) -> PResult<Pattern> {
        self.enter()?;
        let res = self.parse_pattern_inner();
        self.leave();
        res
    }

    fn parse_pattern_inner(&mut self) -> PResult<Pattern> {
        let span = self.cur.span;
        match self.cur.kind {
            TokenKind::LBracket => {
                self.bump()?;
                let (mut elements, mut rest) = (Vec::new(), None);
                while !self.at(TokenKind::RBracket) {
                    if self.eat(TokenKind::Comma)? {
                        elements.push(None);
                        continue;
                    }
                    if self.eat(TokenKind::DotDotDot)? {
                        let rspan = self.cur.span;
                        rest = Some(Box::new((self.parse_pattern()?, rspan)));
                        let _ = self.eat(TokenKind::Comma)?;
                        break;
                    }
                    let pattern = self.parse_pattern()?;
                    elements.push(Some(ArrayPatElem {
                        pattern,
                        default: self.parse_opt_default(true)?,
                    }));
                    if !self.eat(TokenKind::Comma)? {
                        break;
                    }
                }
                self.expect(TokenKind::RBracket, "`]`")?;
                Ok(Pattern::Array {
                    elements,
                    rest,
                    span,
                })
            }
            TokenKind::LBrace => {
                self.bump()?;
                let (mut props, mut rest) = (Vec::new(), None);
                while !self.at(TokenKind::RBrace) {
                    let pspan = self.cur.span;
                    if self.eat(TokenKind::DotDotDot)? {
                        rest = Some(Box::new(self.expect_ident()?));
                        let _ = self.eat(TokenKind::Comma)?;
                        break;
                    }
                    let key = self.parse_prop_key()?;
                    let value = if self.eat(TokenKind::Colon)? {
                        self.parse_pattern()?
                    } else if let PropKey::Ident(ref name, kspan) = key {
                        Pattern::Ident(name.clone(), kspan)
                    } else {
                        return Err(syntax_err(
                            "shorthand object pattern requires identifier key",
                            pspan,
                        ));
                    };
                    props.push(ObjectPatProp {
                        key,
                        value,
                        default: self.parse_opt_default(true)?,
                        span: pspan,
                    });
                    if !self.eat(TokenKind::Comma)? {
                        break;
                    }
                }
                self.expect(TokenKind::RBrace, "`}`")?;
                Ok(Pattern::Object { props, rest, span })
            }
            _ => {
                let (name, ispan) = self.expect_ident()?;
                Ok(Pattern::Ident(name, ispan))
            }
        }
    }

    fn parse_prop_key(&mut self) -> PResult<PropKey> {
        let span = self.cur.span;
        match &self.cur.kind {
            TokenKind::LBracket => {
                self.bump()?;
                let expr = self.parse_assignment_expr(true)?;
                self.expect(TokenKind::RBracket, "`]`")?;
                Ok(PropKey::Computed(Box::new(expr), span))
            }
            TokenKind::Str(_) => {
                let TokenKind::Str(s) = self.bump()?.kind else {
                    unreachable!()
                };
                Ok(PropKey::Str(self.lexer.intern_ident(&s), span))
            }
            TokenKind::Number(n) => {
                let n = *n;
                self.bump()?;
                Ok(PropKey::Num(n, span))
            }
            _ => {
                let (name, nspan) = self.expect_property_name()?;
                Ok(PropKey::Ident(name, nspan))
            }
        }
    }

    fn parse_paren_expr(&mut self) -> PResult<Expr> {
        self.expect(TokenKind::LParen, "`(`")?;
        let expr = self.parse_expr(true)?;
        self.expect(TokenKind::RParen, "`)`")?;
        Ok(expr)
    }

    fn parse_if(&mut self) -> PResult<Stmt> {
        self.bump()?;
        let cond = self.parse_paren_expr()?;
        let then_branch = Box::new(self.parse_stmt()?);
        let else_branch = self
            .eat(TokenKind::KwElse)?
            .then(|| self.parse_stmt().map(Box::new))
            .transpose()?;
        Ok(Stmt::If(Box::new(IfStmt {
            cond,
            then_branch,
            else_branch,
        })))
    }

    fn parse_while(&mut self) -> PResult<Stmt> {
        self.bump()?;
        let cond = Box::new(self.parse_paren_expr()?);
        Ok(Stmt::While {
            cond,
            body: Box::new(self.parse_stmt()?),
        })
    }

    fn parse_do_while(&mut self) -> PResult<Stmt> {
        self.bump()?;
        let body = Box::new(self.parse_stmt()?);
        self.expect(TokenKind::KwWhile, "`while`")?;
        let cond = Box::new(self.parse_paren_expr()?);
        let _ = self.eat(TokenKind::Semicolon)?;
        Ok(Stmt::DoWhile { body, cond })
    }

    fn parse_for(&mut self) -> PResult<Stmt> {
        let span = self.cur.span;
        self.bump()?;
        self.expect(TokenKind::LParen, "`(`")?;
        if self.eat(TokenKind::Semicolon)? {
            return self.parse_c_for_rest(None);
        }
        self.parse_for_non_empty_init(span)
    }

    fn finish_for_each(
        &mut self,
        left: ForEachLeft,
        is_of: bool,
        span: SourceSpan,
    ) -> PResult<Stmt> {
        self.bump()?;
        let right = if is_of {
            self.parse_assignment_expr(true)?
        } else {
            self.parse_expr(true)?
        };
        self.expect(TokenKind::RParen, "`)`")?;
        let fe = Box::new(ForEachStmt {
            left,
            right,
            body: Box::new(self.parse_stmt()?),
            span,
        });
        Ok(if is_of {
            Stmt::ForOf(fe)
        } else {
            Stmt::ForIn(fe)
        })
    }

    fn parse_for_non_empty_init(&mut self, span: SourceSpan) -> PResult<Stmt> {
        if let Some(kind) = var_kind_for(&self.cur.kind) {
            let saved = self.snapshot();
            self.bump()?;
            let pat = self.parse_pattern()?;
            if self.is_contextual("of") || self.at(TokenKind::KwIn) {
                return self.finish_for_each(
                    ForEachLeft::Var(kind, pat),
                    self.is_contextual("of"),
                    span,
                );
            }
            self.restore(saved);
            let (kind, decls) = self.parse_var_stmt_inner(false)?;
            self.expect(TokenKind::Semicolon, "`;`")?;
            return self.parse_c_for_rest(Some(ForInit::Var(kind, decls)));
        }

        let init_expr = self.parse_expr(false)?;
        if self.is_contextual("of") || self.at(TokenKind::KwIn) {
            return self.finish_for_each(
                ForEachLeft::Target(expr_to_pattern(init_expr)?),
                self.is_contextual("of"),
                span,
            );
        }
        self.expect(TokenKind::Semicolon, "`;`")?;
        self.parse_c_for_rest(Some(ForInit::Expr(init_expr)))
    }

    fn parse_c_for_rest(&mut self, init: Option<ForInit>) -> PResult<Stmt> {
        let cond = (!self.at(TokenKind::Semicolon))
            .then(|| self.parse_expr(true))
            .transpose()?;
        self.expect(TokenKind::Semicolon, "`;`")?;
        let update = (!self.at(TokenKind::RParen))
            .then(|| self.parse_expr(true))
            .transpose()?;
        self.expect(TokenKind::RParen, "`)`")?;
        Ok(Stmt::For(Box::new(ForStmt {
            init,
            cond,
            update,
            body: Box::new(self.parse_stmt()?),
        })))
    }

    fn parse_switch(&mut self) -> PResult<Stmt> {
        self.bump()?;
        let discriminant = self.parse_paren_expr()?;
        self.expect(TokenKind::LBrace, "`{`")?;
        let mut cases = Vec::new();
        while !self.at(TokenKind::RBrace) && !self.at(TokenKind::Eof) {
            let test = if self.eat(TokenKind::KwCase)? {
                let expr = self.parse_expr(true)?;
                self.expect(TokenKind::Colon, "`:`")?;
                Some(expr)
            } else if self.eat(TokenKind::KwDefault)? {
                self.expect(TokenKind::Colon, "`:`")?;
                None
            } else {
                return Err(syntax_err(
                    "expected `case` or `default` in switch",
                    self.cur.span,
                ));
            };
            let mut body = Vec::new();
            while !matches!(
                self.cur.kind,
                TokenKind::KwCase | TokenKind::KwDefault | TokenKind::RBrace | TokenKind::Eof
            ) {
                body.push(self.parse_stmt()?);
            }
            cases.push(SwitchCase { test, body });
        }
        self.expect(TokenKind::RBrace, "`}`")?;
        Ok(Stmt::Switch(Box::new(SwitchStmt {
            discriminant,
            cases,
        })))
    }

    fn parse_try(&mut self) -> PResult<Stmt> {
        let span = self.cur.span;
        self.bump()?;
        let block = self.parse_block_stmts()?;
        let (catch_param, catch_block) = if self.eat(TokenKind::KwCatch)? {
            let param = if self.eat(TokenKind::LParen)? {
                let pat = self.parse_pattern()?;
                self.expect(TokenKind::RParen, "`)`")?;
                Some(pat)
            } else {
                None
            };
            (param, Some(self.parse_block_stmts()?))
        } else {
            (None, None)
        };
        let finally_block = self
            .eat(TokenKind::KwFinally)?
            .then(|| self.parse_block_stmts())
            .transpose()?;
        if catch_block.is_none() && finally_block.is_none() {
            return Err(syntax_err("`try` requires `catch` or `finally`", span));
        }
        Ok(Stmt::Try(Box::new(TryStmt {
            block,
            catch_param,
            catch_block,
            finally_block,
        })))
    }

    fn parse_expr(&mut self, allow_in: bool) -> PResult<Expr> {
        let first = self.parse_assignment_expr(allow_in)?;
        if !self.at(TokenKind::Comma) {
            return Ok(first);
        }
        let span = first.span();
        let mut exprs = vec![first];
        while self.eat(TokenKind::Comma)? {
            exprs.push(self.parse_assignment_expr(allow_in)?);
        }
        Ok(Expr::Sequence { exprs, span })
    }

    fn parse_assignment_expr(&mut self, allow_in: bool) -> PResult<Expr> {
        self.enter()?;
        let res = self.parse_assignment_expr_inner(allow_in);
        self.leave();
        res
    }

    fn parse_assignment_expr_inner(&mut self, allow_in: bool) -> PResult<Expr> {
        if matches!(
            self.cur.kind,
            TokenKind::KwAsync | TokenKind::Ident(_) | TokenKind::LParen
        ) && let Some(arrow) = self.try_parse_arrow(allow_in)?
        {
            return Ok(arrow);
        }
        let left = self.parse_binary_expr(1, allow_in)?;
        if self.at(TokenKind::Question) || assign_op_for(&self.cur.kind).is_some() {
            return self.parse_conditional_or_assign_tail(left, allow_in);
        }
        Ok(left)
    }

    fn parse_conditional_or_assign_tail(
        &mut self,
        mut left: Expr,
        allow_in: bool,
    ) -> PResult<Expr> {
        if self.eat(TokenKind::Question)? {
            let span = left.span();
            let then_expr = self.parse_assignment_expr(true)?;
            self.expect(TokenKind::Colon, "`:`")?;
            let else_expr = self.parse_assignment_expr(allow_in)?;
            left = Expr::Conditional {
                cond: Box::new(left),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
                span,
            };
        }
        let Some(op) = assign_op_for(&self.cur.kind) else {
            return Ok(left);
        };
        let span = self.cur.span;
        self.bump()?;
        let target = expr_to_assign_target(left, op == AssignOp::Assign)?;
        let value = self.parse_assignment_expr(allow_in)?;
        Ok(Expr::Assign {
            op,
            target: Box::new(target),
            value: Box::new(value),
            span,
        })
    }

    fn try_parse_arrow(&mut self, allow_in: bool) -> PResult<Option<Expr>> {
        let span = self.cur.span;
        let single_param = |p: &mut Self| -> PResult<Vec<Param>> {
            let (name, pspan) = p.expect_ident()?;
            Ok(vec![Param {
                pattern: Pattern::Ident(name, pspan),
                default: None,
                is_rest: false,
            }])
        };
        let next_is_arrow = |p: &mut Self| -> PResult<bool> {
            let next = p.peek_next()?;
            Ok(!next.had_newline_before && next.kind == TokenKind::Arrow)
        };
        if matches!(self.cur.kind, TokenKind::Ident(_)) {
            if !next_is_arrow(self)? {
                return Ok(None);
            }
            let params = single_param(self)?;
            return self.finish_arrow(params, span, allow_in).map(Some);
        }
        if !matches!(self.cur.kind, TokenKind::KwAsync | TokenKind::LParen) {
            return Ok(None);
        }
        let start_byte = self.cur.byte_start;
        if self
            .failed_arrow_starts
            .as_ref()
            .is_some_and(|set| set.contains(&start_byte))
        {
            return Ok(None);
        }
        let saved = self.snapshot();
        if self.at(TokenKind::KwAsync) {
            let next = self.peek_next()?;
            if !next.had_newline_before
                && matches!(
                    next.kind,
                    TokenKind::LParen | TokenKind::Ident(_) | TokenKind::KwAsync
                )
            {
                self.bump()?;
            }
        }
        let params = if matches!(self.cur.kind, TokenKind::Ident(_) | TokenKind::KwAsync)
            && next_is_arrow(self)?
        {
            single_param(self)?
        } else if self.at(TokenKind::LParen)
            && let Ok(params) = self.parse_param_list()
            && !self.cur.had_newline_before
            && self.at(TokenKind::Arrow)
        {
            params
        } else {
            self.restore(saved);
            self.failed_arrow_starts
                .get_or_insert_with(HashSet::new)
                .insert(start_byte);
            return Ok(None);
        };
        self.finish_arrow(params, span, allow_in).map(Some)
    }

    fn finish_arrow(
        &mut self,
        params: Vec<Param>,
        span: SourceSpan,
        allow_in: bool,
    ) -> PResult<Expr> {
        self.expect(TokenKind::Arrow, "`=>`")?;
        let body = if self.at(TokenKind::LBrace) {
            FnBody::Block(self.parse_block_stmts()?)
        } else {
            FnBody::Expr(Box::new(self.parse_assignment_expr(allow_in)?))
        };
        Ok(Expr::Fn(Arc::new(make_fn_decl(
            None, true, params, body, span,
        ))))
    }

    /// Flat precedence-climbing (Pratt) parser bounding both right-associative recursion (`**`)
    /// and left-associative AST spine height (`1+1+...`) within `MAX_PARSE_DEPTH`.
    fn parse_binary_expr(&mut self, min_prec: u8, allow_in: bool) -> PResult<Expr> {
        let left = self.parse_unary()?;
        if binary_op_info(&self.cur.kind, allow_in).is_none_or(|(p, _, _)| p < min_prec) {
            return Ok(left);
        }
        self.parse_binary_tail(left, min_prec, allow_in)
    }

    fn parse_binary_tail(&mut self, mut acc: Expr, min_prec: u8, allow_in: bool) -> PResult<Expr> {
        let saved_depth = self.depth;
        let res = (|| {
            while let Some((prec, right_assoc, op)) = binary_op_info(&self.cur.kind, allow_in) {
                if prec < min_prec {
                    break;
                }
                self.enter()?;
                let span = self.cur.span;
                self.bump()?;
                let right =
                    self.parse_binary_expr(if right_assoc { prec } else { prec + 1 }, allow_in)?;
                acc = match op {
                    ParsedOp::Logical(lop) => Expr::Logical {
                        op: lop,
                        left: Box::new(acc),
                        right: Box::new(right),
                        span,
                    },
                    ParsedOp::Binary(bop) => Expr::Binary {
                        op: bop,
                        left: Box::new(acc),
                        right: Box::new(right),
                        span,
                    },
                };
            }
            Ok(acc)
        })();
        self.depth = saved_depth;
        res
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        if unary_op_for(&self.cur.kind).is_some()
            || update_op_for(&self.cur.kind).is_some()
            || self.at(TokenKind::KwAwait)
        {
            return self.parse_unary_op();
        }
        self.parse_call_and_member()
    }

    fn parse_unary_op(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        let unary = unary_op_for(&self.cur.kind);
        let update = update_op_for(&self.cur.kind);
        self.enter()?;
        let inner = self.bump().and_then(|_| self.parse_unary());
        self.leave();
        let expr = inner?;
        if let Some(op) = unary {
            Ok(Expr::Unary {
                op,
                expr: Box::new(expr),
                span,
            })
        } else if let Some(op) = update {
            validate_update_target(&expr)?;
            Ok(Expr::Update {
                op,
                prefix: true,
                target: Box::new(expr),
                span,
            })
        } else {
            Ok(Expr::Await {
                expr: Box::new(expr),
                span,
            })
        }
    }

    fn parse_call_and_member(&mut self) -> PResult<Expr> {
        let expr = if self.at(TokenKind::KwNew) {
            self.parse_new_expr()?
        } else {
            self.parse_primary()?
        };
        if matches!(
            self.cur.kind,
            TokenKind::Dot
                | TokenKind::LBracket
                | TokenKind::LParen
                | TokenKind::QuestionDot
                | TokenKind::PlusPlus
                | TokenKind::MinusMinus
        ) {
            return self.parse_call_and_member_tail(expr);
        }
        Ok(expr)
    }

    fn parse_call_and_member_tail(&mut self, mut acc: Expr) -> PResult<Expr> {
        let saved_depth = self.depth;
        let res = (|| {
            loop {
                if matches!(self.cur.kind, TokenKind::Dot | TokenKind::LBracket) {
                    self.enter()?;
                    let (property, span) = self.parse_member_step()?.unwrap();
                    acc = Expr::Member {
                        object: Box::new(acc),
                        property: Box::new(property),
                        span,
                    };
                } else if self.at(TokenKind::LParen) {
                    self.enter()?;
                    let span = self.cur.span;
                    acc = Expr::Call {
                        callee: Box::new(acc),
                        args: self.parse_call_args()?,
                        span,
                    };
                } else if self.at(TokenKind::QuestionDot) {
                    return self.parse_optional_chain(acc);
                } else {
                    break;
                }
            }
            if !self.cur.had_newline_before
                && let Some(op) = update_op_for(&self.cur.kind)
            {
                let span = self.cur.span;
                self.bump()?;
                validate_update_target(&acc)?;
                return Ok(Expr::Update {
                    op,
                    prefix: false,
                    target: Box::new(acc),
                    span,
                });
            }
            Ok(acc)
        })();
        self.depth = saved_depth;
        res
    }

    fn parse_member_step(&mut self) -> PResult<Option<(MemberProp, SourceSpan)>> {
        let span = self.cur.span;
        if self.eat(TokenKind::Dot)? {
            let (name, nspan) = self.expect_property_name()?;
            Ok(Some((MemberProp::Ident(name, nspan), span)))
        } else if self.eat(TokenKind::LBracket)? {
            let idx = self.parse_expr(true)?;
            self.expect(TokenKind::RBracket, "`]`")?;
            Ok(Some((MemberProp::Computed(Box::new(idx)), span)))
        } else {
            Ok(None)
        }
    }

    fn parse_optional_chain(&mut self, base: Expr) -> PResult<Expr> {
        let chain_span = base.span();
        let mut steps = Vec::new();
        loop {
            let optional = self.eat(TokenKind::QuestionDot)?;
            let step =
                if optional && !matches!(self.cur.kind, TokenKind::LBracket | TokenKind::LParen) {
                    self.enter()?;
                    let span = self.cur.span;
                    let (name, nspan) = self.expect_property_name()?;
                    ChainStep::Member {
                        property: MemberProp::Ident(name, nspan),
                        optional: true,
                        span,
                    }
                } else if (optional && self.at(TokenKind::LBracket))
                    || (!optional && matches!(self.cur.kind, TokenKind::Dot | TokenKind::LBracket))
                {
                    self.enter()?;
                    let (property, span) = self.parse_member_step()?.unwrap();
                    ChainStep::Member {
                        property,
                        optional,
                        span,
                    }
                } else if self.at(TokenKind::LParen) {
                    self.enter()?;
                    let span = self.cur.span;
                    ChainStep::Call {
                        args: self.parse_call_args()?,
                        optional,
                        span,
                    }
                } else {
                    break;
                };
            steps.push(step);
        }
        Ok(Expr::OptionalChain {
            base: Box::new(base),
            steps,
            span: chain_span,
        })
    }

    fn parse_call_args(&mut self) -> PResult<Vec<CallArg>> {
        self.parse_delimited(TokenKind::LParen, TokenKind::RParen, "`(`", "`)`", |p| {
            let spread = p.eat(TokenKind::DotDotDot)?;
            let expr = p.parse_assignment_expr(true)?;
            Ok((
                if spread {
                    CallArg::Spread(expr)
                } else {
                    CallArg::Expr(expr)
                },
                false,
            ))
        })
    }

    fn parse_new_expr(&mut self) -> PResult<Expr> {
        let saved_depth = self.depth;
        let res = (|| {
            self.enter()?;
            let span = self.cur.span;
            self.bump()?;
            let mut callee = if self.at(TokenKind::KwNew) {
                self.parse_new_expr()?
            } else {
                self.parse_primary()?
            };
            while matches!(self.cur.kind, TokenKind::Dot | TokenKind::LBracket) {
                self.enter()?;
                let (property, mspan) = self.parse_member_step()?.unwrap();
                callee = Expr::Member {
                    object: Box::new(callee),
                    property: Box::new(property),
                    span: mspan,
                };
            }
            let args = if self.at(TokenKind::LParen) {
                self.parse_call_args()?
            } else {
                Vec::new()
            };
            Ok(Expr::New {
                callee: Box::new(callee),
                args,
                span,
            })
        })();
        self.depth = saved_depth;
        res
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        match &self.cur.kind {
            TokenKind::LParen => self.parse_paren_expr(),
            TokenKind::LBracket => self.parse_array_literal(),
            TokenKind::LBrace => self.parse_object_literal(),
            _ => self.parse_primary_leaf(),
        }
    }

    fn parse_primary_leaf(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        match &self.cur.kind {
            TokenKind::KwImport => {
                let feature = if self.peek_next()?.kind == TokenKind::Dot {
                    "import.meta"
                } else {
                    "import()"
                };
                Err(forbidden_syntax(feature, span))
            }
            TokenKind::KwNull
            | TokenKind::KwTrue
            | TokenKind::KwFalse
            | TokenKind::KwThis
            | TokenKind::Number(_)
            | TokenKind::Str(_)
            | TokenKind::TemplateNoSub(_)
            | TokenKind::Ident(_) => Ok(match self.bump()?.kind {
                TokenKind::KwNull => Expr::Null(span),
                TokenKind::KwTrue => Expr::Bool(true, span),
                TokenKind::KwFalse => Expr::Bool(false, span),
                TokenKind::KwThis => Expr::This(span),
                TokenKind::Number(n) => Expr::Number(n, span),
                TokenKind::Str(s) => Expr::String(s, span),
                TokenKind::TemplateNoSub(s) => Expr::Template {
                    parts: vec![TemplatePart::Literal(s)],
                    span,
                },
                TokenKind::Ident(name) if name.as_ref() == "undefined" => Expr::Undefined(span),
                TokenKind::Ident(name) => Expr::Ident(name, span),
                _ => unreachable!(),
            }),
            TokenKind::Slash | TokenKind::SlashEq => {
                self.peeked = None;
                let tok = self
                    .lexer
                    .scan_regex_from(self.cur.byte_start, span)
                    .map_err(Box::new)?;
                self.cur = self.lexer.next_token().map_err(Box::new)?;
                let TokenKind::Regex(spec) = tok.kind else {
                    unreachable!()
                };
                let compiled =
                    CompiledRegex::compile(&spec.0, &spec.1, Some(span)).map_err(Box::new)?;
                Ok(Expr::Regex {
                    regex: Arc::new(compiled),
                    span,
                })
            }
            TokenKind::TemplateHead(_) => {
                let TokenKind::TemplateHead(head) = self.bump()?.kind else {
                    unreachable!()
                };
                self.parse_template(head, span)
            }
            TokenKind::KwAsync => {
                if self.peek_is_function_same_line()? {
                    Ok(Expr::Fn(Arc::new(self.parse_fn_decl(false)?)))
                } else {
                    self.bump()?;
                    Ok(Expr::Ident(self.lexer.intern_ident("async"), span))
                }
            }
            TokenKind::KwFunction => Ok(Expr::Fn(Arc::new(self.parse_fn_decl(false)?))),
            _ => Err(syntax_err("unexpected token in expression", span)),
        }
    }

    fn parse_template(&mut self, head: String, span: SourceSpan) -> PResult<Expr> {
        let mut parts = Vec::new();
        if !head.is_empty() {
            parts.push(TemplatePart::Literal(head));
        }
        loop {
            parts.push(TemplatePart::Expr(self.parse_expr(true)?));
            if !self.at(TokenKind::RBrace) {
                return Err(syntax_err(
                    "expected `}` to close template interpolation",
                    self.cur.span,
                ));
            }
            let (after_rbrace, cont_span) = (
                self.cur.byte_start + 1,
                SourceSpan::new(self.cur.span.line, self.cur.span.column + 1),
            );
            self.peeked = None;
            let cont = self
                .lexer
                .scan_template_continuation(after_rbrace, cont_span)
                .map_err(Box::new)?;
            self.cur = self.lexer.next_token().map_err(Box::new)?;
            match cont.kind {
                TokenKind::TemplateTail(tail) => {
                    if !tail.is_empty() {
                        parts.push(TemplatePart::Literal(tail));
                    }
                    break;
                }
                TokenKind::TemplateMiddle(mid) if !mid.is_empty() => {
                    parts.push(TemplatePart::Literal(mid))
                }
                TokenKind::TemplateMiddle(_) => {}
                _ => unreachable!(),
            }
        }
        Ok(Expr::Template { parts, span })
    }

    fn parse_array_literal(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        self.bump()?;
        let mut elements = Vec::new();
        while !self.at(TokenKind::RBracket) {
            if self.eat(TokenKind::Comma)? {
                elements.push(ArrayElem::Hole);
                continue;
            }
            let spread = self.eat(TokenKind::DotDotDot)?;
            let expr = self.parse_assignment_expr(true)?;
            elements.push(if spread {
                ArrayElem::Spread(expr)
            } else {
                ArrayElem::Expr(expr)
            });
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        self.expect(TokenKind::RBracket, "`]`")?;
        Ok(Expr::Array { elements, span })
    }

    fn parse_object_literal(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        let props =
            self.parse_delimited(TokenKind::LBrace, TokenKind::RBrace, "`{`", "`}`", |p| {
                let pspan = p.cur.span;
                if p.eat(TokenKind::DotDotDot)? {
                    return Ok((
                        ObjProp::Spread(p.parse_assignment_expr(true)?, pspan),
                        false,
                    ));
                }
                let is_async_method = p.at(TokenKind::KwAsync) && {
                    let next = p.peek_next()?;
                    !next.had_newline_before
                        && !matches!(
                            next.kind,
                            TokenKind::Colon
                                | TokenKind::Comma
                                | TokenKind::RBrace
                                | TokenKind::LParen
                        )
                };
                if is_async_method {
                    p.bump()?;
                }
                let key = p.parse_prop_key()?;
                let value = if p.at(TokenKind::LParen) {
                    let params = p.parse_param_list()?;
                    let body = FnBody::Block(p.parse_block_stmts()?);
                    Expr::Fn(Arc::new(make_fn_decl(None, false, params, body, pspan)))
                } else if is_async_method {
                    return Err(syntax_err("unexpected `async` in object literal", pspan));
                } else if p.eat(TokenKind::Colon)? {
                    p.parse_assignment_expr(true)?
                } else if let PropKey::Ident(ref name, kspan) = key {
                    Expr::Ident(name.clone(), kspan)
                } else {
                    return Err(syntax_err(
                        "shorthand property must be an identifier",
                        pspan,
                    ));
                };
                Ok((
                    ObjProp::KeyValue {
                        key,
                        value,
                        span: pspan,
                    },
                    false,
                ))
            })?;
        Ok(Expr::Object { props, span })
    }
}

enum ParsedOp {
    Binary(BinOp),
    Logical(LogicalOp),
}

fn var_kind_for(kind: &TokenKind) -> Option<VarKind> {
    Some(match kind {
        TokenKind::KwConst => VarKind::Const,
        TokenKind::KwLet => VarKind::Let,
        TokenKind::KwVar => VarKind::Var,
        _ => return None,
    })
}

fn update_op_for(kind: &TokenKind) -> Option<UpdateOp> {
    match kind {
        TokenKind::PlusPlus => Some(UpdateOp::Inc),
        TokenKind::MinusMinus => Some(UpdateOp::Dec),
        _ => None,
    }
}

fn assign_op_for(kind: &TokenKind) -> Option<AssignOp> {
    use AssignOp::*;
    use TokenKind::*;
    Some(match kind {
        Eq => Assign,
        PlusEq => AddAssign,
        MinusEq => SubAssign,
        StarEq => MulAssign,
        SlashEq => DivAssign,
        PercentEq => ModAssign,
        StarStarEq => PowAssign,
        LtLtEq => ShlAssign,
        GtGtEq => ShrAssign,
        GtGtGtEq => UshrAssign,
        AmpEq => BitAndAssign,
        PipeEq => BitOrAssign,
        CaretEq => BitXorAssign,
        AmpAmpEq => AndAssign,
        PipePipeEq => OrAssign,
        QuestionQuestionEq => NullishAssign,
        _ => return None,
    })
}

fn unary_op_for(kind: &TokenKind) -> Option<UnaryOp> {
    use TokenKind::*;
    use UnaryOp::*;
    Some(match kind {
        Plus => Pos,
        Minus => Neg,
        Bang => Not,
        Tilde => BitNot,
        KwTypeof => Typeof,
        KwVoid => Void,
        KwDelete => Delete,
        _ => return None,
    })
}

fn binary_op_info(kind: &TokenKind, allow_in: bool) -> Option<(u8, bool, ParsedOp)> {
    use BinOp as B;
    use ParsedOp::{Binary as Bin, Logical as Log};
    use TokenKind as T;
    Some(match kind {
        T::QuestionQuestion => (1, false, Log(LogicalOp::Nullish)),
        T::PipePipe => (2, false, Log(LogicalOp::Or)),
        T::AmpAmp => (3, false, Log(LogicalOp::And)),
        T::Pipe => (4, false, Bin(B::BitOr)),
        T::Caret => (5, false, Bin(B::BitXor)),
        T::Amp => (6, false, Bin(B::BitAnd)),
        T::EqEq => (7, false, Bin(B::Eq)),
        T::BangEq => (7, false, Bin(B::Neq)),
        T::EqEqEq => (7, false, Bin(B::StrictEq)),
        T::BangEqEq => (7, false, Bin(B::StrictNeq)),
        T::Lt => (8, false, Bin(B::Lt)),
        T::LtEq => (8, false, Bin(B::Lte)),
        T::Gt => (8, false, Bin(B::Gt)),
        T::GtEq => (8, false, Bin(B::Gte)),
        T::KwIn if allow_in => (8, false, Bin(B::In)),
        T::KwInstanceof => (8, false, Bin(B::Instanceof)),
        T::LtLt => (9, false, Bin(B::Shl)),
        T::GtGt => (9, false, Bin(B::Shr)),
        T::GtGtGt => (9, false, Bin(B::Ushr)),
        T::Plus => (10, false, Bin(B::Add)),
        T::Minus => (10, false, Bin(B::Sub)),
        T::Star => (11, false, Bin(B::Mul)),
        T::Slash => (11, false, Bin(B::Div)),
        T::Percent => (11, false, Bin(B::Mod)),
        T::StarStar => (12, true, Bin(B::Pow)),
        _ => return None,
    })
}

fn validate_update_target(expr: &Expr) -> PResult<()> {
    match expr {
        Expr::Ident(_, _) | Expr::Member { .. } => Ok(()),
        _ => Err(syntax_err("invalid update expression target", expr.span())),
    }
}

fn expr_to_assign_target(expr: Expr, allow_pattern: bool) -> PResult<AssignTarget> {
    match expr {
        Expr::Ident(name, span) => Ok(AssignTarget::Ident(name, span)),
        Expr::Member {
            object,
            property,
            span,
        } => Ok(AssignTarget::Member {
            object,
            property: *property,
            span,
        }),
        other if allow_pattern => Ok(AssignTarget::Pattern(Box::new(expr_to_pattern(other)?))),
        other => Err(syntax_err("invalid assignment target", other.span())),
    }
}

fn expr_to_pat_and_default(
    expr: Expr,
    fallback_span: SourceSpan,
) -> PResult<(Pattern, Option<Expr>)> {
    match expr {
        Expr::Assign {
            op: AssignOp::Assign,
            target,
            value,
            ..
        } => match *target {
            AssignTarget::Ident(name, nspan) => Ok((Pattern::Ident(name, nspan), Some(*value))),
            AssignTarget::Pattern(pat) => Ok((*pat, Some(*value))),
            AssignTarget::Member { span, .. } => {
                Err(syntax_err("invalid destructuring default target", span))
            }
        },
        other => Ok((expr_to_pattern(other)?, None)),
    }
    .map_err(|err| {
        if matches!(*err, ScriptError::Syntax { .. }) {
            err
        } else {
            syntax_err("invalid destructuring default target", fallback_span)
        }
    })
}

fn expr_to_pattern(expr: Expr) -> PResult<Pattern> {
    match expr {
        Expr::Ident(name, span) => Ok(Pattern::Ident(name, span)),
        Expr::Array { elements, span } => {
            let (mut out, mut rest, len) = (Vec::new(), None, elements.len());
            for (idx, elem) in elements.into_iter().enumerate() {
                match elem {
                    ArrayElem::Hole => out.push(None),
                    ArrayElem::Spread(inner) if idx + 1 == len => {
                        let rspan = inner.span();
                        rest = Some(Box::new((expr_to_pattern(inner)?, rspan)));
                    }
                    ArrayElem::Spread(inner) => {
                        return Err(syntax_err(
                            "rest element must be last in array pattern",
                            inner.span(),
                        ));
                    }
                    ArrayElem::Expr(inner) => {
                        let (pattern, default) = expr_to_pat_and_default(inner, span)?;
                        out.push(Some(ArrayPatElem { pattern, default }));
                    }
                }
            }
            Ok(Pattern::Array {
                elements: out,
                rest,
                span,
            })
        }
        Expr::Object { props, span } => {
            let (mut out, mut rest, len) = (Vec::new(), None, props.len());
            for (idx, prop) in props.into_iter().enumerate() {
                match prop {
                    ObjProp::Spread(Expr::Ident(name, rspan), _) if idx + 1 == len => {
                        rest = Some(Box::new((name, rspan)));
                    }
                    ObjProp::Spread(other, _) => {
                        return Err(syntax_err("invalid object rest target", other.span()));
                    }
                    ObjProp::KeyValue { key, value, span } => {
                        let (value, default) = expr_to_pat_and_default(value, span)?;
                        out.push(ObjectPatProp {
                            key,
                            value,
                            default,
                            span,
                        });
                    }
                }
            }
            Ok(Pattern::Object {
                props: out,
                rest,
                span,
            })
        }
        other => Err(syntax_err("invalid destructuring target", other.span())),
    }
}
