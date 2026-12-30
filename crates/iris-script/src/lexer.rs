//! UTF-8 ES JavaScript lexer with parser-driven regex and template continuation scanning.
use crate::error::{ScriptError, SourceSpan};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TokenKind {
    Eof,
    Ident(String),
    Number(f64),
    Str(String),
    TemplateNoSub(String),
    TemplateHead(String),
    TemplateMiddle(String),
    TemplateTail(String),
    Regex(Box<(String, String)>),
    // Keywords
    KwAsync,
    KwAwait,
    KwBreak,
    KwCase,
    KwCatch,
    KwConst,
    KwContinue,
    KwDebugger,
    KwDefault,
    KwDelete,
    KwDo,
    KwElse,
    KwExport,
    KwFalse,
    KwFinally,
    KwFor,
    KwFunction,
    KwIf,
    KwImport,
    KwIn,
    KwInstanceof,
    KwLet,
    KwNew,
    KwNull,
    KwReturn,
    KwSwitch,
    KwThis,
    KwThrow,
    KwTrue,
    KwTry,
    KwTypeof,
    KwVar,
    KwVoid,
    KwWhile,
    KwWith,
    // Punctuators
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Dot,
    DotDotDot,
    Semicolon,
    Comma,
    Colon,
    Question,
    QuestionDot,
    QuestionQuestion,
    QuestionQuestionEq,
    Arrow,
    Plus,
    PlusPlus,
    PlusEq,
    Minus,
    MinusMinus,
    MinusEq,
    Star,
    StarStar,
    StarEq,
    StarStarEq,
    Slash,
    SlashEq,
    Percent,
    PercentEq,
    Amp,
    AmpAmp,
    AmpEq,
    AmpAmpEq,
    Pipe,
    PipePipe,
    PipeEq,
    PipePipeEq,
    Caret,
    CaretEq,
    Tilde,
    Bang,
    BangEq,
    BangEqEq,
    Eq,
    EqEq,
    EqEqEq,
    Lt,
    LtEq,
    LtLt,
    LtLtEq,
    Gt,
    GtEq,
    GtGt,
    GtGtEq,
    GtGtGt,
    GtGtGtEq,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub span: SourceSpan,
    pub byte_start: usize,
    pub had_newline_before: bool,
}

#[derive(Clone)]
pub(crate) struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    pub(crate) fn span(&self) -> SourceSpan {
        SourceSpan::new(self.line, self.col)
    }

    pub(crate) fn extract_iris_header(src: &str) -> Option<String> {
        let first = src.lines().next()?;
        let rest = first.strip_prefix("// @iris ")?;
        Some(rest.trim().to_owned())
    }

    pub(crate) fn next_token(&mut self) -> Result<Token, ScriptError> {
        let had_newline = self.skip_ws_and_comments()?;
        let byte_start = self.pos;
        let span = self.span();
        if self.pos >= self.bytes.len() {
            return Ok(Token {
                kind: TokenKind::Eof,
                span,
                byte_start,
                had_newline_before: had_newline,
            });
        }
        let b = self.bytes[self.pos];
        let kind = match b {
            b'\'' | b'"' => self.scan_string(b, span)?,
            b'`' => self.scan_template_start(span)?,
            b'0'..=b'9' => self.scan_number(span)?,
            b'.' if self.peek_byte(1).is_some_and(|n| n.is_ascii_digit()) => {
                self.scan_number(span)?
            }
            b'(' => {
                self.advance_ascii(1);
                TokenKind::LParen
            }
            b')' => {
                self.advance_ascii(1);
                TokenKind::RParen
            }
            b'{' => {
                self.advance_ascii(1);
                TokenKind::LBrace
            }
            b'}' => {
                self.advance_ascii(1);
                TokenKind::RBrace
            }
            b'[' => {
                self.advance_ascii(1);
                TokenKind::LBracket
            }
            b']' => {
                self.advance_ascii(1);
                TokenKind::RBracket
            }
            b';' => {
                self.advance_ascii(1);
                TokenKind::Semicolon
            }
            b',' => {
                self.advance_ascii(1);
                TokenKind::Comma
            }
            b':' => {
                self.advance_ascii(1);
                TokenKind::Colon
            }
            b'~' => {
                self.advance_ascii(1);
                TokenKind::Tilde
            }
            b'.' => {
                if self.starts_with("...") {
                    self.advance_ascii(3);
                    TokenKind::DotDotDot
                } else {
                    self.advance_ascii(1);
                    TokenKind::Dot
                }
            }
            b'?' => {
                if self.starts_with("??=") {
                    self.advance_ascii(3);
                    TokenKind::QuestionQuestionEq
                } else if self.starts_with("??") {
                    self.advance_ascii(2);
                    TokenKind::QuestionQuestion
                } else if self.starts_with("?.")
                    && !self.peek_byte(2).is_some_and(|n| n.is_ascii_digit())
                {
                    self.advance_ascii(2);
                    TokenKind::QuestionDot
                } else {
                    self.advance_ascii(1);
                    TokenKind::Question
                }
            }
            b'+' => {
                if self.starts_with("++") {
                    self.advance_ascii(2);
                    TokenKind::PlusPlus
                } else if self.starts_with("+=") {
                    self.advance_ascii(2);
                    TokenKind::PlusEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Plus
                }
            }
            b'-' => {
                if self.starts_with("--") {
                    self.advance_ascii(2);
                    TokenKind::MinusMinus
                } else if self.starts_with("-=") {
                    self.advance_ascii(2);
                    TokenKind::MinusEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Minus
                }
            }
            b'*' => {
                if self.starts_with("**=") {
                    self.advance_ascii(3);
                    TokenKind::StarStarEq
                } else if self.starts_with("**") {
                    self.advance_ascii(2);
                    TokenKind::StarStar
                } else if self.starts_with("*=") {
                    self.advance_ascii(2);
                    TokenKind::StarEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Star
                }
            }
            b'/' => {
                if self.starts_with("/=") {
                    self.advance_ascii(2);
                    TokenKind::SlashEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Slash
                }
            }
            b'%' => {
                if self.starts_with("%=") {
                    self.advance_ascii(2);
                    TokenKind::PercentEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Percent
                }
            }
            b'&' => {
                if self.starts_with("&&=") {
                    self.advance_ascii(3);
                    TokenKind::AmpAmpEq
                } else if self.starts_with("&&") {
                    self.advance_ascii(2);
                    TokenKind::AmpAmp
                } else if self.starts_with("&=") {
                    self.advance_ascii(2);
                    TokenKind::AmpEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Amp
                }
            }
            b'|' => {
                if self.starts_with("||=") {
                    self.advance_ascii(3);
                    TokenKind::PipePipeEq
                } else if self.starts_with("||") {
                    self.advance_ascii(2);
                    TokenKind::PipePipe
                } else if self.starts_with("|=") {
                    self.advance_ascii(2);
                    TokenKind::PipeEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Pipe
                }
            }
            b'^' => {
                if self.starts_with("^=") {
                    self.advance_ascii(2);
                    TokenKind::CaretEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Caret
                }
            }
            b'!' => {
                if self.starts_with("!==") {
                    self.advance_ascii(3);
                    TokenKind::BangEqEq
                } else if self.starts_with("!=") {
                    self.advance_ascii(2);
                    TokenKind::BangEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Bang
                }
            }
            b'=' => {
                if self.starts_with("===") {
                    self.advance_ascii(3);
                    TokenKind::EqEqEq
                } else if self.starts_with("==") {
                    self.advance_ascii(2);
                    TokenKind::EqEq
                } else if self.starts_with("=>") {
                    self.advance_ascii(2);
                    TokenKind::Arrow
                } else {
                    self.advance_ascii(1);
                    TokenKind::Eq
                }
            }
            b'<' => {
                if self.starts_with("<<=") {
                    self.advance_ascii(3);
                    TokenKind::LtLtEq
                } else if self.starts_with("<<") {
                    self.advance_ascii(2);
                    TokenKind::LtLt
                } else if self.starts_with("<=") {
                    self.advance_ascii(2);
                    TokenKind::LtEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.starts_with(">>>=") {
                    self.advance_ascii(4);
                    TokenKind::GtGtGtEq
                } else if self.starts_with(">>>") {
                    self.advance_ascii(3);
                    TokenKind::GtGtGt
                } else if self.starts_with(">>=") {
                    self.advance_ascii(3);
                    TokenKind::GtGtEq
                } else if self.starts_with(">>") {
                    self.advance_ascii(2);
                    TokenKind::GtGt
                } else if self.starts_with(">=") {
                    self.advance_ascii(2);
                    TokenKind::GtEq
                } else {
                    self.advance_ascii(1);
                    TokenKind::Gt
                }
            }
            _ => {
                let ch = self.peek_char().unwrap();
                if is_ident_start(ch) {
                    self.scan_ident()
                } else {
                    return Err(ScriptError::Syntax {
                        message: format!("unexpected character `{ch}`"),
                        span,
                    });
                }
            }
        };
        Ok(Token {
            kind,
            span,
            byte_start,
            had_newline_before: had_newline,
        })
    }

    /// Rescan a `/` or `/=` token starting at `byte_start` as a regex literal `/pattern/flags`.
    pub(crate) fn scan_regex_from(
        &mut self,
        byte_start: usize,
        span: SourceSpan,
    ) -> Result<Token, ScriptError> {
        self.pos = byte_start;
        self.line = span.line;
        self.col = span.column;
        debug_assert_eq!(self.bytes.get(self.pos), Some(&b'/'));
        self.advance_ascii(1);
        let mut pattern = String::new();
        let mut in_class = false;
        let mut closed = false;
        while let Some(ch) = self.peek_char() {
            match ch {
                '\n' | '\r' | '\u{2028}' | '\u{2029}' => break,
                '\\' => {
                    pattern.push(self.bump_char().unwrap());
                    let Some(next) = self.bump_char() else {
                        break;
                    };
                    if matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                        return Err(ScriptError::Syntax {
                            message: "unterminated regex literal".into(),
                            span,
                        });
                    }
                    pattern.push(next);
                }
                '[' => {
                    in_class = true;
                    pattern.push(self.bump_char().unwrap());
                }
                ']' => {
                    in_class = false;
                    pattern.push(self.bump_char().unwrap());
                }
                '/' if !in_class => {
                    self.advance_ascii(1);
                    closed = true;
                    break;
                }
                _ => pattern.push(self.bump_char().unwrap()),
            }
        }
        if !closed {
            return Err(ScriptError::Syntax {
                message: "unterminated regex literal".into(),
                span,
            });
        }
        let mut flags = String::new();
        while let Some(ch) = self.peek_char() {
            if is_ident_continue(ch) {
                flags.push(self.bump_char().unwrap());
            } else {
                break;
            }
        }
        Ok(Token {
            kind: TokenKind::Regex(Box::new((pattern, flags))),
            span,
            byte_start,
            had_newline_before: false,
        })
    }

    /// Continue scanning a template literal immediately after the closing `}` of `${expr}`.
    pub(crate) fn scan_template_continuation(
        &mut self,
        after_rbrace_byte: usize,
        span: SourceSpan,
    ) -> Result<Token, ScriptError> {
        self.pos = after_rbrace_byte;
        self.line = span.line;
        self.col = span.column;
        let (text, has_expr) = self.scan_template_chunk(span)?;
        let kind = if has_expr {
            TokenKind::TemplateMiddle(text)
        } else {
            TokenKind::TemplateTail(text)
        };
        Ok(Token {
            kind,
            span,
            byte_start: after_rbrace_byte,
            had_newline_before: false,
        })
    }

    fn scan_template_start(&mut self, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        self.advance_ascii(1); // opening '`'
        let (text, has_expr) = self.scan_template_chunk(span)?;
        Ok(if has_expr {
            TokenKind::TemplateHead(text)
        } else {
            TokenKind::TemplateNoSub(text)
        })
    }

    fn scan_template_chunk(&mut self, span: SourceSpan) -> Result<(String, bool), ScriptError> {
        let mut out = String::new();
        while let Some(ch) = self.peek_char() {
            match ch {
                '`' => {
                    self.advance_ascii(1);
                    return Ok((out, false));
                }
                '$' if self.peek_byte(1) == Some(b'{') => {
                    self.advance_ascii(2);
                    return Ok((out, true));
                }
                '\\' => {
                    self.advance_ascii(1);
                    self.scan_escape(&mut out, span)?;
                }
                '\r' => {
                    self.bump_char();
                    if self.peek_byte(0) == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push('\n');
                }
                _ => out.push(self.bump_char().unwrap()),
            }
        }
        Err(ScriptError::Syntax {
            message: "unterminated template literal".into(),
            span,
        })
    }

    fn scan_string(&mut self, quote: u8, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        self.advance_ascii(1);
        let mut out = String::new();
        while let Some(ch) = self.peek_char() {
            if ch as u32 == quote as u32 {
                self.advance_ascii(1);
                return Ok(TokenKind::Str(out));
            }
            if matches!(ch, '\n' | '\r') {
                return Err(ScriptError::Syntax {
                    message: "unterminated string literal".into(),
                    span,
                });
            }
            if ch == '\\' {
                self.advance_ascii(1);
                self.scan_escape(&mut out, span)?;
            } else {
                out.push(self.bump_char().unwrap());
            }
        }
        Err(ScriptError::Syntax {
            message: "unterminated string literal".into(),
            span,
        })
    }

    fn scan_escape(&mut self, out: &mut String, span: SourceSpan) -> Result<(), ScriptError> {
        let Some(ch) = self.bump_char() else {
            return Err(ScriptError::Syntax {
                message: "unterminated escape sequence".into(),
                span,
            });
        };
        match ch {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'v' => out.push('\u{000B}'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            '`' => out.push('`'),
            '$' => out.push('$'),
            '\n' => {}
            '\r' => {
                if self.peek_byte(0) == Some(b'\n') {
                    self.pos += 1;
                }
            }
            'x' => {
                let code = self.scan_hex_digits(2, span)?;
                out.push(char::from_u32(code).unwrap());
            }
            'u' => {
                if self.peek_byte(0) == Some(b'{') {
                    self.advance_ascii(1);
                    let mut val = 0u32;
                    let mut count = 0usize;
                    while let Some(c) = self.peek_char() {
                        if c == '}' {
                            self.advance_ascii(1);
                            break;
                        }
                        let Some(d) = c.to_digit(16) else {
                            return Err(ScriptError::Syntax {
                                message: "invalid unicode escape".into(),
                                span,
                            });
                        };
                        self.bump_char();
                        val = val
                            .checked_mul(16)
                            .and_then(|v| v.checked_add(d))
                            .ok_or_else(|| ScriptError::Syntax {
                                message: "unicode escape out of range".into(),
                                span,
                            })?;
                        count += 1;
                    }
                    if count == 0 {
                        return Err(ScriptError::Syntax {
                            message: "empty unicode escape".into(),
                            span,
                        });
                    }
                    let ch = char::from_u32(val).ok_or_else(|| ScriptError::Syntax {
                        message: "invalid unicode scalar value".into(),
                        span,
                    })?;
                    out.push(ch);
                } else {
                    let code = self.scan_hex_digits(4, span)?;
                    if (0xD800..=0xDBFF).contains(&code)
                        && self.starts_with("\\u")
                        && self.bytes.len() >= self.pos + 6
                    {
                        let saved = self.clone();
                        self.advance_ascii(2);
                        if let Ok(low) = self.scan_hex_digits(4, span)
                            && (0xDC00..=0xDFFF).contains(&low)
                        {
                            let combined = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                            if let Some(c) = char::from_u32(combined) {
                                out.push(c);
                                return Ok(());
                            }
                        }
                        *self = saved;
                    }
                    let ch = char::from_u32(code).ok_or_else(|| ScriptError::Syntax {
                        message: "invalid unicode escape".into(),
                        span,
                    })?;
                    out.push(ch);
                }
            }
            other => out.push(other),
        }
        Ok(())
    }

    fn scan_hex_digits(&mut self, n: usize, span: SourceSpan) -> Result<u32, ScriptError> {
        let mut val = 0u32;
        for _ in 0..n {
            let Some(ch) = self.bump_char() else {
                return Err(ScriptError::Syntax {
                    message: "incomplete hex escape".into(),
                    span,
                });
            };
            let Some(d) = ch.to_digit(16) else {
                return Err(ScriptError::Syntax {
                    message: "invalid hex digit in escape".into(),
                    span,
                });
            };
            val = (val << 4) | d;
        }
        Ok(val)
    }

    fn scan_number(&mut self, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        if self.starts_with("0x") || self.starts_with("0X") {
            self.advance_ascii(2);
            return self.scan_radix_int(16, span);
        }
        if self.starts_with("0b") || self.starts_with("0B") {
            self.advance_ascii(2);
            return self.scan_radix_int(2, span);
        }
        if self.starts_with("0o") || self.starts_with("0O") {
            self.advance_ascii(2);
            return self.scan_radix_int(8, span);
        }
        let mut buf = String::new();
        while let Some(b) = self.peek_byte(0) {
            if b.is_ascii_digit() {
                buf.push(b as char);
                self.advance_ascii(1);
            } else if b == b'_' {
                self.advance_ascii(1);
            } else {
                break;
            }
        }
        if self.peek_byte(0) == Some(b'.') && !self.starts_with("..") {
            buf.push('.');
            self.advance_ascii(1);
            while let Some(b) = self.peek_byte(0) {
                if b.is_ascii_digit() {
                    buf.push(b as char);
                    self.advance_ascii(1);
                } else if b == b'_' {
                    self.advance_ascii(1);
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek_byte(0), Some(b'e' | b'E')) {
            buf.push('e');
            self.advance_ascii(1);
            if matches!(self.peek_byte(0), Some(b'+' | b'-')) {
                buf.push(self.bytes[self.pos] as char);
                self.advance_ascii(1);
            }
            let exp_start = buf.len();
            while let Some(b) = self.peek_byte(0) {
                if b.is_ascii_digit() {
                    buf.push(b as char);
                    self.advance_ascii(1);
                } else if b == b'_' {
                    self.advance_ascii(1);
                } else {
                    break;
                }
            }
            if buf.len() == exp_start {
                return Err(ScriptError::Syntax {
                    message: "missing exponent digits in number literal".into(),
                    span,
                });
            }
        }
        let value = buf.parse::<f64>().map_err(|_| ScriptError::Syntax {
            message: format!("invalid number literal `{buf}`"),
            span,
        })?;
        Ok(TokenKind::Number(value))
    }

    fn scan_radix_int(&mut self, radix: u32, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        let mut buf = String::new();
        while let Some(b) = self.peek_byte(0) {
            if (b as char).is_digit(radix) {
                buf.push(b as char);
                self.advance_ascii(1);
            } else if b == b'_' {
                self.advance_ascii(1);
            } else {
                break;
            }
        }
        if buf.is_empty() {
            return Err(ScriptError::Syntax {
                message: "missing digits after radix prefix".into(),
                span,
            });
        }
        let val = u64::from_str_radix(&buf, radix)
            .map(|v| v as f64)
            .or_else(|_| {
                let mut acc = 0f64;
                for c in buf.chars() {
                    acc = acc * (radix as f64) + f64::from(c.to_digit(radix).unwrap());
                }
                Ok::<f64, ()>(acc)
            })
            .map_err(|()| ScriptError::Syntax {
                message: "invalid integer literal".into(),
                span,
            })?;
        Ok(TokenKind::Number(val))
    }

    fn scan_ident(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(ch) = self.peek_char() {
            if is_ident_continue(ch) {
                self.bump_char();
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        match text {
            "async" => TokenKind::KwAsync,
            "await" => TokenKind::KwAwait,
            "break" => TokenKind::KwBreak,
            "case" => TokenKind::KwCase,
            "catch" => TokenKind::KwCatch,
            "const" => TokenKind::KwConst,
            "continue" => TokenKind::KwContinue,
            "debugger" => TokenKind::KwDebugger,
            "default" => TokenKind::KwDefault,
            "delete" => TokenKind::KwDelete,
            "do" => TokenKind::KwDo,
            "else" => TokenKind::KwElse,
            "export" => TokenKind::KwExport,
            "false" => TokenKind::KwFalse,
            "finally" => TokenKind::KwFinally,
            "for" => TokenKind::KwFor,
            "function" => TokenKind::KwFunction,
            "if" => TokenKind::KwIf,
            "import" => TokenKind::KwImport,
            "in" => TokenKind::KwIn,
            "instanceof" => TokenKind::KwInstanceof,
            "let" => TokenKind::KwLet,
            "new" => TokenKind::KwNew,
            "null" => TokenKind::KwNull,
            "return" => TokenKind::KwReturn,
            "switch" => TokenKind::KwSwitch,
            "this" => TokenKind::KwThis,
            "throw" => TokenKind::KwThrow,
            "true" => TokenKind::KwTrue,
            "try" => TokenKind::KwTry,
            "typeof" => TokenKind::KwTypeof,
            "var" => TokenKind::KwVar,
            "void" => TokenKind::KwVoid,
            "while" => TokenKind::KwWhile,
            "with" => TokenKind::KwWith,
            other => TokenKind::Ident(other.to_owned()),
        }
    }

    fn skip_ws_and_comments(&mut self) -> Result<bool, ScriptError> {
        let mut had_newline = false;
        loop {
            while let Some(ch) = self.peek_char() {
                if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    had_newline = true;
                    self.bump_char();
                } else if ch.is_whitespace() || ch == '\u{FEFF}' {
                    self.bump_char();
                } else {
                    break;
                }
            }
            if self.starts_with("//") {
                self.advance_ascii(2);
                while let Some(ch) = self.peek_char() {
                    if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                        break;
                    }
                    self.bump_char();
                }
                continue;
            }
            if self.starts_with("/*") {
                let comment_span = self.span();
                self.advance_ascii(2);
                let mut closed = false;
                while let Some(ch) = self.peek_char() {
                    if ch == '*' && self.peek_byte(1) == Some(b'/') {
                        self.advance_ascii(2);
                        closed = true;
                        break;
                    }
                    if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                        had_newline = true;
                    }
                    self.bump_char();
                }
                if !closed {
                    return Err(ScriptError::Syntax {
                        message: "unterminated block comment".into(),
                        span: comment_span,
                    });
                }
                continue;
            }
            break;
        }
        Ok(had_newline)
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.src[self.pos..].starts_with(prefix)
    }

    fn peek_byte(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn advance_ascii(&mut self, n: usize) {
        self.pos += n;
        self.col += n;
    }

    fn bump_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else if ch == '\r' {
            if self.bytes.get(self.pos) == Some(&b'\n') {
                self.pos += 1;
            }
            self.line += 1;
            self.col = 1;
        } else if matches!(ch, '\u{2028}' | '\u{2029}') {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    is_ident_start(ch) || ch.is_numeric()
}
