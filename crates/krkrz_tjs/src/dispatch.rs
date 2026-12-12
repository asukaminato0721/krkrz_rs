use crate::{
    Host, Value, Vm,
    object::{ArrayMethod, BoundMethod, ObjectKind, RegExpMethod, StringMethod},
    unsupported,
    value::TjsString,
};
use anyhow::{Context, Result, bail, ensure};

#[inline]
pub(crate) fn index(key: &Value) -> Option<i64> {
    match key {
        Value::Integer(n) => Some(*n),
        Value::String(s) => parse_ascii_i64(s),
        _ => None,
    }
}

/// Parse an exact signed decimal integer directly from UTF-16 units without
/// allocating a temporary UTF-8 `String`. Matches `str::parse::<i64>()`.
#[inline]
fn parse_ascii_i64(units: &[u16]) -> Option<i64> {
    if units.is_empty() || units.len() > 21 {
        return None;
    }
    let mut bytes = [0u8; 21];
    for (dst, &unit) in bytes.iter_mut().zip(units.iter()) {
        if unit >= 128 {
            return None;
        }
        *dst = unit as u8;
    }
    std::str::from_utf8(&bytes[..units.len()])
        .ok()?
        .parse::<i64>()
        .ok()
}

#[inline]
fn array_index(index: i64, count: usize) -> Option<usize> {
    let index = if index < 0 {
        index.checked_add(i64::try_from(count).ok()?)?
    } else {
        index
    };
    usize::try_from(index).ok()
}

impl Vm {
    /// Materialize an Array's copy-on-write class template into own `members`
    /// before mutating or deleting a named member on that array instance.
    pub(crate) fn materialize_array_members(&mut self, id: usize) {
        let template = if let ObjectKind::Array { template, .. } = &mut self.objects[id].kind {
            template.take()
        } else {
            None
        };
        if let Some(template) = template {
            let table = template.materialize_for_context(id);
            self.objects[id].members = Some(Box::new(table));
        }
    }

    pub(crate) fn assign_structure(
        &mut self,
        receiver: &Value,
        args: &[Value],
        array: bool,
        budget: &mut u64,
    ) -> Result<Value> {
        let target = self.object_id(receiver)?;
        let compatible = |kind: &ObjectKind| {
            if array {
                matches!(kind, ObjectKind::Array { .. })
            } else {
                matches!(kind, ObjectKind::Dictionary)
            }
        };
        ensure!(
            compatible(&self.objects[target].kind),
            "assignStruct requires a matching native instance"
        );
        let source_arg = args.first().context("assignStruct: missing argument 0")?;
        // Array's native wrapper clears before converting or validating the source.
        if let ObjectKind::Array { items, .. } = &mut self.objects[target].kind {
            items.clear();
        }
        let Value::Object(reference) = source_arg else {
            bail!("assignStruct requires an Object source");
        };
        let source = self.object_id(&Value::object(
            reference
                .context()
                .or(reference.object())
                .context("null assignStruct source")?,
        ))?;
        ensure!(
            compatible(&self.objects[source].kind),
            "assignStruct requires a source of the same collection type"
        );
        self.copy_structure_into(target, source, &mut Vec::new(), budget)?;
        Ok(Value::Void)
    }

    fn copy_structure_into(
        &mut self,
        target: usize,
        source: usize,
        stack: &mut Vec<usize>,
        budget: &mut u64,
    ) -> Result<()> {
        if stack.len() >= 128 {
            return Err(unsupported("assignStruct nesting limit exceeded"));
        }
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| unsupported("assignStruct execution budget exceeded"))?;
        stack.push(source);
        if let ObjectKind::Array { items, .. } = &mut self.objects[target].kind {
            items.clear();
            let source_items = match &self.objects[source].kind {
                ObjectKind::Array { items, .. } => items.clone(),
                _ => unreachable!(),
            };
            for value in source_items {
                let value = self.copy_structure_value(value, stack, budget)?;
                let ObjectKind::Array { items, .. } = &mut self.objects[target].kind else {
                    unreachable!()
                };
                items.push(value);
            }
        } else {
            self.objects[target].members = None;
            self.objects[target].member_template = None;
            let count = self.objects[source].member_count();
            if self.objects[source].hash_generation != self.hash_generation {
                if let Some(table) = self.objects[source].members.as_deref_mut() {
                    table.rehash(count);
                }
                self.objects[source].hash_generation = self.hash_generation;
            }
            if count > 0 {
                self.objects[target].members_mut().rehash(count);
            }
            let entries: Vec<(TjsString, Value)> = self.objects[source]
                .members_ref()
                .map(|table| {
                    table
                        .iter_entries()
                        .filter(|entry| entry.flags & crate::scripts_ex::HIDDEN == 0)
                        .map(|entry| (entry.key.clone(), entry.value.clone()))
                        .collect()
                })
                .unwrap_or_default();
            for (key, value) in entries {
                let value = self.copy_structure_value(value, stack, budget)?;
                self.set_member_key(target, key, value, 0)?;
            }
        }
        stack.pop();
        Ok(())
    }

    fn copy_structure_value(
        &mut self,
        value: Value,
        stack: &mut Vec<usize>,
        budget: &mut u64,
    ) -> Result<Value> {
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| unsupported("assignStruct execution budget exceeded"))?;
        if let Value::Object(reference) = &value
            && let Some(id) = reference.object()
        {
            let kind = &self
                .objects
                .get(id)
                .context("invalid assignStruct object")?
                .kind;
            if matches!(kind, ObjectKind::Array { .. } | ObjectKind::Dictionary) {
                if stack.contains(&id) {
                    return Ok(Value::NULL);
                }
                let copy = if matches!(kind, ObjectKind::Array { .. }) {
                    self.new_native_array(Vec::new())?
                } else {
                    self.new_dictionary()?
                };
                let target = self.object_id(&copy)?;
                self.copy_structure_into(target, id, stack, budget)?;
                return Ok(Value::bound_object(target));
            }
        }
        Ok(value)
    }

    pub(crate) fn array_split(
        &mut self,
        receiver: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
    ) -> Result<Value> {
        let id = self.object_id(receiver)?;
        let ObjectKind::Array { items, .. } = &mut self.objects[id].kind else {
            bail!("Array.split requires an Array native instance");
        };
        ensure!(
            args.len() >= 2,
            "Array.split requires a delimiter and a string"
        );
        items.clear();
        let subject = args[1].to_tjs_string()?;
        let purge = args.get(3).map(Value::truth).transpose()?.unwrap_or(false);
        let parts = if let Value::Object(reference) = args[0]
            && let Some(regex) = reference.object()
            && matches!(
                self.objects.get(regex).map(|o| &o.kind),
                Some(ObjectKind::RegExp { .. })
            ) {
            let result = self.regexp_method(
                &args[0],
                RegExpMethod::Split,
                &[
                    Value::String(subject),
                    Value::Void,
                    Value::Integer(purge.into()),
                ],
                host,
                budget,
            )?;
            let result = self.object_id(&result)?;
            let ObjectKind::Array { items: parts, .. } = &mut self.objects[result].kind else {
                unreachable!();
            };
            std::mem::take(parts)
        } else {
            let separators = args[0].to_tjs_string()?;
            split_characters(&subject, &separators, purge, budget)?
        };
        if let ObjectKind::Array { items, .. } = &mut self.objects[id].kind {
            *items = parts;
        }
        Ok(Value::bound_object(id))
    }

    pub fn dictionary_assign(
        &mut self,
        receiver: &Value,
        args: &[Value],
        clearing: bool,
        budget: &mut u64,
    ) -> Result<Value> {
        let target = self.object_id(receiver)?;
        ensure!(
            matches!(self.objects[target].kind, ObjectKind::Dictionary),
            "Dictionary native instance required"
        );
        let clear = clearing
            || args
                .get(1)
                .filter(|v| !matches!(v, Value::Void))
                .map(Value::integer)
                .transpose()?
                .map(|v| v as i32 != 0)
                .unwrap_or(true);
        let source = if clearing {
            None
        } else {
            let Value::Object(reference) = args
                .first()
                .context("Dictionary.assign: missing argument 0")?
            else {
                bail!("Dictionary.assign requires an Object source");
            };
            Some(
                self.object_id(&Value::object(
                    reference
                        .context()
                        .or(reference.object())
                        .context("null Dictionary.assign source")?,
                ))?,
            )
        };
        if clear {
            self.objects[target].members = None;
            self.objects[target].member_template = None;
        }
        let Some(source) = source else {
            return Ok(Value::Void);
        };
        let mut entries: Vec<(TjsString, Value, u32)> = Vec::new();
        let reserve = match &self.objects[source].kind {
            ObjectKind::Array { items, .. } => {
                let count = items.len();
                for pair in items.as_chunks::<2>().0 {
                    entries.push((pair[0].to_tjs_string()?, pair[1].clone(), 0));
                }
                count
            }
            ObjectKind::Dictionary | ObjectKind::Instance | ObjectKind::Namespace => {
                if self.objects[source].hash_generation != self.hash_generation {
                    let count = self.objects[source].member_count();
                    if let Some(table) = self.objects[source].members.as_deref_mut() {
                        table.rehash(count);
                    }
                    self.objects[source].hash_generation = self.hash_generation;
                }
                if let Some(table) = self.objects[source].members_ref() {
                    for entry in table.iter_entries() {
                        if entry.flags & crate::scripts_ex::HIDDEN == 0 {
                            entries.push((entry.key.clone(), entry.value.clone(), entry.flags));
                        }
                    }
                }
                entries.len()
            }
            _ => {
                return Err(unsupported(
                    "Dictionary.assign source enumeration is not implemented for this object type",
                ));
            }
        };
        *budget = budget
            .checked_sub(entries.len() as u64)
            .ok_or_else(|| unsupported("Dictionary.assign execution budget exceeded"))?;
        let count = self.objects[target].member_count() + reserve;
        ensure!(count <= 100_000, "Dictionary.assign member limit exceeded");
        let table = self.objects[target].members_mut();
        table.rehash(count);
        for (key, value, flags) in entries {
            table.insert(key, value, flags);
        }
        Ok(Value::Void)
    }

    pub(crate) fn array_assign(
        &mut self,
        receiver: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let target = self.object_id(receiver)?;
        let source = args.first().context("Array.assign: missing argument 0")?;
        let ObjectKind::Array { items, .. } = &mut self.objects[target].kind else {
            bail!("Array native instance required");
        };
        // Native assign clears before converting the source, including self.
        items.clear();
        let source = if let Value::Object(reference) = source {
            Value::object(
                reference
                    .context()
                    .or(reference.object())
                    .context("null Array.assign source")?,
            )
        } else {
            bail!("Array.assign requires an Object source");
        };
        let source_id = self.object_id(&source)?;
        let values = match &self.objects[source_id].kind {
            ObjectKind::Array { items, .. } => items.clone(),
            ObjectKind::Dictionary | ObjectKind::Instance | ObjectKind::Namespace => {
                if self.objects[source_id].hash_generation != self.hash_generation {
                    let count = self.objects[source_id].member_count();
                    if let Some(table) = self.objects[source_id].members.as_deref_mut() {
                        table.rehash(count);
                    }
                    self.objects[source_id].hash_generation = self.hash_generation;
                }
                let mut values = Vec::new();
                if let Some(table) = self.objects[source_id].members_ref() {
                    for entry in table.iter_entries() {
                        if entry.flags & crate::scripts_ex::HIDDEN == 0 {
                            values.push(Value::String(entry.key.clone()));
                            values.push(entry.value.clone());
                        }
                    }
                }
                values
            }
            _ => {
                return Err(unsupported(
                    "Array.assign source enumeration is not implemented for this object type",
                ));
            }
        };
        *budget = budget
            .checked_sub(values.len() as u64)
            .ok_or_else(|| unsupported("Array.assign execution budget exceeded"))?;
        ensure!(
            values.len() <= 1_000_000,
            "Array.assign exceeds array limit"
        );
        if let ObjectKind::Array { items, .. } = &mut self.objects[target].kind {
            *items = values;
        }
        Ok(Value::Void)
    }

    pub fn delete_member(&mut self, receiver: &Value, key: &Value) -> Result<Value> {
        let id = self.object_handle(receiver)?;
        if !self.objects[id].valid || matches!(self.objects[id].kind, ObjectKind::ReadOnly(_)) {
            return Ok(Value::Integer(0));
        }
        if id == 0 {
            let key_str = key.to_tjs_string()?;
            self.global_flags.remove(&key_str);
            let removed = self.globals.remove(&key_str.to_utf8_lossy()).is_some();
            return Ok(Value::Integer(i64::from(removed)));
        }
        if let ObjectKind::Array { items, .. } = &mut self.objects[id].kind
            && let Some(idx) = index(key)
        {
            let removed = if let Some(pos) = array_index(idx, items.len()).filter(|i| *i < items.len())
            {
                items.remove(pos);
                true
            } else {
                false
            };
            return Ok(Value::Integer(i64::from(removed)));
        }
        let key_str = key.to_tjs_string()?;
        if matches!(self.objects[id].kind, ObjectKind::Array { .. }) {
            self.materialize_array_members(id);
        }
        self.objects[id].member_template = None;
        let removed = self.objects[id]
            .members
            .as_deref_mut()
            .is_some_and(|table| table.remove(&key_str));
        Ok(Value::Integer(i64::from(removed)))
    }

    /// Check whether a member exists without invoking its getter.
    pub fn has_member(&self, receiver: &Value, key: &Value) -> Result<bool> {
        if matches!(receiver, Value::String(_)) {
            return Ok(false);
        }
        let id = self.object_id(receiver)?;
        if id == 0 {
            let key_str = key.to_tjs_string()?;
            return Ok(self.globals.contains_key(&key_str.to_utf8_lossy()));
        }
        if let ObjectKind::Array { items, template } = &self.objects[id].kind {
            if let Some(i) = index(key) {
                return Ok(array_index(i, items.len()).is_some_and(|pos| pos < items.len()));
            }
            let key_str = key.to_tjs_string()?;
            if let Some(table) = self.objects[id].members_ref() {
                return Ok(table.contains_key(&key_str));
            }
            return Ok(template.as_ref().is_some_and(|t| t.contains_key(&key_str)));
        }
        let key_str = key.to_tjs_string()?;
        if self.objects[id]
            .members_ref()
            .is_some_and(|table| table.contains_key(&key_str))
        {
            return Ok(true);
        }
        match &self.objects[id].kind {
            ObjectKind::ReadOnly(view) => view.has(key),
            ObjectKind::Class { .. } => Ok(self.class_member(id, &key_str, 0)?.is_some()),
            ObjectKind::Super { bases, .. } => {
                for base in bases {
                    if self.class_member(*base, &key_str, 0)?.is_some() {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    pub fn get_member(&mut self, receiver: &Value, key: &Value, optional: bool) -> Result<Value> {
        // Ultra-fast path: Array[integer] indexing skips all string conversion.
        if let Value::Object(_) = receiver
            && let Value::Integer(idx) = key
        {
            let id = self.object_id(receiver)?;
            if let ObjectKind::Array { items, .. } = &self.objects[id].kind
                && self.objects[id].members.is_none()
            {
                return Ok(array_index(*idx, items.len())
                    .and_then(|pos| items.get(pos))
                    .cloned()
                    .unwrap_or(Value::Void));
            }
        }

        if let Value::Octet(bytes) = receiver {
            let key_str = key.to_tjs_string()?;
            let name = key_str.to_utf8_lossy();
            if name == "length" {
                return Ok(Value::Integer(bytes.len() as i64));
            }
            let idx = match key {
                Value::Integer(_) | Value::Real(_) => Some(key.integer()? as i32),
                Value::String(_) if name.starts_with(|c: char| c.is_ascii_digit()) => Some(
                    name.chars()
                        .take_while(char::is_ascii_digit)
                        .collect::<String>()
                        .parse::<i64>()? as i32,
                ),
                _ => None,
            };
            if let Some(idx) = idx {
                ensure!(
                    idx >= 0 && (idx as usize) < bytes.len(),
                    "octet index out of range"
                );
                return Ok(Value::Integer(bytes[idx as usize].into()));
            }
            if optional {
                return Ok(Value::Void);
            }
            bail!("octet member not found: {name}");
        }

        if let Value::String(s) = receiver {
            if let Some(i) = index(key) {
                ensure!(i >= 0 && i as usize <= s.len(), "string index out of range");
                return Ok(if let Some(&unit) = s.get(i as usize) {
                    Value::String(TjsString::from_units_slice(&[unit]))
                } else {
                    Value::String(TjsString::empty())
                });
            }
            let key_str = key.to_tjs_string()?;
            let name = key_str.to_utf8_lossy();
            if name == "length" {
                return Ok(Value::Integer(s.len() as i64));
            }
            if let Some(method) = StringMethod::parse(&name) {
                return self.allocate(ObjectKind::Method {
                    receiver: receiver.clone(),
                    method: BoundMethod::String(method),
                });
            }
            if optional {
                return Ok(Value::Void);
            }
            bail!("string member not found: {name}");
        }

        let id = self.object_id(receiver)?;
        if id == 0 {
            let key_str = key.to_tjs_string()?;
            let name = key_str.to_utf8_lossy();
            return self
                .globals
                .get(&name)
                .cloned()
                .or_else(|| optional.then_some(Value::Void))
                .with_context(|| format!("member not found: {name}"));
        }
        if let ObjectKind::ReadOnly(view) = &self.objects[id].kind {
            return self.readonly_member(view.clone(), key, optional);
        }

        let key_str = key.to_tjs_string()?;
        if self.objects[id].hash_generation != self.hash_generation {
            let count = self.objects[id].member_count();
            if let Some(table) = self.objects[id].members.as_deref_mut() {
                table.rehash(count);
            }
            self.objects[id].hash_generation = self.hash_generation;
        }
        if let Some(table) = self.objects[id].members.as_deref_mut()
            && let Some(entry) = table.get_touch(&key_str)
        {
            return Ok(entry.value.clone());
        }

        let object = &self.objects[id];
        match &object.kind {
            ObjectKind::Array { items, template } => {
                if let Some(template) = template
                    && let Some(entry) = template.get(&key_str)
                {
                    let mut value = entry.value.clone();
                    if let Value::Object(reference) = &mut value {
                        reference.set_context(Some(id));
                    }
                    return Ok(value);
                }
                if let Some(i) = index(key) {
                    return Ok(array_index(i, items.len())
                        .and_then(|pos| items.get(pos))
                        .cloned()
                        .unwrap_or(Value::Void));
                }
            }
            ObjectKind::Class { .. } => {
                if let Some(value) = self.class_member(id, &key_str, 0)? {
                    return Ok(value);
                }
            }
            ObjectKind::Super { bases, context } => {
                let context = *context;
                let bases = bases.clone();
                for base in bases.iter().rev() {
                    if let Some(mut value) = self.class_member(*base, &key_str, 0)? {
                        if let Value::Object(reference) = &mut value
                            && reference.context().is_none()
                            && reference.object().is_some_and(|oid| {
                                matches!(
                                    self.objects[oid].kind,
                                    ObjectKind::Property { .. } | ObjectKind::VariantProperty(_)
                                )
                            })
                        {
                            reference.set_context(Some(context));
                        }
                        return Ok(value);
                    }
                }
            }
            ObjectKind::RegExp { .. } => {
                let name = key_str.to_utf8_lossy();
                if let Some(method) = RegExpMethod::parse(&name) {
                    return self.allocate(ObjectKind::Method {
                        receiver: receiver.clone(),
                        method: BoundMethod::RegExp(method),
                    });
                }
            }
            ObjectKind::Dictionary => return Ok(Value::Void),
            _ => {}
        }
        if optional {
            return Ok(Value::Void);
        }
        bail!("member not found: {}", key_str.to_utf8_lossy())
    }

    pub(crate) fn set_member_key(
        &mut self,
        id: usize,
        key: TjsString,
        value: Value,
        flags: u32,
    ) -> Result<()> {
        ensure!(
            !matches!(self.objects[id].kind, ObjectKind::ReadOnly(_)),
            "native data is read-only"
        );
        if id == 0 {
            if flags == 0 {
                self.global_flags.remove(&key);
            } else {
                self.global_flags.insert(key.clone(), flags);
            }
            self.globals.insert(key.to_utf8_lossy(), value);
            return Ok(());
        }
        if matches!(self.objects[id].kind, ObjectKind::Array { .. }) {
            self.materialize_array_members(id);
        }
        ensure!(
            self.objects[id].member_count() < 100_000,
            "object member limit exceeded"
        );
        self.objects[id].members_mut().insert(key, value, flags);
        Ok(())
    }

    pub fn set_member(&mut self, receiver: &Value, key: &Value, value: Value) -> Result<()> {
        let id = self.object_id(receiver)?;
        ensure!(
            !matches!(self.objects[id].kind, ObjectKind::ReadOnly(_)),
            "native data is read-only"
        );
        if id == 0 {
            let key_str = key.to_tjs_string()?;
            self.global_flags.remove(&key_str);
            self.globals.insert(key_str.to_utf8_lossy(), value);
            return Ok(());
        }
        if let ObjectKind::Array { items, .. } = &mut self.objects[id].kind
            && let Some(idx) = index(key)
        {
            let pos = array_index(idx, items.len()).context("array index out of range")?;
            ensure!(pos < 1_000_000, "array index exceeds limit");
            if items.len() <= pos {
                items.resize(pos + 1, Value::Void);
            }
            items[pos] = value;
            return Ok(());
        }
        let key_str = key.to_tjs_string()?;
        self.set_member_key(id, key_str, value, 0)
    }

    pub(crate) fn string_method(
        &mut self,
        s: &TjsString,
        method: StringMethod,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
        result_needed: bool,
    ) -> Result<Value> {
        let arg = |i| {
            args.get(i)
                .with_context(|| format!("{}: missing argument {i}", method.as_str()))
        };
        if matches!(
            method,
            StringMethod::Replace | StringMethod::Match | StringMethod::Split
        ) && matches!(args.first(), Some(Value::Object(_)))
        {
            let regexp_method = match method {
                StringMethod::Replace => RegExpMethod::Replace,
                StringMethod::Match => RegExpMethod::Match,
                StringMethod::Split => RegExpMethod::Split,
                _ => unreachable!(),
            };
            let mut forwarded = Vec::with_capacity(args.len());
            forwarded.push(Value::String(s.clone()));
            forwarded.extend_from_slice(&args[1..]);
            return self.regexp_method(&args[0], regexp_method, &forwarded, host, budget);
        }
        match method {
            StringMethod::Escape => {
                if !result_needed {
                    return Ok(Value::Void);
                }
                crate::string_escape::escape(s, budget)
            }
            StringMethod::Sprintf => {
                if !result_needed {
                    return Ok(Value::Void);
                }
                crate::string_format::sprintf(s, args, budget)
            }
            StringMethod::Trim => {
                ensure!(args.is_empty(), "trim expects no arguments");
                if !result_needed {
                    return Ok(Value::Void);
                }
                // Kirikiri trims only nonzero UTF-16 units through U+0020.
                let mut start = 0;
                let mut end = s.len();
                while end > start && (1..=32).contains(&s[end - 1]) {
                    end -= 1;
                }
                while start < end && (1..=32).contains(&s[start]) {
                    start += 1;
                }
                Ok(Value::from_utf16(&s[start..end]))
            }
            StringMethod::Repeat => {
                ensure!(args.len() == 1, "repeat expects one argument");
                if !result_needed {
                    return Ok(Value::Void);
                }
                let count = args[0].integer()? as i32;
                if count <= 0 || s.is_empty() {
                    return Ok(Value::String(TjsString::empty()));
                }
                let length = s
                    .len()
                    .checked_mul(count as usize)
                    .filter(|n| *n <= 32_000_000)
                    .ok_or_else(|| unsupported("repeated string exceeds limit"))?;
                *budget = budget
                    .checked_sub(length as u64)
                    .ok_or_else(|| unsupported("String.repeat execution budget exceeded"))?;
                Ok(Value::from_utf16(s.repeat(count as usize)))
            }
            StringMethod::Reverse => {
                Ok(Value::from_utf16(s.iter().copied().rev().collect::<Vec<_>>()))
            }
            StringMethod::ToLowerCase | StringMethod::ToUpperCase => Ok(Value::from_utf16(
                s.iter()
                    .map(|c| {
                        if method == StringMethod::ToLowerCase && (65..=90).contains(c) {
                            c + 32
                        } else if method == StringMethod::ToUpperCase && (97..=122).contains(c) {
                            c - 32
                        } else {
                            *c
                        }
                    })
                    .collect::<Vec<_>>(),
            )),
            StringMethod::CharAt | StringMethod::CharCodeAt => {
                let i = arg(0)?.integer()?;
                let unit = if i >= 0 {
                    s.get(i as usize).copied()
                } else {
                    None
                };
                Ok(if method == StringMethod::CharCodeAt {
                    Value::Integer(unit.unwrap_or(0) as i64)
                } else if let Some(u) = unit {
                    Value::String(TjsString::from_units_slice(&[u]))
                } else {
                    Value::String(TjsString::empty())
                })
            }
            StringMethod::Substring | StringMethod::Substr => {
                ensure!(
                    (1..=2).contains(&args.len()),
                    "{} requires one or two arguments",
                    method.as_str()
                );
                // Both TJS names use a signed start and a character count.
                let start = arg(0)?.integer()? as i32;
                if start < 0 || start as usize >= s.len() {
                    return Ok(Value::String(TjsString::empty()));
                }
                let start = start as usize;
                let end = if let Some(value) = args.get(1) {
                    let count = value.integer()? as i32;
                    start.saturating_add(count.max(0) as usize).min(s.len())
                } else {
                    s.len()
                };
                Ok(Value::from_utf16(&s[start..end]))
            }
            StringMethod::IndexOf => {
                let needle = arg(0)?.to_tjs_string()?;
                let start = args
                    .get(1)
                    .unwrap_or(&Value::Integer(0))
                    .integer()?
                    .clamp(0, s.len() as i64) as usize;
                let found = if needle.is_empty() {
                    None
                } else {
                    s[start..]
                        .windows(needle.len())
                        .position(|w| w == needle.as_slice())
                        .map(|i| start + i)
                };
                Ok(Value::Integer(found.map(|n| n as i64).unwrap_or(-1)))
            }
            StringMethod::Split => {
                let separators = arg(0)?.to_tjs_string()?;
                let purge = args.get(2).map(Value::truth).transpose()?.unwrap_or(false);
                // TJS accepts a set of delimiter characters, not a substring separator.
                let parts = split_characters(s, &separators, purge, budget)?;
                self.new_array(parts)
            }
            StringMethod::Replace | StringMethod::Match => {
                Err(unsupported(format!(
                    "unsupported string method: {}",
                    method.as_str()
                )))
            }
        }
    }

    pub(crate) fn array_method(
        &mut self,
        receiver: &Value,
        method: ArrayMethod,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let arg = |i| {
            args.get(i)
                .with_context(|| format!("{}: missing argument {i}", method.as_str()))
        };
        let id = self.object_id(receiver)?;
        let ObjectKind::Array { items, .. } = &mut self.objects[id].kind else {
            bail!("array method on non-array object")
        };
        match method {
            ArrayMethod::Ctor => Ok(Value::Void),
            ArrayMethod::GetCount => Ok(Value::Integer(items.len() as i64)),
            ArrayMethod::SetCount => {
                let len = arg(0)?.integer()?;
                ensure!((0..=1_000_000).contains(&len), "array length exceeds limit");
                items.resize(len as usize, Value::Void);
                Ok(Value::Void)
            }
            ArrayMethod::Remove => {
                let value = arg(0)?;
                let all = args.get(1).map(Value::truth).transpose()?.unwrap_or(true);
                *budget = budget
                    .checked_sub(items.len() as u64)
                    .ok_or_else(|| unsupported("Array.remove execution budget exceeded"))?;
                let mut removed = 0;
                items.retain(|item| {
                    if (all || removed == 0) && value.strict_equal(item) {
                        removed += 1;
                        false
                    } else {
                        true
                    }
                });
                Ok(Value::Integer(removed))
            }
            ArrayMethod::Add => {
                ensure!(items.len() < 1_000_000, "array exceeds limit");
                let i = items.len();
                items.push(arg(0)?.clone());
                Ok(Value::Integer(i as i64))
            }
            ArrayMethod::Push | ArrayMethod::Unshift => {
                ensure!(items.len() + args.len() <= 1_000_000, "array exceeds limit");
                if method == ArrayMethod::Push {
                    items.extend_from_slice(args);
                } else {
                    items.splice(0..0, args.iter().cloned());
                }
                Ok(Value::Integer(items.len() as i64))
            }
            ArrayMethod::Pop => Ok(items.pop().unwrap_or(Value::Void)),
            ArrayMethod::Shift => Ok(if items.is_empty() {
                Value::Void
            } else {
                items.remove(0)
            }),
            ArrayMethod::Reverse => {
                items.reverse();
                Ok(Value::Void)
            }
            ArrayMethod::Clear => {
                items.clear();
                Ok(Value::Void)
            }
            ArrayMethod::Erase | ArrayMethod::Insert => {
                let i = array_index(arg(0)?.integer()?, items.len())
                    .filter(|i| *i <= items.len())
                    .context("array index out of range")?;
                if method == ArrayMethod::Erase {
                    ensure!(i < items.len(), "array index out of range");
                    items.remove(i);
                } else {
                    ensure!(items.len() < 1_000_000, "array exceeds limit");
                    items.insert(i, arg(1)?.clone());
                }
                Ok(Value::Void)
            }
            ArrayMethod::Find => Ok(Value::Integer(
                items
                    .iter()
                    .position(|v| v.strict_equal(args.first().unwrap_or(&Value::Void)))
                    .map(|i| i as i64)
                    .unwrap_or(-1),
            )),
            ArrayMethod::Join => {
                let separator = arg(0)?.to_tjs_string()?;
                let purge = args.get(2).is_some_and(|v| v.truth().unwrap_or(false));
                let mut result = Vec::new();
                let mut first = true;
                for value in items.iter() {
                    if !(purge && matches!(value, Value::Void)) {
                        if !first {
                            result.extend_from_slice(&separator);
                        }
                        first = false;
                        result.extend_from_slice(&value.to_tjs_string()?);
                        ensure!(result.len() <= 32_000_000, "joined string exceeds limit");
                    }
                }
                Ok(Value::from_utf16(result))
            }
            ArrayMethod::Pack => Err(unsupported("unsupported array method: pack")),
        }
    }

    pub(crate) fn bound_method(
        &mut self,
        receiver: &Value,
        method: BoundMethod,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
        result_needed: bool,
    ) -> Result<Value> {
        match method {
            BoundMethod::RegExp(m) => self.regexp_method(receiver, m, args, host, budget),
            BoundMethod::String(m) => {
                let Value::String(s) = receiver else {
                    bail!("string method on non-string value");
                };
                self.string_method(s, m, args, host, budget, result_needed)
            }
        }
    }
}

fn split_characters(
    subject: &[u16],
    separators: &[u16],
    purge: bool,
    budget: &mut u64,
) -> Result<Vec<Value>> {
    let subject = &subject[..subject
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(subject.len())];
    let separators = &separators[..separators
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(separators.len())];
    *budget = budget
        .checked_sub((subject.len() + separators.len()) as u64)
        .ok_or_else(|| unsupported("Array.split execution budget exceeded"))?;
    // A bit set avoids quadratic searches through a long delimiter string and
    // preserves individual UTF-16 units, including unmatched surrogates.
    let mut delimiters = [0u64; 1024];
    for unit in separators {
        delimiters[*unit as usize / 64] |= 1u64 << (*unit as usize % 64);
    }
    let mut parts = Vec::new();
    for part in
        subject.split(|unit| delimiters[*unit as usize / 64] & (1u64 << (*unit as usize % 64)) != 0)
    {
        if !purge || !part.is_empty() {
            ensure!(parts.len() < 1_000_000, "Array.split exceeds array limit");
            parts.push(Value::from_utf16(part));
        }
    }
    Ok(parts)
}
