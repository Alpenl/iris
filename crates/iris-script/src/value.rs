//! Runtime values, ordered JS objects, and JS type coercions.
pub(crate) use crate::ast::JsStr;
use crate::{
    ast::FnDecl,
    error::{ScriptError, SourceSpan},
    regex::CompiledRegex,
    validate::is_forbidden_property,
};
use std::{collections::HashMap, sync::Arc};

macro_rules! define_ids {
    ($($name:ident),* $(,)?) => {
        $(#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) struct $name(pub usize);)*
    };
}
define_ids!(ObjId, ArrId, EnvId, ClosureId, ElemId);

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
        Some(match tag {
            "button" | "Button" => Self::Button,
            "text" | "Text" => Self::Text,
            "section" | "Section" => Self::Section,
            "row" | "Row" => Self::Row,
            "column" | "Column" => Self::Column,
            "list" | "List" => Self::List,
            "fragment" | "Fragment" => Self::Fragment,
            "toggle" | "Toggle" | "checkbox" | "Checkbox" | "switch" | "Switch" => Self::Toggle,
            _ => return None,
        })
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

macro_rules! define_ops {
    ($vis:vis enum $enum_name:ident { $($variant:ident => $primary:literal $(| $alias:literal)*),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $enum_name { $($variant,)* }
        impl $enum_name {
            pub(crate) fn from_name(key: &str) -> Option<Self> {
                Some(match key {
                    $($primary $(| $alias)* => Self::$variant,)*
                    _ => return None,
                })
            }
        }
    };
    ($vis:vis enum $enum_name:ident [as_str: $as_str_fn:ident] { $($variant:ident => $primary:literal $(| $alias:literal)*),* $(,)? }) => {
        define_ops! { $vis enum $enum_name { $($variant => $primary $(| $alias)*),* } }
        impl $enum_name {
            pub(crate) const fn $as_str_fn(self) -> &'static str {
                match self { $(Self::$variant => $primary,)* }
            }
        }
    };
}

define_ops! {
    pub(crate) enum MathOp {
        Abs => "abs", Ceil => "ceil", Floor => "floor", Round => "round", Trunc => "trunc",
        Min => "min", Max => "max", Pow => "pow", Sqrt => "sqrt", Cbrt => "cbrt",
        Sign => "sign", Clz32 => "clz32", Imul => "imul", Log => "log", Log2 => "log2",
        Log10 => "log10", Exp => "exp", Sin => "sin", Cos => "cos", Tan => "tan",
        Asin => "asin", Acos => "acos", Atan => "atan", Atan2 => "atan2", Hypot => "hypot",
    }
}

define_ops! {
    pub(crate) enum StringOp {
        Trim => "trim", TrimStart => "trimStart" | "trimLeft", TrimEnd => "trimEnd" | "trimRight",
        ToLowerCase => "toLowerCase", ToUpperCase => "toUpperCase", Slice => "slice",
        Substring => "substring", Split => "split", Includes => "includes",
        StartsWith => "startsWith", EndsWith => "endsWith", IndexOf => "indexOf",
        LastIndexOf => "lastIndexOf", Replace => "replace", ReplaceAll => "replaceAll",
        Match => "match", Search => "search", Repeat => "repeat", PadStart => "padStart",
        PadEnd => "padEnd", Concat => "concat", CharAt => "charAt", CharCodeAt => "charCodeAt",
        At => "at",
    }
}

define_ops! {
    pub(crate) enum ArrayOp [as_str: as_str] {
        Push => "push", Pop => "pop", Shift => "shift", Unshift => "unshift", Slice => "slice",
        Splice => "splice", Concat => "concat", Join => "join", Includes => "includes",
        IndexOf => "indexOf", LastIndexOf => "lastIndexOf", At => "at", Reverse => "reverse",
        Flat => "flat", FlatMap => "flatMap", Map => "map", Filter => "filter",
        Reduce => "reduce", ReduceRight => "reduceRight", Find => "find", FindIndex => "findIndex",
        Some => "some", Every => "every", ForEach => "forEach", Sort => "sort", Fill => "fill",
    }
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
    CreateElement,
    UiComponent(UiKind),
    UiListHelper,
    UiTextHelper,
    CommandsRun,
    MediaGet,
    MediaSet,
    MediaUpdate,
    UiToast,
    ResourceReadText,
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
    String(JsStr),
    Object(ObjId),
    Array(ArrId),
    Closure(ClosureId),
    Native(NativeFn),
    Namespace(BuiltinNamespace),
    Regex(Arc<CompiledRegex>),
    Element(ElemId),
}

impl Value {
    #[inline]
    pub(crate) fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Null)
    }

    #[inline]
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

    #[inline]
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
            (Self::Bool(_), _) => Self::Number(self.to_number()).abstract_eq(other),
            (_, Self::Bool(_)) => self.abstract_eq(&Self::Number(other.to_number())),
            _ => self.strict_eq(other),
        }
    }
}

pub(crate) fn parse_js_number_string(s: &str) -> f64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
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
    let rem = n.trunc().rem_euclid(4_294_967_296.0);
    if rem >= 2_147_483_648.0 {
        (rem - 4_294_967_296.0) as i32
    } else {
        rem as i32
    }
}

#[inline]
pub(crate) fn to_uint32(n: f64) -> u32 {
    to_int32(n) as u32
}

const SMALL_OBJ_LIMIT: usize = 24;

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

    pub(crate) fn from_unique_pairs(pairs: &[(&Arc<str>, Value)]) -> Self {
        let mut key_bytes = 0usize;
        let entries = pairs
            .iter()
            .map(|(k, v)| {
                key_bytes += k.len();
                Some(((*k).clone(), v.clone()))
            })
            .collect();
        Self {
            entries,
            index: None,
            live_len: pairs.len(),
            key_bytes,
            error_tag: false,
        }
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.live_len
    }

    #[inline(always)]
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
            .position(|s| matches!(s, Some((k, _)) if k.as_ref() == key))
    }

    #[inline]
    fn find_slot_arc(&self, key: &Arc<str>) -> Option<usize> {
        if let Some(index) = &self.index {
            return index.get(key.as_ref()).copied();
        }
        self.entries.iter().position(
            |s| matches!(s, Some((k, _)) if Arc::ptr_eq(k, key) || k.as_ref() == key.as_ref()),
        )
    }

    #[inline]
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.find_slot(key).is_some()
    }

    #[inline]
    pub(crate) fn contains_key_arc(&self, key: &Arc<str>) -> bool {
        self.find_slot_arc(key).is_some()
    }

    #[inline]
    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        self.entries[self.find_slot(key)?].as_ref().map(|(_, v)| v)
    }

    #[inline]
    pub(crate) fn get_arc(&self, key: &Arc<str>) -> Option<&Value> {
        self.entries[self.find_slot_arc(key)?]
            .as_ref()
            .map(|(_, v)| v)
    }

    pub(crate) fn set(
        &mut self,
        key: String,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        self.set_arc(Arc::from(key), value, span)
    }

    pub(crate) fn set_arc(
        &mut self,
        key: Arc<str>,
        value: Value,
        span: Option<SourceSpan>,
    ) -> Result<bool, ScriptError> {
        if is_forbidden_property(&key) {
            return Err(ScriptError::forbidden_prop(key.as_ref(), span));
        }
        if let Some(idx) = self.find_slot_arc(&key) {
            if let Some((_, slot)) = &mut self.entries[idx] {
                *slot = value;
            }
            return Ok(false);
        }
        self.insert_new(key, value);
        Ok(true)
    }

    pub(crate) fn insert_new(&mut self, shared: Arc<str>, value: Value) {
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
                    .filter_map(|(i, s)| s.as_ref().map(|(k, _)| (k.clone(), i)))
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
            let old = std::mem::take(&mut self.entries);
            if let Some(index) = &mut self.index {
                index.clear();
            }
            for item in old.into_iter().flatten() {
                let i = self.entries.len();
                if let Some(index) = &mut self.index {
                    index.insert(item.0.clone(), i);
                }
                self.entries.push(Some(item));
            }
        }
        Ok(true)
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

const SMALL_ENV_LIMIT: usize = 16;

#[derive(Clone, Debug)]
pub(crate) enum EnvBindings {
    Small(Vec<(Arc<str>, Binding)>),
    Map(HashMap<Arc<str>, Binding>),
}

impl EnvBindings {
    pub(crate) fn new() -> Self {
        Self::Small(Vec::with_capacity(8))
    }

    pub(crate) fn clear(&mut self) {
        match self {
            Self::Small(items) => items.clear(),
            Self::Map(_) => *self = Self::Small(Vec::with_capacity(8)),
        }
    }

    #[inline]
    pub(crate) fn contains_key_arc(&self, name: &Arc<str>) -> bool {
        self.get_arc(name).is_some()
    }

    #[inline]
    pub(crate) fn get_arc(&self, name: &Arc<str>) -> Option<&Binding> {
        match self {
            Self::Small(items) => items.iter().find_map(|(k, b)| {
                (Arc::ptr_eq(k, name) || k.as_ref() == name.as_ref()).then_some(b)
            }),
            Self::Map(map) => map.get(name.as_ref()),
        }
    }

    #[inline]
    pub(crate) fn get_mut_arc(&mut self, name: &Arc<str>) -> Option<&mut Binding> {
        match self {
            Self::Small(items) => items.iter_mut().find_map(|(k, b)| {
                (Arc::ptr_eq(k, name) || k.as_ref() == name.as_ref()).then_some(b)
            }),
            Self::Map(map) => map.get_mut(name.as_ref()),
        }
    }

    pub(crate) fn insert_new(&mut self, name: Arc<str>, binding: Binding) {
        match self {
            Self::Small(items) if items.len() >= SMALL_ENV_LIMIT => {
                let mut map: HashMap<Arc<str>, Binding> = items.drain(..).collect();
                map.insert(name, binding);
                *self = Self::Map(map);
            }
            Self::Small(items) => items.push((name, binding)),
            Self::Map(map) => {
                map.insert(name, binding);
            }
        }
    }

    pub(crate) fn for_each_entry(&self, mut f: impl FnMut(&str, &Binding)) {
        match self {
            Self::Small(items) => items.iter().for_each(|(k, b)| f(k.as_ref(), b)),
            Self::Map(map) => map.iter().for_each(|(k, b)| f(k.as_ref(), b)),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Env {
    pub(crate) parent: Option<EnvId>,
    pub(crate) is_function_scope: bool,
    pub(crate) bindings: EnvBindings,
    pub(crate) escaped: bool,
}
