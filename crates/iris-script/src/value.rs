//! Runtime values, ordered JS objects, native function descriptors, and JS type coercions.
use crate::{
    ast::FnDecl,
    error::{ScriptError, SourceSpan},
    regex::CompiledRegex,
    validate::is_forbidden_property,
};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ObjId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ArrId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct EnvId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ClosureId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ElemId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiKind {
    Button,
    Text,
    Section,
    Row,
    Column,
    List,
    Fragment,
    Toggle,
}

impl UiKind {
    pub(crate) fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "button" | "Button" => Some(Self::Button),
            "text" | "Text" => Some(Self::Text),
            "section" | "Section" => Some(Self::Section),
            "row" | "Row" => Some(Self::Row),
            "column" | "Column" => Some(Self::Column),
            "list" | "List" => Some(Self::List),
            "fragment" | "Fragment" => Some(Self::Fragment),
            "toggle" | "Toggle" | "checkbox" | "Checkbox" | "switch" | "Switch" => {
                Some(Self::Toggle)
            }
            _ => None,
        }
    }

    pub(crate) const fn role(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Text => "text",
            Self::Section => "section",
            Self::Row => "row",
            Self::Column => "column",
            Self::List => "list",
            Self::Fragment => "fragment",
            Self::Toggle => "toggle",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MathOp {
    Abs,
    Ceil,
    Floor,
    Round,
    Trunc,
    Min,
    Max,
    Pow,
    Sqrt,
    Cbrt,
    Sign,
    Clz32,
    Imul,
    Log,
    Log2,
    Log10,
    Exp,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Hypot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StringOp {
    Trim,
    TrimStart,
    TrimEnd,
    ToLowerCase,
    ToUpperCase,
    Slice,
    Substring,
    Split,
    Includes,
    StartsWith,
    EndsWith,
    IndexOf,
    LastIndexOf,
    Replace,
    ReplaceAll,
    Match,
    Search,
    Repeat,
    PadStart,
    PadEnd,
    Concat,
    CharAt,
    CharCodeAt,
    At,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArrayOp {
    Push,
    Pop,
    Shift,
    Unshift,
    Slice,
    Splice,
    Concat,
    Join,
    Includes,
    IndexOf,
    LastIndexOf,
    At,
    Reverse,
    Flat,
    FlatMap,
    Map,
    Filter,
    Reduce,
    ReduceRight,
    Find,
    FindIndex,
    Some,
    Every,
    ForEach,
    Sort,
    Fill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumberOp {
    Fixed,
    RadixString,
    Precision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegexOp {
    Test,
    Exec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectOp {
    ToString,
    ValueOf,
    HasOwnProperty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeFn {
    // JSX & UI helpers
    CreateElement,
    UiComponent(UiKind),
    UiListHelper,
    UiTextHelper,
    UiButtonHelper,
    // Host bridge methods
    CommandsRun,
    MediaGet,
    MediaSet,
    MediaUpdate,
    UiToast,
    ResourceReadText,
    // Global functions & constructors
    ArrayCtor,
    ObjectCtor,
    StringCtor,
    NumberCtor,
    BooleanCtor,
    ErrorCtor(&'static str),
    RegExpCtor,
    ParseInt,
    ParseFloat,
    IsNaN,
    IsFinite,
    EncodeUriComponent,
    DecodeUriComponent,
    // Static methods
    ArrayIsArray,
    ArrayFrom,
    ArrayOf,
    ObjectKeys,
    ObjectValues,
    ObjectEntries,
    ObjectAssign,
    ObjectFromEntries,
    ObjectHasOwn,
    ObjectFreeze,
    StringFromCharCode,
    NumberIsFinite,
    NumberIsNaN,
    NumberIsInteger,
    NumberIsSafeInteger,
    JsonParse,
    JsonStringify,
    Math(MathOp),
    // Instance methods
    StringMethod(StringOp),
    ArrayMethod(ArrayOp),
    NumberMethod(NumberOp),
    RegexMethod(RegexOp),
    ObjectMethod(ObjectOp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinNamespace {
    Math,
    Json,
}

#[derive(Clone, Debug)]
pub(crate) enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(Arc<str>),
    Object(ObjId),
    Array(ArrId),
    Closure(ClosureId),
    Native(NativeFn),
    Namespace(BuiltinNamespace),
    Regex(Arc<CompiledRegex>),
    Element(ElemId),
}

impl Value {
    pub(crate) fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Null)
    }

    pub(crate) fn is_truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::String(s) => !s.is_empty(),
            Self::Object(_)
            | Self::Array(_)
            | Self::Closure(_)
            | Self::Native(_)
            | Self::Namespace(_)
            | Self::Regex(_)
            | Self::Element(_) => true,
        }
    }

    pub(crate) fn type_of(&self) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::Null => "object",
            Self::Bool(_) => "boolean",
            Self::Number(_) => "number",
            Self::String(_) => "string",
            Self::Closure(_) | Self::Native(_) => "function",
            Self::Object(_)
            | Self::Array(_)
            | Self::Namespace(_)
            | Self::Regex(_)
            | Self::Element(_) => "object",
        }
    }

    pub(crate) fn is_callable(&self) -> bool {
        matches!(self, Self::Closure(_) | Self::Native(_))
    }

    pub(crate) fn to_number(&self) -> f64 {
        match self {
            Self::Undefined => f64::NAN,
            Self::Null => 0.0,
            Self::Bool(true) => 1.0,
            Self::Bool(false) => 0.0,
            Self::Number(n) => *n,
            Self::String(s) => parse_js_number_string(s),
            Self::Object(_)
            | Self::Array(_)
            | Self::Closure(_)
            | Self::Native(_)
            | Self::Namespace(_)
            | Self::Regex(_)
            | Self::Element(_) => f64::NAN,
        }
    }

    pub(crate) fn strict_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) | (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Number(a), Self::Number(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Closure(a), Self::Closure(b)) => a == b,
            (Self::Native(a), Self::Native(b)) => a == b,
            (Self::Namespace(a), Self::Namespace(b)) => a == b,
            (Self::Regex(a), Self::Regex(b)) => Arc::ptr_eq(a, b),
            (Self::Element(a), Self::Element(b)) => a == b,
            _ => false,
        }
    }

    pub(crate) fn abstract_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Null) | (Self::Null, Self::Undefined) => true,
            (Self::Number(a), Self::String(b)) => *a == parse_js_number_string(b),
            (Self::String(a), Self::Number(b)) => parse_js_number_string(a) == *b,
            (Self::Bool(_), _) => Value::Number(self.to_number()).abstract_eq(other),
            (_, Self::Bool(_)) => self.abstract_eq(&Value::Number(other.to_number())),
            _ => self.strict_eq(other),
        }
    }
}

pub(crate) fn parse_js_number_string(s: &str) -> f64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if trimmed == "Infinity" || trimmed == "+Infinity" {
        return f64::INFINITY;
    }
    if trimmed == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16)
            .map(|v| v as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(bin) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        return u64::from_str_radix(bin, 2)
            .map(|v| v as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(oct) = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
    {
        return u64::from_str_radix(oct, 8)
            .map(|v| v as f64)
            .unwrap_or(f64::NAN);
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

pub(crate) fn format_js_number(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n.is_sign_positive() {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e21 {
        let i = n as i128;
        if (i as f64) == n {
            return i.to_string();
        }
    }
    format!("{n}")
}

pub(crate) fn to_int32(n: f64) -> i32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let int = n.trunc();
    let rem = int.rem_euclid(4_294_967_296.0);
    if rem >= 2_147_483_648.0 {
        (rem - 4_294_967_296.0) as i32
    } else {
        rem as i32
    }
}

pub(crate) fn to_uint32(n: f64) -> u32 {
    to_int32(n) as u32
}

/// Deterministic insertion-ordered JS object with O(1) lookup and zero hash-order nondeterminism.
#[derive(Clone, Debug, Default)]
pub(crate) struct JsObject {
    entries: Vec<Option<(Arc<str>, Value)>>,
    index: HashMap<Arc<str>, usize>,
    live_len: usize,
    key_bytes: usize,
    pub(crate) error_tag: bool,
}

impl JsObject {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn len(&self) -> usize {
        self.live_len
    }

    pub(crate) fn key_bytes(&self) -> usize {
        self.key_bytes
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        let &idx = self.index.get(key)?;
        self.entries[idx].as_ref().map(|(_, v)| v)
    }

    /// Insert or update a property. Returns `true` if a new key was inserted.
    pub(crate) fn set(
        &mut self,
        key: String,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        if is_forbidden_property(&key) {
            return Err(ScriptError::ForbiddenProperty { name: key, span });
        }
        if let Some(&idx) = self.index.get(key.as_str()) {
            if let Some((_, slot)) = &mut self.entries[idx] {
                *slot = value;
            }
            return Ok(false);
        }
        let shared: Arc<str> = Arc::from(key);
        let idx = self.entries.len();
        self.key_bytes = self.key_bytes.saturating_add(shared.len());
        self.index.insert(shared.clone(), idx);
        self.entries.push(Some((shared, value)));
        self.live_len += 1;
        Ok(true)
    }

    pub(crate) fn delete(
        &mut self,
        key: &str,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        if is_forbidden_property(key) {
            return Err(ScriptError::ForbiddenProperty {
                name: key.to_owned(),
                span,
            });
        }
        let Some(idx) = self.index.remove(key) else {
            return Ok(false);
        };
        if let Some((removed_key, _)) = self.entries[idx].take() {
            self.key_bytes = self.key_bytes.saturating_sub(removed_key.len());
        }
        self.live_len -= 1;
        if self.entries.len() > 32 && self.live_len * 2 < self.entries.len() {
            self.compact();
        }
        Ok(true)
    }

    fn compact(&mut self) {
        let old = std::mem::take(&mut self.entries);
        self.index.clear();
        for item in old.into_iter().flatten() {
            let idx = self.entries.len();
            self.index.insert(item.0.clone(), idx);
            self.entries.push(Some(item));
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, v)| (k.as_ref(), v)))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Closure {
    pub(crate) decl: Arc<FnDecl>,
    pub(crate) env: EnvId,
    pub(crate) captured_this: Option<Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct JsElement {
    pub(crate) kind: UiKind,
    pub(crate) props: ObjId,
    pub(crate) children: Vec<Value>,
}

#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub(crate) value: Value,
    pub(crate) mutable: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Env {
    pub(crate) parent: Option<EnvId>,
    pub(crate) is_function_scope: bool,
    pub(crate) bindings: HashMap<String, Binding>,
    /// True once any closure captures this environment or a descendant environment,
    /// or for permanently rooted environments (`global_env`, `module_env`).
    pub(crate) escaped: bool,
}

impl Env {
    pub(crate) fn new(parent: Option<EnvId>, is_function_scope: bool) -> Self {
        Self {
            parent,
            is_function_scope,
            bindings: HashMap::new(),
            escaped: false,
        }
    }
}
