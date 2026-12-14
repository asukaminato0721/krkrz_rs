use crate::{
    BinaryOp, Class, Function, Property, UnaryOp, Value, VmAbort,
    dispatch::MemberLookup,
    gc::ObjectArena,
    member_layout::MemberTable,
    object::{
        ArrayMethod, BuiltinFn, ClassInitializer, HostTag, NativeLifecycle, NativeTarget, Object,
        ObjectKind, RegExpMethod, StringMethod, Thrown,
    },
    unsupported,
    value::{HashedKey, TjsString},
};
use anyhow::{Context, Result, bail, ensure};
use krkrz_core::SourceLocation;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

fn serialize_arc<T: Serialize + ?Sized, S: serde::Serializer>(
    value: &Arc<T>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    value.as_ref().serialize(serializer)
}

/// Compact line/column entry stored in `Program::locations` side-table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct LineCol {
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, Serialize)]
pub enum Argument {
    Value(usize),
    Spread(usize),
    Forward,
    ForwardFrom(usize),
}

#[derive(Clone, Debug, Serialize)]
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
        name: HashedKey,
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
        name: HashedKey,
        optional: bool,
        raw: bool,
    },
    Store {
        name: HashedKey,
        input: usize,
        raw: bool,
    },
    Declare {
        name: HashedKey,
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
        key: HashedKey,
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
        key: HashedKey,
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
        #[serde(serialize_with = "serialize_arc")]
        function: Arc<Function>,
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
        method: HashedKey,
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
        #[serde(serialize_with = "serialize_arc")]
        definition: Arc<Class>,
    },
    Property {
        out: usize,
        #[serde(serialize_with = "serialize_arc")]
        definition: Arc<Property>,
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
#[derive(Clone, Debug)]
pub struct Instruction {
    pub location: SourceLocation,
    pub op: Op,
}

/// Compiled TJS bytecode program. Opaque to external callers so invariants
/// (valid register indices, jump targets, and limits) hold by construction.
#[derive(Clone, Debug, Serialize)]
pub struct Program {
    #[serde(serialize_with = "serialize_arc")]
    pub(crate) storage: Arc<str>,
    pub(crate) registers: usize,
    pub(crate) param_count: usize,
    pub(crate) code: Vec<Op>,
    pub(crate) locations: Vec<LineCol>,
}

impl Program {
    pub(crate) fn new(storage: Arc<str>, param_count: usize) -> Self {
        Self {
            storage,
            registers: 0,
            param_count,
            code: Vec::new(),
            locations: Vec::new(),
        }
    }
}

/// Request context for a host native operation invocation.
pub struct HostCall<'a> {
    pub tag: HostTag,
    pub name: &'a str,
    pub context: &'a Value,
    pub args: &'a [Value],
    pub result_needed: bool,
}

pub trait Host {
    /// Strong roots held by the host between script calls.
    fn gc_roots(&self, _out: &mut Vec<Value>) {}
    /// O(1) targeted outgoing references owned by a native dispatch object.
    fn gc_trace(&self, _id: usize, _tag: HostTag, _out: &mut Vec<Value>) {}
    /// Unix wall time for Date. Replay hosts supply an epoch plus session time.
    fn unix_time_ms(&self) -> i64 {
        jiff::Timestamp::now().as_millisecond()
    }
    /// Execute a host native operation (method, property accessor, or lifecycle hook).
    fn call(&mut self, vm: &mut Vm, call: HostCall<'_>, budget: &mut u64) -> Result<Value>;
    /// Fast check so the VM skips constructing `Instruction` when tracing is off.
    fn trace_enabled(&self) -> bool {
        false
    }
    fn trace(&mut self, _instruction: &Instruction) -> Result<()> {
        Ok(())
    }
}

impl Host for () {
    fn call(&mut self, _: &mut Vm, call: HostCall<'_>, _: &mut u64) -> Result<Value> {
        Err(unsupported(format!(
            "unsupported native call: {}",
            call.name
        )))
    }
}

struct StackFrameLoc {
    storage: Arc<str>,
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

/// Zero-allocation UTF-16 ASCII matcher for built-in string/regexp method names.
#[inline]
fn match_ascii_utf16<T>(units: &[u16], parse: fn(&str) -> Option<T>) -> Option<T> {
    if units.len() > 16 {
        return None;
    }
    let mut buf = [0u8; 16];
    let mut ascii = true;
    for (dst, &u) in buf.iter_mut().zip(units.iter()) {
        if u >= 128 {
            ascii = false;
        }
        *dst = u as u8;
    }
    if !ascii {
        return None;
    }
    std::str::from_utf8(&buf[..units.len()])
        .ok()
        .and_then(parse)
}

pub struct Vm {
    pub preprocessor: crate::Preprocessor,
    pub executed: u64,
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
        let mut global_obj = Object::new(ObjectKind::Global);
        global_obj.members = Some(Box::new(MemberTable::with_buckets(128)));
        let mut vm = Self {
            preprocessor: crate::Preprocessor::default(),
            executed: 0,
            objects: ObjectArena::new(global_obj),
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
        for (name, ctor) in [
            ("Array", BuiltinFn::ArrayCtor),
            ("Dictionary", BuiltinFn::DictCtor),
            ("RegExp", BuiltinFn::RegExpCtor),
        ] {
            let val = vm
                .allocate(ObjectKind::Native(NativeTarget::Builtin(ctor)))
                .expect("initial TJS heap");
            vm.set_global(name, val);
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
        let exception_id = vm.object_id(&exception).expect("Exception class id");
        vm.register_builtin(
            exception_id,
            "Exception",
            BuiltinFn::ExceptionConstruct,
            0,
            false,
        )
        .expect("Exception constructor");
        vm.register_builtin(
            exception_id,
            "finalize",
            BuiltinFn::ExceptionFinalize,
            0,
            false,
        )
        .expect("Exception finalizer");
        vm.set_global("Exception", exception);
        vm.register_serialization(false)
            .expect("initial serialization members");

        let array = vm.global("Array").expect("Array class");
        let array_id = vm.object_id(&array).expect("Array class id");
        for (name, builtin) in [
            ("Array", BuiltinFn::ArrayMethod(ArrayMethod::Ctor)),
            ("pack", BuiltinFn::ArrayMethod(ArrayMethod::Pack)),
            ("assign", BuiltinFn::ArrayAssign),
            ("assignStruct", BuiltinFn::ArrayAssignStruct),
            ("split", BuiltinFn::ArraySplit),
            ("sort", BuiltinFn::ArraySort),
            ("add", BuiltinFn::ArrayMethod(ArrayMethod::Add)),
            ("push", BuiltinFn::ArrayMethod(ArrayMethod::Push)),
            ("pop", BuiltinFn::ArrayMethod(ArrayMethod::Pop)),
            ("shift", BuiltinFn::ArrayMethod(ArrayMethod::Shift)),
            ("unshift", BuiltinFn::ArrayMethod(ArrayMethod::Unshift)),
            ("erase", BuiltinFn::ArrayMethod(ArrayMethod::Erase)),
            ("remove", BuiltinFn::ArrayMethod(ArrayMethod::Remove)),
            ("insert", BuiltinFn::ArrayMethod(ArrayMethod::Insert)),
            ("clear", BuiltinFn::ArrayMethod(ArrayMethod::Clear)),
            ("reverse", BuiltinFn::ArrayMethod(ArrayMethod::Reverse)),
            ("join", BuiltinFn::ArrayMethod(ArrayMethod::Join)),
            ("find", BuiltinFn::ArrayMethod(ArrayMethod::Find)),
        ] {
            vm.register_builtin(array_id, name, builtin, 0, false)
                .expect("initial Array member");
        }
        for property in ["count", "length"] {
            vm.register_builtin_property(
                array_id,
                property,
                Some(BuiltinFn::ArrayMethod(ArrayMethod::GetCount)),
                Some(BuiltinFn::ArrayMethod(ArrayMethod::SetCount)),
                0,
            )
            .expect("initial Array property");
        }

        let dictionary = vm.global("Dictionary").expect("Dictionary class");
        let dict_id = vm.object_id(&dictionary).expect("Dictionary class id");
        for (name, builtin) in [
            ("assign", BuiltinFn::DictAssign),
            ("assignStruct", BuiltinFn::DictAssignStruct),
            ("clear", BuiltinFn::DictClear),
        ] {
            vm.register_builtin(dict_id, name, builtin, crate::scripts_ex::STATIC, true)
                .expect("initial Dictionary member");
        }

        let native_array_clone = vm.objects[array_id].clone();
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
    /// Read a global binding directly (without invoking property getters).
    pub fn global(&self, name: &str) -> Option<Value> {
        let key = HashedKey::from_str(name);
        self.objects[0]
            .members_ref()
            .and_then(|table| table.get(&key))
            .map(|entry| entry.value.clone())
    }

    /// Set a global binding directly on the `global` object (`objects[0]`).
    pub fn set_global(&mut self, name: &str, value: Value) {
        self.objects[0]
            .members_mut()
            .insert(HashedKey::from_str(name), value, 0);
    }

    /// Check whether a global binding exists on the `global` object.
    pub fn has_global(&self, name: &str) -> bool {
        let key = HashedKey::from_str(name);
        self.objects[0]
            .members_ref()
            .is_some_and(|table| table.contains_key(&key))
    }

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

    /// Return (and cache) the immutable non-static member snapshot of a class.
    /// Shared across both `Array` and `Instance` objects via COW `Object.template`.
    pub(crate) fn class_template(&mut self, class_id: usize) -> Arc<MemberTable> {
        if let Some(template) = &self.objects[class_id].class_template_cache {
            return Arc::clone(template);
        }
        let snapshot = self.objects[class_id]
            .members_ref()
            .map(|table| table.non_static_snapshot(crate::scripts_ex::STATIC))
            .unwrap_or_default();
        let template = Arc::new(snapshot);
        self.objects[class_id].class_template_cache = Some(Arc::clone(&template));
        template
    }

    pub(crate) fn allocate(&mut self, kind: ObjectKind) -> Result<Value> {
        if self.objects.len() >= 100_000 {
            return Err(unsupported("TJS object allocation limit exceeded"));
        }
        let bound = matches!(
            kind,
            ObjectKind::Array(_)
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

    pub(crate) fn register_builtin(
        &mut self,
        receiver_id: usize,
        name: &str,
        builtin: BuiltinFn,
        flags: u32,
        native_static: bool,
    ) -> Result<()> {
        let value = self.allocate(ObjectKind::Native(NativeTarget::Builtin(builtin)))?;
        if native_static {
            let fn_id = self.object_id(&value)?;
            self.objects[fn_id].native_static = true;
        }
        self.set_member_key(receiver_id, HashedKey::from_str(name), value, flags)
    }

    pub(crate) fn register_builtin_property(
        &mut self,
        receiver_id: usize,
        name: &str,
        getter: Option<BuiltinFn>,
        setter: Option<BuiltinFn>,
        flags: u32,
    ) -> Result<()> {
        let getter = getter
            .map(|b| self.allocate(ObjectKind::Native(NativeTarget::Builtin(b))))
            .transpose()?;
        let setter = setter
            .map(|b| self.allocate(ObjectKind::Native(NativeTarget::Builtin(b))))
            .transpose()?;
        let prop = self.allocate(ObjectKind::Property { getter, setter })?;
        self.set_member_key(receiver_id, HashedKey::from_str(name), prop, flags)
    }

    pub fn register_namespace(&mut self, name: &str) -> Result<Value> {
        if let Some(value) = self.global(name) {
            return Ok(value);
        }
        let value = self.allocate(ObjectKind::Namespace)?;
        self.set_global(name, value.clone());
        Ok(value)
    }

    pub fn new_array(&mut self, items: Vec<Value>) -> Result<Value> {
        let class = self.global("Array").context("Array class is missing")?;
        let class_id = self.object_id(&class)?;
        let template = self.class_template(class_id);
        let value = self.allocate(ObjectKind::Array(items))?;
        let id = self.object_id(&value)?;
        self.objects[id].template = Some(template);
        Ok(value)
    }

    /// Read native elements without invoking replaceable script properties.
    pub fn array_items(&self, array: &Value) -> Result<&[Value]> {
        let id = self.object_id(array)?;
        let ObjectKind::Array(items) = &self.objects[id].kind else {
            bail!("Array native instance required");
        };
        Ok(items)
    }

    /// Clear native elements without invoking replaceable script properties.
    pub fn clear_array(&mut self, array: &Value) -> Result<()> {
        let id = self.object_id(array)?;
        let ObjectKind::Array(items) = &mut self.objects[id].kind else {
            bail!("Array native instance required");
        };
        items.clear();
        Ok(())
    }

    /// TVPCreateArrayObject uses the engine's private builtin class, not the
    /// script-visible Array class that plugins can extend.
    pub fn new_native_array(&mut self, items: Vec<Value>) -> Result<Value> {
        let template = self.class_template(self.native_array_class);
        let value = self.allocate(ObjectKind::Array(items))?;
        let id = self.object_id(&value)?;
        self.objects[id].template = Some(template);
        Ok(value)
    }

    pub fn new_dictionary(&mut self) -> Result<Value> {
        self.allocate(ObjectKind::Dictionary)
    }

    fn allocate_host_fn(&mut self, tag: HostTag, name: &str) -> Result<Value> {
        self.allocate(ObjectKind::Native(NativeTarget::Host {
            tag,
            name: Arc::from(name),
        }))
    }

    /// Bind tagged functions, properties, or values directly onto `global` (`objects[0]`).
    pub fn bind_global(&mut self, tag: HostTag) -> NativeBinding<'_> {
        NativeBinding {
            vm: self,
            receiver: Value::object(0),
            receiver_id: 0,
            tag,
        }
    }

    /// Get or create a global namespace object and return a scoped `NativeBinding`.
    pub fn bind_namespace(&mut self, name: &str, tag: HostTag) -> Result<NativeBinding<'_>> {
        let receiver = self.register_namespace(name)?;
        self.bind_native(&receiver, tag)
    }

    /// Register a global native class tagged with `HostTag` for O(1) dispatch and GC tracing.
    /// Its lifecycle operations are `"@initialize"` and `"@invalidate"`.
    pub fn register_class(&mut self, name: &str, tag: HostTag) -> Result<NativeBinding<'_>> {
        ensure!(
            !self.has_global(name),
            "class is already registered: {name}"
        );
        let binding = self.new_class(name, tag, "@initialize", "@invalidate")?;
        let class = binding.value();
        let receiver_id = binding.receiver_id;
        self.set_global(name, class.clone());
        Ok(NativeBinding {
            vm: self,
            receiver: class,
            receiver_id,
            tag,
        })
    }

    /// Create a non-global native class tagged with `HostTag` and explicit lifecycle ops.
    pub fn new_class(
        &mut self,
        name: &str,
        tag: HostTag,
        init_op: &str,
        finalize_op: &str,
    ) -> Result<NativeBinding<'_>> {
        let value = self.define_class(Arc::new(crate::Class {
            name: name.into(),
            bases: vec![],
            methods: vec![],
            properties: vec![],
            initializer: None,
        }))?;
        let id = self.object_id(&value)?;
        if let ObjectKind::Class { initializer, .. } = &mut self.objects[id].kind {
            *initializer = ClassInitializer::Host(NativeLifecycle {
                tag,
                init: Arc::from(init_op),
                finalize: Arc::from(finalize_op),
            });
        }
        Ok(NativeBinding {
            vm: self,
            receiver: value,
            receiver_id: id,
            tag,
        })
    }

    /// Bind additional tagged methods, properties, or static values to an existing class/namespace.
    pub fn bind_native(&mut self, receiver: &Value, tag: HostTag) -> Result<NativeBinding<'_>> {
        let receiver_id = self.object_id(receiver)?;
        Ok(NativeBinding {
            vm: self,
            receiver: receiver.clone(),
            receiver_id,
            tag,
        })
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
        if self.depth >= 128 {
            return Err(unsupported("TJS call stack depth exceeded"));
        }
        self.depth += 1;
        self.stack_locations.push(StackFrameLoc {
            storage: Arc::clone(&program.storage),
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
            .map(|at| format!("{}({})", at.storage, at.line))
            .collect::<Vec<_>>()
            .join(" <-- ")
    }

    fn load_name(
        &mut self,
        frame: &Frame,
        name: &HashedKey,
        optional: bool,
        raw: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        let key_val = Value::String(name.text.clone());
        if frame.context != 0 {
            let ctx_val = Value::object(frame.context);
            self.object_id(&ctx_val)?;
            // Dictionary PropGet succeeds with void for absent keys, so a
            // dictionary-bound function also shadows global names with void.
            let (value, found) =
                self.get_property_hashed(&ctx_val, &key_val, Some(name), true, raw, host, budget)?;
            if found || matches!(self.objects[frame.context].kind, ObjectKind::Dictionary) {
                return Ok(value);
            }
        }
        Ok(self
            .get_property_hashed(
                &Value::object(0),
                &key_val,
                Some(name),
                optional,
                raw,
                host,
                budget,
            )?
            .0)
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
                    let ObjectKind::Array(items) = &self.objects[id].kind else {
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
                    program.storage, loc.line, loc.column, self.executed
                )));
            }
            *budget -= 1;
            self.executed += 1;
            if host.trace_enabled() {
                let instruction = Instruction {
                    location: SourceLocation {
                        storage: program.storage.to_string(),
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
                        program.storage, loc.line, loc.column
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
                let key = Value::String(name.text.clone());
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
                self.set_member_key(frame.context, name.clone(), value, 0)?;
            }
            Op::Store { name, input, raw } => {
                let value = self.stack[base + *input].clone();
                let ctx_val = Value::object(frame.context);
                self.object_id(&ctx_val)?;
                let key_val = Value::String(name.text.clone());
                let target = if frame.context != 0 {
                    let obj = &self.objects[frame.context];
                    let in_ctx = obj.members_ref().is_some_and(|t| t.contains_key(name))
                        || obj.template.as_ref().is_some_and(|t| t.contains_key(name));
                    if in_ctx {
                        frame.context
                    } else if obj.call_missing {
                        match self.lookup_member(&ctx_val, &key_val, Some(name), host, budget)? {
                            MemberLookup::Found(_) => frame.context,
                            MemberLookup::Missing { .. } => {
                                if self
                                    .call_missing(
                                        &ctx_val,
                                        &key_val,
                                        Some(value.clone()),
                                        host,
                                        budget,
                                    )?
                                    .is_some()
                                {
                                    return Ok(None);
                                }
                                0
                            }
                        }
                    } else {
                        0
                    }
                } else {
                    0
                };
                self.set_property_hashed(
                    &Value::object(target),
                    &key_val,
                    Some(name),
                    value,
                    *raw,
                    0,
                    host,
                    budget,
                )?;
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
                let k = Value::String(key.text.clone());
                self.stack[base + *out] = self
                    .get_property_hashed(&receiver, &k, Some(key), *optional, *raw, host, budget)?
                    .0;
            }
            Op::TypeOfMember { out, object, key } => {
                let receiver = Self::property_receiver(&self.stack[base + *object], frame.context);
                let k = self.stack[base + *key].clone();
                let (value, found) =
                    self.get_property_hashed(&receiver, &k, None, true, false, host, budget)?;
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
                let k = Value::String(key.text.clone());
                let val = self.stack[base + *input].clone();
                self.set_property_hashed(&receiver, &k, Some(key), val, *raw, 0, host, budget)?;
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
                    let key_str =
                        HashedKey::from_tjs_string(self.stack[base + key].to_tjs_string()?);
                    let val = self.stack[base + input].clone();
                    self.set_member_key(dict_id, key_str, val, 0)?;
                }
                self.stack[base + *out] = value;
            }
            Op::Function { out, function } => {
                self.stack[base + *out] =
                    self.allocate(ObjectKind::Function(Arc::clone(function)))?;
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
                self.stack[base + *out] = self.define_class(Arc::clone(definition))?;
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
                    .filter(|v| matches!(v, Value::String(_) | Value::Integer(_) | Value::Real(_)))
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
        method: &HashedKey,
        frame_context: usize,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
        result_needed: bool,
    ) -> Result<Value> {
        // Fast path: String built-in methods avoid allocating ObjectKind::Method.
        if let Value::String(s) = obj_val {
            if let Some(m) = match_ascii_utf16(&method.text, StringMethod::parse) {
                return self.string_method(s, m, args, host, budget, result_needed);
            }
            bail!("string member not found: {}", method.text.to_utf8_lossy());
        }
        // Fast path: RegExp built-in methods (when not shadowed by own members) avoid Method alloc.
        if let Value::Object(reference) = obj_val
            && let Some(id) = reference.object()
            && let Some(obj) = self.objects.get(id)
            && obj.valid
            && !obj.call_missing
            && matches!(obj.kind, ObjectKind::RegExp { .. })
            && !obj.members_ref().is_some_and(|t| t.contains_key(method))
            && let Some(m) = match_ascii_utf16(&method.text, RegExpMethod::parse)
        {
            return self.regexp_method(obj_val, m, args, host, budget);
        }
        let receiver = Self::property_receiver(obj_val, frame_context);
        let callee_val = self
            .get_property_hashed(
                &receiver,
                &Value::String(method.text.clone()),
                Some(method),
                false,
                false,
                host,
                budget,
            )?
            .0;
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
            Host(HostTag, Arc<str>),
            Function(Arc<Function>, Option<usize>),
            Method(Value, crate::object::BoundMethod),
        }
        let target = match &self.objects[id].kind {
            ObjectKind::Native(NativeTarget::Builtin(builtin)) => CallTarget::Builtin(*builtin),
            ObjectKind::Native(NativeTarget::Host { tag, name }) => {
                CallTarget::Host(*tag, Arc::clone(name))
            }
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
                    BuiltinFn::Serialization { array, method } => {
                        let ctx = bound_ctx();
                        self.serialization_call(
                            array,
                            method,
                            &ctx,
                            args,
                            host,
                            budget,
                            result_needed,
                        )
                    }
                }
            }
            CallTarget::Host(tag, name) => {
                let ctx = reference
                    .context()
                    .map(Value::object)
                    .unwrap_or_else(|| context.clone());
                self.object_id(&ctx)?;
                host.call(
                    self,
                    HostCall {
                        tag,
                        name: &name,
                        context: &ctx,
                        args,
                        result_needed,
                    },
                    budget,
                )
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
        self.register_builtin(id, "Exception", BuiltinFn::ExceptionConstruct, 0, false)?;
        self.register_builtin(id, "finalize", BuiltinFn::ExceptionFinalize, 0, false)?;
        self.set_member_key(
            id,
            HashedKey::from_str("message"),
            Value::string(message),
            0,
        )?;
        self.set_member_key(
            id,
            HashedKey::from_str("trace"),
            Value::String(TjsString::empty()),
            0,
        )?;
        Ok(value)
    }
}

/// Scoped declarative builder for registering tagged native methods, properties,
/// and static members on a class or namespace without repeating prefixes.
pub struct NativeBinding<'a> {
    vm: &'a mut Vm,
    receiver: Value,
    receiver_id: usize,
    tag: HostTag,
}

impl NativeBinding<'_> {
    pub fn value(&self) -> Value {
        self.receiver.clone()
    }

    pub fn method(&mut self, member: &str, operation: &str) -> Result<&mut Self> {
        let value = self.vm.allocate_host_fn(self.tag, operation)?;
        self.vm
            .set_member_key(self.receiver_id, HashedKey::from_str(member), value, 0)?;
        Ok(self)
    }

    pub fn methods(&mut self, names: &[&str]) -> Result<&mut Self> {
        for &name in names {
            self.method(name, name)?;
        }
        Ok(self)
    }

    pub fn static_method(&mut self, member: &str, operation: &str) -> Result<&mut Self> {
        let value = self.vm.allocate_host_fn(self.tag, operation)?;
        self.vm.set_member_key(
            self.receiver_id,
            HashedKey::from_str(member),
            value,
            crate::scripts_ex::STATIC,
        )?;
        Ok(self)
    }

    pub fn property(
        &mut self,
        name: &str,
        getter: Option<&str>,
        setter: Option<&str>,
    ) -> Result<&mut Self> {
        self.property_with_flags(name, getter, setter, 0)
    }

    pub fn static_property(
        &mut self,
        name: &str,
        getter: Option<&str>,
        setter: Option<&str>,
    ) -> Result<&mut Self> {
        self.property_with_flags(name, getter, setter, crate::scripts_ex::STATIC)
    }

    fn property_with_flags(
        &mut self,
        name: &str,
        getter: Option<&str>,
        setter: Option<&str>,
        flags: u32,
    ) -> Result<&mut Self> {
        let getter = getter
            .map(|n| self.vm.allocate_host_fn(self.tag, n))
            .transpose()?;
        let setter = setter
            .map(|n| self.vm.allocate_host_fn(self.tag, n))
            .transpose()?;
        let property = self.vm.allocate(ObjectKind::Property { getter, setter })?;
        self.vm
            .set_member_key(self.receiver_id, HashedKey::from_str(name), property, flags)?;
        Ok(self)
    }

    pub fn ro_properties(&mut self, names: &[&str]) -> Result<&mut Self> {
        for &name in names {
            self.property(name, Some(&format!("get:{name}")), None)?;
        }
        Ok(self)
    }

    pub fn rw_properties(&mut self, names: &[&str]) -> Result<&mut Self> {
        for &name in names {
            self.property(
                name,
                Some(&format!("get:{name}")),
                Some(&format!("set:{name}")),
            )?;
        }
        Ok(self)
    }

    pub fn static_rw_properties(&mut self, names: &[&str]) -> Result<&mut Self> {
        for &name in names {
            self.static_property(
                name,
                Some(&format!("get:{name}")),
                Some(&format!("set:{name}")),
            )?;
        }
        Ok(self)
    }

    pub fn static_value(&mut self, member: &str, value: Value) -> Result<&mut Self> {
        self.vm.set_member_key(
            self.receiver_id,
            HashedKey::from_str(member),
            value,
            crate::scripts_ex::STATIC,
        )?;
        Ok(self)
    }
}
