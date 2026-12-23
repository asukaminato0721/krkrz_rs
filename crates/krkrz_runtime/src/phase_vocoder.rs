//! Kirikiri's nested PhaseVocoder class and filter-chain connections.
//! Adapted from sound/PhaseVocoderFilter.{cpp,h}; see THIRD_PARTY_NOTICES.md.
mod dsp;
use crate::{NativeClass, NativeStore, Services};
use anyhow::{Context, Result, ensure};
pub(crate) use dsp::Pipeline;
use krkrz_tjs::{Value, Vm};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Config {
    window: usize,
    overlap: usize,
    pitch: f32,
    time: f32,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            window: 4096,
            overlap: 0,
            pitch: 1.0,
            time: 1.0,
        }
    }
}
pub(crate) type Settings = Rc<Cell<Config>>;
impl NativeClass for Settings {
    const CLASS: &'static str = "PhaseVocoder";
}

define_native_props!(vocoder_props for Config {
    fields { pitch, time }
    custom {
        window: get(c) Value::Integer(c.window as i64), set(c, v) {
            let size = v.integer()? as i32;
            ensure!(
                (64..=32768).contains(&size) && (size as u32).is_power_of_two(),
                "invalid vocoder window: expected a power of two from 64 to 32768"
            );
            c.window = size as usize;
        };
        overlap: get(c) Value::Integer(c.overlap as i64), set(c, v) {
            let overlap = v.integer()? as i32;
            ensure!(
                matches!(overlap, 0 | 2 | 4 | 8 | 16 | 32),
                "invalid vocoder overlap: expected 0, 2, 4, 8, 16 or 32"
            );
            c.overlap = overlap as usize;
        };
    }
});

pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    let class = {
        let mut binding = vm.new_class(
            "PhaseVocoder",
            crate::NativeDomain::PhaseVocoder.tag(),
            "@initialize",
            "@invalidate",
        )?;
        binding
            .methods(&["PhaseVocoder", "finalize"])?
            .ro_properties(&["interface"])?;
        vocoder_props::register(&mut binding)?;
        binding.value()
    };
    let sound = vm
        .global("WaveSoundBuffer")
        .expect("WaveSoundBuffer class is missing");
    vm.bind_native(&sound, crate::NativeDomain::WaveSoundBuffer.tag())?
        .static_value("PhaseVocoder", class)?;
    Ok(())
}

impl Services {
    pub(crate) fn validate_sound_filter_memory(&self) -> Result<()> {
        let bytes: usize = self
            .sounds
            .values()
            .filter_map(|s| s.loaded.as_ref())
            .map(|s| s.pipeline.memory_bound())
            .sum();
        ensure!(
            bytes <= 128 << 20,
            "session wave filter memory limit exceeded"
        );
        Ok(())
    }
    pub(crate) fn vocoder_call(
        &mut self,
        op_id: u16,
        op: &str,
        context: &Value,
        args: &[Value],
    ) -> Result<Value> {
        let id = NativeStore::<Settings>::id(context)?;
        if op_id != 0 {
            let settings = self.vocoders.require(id)?;
            let mut config = settings.get();
            if let Some(value) = vocoder_props::dispatch(&mut config, op_id, args)? {
                settings.set(config);
                return Ok(value);
            }
        }
        if let Some(value) = self.vocoders.lifecycle(id, op) {
            return Ok(value);
        }
        self.vocoders.require(id)?;
        match op {
            "PhaseVocoder" | "finalize" => Ok(Value::Void),
            // A session-local handle, never a machine address.
            "get:interface" => Ok(Value::Integer(id as i64 + 1)),
            _ => anyhow::bail!("unknown PhaseVocoder operation: {op}"),
        }
    }

    pub(crate) fn connect_sound_filters(
        &mut self,
        vm: &mut Vm,
        sound: usize,
        channels: usize,
        budget: &mut u64,
    ) -> Result<Pipeline> {
        let array = self
            .sounds
            .get(&sound)
            .context("sound invalidated while connecting filters")?
            .filters
            .clone();
        let count = vm
            .get_property(&array, &Value::string("count"), false, false, self, budget)?
            .integer()?;
        ensure!(
            (0..=32).contains(&count),
            "sound filter count exceeds limit"
        );
        let mut connected = Vec::new();
        for index in 0..count {
            let value =
                vm.get_property(&array, &Value::Integer(index), false, false, self, budget)?;
            let interface = vm.get_property(
                &value,
                &Value::string("interface"),
                true,
                false,
                self,
                budget,
            )?;
            if matches!(interface, Value::Void) {
                continue;
            }
            let handle = interface.integer()?;
            let id = usize::try_from(handle)
                .ok()
                .and_then(|n| n.checked_sub(1))
                .context("invalid wave filter handle")?;
            let settings = self
                .vocoders
                .get(&id)
                .context("unknown or invalidated wave filter handle")?
                .clone();
            ensure!(
                !connected.iter().any(|(other, _)| *other == id)
                    && !self
                        .sounds
                        .values()
                        .filter_map(|s| s.loaded.as_ref())
                        .any(|s| s.pipeline.contains(id)),
                "cannot connect a wave filter to multiple sources at once"
            );
            connected.push((id, settings));
        }
        let pipeline = Pipeline::new(channels, connected);
        let other_bytes: usize = self
            .sounds
            .values()
            .filter_map(|s| s.loaded.as_ref())
            .map(|s| s.pipeline.memory_bound())
            .sum();
        ensure!(
            other_bytes + pipeline.memory_bound() <= 128 << 20,
            "session wave filter memory limit exceeded"
        );
        Ok(pipeline)
    }
}
