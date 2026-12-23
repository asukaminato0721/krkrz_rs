use crate::{
    Class, Host, Property, Value, Vm,
    dispatch::MemberLookup,
    object::{ClassInitializer, NativeFinalizer, NativeTarget, ObjectKind},
    value::HashedKey,
    vm::Frame,
};
use anyhow::{Context, Result, bail, ensure};
use std::sync::Arc;

impl Vm {
    pub fn instance_of(&self, value: &Value, name: &str) -> Result<Value> {
        let result = if matches!(value, Value::Void) {
            false
        } else if name == "Object" {
            true
        } else {
            match value {
                Value::Integer(_) | Value::Real(_) => name == "Number",
                Value::String(_) => name == "String",
                Value::Octet(_) => name == "Octet",
                Value::Object(r) if r.object().is_some() => {
                    let object = &self.objects[self.object_id(value)?];
                    object.classes.iter().any(|n| n == name)
                        || match &object.kind {
                            ObjectKind::Array(_) => name == "Array",
                            ObjectKind::Dictionary => name == "Dictionary",
                            ObjectKind::ReadOnly(view) => match view.data.as_ref() {
                                crate::ReadOnlyData::Array(_) => name == "Array",
                                crate::ReadOnlyData::Dictionary(_) => name == "Dictionary",
                                _ => false,
                            },
                            ObjectKind::RegExp { .. } => name == "RegExp",
                            ObjectKind::Class { .. } => name == "Class",
                            ObjectKind::Property { .. } => name == "Property",
                            ObjectKind::Function(_)
                            | ObjectKind::Native(_)
                            | ObjectKind::Method { .. } => name == "Function",
                            _ => false,
                        }
                }
                _ => false,
            }
        };
        Ok(Value::Integer(i64::from(result)))
    }

    /// Native Scripts.getClassNames: registered instance names, descendant first.
    pub fn class_names(&mut self, value: &Value) -> Result<Value> {
        let object = &self.objects[self.object_id(value)?];
        let mut names: Vec<Value> = object.classes.iter().map(|n| Value::string(n)).collect();
        if names.is_empty() {
            let native = match &object.kind {
                ObjectKind::Array(_) => Some("Array"),
                ObjectKind::Dictionary => Some("Dictionary"),
                ObjectKind::RegExp { .. } => Some("RegExp"),
                ObjectKind::ReadOnly(view) => match view.data.as_ref() {
                    crate::ReadOnlyData::Array(_) => Some("Array"),
                    crate::ReadOnlyData::Dictionary(_) => Some("Dictionary"),
                    _ => None,
                },
                _ => None,
            };
            if let Some(name) = native {
                names.push(Value::string(name));
            }
        }
        self.new_native_array(names)
    }

    pub(crate) fn define_property(
        &mut self,
        definition: &Property,
        owner: Option<usize>,
    ) -> Result<Value> {
        let mut make = |function: &Option<crate::Function>| -> Result<Option<Value>> {
            if let Some(function) = function {
                let (id, value) = self.allocate_id(ObjectKind::Function(Arc::new(function.clone())))?;
                self.objects[id].owner = owner;
                Ok(Some(value))
            } else {
                Ok(None)
            }
        };
        let getter = make(&definition.getter)?;
        let setter = make(&definition.setter)?;
        self.allocate(ObjectKind::Property { getter, setter })
    }

    pub(crate) fn define_class(&mut self, definition: Arc<Class>) -> Result<Value> {
        let (id, value) = self.allocate_id(ObjectKind::Class {
            definition: Arc::clone(&definition),
            initializer: ClassInitializer::None,
        })?;
        for function in &definition.methods {
            let (mid, method) =
                self.allocate_id(ObjectKind::Function(Arc::new(function.clone())))?;
            self.objects[mid].owner = Some(id);
            self.set_member_key(id, HashedKey::from_str(&function.name), method, 0)?;
        }
        for property in &definition.properties {
            let member = self.define_property(property, Some(id))?;
            self.set_member_key(id, HashedKey::from_str(&property.name), member, 0)?;
        }
        Ok(value)
    }

    pub(crate) fn class_member(&self, class: usize, key: &HashedKey) -> Result<Option<Value>> {
        self.object_id(&Value::object(class))?;
        Ok(self.objects[class]
            .members_ref()
            .and_then(|table| table.get(key))
            .map(|entry| entry.value.clone()))
    }

    fn resolve_class_member(
        &mut self,
        class: usize,
        key: &HashedKey,
        host: &mut impl Host,
        budget: &mut u64,
        depth: usize,
    ) -> Result<Option<Value>> {
        ensure!(depth < 128, "class inheritance depth exceeded");
        if let Some(value) = self.class_member(class, key)? {
            return Ok(Some(value));
        }
        let definition = if let ObjectKind::Class { definition, .. } = &self.objects[class].kind {
            Some(Arc::clone(definition))
        } else {
            None
        };
        if let Some(definition) = definition {
            for expression in definition.bases.iter().rev() {
                let value = self.run(expression, host, budget, Frame::global(), &[])?;
                let base = self.object_id(&value)?;
                if let Some(value) =
                    self.resolve_class_member(base, key, host, budget, depth + 1)?
                {
                    return Ok(Some(value));
                }
            }
        }
        Ok(None)
    }

    /// Unified member lookup primitive: handles all value kinds, COW templates,
    /// and dynamic Class/Super base resolution in one pass.
    pub(crate) fn lookup_member(
        &mut self,
        receiver: &Value,
        key: &Value,
        hashed_hint: Option<&HashedKey>,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<MemberLookup> {
        if let Value::Object(_) = receiver {
            let id = self.object_id(receiver)?;
            match &self.objects[id].kind {
                ObjectKind::Class { .. } => {
                    let owned_key;
                    let hashed = match hashed_hint {
                        Some(h) => h,
                        None => {
                            owned_key = HashedKey::from_tjs_string(key.to_tjs_string()?);
                            &owned_key
                        }
                    };
                    return Ok(
                        match self.resolve_class_member(id, hashed, host, budget, 0)? {
                            Some(v) => MemberLookup::Found(v),
                            None => MemberLookup::Missing {
                                default_void: false,
                            },
                        },
                    );
                }
                ObjectKind::Super { bases, context } => {
                    let owned_key;
                    let hashed = match hashed_hint {
                        Some(h) => h,
                        None => {
                            owned_key = HashedKey::from_tjs_string(key.to_tjs_string()?);
                            &owned_key
                        }
                    };
                    let bases = bases.clone();
                    let context = *context;
                    let mut found = None;
                    for base in bases.iter().rev() {
                        if found.is_none()
                            && let Some(mut value) =
                                self.resolve_class_member(*base, hashed, host, budget, 0)?
                        {
                            self.bind_super_property(&mut value, context);
                            found = Some(value);
                        }
                    }
                    return Ok(match found {
                        Some(v) => MemberLookup::Found(v),
                        None => MemberLookup::Missing {
                            default_void: false,
                        },
                    });
                }
                _ => {}
            }
        }
        self.lookup_member_local(receiver, key, hashed_hint)
    }

    fn initialize_instance(
        &mut self,
        class: usize,
        instance: &Value,
        host: &mut impl Host,
        budget: &mut u64,
        depth: usize,
    ) -> Result<()> {
        ensure!(depth < 128, "class inheritance depth exceeded");
        self.object_id(&Value::object(class))?;
        let (definition, class_init) = match &self.objects[class].kind {
            ObjectKind::Class {
                definition,
                initializer,
            } => (Arc::clone(definition), initializer.clone()),
            _ => bail!("invalid class object"),
        };
        let context = self.object_id(instance)?;
        self.objects[context].classes.push(definition.name.clone());
        for expression in &definition.bases {
            let mut frame = Frame::global();
            frame.context = self.object_id(instance)?;
            let base = self.run(expression, host, budget, frame, &[])?;
            let base = self.object_id(&base)?;
            self.initialize_instance(base, instance, host, budget, depth + 1)?;
        }
        match class_init {
            ClassInitializer::None => {}
            ClassInitializer::BuiltinDate => {
                self.objects[context].date = Some(0);
            }
            ClassInitializer::BuiltinRandomGenerator => {
                self.objects[context].random_generator = None;
            }
            ClassInitializer::Host(lifecycle) => {
                host.call(
                    self,
                    crate::HostCall {
                        tag: lifecycle.tag,
                        name: &lifecycle.init,
                        context: instance,
                        args: &[],
                        result_needed: false,
                    },
                    budget,
                )?;
                self.objects[context]
                    .native_finalizers
                    .push(NativeFinalizer {
                        tag: lifecycle.tag,
                        name: lifecycle.finalize,
                    });
            }
        }
        // Unified COW class member installation: the base class attaches its
        // cached non-static snapshot in O(1); derived classes overlay only
        // their own members into `instance.members`.
        let template = self.class_template(class);
        if template.len() > 0 {
            if self.objects[context].members.is_none() && self.objects[context].template.is_none() {
                self.objects[context].template = Some(template);
            } else {
                for entry in template.iter_entries() {
                    let mut value = entry.value.clone();
                    if let Value::Object(object) = &mut value {
                        object.set_context(Some(context));
                    }
                    self.set_member_key(context, entry.key.clone(), value, entry.flags)?;
                }
            }
        }
        if let Some(initializer) = &definition.initializer {
            let mut frame = Frame::global();
            frame.context = context;
            self.run(initializer, host, budget, frame, &[])?;
        }
        Ok(())
    }

    pub fn construct(
        &mut self,
        callee: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        let class = self.object_id(callee)?;
        let ctor_kind = match &self.objects[class].kind {
            ObjectKind::Class { definition, .. } => Some(Ok(Arc::clone(definition))),
            ObjectKind::Native(NativeTarget::Builtin(builtin))
                if builtin.is_builtin_constructor() =>
            {
                Some(Err(()))
            }
            _ => None,
        };
        match ctor_kind {
            Some(Ok(definition)) => {
                let instance = self.allocate(ObjectKind::Instance)?;
                self.initialize_instance(class, &instance, host, budget, 0)?;
                let key = HashedKey::from_str(&definition.name);
                if let Some(constructor) =
                    self.resolve_class_member(class, &key, host, budget, 0)?
                {
                    self.invoke(&constructor, &instance, args, host, budget)?;
                }
                Ok(instance)
            }
            Some(Err(())) => self.invoke(callee, &Value::object(0), args, host, budget),
            None => bail!("TJS object is not a constructor"),
        }
    }

    pub fn get_property(
        &mut self,
        receiver: &Value,
        key: &Value,
        optional: bool,
        raw: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        Ok(self
            .get_property_hashed(receiver, key, None, optional, raw, host, budget)?
            .0)
    }

    #[inline]
    fn maybe_read_property(
        &mut self,
        mut value: Value,
        receiver: &Value,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        if let Value::Object(object) = &mut value
            && let Some(id) = object.object()
            && self.objects.get(id).is_some_and(|o| {
                matches!(
                    o.kind,
                    ObjectKind::Property { .. } | ObjectKind::VariantProperty(_)
                )
            })
        {
            if object.context().is_none() {
                let ctx = match receiver {
                    Value::Object(reference) => {
                        reference.context().unwrap_or(self.object_id(receiver)?)
                    }
                    _ => self.object_id(receiver)?,
                };
                object.set_context(Some(ctx));
            }
            value = self.read_property(&value, receiver, host, budget)?;
        }
        Ok(value)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn get_property_hashed(
        &mut self,
        receiver: &Value,
        key: &Value,
        hashed_hint: Option<&HashedKey>,
        optional: bool,
        raw: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<(Value, bool)> {
        match self.lookup_member(receiver, key, hashed_hint, host, budget)? {
            MemberLookup::Found(value) => {
                let value = if raw {
                    value
                } else {
                    self.maybe_read_property(value, receiver, host, budget)?
                };
                Ok((value, true))
            }
            MemberLookup::Missing { default_void } => {
                if let Value::Object(reference) = receiver
                    && let Some(id) = reference.object()
                    && self.objects[id].call_missing
                    && let Some(value) = self.call_missing(receiver, key, None, host, budget)?
                {
                    let value = if raw {
                        value
                    } else {
                        self.maybe_read_property(value, receiver, host, budget)?
                    };
                    return Ok((value, true));
                }
                if default_void || optional {
                    Ok((Value::Void, false))
                } else {
                    bail!("member not found: {}", key.text())
                }
            }
        }
    }

    pub fn set_property(
        &mut self,
        receiver: &Value,
        key: &Value,
        value: Value,
        raw: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<()> {
        self.set_property_flags(receiver, key, value, raw, 0, host, budget)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_property_flags(
        &mut self,
        receiver: &Value,
        key: &Value,
        value: Value,
        raw: bool,
        flags: u32,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<()> {
        self.set_property_hashed(receiver, key, None, value, raw, flags, host, budget)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_property_hashed(
        &mut self,
        receiver: &Value,
        key: &Value,
        hashed_hint: Option<&HashedKey>,
        value: Value,
        raw: bool,
        flags: u32,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<()> {
        let id = self.object_id(receiver)?;
        // Fast path: Array numeric write skips string conversion and missing check.
        if matches!(self.objects[id].kind, ObjectKind::Array(_))
            && crate::dispatch::index(key).is_some()
        {
            return self.set_member(receiver, key, value);
        }
        let owned_key;
        let hashed = match hashed_hint {
            Some(h) => h,
            None => {
                owned_key = HashedKey::from_tjs_string(key.to_tjs_string()?);
                &owned_key
            }
        };
        // Fast single-pass path for ordinary Dictionary/Instance/Global/Namespace writes:
        // avoids lookup+clone+second-hash on plain member overwrites.
        if matches!(
            self.objects[id].kind,
            ObjectKind::Dictionary
                | ObjectKind::Instance
                | ObjectKind::Global
                | ObjectKind::Namespace
        ) {
            self.sync_hash_generation(id);
            let existing_prop: Option<Value> =
                if let Some(table) = self.objects[id].members.as_deref_mut()
                    && let Some(entry) = table.get_touch_mut(hashed)
                {
                    let prop = (!raw)
                        .then_some(&entry.value)
                        .and_then(|v| match v {
                            Value::Object(r) => r.object(),
                            _ => None,
                        });
                    if let Some(prop_id) = prop {
                        // Release mutable borrow to check `self.objects[prop_id]`.
                        let prop_val = entry.value.clone();
                        if self.objects.get(prop_id).is_some_and(crate::object::Object::is_property) {
                            if let Some(t) = self.objects[id].members.as_deref_mut()
                                && t.set_flags(hashed, flags)
                            {
                                self.objects[id].class_template_cache = None;
                            }
                            return self.write_property(&prop_val, receiver, value, host, budget);
                        }
                        if let Some(t) = self.objects[id].members.as_deref_mut()
                            && let Some(e) = t.get_mut(hashed)
                        {
                            e.value = value;
                            e.flags = flags;
                        }
                        self.objects[id].class_template_cache = None;
                        return Ok(());
                    }
                    entry.value = value;
                    entry.flags = flags;
                    self.objects[id].class_template_cache = None;
                    return Ok(());
                } else if !raw
                    && let Some(template) = &self.objects[id].template
                    && let Some(entry) = template.get(hashed)
                    && let Value::Object(mut reference) = entry.value
                    && reference
                        .object()
                        .and_then(|oid| self.objects.get(oid))
                        .is_some_and(crate::object::Object::is_property)
                {
                    reference.set_context(Some(id));
                    Some(Value::Object(reference))
                } else {
                    None
                };
            if let Some(prop) = existing_prop {
                if self.objects[id]
                    .template
                    .as_ref()
                    .is_some_and(|t| t.flags(hashed) != flags)
                {
                    self.materialize_template(id);
                    if let Some(table) = self.objects[id].members.as_deref_mut() {
                        table.set_flags(hashed, flags);
                    }
                }
                return self.write_property(&prop, receiver, value, host, budget);
            }
            if self.objects[id].call_missing
                && !self.objects[id]
                    .template
                    .as_ref()
                    .is_some_and(|t| t.contains_key(hashed))
                && self
                    .call_missing(receiver, key, Some(value.clone()), host, budget)?
                    .is_some()
            {
                return Ok(());
            }
            return self.set_member_key(id, hashed.clone(), value, flags);
        }
        match self.lookup_member(receiver, key, Some(hashed), host, budget)? {
            MemberLookup::Found(existing) => {
                if !raw
                    && let Value::Object(object) = &existing
                    && let Some(prop_id) = object.object()
                    && self
                        .objects
                        .get(prop_id)
                        .is_some_and(crate::object::Object::is_property)
                {
                    if let Some(table) = self.objects[id].members.as_deref_mut()
                        && table.set_flags(hashed, flags)
                    {
                        self.objects[id].class_template_cache = None;
                    }
                    return self.write_property(&existing, receiver, value, host, budget);
                }
                self.set_member_key(id, hashed.clone(), value, flags)
            }
            MemberLookup::Missing { .. } => {
                if self.objects[id].call_missing
                    && self
                        .call_missing(receiver, key, Some(value.clone()), host, budget)?
                        .is_some()
                {
                    return Ok(());
                }
                self.set_member_key(id, hashed.clone(), value, flags)
            }
        }
    }

    #[inline]
    fn property_context(property: &Value, receiver: &Value) -> Value {
        let Value::Object(reference) = property else {
            unreachable!()
        };
        reference
            .context()
            .map(Value::object)
            .unwrap_or_else(|| match receiver {
                Value::Object(r) if r.context().is_some() => Value::object(r.context().unwrap()),
                _ => receiver.clone(),
            })
    }

    pub(crate) fn read_property(
        &mut self,
        value: &Value,
        receiver: &Value,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        let id = self.object_id(value)?;
        let getter = match &self.objects[id].kind {
            ObjectKind::VariantProperty(v) => return Ok(v.clone()),
            ObjectKind::Property { getter, .. } => getter.clone(),
            _ => bail!("TJS object is not a property"),
        };
        let getter = getter.context("property has no getter")?;
        let context = Self::property_context(value, receiver);
        self.invoke(&getter, &context, &[], host, budget)
    }

    pub(crate) fn write_property(
        &mut self,
        property: &Value,
        receiver: &Value,
        value: Value,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<()> {
        let id = self.object_id(property)?;
        let setter = match &mut self.objects[id].kind {
            ObjectKind::VariantProperty(current) => {
                *current = value;
                return Ok(());
            }
            ObjectKind::Property { setter, .. } => setter.clone(),
            _ => bail!("TJS object is not a property"),
        };
        let setter = setter.context("property has no setter")?;
        let context = Self::property_context(property, receiver);
        self.invoke(&setter, &context, &[value], host, budget)?;
        Ok(())
    }
}
