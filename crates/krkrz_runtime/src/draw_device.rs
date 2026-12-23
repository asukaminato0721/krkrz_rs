//! Native draw-device ownership. OS presentation is a separate host operation.
use crate::{NativeClass, NativeStore, Services, layer::object};
use anyhow::{Context, Result};
use krkrz_tjs::{Value, Vm, unsupported};
#[derive(Default)]
pub(crate) struct Devices {
    pub class: Option<Value>,
    live: NativeStore<Device>,
}
#[derive(Default)]
struct Device {
    generation: u64,
    preferred: i64,
}
impl NativeClass for Device {
    const CLASS: &'static str = "BasicDrawDevice";
}
impl Devices {
    pub fn new(class: Value) -> Self {
        Self {
            class: Some(class),
            live: NativeStore::default(),
        }
    }
}
pub(crate) fn register(vm: &mut Vm) -> Result<Value> {
    let tag = crate::NativeDomain::BasicDrawDevice.tag();
    let bind_device = |vm: &mut Vm, name: &str, constants: &[&str]| -> Result<Value> {
        let mut binding = vm.new_class(name, tag, "@initialize", "@invalidate")?;
        binding
            .method(name, "BasicDrawDevice")?
            .methods(&["finalize", "recreate"])?
            .rw_properties(&["preferredDrawer"])?
            .ro_properties(&["interface", "drawer"])?;
        for (index, cname) in constants.iter().enumerate() {
            binding.static_value(cname, Value::Integer(index as i64))?;
        }
        Ok(binding.value())
    };
    let class = bind_device(vm, "BasicDrawDevice", &[])?;
    let legacy = bind_device(
        vm,
        "PassThroughDrawDevice",
        &["dtNone", "dtDrawDib", "dtDBGDI", "dtDBDD", "dtDBD3D"],
    )?;
    let window = vm.global("Window").context("Window class is missing")?;
    vm.bind_native(&window, crate::NativeDomain::Window.tag())?
        .static_value("BasicDrawDevice", class.clone())?
        .static_value("PassThroughDrawDevice", legacy)?
        .rw_properties(&["drawDevice"])?;
    Ok(class)
}
impl Services {
    pub(crate) fn draw_device_call(
        &mut self,
        op: &str,
        context: &Value,
        args: &[Value],
    ) -> Result<Value> {
        let id = NativeStore::<Device>::id(context)?;
        if let Some(value) = self.draw_devices.live.lifecycle(id, op) {
            return Ok(value);
        }
        let device = self.draw_devices.live.require_mut(id)?;
        match op {
            "BasicDrawDevice" | "finalize" => {}
            "get:interface" => return Ok(Value::Integer(id as i64 + 1)),
            // CPU pixels belong to Layers and survive device recreation.
            // Hosts must discard presentation resources for the old epoch.
            "recreate" => device.generation = device.generation.wrapping_add(1),
            "get:preferredDrawer" => return Ok(Value::Integer(device.preferred)),
            "set:preferredDrawer" => {
                device.preferred = args
                    .first()
                    .context("preferredDrawer requires a value")?
                    .integer()?;
            }
            // The CPU compositor supplies a bitmap for the platform presenter.
            "get:drawer" => return Ok(Value::Integer(1)),
            _ => {
                return Err(unsupported(format!(
                    "unsupported BasicDrawDevice operation: {op}"
                )));
            }
        }
        Ok(Value::Void)
    }
    pub(crate) fn set_draw_device(
        &mut self,
        vm: &mut Vm,
        window: usize,
        value: Value,
        budget: &mut u64,
    ) -> Result<()> {
        let old = self
            .windows
            .get(&window)
            .context("Window is invalid")?
            .draw_device
            .clone();
        if matches!(old, Value::Object(_)) && old != Value::NULL {
            vm.invalidate(&old, self, budget)?;
        }
        self.windows
            .get_mut(&window)
            .context("Window invalidated during draw-device finalization")?
            .draw_device = value.clone();
        if let Value::Object(_) = value {
            let device = object(&value)?.context("draw device is null")?;
            if !self.draw_devices.live.contains_key(&device) {
                return Err(unsupported(
                    "custom draw device interfaces are not implemented",
                ));
            }
        }
        Ok(())
    }
}

impl crate::Session {
    /// Identifies presentation resources. A device replacement or `recreate`
    /// changes this pair while preserving the script's layer contents.
    pub fn draw_device_epoch(&self, window: &Value) -> Result<Option<(usize, u64)>> {
        let id = object(window)?.context("Window requires a non-null context")?;
        let window = self
            .services
            .windows
            .get(&id)
            .context("Window is invalid")?;
        if let Value::Object(reference) = window.draw_device
            && let Some(id) = reference.object()
        {
            let generation = self
                .services
                .draw_devices
                .live
                .get(&id)
                .context("Draw device is invalid")?;
            return Ok(Some((id, generation.generation)));
        }
        Ok(None)
    }
}
