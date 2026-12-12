use crate::{
    Class, Host, Property, Value, Vm,
    object::{NativeTarget, ObjectKind},
    value::TjsString,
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
                            ObjectKind::Array { .. } => name == "Array",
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
                ObjectKind::Array { .. } => Some("Array"),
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
                let value = self.allocate(ObjectKind::Function(Arc::new(function.clone())))?;
                let id = self.object_id(&value)?;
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
        let value = self.allocate(ObjectKind::Class {
            definition: Arc::clone(&definition),
            native_initializer: None,
        })?;
        let id = self.object_id(&value)?;
        for function in &definition.methods {
            let method = self.allocate(ObjectKind::Function(Arc::new(function.clone())))?;
            let mid = self.object_id(&method)?;
            self.objects[mid].owner = Some(id);
            self.set_member_key(id, TjsString::from_str_value(&function.name), method, 0)?;
        }
        for property in &definition.properties {
            let member = self.define_property(property, Some(id))?;
            self.set_member_key(id, TjsString::from_str_value(&property.name), member, 0)?;
        }
        Ok(value)
    }

    pub(crate) fn class_member(
        &self,
        class: usize,
        key: &TjsString,
        depth: usize,
    ) -> Result<Option<Value>> {
        ensure!(depth < 128, "class inheritance depth exceeded");
        self.object_id(&Value::object(class))?;
        Ok(self.objects[class]
            .members_ref()
            .and_then(|table| table.get(key))
            .map(|entry| entry.value.clone()))
    }

    fn resolve_class_member(
        &mut self,
        class: usize,
        key: &TjsString,
        host: &mut impl Host,
        budget: &mut u64,
        depth: usize,
    ) -> Result<Option<Value>> {
        ensure!(depth < 128, "class inheritance depth exceeded");
        if let Some(value) = self.class_member(class, key, depth)? {
            return Ok(Some(value));
        }
        let definition = if let ObjectKind::Class { definition, .. } = &self.objects[class].kind {
            Some(Arc::clone(definition))
        } else {
            None
        };
        if let Some(definition) = definition {
            for expression in definition.bases.iter().rev() {
                let value = self.run(expression, host, budget, Frame::global())?;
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

    pub(crate) fn resolve_member(
        &mut self,
        receiver: &Value,
        key: &Value,
        optional: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        if let Value::Object(_) = receiver {
            let id = self.object_id(receiver)?;
            let resolved = match &self.objects[id].kind {
                ObjectKind::Class { .. } => {
                    let key_str = key.to_tjs_string()?;
                    Some(self.resolve_class_member(id, &key_str, host, budget, 0)?)
                }
                ObjectKind::Super { bases, context } => {
                    let key_str = key.to_tjs_string()?;
                    let bases = bases.clone();
                    let context = *context;
                    let mut found = None;
                    for base in bases.iter().rev() {
                        if found.is_none()
                            && let Some(mut value) =
                                self.resolve_class_member(*base, &key_str, host, budget, 0)?
                        {
                            // A superclass method remains an unbound closure.
                            // Only property dispatch receives the current this;
                            // caching a method must not retain this instance.
                            if let Value::Object(reference) = &mut value
                                && reference.context().is_none()
                                && reference.object().is_some_and(|oid| {
                                    matches!(
                                        self.objects[oid].kind,
                                        ObjectKind::Property { .. }
                                            | ObjectKind::VariantProperty(_)
                                    )
                                })
                            {
                                reference.set_context(Some(context));
                            }
                            found = Some(value);
                        }
                    }
                    Some(found)
                }
                _ => None,
            };
            if let Some(value) = resolved {
                return match value {
                    Some(value) => Ok(value),
                    None if optional => Ok(Value::Void),
                    None => bail!("member not found: {}", key.text()),
                };
            }
        }
        self.get_member(receiver, key, optional)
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
        let (definition, native_initializer) = match &self.objects[class].kind {
            ObjectKind::Class {
                definition,
                native_initializer,
            } => (Arc::clone(definition), native_initializer.clone()),
            _ => bail!("invalid class object"),
        };
        let context = self.object_id(instance)?;
        self.objects[context].classes.push(definition.name.clone());
        for expression in &definition.bases {
            let mut frame = Frame::global();
            frame.context = self.object_id(instance)?;
            let base = self.run(expression, host, budget, frame)?;
            let base = self.object_id(&base)?;
            self.initialize_instance(base, instance, host, budget, depth + 1)?;
        }
        if let Some(initializer) = native_initializer {
            if initializer.as_ref() == "Date.@initialize" {
                self.objects[context].date = Some(0);
            } else if initializer.as_ref() == "RandomGenerator.@initialize" {
                self.objects[context].random_generator = None;
            } else {
                host.call_with_context(self, &initializer, instance, &[], budget)?;
            }
            let finalizer_name: Arc<str> = Arc::from(format!(
                "{}.@invalidate",
                initializer
                    .strip_suffix(".@initialize")
                    .expect("native initializer suffix")
            ));
            self.objects[context].native_finalizers.push(finalizer_name);
        }
        let mut class_members: Vec<(TjsString, Value, u32)> = self.objects[class]
            .members_ref()
            .map(|table| {
                table
                    .iter_entries()
                    .filter(|entry| entry.flags & crate::scripts_ex::STATIC == 0)
                    .map(|entry| (entry.key.clone(), entry.value.clone(), entry.flags))
                    .collect()
            })
            .unwrap_or_default();
        // Match deterministic sorted insertion order of prior BTreeMap copy.
        class_members.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, mut value, flags) in class_members {
            if let Value::Object(object) = &mut value {
                object.set_context(Some(context));
            }
            self.set_member_key(context, key, value, flags)?;
        }
        if let Some(initializer) = &definition.initializer {
            let mut frame = Frame::global();
            frame.context = context;
            self.run(initializer, host, budget, frame)?;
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
                let key = TjsString::from_str_value(&definition.name);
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
        // Fast path: non-missing non-Class/Super objects skip presence double-check.
        if let Value::Object(reference) = receiver
            && let Some(id) = reference.object()
            && let Some(obj) = self.objects.get(id)
            && obj.valid
            && !obj.call_missing
            && !matches!(obj.kind, ObjectKind::Class { .. } | ObjectKind::Super { .. })
        {
            let mut value = self.get_member(receiver, key, optional)?;
            if !raw {
                value = self.maybe_read_property(value, receiver, host, budget)?;
            }
            return Ok(value);
        }
        Ok(self
            .get_property_presence(receiver, key, optional, raw, host, budget)?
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

    pub(crate) fn get_property_presence(
        &mut self,
        receiver: &Value,
        key: &Value,
        optional: bool,
        raw: bool,
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<(Value, bool)> {
        let missing = self.missing_get(receiver, key, host, budget)?;
        let handled = missing.is_some();
        let mut value = if let Some(value) = missing {
            value
        } else {
            self.resolve_member(receiver, key, optional, host, budget)?
        };
        let found = handled || !matches!(value, Value::Void) || self.has_member(receiver, key)?;
        // IGNOREPROP preserves the stored closure and its original context.
        if !raw {
            value = self.maybe_read_property(value, receiver, host, budget)?;
        }
        Ok((value, found))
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
        let id = self.object_id(receiver)?;
        // Fast path: Array numeric write skips string key conversion and missing check.
        if matches!(self.objects[id].kind, ObjectKind::Array { .. })
            && crate::dispatch::index(key).is_some()
        {
            return self.set_member(receiver, key, value);
        }
        if self.objects[id].call_missing
            && self.missing_candidate(receiver, key, host, budget)?
            && self
                .call_missing(receiver, key, Some(value.clone()), host, budget)?
                .is_some()
        {
            return Ok(());
        }
        let key_str = key.to_tjs_string()?;
        if !raw {
            let existing = self.resolve_member(receiver, key, true, host, budget)?;
            if let Value::Object(object) = &existing
                && let Some(prop_id) = object.object()
                && self.objects.get(prop_id).is_some_and(|o| {
                    matches!(
                        o.kind,
                        ObjectKind::Property { .. } | ObjectKind::VariantProperty(_)
                    )
                })
            {
                if id == 0 {
                    if flags == 0 {
                        self.global_flags.remove(&key_str);
                    } else {
                        self.global_flags.insert(key_str, flags);
                    }
                } else if let Some(table) = self.objects[id].members.as_deref_mut() {
                    table.set_flags(&key_str, flags);
                }
                return self.write_property(&existing, receiver, value, host, budget);
            }
        }
        self.set_member_key(id, key_str, value, flags)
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
        let Value::Object(reference) = value else {
            unreachable!()
        };
        let context = reference
            .context()
            .map(Value::object)
            .unwrap_or_else(|| match receiver {
                Value::Object(reference) if reference.context().is_some() => {
                    Value::object(reference.context().unwrap())
                }
                _ => receiver.clone(),
            });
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
        let Value::Object(reference) = property else {
            unreachable!()
        };
        let context = reference
            .context()
            .map(Value::object)
            .unwrap_or_else(|| match receiver {
                Value::Object(reference) if reference.context().is_some() => {
                    Value::object(reference.context().unwrap())
                }
                _ => receiver.clone(),
            });
        self.invoke(&setter, &context, &[value], host, budget)?;
        Ok(())
    }
}
