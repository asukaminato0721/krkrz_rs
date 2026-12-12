//! Native saveStruct and the older saveStruct plugin shipped in PackinOne.
use crate::{
    Host, ReadOnlyData, Value, Vm,
    object::{BuiltinFn, ObjectKind},
    unsupported,
    value::TjsString,
};
use anyhow::{Context, Result, ensure};

impl Vm {
    pub(crate) fn register_serialization(&mut self, plugin: bool) -> Result<()> {
        for (class, is_array) in [("Array", true), ("Dictionary", false)] {
            let receiver = self
                .global(class)
                .with_context(|| format!("{class} class is missing"))?;
            let receiver_id = self.object_id(&receiver)?;
            let methods: &[&'static str] = if plugin {
                if is_array {
                    &["save2", "saveStruct2", "toStructString"]
                } else {
                    &["saveStruct2", "toStructString"]
                }
            } else if is_array {
                &["save", "load", "saveStruct"]
            } else {
                &["saveStruct"]
            };
            let flags = if is_array {
                0
            } else {
                crate::scripts_ex::HIDDEN | crate::scripts_ex::STATIC
            };
            for &method in methods {
                self.register_builtin(
                    receiver_id,
                    method,
                    BuiltinFn::Serialization {
                        array: is_array,
                        method,
                    },
                    flags,
                    !is_array,
                )?;
            }
        }
        Ok(())
    }

    pub fn register_save_struct(&mut self) -> Result<()> {
        self.register_serialization(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn serialization_call(
        &mut self,
        is_array_class: bool,
        method: &str,
        receiver: &Value,
        args: &[Value],
        host: &mut impl Host,
        budget: &mut u64,
        needed: bool,
    ) -> Result<Value> {
        if method == "toStructString" && !needed {
            return Ok(Value::Void);
        }
        let id = self.object_id(receiver)?;
        let array = matches!(self.objects[id].kind, ObjectKind::Array(_));
        let core = matches!(method, "save" | "load" | "saveStruct");
        if is_array_class {
            ensure!(array, "Array native instance required");
        } else if core {
            ensure!(
                matches!(self.objects[id].kind, ObjectKind::Dictionary),
                "Dictionary native instance required"
            );
        }
        let arg = |i| {
            args.get(i)
                .with_context(|| format!("{method}: missing argument {i}"))
        };
        let result = Value::bound_object(id);
        if method == "load" {
            let mode = args.get(1).cloned().unwrap_or(Value::Void);
            let content = host.call(
                self,
                crate::HostCall {
                    tag: crate::HostTag::NONE,
                    name: "TextStream.read",
                    context: &Value::object(0),
                    args: &[arg(0)?.clone(), mode],
                    result_needed: true,
                },
                budget,
            )?;
            let Value::String(content) = content else {
                anyhow::bail!("text reader returned a non-string");
            };
            let end = content
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(content.len());
            let mut items = vec![];
            let (mut start, mut i) = (0, 0);
            while i < end {
                if content[i] == 13 || content[i] == 10 {
                    items.push(Value::from_utf16(&content[start..i]));
                    let cr = content[i] == 13;
                    i += 1;
                    if cr && content.get(i) == Some(&10) {
                        i += 1;
                    }
                    start = i;
                } else {
                    i += 1;
                }
            }
            if start < end {
                items.push(Value::from_utf16(&content[start..end]));
            }
            if let ObjectKind::Array(target_items) = &mut self.objects[id].kind {
                *target_items = items;
            }
            return Ok(result);
        }
        let newline_arg = if method == "toStructString" { 0 } else { 2 };
        let lf = !core
            && args
                .get(newline_arg)
                .map(Value::integer)
                .transpose()?
                .unwrap_or(0)
                != 0;
        let newline = if lf { "\n" } else { "\r\n" };
        let mut writer = Writer {
            units: vec![],
            stack: vec![],
            core,
            newline,
            budget,
        };
        if method == "save" || method == "save2" {
            let ObjectKind::Array(items) = &self.objects[id].kind else {
                unreachable!()
            };
            for item in items {
                writer.charge()?;
                if let Value::String(units) = item {
                    writer.units.extend_from_slice(units);
                } else if core {
                    if matches!(item, Value::Integer(_) | Value::Real(_)) {
                        writer.text(&item.text());
                    }
                } else {
                    ensure!(
                        matches!(item, Value::Void),
                        "save2 requires string elements"
                    );
                }
                writer.text(newline);
            }
        } else {
            writer.object(self, id, 0, is_array_class)?;
        }
        writer.check_limit()?;
        let units = Value::from_utf16(writer.units);
        if method == "toStructString" {
            return Ok(units);
        }
        let mode = if core {
            args.get(1).cloned().unwrap_or(Value::Void)
        } else {
            Value::string(
                if args.get(1).map(Value::integer).transpose()?.unwrap_or(0) != 0 {
                    "utf8"
                } else {
                    "cp932"
                },
            )
        };
        host.call(
            self,
            crate::HostCall {
                tag: crate::HostTag::NONE,
                name: if core {
                    "TextStream.write"
                } else {
                    "TextStream.writePlugin"
                },
                context: &Value::object(0),
                args: &[arg(0)?.clone(), units, mode],
                result_needed: false,
            },
            budget,
        )?;
        Ok(if core { result } else { Value::Void })
    }
}

struct Writer<'a> {
    units: Vec<u16>,
    stack: Vec<usize>,
    core: bool,
    newline: &'static str,
    budget: &'a mut u64,
}
impl Writer<'_> {
    fn check_limit(&self) -> Result<()> {
        if self.units.len() > 32 << 20 {
            return Err(unsupported("serialization output exceeds 64 MiB"));
        }
        Ok(())
    }
    fn charge(&mut self) -> Result<()> {
        if *self.budget == 0 || self.stack.len() >= 128 || self.units.len() > 32 << 20 {
            return Err(unsupported(
                "serialization budget, nesting, or output limit exceeded",
            ));
        }
        *self.budget -= 1;
        Ok(())
    }
    fn text(&mut self, text: &str) {
        self.units.extend(text.encode_utf16());
    }
    fn quote(&mut self, units: &[u16], escaped: bool) {
        self.text("\"");
        let mut hex = false;
        for &unit in units.iter().take_while(|unit| **unit != 0) {
            let escape = match unit {
                34 => Some("\\\""),
                92 => Some("\\\\"),
                7 if escaped => Some("\\a"),
                8 if escaped => Some("\\b"),
                12 if escaped => Some("\\f"),
                10 if escaped => Some("\\n"),
                13 if escaped => Some("\\r"),
                9 if escaped => Some("\\t"),
                11 if escaped => Some("\\v"),
                39 if escaped => Some("\\'"),
                _ => None,
            };
            if let Some(escape) = escape {
                self.text(escape);
                hex = false;
            } else if escaped
                && (unit < 32
                    || hex && char::from_u32(unit.into()).is_some_and(|v| v.is_ascii_hexdigit()))
            {
                self.text(&format!("\\x{unit:02x}"));
                hex = true;
            } else {
                self.units.push(unit);
                hex = false;
            }
        }
        self.text("\"");
    }
    fn value(&mut self, vm: &mut Vm, value: &Value, indent: usize) -> Result<()> {
        self.charge()?;
        match value {
            Value::Void => self.text("void"),
            Value::Integer(value) => {
                if !self.core {
                    self.text("int ");
                }
                self.text(&value.to_string());
            }
            Value::Real(value) => {
                if !self.core {
                    self.text("real ");
                }
                let text = crate::value::real_text(*value);
                let hex = if !value.is_finite() || *value == 0.0 {
                    text.clone()
                } else {
                    format!(
                        "{}0x1.{:013X}p{}",
                        if value.is_sign_negative() { "-" } else { "" },
                        value.to_bits() & ((1u64 << 52) - 1),
                        ((value.to_bits() >> 52) & 0x7ff) as i32 - 1023
                    )
                };
                self.text(&format!("{hex} /* {text} */"));
            }
            Value::String(units) => self.quote(units, self.core),
            Value::Octet(bytes) => {
                self.text("<% ");
                for (i, byte) in bytes.iter().enumerate() {
                    self.charge()?;
                    if self.core && i > 0 {
                        self.text(" ");
                    }
                    self.text(&if self.core {
                        format!("{byte:02X}")
                    } else {
                        format!("{byte:02x} ")
                    });
                }
                self.text(if self.core { " %>" } else { "%>" });
            }
            Value::Object(reference) => {
                let id = if self.core {
                    reference.context().or(reference.object())
                } else {
                    reference.object()
                };
                if let Some(id) = id {
                    let is_array = matches!(vm.objects[id].kind, ObjectKind::Array(_));
                    if self.core
                        && !matches!(
                            vm.objects[id].kind,
                            ObjectKind::Array(_) | ObjectKind::Dictionary
                        )
                    {
                        self.text("null /* non-container object */");
                    } else {
                        self.object(vm, id, indent, is_array)?;
                    }
                } else {
                    self.text("null");
                }
            }
        }
        Ok(())
    }
    fn object(&mut self, vm: &mut Vm, id: usize, indent: usize, array: bool) -> Result<()> {
        self.charge()?;
        if let ObjectKind::ReadOnly(view) = &vm.objects[id].kind {
            view.check()?;
            ensure!(vm.objects[id].valid, "invalid native data view");
            let data = view.data.clone();
            return self.readonly(vm, &data, indent);
        }
        if self.stack.contains(&id) {
            if self.core {
                self.text("null /* object recursion detected */");
                return Ok(());
            }
            return Err(unsupported(
                "cyclic object in saveStruct plugin serialization",
            ));
        }
        self.stack.push(id);
        if self.core {
            self.text("(const) ");
        }
        self.text(if array { "[" } else { "%[" });
        if self.core {
            self.text(self.newline);
        }
        let entries: Vec<(Option<TjsString>, Value)> = if array {
            let ObjectKind::Array(items) = &vm.objects[id].kind else {
                unreachable!()
            };
            items.iter().map(|item| (None, item.clone())).collect()
        } else {
            ensure!(
                id != 0,
                "global-object serialization requires complete global enumeration"
            );
            vm.materialize_template(id);
            vm.objects[id]
                .members_ref()
                .map(|table| {
                    table
                        .iter_entries()
                        .filter(|entry| entry.flags & crate::scripts_ex::HIDDEN == 0)
                        .map(|entry| (Some(entry.key.text.clone()), entry.value.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        for (i, (key, value)) in entries.iter().enumerate() {
            if i > 0 {
                self.text(",");
                if self.core || !array {
                    self.text(self.newline);
                }
            }
            if self.core {
                self.text(&" ".repeat(indent + 1));
            }
            if let Some(key) = key {
                self.quote(key, self.core);
                self.text(if self.core { " => " } else { "=>" });
            }
            self.value(vm, value, indent + 1)?;
        }
        if self.core {
            if !entries.is_empty() {
                self.text(self.newline);
            }
            self.text(&" ".repeat(indent));
        }
        self.text("]");
        self.stack.pop();
        Ok(())
    }

    fn readonly(&mut self, vm: &mut Vm, data: &ReadOnlyData, indent: usize) -> Result<()> {
        self.charge()?;
        ensure!(indent < 128, "serialization nesting limit exceeded");
        match data {
            ReadOnlyData::Scalar(value) => self.value(vm, value, indent)?,
            // The installed saveStruct plugin obtains count through the native
            // Array accessor, which rejects PSB views. Its fallback count is zero.
            ReadOnlyData::Array(_) => self.text("[]"),
            ReadOnlyData::Dictionary(items) => {
                self.text("%[");
                for (i, (key, value)) in items.iter().enumerate() {
                    if i > 0 {
                        self.text(",");
                        self.text(self.newline);
                    }
                    self.quote(key, false);
                    self.text("=>");
                    self.readonly(vm, value, indent + 1)?;
                }
                self.text("]");
            }
        }
        Ok(())
    }
}
