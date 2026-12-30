//! Bounded-depth recursive-descent parser for the sandboxed ES JavaScript subset.
use crate::{
    ast::{
        ArrayElem, ArrayPatElem, AssignOp, AssignTarget, BinOp, CallArg, ChainStep, ExportDecl,
        ExportDefault, ExportSpecifier, Expr, FnBody, FnDecl, ForEachLeft, ForEachStmt, ForInit,
        ForStmt, IfStmt, LogicalOp, MemberProp, ModuleItem, ObjProp, ObjectPatProp, Param, Pattern,
        Program, PropKey, Stmt, SwitchCase, SwitchStmt, TemplatePart, TryStmt, UnaryOp, UpdateOp,
        VarDeclarator, VarKind,
    },
    error::{ScriptError, SourceSpan},
    lexer::{Lexer, Token, TokenKind},
};
use std::sync::Arc;

/// Hard AST nesting / spine-height bound so parsing, validation, evaluation, and `Drop`
/// remain far below the 1 MiB default thread stack even in unoptimized debug builds.
const MAX_PARSE_DEPTH: usize = 48;

/// Boxed error keeps every `Result<T, Box<ScriptError>>` stack temporary minimal in debug frames.
type PResult<T> = Result<T, Box<ScriptError>>;

#[cold]
fn syntax_err(message: impl Into<String>, span: SourceSpan) -> Box<ScriptError> {
    Box::new(ScriptError::Syntax {
        message: message.into(),
        span,
    })
}

#[cold]
fn forbidden_syntax(feature: impl Into<String>, span: SourceSpan) -> Box<ScriptError> {
    Box::new(ScriptError::ForbiddenSyntax {
        feature: feature.into(),
        span,
    })
}

pub(crate) fn parse_program(src: &str) -> Result<Program, ScriptError> {
    let iris_header = Lexer::extract_iris_header(src);
    let mut parser = Parser::new(src).map_err(|e| *e)?;
    let mut body = Vec::new();
    while !parser.at(TokenKind::Eof) {
        body.push(parser.parse_module_item().map_err(|e| *e)?);
    }
    Ok(Program { body, iris_header })
}

#[derive(Clone)]
struct Parser<'a> {
    lexer: Lexer<'a>,
    cur: Token,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> PResult<Self> {
        let mut lexer = Lexer::new(src);
        let cur = lexer.next_token().map_err(Box::new)?;
        Ok(Self {
            lexer,
            cur,
            depth: 0,
        })
    }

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

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn bump(&mut self) -> PResult<Token> {
        let next = self.lexer.next_token().map_err(Box::new)?;
        Ok(std::mem::replace(&mut self.cur, next))
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.cur.kind == kind
    }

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

    fn expect_ident(&mut self) -> PResult<(String, SourceSpan)> {
        let span = self.cur.span;
        match &self.cur.kind {
            TokenKind::Ident(name) => {
                let name = name.clone();
                self.bump()?;
                Ok((name, span))
            }
            // Contextual identifier `async` is allowed as an identifier name.
            TokenKind::KwAsync => {
                self.bump()?;
                Ok(("async".to_owned(), span))
            }
            _ => Err(syntax_err("expected identifier", span)),
        }
    }

    fn expect_property_name(&mut self) -> PResult<(String, SourceSpan)> {
        let span = self.cur.span;
        let name = match &self.cur.kind {
            TokenKind::Ident(s) => s.clone(),
            TokenKind::KwAsync => "async".into(),
            TokenKind::KwAwait => "await".into(),
            TokenKind::KwBreak => "break".into(),
            TokenKind::KwCase => "case".into(),
            TokenKind::KwCatch => "catch".into(),
            TokenKind::KwConst => "const".into(),
            TokenKind::KwContinue => "continue".into(),
            TokenKind::KwDebugger => "debugger".into(),
            TokenKind::KwDefault => "default".into(),
            TokenKind::KwDelete => "delete".into(),
            TokenKind::KwDo => "do".into(),
            TokenKind::KwElse => "else".into(),
            TokenKind::KwExport => "export".into(),
            TokenKind::KwFalse => "false".into(),
            TokenKind::KwFinally => "finally".into(),
            TokenKind::KwFor => "for".into(),
            TokenKind::KwFunction => "function".into(),
            TokenKind::KwIf => "if".into(),
            TokenKind::KwImport => "import".into(),
            TokenKind::KwIn => "in".into(),
            TokenKind::KwInstanceof => "instanceof".into(),
            TokenKind::KwLet => "let".into(),
            TokenKind::KwNew => "new".into(),
            TokenKind::KwNull => "null".into(),
            TokenKind::KwReturn => "return".into(),
            TokenKind::KwSwitch => "switch".into(),
            TokenKind::KwThis => "this".into(),
            TokenKind::KwThrow => "throw".into(),
            TokenKind::KwTrue => "true".into(),
            TokenKind::KwTry => "try".into(),
            TokenKind::KwTypeof => "typeof".into(),
            TokenKind::KwVar => "var".into(),
            TokenKind::KwVoid => "void".into(),
            TokenKind::KwWhile => "while".into(),
            TokenKind::KwWith => "with".into(),
            _ => return Err(syntax_err("expected property name", span)),
        };
        self.bump()?;
        Ok((name, span))
    }

    fn consume_semicolon(&mut self) -> PResult<()> {
        if self.eat(TokenKind::Semicolon)? {
            return Ok(());
        }
        if self.cur.had_newline_before
            || matches!(self.cur.kind, TokenKind::RBrace | TokenKind::Eof)
        {
            return Ok(());
        }
        Err(syntax_err("expected `;`", self.cur.span))
    }

    fn peek_next(&self) -> PResult<Token> {
        let mut lx = self.lexer.clone();
        lx.next_token().map_err(Box::new)
    }

    fn is_contextual(&self, word: &str) -> bool {
        matches!(&self.cur.kind, TokenKind::Ident(s) if s == word)
    }

    fn parse_module_item(&mut self) -> PResult<ModuleItem> {
        if self.at(TokenKind::KwImport) {
            return Err(forbidden_syntax("import", self.cur.span));
        }
        if self.at(TokenKind::KwExport) {
            return self.parse_export();
        }
        Ok(ModuleItem::Stmt(Box::new(self.parse_stmt()?)))
    }

    fn parse_export(&mut self) -> PResult<ModuleItem> {
        let span = self.cur.span;
        self.bump()?; // 'export'
        if self.at(TokenKind::Star) {
            return Err(forbidden_syntax("export * from", span));
        }
        if self.eat(TokenKind::KwDefault)? {
            if self.at(TokenKind::KwFunction)
                || (self.at(TokenKind::KwAsync) && self.peek_is_function_same_line()?)
            {
                let func = self.parse_fn_decl(false)?;
                return Ok(ModuleItem::ExportDefault(ExportDefault::Fn(Arc::new(func))));
            }
            let expr = self.parse_assignment_expr(true)?;
            self.consume_semicolon()?;
            return Ok(ModuleItem::ExportDefault(ExportDefault::Expr(expr, span)));
        }
        if self.eat(TokenKind::LBrace)? {
            let mut specs = Vec::new();
            while !self.at(TokenKind::RBrace) {
                let (local, spec_span) = self.expect_ident()?;
                let exported = if self.is_contextual("as") {
                    self.bump()?;
                    self.expect_property_name()?.0
                } else {
                    local.clone()
                };
                specs.push(ExportSpecifier {
                    local,
                    exported,
                    span: spec_span,
                });
                if !self.eat(TokenKind::Comma)? {
                    break;
                }
            }
            self.expect(TokenKind::RBrace, "`}`")?;
            if self.is_contextual("from") {
                return Err(forbidden_syntax("export ... from", self.cur.span));
            }
            self.consume_semicolon()?;
            return Ok(ModuleItem::ExportNamed(specs));
        }
        if matches!(
            self.cur.kind,
            TokenKind::KwConst | TokenKind::KwLet | TokenKind::KwVar
        ) {
            let (kind, decls) = self.parse_var_stmt_inner(true)?;
            self.consume_semicolon()?;
            return Ok(ModuleItem::ExportDecl(ExportDecl::Var(kind, decls)));
        }
        if self.at(TokenKind::KwFunction)
            || (self.at(TokenKind::KwAsync) && self.peek_is_function_same_line()?)
        {
            let func = self.parse_fn_decl(true)?;
            return Ok(ModuleItem::ExportDecl(ExportDecl::Fn(Arc::new(func))));
        }
        Err(syntax_err("unsupported export declaration", self.cur.span))
    }

    fn peek_is_function_same_line(&self) -> PResult<bool> {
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
            TokenKind::KwAsync if self.peek_is_function_same_line()? => {
                Ok(Stmt::Fn(Arc::new(self.parse_fn_decl(true)?)))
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
            TokenKind::Ident(_) | TokenKind::KwAsync
                if self.peek_next()?.kind == TokenKind::Colon =>
            {
                let (label, _) = self.expect_ident()?;
                self.expect(TokenKind::Colon, "`:`")?;
                let body = self.parse_stmt()?;
                Ok(Stmt::Labeled {
                    label,
                    body: Box::new(body),
                })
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
        let label = if !self.cur.had_newline_before
            && matches!(self.cur.kind, TokenKind::Ident(_) | TokenKind::KwAsync)
        {
            Some(self.expect_ident()?.0)
        } else {
            None
        };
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
        let span = self.cur.span;
        let kind = match self.cur.kind {
            TokenKind::KwConst => VarKind::Const,
            TokenKind::KwLet => VarKind::Let,
            TokenKind::KwVar => VarKind::Var,
            _ => return Err(syntax_err("expected variable declaration", span)),
        };
        self.bump()?;
        let mut decls = Vec::new();
        loop {
            let dspan = self.cur.span;
            let pattern = self.parse_pattern()?;
            let init = if self.eat(TokenKind::Eq)? {
                Some(self.parse_assignment_expr(allow_in)?)
            } else {
                if kind == VarKind::Const {
                    return Err(syntax_err(
                        "missing initializer in `const` declaration",
                        dspan,
                    ));
                }
                None
            };
            decls.push(VarDeclarator { pattern, init });
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        Ok((kind, decls))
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
        Ok(FnDecl {
            name,
            is_arrow: false,
            params,
            body,
            span,
        })
    }

    fn parse_param_list(&mut self) -> PResult<Vec<Param>> {
        self.expect(TokenKind::LParen, "`(`")?;
        let mut params = Vec::new();
        while !self.at(TokenKind::RParen) {
            if self.eat(TokenKind::DotDotDot)? {
                let pattern = self.parse_pattern()?;
                params.push(Param {
                    pattern,
                    default: None,
                    is_rest: true,
                });
                break;
            }
            let pattern = self.parse_pattern()?;
            let default = if self.eat(TokenKind::Eq)? {
                Some(self.parse_assignment_expr(true)?)
            } else {
                None
            };
            params.push(Param {
                pattern,
                default,
                is_rest: false,
            });
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        self.expect(TokenKind::RParen, "`)`")?;
        Ok(params)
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
                let mut elements = Vec::new();
                let mut rest = None;
                while !self.at(TokenKind::RBracket) {
                    if self.eat(TokenKind::Comma)? {
                        elements.push(None);
                        continue;
                    }
                    if self.eat(TokenKind::DotDotDot)? {
                        let rspan = self.cur.span;
                        let inner = self.parse_pattern()?;
                        rest = Some(Box::new((inner, rspan)));
                        let _ = self.eat(TokenKind::Comma)?;
                        break;
                    }
                    let pat = self.parse_pattern()?;
                    let default = if self.eat(TokenKind::Eq)? {
                        Some(self.parse_assignment_expr(true)?)
                    } else {
                        None
                    };
                    elements.push(Some(ArrayPatElem {
                        pattern: pat,
                        default,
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
                let mut props = Vec::new();
                let mut rest = None;
                while !self.at(TokenKind::RBrace) {
                    let pspan = self.cur.span;
                    if self.eat(TokenKind::DotDotDot)? {
                        let (name, rspan) = self.expect_ident()?;
                        rest = Some(Box::new((name, rspan)));
                        let _ = self.eat(TokenKind::Comma)?;
                        break;
                    }
                    let key = self.parse_prop_key()?;
                    let (value, default) = if self.eat(TokenKind::Colon)? {
                        let pat = self.parse_pattern()?;
                        let def = if self.eat(TokenKind::Eq)? {
                            Some(self.parse_assignment_expr(true)?)
                        } else {
                            None
                        };
                        (pat, def)
                    } else {
                        let PropKey::Ident(ref name, kspan) = key else {
                            return Err(syntax_err(
                                "shorthand object pattern requires identifier key",
                                pspan,
                            ));
                        };
                        let pat = Pattern::Ident(name.clone(), kspan);
                        let def = if self.eat(TokenKind::Eq)? {
                            Some(self.parse_assignment_expr(true)?)
                        } else {
                            None
                        };
                        (pat, def)
                    };
                    props.push(ObjectPatProp {
                        key,
                        value,
                        default,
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
            TokenKind::Str(s) => {
                let s = s.clone();
                self.bump()?;
                Ok(PropKey::Str(s, span))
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

    fn parse_if(&mut self) -> PResult<Stmt> {
        self.bump()?;
        self.expect(TokenKind::LParen, "`(`")?;
        let cond = self.parse_expr(true)?;
        self.expect(TokenKind::RParen, "`)`")?;
        let then_branch = Box::new(self.parse_stmt()?);
        let else_branch = if self.eat(TokenKind::KwElse)? {
            Some(Box::new(self.parse_stmt()?))
        } else {
            None
        };
        Ok(Stmt::If(Box::new(IfStmt {
            cond,
            then_branch,
            else_branch,
        })))
    }

    fn parse_while(&mut self) -> PResult<Stmt> {
        self.bump()?;
        self.expect(TokenKind::LParen, "`(`")?;
        let cond = Box::new(self.parse_expr(true)?);
        self.expect(TokenKind::RParen, "`)`")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::While { cond, body })
    }

    fn parse_do_while(&mut self) -> PResult<Stmt> {
        self.bump()?;
        let body = Box::new(self.parse_stmt()?);
        self.expect(TokenKind::KwWhile, "`while`")?;
        self.expect(TokenKind::LParen, "`(`")?;
        let cond = Box::new(self.parse_expr(true)?);
        self.expect(TokenKind::RParen, "`)`")?;
        let _ = self.eat(TokenKind::Semicolon)?;
        Ok(Stmt::DoWhile { body, cond })
    }

    fn parse_for(&mut self) -> PResult<Stmt> {
        let span = self.cur.span;
        self.bump()?; // 'for'
        self.expect(TokenKind::LParen, "`(`")?;
        if self.eat(TokenKind::Semicolon)? {
            return self.parse_c_for_rest(None);
        }
        self.parse_for_non_empty_init(span)
    }

    fn parse_for_non_empty_init(&mut self, span: SourceSpan) -> PResult<Stmt> {
        if matches!(
            self.cur.kind,
            TokenKind::KwConst | TokenKind::KwLet | TokenKind::KwVar
        ) {
            let kind = match self.cur.kind {
                TokenKind::KwConst => VarKind::Const,
                TokenKind::KwLet => VarKind::Let,
                TokenKind::KwVar => VarKind::Var,
                _ => unreachable!(),
            };
            let saved = self.clone();
            self.bump()?;
            let pat = self.parse_pattern()?;
            if self.is_contextual("of") {
                self.bump()?;
                let right = self.parse_assignment_expr(true)?;
                self.expect(TokenKind::RParen, "`)`")?;
                let body = Box::new(self.parse_stmt()?);
                return Ok(Stmt::ForOf(Box::new(ForEachStmt {
                    left: ForEachLeft::Var(kind, pat),
                    right,
                    body,
                    span,
                })));
            }
            if self.eat(TokenKind::KwIn)? {
                let right = self.parse_expr(true)?;
                self.expect(TokenKind::RParen, "`)`")?;
                let body = Box::new(self.parse_stmt()?);
                return Ok(Stmt::ForIn(Box::new(ForEachStmt {
                    left: ForEachLeft::Var(kind, pat),
                    right,
                    body,
                    span,
                })));
            }
            *self = saved;
            let (kind, decls) = self.parse_var_stmt_inner(false)?;
            self.expect(TokenKind::Semicolon, "`;`")?;
            return self.parse_c_for_rest(Some(ForInit::Var(kind, decls)));
        }

        let init_expr = self.parse_expr(false)?;
        if self.is_contextual("of") {
            let pat = expr_to_pattern(init_expr)?;
            self.bump()?;
            let right = self.parse_assignment_expr(true)?;
            self.expect(TokenKind::RParen, "`)`")?;
            let body = Box::new(self.parse_stmt()?);
            return Ok(Stmt::ForOf(Box::new(ForEachStmt {
                left: ForEachLeft::Target(pat),
                right,
                body,
                span,
            })));
        }
        if self.eat(TokenKind::KwIn)? {
            let pat = expr_to_pattern(init_expr)?;
            let right = self.parse_expr(true)?;
            self.expect(TokenKind::RParen, "`)`")?;
            let body = Box::new(self.parse_stmt()?);
            return Ok(Stmt::ForIn(Box::new(ForEachStmt {
                left: ForEachLeft::Target(pat),
                right,
                body,
                span,
            })));
        }
        self.expect(TokenKind::Semicolon, "`;`")?;
        self.parse_c_for_rest(Some(ForInit::Expr(init_expr)))
    }

    fn parse_c_for_rest(&mut self, init: Option<ForInit>) -> PResult<Stmt> {
        let cond = if self.at(TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expr(true)?)
        };
        self.expect(TokenKind::Semicolon, "`;`")?;
        let update = if self.at(TokenKind::RParen) {
            None
        } else {
            Some(self.parse_expr(true)?)
        };
        self.expect(TokenKind::RParen, "`)`")?;
        let body = Box::new(self.parse_stmt()?);
        Ok(Stmt::For(Box::new(ForStmt {
            init,
            cond,
            update,
            body,
        })))
    }

    fn parse_switch(&mut self) -> PResult<Stmt> {
        self.bump()?;
        self.expect(TokenKind::LParen, "`(`")?;
        let discriminant = self.parse_expr(true)?;
        self.expect(TokenKind::RParen, "`)`")?;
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
        let finally_block = if self.eat(TokenKind::KwFinally)? {
            Some(self.parse_block_stmts()?)
        } else {
            None
        };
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
        if !matches!(
            self.cur.kind,
            TokenKind::KwAsync | TokenKind::Ident(_) | TokenKind::LParen
        ) {
            return Ok(None);
        }
        let saved = self.clone();
        let span = self.cur.span;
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
        let params = if matches!(self.cur.kind, TokenKind::Ident(_) | TokenKind::KwAsync) {
            let next = self.peek_next()?;
            if !next.had_newline_before && next.kind == TokenKind::Arrow {
                let (name, pspan) = self.expect_ident()?;
                vec![Param {
                    pattern: Pattern::Ident(name, pspan),
                    default: None,
                    is_rest: false,
                }]
            } else {
                *self = saved;
                return Ok(None);
            }
        } else if self.at(TokenKind::LParen) {
            match self.parse_param_list() {
                Ok(params) if !self.cur.had_newline_before && self.at(TokenKind::Arrow) => params,
                _ => {
                    *self = saved;
                    return Ok(None);
                }
            }
        } else {
            *self = saved;
            return Ok(None);
        };
        self.expect(TokenKind::Arrow, "`=>`")?;
        let body = if self.at(TokenKind::LBrace) {
            FnBody::Block(self.parse_block_stmts()?)
        } else {
            FnBody::Expr(Box::new(self.parse_assignment_expr(allow_in)?))
        };
        Ok(Some(Expr::Fn(Arc::new(FnDecl {
            name: None,
            is_arrow: true,
            params,
            body,
            span,
        }))))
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

    fn parse_binary_tail(&mut self, mut left: Expr, min_prec: u8, allow_in: bool) -> PResult<Expr> {
        let saved_depth = self.depth;
        while let Some((prec, right_assoc, op)) = binary_op_info(&self.cur.kind, allow_in) {
            if prec < min_prec {
                break;
            }
            if let Err(err) = self.enter() {
                self.depth = saved_depth;
                return Err(err);
            }
            let span = self.cur.span;
            if let Err(err) = self.bump() {
                self.depth = saved_depth;
                return Err(err);
            }
            let next_min = if right_assoc { prec } else { prec + 1 };
            let right = match self.parse_binary_expr(next_min, allow_in) {
                Ok(r) => r,
                Err(err) => {
                    self.depth = saved_depth;
                    return Err(err);
                }
            };
            left = match op {
                ParsedOp::Logical(lop) => Expr::Logical {
                    op: lop,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                },
                ParsedOp::Binary(bop) => Expr::Binary {
                    op: bop,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                },
            };
        }
        self.depth = saved_depth;
        Ok(left)
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        if unary_op_for(&self.cur.kind).is_some()
            || matches!(
                self.cur.kind,
                TokenKind::KwAwait | TokenKind::PlusPlus | TokenKind::MinusMinus
            )
        {
            return self.parse_unary_op();
        }
        self.parse_call_and_member()
    }

    fn parse_unary_op(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        if let Some(op) = unary_op_for(&self.cur.kind) {
            self.enter()?;
            self.bump()?;
            let res = self.parse_unary().map(|expr| Expr::Unary {
                op,
                expr: Box::new(expr),
                span,
            });
            self.leave();
            return res;
        }
        if self.cur.kind == TokenKind::KwAwait {
            self.enter()?;
            self.bump()?;
            let res = self.parse_unary().map(|expr| Expr::Await {
                expr: Box::new(expr),
                span,
            });
            self.leave();
            return res;
        }
        let op = if self.cur.kind == TokenKind::PlusPlus {
            UpdateOp::Inc
        } else {
            UpdateOp::Dec
        };
        self.enter()?;
        self.bump()?;
        let target = self.parse_unary();
        self.leave();
        let target = target?;
        validate_update_target(&target)?;
        Ok(Expr::Update {
            op,
            prefix: true,
            target: Box::new(target),
            span,
        })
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

    fn parse_call_and_member_tail(&mut self, mut expr: Expr) -> PResult<Expr> {
        let saved_depth = self.depth;
        loop {
            match self.cur.kind {
                TokenKind::Dot => {
                    self.enter()?;
                    let span = self.cur.span;
                    self.bump()?;
                    let (name, nspan) = self.expect_property_name()?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: Box::new(MemberProp::Ident(name, nspan)),
                        optional: false,
                        span,
                    };
                }
                TokenKind::LBracket => {
                    self.enter()?;
                    let span = self.cur.span;
                    self.bump()?;
                    let idx = self.parse_expr(true)?;
                    self.expect(TokenKind::RBracket, "`]`")?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: Box::new(MemberProp::Computed(Box::new(idx))),
                        optional: false,
                        span,
                    };
                }
                TokenKind::LParen => {
                    self.enter()?;
                    let span = self.cur.span;
                    let args = self.parse_call_args()?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: false,
                        span,
                    };
                }
                TokenKind::QuestionDot => {
                    let res = self.parse_optional_chain(expr);
                    self.depth = saved_depth;
                    return res;
                }
                _ => break,
            }
        }
        self.depth = saved_depth;
        if !self.cur.had_newline_before
            && matches!(self.cur.kind, TokenKind::PlusPlus | TokenKind::MinusMinus)
        {
            let span = self.cur.span;
            let op = if self.cur.kind == TokenKind::PlusPlus {
                UpdateOp::Inc
            } else {
                UpdateOp::Dec
            };
            self.bump()?;
            validate_update_target(&expr)?;
            return Ok(Expr::Update {
                op,
                prefix: false,
                target: Box::new(expr),
                span,
            });
        }
        Ok(expr)
    }

    fn parse_optional_chain(&mut self, base: Expr) -> PResult<Expr> {
        let chain_span = base.span();
        let mut chain_steps = Vec::new();
        loop {
            match self.cur.kind {
                TokenKind::Dot => {
                    self.enter()?;
                    let span = self.cur.span;
                    self.bump()?;
                    let (name, nspan) = self.expect_property_name()?;
                    chain_steps.push(ChainStep::Member {
                        property: MemberProp::Ident(name, nspan),
                        optional: false,
                        span,
                    });
                }
                TokenKind::LBracket => {
                    self.enter()?;
                    let span = self.cur.span;
                    self.bump()?;
                    let idx = self.parse_expr(true)?;
                    self.expect(TokenKind::RBracket, "`]`")?;
                    chain_steps.push(ChainStep::Member {
                        property: MemberProp::Computed(Box::new(idx)),
                        optional: false,
                        span,
                    });
                }
                TokenKind::LParen => {
                    self.enter()?;
                    let span = self.cur.span;
                    let args = self.parse_call_args()?;
                    chain_steps.push(ChainStep::Call {
                        args,
                        optional: false,
                        span,
                    });
                }
                TokenKind::QuestionDot => {
                    self.enter()?;
                    let span = self.cur.span;
                    self.bump()?;
                    if self.at(TokenKind::LBracket) {
                        self.bump()?;
                        let idx = self.parse_expr(true)?;
                        self.expect(TokenKind::RBracket, "`]`")?;
                        chain_steps.push(ChainStep::Member {
                            property: MemberProp::Computed(Box::new(idx)),
                            optional: true,
                            span,
                        });
                    } else if self.at(TokenKind::LParen) {
                        let args = self.parse_call_args()?;
                        chain_steps.push(ChainStep::Call {
                            args,
                            optional: true,
                            span,
                        });
                    } else {
                        let (name, nspan) = self.expect_property_name()?;
                        chain_steps.push(ChainStep::Member {
                            property: MemberProp::Ident(name, nspan),
                            optional: true,
                            span,
                        });
                    }
                }
                _ => break,
            }
        }
        Ok(Expr::OptionalChain {
            base: Box::new(base),
            steps: chain_steps,
            span: chain_span,
        })
    }

    fn parse_call_args(&mut self) -> PResult<Vec<CallArg>> {
        self.expect(TokenKind::LParen, "`(`")?;
        let mut args = Vec::new();
        while !self.at(TokenKind::RParen) {
            if self.eat(TokenKind::DotDotDot)? {
                args.push(CallArg::Spread(self.parse_assignment_expr(true)?));
            } else {
                args.push(CallArg::Expr(self.parse_assignment_expr(true)?));
            }
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        self.expect(TokenKind::RParen, "`)`")?;
        Ok(args)
    }

    fn parse_new_expr(&mut self) -> PResult<Expr> {
        let saved_depth = self.depth;
        self.enter()?;
        let span = self.cur.span;
        self.bump()?;
        let mut callee = if self.at(TokenKind::KwNew) {
            self.parse_new_expr()?
        } else {
            self.parse_primary()?
        };
        loop {
            match self.cur.kind {
                TokenKind::Dot => {
                    self.enter()?;
                    let mspan = self.cur.span;
                    self.bump()?;
                    let (name, nspan) = self.expect_property_name()?;
                    callee = Expr::Member {
                        object: Box::new(callee),
                        property: Box::new(MemberProp::Ident(name, nspan)),
                        optional: false,
                        span: mspan,
                    };
                }
                TokenKind::LBracket => {
                    self.enter()?;
                    let mspan = self.cur.span;
                    self.bump()?;
                    let idx = self.parse_expr(true)?;
                    self.expect(TokenKind::RBracket, "`]`")?;
                    callee = Expr::Member {
                        object: Box::new(callee),
                        property: Box::new(MemberProp::Computed(Box::new(idx))),
                        optional: false,
                        span: mspan,
                    };
                }
                _ => break,
            }
        }
        let args = if self.at(TokenKind::LParen) {
            self.parse_call_args()?
        } else {
            Vec::new()
        };
        self.depth = saved_depth;
        Ok(Expr::New {
            callee: Box::new(callee),
            args,
            span,
        })
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        match &self.cur.kind {
            TokenKind::LParen => {
                self.bump()?;
                let expr = self.parse_expr(true)?;
                self.expect(TokenKind::RParen, "`)`")?;
                Ok(expr)
            }
            TokenKind::LBracket => self.parse_array_literal(),
            TokenKind::LBrace => self.parse_object_literal(),
            _ => self.parse_primary_leaf(),
        }
    }

    fn parse_primary_leaf(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        match &self.cur.kind {
            TokenKind::KwImport => {
                let next = self.peek_next()?;
                let feature = if next.kind == TokenKind::Dot {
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
            | TokenKind::Ident(_) => {
                let tok = self.bump()?;
                Ok(match tok.kind {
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
                    TokenKind::Ident(name) if name == "undefined" => Expr::Undefined(span),
                    TokenKind::Ident(name) => Expr::Ident(name, span),
                    _ => unreachable!(),
                })
            }
            TokenKind::Slash | TokenKind::SlashEq => {
                let tok = self
                    .lexer
                    .scan_regex_from(self.cur.byte_start, span)
                    .map_err(Box::new)?;
                self.cur = self.lexer.next_token().map_err(Box::new)?;
                let TokenKind::Regex(spec) = tok.kind else {
                    unreachable!();
                };
                Ok(Expr::Regex { spec, span })
            }
            TokenKind::TemplateHead(_) => {
                let TokenKind::TemplateHead(head) = self.bump()?.kind else {
                    unreachable!();
                };
                self.parse_template(head, span)
            }
            TokenKind::KwAsync if self.peek_is_function_same_line()? => {
                Ok(Expr::Fn(Arc::new(self.parse_fn_decl(false)?)))
            }
            TokenKind::KwAsync => {
                self.bump()?;
                Ok(Expr::Ident("async".into(), span))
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
            let expr = self.parse_expr(true)?;
            parts.push(TemplatePart::Expr(expr));
            if !self.at(TokenKind::RBrace) {
                return Err(syntax_err(
                    "expected `}` to close template interpolation",
                    self.cur.span,
                ));
            }
            let after_rbrace = self.cur.byte_start + 1;
            let cont_span = SourceSpan::new(self.cur.span.line, self.cur.span.column + 1);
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
                TokenKind::TemplateMiddle(mid) => {
                    if !mid.is_empty() {
                        parts.push(TemplatePart::Literal(mid));
                    }
                }
                _ => unreachable!(),
            }
        }
        Ok(Expr::Template { parts, span })
    }

    fn parse_array_literal(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        self.bump()?; // '['
        let mut elements = Vec::new();
        while !self.at(TokenKind::RBracket) {
            if self.eat(TokenKind::Comma)? {
                elements.push(ArrayElem::Hole);
                continue;
            }
            if self.eat(TokenKind::DotDotDot)? {
                elements.push(ArrayElem::Spread(self.parse_assignment_expr(true)?));
            } else {
                elements.push(ArrayElem::Expr(self.parse_assignment_expr(true)?));
            }
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        self.expect(TokenKind::RBracket, "`]`")?;
        Ok(Expr::Array { elements, span })
    }

    fn parse_object_literal(&mut self) -> PResult<Expr> {
        let span = self.cur.span;
        self.bump()?; // '{'
        let mut props = Vec::new();
        while !self.at(TokenKind::RBrace) {
            let pspan = self.cur.span;
            if self.eat(TokenKind::DotDotDot)? {
                let expr = self.parse_assignment_expr(true)?;
                props.push(ObjProp::Spread(expr, pspan));
            } else {
                let mut is_async_method = false;
                if self.at(TokenKind::KwAsync) {
                    let next = self.peek_next()?;
                    if !next.had_newline_before
                        && !matches!(
                            next.kind,
                            TokenKind::Colon
                                | TokenKind::Comma
                                | TokenKind::RBrace
                                | TokenKind::LParen
                        )
                    {
                        is_async_method = true;
                        self.bump()?;
                    }
                }
                let key = self.parse_prop_key()?;
                if self.at(TokenKind::LParen) {
                    let params = self.parse_param_list()?;
                    let body = FnBody::Block(self.parse_block_stmts()?);
                    let value = Expr::Fn(Arc::new(FnDecl {
                        name: None,
                        is_arrow: false,
                        params,
                        body,
                        span: pspan,
                    }));
                    props.push(ObjProp::KeyValue {
                        key,
                        value,
                        span: pspan,
                    });
                } else if self.eat(TokenKind::Colon)? {
                    if is_async_method {
                        return Err(syntax_err("unexpected `async` before property", pspan));
                    }
                    let value = self.parse_assignment_expr(true)?;
                    props.push(ObjProp::KeyValue {
                        key,
                        value,
                        span: pspan,
                    });
                } else {
                    if is_async_method {
                        return Err(syntax_err("unexpected `async` in object literal", pspan));
                    }
                    let PropKey::Ident(ref name, kspan) = key else {
                        return Err(syntax_err(
                            "shorthand property must be an identifier",
                            pspan,
                        ));
                    };
                    let value = Expr::Ident(name.clone(), kspan);
                    props.push(ObjProp::KeyValue {
                        key,
                        value,
                        span: pspan,
                    });
                }
            }
            if !self.eat(TokenKind::Comma)? {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "`}`")?;
        Ok(Expr::Object { props, span })
    }
}

enum ParsedOp {
    Binary(BinOp),
    Logical(LogicalOp),
}

fn assign_op_for(kind: &TokenKind) -> Option<AssignOp> {
    Some(match kind {
        TokenKind::Eq => AssignOp::Assign,
        TokenKind::PlusEq => AssignOp::AddAssign,
        TokenKind::MinusEq => AssignOp::SubAssign,
        TokenKind::StarEq => AssignOp::MulAssign,
        TokenKind::SlashEq => AssignOp::DivAssign,
        TokenKind::PercentEq => AssignOp::ModAssign,
        TokenKind::StarStarEq => AssignOp::PowAssign,
        TokenKind::LtLtEq => AssignOp::ShlAssign,
        TokenKind::GtGtEq => AssignOp::ShrAssign,
        TokenKind::GtGtGtEq => AssignOp::UshrAssign,
        TokenKind::AmpEq => AssignOp::BitAndAssign,
        TokenKind::PipeEq => AssignOp::BitOrAssign,
        TokenKind::CaretEq => AssignOp::BitXorAssign,
        TokenKind::AmpAmpEq => AssignOp::AndAssign,
        TokenKind::PipePipeEq => AssignOp::OrAssign,
        TokenKind::QuestionQuestionEq => AssignOp::NullishAssign,
        _ => return None,
    })
}

fn unary_op_for(kind: &TokenKind) -> Option<UnaryOp> {
    Some(match kind {
        TokenKind::Plus => UnaryOp::Pos,
        TokenKind::Minus => UnaryOp::Neg,
        TokenKind::Bang => UnaryOp::Not,
        TokenKind::Tilde => UnaryOp::BitNot,
        TokenKind::KwTypeof => UnaryOp::Typeof,
        TokenKind::KwVoid => UnaryOp::Void,
        TokenKind::KwDelete => UnaryOp::Delete,
        _ => return None,
    })
}

fn binary_op_info(kind: &TokenKind, allow_in: bool) -> Option<(u8, bool, ParsedOp)> {
    Some(match kind {
        TokenKind::QuestionQuestion => (1, false, ParsedOp::Logical(LogicalOp::Nullish)),
        TokenKind::PipePipe => (2, false, ParsedOp::Logical(LogicalOp::Or)),
        TokenKind::AmpAmp => (3, false, ParsedOp::Logical(LogicalOp::And)),
        TokenKind::Pipe => (4, false, ParsedOp::Binary(BinOp::BitOr)),
        TokenKind::Caret => (5, false, ParsedOp::Binary(BinOp::BitXor)),
        TokenKind::Amp => (6, false, ParsedOp::Binary(BinOp::BitAnd)),
        TokenKind::EqEq => (7, false, ParsedOp::Binary(BinOp::Eq)),
        TokenKind::BangEq => (7, false, ParsedOp::Binary(BinOp::Neq)),
        TokenKind::EqEqEq => (7, false, ParsedOp::Binary(BinOp::StrictEq)),
        TokenKind::BangEqEq => (7, false, ParsedOp::Binary(BinOp::StrictNeq)),
        TokenKind::Lt => (8, false, ParsedOp::Binary(BinOp::Lt)),
        TokenKind::LtEq => (8, false, ParsedOp::Binary(BinOp::Lte)),
        TokenKind::Gt => (8, false, ParsedOp::Binary(BinOp::Gt)),
        TokenKind::GtEq => (8, false, ParsedOp::Binary(BinOp::Gte)),
        TokenKind::KwIn if allow_in => (8, false, ParsedOp::Binary(BinOp::In)),
        TokenKind::KwInstanceof => (8, false, ParsedOp::Binary(BinOp::Instanceof)),
        TokenKind::LtLt => (9, false, ParsedOp::Binary(BinOp::Shl)),
        TokenKind::GtGt => (9, false, ParsedOp::Binary(BinOp::Shr)),
        TokenKind::GtGtGt => (9, false, ParsedOp::Binary(BinOp::Ushr)),
        TokenKind::Plus => (10, false, ParsedOp::Binary(BinOp::Add)),
        TokenKind::Minus => (10, false, ParsedOp::Binary(BinOp::Sub)),
        TokenKind::Star => (11, false, ParsedOp::Binary(BinOp::Mul)),
        TokenKind::Slash => (11, false, ParsedOp::Binary(BinOp::Div)),
        TokenKind::Percent => (11, false, ParsedOp::Binary(BinOp::Mod)),
        TokenKind::StarStar => (12, true, ParsedOp::Binary(BinOp::Pow)),
        _ => return None,
    })
}

fn validate_update_target(expr: &Expr) -> PResult<()> {
    match expr {
        Expr::Ident(_, _)
        | Expr::Member {
            optional: false, ..
        } => Ok(()),
        _ => Err(syntax_err("invalid update expression target", expr.span())),
    }
}

fn expr_to_assign_target(expr: Expr, allow_pattern: bool) -> PResult<AssignTarget> {
    match expr {
        Expr::Ident(name, span) => Ok(AssignTarget::Ident(name, span)),
        Expr::Member {
            object,
            property,
            optional: false,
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

fn expr_to_pattern(expr: Expr) -> PResult<Pattern> {
    match expr {
        Expr::Ident(name, span) => Ok(Pattern::Ident(name, span)),
        Expr::Array { elements, span } => {
            let mut out = Vec::new();
            let mut rest = None;
            let len = elements.len();
            for (idx, elem) in elements.into_iter().enumerate() {
                match elem {
                    ArrayElem::Hole => out.push(None),
                    ArrayElem::Spread(inner) => {
                        if idx + 1 != len {
                            return Err(syntax_err(
                                "rest element must be last in array pattern",
                                inner.span(),
                            ));
                        }
                        let rspan = inner.span();
                        rest = Some(Box::new((expr_to_pattern(inner)?, rspan)));
                    }
                    ArrayElem::Expr(Expr::Assign {
                        op: AssignOp::Assign,
                        target,
                        value,
                        ..
                    }) => match *target {
                        AssignTarget::Ident(name, nspan) => out.push(Some(ArrayPatElem {
                            pattern: Pattern::Ident(name, nspan),
                            default: Some(*value),
                        })),
                        AssignTarget::Pattern(pat) => out.push(Some(ArrayPatElem {
                            pattern: *pat,
                            default: Some(*value),
                        })),
                        other => {
                            return Err(syntax_err(
                                "invalid destructuring default target",
                                match other {
                                    AssignTarget::Member { span, .. } => span,
                                    _ => span,
                                },
                            ));
                        }
                    },
                    ArrayElem::Expr(inner) => out.push(Some(ArrayPatElem {
                        pattern: expr_to_pattern(inner)?,
                        default: None,
                    })),
                }
            }
            Ok(Pattern::Array {
                elements: out,
                rest,
                span,
            })
        }
        Expr::Object { props, span } => {
            let mut out = Vec::new();
            let mut rest = None;
            let len = props.len();
            for (idx, prop) in props.into_iter().enumerate() {
                match prop {
                    ObjProp::Spread(Expr::Ident(name, rspan), _) if idx + 1 == len => {
                        rest = Some(Box::new((name, rspan)));
                    }
                    ObjProp::Spread(other, _) => {
                        return Err(syntax_err("invalid object rest target", other.span()));
                    }
                    ObjProp::KeyValue { key, value, span } => {
                        let (pat, default) = match value {
                            Expr::Assign {
                                op: AssignOp::Assign,
                                target,
                                value,
                                ..
                            } => match *target {
                                AssignTarget::Ident(name, nspan) => {
                                    (Pattern::Ident(name, nspan), Some(*value))
                                }
                                AssignTarget::Pattern(pat) => (*pat, Some(*value)),
                                _ => {
                                    return Err(syntax_err(
                                        "invalid object destructuring default target",
                                        span,
                                    ));
                                }
                            },
                            other => (expr_to_pattern(other)?, None),
                        };
                        out.push(ObjectPatProp {
                            key,
                            value: pat,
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
