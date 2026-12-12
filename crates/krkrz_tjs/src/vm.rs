use crate::{
    BinaryOp, Class, Function, Property, UnaryOp, Value, VmAbort,
    gc::ObjectArena,
    member_layout::MemberTable,
    object::{BuiltinFn, NativeTarget, Object, ObjectKind, RegExpMethod, StringMethod, Thrown},
    unsupported,
    value::TjsString,
};
use anyhow::{Context, Result, bail, ensure};
use krkrz_core::SourceLocation;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    ops::Deref,
    sync::Arc,
};

/// O(1)-clonable immutable UTF-8 string (e.g. script storage name).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SharedStr(Arc<str>);

impl SharedStr {
    pub fn new(s: &str) -> Self {
        Self(Arc::from(s))
    }
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for SharedStr {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for SharedStr {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for SharedStr {
    fn from(s: String) -> Self {
        Self(Arc::from(s))
    }
}

impl Serialize for SharedStr {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SharedStr {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self(Arc::from(s)))
    }
}

/// Precomputed identifier carrying both UTF-8 (for `globals` lookup) and
/// pre-hashed UTF-16 `TjsString` (for `MemberTable` lookup) with zero runtime allocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameKey {
    pub utf8: SharedStr,
    pub utf16: TjsString,
}

impl NameKey {
    pub fn new(name: &str) -> Self {
        Self {
            utf8: SharedStr::new(name),
            utf16: TjsString::from_str_value(name),
        }
    }

    pub fn from_tjs_string(utf16: TjsString) -> Self {
        let utf8 = SharedStr::from(utf16.to_utf8_lossy());
        Self { utf8, utf16 }
    }
}

impl Serialize for NameKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.utf16.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for NameKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let utf16 = TjsString::deserialize(deserializer)?;
        Ok(Self::from_tjs_string(utf16))
    }
}

/// O(1)-clonable immutable shared payload for nested bytecode definitions
/// (`Function`, `Class`, `Property`) with transparent serde support.
#[derive(Clone, Debug)]
pub struct SharedArc<T>(Arc<T>);

impl<T> SharedArc<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    #[inline]
    pub fn arc(&self) -> Arc<T> {
        Arc::clone(&self.0)
    }

    pub fn make_mut(&mut self) -> &mut T
    where
        T: Clone,
    {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> Deref for SharedArc<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Serialize> Serialize for SharedArc<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for SharedArc<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Ok(Self(Arc::new(T::deserialize(deserializer)?)))
    }
}

/// Compact line/column entry stored in `Program::locations` side-table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineCol {
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Argument {
    Value(usize),
    Spread(usize),
    Forward,
    ForwardFrom(usize),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Op {
    ParameterRest {
        out: usize,
        index: usize,
    },
    ConstantObject {
        out: usize,
        identity: u64,
        literal: Box<crate::Literal>,
    },
    DeleteName {
        out: usize,
        name: NameKey,
    },
    DeleteLocalError,
    DeleteMember {
        out: usize,
        object: usize,
        key: usize,
    },
    Constant {
        out: usize,
        value: Value,
    },
    LoadGlobal {
        out: usize,
    },
    LoadThis {
        out: usize,
    },
    LoadSuper {
        out: usize,
    },
    Load {
        out: usize,
        name: NameKey,
        optional: bool,
        raw: bool,
    },
    Store {
        name: NameKey,
        input: usize,
        raw: bool,
    },
    Declare {
        name: NameKey,
        input: usize,
    },
    Move {
        out: usize,
        input: usize,
    },
    Unary {
        out: usize,
        op: UnaryOp,
        input: usize,
    },
    ToBool {
        out: usize,
        input: usize,
    },
    Binary {
        out: usize,
        op: BinaryOp,
        left: usize,
        right: usize,
    },
    Get {
        out: usize,
        object: usize,
        key: usize,
        optional: bool,
        raw: bool,
    },
    GetConst {
        out: usize,
        object: usize,
        key: TjsString,
        optional: bool,
        raw: bool,
    },
    TypeOfMember {
        out: usize,
        object: usize,
        key: usize,
    },
    Set {
        object: usize,
        key: usize,
        input: usize,
        raw: bool,
    },
    SetConst {
        object: usize,
        key: TjsString,
        input: usize,
        raw: bool,
    },
    Array {
        out: usize,
        items: Vec<usize>,
    },
    Dictionary {
        out: usize,
        items: Vec<(usize, usize)>,
    },
    Function {
        out: usize,
        function: SharedArc<Function>,
    },
    Call {
        out: usize,
        callee: usize,
        context: Option<usize>,
        args: Vec<Argument>,
        result_needed: bool,
    },
    CallMethod {
        out: usize,
        object: usize,
        method: NameKey,
        args: Vec<Argument>,
        result_needed: bool,
    },
    Construct {
        out: usize,
        callee: usize,
        args: Vec<Argument>,
    },
    Class {
        out: usize,
        definition: SharedArc<Class>,
    },
    Property {
        out: usize,
        definition: SharedArc<Property>,
    },
    ReadProperty {
        out: usize,
        input: usize,
    },
    WriteProperty {
        property: usize,
        input: usize,
    },
    Eval {
        out: usize,
        input: usize,
        result_needed: bool,
    },
    Jump {
        target: usize,
    },
    JumpUnless {
        input: usize,
        target: usize,
    },
    JumpIf {
        input: usize,
        target: usize,
    },
    EnterWith {
        input: usize,
    },
    LeaveWith,
    With {
        out: usize,
    },
    Try {
        target: usize,
        exception: usize,
    },
    EndTry,
    Unwind {
        handlers: usize,
        withs: usize,
    },
    Throw {
        input: usize,
    },
    Return {
        input: usize,
    },
}

/// Constructed on demand for `Host::trace` when instruction tracing is enabled.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instruction {
    pub location: SourceLocation,
    pub op: Op,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub storage: SharedStr,
    pub registers: usize,
    pub param_count: usize,
    pub code: Vec<Op>,
    pub locations: Vec<LineCol>,
    #[serde(skip)]
    validated: bool,
}

impl Program {
    pub(crate) fn new(storage: SharedStr, param_count: usize) -> Self {
        Self {
            storage,
            registers: 0,
            param_count,
            code: Vec::new(),
            locations: Vec::new(),
            validated: false,
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_depth(0)
    }

    pub(crate) fn mark_validated(&mut self) {
        self.validated = true;
        for op in &mut self.code {
            match op {
                Op::Function { function, .. } => function.make_mut().program.mark_validated(),
                Op::Property { definition, .. } => {
                    let def = definition.make_mut();
                    if let Some(f) = &mut def.getter {
                        f.program.mark_validated();
                    }
                    if let Some(f) = &mut def.setter {
                        f.program.mark_validated();
                    }
                }
                Op::Class { definition, .. } => {
                    let def = definition.make_mut();
                    for base in &mut def.bases {
                        base.mark_validated();
                    }
                    for f in &mut def.methods {
                        f.program.mark_validated();
                    }
                    if let Some(p) = &mut def.initializer {
                        p.mark_validated();
                    }
                    for p in &mut def.properties {
                        if let Some(f) = &mut p.getter {
                            f.program.mark_validated();
                        }
                        if let Some(f) = &mut p.setter {
                            f.program.mark_validated();
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn validate_depth(&self, depth: usize) -> Result<()> {
        ensure!(
            depth < 128
                && self.registers <= 1_000_000
                && self.code.len() <= 1_000_000
                && self.code.len() == self.locations.len()
                && self.param_count <= self.registers
                && self.param_count <= 1024,
            "TJS program exceeds limit"
        );
        let check = |r: usize| -> Result<()> {
            ensure!(r < self.registers, "invalid TJS register operand");
            Ok(())
        };
        for op in &self.code {
            match op {
                Op::ParameterRest { out, index } => {
                    ensure!(*index <= 1024, "invalid TJS parameter index");
                    check(*out)?;
                }
                Op::Constant { out, value } => {
                    ensure!(
                        !matches!(value, Value::Object(o) if o.object().is_some() || o.context().is_some()),
                        "live object handle in TJS constant pool"
                    );
                    check(*out)?;
                }
                Op::LoadGlobal { out }
                | Op::LoadThis { out }
                | Op::LoadSuper { out }
                | Op::Load { out, .. }
                | Op::DeleteName { out, .. }
                | Op::With { out } => check(*out)?,
                Op::Store { input, .. }
                | Op::Declare { input, .. }
                | Op::Return { input }
                | Op::Throw { input }
                | Op::EnterWith { input } => check(*input)?,
                Op::ReadProperty { out, input }
                | Op::Move { out, input }
                | Op::Unary { out, input, .. }
                | Op::ToBool { out, input }
                | Op::Eval { out, input, .. } => {
                    check(*out)?;
                    check(*input)?;
                }
                Op::Binary {
                    out, left, right, ..
                } => {
                    check(*out)?;
                    check(*left)?;
                    check(*right)?;
                }
                Op::Get {
                    out, object, key, ..
                }
                | Op::TypeOfMember { out, object, key }
                | Op::DeleteMember { out, object, key } => {
                    check(*out)?;
                    check(*object)?;
                    check(*key)?;
                }
                Op::GetConst { out, object, .. } => {
                    check(*out)?;
                    check(*object)?;
                }
                Op::Set {
                    object, key, input, ..
                } => {
                    check(*object)?;
                    check(*key)?;
                    check(*input)?;
                }
                Op::SetConst { object, input, .. } => {
                    check(*object)?;
                    check(*input)?;
                }
                Op::ConstantObject { out, literal, .. } => {
                    check(*out)?;
                    literal.validate(0)?;
                }
                Op::Array { out, items } => {
                    check(*out)?;
                    for &r in items {
                        check(r)?;
                    }
                }
                Op::Dictionary { out, items } => {
                    check(*out)?;
                    for &(key, value) in items {
                        check(key)?;
                        check(value)?;
                    }
                }
                Op::Function { out, function } => {
                    check(*out)?;
                    ensure!(function.parameters.len() <= 1024, "too many TJS parameters");
                    function.program.validate_depth(depth + 1)?;
                }
                Op::WriteProperty { property, input } => {
                    check(*property)?;
                    check(*input)?;
                }
                Op::Property { out, definition } => {
                    check(*out)?;
                    for f in [&definition.getter, &definition.setter]
                        .into_iter()
                        .flatten()
                    {
                        f.program.validate_depth(depth + 1)?;
                    }
                }
                Op::Class { out, definition } => {
                    check(*out)?;
                    for base in &definition.bases {
                        base.validate_depth(depth + 1)?;
                    }
                    for f in &definition.methods {
                        f.program.validate_depth(depth + 1)?;
                    }
                    if let Some(p) = &definition.initializer {
                        p.validate_depth(depth + 1)?;
                    }
                    for p in &definition.properties {
                        for f in [&p.getter, &p.setter].into_iter().flatten() {
                            f.program.validate_depth(depth + 1)?;
                        }
                    }
                }
                Op::Construct { out, callee, args } => {
                    check(*out)?;
                    check(*callee)?;
                    for arg in args {
                        if let Argument::Value(r) | Argument::Spread(r) = arg {
                            check(*r)?;
                        }
                    }
                }
                Op::Call {
                    out,
                    callee,
                    context,
                    args,
                    ..
                } => {
                    ensure!(args.len() <= 1024, "too many TJS arguments");
                    check(*out)?;
                    check(*callee)?;
                    if let Some(c) = context {
                        check(*c)?;
                    }
                    for arg in args {
                        if let Argument::Value(r) | Argument::Spread(r) = arg {
                            check(*r)?;
                        }
                    }
                }
                Op::CallMethod {
                    out, object, args, ..
                } => {
                    ensure!(args.len() <= 1024, "too many TJS arguments");
                    check(*out)?;
                    check(*object)?;
                    for arg in args {
                        if let Argument::Value(r) | Argument::Spread(r) = arg {
                            check(*r)?;
                        }
                    }
                }
                Op::JumpUnless { input, target } | Op::JumpIf { input, target } => {
                    check(*input)?;
                    ensure!(*target <= self.code.len(), "invalid TJS branch target");
                }
                Op::Jump { target } => {
                    ensure!(*target <= self.code.len(), "invalid TJS branch target");
                }
                Op::Try { target, exception } => {
                    check(*exception)?;
                    ensure!(*target <= self.code.len(), "invalid TJS handler target");
                }
                Op::DeleteLocalError
                | Op::LeaveWith
                | Op::EndTry
                | Op::Unwind { .. } => (),
            }
        }
        Ok(())
    }
}

pub trait Host {
    /// Strong roots held by the host between script calls.
    fn gc_roots(&self) -> Vec<Value> {
        Vec::new()
    }
    /// Zero-allocation sink variant of `gc_roots`.
    fn gc_roots_into(&self, out: &mut Vec<Value>) {
        out.extend(self.gc_roots());
    }
    /// Native outgoing references owned by a particular dispatch object.
    fn gc_trace(&self, _id: usize) -> Vec<Value> {
        Vec::new()
    }
    /// Zero-allocation sink variant of `gc_trace`.
    fn gc_trace_into(&self, id: usize, out: &mut Vec<Value>) {
        out.extend(self.gc_trace(id));
    }
    /// Unix wall time for Date. Replay hosts supply an epoch plus session time.
    fn unix_time_ms(&self) -> i64 {
        jiff::Timestamp::now().as_millisecond()
    }
    fn call(&mut self, vm: &mut Vm, name: &str, args: &[Value], budget: &mut u64) -> Result<Value>;
    /// Called with the resolved receiver, including an explicitly bound context.
    fn call_with_context(
        &mut self,
        vm: &mut Vm,
        name: &str,
        _context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        self.call(vm, name, args, budget)
    }
    /// Native calls can observe whether the VM supplied a result destination.
    #[allow(clippy::too_many_arguments)]
    fn call_with_result(
        &mut self,
        vm: &mut Vm,
        name: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
        _result_needed: bool,
    ) -> Result<Value> {
        self.call_with_context(vm, name, context, args, budget)
    }
    /// Fast check so the VM skips constructing `Instruction` when tracing is off.
    fn trace_enabled(&self) -> bool {
        false
    }
    fn trace(&mut self, _instruction: &Instruction) -> Result<()> {
        Ok(())
    }
}

impl Host for () {
    fn call(&mut self, _: &mut Vm, name: &str, _: &[Value], _: &mut u64) -> Result<Value> {
        Err(unsupported(format!("unsupported native call: {name}")))
    }
}

struct StackFrameLoc {
    storage: SharedStr,
    line: u32,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct EvalCacheKey {
    storage: String,
    source: String,
    expression: bool,
    pp_version: u64,
}

const EVAL_CACHE_LIMIT: usize = 256;

pub struct Vm {
    pub preprocessor: crate::Preprocessor,
    pub globals: HashMap<String, Value>,
    pub executed: u64,
    pub(crate) global_flags: HashMap<TjsString, u32>,
    pub(crate) objects: ObjectArena,
    pub(crate) allocations_since_gc: usize,
    pub(crate) collecting: bool,
    pub(crate) hash_generation: u64,
    pub(crate) literal_objects: BTreeMap<u64, Value>,
    pub(crate) native_array_class: usize,
    pub(crate) random_state: [u32; 4],
    pub(crate) depth: usize,
    stack: Vec<Value>,
    arg_pool: Vec<Vec<Value>>,
    stack_locations: Vec<StackFrameLoc>,
    eval_cache: HashMap<EvalCacheKey, Arc<Program>>,
}

impl Default for Vm {
    fn default() -> Self {
        let mut vm = Self {
            preprocessor: crate::Preprocessor::default(),
            globals: HashMap::with_capacity(64),
            global_flags: HashMap::new(),
            executed: 0,
            objects: ObjectArena::new(Object::new(ObjectKind::Global)),
            allocations_since_gc: 0,
            collecting: false,
            hash_generation: 0,
            literal_objects: BTreeMap::new(),
            native_array_class: 0,
            random_state: [123456789, 362436069, 521288629, 88675123],
            depth: 0,
            stack: Vec::with_capacity(256),
            arg_pool: Vec::new(),
            stack_locations: Vec::with_capacity(32),
            eval_cache: HashMap::new(),
        };
        for name in ["Array", "Dictionary", "RegExp"] {
            vm.register_native(name).expect("initial TJS heap");
        }
        let exception = vm
            .define_class(Arc::new(Class {
                name: "Exception".into(),
                bases: vec![],
                methods: vec![],
                properties: vec![],
                initializer: None,
            }))
            .expect("initial Exception class");
        vm.register_native_method(&exception, "Exception", "Exception.construct")
            .expect("Exception constructor");
        vm.register_native_method(&exception, "finalize", "Exception.finalize")
            .expect("Exception finalizer");
        vm.globals.insert("Exception".into(), exception);
        vm.register_serialization(false)
            .expect("initial serialization members");
        let array = vm.globals["Array"].clone();
        for method in [
            "Array",
            "pack",
            "assign",
            "assignStruct",
            "split",
            "sort",
            "add",
            "push",
            "pop",
            "shift",
            "unshift",
            "erase",
            "remove",
            "insert",
            "clear",
            "reverse",
            "join",
            "find",
        ] {
            vm.register_native_method(&array, method, &format!("Array.{method}"))
                .expect("initial Array member");
        }
        for property in ["count", "length"] {
            vm.register_native_property(
                &array,
                property,
                Some("Array.get:count"),
                Some("Array.set:count"),
            )
            .expect("initial Array property");
        }
        let dictionary = vm.globals["Dictionary"].clone();
        for method in ["assign", "assignStruct", "clear"] {
            vm.register_native_static_method(&dictionary, method, &format!("Dictionary.{method}"))
                .expect("initial Dictionary members");
            let function = vm
                .get_member(&dictionary, &Value::string(method), false)
                .expect("Dictionary method");
            let id = vm.object_id(&function).expect("Dictionary method object");
            vm.objects[id].native_static = true;
        }
        let id = vm.object_id(&array).expect("Array class");
        let native_array_clone = vm.objects[id].clone();
        vm.native_array_class = vm.objects.alloc(native_array_clone);
        vm.register_math().expect("initial Math members");
        vm.register_date().expect("initial Date members");
        vm
    }
}

struct Handler {
    target: usize,
    exception: usize,
    withs: usize,
}

pub(crate) struct Frame {
    handlers: Vec<Handler>,
    withs: Vec<Value>,
    pub(crate) context: usize,
    owner: Option<usize>,
    arguments: Vec<Value>,
}

impl Frame {
    pub(crate) fn global() -> Self {
        Self {
            handlers: Vec::new(),
            withs: Vec::new(),
            context: 0,
            owner: None,
            arguments: Vec::new(),
        }
    }
}

impl Vm {
    // TJS GPD/GPI/SPD/SPI use the current `this` when the receiver closure
    // has no bound context. This also applies to properties on class objects.
    #[inline]
    fn property_receiver(value: &Value, context: usize) -> Value {
        if let Value::Object(reference) = value
            && reference.context().is_none()
        {
            Value::Object(reference.with_context(Some(context)))
        } else {
            value.clone()
        }
    }

    pub(crate) fn array_template_for_class(&mut self, class_id: usize) -> Arc<MemberTable> {
        if let Some(template) = &self.objects[class_id].member_template {
            return Arc::clone(template);
        }
        let snapshot = self.objects[class_id]
            .members_ref()
            .map(|table| table.non_static_snapshot(crate::scripts_ex::STATIC))
            .unwrap_or_default();
        let template = Arc::new(snapshot);
        self.objects[class_id].member_template = Some(Arc::clone(&template));
        template
    }

    pub(crate) fn allocate(&mut self, kind: ObjectKind) -> Result<Value> {
        if self.objects.len() >= 100_000 {
            return Err(unsupported("TJS object allocation limit exceeded"));
        }
        let bound = matches!(
            kind,
            ObjectKind::Array { .. }
                | ObjectKind::Dictionary
                | ObjectKind::ReadOnly(_)
                | ObjectKind::Instance
                | ObjectKind::RegExp { .. }
        );
        let mut obj = Object::new(kind);
        obj.hash_generation = self.hash_generation;
        let id = self.objects.alloc(obj);
        self.allocations_since_gc += 1;
        Ok(if bound {
            Value::bound_object(id)
        } else {
            Value::object(id)
        })
    }

    #[inline]
    pub(crate) fn object_id(&self, value: &Value) -> Result<usize> {
        let id = self.object_handle(value)?;
        ensure!(self.objects[id].valid, "TJS object is invalid");
        Ok(id)
    }

    // Validity checks themselves must accept handles to invalidated objects.
    #[inline]
    pub(crate) fn object_handle(&self, value: &Value) -> Result<usize> {
        let Value::Object(reference) = value else {
            bail!("TJS value is not a non-null object");
        };
        let Some(id) = reference.object() else {
            bail!("TJS value is not a non-null object");
        };
        ensure!(self.objects.get(id).is_some(), "invalid TJS object handle");
        Ok(id)
    }

    pub fn register_namespace(&mut self, name: &str) -> Result<Value> {
        if let Some(value) = self.globals.get(name) {
            return Ok(value.clone());
        }
        let value = self.allocate(ObjectKind::Namespace)?;
        self.globals.insert(name.into(), value.clone());
        Ok(value)
    }

    pub fn new_array(&mut self, items: Vec<Value>) -> Result<Value> {
        let class = self
            .globals
            .get("Array")
            .cloned()
            .context("Array class is missing")?;
        let class_id = self.object_id(&class)?;
        let template = self.array_template_for_class(class_id);
        self.allocate(ObjectKind::Array {
            items,
            template: Some(template),
        })
    }

    /// Read native elements without invoking replaceable script properties.
    pub fn array_items(&self, array: &Value) -> Result<&[Value]> {
        let id = self.object_id(array)?;
        let ObjectKind::Array { items, .. } = &self.objects[id].kind else {
            bail!("Array native instance required");
        };
        Ok(items)
    }

    /// Clear native elements without invoking replaceable script properties.
    pub fn clear_array(&mut self, array: &Value) -> Result<()> {
        let id = self.object_id(array)?;
        let ObjectKind::Array { items, .. } = &mut self.objects[id].kind else {
            bail!("Array native instance required");
        };
        items.clear();
        Ok(())
    }

    /// TVPCreateArrayObject uses the engine's private builtin class, not the
    /// script-visible Array class that plugins can extend.
    pub fn new_native_array(&mut self, items: Vec<Value>) -> Result<Value> {
        let template = self.array_template_for_class(self.native_array_class);
        self.allocate(ObjectKind::Array {
            items,
            template: Some(template),
        })
    }

    pub fn new_dictionary(&mut self) -> Result<Value> {
        self.allocate(ObjectKind::Dictionary)
    }

    pub fn register_native(&mut self, name: &str) -> Result<()> {
        let value = self.allocate(ObjectKind::Native(NativeTarget::from_name(name)))?;
        if let Some((namespace, member)) = name.split_once('.') {
            ensure!(
                !member.contains('.'),
                "native registration supports one namespace component"
            );
            let receiver = self.register_namespace(namespace)?;
            self.set_member(&receiver, &Value::string(member), value)?;
        } else {
            self.globals.insert(name.into(), value);
        }
        Ok(())
    }

    /// Native classes participate in ordinary TJS inheritance and property dispatch.
    /// The host receives `NAME.@initialize` before the derived class's field initializers.
    pub fn register_native_class(&mut self, name: &str) -> Result<Value> {
        ensure!(
            !self.globals.contains_key(name),
            "class is already registered: {name}"
        );
        let value = self.new_native_class(name, &format!("{name}.@initialize"))?;
        self.globals.insert(name.into(), value.clone());
        Ok(value)
    }

    /// Create a native class without adding a global name, for nested plugin classes.
    pub fn new_native_class(&mut self, name: &str, initializer: &str) -> Result<Value> {
        ensure!(
            initializer.ends_with(".@initialize"),
            "invalid native initializer name"
        );
        let value = self.define_class(Arc::new(crate::Class {
            name: name.into(),
            bases: vec![],
            methods: vec![],
            properties: vec![],
            initializer: None,
        }))?;
        let id = self.object_id(&value)?;
        if let ObjectKind::Class {
            native_initializer, ..
        } = &mut self.objects[id].kind
        {
            *native_initializer = Some(Arc::from(initializer));
        }
        Ok(value)
    }

    /// Install a class member that is not copied into constructed instances.
    pub fn register_native_static_value(
        &mut self,
        receiver: &Value,
        member: &str,
        value: Value,
    ) -> Result<()> {
        let id = self.object_id(receiver)?;
        self.set_member_key(
            id,
            TjsString::from_str_value(member),
            value,
            crate::scripts_ex::STATIC,
        )
    }

    /// Attach an explicitly named host operation to an object or nested class.
    pub fn register_native_method(
        &mut self,
        receiver: &Value,
        member: &str,
        operation: &str,
    ) -> Result<()> {
        let value = self.allocate(ObjectKind::Native(NativeTarget::from_name(operation)))?;
        let id = self.object_id(receiver)?;
        self.set_member_key(id, TjsString::from_str_value(member), value, 0)
    }

    /// Install an accessor descriptor. Host operation names are explicit to avoid
    /// confusing a method and a property with the same script-visible name.
    pub fn register_native_property(
        &mut self,
        receiver: &Value,
        name: &str,
        getter: Option<&str>,
        setter: Option<&str>,
    ) -> Result<()> {
        let mut accessor = |name: Option<&str>| -> Result<Option<Value>> {
            name.map(|name| self.allocate(ObjectKind::Native(NativeTarget::from_name(name))))
                .transpose()
        };
        let getter = accessor(getter)?;
        let setter = accessor(setter)?;
        let property = self.allocate(ObjectKind::Property { getter, setter })?;
        let id = self.object_id(receiver)?;
        self.set_member_key(id, TjsString::from_str_value(name), property, 0)
    }

    /// Register a class method that is not copied into instances.
    pub fn register_native_static_method(
        &mut self,
        receiver: &Value,
        name: &str,
        operation: &str,
    ) -> Result<()> {
        let value = self.allocate(ObjectKind::Native(NativeTarget::from_name(operation)))?;
        let id = self.object_id(receiver)?;
        self.set_member_key(
            id,
            TjsString::from_str_value(name),
            value,
            crate::scripts_ex::STATIC,
        )
    }

    /// Register a class property that is not copied into instances.
    pub fn register_native_static_property(
        &mut self,
        receiver: &Value,
        name: &str,
        getter: Option<&str>,
        setter: Option<&str>,
    ) -> Result<()> {
        let mut accessor = |name: Option<&str>| -> Result<Option<Value>> {
            name.map(|name| self.allocate(ObjectKind::Native(NativeTarget::from_name(name))))
                .transpose()
        };
        let getter = accessor(getter)?;
        let setter = accessor(setter)?;
        let property = self.allocate(ObjectKind::Property { getter, setter })?;
        let id = self.object_id(receiver)?;
        self.set_member_key(
            id,
            TjsString::from_str_value(name),
            property,
            crate::scripts_ex::STATIC,
        )
    }

    /// Compile `source` with a small bounded cache when it contains no `@`
    /// preprocessor directives (so preprocessor mutations can never be skipped).
    pub fn compile_cached(
        &mut self,
        storage: &str,
        source: &str,
        expression: bool,
    ) -> Result<Arc<Program>> {
        if !source.contains('@') && source.len() <= 4096 {
            let key = EvalCacheKey {
                storage: storage.to_owned(),
                source: source.to_owned(),
                expression,
                pp_version: self.preprocessor.version(),
            };
            if let Some(cached) = self.eval_cache.get(&key) {
                return Ok(Arc::clone(cached));
            }
            let compiled = Arc::new(crate::compile_with_preprocessor(
                storage,
                source,
                expression,
                &mut self.preprocessor,
            )?);
            if self.eval_cache.len() >= EVAL_CACHE_LIMIT {
                self.eval_cache.clear();
            }
            self.eval_cache.insert(key, Arc::clone(&compiled));
            Ok(compiled)
        } else {
            Ok(Arc::new(crate::compile_with_preprocessor(
                storage,
                source,
                expression,
                &mut self.preprocessor,
            )?))
        }
    }

    /// Execute a top-level script in the supplied object context (Scripts.exec).
    pub fn execute_in_context(
        &mut self,
        program: &Program,
        context: &Value,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        let mut frame = Frame::global();
        frame.context = self.object_id(context)?;
        self.run(program, host, budget, frame)
    }

    /// Invoke a script callback from a native service using the same budget.
    pub fn call_event_handler(
        &mut self,
        function: &Value,
        context: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<bool> {
        // Native event delivery ignores invalid/non-callable dispatches, but
        // propagates exceptions from valid handlers. Return values are unused.
        let Ok(id) = self.object_id(function) else {
            return Ok(false);
        };
        if !matches!(
            self.objects[id].kind,
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Method { .. }
        ) {
            return Ok(false);
        }
        self.invoke_result(function, context, args, host, budget, false)?;
        Ok(true)
    }

    /// Invoke a script callback and return its result using the same budget.
    pub fn call_function(
        &mut self,
        function: &Value,
        context: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        self.invoke(function, context, args, host, budget)
    }

    pub fn execute(
        &mut self,
        program: &Program,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        self.run(program, host, budget, Frame::global())
    }

    pub(crate) fn run(
        &mut self,
        program: &Program,
        host: &mut impl Host,
        budget: &mut u64,
        frame: Frame,
    ) -> Result<Value> {
        if !program.validated {
            program
                .validate()
                .map_err(|e| unsupported(format!("invalid TJS program: {e}")))?;
        }
        if self.depth >= 128 {
            return Err(unsupported("TJS call stack depth exceeded"));
        }
        self.depth += 1;
        self.stack_locations.push(StackFrameLoc {
            storage: program.storage.clone(),
            line: 1,
        });
        let base = self.stack.len();
        self.stack.resize(base + program.registers, Value::Void);
        for (i, arg) in frame.arguments.iter().take(program.param_count).enumerate() {
            self.stack[base + i] = arg.clone();
        }
        let result = self.run_inner(program, host, budget, frame, base);
        self.stack.truncate(base);
        self.stack_locations.pop();
        self.depth -= 1;
        result
    }

    /// Current script frames, innermost first. Zero selects all frames.
    pub fn stack_trace(&self, limit: usize) -> String {
        let count = if limit == 0 {
            self.stack_locations.len()
        } else {
            limit
        };
        self.stack_locations
            .iter()
            .rev()
            .take(count)
            .map(|at| format!("{}({})", at.storage.as_str(), at.line))
            .collect::<Vec<_>>()
            .join(" <-- ")
    }

    fn load_name(
        &mut self,
        frame: &Frame,
        name: &NameKey,
        optional: bool,
        raw: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        if frame.context != 0 {
            self.object_id(&Value::object(frame.context))?;
            // Dictionary PropGet succeeds with void for absent keys, so a
            // dictionary-bound function also shadows global names with void.
            let in_context = self.objects[frame.context]
                .members_ref()
                .is_some_and(|table| table.contains_key(&name.utf16))
                || matches!(self.objects[frame.context].kind, ObjectKind::Dictionary)
                || match &self.objects[frame.context].kind {
                    ObjectKind::Array {
                        template: Some(template),
                        ..
                    } => template.contains_key(&name.utf16),
                    _ => false,
                };
            if in_context {
                return self.get_property(
                    &Value::object(frame.context),
                    &Value::String(name.utf16.clone()),
                    optional,
                    raw,
                    host,
                    budget,
                );
            }
            if self.objects[frame.context].call_missing {
                let (value, found) = self.get_property_presence(
                    &Value::object(frame.context),
                    &Value::String(name.utf16.clone()),
                    true,
                    raw,
                    host,
                    budget,
                )?;
                if found {
                    return Ok(value);
                }
            }
        }
        if let Some(value) = self.globals.get(name.utf8.as_str()).cloned() {
            if !raw
                && let Value::Object(object) = &value
                && let Some(id) = object.object()
                && self.objects.get(id).is_some_and(|o| {
                    matches!(
                        o.kind,
                        ObjectKind::Property { .. } | ObjectKind::VariantProperty(_)
                    )
                })
            {
                let mut bound = value;
                if let Value::Object(reference) = &mut bound
                    && reference.context().is_none()
                {
                    reference.set_context(Some(0));
                }
                return self.read_property(&bound, &Value::object(0), host, budget);
            }
            return Ok(value);
        }
        if self.objects[0].call_missing {
            return self.get_property(
                &Value::object(0),
                &Value::String(name.utf16.clone()),
                optional,
                raw,
                host,
                budget,
            );
        }
        if optional {
            Ok(Value::Void)
        } else {
            bail!("member not found: {}", name.utf8.as_str())
        }
    }

    fn take_arg_vec(&mut self) -> Vec<Value> {
        self.arg_pool.pop().unwrap_or_default()
    }

    fn recycle_arg_vec(&mut self, mut buf: Vec<Value>) {
        if self.arg_pool.len() < 32 {
            buf.clear();
            self.arg_pool.push(buf);
        }
    }

    fn expand_args_into(
        &self,
        args: &[Argument],
        base: usize,
        forwarded: &[Value],
        out: &mut Vec<Value>,
    ) -> Result<()> {
        let registers = &self.stack[base..];
        for arg in args {
            let expanded: &[Value] = match arg {
                Argument::Value(r) => std::slice::from_ref(&registers[*r]),
                Argument::Forward => forwarded,
                Argument::ForwardFrom(start) => forwarded.get(*start..).unwrap_or_default(),
                Argument::Spread(r) => {
                    let id = self.object_id(&registers[*r])?;
                    let ObjectKind::Array { items, .. } = &self.objects[id].kind else {
                        bail!("argument expansion requires Array");
                    };
                    items
                }
            };
            if out.len() + expanded.len() > 1024 {
                return Err(unsupported("too many expanded TJS arguments"));
            }
            out.extend_from_slice(expanded);
        }
        Ok(())
    }

    fn run_inner(
        &mut self,
        program: &Program,
        host: &mut impl Host,
        budget: &mut u64,
        mut frame: Frame,
        base: usize,
    ) -> Result<Value> {
        let code = &program.code;
        let locations = &program.locations;
        let frame_loc_idx = self.stack_locations.len() - 1;
        let mut ip = 0usize;
        while ip < code.len() {
            let loc = locations[ip];
            if *budget == 0 {
                return Err(unsupported(format!(
                    "{}:{}:{}: execution budget exhausted after {} instructions",
                    program.storage.as_str(),
                    loc.line,
                    loc.column,
                    self.executed
                )));
            }
            *budget -= 1;
            self.executed += 1;
            if host.trace_enabled() {
                let instruction = Instruction {
                    location: SourceLocation {
                        storage: program.storage.as_str().to_owned(),
                        line: loc.line as usize,
                        column: loc.column as usize,
                    },
                    op: code[ip].clone(),
                };
                host.trace(&instruction)
                    .map_err(|e| unsupported(format!("trace failed: {e:#}")))?;
            }
            let executing = ip;
            ip += 1;
            let op = &code[executing];

            // Fast inline handling for pure register/control-flow ops that cannot call out.
            let step_result: Result<Option<Value>> = match op {
                Op::Move { out, input } => {
                    let v = self.stack[base + *input].clone();
                    self.stack[base + *out] = v;
                    Ok(None)
                }
                Op::Constant { out, value } => {
                    self.stack[base + *out] = value.clone();
                    Ok(None)
                }
                Op::LoadGlobal { out } => {
                    self.stack[base + *out] = Value::object(0);
                    Ok(None)
                }
                Op::LoadThis { out } => {
                    self.stack[base + *out] = Value::bound_object(frame.context);
                    Ok(None)
                }
                Op::Jump { target } => {
                    ip = *target;
                    Ok(None)
                }
                Op::JumpUnless { input, target } => match self.stack[base + *input].truth() {
                    Ok(true) => Ok(None),
                    Ok(false) => {
                        ip = *target;
                        Ok(None)
                    }
                    Err(e) => Err(e),
                },
                Op::JumpIf { input, target } => match self.stack[base + *input].truth() {
                    Ok(true) => {
                        ip = *target;
                        Ok(None)
                    }
                    Ok(false) => Ok(None),
                    Err(e) => Err(e),
                },
                Op::ToBool { out, input } => match self.stack[base + *input].truth() {
                    Ok(b) => {
                        self.stack[base + *out] = Value::Integer(i64::from(b));
                        Ok(None)
                    }
                    Err(e) => Err(e),
                },
                Op::Binary {
                    out,
                    op: bin_op,
                    left,
                    right,
                } if !matches!(bin_op, BinaryOp::InContextOf | BinaryOp::InstanceOf) => {
                    match self.stack[base + *left].binary_op(*bin_op, &self.stack[base + *right]) {
                        Ok(v) => {
                            self.stack[base + *out] = v;
                            Ok(None)
                        }
                        Err(e) => Err(e),
                    }
                }
                Op::Unary {
                    out,
                    op: un_op,
                    input,
                } if !matches!(un_op, UnaryOp::IsValid | UnaryOp::Invalidate) => {
                    match self.stack[base + *input].unary_op(*un_op) {
                        Ok(v) => {
                            self.stack[base + *out] = v;
                            Ok(None)
                        }
                        Err(e) => Err(e),
                    }
                }
                Op::Return { input } => Ok(Some(self.stack[base + *input].clone())),
                Op::Try { target, exception } => {
                    frame.handlers.push(Handler {
                        target: *target,
                        exception: *exception,
                        withs: frame.withs.len(),
                    });
                    Ok(None)
                }
                Op::EndTry => frame
                    .handlers
                    .pop()
                    .context("TJS handler stack underflow")
                    .map(|_| None),
                Op::Unwind { handlers, withs } => {
                    if *handlers <= frame.handlers.len() && *withs <= frame.withs.len() {
                        frame.handlers.truncate(*handlers);
                        frame.withs.truncate(*withs);
                        Ok(None)
                    } else {
                        Err(anyhow::anyhow!("invalid TJS unwind depth"))
                    }
                }
                Op::LeaveWith => frame
                    .withs
                    .pop()
                    .context("TJS with stack underflow")
                    .map(|_| None),
                Op::With { out } => match frame.withs.last() {
                    Some(v) => {
                        self.stack[base + *out] = v.clone();
                        Ok(None)
                    }
                    None => Err(anyhow::anyhow!("dot member outside with")),
                },
                _ => {
                    self.stack_locations[frame_loc_idx].line = loc.line;
                    self.exec_complex_op(op, &mut frame, base, host, budget)
                }
            };

            match step_result {
                Ok(Some(value)) => return Ok(value),
                Ok(None) => (),
                Err(error) => {
                    let error = error.context(format!(
                        "{}:{}:{} at VM instruction {executing}",
                        program.storage.as_str(),
                        loc.line,
                        loc.column
                    ));
                    if error.downcast_ref::<VmAbort>().is_some()
                        || error.downcast_ref::<crate::VmExit>().is_some()
                    {
                        return Err(error);
                    }
                    if let Some(handler) = frame.handlers.pop() {
                        self.stack[base + handler.exception] =
                            if let Some(thrown) = error.downcast_ref::<Thrown>() {
                                thrown.value.clone()
                            } else {
                                let exception =
                                    self.exception_object(&error.root_cause().to_string())?;
                                self.set_member(
                                    &exception,
                                    &Value::string("trace"),
                                    Value::string(&format!("{error:#}")),
                                )?;
                                exception
                            };
                        frame.withs.truncate(handler.withs);
                        ip = handler.target;
                    } else {
                        return Err(error);
                    }
                }
            }
        }
        Ok(Value::Void)
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_complex_op(
        &mut self,
        op: &Op,
        frame: &mut Frame,
        base: usize,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Option<Value>> {
        match op {
            Op::DeleteLocalError => {
                return Err(unsupported(
                    "deleting a lexical local requires compile-time binding removal",
                ));
            }
            Op::DeleteName { out, name } => {
                let key = Value::String(name.utf16.clone());
                let context = if self.has_member(&Value::object(frame.context), &key)? {
                    frame.context
                } else {
                    0
                };
                self.stack[base + *out] = self.delete_member(&Value::object(context), &key)?;
            }
            Op::DeleteMember { out, object, key } => {
                let obj = self.stack[base + *object].clone();
                let k = self.stack[base + *key].clone();
                self.stack[base + *out] = self.delete_member(&obj, &k)?;
            }
            Op::ParameterRest { out, index } => {
                let slice = frame.arguments.get(*index..).unwrap_or_default().to_vec();
                self.stack[base + *out] = self.new_array(slice)?;
            }
            Op::LoadSuper { out } => {
                let owner = frame.owner.context("super outside class method")?;
                let base_expr = match &self.objects[owner].kind {
                    ObjectKind::Class { definition, .. } => definition
                        .bases
                        .first()
                        .context("class has no super expression")?
                        .clone(),
                    _ => bail!("invalid super owner"),
                };
                let base_val = self.run(&base_expr, host, budget, Frame::global())?;
                let base_id = self.object_id(&base_val)?;
                self.stack[base + *out] = self.allocate(ObjectKind::Super {
                    bases: vec![base_id],
                    context: frame.context,
                })?;
            }
            Op::Load {
                out,
                name,
                optional,
                raw,
            } => {
                self.stack[base + *out] =
                    self.load_name(frame, name, *optional, *raw, host, budget)?;
            }
            Op::Declare { name, input } => {
                let value = self.stack[base + *input].clone();
                self.set_member_key(frame.context, name.utf16.clone(), value, 0)?;
            }
            Op::Store { name, input, raw } => {
                let value = self.stack[base + *input].clone();
                self.object_id(&Value::object(frame.context))?;
                let receiver = Value::object(frame.context);
                let key = Value::String(name.utf16.clone());
                if frame.context != 0
                    && self.objects[frame.context].call_missing
                    && self.missing_candidate(&receiver, &key, host, budget)?
                    && self
                        .call_missing(&receiver, &key, Some(value.clone()), host, budget)?
                        .is_some()
                {
                    return Ok(None);
                }
                let in_context = frame.context != 0
                    && (self.objects[frame.context]
                        .members_ref()
                        .is_some_and(|table| table.contains_key(&name.utf16))
                        || match &self.objects[frame.context].kind {
                            ObjectKind::Array {
                                template: Some(template),
                                ..
                            } => template.contains_key(&name.utf16),
                            _ => false,
                        });
                let context = if in_context { frame.context } else { 0 };
                self.set_property(&Value::object(context), &key, value, *raw, host, budget)?;
            }
            Op::Unary {
                out,
                op: UnaryOp::IsValid,
                input,
            } => {
                let v = self.stack[base + *input].clone();
                self.stack[base + *out] = self.is_valid(&v)?;
            }
            Op::Unary {
                out,
                op: UnaryOp::Invalidate,
                input,
            } => {
                let v = self.stack[base + *input].clone();
                self.stack[base + *out] = self.invalidate(&v, host, budget)?;
            }
            Op::Binary {
                out,
                op: BinaryOp::InContextOf,
                left,
                right,
            } => {
                let Value::Object(mut object) = self.stack[base + *left] else {
                    bail!("incontextof requires an object");
                };
                let right_val = self.stack[base + *right].clone();
                let Value::Object(context) = right_val else {
                    bail!("incontextof context must be an object");
                };
                if context.object().is_some() {
                    self.object_handle(&right_val)?;
                }
                object.set_context(context.object());
                self.stack[base + *out] = Value::Object(object);
            }
            Op::Binary {
                out,
                op: BinaryOp::InstanceOf,
                left,
                right,
            } => {
                let lhs = self.stack[base + *left].clone();
                let rhs = self.stack[base + *right].text();
                self.stack[base + *out] = self.instance_of(&lhs, &rhs)?;
            }
            Op::Get {
                out,
                object,
                key,
                optional,
                raw,
            } => {
                let receiver = Self::property_receiver(&self.stack[base + *object], frame.context);
                let k = self.stack[base + *key].clone();
                self.stack[base + *out] =
                    self.get_property(&receiver, &k, *optional, *raw, host, budget)?;
            }
            Op::GetConst {
                out,
                object,
                key,
                optional,
                raw,
            } => {
                let receiver = Self::property_receiver(&self.stack[base + *object], frame.context);
                let k = Value::String(key.clone());
                self.stack[base + *out] =
                    self.get_property(&receiver, &k, *optional, *raw, host, budget)?;
            }
            Op::TypeOfMember { out, object, key } => {
                let receiver = Self::property_receiver(&self.stack[base + *object], frame.context);
                let k = self.stack[base + *key].clone();
                let (value, found) =
                    self.get_property_presence(&receiver, &k, true, false, host, budget)?;
                self.stack[base + *out] = if !found {
                    Value::string("undefined")
                } else {
                    Value::string(value.type_name())
                };
            }
            Op::Set {
                object,
                key,
                input,
                raw,
            } => {
                let receiver = Self::property_receiver(&self.stack[base + *object], frame.context);
                let k = self.stack[base + *key].clone();
                let val = self.stack[base + *input].clone();
                self.set_property(&receiver, &k, val, *raw, host, budget)?;
            }
            Op::SetConst {
                object,
                key,
                input,
                raw,
            } => {
                let receiver = Self::property_receiver(&self.stack[base + *object], frame.context);
                let k = Value::String(key.clone());
                let val = self.stack[base + *input].clone();
                self.set_property(&receiver, &k, val, *raw, host, budget)?;
            }
            Op::ConstantObject {
                out,
                identity,
                literal,
            } => {
                let value = if let Some(value) = self.literal_objects.get(identity) {
                    value.clone()
                } else {
                    let value = self.materialize_literal(literal, budget)?;
                    self.literal_objects.insert(*identity, value.clone());
                    value
                };
                self.stack[base + *out] = value;
            }
            Op::Array { out, items } => {
                let elems: Vec<Value> = items
                    .iter()
                    .map(|i| self.stack[base + *i].clone())
                    .collect();
                self.stack[base + *out] = self.new_array(elems)?;
            }
            Op::Dictionary { out, items } => {
                let value = self.allocate(ObjectKind::Dictionary)?;
                let dict_id = self.object_id(&value)?;
                for &(key, input) in items {
                    let key_str = self.stack[base + key].to_tjs_string()?;
                    let val = self.stack[base + input].clone();
                    self.set_member_key(dict_id, key_str, val, 0)?;
                }
                self.stack[base + *out] = value;
            }
            Op::Function { out, function } => {
                self.stack[base + *out] = self.allocate(ObjectKind::Function(function.arc()))?;
            }
            Op::Call {
                out,
                callee,
                context,
                args,
                result_needed,
            } => {
                let callee_val = self.stack[base + *callee].clone();
                let static_call = self
                    .object_id(&callee_val)
                    .ok()
                    .is_some_and(|id| self.objects[id].native_static);
                let ctx_val = context
                    .as_ref()
                    .filter(|_| !static_call)
                    .and_then(|r| match &self.stack[base + *r] {
                        Value::Object(reference) => reference.context().map(Value::object),
                        value => Some(value.clone()),
                    })
                    .unwrap_or_else(|| Value::object(frame.context));
                let mut expanded = self.take_arg_vec();
                let expand_res = self.expand_args_into(args, base, &frame.arguments, &mut expanded);
                let call_res = match expand_res {
                    Ok(()) => self.invoke_result(
                        &callee_val,
                        &ctx_val,
                        &expanded,
                        host,
                        budget,
                        *result_needed,
                    ),
                    Err(e) => Err(e),
                };
                self.recycle_arg_vec(expanded);
                self.stack[base + *out] = call_res?;
            }
            Op::CallMethod {
                out,
                object,
                method,
                args,
                result_needed,
            } => {
                let obj_val = self.stack[base + *object].clone();
                let mut expanded = self.take_arg_vec();
                let expand_res = self.expand_args_into(args, base, &frame.arguments, &mut expanded);
                let call_res = match expand_res {
                    Ok(()) => self.call_method_direct(
                        &obj_val,
                        method,
                        frame.context,
                        &expanded,
                        host,
                        budget,
                        *result_needed,
                    ),
                    Err(e) => Err(e),
                };
                self.recycle_arg_vec(expanded);
                self.stack[base + *out] = call_res?;
            }
            Op::Construct { out, callee, args } => {
                let callee_val = self.stack[base + *callee].clone();
                let mut expanded = self.take_arg_vec();
                let expand_res = self.expand_args_into(args, base, &frame.arguments, &mut expanded);
                let call_res = match expand_res {
                    Ok(()) => self.construct(&callee_val, &expanded, host, budget),
                    Err(e) => Err(e),
                };
                self.recycle_arg_vec(expanded);
                self.stack[base + *out] = call_res?;
            }
            Op::Class { out, definition } => {
                self.stack[base + *out] = self.define_class(definition.arc())?;
            }
            Op::Property { out, definition } => {
                self.stack[base + *out] = self.define_property(definition, None)?;
            }
            Op::ReadProperty { out, input } => {
                let v = self.stack[base + *input].clone();
                self.stack[base + *out] =
                    self.read_property(&v, &Value::object(frame.context), host, budget)?;
            }
            Op::WriteProperty { property, input } => {
                let prop = self.stack[base + *property].clone();
                let val = self.stack[base + *input].clone();
                self.write_property(&prop, &Value::object(frame.context), val, host, budget)?;
            }
            Op::Eval {
                out,
                input,
                result_needed,
            } => {
                let source = self.stack[base + *input].text();
                let p = self.compile_cached("<eval operator>", &source, *result_needed)?;
                // TJS eval sees the current object context, not local lexical variables.
                let mut eval = Frame::global();
                eval.context = frame.context;
                self.stack[base + *out] = self.run(&p, host, budget, eval)?;
            }
            Op::EnterWith { input } => {
                let v = self.stack[base + *input].clone();
                self.object_id(&v)?;
                frame.withs.push(v);
            }
            Op::Throw { input } => {
                let value = self.stack[base + *input].clone();
                let message = self
                    .get_member(&value, &Value::string("message"), true)
                    .ok()
                    .filter(|v| {
                        matches!(v, Value::String(_) | Value::Integer(_) | Value::Real(_))
                    })
                    .unwrap_or_else(|| value.clone())
                    .text();
                return Err(anyhow::Error::new(Thrown {
                    value,
                    message: format!("TJS throw: {message}"),
                }));
            }
            _ => unreachable!("handled in fast path"),
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn call_method_direct(
        &mut self,
        obj_val: &Value,
        method: &NameKey,
        frame_context: usize,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
        result_needed: bool,
    ) -> Result<Value> {
        // Fast path: String built-in methods avoid allocating ObjectKind::Method.
        if let Value::String(s) = obj_val {
            if let Some(m) = StringMethod::parse(method.utf8.as_str()) {
                return self.string_method(s, m, args, host, budget, result_needed);
            }
            bail!("string member not found: {}", method.utf8.as_str());
        }
        // Fast path: RegExp built-in methods (when not shadowed by own members) avoid Method alloc.
        if let Value::Object(reference) = obj_val
            && let Some(id) = reference.object()
            && let Some(obj) = self.objects.get(id)
            && obj.valid
            && !obj.call_missing
            && matches!(obj.kind, ObjectKind::RegExp { .. })
            && !obj
                .members_ref()
                .is_some_and(|table| table.contains_key(&method.utf16))
            && let Some(m) = RegExpMethod::parse(method.utf8.as_str())
        {
            return self.regexp_method(obj_val, m, args, host, budget);
        }
        let receiver = Self::property_receiver(obj_val, frame_context);
        let callee_val = self.get_property(
            &receiver,
            &Value::String(method.utf16.clone()),
            false,
            false,
            host,
            budget,
        )?;
        let static_call = self
            .object_id(&callee_val)
            .ok()
            .is_some_and(|id| self.objects[id].native_static);
        let ctx_val = if static_call {
            Value::object(frame_context)
        } else {
            match obj_val {
                Value::Object(reference) => reference
                    .context()
                    .map(Value::object)
                    .unwrap_or_else(|| Value::object(frame_context)),
                value => value.clone(),
            }
        };
        self.invoke_result(&callee_val, &ctx_val, args, host, budget, result_needed)
    }

    pub(crate) fn invoke(
        &mut self,
        callee: &Value,
        context: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        self.invoke_result(callee, context, args, host, budget, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_result(
        &mut self,
        callee: &Value,
        context: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
        result_needed: bool,
    ) -> Result<Value> {
        let id = self.object_id(callee)?;
        let Value::Object(reference) = callee else {
            unreachable!()
        };
        enum CallTarget {
            Builtin(BuiltinFn),
            Host(Arc<str>),
            Function(Arc<Function>, Option<usize>),
            Method(Value, crate::object::BoundMethod),
        }
        let target = match &self.objects[id].kind {
            ObjectKind::Native(NativeTarget::Builtin(builtin)) => CallTarget::Builtin(*builtin),
            ObjectKind::Native(NativeTarget::Host(name)) => CallTarget::Host(Arc::clone(name)),
            ObjectKind::Function(function) => {
                CallTarget::Function(Arc::clone(function), self.objects[id].owner)
            }
            ObjectKind::Method { receiver, method } => {
                CallTarget::Method(receiver.clone(), *method)
            }
            _ => bail!("TJS object is not callable"),
        };
        match target {
            CallTarget::Builtin(builtin) => {
                let bound_ctx = || {
                    reference
                        .context()
                        .map(Value::object)
                        .unwrap_or_else(|| context.clone())
                };
                match builtin {
                    BuiltinFn::ArraySort => {
                        let ctx = bound_ctx();
                        self.array_sort(&ctx, args, host, budget)
                    }
                    BuiltinFn::ArrayAssignStruct => {
                        let ctx = bound_ctx();
                        self.assign_structure(&ctx, args, true, budget)
                    }
                    BuiltinFn::DictAssignStruct => {
                        let ctx = bound_ctx();
                        self.assign_structure(&ctx, args, false, budget)
                    }
                    BuiltinFn::ArrayAssign => {
                        let ctx = bound_ctx();
                        self.array_assign(&ctx, args, budget)
                    }
                    BuiltinFn::ArraySplit => {
                        let ctx = bound_ctx();
                        self.array_split(&ctx, args, host, budget)
                    }
                    BuiltinFn::ArrayMethod(method) => {
                        let ctx = bound_ctx();
                        self.array_method(&ctx, method, args, budget)
                    }
                    BuiltinFn::DictAssign => {
                        let ctx = bound_ctx();
                        self.dictionary_assign(&ctx, args, false, budget)
                    }
                    BuiltinFn::DictClear => {
                        let ctx = bound_ctx();
                        self.dictionary_assign(&ctx, args, true, budget)
                    }
                    BuiltinFn::RegExpCtor => self.regexp_new(args),
                    BuiltinFn::DictCtor => self.allocate(ObjectKind::Dictionary),
                    BuiltinFn::ArrayCtor => self.new_array(Vec::new()),
                    BuiltinFn::ExceptionConstruct => {
                        let ctx = bound_ctx();
                        self.set_member(
                            &ctx,
                            &Value::string("message"),
                            args.first()
                                .filter(|v| !matches!(v, Value::Void))
                                .cloned()
                                .unwrap_or_else(|| Value::String(TjsString::empty())),
                        )?;
                        self.set_member(
                            &ctx,
                            &Value::string("trace"),
                            args.get(1)
                                .filter(|v| !matches!(v, Value::Void))
                                .cloned()
                                .unwrap_or_else(|| Value::String(TjsString::empty())),
                        )?;
                        Ok(Value::Void)
                    }
                    BuiltinFn::ExceptionFinalize => Ok(Value::Void),
                    BuiltinFn::Date(name) => {
                        let ctx = bound_ctx();
                        self.date_call(name, &ctx, args, host, result_needed)
                    }
                    BuiltinFn::RandomGenerator(name) => {
                        let ctx = bound_ctx();
                        self.random_generator_call(name, &ctx, args, host, budget)
                    }
                    BuiltinFn::Math(op) => self.math_call(op, args, result_needed),
                    BuiltinFn::ScriptsEx(name) => {
                        let ctx = bound_ctx();
                        self.scripts_ex(name, &ctx, args, host, budget, result_needed)
                    }
                    BuiltinFn::Serialization(name) => {
                        let ctx = bound_ctx();
                        self.serialization_call(name, &ctx, args, host, budget, result_needed)
                    }
                }
            }
            CallTarget::Host(name) => {
                let ctx = reference
                    .context()
                    .map(Value::object)
                    .unwrap_or_else(|| context.clone());
                self.object_id(&ctx)?;
                host.call_with_result(self, &name, &ctx, args, budget, result_needed)
            }
            CallTarget::Function(function, owner) => {
                let mut frame = Frame::global();
                frame.context = match reference.context() {
                    Some(context) => context,
                    None => self.object_handle(context)?,
                };
                frame.owner = owner;
                frame.arguments = args.to_vec();
                ensure!(
                    self.objects.get(frame.context).is_some(),
                    "invalid TJS bound context"
                );
                self.run(&function.program, host, budget, frame)
            }
            CallTarget::Method(receiver, method) => {
                self.bound_method(&receiver, method, args, host, budget, result_needed)
            }
        }
    }

    pub(crate) fn exception_object(&mut self, message: &str) -> Result<Value> {
        let value = self.allocate(ObjectKind::Instance)?;
        let id = self.object_id(&value)?;
        self.objects[id].classes.push("Exception".into());
        self.register_native_method(&value, "Exception", "Exception.construct")?;
        self.register_native_method(&value, "finalize", "Exception.finalize")?;
        self.set_member_key(
            id,
            TjsString::from_str_value("message"),
            Value::string(message),
            0,
        )?;
        self.set_member_key(
            id,
            TjsString::from_str_value("trace"),
            Value::String(TjsString::empty()),
            0,
        )?;
        Ok(value)
    }
}
