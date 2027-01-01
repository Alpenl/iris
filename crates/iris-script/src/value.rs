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
            _ => true,
        }
    }

    pub(crate) fn type_of(&self) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::Bool(_) => "boolean",
            Self::Number(_) => "number",
            Self::String(_) => "string",
            Self::Closure(_) | Self::Native(_) => "function",
            _ => "object",
        }
    }

    pub(crate) fn is_callable(&self) -> bool {
        matches!(self, Self::Closure(_) | Self::Native(_))
    }

    pub(crate) fn to_number(&self) -> f64 {
        match self {
            Self::Null | Self::Bool(false) => 0.0,
            Self::Bool(true) => 1.0,
            Self::Number(n) => *n,
            Self::String(s) => parse_js_number_string(s),
            _ => f64::NAN,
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
    for (lo, hi, radix) in [("0x", "0X", 16), ("0b", "0B", 2), ("0o", "0O", 8)] {
        if let Some(digits) = trimmed
            .strip_prefix(lo)
            .or_else(|| trimmed.strip_prefix(hi))
        {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |v| v as f64);
        }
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

/// Threshold above which `JsObject` builds a `HashMap` index for O(1) lookup.
const SMALL_OBJ_LIMIT: usize = 24;

/// Deterministic insertion-ordered JS object with zero-HashMap fast path for small objects
/// and automatic O(1) index promotion for larger objects.
#[derive(Clone, Debug, Default)]
pub(crate) struct JsObject {
    entries: Vec<Option<(Arc<str>, Value)>>,
    index: Option<HashMap<Arc<str>, usize>>,
    live_len: usize,
    key_bytes: usize,
    pub(crate) error_tag: bool,
}

impl JsObject {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
            ..Self::default()
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.live_len
    }

    pub(crate) fn key_bytes(&self) -> usize {
        self.key_bytes
    }

    #[inline]
    fn find_slot(&self, key: &str) -> Option<usize> {
        if let Some(index) = &self.index {
            return index.get(key).copied();
        }
        self.entries
            .iter()
            .position(|slot| matches!(slot, Some((k, _)) if k.as_ref() == key))
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.find_slot(key).is_some()
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        let idx = self.find_slot(key)?;
        self.entries[idx].as_ref().map(|(_, v)| v)
    }

    /// Insert or update a property using an owned `String` key.
    pub(crate) fn set(
        &mut self,
        key: String,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        self.set_arc(Arc::from(key), value, span)
    }

    /// Insert or update a property using a shared `Arc<str>` key with zero string copy.
    pub(crate) fn set_arc(
        &mut self,
        key: Arc<str>,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        if is_forbidden_property(&key) {
            return Err(ScriptError::forbidden_prop(key.as_ref(), span));
        }
        if let Some(idx) = self.find_slot(key.as_ref()) {
            if let Some((_, slot)) = &mut self.entries[idx] {
                *slot = value;
            }
            return Ok(false);
        }
        self.insert_new(key, value);
        Ok(true)
    }

    fn insert_new(&mut self, shared: Arc<str>, value: Value) {
        let idx = self.entries.len();
        self.key_bytes = self.key_bytes.saturating_add(shared.len());
        if let Some(index) = &mut self.index {
            index.insert(shared.clone(), idx);
        }
        self.entries.push(Some((shared, value)));
        self.live_len += 1;
        if self.index.is_none() && self.entries.len() > SMALL_OBJ_LIMIT {
            self.index = Some(
                self.entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, slot)| slot.as_ref().map(|(k, _)| (k.clone(), i)))
                    .collect(),
            );
        }
    }

    pub(crate) fn delete(
        &mut self,
        key: &str,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        if is_forbidden_property(key) {
            return Err(ScriptError::forbidden_prop(key, span));
        }
        let Some(idx) = self.find_slot(key) else {
            return Ok(false);
        };
        if let Some(index) = &mut self.index {
            index.remove(key);
        }
        if let Some((removed_key, _)) = self.entries[idx].take() {
            self.key_bytes = self.key_bytes.saturating_sub(removed_key.len());
        }
        self.live_len -= 1;
        if self.index.is_none() {
            self.entries.remove(idx);
        } else if self.entries.len() > 32 && self.live_len * 2 < self.entries.len() {
            self.compact();
        }
        Ok(true)
    }

    fn compact(&mut self) {
        let old = std::mem::take(&mut self.entries);
        if let Some(index) = &mut self.index {
            index.clear();
        }
        for item in old.into_iter().flatten() {
            let idx = self.entries.len();
            if let Some(index) = &mut self.index {
                index.insert(item.0.clone(), idx);
            }
            self.entries.push(Some(item));
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, v)| (k.as_ref(), v)))
    }

    pub(crate) fn iter_arc(&self) -> impl Iterator<Item = (&Arc<str>, &Value)> {
        self.entries
            .iter()
            .filter_map(|e| e.as_ref().map(|(k, v)| (k, v)))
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

const SMALL_ENV_LIMIT: usize = 12;

#[derive(Clone, Debug)]
pub(crate) enum EnvBindings {
    Small(Vec<(Arc<str>, Binding)>),
    Map(HashMap<Arc<str>, Binding>),
}

impl EnvBindings {
    pub(crate) fn new() -> Self {
        Self::Small(Vec::new())
    }

    pub(crate) fn clear(&mut self) {
        match self {
            Self::Small(items) => items.clear(),
            Self::Map(_) => *self = Self::Small(Vec::new()),
        }
    }

    #[inline]
    pub(crate) fn contains_key(&self, name: &str) -> bool {
        match self {
            Self::Small(items) => items.iter().any(|(k, _)| k.as_ref() == name),
            Self::Map(map) => map.contains_key(name),
        }
    }

    #[inline]
    pub(crate) fn get(&self, name: &str) -> Option<&Binding> {
        match self {
            Self::Small(items) => items
                .iter()
                .find_map(|(k, b)| (k.as_ref() == name).then_some(b)),
            Self::Map(map) => map.get(name),
        }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, name: &str) -> Option<&mut Binding> {
        match self {
            Self::Small(items) => items
                .iter_mut()
                .find_map(|(k, b)| (k.as_ref() == name).then_some(b)),
            Self::Map(map) => map.get_mut(name),
        }
    }

    pub(crate) fn insert_new(&mut self, name: Arc<str>, binding: Binding) {
        match self {
            Self::Small(items) => {
                if items.len() >= SMALL_ENV_LIMIT {
                    let mut map = HashMap::with_capacity(items.len() * 2 + 2);
                    for (k, v) in items.drain(..) {
                        map.insert(k, v);
                    }
                    map.insert(name, binding);
                    *self = Self::Map(map);
                } else {
                    items.push((name, binding));
                }
            }
            Self::Map(map) => {
                map.insert(name, binding);
            }
        }
    }

    pub(crate) fn for_each_entry(&self, mut f: impl FnMut(&str, &Binding)) {
        match self {
            Self::Small(items) => {
                for (k, b) in items {
                    f(k.as_ref(), b);
                }
            }
            Self::Map(map) => {
                for (k, b) in map {
                    f(k.as_ref(), b);
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Env {
    pub(crate) parent: Option<EnvId>,
    pub(crate) is_function_scope: bool,
    pub(crate) bindings: EnvBindings,
    /// True once any closure captures this environment or a descendant environment,
    /// or for permanently rooted environments (`global_env`, `module_env`).
    pub(crate) escaped: bool,
}
