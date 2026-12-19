use crate::{Program, Value, member_layout::MemberTable};
use serde::Serialize;
use std::sync::Arc;

#[derive(Clone, Debug, Serialize)]
pub struct Function {
    pub name: String,
    pub parameters: Vec<String>,
    pub rest: Option<String>,
    pub program: Program,
}

#[derive(Clone, Debug, Serialize)]
pub struct Property {
    pub name: String,
    pub getter: Option<Function>,
    pub setter: Option<Function>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Class {
    pub name: String,
    pub bases: Vec<Program>,
    pub methods: Vec<Function>,
    pub properties: Vec<Property>,
    pub initializer: Option<Program>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArrayMethod {
    Ctor,
    Pack,
    Add,
    Push,
    Pop,
    Shift,
    Unshift,
    Erase,
    Remove,
    Insert,
    Clear,
    Reverse,
    Join,
    Find,
    GetCount,
    SetCount,
}

impl ArrayMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ctor => "Array",
            Self::Pack => "pack",
            Self::Add => "add",
            Self::Push => "push",
            Self::Pop => "pop",
            Self::Shift => "shift",
            Self::Unshift => "unshift",
            Self::Erase => "erase",
            Self::Remove => "remove",
            Self::Insert => "insert",
            Self::Clear => "clear",
            Self::Reverse => "reverse",
            Self::Join => "join",
            Self::Find => "find",
            Self::GetCount => "get:count",
            Self::SetCount => "set:count",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StringMethod {
    Sprintf,
    Escape,
    Replace,
    Match,
    Reverse,
    Trim,
    Repeat,
    Split,
    Substring,
    Substr,
    IndexOf,
    CharAt,
    CharCodeAt,
    ToLowerCase,
    ToUpperCase,
}

impl StringMethod {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "sprintf" => Self::Sprintf,
            "escape" => Self::Escape,
            "replace" => Self::Replace,
            "match" => Self::Match,
            "reverse" => Self::Reverse,
            "trim" => Self::Trim,
            "repeat" => Self::Repeat,
            "split" => Self::Split,
            "substring" => Self::Substring,
            "substr" => Self::Substr,
            "indexOf" => Self::IndexOf,
            "charAt" => Self::CharAt,
            "charCodeAt" => Self::CharCodeAt,
            "toLowerCase" => Self::ToLowerCase,
            "toUpperCase" => Self::ToUpperCase,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sprintf => "sprintf",
            Self::Escape => "escape",
            Self::Replace => "replace",
            Self::Match => "match",
            Self::Reverse => "reverse",
            Self::Trim => "trim",
            Self::Repeat => "repeat",
            Self::Split => "split",
            Self::Substring => "substring",
            Self::Substr => "substr",
            Self::IndexOf => "indexOf",
            Self::CharAt => "charAt",
            Self::CharCodeAt => "charCodeAt",
            Self::ToLowerCase => "toLowerCase",
            Self::ToUpperCase => "toUpperCase",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegExpMethod {
    Replace,
    Split,
    Match,
    Test,
    Exec,
}

impl RegExpMethod {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "replace" => Self::Replace,
            "split" => Self::Split,
            "match" => Self::Match,
            "test" => Self::Test,
            "exec" => Self::Exec,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Split => "split",
            Self::Match => "match",
            Self::Test => "test",
            Self::Exec => "exec",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoundMethod {
    String(StringMethod),
    RegExp(RegExpMethod),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MathOp {
    Abs,
    Acos,
    Asin,
    Atan,
    Atan2,
    Ceil,
    Cos,
    Exp,
    Floor,
    Log,
    Max,
    Min,
    Pow,
    Random,
    Round,
    Sin,
    Sqrt,
    Tan,
    E,
    Log2E,
    Log10E,
    Ln10,
    Ln2,
    Pi,
    Sqrt1_2,
    Sqrt2,
}

impl MathOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Abs => "abs",
            Self::Acos => "acos",
            Self::Asin => "asin",
            Self::Atan => "atan",
            Self::Atan2 => "atan2",
            Self::Ceil => "ceil",
            Self::Cos => "cos",
            Self::Exp => "exp",
            Self::Floor => "floor",
            Self::Log => "log",
            Self::Max => "max",
            Self::Min => "min",
            Self::Pow => "pow",
            Self::Random => "random",
            Self::Round => "round",
            Self::Sin => "sin",
            Self::Sqrt => "sqrt",
            Self::Tan => "tan",
            Self::E => "E",
            Self::Log2E => "LOG2E",
            Self::Log10E => "LOG10E",
            Self::Ln10 => "LN10",
            Self::Ln2 => "LN2",
            Self::Pi => "PI",
            Self::Sqrt1_2 => "SQRT1_2",
            Self::Sqrt2 => "SQRT2",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinFn {
    ArrayCtor,
    ArraySort,
    ArrayAssign,
    ArrayAssignStruct,
    ArraySplit,
    ArrayMethod(ArrayMethod),
    DictCtor,
    DictAssign,
    DictAssignStruct,
    DictClear,
    RegExpCtor,
    ExceptionConstruct,
    ExceptionFinalize,
    Date(&'static str),
    RandomGenerator(&'static str),
    Math(MathOp),
    ScriptsEx(&'static str),
    Serialization { array: bool, method: &'static str },
}

impl BuiltinFn {
    pub fn is_builtin_constructor(self) -> bool {
        matches!(self, Self::ArrayCtor | Self::DictCtor | Self::RegExpCtor)
    }
}

/// Opaque host-defined routing tag attached to native operations and classes.
/// Enables O(1) host dispatch and targeted GC tracing without string-prefix parsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HostTag(pub u32);

impl HostTag {
    pub const NONE: Self = Self(0);
}

#[derive(Clone, Debug)]
pub(crate) struct NativeLifecycle {
    pub tag: HostTag,
    pub init: Arc<str>,
    pub finalize: Arc<str>,
}

#[derive(Clone, Debug)]
pub(crate) struct NativeFinalizer {
    pub tag: HostTag,
    pub name: Arc<str>,
}

#[derive(Clone, Debug)]
pub(crate) enum ClassInitializer {
    None,
    BuiltinDate,
    BuiltinRandomGenerator,
    Host(NativeLifecycle),
}

#[derive(Clone, Debug)]
pub(crate) enum NativeTarget {
    Builtin(BuiltinFn),
    Host { tag: HostTag, name: Arc<str> },
}

#[derive(Clone, Debug)]
pub(crate) enum ObjectKind {
    Global,
    Namespace,
    Dictionary,
    ReadOnly(crate::readonly::ReadOnlyView),
    Array(Vec<Value>),
    Function(Arc<Function>),
    Class {
        definition: Arc<Class>,
        initializer: ClassInitializer,
    },
    Instance,
    RegExp {
        compiled: Arc<fancy_regex::Regex>,
        global: bool,
    },
    Property {
        getter: Option<Value>,
        setter: Option<Value>,
    },
    VariantProperty(Value),
    Super {
        bases: Vec<usize>,
        context: usize,
    },
    Native(NativeTarget),
    Method {
        receiver: Value,
        method: BoundMethod,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct Object {
    pub kind: ObjectKind,
    /// Lazily allocated own member table (overlays `template` when present).
    pub members: Option<Box<MemberTable>>,
    /// Immutable COW snapshot of base class members (shared across Array & Instance).
    pub template: Option<Arc<MemberTable>>,
    /// Cached non-static member snapshot for class objects (invalidated on mutation).
    pub class_template_cache: Option<Arc<MemberTable>>,
    pub owner: Option<usize>,
    pub date: Option<i64>,
    pub random_generator: Option<Box<crate::random_generator::Generator>>,
    pub classes: Vec<String>,
    // Native static methods receive the script caller's this, not their namespace.
    pub native_static: bool,
    pub call_missing: bool,
    pub processing_missing: bool,
    pub hash_generation: u64,
    pub valid: bool,
    pub finalizing: bool,
    pub native_finalizers: Vec<NativeFinalizer>,
}

impl Object {
    pub fn new(kind: ObjectKind) -> Self {
        Self {
            kind,
            members: None,
            template: None,
            class_template_cache: None,
            owner: None,
            date: None,
            random_generator: None,
            classes: vec![],
            native_static: false,
            call_missing: false,
            processing_missing: false,
            hash_generation: 0,
            valid: true,
            finalizing: false,
            native_finalizers: vec![],
        }
    }

    #[inline]
    pub fn members_ref(&self) -> Option<&MemberTable> {
        self.members.as_deref()
    }

    #[inline]
    pub fn members_mut(&mut self) -> &mut MemberTable {
        self.class_template_cache = None;
        self.members
            .get_or_insert_with(|| Box::new(MemberTable::default()))
    }

    #[inline]
    pub fn member_count(&self) -> usize {
        self.members.as_ref().map_or(0, |table| table.len())
    }
}

/// Engine limitations and resource limits must not disappear inside a script catch.
#[derive(Debug)]
pub struct VmAbort(pub String);
impl std::fmt::Display for VmAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for VmAbort {}
pub fn unsupported(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(VmAbort(message.into()))
}

/// A script requested synchronous host termination. Script handlers must not catch it.
#[derive(Debug)]
pub struct VmExit(pub i32);
impl std::fmt::Display for VmExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "script requested exit with code {}", self.0)
    }
}
impl std::error::Error for VmExit {}

#[derive(Debug)]
pub(crate) struct Thrown {
    pub value: Value,
    pub message: String,
}
impl std::fmt::Display for Thrown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Thrown {}
