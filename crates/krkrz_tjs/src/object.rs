use crate::{Program, Value, member_layout::MemberTable};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Function {
    pub name: String,
    pub parameters: Vec<String>,
    pub rest: Option<String>,
    pub program: Program,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Property {
    pub name: String,
    pub getter: Option<Function>,
    pub setter: Option<Function>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "Array" => Self::Ctor,
            "pack" => Self::Pack,
            "add" => Self::Add,
            "push" => Self::Push,
            "pop" => Self::Pop,
            "shift" => Self::Shift,
            "unshift" => Self::Unshift,
            "erase" => Self::Erase,
            "remove" => Self::Remove,
            "insert" => Self::Insert,
            "clear" => Self::Clear,
            "reverse" => Self::Reverse,
            "join" => Self::Join,
            "find" => Self::Find,
            "get:count" => Self::GetCount,
            "set:count" => Self::SetCount,
            _ => return None,
        })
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
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "abs" => Self::Abs,
            "acos" => Self::Acos,
            "asin" => Self::Asin,
            "atan" => Self::Atan,
            "atan2" => Self::Atan2,
            "ceil" => Self::Ceil,
            "cos" => Self::Cos,
            "exp" => Self::Exp,
            "floor" => Self::Floor,
            "log" => Self::Log,
            "max" => Self::Max,
            "min" => Self::Min,
            "pow" => Self::Pow,
            "random" => Self::Random,
            "round" => Self::Round,
            "sin" => Self::Sin,
            "sqrt" => Self::Sqrt,
            "tan" => Self::Tan,
            "E" => Self::E,
            "LOG2E" => Self::Log2E,
            "LOG10E" => Self::Log10E,
            "LN10" => Self::Ln10,
            "LN2" => Self::Ln2,
            "PI" => Self::Pi,
            "SQRT1_2" => Self::Sqrt1_2,
            "SQRT2" => Self::Sqrt2,
            _ => return None,
        })
    }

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
    Serialization(&'static str),
}

impl BuiltinFn {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "Array" => Some(Self::ArrayCtor),
            "Array.sort" => Some(Self::ArraySort),
            "Array.assign" => Some(Self::ArrayAssign),
            "Array.assignStruct" => Some(Self::ArrayAssignStruct),
            "Array.split" => Some(Self::ArraySplit),
            "Dictionary" => Some(Self::DictCtor),
            "Dictionary.assign" => Some(Self::DictAssign),
            "Dictionary.assignStruct" => Some(Self::DictAssignStruct),
            "Dictionary.clear" => Some(Self::DictClear),
            "RegExp" => Some(Self::RegExpCtor),
            "Exception.construct" => Some(Self::ExceptionConstruct),
            "Exception.finalize" => Some(Self::ExceptionFinalize),
            _ => {
                if let Some(method) = name.strip_prefix("Array.") {
                    ArrayMethod::parse(method).map(Self::ArrayMethod)
                } else if let Some(method) = name.strip_prefix("Math.") {
                    MathOp::parse(method).map(Self::Math)
                } else if let Some(method) = name.strip_prefix("Date.") {
                    static_str_match(
                        method,
                        &[
                            "Date",
                            "finalize",
                            "getYear",
                            "getMonth",
                            "getDate",
                            "getDay",
                            "getHours",
                            "getMinutes",
                            "getSeconds",
                            "getTime",
                            "setYear",
                            "setMonth",
                            "setDate",
                            "setHours",
                            "setMinutes",
                            "setSeconds",
                            "setTime",
                            "parse",
                            "getTimezoneOffset",
                        ],
                    )
                    .map(Self::Date)
                } else if let Some(method) = name.strip_prefix("RandomGenerator.") {
                    static_str_match(
                        method,
                        &[
                            "RandomGenerator",
                            "randomize",
                            "random",
                            "random32",
                            "random63",
                            "random64",
                            "serialize",
                            "finalize",
                        ],
                    )
                    .map(Self::RandomGenerator)
                } else if let Some(method) = name.strip_prefix("ScriptsEx.") {
                    static_str_match(
                        method,
                        &[
                            "clone",
                            "equalStruct",
                            "equalStructNumericLoose",
                            "foreach",
                            "getObjectContext",
                            "isNullContext",
                            "getObjectCount",
                            "getObjectKeys",
                            "propGet",
                            "propSet",
                            "getMD5HashString",
                            "rehash",
                        ],
                    )
                    .map(Self::ScriptsEx)
                } else if let Some(method) = name.strip_prefix("Serialization.") {
                    static_str_match(
                        method,
                        &[
                            "Array.save",
                            "Array.load",
                            "Array.saveStruct",
                            "Array.save2",
                            "Array.saveStruct2",
                            "Array.toStructString",
                            "Dictionary.saveStruct",
                            "Dictionary.saveStruct2",
                            "Dictionary.toStructString",
                        ],
                    )
                    .map(Self::Serialization)
                } else {
                    None
                }
            }
        }
    }

    pub fn is_builtin_constructor(self) -> bool {
        matches!(self, Self::ArrayCtor | Self::DictCtor | Self::RegExpCtor)
    }
}

fn static_str_match(value: &str, candidates: &[&'static str]) -> Option<&'static str> {
    candidates.iter().copied().find(|candidate| *candidate == value)
}

#[derive(Clone, Debug)]
pub(crate) enum NativeTarget {
    Builtin(BuiltinFn),
    Host(Arc<str>),
}

impl NativeTarget {
    pub fn from_name(name: &str) -> Self {
        match BuiltinFn::parse(name) {
            Some(builtin) => Self::Builtin(builtin),
            None => Self::Host(Arc::from(name)),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ObjectKind {
    Global,
    Namespace,
    Dictionary,
    ReadOnly(crate::readonly::ReadOnlyView),
    Array {
        items: Vec<Value>,
        /// Copy-on-write snapshot of the Array class's non-static members at
        /// allocation time. Cleared once own `members` are materialized.
        template: Option<Arc<MemberTable>>,
    },
    Function(Arc<Function>),
    Class {
        definition: Arc<Class>,
        native_initializer: Option<Arc<str>>,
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
    /// Lazily allocated unified member table (values + flags + hash layout).
    pub members: Option<Box<MemberTable>>,
    /// Cached non-static member snapshot for class objects (used by Array COW).
    pub member_template: Option<Arc<MemberTable>>,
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
    pub native_finalizers: Vec<Arc<str>>,
}

impl Object {
    pub fn new(kind: ObjectKind) -> Self {
        Self {
            kind,
            members: None,
            member_template: None,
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
        self.member_template = None;
        self.members.get_or_insert_with(|| Box::new(MemberTable::default()))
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
