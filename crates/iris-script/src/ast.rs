//! Abstract syntax tree for the sandboxed ES JavaScript subset.
use crate::error::SourceSpan;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(crate) struct Program {
    pub body: Vec<ModuleItem>,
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
    pub local: String,
    pub exported: String,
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
    pub name: Option<String>,
    pub is_arrow: bool,
    pub params: Vec<Param>,
    pub body: FnBody,
    pub span: SourceSpan,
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
    Ident(String, SourceSpan),
    Array {
        elements: Vec<Option<ArrayPatElem>>,
        rest: Option<Box<(Pattern, SourceSpan)>>,
        span: SourceSpan,
    },
    Object {
        props: Vec<ObjectPatProp>,
        rest: Option<Box<(String, SourceSpan)>>,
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
    Ident(String, SourceSpan),
    Str(String, SourceSpan),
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
    String(String, SourceSpan),
    Regex {
        spec: Box<(String, String)>,
        span: SourceSpan,
    },
    Template {
        parts: Vec<TemplatePart>,
        span: SourceSpan,
    },
    Ident(String, SourceSpan),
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
        optional: bool,
        span: SourceSpan,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
        optional: bool,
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
    Ident(String, SourceSpan),
    Computed(Box<Expr>),
}

#[derive(Clone, Debug)]
pub(crate) enum AssignTarget {
    Ident(String, SourceSpan),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnaryOp {
    Neg,
    Pos,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateOp {
    Inc,
    Dec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogicalOp {
    And,
    Or,
    Nullish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,
    Lt,
    Lte,
    Gt,
    Gte,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    In,
    Instanceof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    ShlAssign,
    ShrAssign,
    UshrAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    AndAssign,
    OrAssign,
    NullishAssign,
}
