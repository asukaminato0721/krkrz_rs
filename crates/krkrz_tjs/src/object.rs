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

macro_rules! string_enum {
    (
        $vis:vis enum $name:ident {
            $($variant:ident => $str:literal),* $(,)?
        }
    ) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $name {
            $($variant,)*
        }
        impl $name {
            #[allow(dead_code)]
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $str,)*
                }
            }
            #[allow(dead_code)]
            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $($str => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

string_enum! {
    pub(crate) enum ArrayMethod {
        Ctor => "Array",
        Pack => "pack",
        Add => "add",
        Push => "push",
        Pop => "pop",
        Shift => "shift",
        Unshift => "unshift",
        Erase => "erase",
        Remove => "remove",
        Insert => "insert",
        Clear => "clear",
        Reverse => "reverse",
        Join => "join",
        Find => "find",
        GetCount => "get:count",
        SetCount => "set:count",
    }
}

string_enum! {
    pub(crate) enum StringMethod {
        Sprintf => "sprintf",
        Escape => "escape",
        Replace => "replace",
        Match => "match",
        Reverse => "reverse",
        Trim => "trim",
        Repeat => "repeat",
        Split => "split",
        Substring => "substring",
        Substr => "substr",
        IndexOf => "indexOf",
        CharAt => "charAt",
        CharCodeAt => "charCodeAt",
        ToLowerCase => "toLowerCase",
        ToUpperCase => "toUpperCase",
    }
}

string_enum! {
    pub(crate) enum RegExpMethod {
        Replace => "replace",
        Split => "split",
        Match => "match",
        Test => "test",
        Exec => "exec",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoundMethod {
    String(StringMethod),
    RegExp(RegExpMethod),
}

string_enum! {
    pub(crate) enum MathOp {
        Abs => "abs",
        Acos => "acos",
        Asin => "asin",
        Atan => "atan",
        Atan2 => "atan2",
        Ceil => "ceil",
        Cos => "cos",
        Exp => "exp",
        Floor => "floor",
        Log => "log",
        Max => "max",
        Min => "min",
        Pow => "pow",
        Random => "random",
        Round => "round",
        Sin => "sin",
        Sqrt => "sqrt",
        Tan => "tan",
        E => "E",
        Log2E => "LOG2E",
        Log10E => "LOG10E",
        Ln10 => "LN10",
        Ln2 => "LN2",
        Pi => "PI",
        Sqrt1_2 => "SQRT1_2",
        Sqrt2 => "SQRT2",
    }
}

impl MathOp {
    pub const METHODS: &'static [Self] = &[
        Self::Abs,
        Self::Acos,
        Self::Asin,
        Self::Atan,
        Self::Atan2,
        Self::Ceil,
        Self::Cos,
        Self::Exp,
        Self::Floor,
        Self::Log,
        Self::Max,
        Self::Min,
        Self::Pow,
        Self::Random,
        Self::Round,
        Self::Sin,
        Self::Sqrt,
        Self::Tan,
    ];
    pub const CONSTANTS: &'static [Self] = &[
        Self::E,
        Self::Log2E,
        Self::Log10E,
        Self::Ln10,
        Self::Ln2,
        Self::Pi,
        Self::Sqrt1_2,
        Self::Sqrt2,
    ];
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
/// Packs `(domain: u8, op: u16)` for O(1) two-level integer dispatch and targeted GC tracing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HostTag(pub u32);

impl HostTag {
    pub const NONE: Self = Self(0);

    #[inline]
    pub const fn pack(domain: u8, op: u16) -> Self {
        Self(((domain as u32) << 16) | (op as u32))
    }

    #[inline]
    pub const fn domain(self) -> u8 {
        (self.0 >> 16) as u8
    }

    #[inline]
    pub const fn op(self) -> u16 {
        self.0 as u16
    }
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

    #[inline]
    pub fn is_property(&self) -> bool {
        matches!(
            self.kind,
            ObjectKind::Property { .. } | ObjectKind::VariantProperty(_)
        )
    }

    #[inline]
    pub fn is_callable(&self) -> bool {
        matches!(
            self.kind,
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Method { .. }
        )
    }

    #[inline]
    pub fn clear_members(&mut self) {
        self.members = None;
        self.template = None;
        self.class_template_cache = None;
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
