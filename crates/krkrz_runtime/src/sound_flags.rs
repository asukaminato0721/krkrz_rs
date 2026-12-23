//! Script-visible SLI flags, following Kirikiri sound/WaveIntf.cpp.
use crate::{NativeClass, NativeStore, Services};
use anyhow::{Context, Result, ensure};
use krkrz_tjs::{Value, Vm};

#[derive(Default)]
pub(crate) struct WaveFlags(Option<usize>);
impl NativeClass for WaveFlags {
    const CLASS: &'static str = "WaveFlags";
    fn gc_trace(&self, out: &mut Vec<Value>) {
        if let Some(sound) = self.0 {
            out.push(Value::object(sound));
        }
    }
}

pub(crate) fn register(vm: &mut Vm) -> Result<Value> {
    let mut binding = vm.new_class(
        "WaveFlags",
        crate::NativeDomain::WaveFlags.tag(),
        "@initialize",
        "@invalidate",
    )?;
    binding
        .methods(&["WaveFlags", "finalize", "reset"])?
        .property("count", Some("count"), None)?;
    for i in 0..16 {
        binding.property(
            &i.to_string(),
            Some(&format!("get:{i}")),
            Some(&format!("set:{i}")),
        )?;
    }
    Ok(binding.value())
}

impl Services {
    pub(crate) fn wave_flags_call(
        &mut self,
        op: &str,
        context: &Value,
        args: &[Value],
    ) -> Result<Value> {
        let id = NativeStore::<WaveFlags>::id(context)?;
        if let Some(value) = self.wave_flags.lifecycle(id, op) {
            return Ok(value);
        }
        let owner = self.wave_flags.require_mut(id)?;
        if op == "WaveFlags" {
            let Some(Value::Object(r)) = args.first() else {
                anyhow::bail!("WaveFlags requires a sound buffer")
            };
            let sound = r.object().context("null sound buffer")?;
            ensure!(
                self.sounds.contains_key(&sound),
                "WaveFlags requires a sound buffer"
            );
            owner.0 = Some(sound);
            return Ok(Value::Void);
        }
        if op == "count" {
            return Ok(Value::Integer(16));
        }
        if op == "finalize" {
            return Ok(Value::Void);
        }
        let sound = self
            .sounds
            .get_mut(&owner.0.context("WaveFlags has not been constructed")?)
            .context("WaveFlags sound buffer is invalid")?;
        if op == "reset" {
            if let Some(loaded) = &mut sound.loaded {
                loaded.stream.reset_flags();
            }
            return Ok(Value::Void);
        }
        let (access, index) = op.split_once(':').context("invalid WaveFlags operation")?;
        let index: usize = index.parse()?;
        ensure!(index < 16, "sound flag index out of range");
        match access {
            "get" => Ok(Value::Integer(
                sound
                    .loaded
                    .as_ref()
                    .map(|l| l.stream.flag(index))
                    .transpose()?
                    .unwrap_or(0)
                    .into(),
            )),
            "set" => {
                let value = args.first().context("WaveFlags setter requires a value")?;
                // The unloaded engine does not convert the assigned value.
                if let Some(loaded) = &mut sound.loaded {
                    loaded.stream.set_flag(index, value.integer()? as i32)?;
                }
                Ok(Value::Void)
            }
            _ => anyhow::bail!("invalid WaveFlags operation"),
        }
    }
}
