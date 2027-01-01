//! UTF-8 ES JavaScript lexer with parser-driven regex and template continuation scanning.
use crate::{
    ast::JsStr,
    error::{ScriptError, SourceSpan},
};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Copy)]
pub(crate) struct LexerCursor {
    pos: usize,
    line: usize,
    col: usize,
}

macro_rules! define_tokens {
    (keywords: { $($ks:literal => $kv:ident),* $(,)? }, punct: { $($pv:ident),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq)]
        pub(crate) enum TokenKind {
            Eof, Ident(Arc<str>), Number(f64), Str(JsStr),
            TemplateNoSub(String), TemplateHead(String), TemplateMiddle(String), TemplateTail(String),
            Regex(Box<(String, String)>),
            $($kv,)* $($pv,)*
        }
        impl TokenKind {
            pub(crate) const fn as_keyword_str(&self) -> Option<&'static str> {
                Some(match self { $(Self::$kv => $ks,)* _ => return None })
            }
            fn from_keyword(text: &str) -> Option<Self> {
                Some(match text { $($ks => Self::$kv,)* _ => return None })
            }
        }
    };
}

define_tokens! {
    keywords: {
        "async" => KwAsync, "await" => KwAwait, "break" => KwBreak, "case" => KwCase,
        "catch" => KwCatch, "const" => KwConst, "continue" => KwContinue, "debugger" => KwDebugger,
        "default" => KwDefault, "delete" => KwDelete, "do" => KwDo, "else" => KwElse,
        "export" => KwExport, "false" => KwFalse, "finally" => KwFinally, "for" => KwFor,
        "function" => KwFunction, "if" => KwIf, "import" => KwImport, "in" => KwIn,
        "instanceof" => KwInstanceof, "let" => KwLet, "new" => KwNew, "null" => KwNull,
        "return" => KwReturn, "switch" => KwSwitch, "this" => KwThis, "throw" => KwThrow,
        "true" => KwTrue, "try" => KwTry, "typeof" => KwTypeof, "var" => KwVar,
        "void" => KwVoid, "while" => KwWhile, "with" => KwWith,
    },
    punct: {
        LParen, RParen, LBrace, RBrace, LBracket, RBracket, Dot, DotDotDot, Semicolon, Comma, Colon,
        Question, QuestionDot, QuestionQuestion, QuestionQuestionEq, Arrow, Plus, PlusPlus, PlusEq,
        Minus, MinusMinus, MinusEq, Star, StarStar, StarEq, StarStarEq, Slash, SlashEq,
        Percent, PercentEq, Amp, AmpAmp, AmpEq, AmpAmpEq, Pipe, PipePipe, PipeEq, PipePipeEq,
        Caret, CaretEq, Tilde, Bang, BangEq, BangEqEq, Eq, EqEq, EqEqEq,
        Lt, LtEq, LtLt, LtLtEq, Gt, GtEq, GtGt, GtGtEq, GtGtGt, GtGtGtEq,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub span: SourceSpan,
    pub byte_start: usize,
    pub had_newline_before: bool,
}

pub(crate) struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    ident_pool: HashSet<Arc<str>>,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            ident_pool: HashSet::with_capacity(64),
        }
    }

    #[inline]
    pub(crate) fn cursor(&self) -> LexerCursor {
        LexerCursor {
            pos: self.pos,
            line: self.line,
            col: self.col,
        }
    }

    #[inline]
    pub(crate) fn set_cursor(&mut self, c: LexerCursor) {
        self.pos = c.pos;
        self.line = c.line;
        self.col = c.col;
    }

    pub(crate) fn intern_ident(&mut self, text: &str) -> Arc<str> {
        if let Some(existing) = self.ident_pool.get(text) {
            return Arc::clone(existing);
        }
        let arc: Arc<str> = Arc::from(text);
        self.ident_pool.insert(Arc::clone(&arc));
        arc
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
            b'(' => self.single_tok(TokenKind::LParen),
            b')' => self.single_tok(TokenKind::RParen),
            b'{' => self.single_tok(TokenKind::LBrace),
            b'}' => self.single_tok(TokenKind::RBrace),
            b'[' => self.single_tok(TokenKind::LBracket),
            b']' => self.single_tok(TokenKind::RBracket),
            b';' => self.single_tok(TokenKind::Semicolon),
            b',' => self.single_tok(TokenKind::Comma),
            b':' => self.single_tok(TokenKind::Colon),
            b'~' => self.single_tok(TokenKind::Tilde),
            b'.' => self.match_ops(&[("...", TokenKind::DotDotDot)], TokenKind::Dot),
            b'?' => {
                if self.starts_with("?.") && !self.peek_byte(2).is_some_and(|n| n.is_ascii_digit())
                {
                    self.advance_ascii(2);
                    TokenKind::QuestionDot
                } else {
                    self.match_ops(
                        &[
                            ("??=", TokenKind::QuestionQuestionEq),
                            ("??", TokenKind::QuestionQuestion),
                        ],
                        TokenKind::Question,
                    )
                }
            }
            b'+' => self.match_ops(
                &[("++", TokenKind::PlusPlus), ("+=", TokenKind::PlusEq)],
                TokenKind::Plus,
            ),
            b'-' => self.match_ops(
                &[("--", TokenKind::MinusMinus), ("-=", TokenKind::MinusEq)],
                TokenKind::Minus,
            ),
            b'*' => self.match_ops(
                &[
                    ("**=", TokenKind::StarStarEq),
                    ("**", TokenKind::StarStar),
                    ("*=", TokenKind::StarEq),
                ],
                TokenKind::Star,
            ),
            b'/' => self.match_ops(&[("/=", TokenKind::SlashEq)], TokenKind::Slash),
            b'%' => self.match_ops(&[("%=", TokenKind::PercentEq)], TokenKind::Percent),
            b'&' => self.match_ops(
                &[
                    ("&&=", TokenKind::AmpAmpEq),
                    ("&&", TokenKind::AmpAmp),
                    ("&=", TokenKind::AmpEq),
                ],
                TokenKind::Amp,
            ),
            b'|' => self.match_ops(
                &[
                    ("||=", TokenKind::PipePipeEq),
                    ("||", TokenKind::PipePipe),
                    ("|=", TokenKind::PipeEq),
                ],
                TokenKind::Pipe,
            ),
            b'^' => self.match_ops(&[("^=", TokenKind::CaretEq)], TokenKind::Caret),
            b'!' => self.match_ops(
                &[("!==", TokenKind::BangEqEq), ("!=", TokenKind::BangEq)],
                TokenKind::Bang,
            ),
            b'=' => self.match_ops(
                &[
                    ("===", TokenKind::EqEqEq),
                    ("==", TokenKind::EqEq),
                    ("=>", TokenKind::Arrow),
                ],
                TokenKind::Eq,
            ),
            b'<' => self.match_ops(
                &[
                    ("<<=", TokenKind::LtLtEq),
                    ("<<", TokenKind::LtLt),
                    ("<=", TokenKind::LtEq),
                ],
                TokenKind::Lt,
            ),
            b'>' => self.match_ops(
                &[
                    (">>>=", TokenKind::GtGtGtEq),
                    (">>>", TokenKind::GtGtGt),
                    (">>=", TokenKind::GtGtEq),
                    (">>", TokenKind::GtGt),
                    (">=", TokenKind::GtEq),
                ],
                TokenKind::Gt,
            ),
            _ => {
                let ch = self.peek_char().unwrap();
                if is_ident_start(ch) {
                    self.scan_ident()
                } else {
                    return Err(ScriptError::syntax(
                        format!("unexpected character `{ch}`"),
                        span,
                    ));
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
                        return Err(ScriptError::syntax("unterminated regex literal", span));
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
            return Err(ScriptError::syntax("unterminated regex literal", span));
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
        let mut seg_start = self.pos;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'`' => {
                    let s = self.take_segment(out, seg_start);
                    self.advance_ascii(1);
                    return Ok((s, false));
                }
                b'$' if self.peek_byte(1) == Some(b'{') => {
                    let s = self.take_segment(out, seg_start);
                    self.advance_ascii(2);
                    return Ok((s, true));
                }
                b'\\' => {
                    out.push_str(&self.src[seg_start..self.pos]);
                    self.advance_ascii(1);
                    self.scan_escape(&mut out, span)?;
                    seg_start = self.pos;
                }
                b'\r' => {
                    out.push_str(&self.src[seg_start..self.pos]);
                    self.bump_char();
                    out.push('\n');
                    seg_start = self.pos;
                }
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                    self.col = 1;
                }
                0..=127 => self.advance_ascii(1),
                _ => {
                    self.bump_char();
                }
            }
        }
        Err(ScriptError::syntax("unterminated template literal", span))
    }

    fn take_segment(&self, mut out: String, seg_start: usize) -> String {
        if out.is_empty() {
            self.src[seg_start..self.pos].to_owned()
        } else {
            out.push_str(&self.src[seg_start..self.pos]);
            out
        }
    }

    fn scan_string(&mut self, quote: u8, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        self.advance_ascii(1);
        let mut out = String::new();
        let mut seg_start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == quote {
                let s = if out.is_empty() {
                    JsStr::from_str(&self.src[seg_start..self.pos])
                } else {
                    out.push_str(&self.src[seg_start..self.pos]);
                    JsStr::from_string(out)
                };
                self.advance_ascii(1);
                return Ok(TokenKind::Str(s));
            }
            if matches!(b, b'\n' | b'\r') {
                return Err(ScriptError::syntax("unterminated string literal", span));
            }
            if b == b'\\' {
                out.push_str(&self.src[seg_start..self.pos]);
                self.advance_ascii(1);
                self.scan_escape(&mut out, span)?;
                seg_start = self.pos;
            } else if b < 128 {
                self.advance_ascii(1);
            } else {
                self.bump_char();
            }
        }
        Err(ScriptError::syntax("unterminated string literal", span))
    }

    fn scan_escape(&mut self, out: &mut String, span: SourceSpan) -> Result<(), ScriptError> {
        let ch = self
            .bump_char()
            .ok_or_else(|| ScriptError::syntax("unterminated escape sequence", span))?;
        match ch {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'v' => out.push('\u{000B}'),
            '0' => out.push('\0'),
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => {}
            'x' => out.push(char::from_u32(self.scan_hex_digits(2, span)?).unwrap()),
            'u' if self.peek_byte(0) == Some(b'{') => {
                self.advance_ascii(1);
                let (mut val, mut count, mut closed) = (0u32, 0usize, false);
                while let Some(c) = self.peek_char() {
                    if c == '}' {
                        self.advance_ascii(1);
                        closed = true;
                        break;
                    }
                    let d = c
                        .to_digit(16)
                        .ok_or_else(|| ScriptError::syntax("invalid unicode escape", span))?;
                    self.bump_char();
                    val = val
                        .checked_mul(16)
                        .and_then(|v| v.checked_add(d))
                        .ok_or_else(|| ScriptError::syntax("unicode escape out of range", span))?;
                    count += 1;
                }
                if !closed || count == 0 {
                    return Err(ScriptError::syntax(
                        "invalid or unterminated unicode escape",
                        span,
                    ));
                }
                out.push(
                    char::from_u32(val)
                        .ok_or_else(|| ScriptError::syntax("invalid unicode scalar value", span))?,
                );
            }
            'u' => {
                let code = self.scan_hex_digits(4, span)?;
                if (0xD800..=0xDBFF).contains(&code)
                    && self.starts_with("\\u")
                    && self.bytes.len() >= self.pos + 6
                {
                    let saved = self.cursor();
                    self.advance_ascii(2);
                    if let Ok(low) = self.scan_hex_digits(4, span)
                        && (0xDC00..=0xDFFF).contains(&low)
                        && let Some(c) =
                            char::from_u32(0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00)))
                    {
                        out.push(c);
                        return Ok(());
                    }
                    self.set_cursor(saved);
                }
                out.push(
                    char::from_u32(code)
                        .ok_or_else(|| ScriptError::syntax("invalid unicode escape", span))?,
                );
            }
            other => out.push(other),
        }
        Ok(())
    }

    fn scan_hex_digits(&mut self, n: usize, span: SourceSpan) -> Result<u32, ScriptError> {
        let mut val = 0u32;
        for _ in 0..n {
            let ch = self
                .bump_char()
                .ok_or_else(|| ScriptError::syntax("incomplete hex escape", span))?;
            let d = ch
                .to_digit(16)
                .ok_or_else(|| ScriptError::syntax("invalid hex digit in escape", span))?;
            val = (val << 4) | d;
        }
        Ok(val)
    }

    fn scan_digits_with_sep(
        &mut self,
        radix: u32,
        has_underscore: &mut bool,
        span: SourceSpan,
    ) -> Result<bool, ScriptError> {
        let mut saw_digit = false;
        let mut prev_sep = false;
        while let Some(b) = self.peek_byte(0) {
            if (b as char).is_digit(radix) {
                saw_digit = true;
                prev_sep = false;
                self.advance_ascii(1);
            } else if b == b'_' {
                if !saw_digit || prev_sep {
                    return Err(ScriptError::syntax(
                        "invalid numeric separator placement",
                        span,
                    ));
                }
                *has_underscore = true;
                prev_sep = true;
                self.advance_ascii(1);
            } else {
                break;
            }
        }
        if prev_sep {
            return Err(ScriptError::syntax(
                "trailing numeric separator is not allowed",
                span,
            ));
        }
        Ok(saw_digit)
    }

    fn reject_trailing_ident_after_number(&self, span: SourceSpan) -> Result<(), ScriptError> {
        if self.peek_char().is_some_and(is_ident_start) {
            return Err(ScriptError::syntax(
                "identifier immediately after numeric literal",
                span,
            ));
        }
        Ok(())
    }

    fn scan_number(&mut self, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        for (lo, hi, radix) in [("0x", "0X", 16), ("0b", "0B", 2), ("0o", "0O", 8)] {
            if self.starts_with(lo) || self.starts_with(hi) {
                self.advance_ascii(2);
                return self.scan_radix_int(radix, span);
            }
        }
        let start = self.pos;
        let mut has_underscore = false;
        self.scan_digits_with_sep(10, &mut has_underscore, span)?;
        if self.peek_byte(0) == Some(b'.') && !self.starts_with("..") {
            self.advance_ascii(1);
            self.scan_digits_with_sep(10, &mut has_underscore, span)?;
        }
        if matches!(self.peek_byte(0), Some(b'e' | b'E')) {
            self.advance_ascii(1);
            if matches!(self.peek_byte(0), Some(b'+' | b'-')) {
                self.advance_ascii(1);
            }
            if !self.scan_digits_with_sep(10, &mut has_underscore, span)? {
                return Err(ScriptError::syntax(
                    "missing exponent digits in number literal",
                    span,
                ));
            }
        }
        self.reject_trailing_ident_after_number(span)?;
        let raw = &self.src[start..self.pos];
        let value = if !has_underscore {
            raw.parse::<f64>()
        } else {
            raw.chars()
                .filter(|&c| c != '_')
                .collect::<String>()
                .parse::<f64>()
        }
        .map_err(|_| ScriptError::syntax(format!("invalid number literal `{raw}`"), span))?;
        Ok(TokenKind::Number(value))
    }

    fn scan_radix_int(&mut self, radix: u32, span: SourceSpan) -> Result<TokenKind, ScriptError> {
        let start = self.pos;
        let mut has_underscore = false;
        if !self.scan_digits_with_sep(radix, &mut has_underscore, span)? {
            return Err(ScriptError::syntax(
                "missing digits after radix prefix",
                span,
            ));
        }
        self.reject_trailing_ident_after_number(span)?;
        let raw = &self.src[start..self.pos];
        let clean;
        let digits = if has_underscore {
            clean = raw.chars().filter(|&c| c != '_').collect::<String>();
            clean.as_str()
        } else {
            raw
        };
        let val = u64::from_str_radix(digits, radix)
            .map(|v| v as f64)
            .unwrap_or_else(|_| {
                digits.chars().fold(0f64, |acc, c| {
                    acc * (radix as f64) + f64::from(c.to_digit(radix).unwrap())
                })
            });
        Ok(TokenKind::Number(val))
    }

    fn scan_ident(&mut self) -> TokenKind {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                self.pos += 1;
                self.col += 1;
            } else if b < 128 {
                break;
            } else if self.peek_char().is_some_and(is_ident_continue) {
                self.bump_char();
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        TokenKind::from_keyword(text).unwrap_or_else(|| TokenKind::Ident(self.intern_ident(text)))
    }

    fn skip_ws_and_comments(&mut self) -> Result<bool, ScriptError> {
        let mut had_newline = false;
        loop {
            while self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                match b {
                    b' ' | b'\t' | 0x0B | 0x0C => {
                        self.pos += 1;
                        self.col += 1;
                    }
                    b'\n' | b'\r' => {
                        had_newline = true;
                        self.bump_newline_ascii();
                    }
                    0..=127 => break,
                    _ => {
                        let ch = self.peek_char().unwrap();
                        if is_line_terminator_unicode(ch) {
                            had_newline = true;
                            self.bump_char();
                        } else if ch.is_whitespace() || ch == '\u{FEFF}' {
                            self.bump_char();
                        } else {
                            break;
                        }
                    }
                }
            }
            if self.peek_byte(0) == Some(b'/') {
                if self.peek_byte(1) == Some(b'/') {
                    self.advance_ascii(2);
                    while self.pos < self.bytes.len() {
                        let b = self.bytes[self.pos];
                        if matches!(b, b'\n' | b'\r') {
                            break;
                        }
                        if b < 128 {
                            self.pos += 1;
                            self.col += 1;
                        } else if self.peek_char().is_some_and(is_line_terminator_unicode) {
                            break;
                        } else {
                            self.bump_char();
                        }
                    }
                    continue;
                }
                if self.peek_byte(1) == Some(b'*') {
                    let comment_span = self.span();
                    self.advance_ascii(2);
                    let mut closed = false;
                    while self.pos < self.bytes.len() {
                        let b = self.bytes[self.pos];
                        if b == b'*' && self.peek_byte(1) == Some(b'/') {
                            self.advance_ascii(2);
                            closed = true;
                            break;
                        }
                        if matches!(b, b'\n' | b'\r') {
                            had_newline = true;
                            self.bump_newline_ascii();
                        } else if b < 128 {
                            self.pos += 1;
                            self.col += 1;
                        } else {
                            if self.peek_char().is_some_and(is_line_terminator_unicode) {
                                had_newline = true;
                            }
                            self.bump_char();
                        }
                    }
                    if !closed {
                        return Err(ScriptError::syntax(
                            "unterminated block comment",
                            comment_span,
                        ));
                    }
                    continue;
                }
            }
            break;
        }
        Ok(had_newline)
    }

    #[inline]
    fn bump_newline_ascii(&mut self) {
        let b = self.bytes[self.pos];
        self.pos += 1;
        if b == b'\r' && self.bytes.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
        }
        self.line += 1;
        self.col = 1;
    }

    #[inline]
    fn single_tok(&mut self, kind: TokenKind) -> TokenKind {
        self.advance_ascii(1);
        kind
    }

    #[inline]
    fn match_ops(&mut self, ops: &[(&str, TokenKind)], fallback: TokenKind) -> TokenKind {
        for (pat, kind) in ops {
            if self.starts_with(pat) {
                self.advance_ascii(pat.len());
                return kind.clone();
            }
        }
        self.advance_ascii(1);
        fallback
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
        if ch == '\r' && self.bytes.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
        }
        if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }
}

#[inline]
fn is_line_terminator_unicode(ch: char) -> bool {
    matches!(ch, '\u{2028}' | '\u{2029}')
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    is_ident_start(ch) || ch.is_numeric()
}
