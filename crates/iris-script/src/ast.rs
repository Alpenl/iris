//! Abstract syntax tree and immutable/COW UTF-16 JS string representation.
use crate::{error::SourceSpan, regex::CompiledRegex};
use std::{
    borrow::Borrow,
    fmt,
    ops::Deref,
    sync::{Arc, OnceLock},
};

const UTF16_STRIDE: usize = 64;
const UTF16_MIN_BYTES: usize = 128;

#[derive(Debug)]
struct JsStrInner {
    buf: String,
    utf16_len: usize,
    checkpoints: OnceLock<Box<[(u32, u32)]>>,
}

/// Thin-pointer immutable/COW JS string with O(1) UTF-16 length, O(1) ASCII detection
/// (`buf.len() == utf16_len`), lazy sparse UTF-16 checkpoints, and in-place `+=` append.
#[derive(Clone, Debug)]
pub(crate) struct JsStr(Arc<JsStrInner>);

impl JsStr {
    fn make_raw(buf: String, utf16_len: usize) -> Self {
        Self(Arc::new(JsStrInner {
            buf,
            utf16_len,
            checkpoints: OnceLock::new(),
        }))
    }

    pub(crate) fn empty() -> Self {
        static EMPTY: OnceLock<JsStr> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self::make_raw(String::new(), 0))
            .clone()
    }

    pub(crate) fn ascii_char(b: u8) -> Self {
        debug_assert!(b < 128);
        static TABLE: OnceLock<[JsStr; 128]> = OnceLock::new();
        TABLE.get_or_init(|| {
            std::array::from_fn(|i| Self::make_raw(String::from(i as u8 as char), 1))
        })[b as usize]
            .clone()
    }

    pub(crate) fn from_string(buf: String) -> Self {
        if buf.is_empty() {
            return Self::empty();
        }
        if buf.len() == 1 && buf.as_bytes()[0] < 128 {
            return Self::ascii_char(buf.as_bytes()[0]);
        }
        let utf16_len = if buf.is_ascii() {
            buf.len()
        } else {
            buf.encode_utf16().count()
        };
        Self::make_raw(buf, utf16_len)
    }

    #[allow(clippy::should_implement_trait)]
    pub(crate) fn from_str(s: &str) -> Self {
        if s.is_empty() {
            Self::empty()
        } else if s.len() == 1 && s.as_bytes()[0] < 128 {
            Self::ascii_char(s.as_bytes()[0])
        } else {
            Self::from_string(s.to_owned())
        }
    }

    #[inline(always)]
    pub(crate) fn as_str(&self) -> &str {
        &self.0.buf
    }
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.0.buf.len()
    }
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.buf.is_empty()
    }
    #[inline(always)]
    pub(crate) fn utf16_len(&self) -> usize {
        self.0.utf16_len
    }
    #[inline(always)]
    pub(crate) fn is_ascii_fast(&self) -> bool {
        self.0.buf.len() == self.0.utf16_len
    }
    #[inline(always)]
    pub(crate) fn ptr_id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
    #[inline(always)]
    pub(crate) fn strong_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    pub(crate) fn try_append_in_place(&mut self, piece: &str) -> bool {
        let Some(inner) = Arc::get_mut(&mut self.0) else {
            return false;
        };
        if !piece.is_empty() {
            inner.utf16_len += if piece.is_ascii() {
                piece.len()
            } else {
                piece.encode_utf16().count()
            };
            inner.buf.push_str(piece);
            if inner.buf.len() != inner.utf16_len {
                let _ = inner.checkpoints.take();
            }
        }
        true
    }

    fn checkpoints(&self) -> &[(u32, u32)] {
        if self.is_ascii_fast() || self.len() <= UTF16_MIN_BYTES {
            return &[];
        }
        self.0.checkpoints.get_or_init(|| {
            let (mut pts, mut u16_pos) = (
                Vec::with_capacity(self.len() / (UTF16_STRIDE * 2) + 2),
                0u32,
            );
            for (ci, (bi, ch)) in self.0.buf.char_indices().enumerate() {
                if (ci & (UTF16_STRIDE - 1)) == 0 {
                    pts.push((bi as u32, u16_pos));
                }
                u16_pos += ch.len_utf16() as u32;
            }
            pts.into_boxed_slice()
        })
    }

    #[inline]
    fn seek_u16(&self, target_u16: usize) -> (usize, usize) {
        let pts = self.checkpoints();
        if pts.is_empty() {
            return (0, 0);
        }
        let i = pts
            .partition_point(|&(_, u)| (u as usize) <= target_u16)
            .saturating_sub(1);
        (pts[i].0 as usize, pts[i].1 as usize)
    }

    pub(crate) fn utf16_unit_at(&self, idx: usize) -> Option<u16> {
        if idx >= self.utf16_len() {
            return None;
        }
        if self.is_ascii_fast() {
            return Some(u16::from(self.0.buf.as_bytes()[idx]));
        }
        let ((start_byte, mut u16_pos), mut buf) = (self.seek_u16(idx), [0u16; 2]);
        for ch in self.0.buf[start_byte..].chars() {
            let units = ch.encode_utf16(&mut buf);
            if idx < u16_pos + units.len() {
                return Some(units[idx - u16_pos]);
            }
            u16_pos += units.len();
        }
        None
    }

    pub(crate) fn utf16_unit_js_str(&self, idx: usize) -> Option<Self> {
        let unit = self.utf16_unit_at(idx)?;
        Some(if unit < 128 {
            Self::ascii_char(unit as u8)
        } else {
            Self::from_string(String::from_utf16_lossy(&[unit]))
        })
    }

    pub(crate) fn utf16_to_byte_exact(&self, u16_offset: usize) -> Result<usize, usize> {
        if u16_offset >= self.utf16_len() {
            return Ok(self.len());
        }
        if self.is_ascii_fast() {
            return Ok(u16_offset);
        }
        let (start_byte, mut u16_pos) = self.seek_u16(u16_offset);
        for (rel_byte, ch) in self.0.buf[start_byte..].char_indices() {
            let byte_idx = start_byte + rel_byte;
            if u16_pos == u16_offset {
                return Ok(byte_idx);
            }
            let len16 = ch.len_utf16();
            if u16_offset < u16_pos + len16 {
                return Err(byte_idx + ch.len_utf8());
            }
            u16_pos += len16;
        }
        Ok(self.len())
    }

    #[inline]
    pub(crate) fn utf16_to_byte_ceil(&self, u16_offset: usize) -> usize {
        let (Ok(b) | Err(b)) = self.utf16_to_byte_exact(u16_offset);
        b
    }

    #[inline]
    pub(crate) fn utf16_to_byte_floor(&self, u16_offset: usize) -> usize {
        match self.utf16_to_byte_exact(u16_offset) {
            Ok(b) => b,
            Err(ceil_b) => ceil_b - 4,
        }
    }

    pub(crate) fn byte_to_utf16(&self, byte_offset: usize) -> usize {
        let clamped = byte_offset.min(self.len());
        if self.is_ascii_fast() {
            return clamped;
        }
        let pts = self.checkpoints();
        let (start_byte, mut u16_pos) = if pts.is_empty() {
            (0, 0)
        } else {
            let i = pts
                .partition_point(|&(b, _)| (b as usize) <= clamped)
                .saturating_sub(1);
            (pts[i].0 as usize, pts[i].1 as usize)
        };
        for ch in self.0.buf[start_byte..clamped].chars() {
            u16_pos += ch.len_utf16();
        }
        u16_pos
    }

    pub(crate) fn slice_utf16(&self, lo: usize, hi: usize) -> Self {
        let hi = hi.min(self.utf16_len());
        if lo >= hi {
            return Self::empty();
        }
        if lo == 0 && hi == self.utf16_len() {
            return self.clone();
        }
        if self.is_ascii_fast() {
            return Self::from_str(&self.0.buf[lo..hi]);
        }
        match (self.utf16_to_byte_exact(lo), self.utf16_to_byte_exact(hi)) {
            (Ok(b_lo), Ok(b_hi)) => Self::from_str(&self.0.buf[b_lo..b_hi]),
            (lo_res, hi_res) => {
                let (b_lo, lead) = lo_res.map_or_else(|b| (b, true), |b| (b, false));
                let (b_hi, trail) = hi_res.map_or_else(|b| (b - 4, true), |b| (b, false));
                let mid = if b_lo <= b_hi {
                    &self.0.buf[b_lo..b_hi]
                } else {
                    ""
                };
                let mut out = String::with_capacity(mid.len() + 6);
                if lead {
                    out.push('\u{FFFD}');
                }
                out.push_str(mid);
                if trail && !(lead && b_lo > b_hi) {
                    out.push('\u{FFFD}');
                }
                Self::from_string(out)
            }
        }
    }
}

impl Deref for JsStr {
    type Target = str;
    #[inline(always)]
    fn deref(&self) -> &str {
        &self.0.buf
    }
}
impl AsRef<str> for JsStr {
    #[inline(always)]
    fn as_ref(&self) -> &str {
        &self.0.buf
    }
}
impl Borrow<str> for JsStr {
    #[inline(always)]
    fn borrow(&self) -> &str {
        &self.0.buf
    }
}
impl PartialEq for JsStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.buf == other.0.buf
    }
}
impl Eq for JsStr {}
impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.buf)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Program {
    pub body: Vec<ModuleItem>,
    pub hoisted_vars: Box<[Arc<str>]>,
    pub iris_header: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum ModuleItem {
    Stmt(Box<Stmt>),
    ExportDecl(ExportDecl),
    ExportDefault(ExportDefault),
    ExportNamed(Vec<ExportSpecifier>),
}

#[derive(Clone, Debug)]
pub(crate) struct ExportSpecifier {
    pub local: Arc<str>,
    pub exported: Arc<str>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub(crate) enum ExportDecl {
    Var(VarKind, Vec<VarDeclarator>),
    Fn(Arc<FnDecl>),
}

#[derive(Clone, Debug)]
pub(crate) enum ExportDefault {
    Fn(Arc<FnDecl>),
    Expr(Expr, SourceSpan),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VarKind {
    Const,
    Let,
    Var,
}

#[derive(Clone, Debug)]
pub(crate) struct VarDeclarator {
    pub pattern: Pattern,
    pub init: Option<Expr>,
}

#[derive(Clone, Debug)]
pub(crate) struct FnDecl {
    pub name: Option<Arc<str>>,
    pub is_arrow: bool,
    pub hoisted_vars: Box<[Arc<str>]>,
    pub params: Vec<Param>,
    pub body: FnBody,
    pub span: SourceSpan,
}

pub(crate) fn collect_pat_names(pat: &Pattern, out: &mut Vec<Arc<str>>) {
    match pat {
        Pattern::Ident(name, _) => out.push(name.clone()),
        Pattern::Array { elements, rest, .. } => {
            elements
                .iter()
                .flatten()
                .for_each(|e| collect_pat_names(&e.pattern, out));
            if let Some(r) = rest {
                collect_pat_names(&r.0, out);
            }
        }
        Pattern::Object { props, rest, .. } => {
            props.iter().for_each(|p| collect_pat_names(&p.value, out));
            if let Some(r) = rest {
                out.push(r.0.clone());
            }
        }
    }
}

fn collect_decl_names(decls: &[VarDeclarator], out: &mut Vec<Arc<str>>) {
    decls
        .iter()
        .for_each(|d| collect_pat_names(&d.pattern, out));
}

pub(crate) fn collect_body_vars(body: &FnBody) -> Box<[Arc<str>]> {
    let FnBody::Block(stmts) = body else {
        return Box::new([]);
    };
    let mut vars = Vec::new();
    stmts.iter().for_each(|s| collect_stmt_vars(s, &mut vars));
    dedup_vars(vars)
}

pub(crate) fn collect_program_vars(items: &[ModuleItem]) -> Box<[Arc<str>]> {
    let mut vars = Vec::new();
    for item in items {
        match item {
            ModuleItem::Stmt(s) => collect_stmt_vars(s, &mut vars),
            ModuleItem::ExportDecl(ExportDecl::Var(VarKind::Var, decls)) => {
                collect_decl_names(decls, &mut vars)
            }
            _ => {}
        }
    }
    dedup_vars(vars)
}

fn dedup_vars(vars: Vec<Arc<str>>) -> Box<[Arc<str>]> {
    let mut out: Vec<Arc<str>> = Vec::with_capacity(vars.len());
    for v in vars {
        if !out.iter().any(|existing| existing.as_ref() == v.as_ref()) {
            out.push(v);
        }
    }
    out.into_boxed_slice()
}

fn collect_stmt_vars(stmt: &Stmt, out: &mut Vec<Arc<str>>) {
    match stmt {
        Stmt::Var(VarKind::Var, decls) => collect_decl_names(decls, out),
        Stmt::Block(stmts) => stmts.iter().for_each(|s| collect_stmt_vars(s, out)),
        Stmt::If(i) => {
            collect_stmt_vars(&i.then_branch, out);
            if let Some(e) = &i.else_branch {
                collect_stmt_vars(e, out);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Labeled { body, .. } => {
            collect_stmt_vars(body, out);
        }
        Stmt::For(f) => {
            if let Some(ForInit::Var(VarKind::Var, decls)) = &f.init {
                collect_decl_names(decls, out);
            }
            collect_stmt_vars(&f.body, out);
        }
        Stmt::ForOf(f) | Stmt::ForIn(f) => {
            if let ForEachLeft::Var(VarKind::Var, pat) = &f.left {
                collect_pat_names(pat, out);
            }
            collect_stmt_vars(&f.body, out);
        }
        Stmt::Switch(sw) => sw
            .cases
            .iter()
            .flat_map(|c| &c.body)
            .for_each(|s| collect_stmt_vars(s, out)),
        Stmt::Try(t) => t
            .block
            .iter()
            .chain(t.catch_block.iter().flatten())
            .chain(t.finally_block.iter().flatten())
            .for_each(|s| collect_stmt_vars(s, out)),
        _ => {}
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub pattern: Pattern,
    pub default: Option<Expr>,
    pub is_rest: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum FnBody {
    Block(Vec<Stmt>),
    Expr(Box<Expr>),
}

#[derive(Clone, Debug)]
pub(crate) enum Pattern {
    Ident(Arc<str>, SourceSpan),
    Array {
        elements: Vec<Option<ArrayPatElem>>,
        rest: Option<Box<(Pattern, SourceSpan)>>,
        span: SourceSpan,
    },
    Object {
        props: Vec<ObjectPatProp>,
        rest: Option<Box<(Arc<str>, SourceSpan)>>,
        span: SourceSpan,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct ArrayPatElem {
    pub pattern: Pattern,
    pub default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub(crate) struct ObjectPatProp {
    pub key: PropKey,
    pub value: Pattern,
    pub default: Option<Expr>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub(crate) enum PropKey {
    Ident(Arc<str>, SourceSpan),
    Str(Arc<str>, SourceSpan),
    Num(f64, SourceSpan),
    Computed(Box<Expr>, SourceSpan),
}

#[derive(Clone, Debug)]
pub(crate) struct IfStmt {
    pub cond: Expr,
    pub then_branch: Box<Stmt>,
    pub else_branch: Option<Box<Stmt>>,
}

#[derive(Clone, Debug)]
pub(crate) struct ForStmt {
    pub init: Option<ForInit>,
    pub cond: Option<Expr>,
    pub update: Option<Expr>,
    pub body: Box<Stmt>,
}

#[derive(Clone, Debug)]
pub(crate) struct ForEachStmt {
    pub left: ForEachLeft,
    pub right: Expr,
    pub body: Box<Stmt>,
    pub span: SourceSpan,
}

#[derive(Clone, Debug)]
pub(crate) struct SwitchStmt {
    pub discriminant: Expr,
    pub cases: Vec<SwitchCase>,
}

#[derive(Clone, Debug)]
pub(crate) struct TryStmt {
    pub block: Vec<Stmt>,
    pub catch_param: Option<Pattern>,
    pub catch_block: Option<Vec<Stmt>>,
    pub finally_block: Option<Vec<Stmt>>,
}

#[derive(Clone, Debug)]
pub(crate) enum Stmt {
    Empty,
    Block(Vec<Stmt>),
    Var(VarKind, Vec<VarDeclarator>),
    Fn(Arc<FnDecl>),
    Expr(Box<Expr>),
    If(Box<IfStmt>),
    While { cond: Box<Expr>, body: Box<Stmt> },
    DoWhile { body: Box<Stmt>, cond: Box<Expr> },
    For(Box<ForStmt>),
    ForOf(Box<ForEachStmt>),
    ForIn(Box<ForEachStmt>),
    Switch(Box<SwitchStmt>),
    Break(Option<String>),
    Continue(Option<String>),
    Return(Option<Box<Expr>>),
    Throw(Box<Expr>),
    Try(Box<TryStmt>),
    Labeled { label: String, body: Box<Stmt> },
}

#[derive(Clone, Debug)]
pub(crate) enum ForInit {
    Var(VarKind, Vec<VarDeclarator>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub(crate) enum ForEachLeft {
    Var(VarKind, Pattern),
    Target(Pattern),
}

#[derive(Clone, Debug)]
pub(crate) struct SwitchCase {
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Undefined(SourceSpan),
    Null(SourceSpan),
    Bool(bool, SourceSpan),
    Number(f64, SourceSpan),
    String(JsStr, SourceSpan),
    Regex {
        regex: Arc<CompiledRegex>,
        span: SourceSpan,
    },
    Template {
        parts: Vec<TemplatePart>,
        span: SourceSpan,
    },
    Ident(Arc<str>, SourceSpan),
    This(SourceSpan),
    Array {
        elements: Vec<ArrayElem>,
        span: SourceSpan,
    },
    Object {
        props: Vec<ObjProp>,
        span: SourceSpan,
    },
    Fn(Arc<FnDecl>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
        span: SourceSpan,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        target: Box<Expr>,
        span: SourceSpan,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: SourceSpan,
    },
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: SourceSpan,
    },
    Conditional {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
        span: SourceSpan,
    },
    Assign {
        op: AssignOp,
        target: Box<AssignTarget>,
        value: Box<Expr>,
        span: SourceSpan,
    },
    Sequence {
        exprs: Vec<Expr>,
        span: SourceSpan,
    },
    Member {
        object: Box<Expr>,
        property: Box<MemberProp>,
        span: SourceSpan,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
        span: SourceSpan,
    },
    New {
        callee: Box<Expr>,
        args: Vec<CallArg>,
        span: SourceSpan,
    },
    OptionalChain {
        base: Box<Expr>,
        steps: Vec<ChainStep>,
        span: SourceSpan,
    },
    Await {
        expr: Box<Expr>,
        span: SourceSpan,
    },
}

impl Expr {
    pub(crate) fn span(&self) -> SourceSpan {
        match self {
            Self::Undefined(s)
            | Self::Null(s)
            | Self::Bool(_, s)
            | Self::Number(_, s)
            | Self::String(_, s)
            | Self::Regex { span: s, .. }
            | Self::Template { span: s, .. }
            | Self::Ident(_, s)
            | Self::This(s)
            | Self::Array { span: s, .. }
            | Self::Object { span: s, .. }
            | Self::Unary { span: s, .. }
            | Self::Update { span: s, .. }
            | Self::Binary { span: s, .. }
            | Self::Logical { span: s, .. }
            | Self::Conditional { span: s, .. }
            | Self::Assign { span: s, .. }
            | Self::Sequence { span: s, .. }
            | Self::Member { span: s, .. }
            | Self::Call { span: s, .. }
            | Self::New { span: s, .. }
            | Self::OptionalChain { span: s, .. }
            | Self::Await { span: s, .. } => *s,
            Self::Fn(f) => f.span,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ChainStep {
    Member {
        property: MemberProp,
        optional: bool,
        span: SourceSpan,
    },
    Call {
        args: Vec<CallArg>,
        optional: bool,
        span: SourceSpan,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum MemberProp {
    Ident(Arc<str>, SourceSpan),
    Computed(Box<Expr>),
}

#[derive(Clone, Debug)]
pub(crate) enum AssignTarget {
    Ident(Arc<str>, SourceSpan),
    Member {
        object: Box<Expr>,
        property: MemberProp,
        span: SourceSpan,
    },
    Pattern(Box<Pattern>),
}

#[derive(Clone, Debug)]
pub(crate) enum TemplatePart {
    Literal(String),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub(crate) enum ArrayElem {
    Hole,
    Expr(Expr),
    Spread(Expr),
}

#[derive(Clone, Debug)]
pub(crate) enum ObjProp {
    KeyValue {
        key: PropKey,
        value: Expr,
        span: SourceSpan,
    },
    Spread(Expr, SourceSpan),
}

#[derive(Clone, Debug)]
pub(crate) enum CallArg {
    Expr(Expr),
    Spread(Expr),
}

macro_rules! simple_enum {
    ($($vis:vis enum $name:ident { $($v:ident),* $(,)? })*) => {
        $(
            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            $vis enum $name { $($v),* }
        )*
    };
}

simple_enum! {
    pub(crate) enum UnaryOp { Neg, Pos, Not, BitNot, Typeof, Void, Delete }
    pub(crate) enum UpdateOp { Inc, Dec }
    pub(crate) enum LogicalOp { And, Or, Nullish }
    pub(crate) enum BinOp {
        Add, Sub, Mul, Div, Mod, Pow, Eq, Neq, StrictEq, StrictNeq,
        Lt, Lte, Gt, Gte, BitAnd, BitOr, BitXor, Shl, Shr, Ushr, In, Instanceof,
    }
    pub(crate) enum AssignOp {
        Assign, AddAssign, SubAssign, MulAssign, DivAssign, ModAssign, PowAssign,
        ShlAssign, ShrAssign, UshrAssign, BitAndAssign, BitOrAssign, BitXorAssign,
        AndAssign, OrAssign, NullishAssign,
    }
}
