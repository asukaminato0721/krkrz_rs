//! Sound control and fade timing from Kirikiri SoundBufferBaseIntf.cpp.
//! Decoding and source-rate pulls share the headless session; device mixing is separate.
use crate::{Services, audio::SoundStream};
use anyhow::{Context, Result, ensure};
use krkrz_assets::media::Audio;
use krkrz_tjs::{Value, Vm, unsupported};
use std::sync::Arc;

const BEAT_MS: u64 = 60;

struct Fade {
    target: i32,
    delta: i32,
    remaining: u64,
    last: u64,
}

pub(crate) struct Loaded {
    pub audio: Arc<Audio>,
    pub stream: SoundStream,
    pub pipeline: crate::phase_vocoder::Pipeline,
    pub ended: bool,
    pub mixer: crate::audio_mixer::Source,
}
pub(crate) struct Sound {
    pub(crate) loaded: Option<Loaded>,
    pub(crate) status: &'static str,
    pub(crate) generation: u64,
    pub(crate) events: Vec<(u64, &'static str, Value)>,
    output_rate: u32,
    output_channels: u8,
    pub(crate) frequency: i32,
    owner: Value,
    pub(crate) filters: Value,
    flags_object: Option<Value>,
    pub(crate) labels_object: Option<Value>,
    constructed: bool,
    pub(crate) volume: i32,
    pub(crate) volume2: i32,
    pub(crate) pan: i32,
    pub(crate) paused: bool,
    pub(crate) looping: bool,
    pub(crate) use_vis_buffer: bool,
    fade: Option<Fade>,
    pub(crate) fade_pending: bool,
}

impl Default for Sound {
    fn default() -> Self {
        Self {
            loaded: None,
            status: "unload",
            generation: 0,
            events: vec![],
            output_rate: 0,
            output_channels: 0,
            frequency: 0,
            owner: Value::NULL,
            filters: Value::Void,
            flags_object: None,
            labels_object: None,
            constructed: false,
            volume: 100_000,
            volume2: 100_000,
            pan: 0,
            paused: false,
            looping: false,
            use_vis_buffer: false,
            fade: None,
            fade_pending: false,
        }
    }
}

impl Sound {
    fn current_position(&self, ms: bool) -> i64 {
        let pos = if self.output_rate == 0 {
            0
        } else {
            self.loaded
                .as_ref()
                .map_or(0, |s| s.pipeline.position(&s.stream))
        };
        if ms && self.output_rate != 0 {
            (pos * 1000 / self.output_rate as u64) as i64
        } else {
            pos as i64
        }
    }

    fn seek_to(&mut self, mut pos: u64, ms: bool) -> Result<()> {
        if ms {
            pos = pos.wrapping_mul(self.output_rate as u64) / 1000;
        }
        let loaded = self
            .loaded
            .as_mut()
            .context("cannot seek an unloaded sound")?;
        if pos < loaded.audio.frames() as u64 {
            loaded.stream.seek(pos)?;
            loaded.pipeline.reset();
            loaded.mixer = Default::default();
            loaded.ended = false;
            self.generation += 1;
            self.events.clear();
        }
        Ok(())
    }
}

define_native_props!(sound_props for Sound {
    fields { paused, useVisBuffer => use_vis_buffer }
    custom {
        filters: get(s) s.filters.clone();
        status: get(s) Value::string(s.status);
        bits: get(s) Value::Integer(if s.output_rate == 0 { 0 } else { 16 });
        channels: get(s) Value::Integer(s.output_channels.into());
        volume: get(s) s.volume.to_tjs(), set(s, v) s.volume = (v.integer()? as i32).clamp(0, 100_000);
        volume2: get(s) s.volume2.to_tjs(), set(s, v) s.volume2 = (v.integer()? as i32).clamp(0, 100_000);
        pan: get(s) s.pan.to_tjs(), set(s, v) s.pan = (v.integer()? as i32).clamp(-100_000, 100_000);
        looping: get(s) s.looping.to_tjs(), set(s, v) {
            s.looping = v.truth()?;
            if let Some(loaded) = &mut s.loaded {
                loaded.stream.loop_at_end = s.looping;
            }
        };
        frequency: get(s) s.frequency.to_tjs(), set(s, v) {
            let frequency = v.integer()? as i32;
            ensure!(frequency > 0 && frequency <= 768_000, "sound frequency exceeds supported range");
            s.frequency = frequency;
        };
        position: get(s) Value::Integer(s.current_position(true)), set(s, v) s.seek_to(v.integer()? as u64, true)?;
        samplePosition: get(s) Value::Integer(s.current_position(false)), set(s, v) s.seek_to(v.integer()? as u64, false)?;
        totalTime: get(s) {
            // The original can divide by zero before creating an output buffer.
            ensure!(s.output_rate != 0, "sound output format is not initialized");
            let frames = s.loaded.as_ref().map_or(0, |l| l.audio.frames());
            Value::Integer((frames as u64 * 1000 / s.output_rate as u64) as i64)
        }, set(_s, _v) {};
    }
});

pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    let mut binding = vm.register_class(
        "WaveSoundBuffer",
        crate::NativeDomain::WaveSoundBuffer.tag(),
    )?;
    binding
        .methods(&[
            "WaveSoundBuffer",
            "finalize",
            "open",
            "play",
            "stop",
            "fade",
            "stopFade",
            "setPos",
            "onStatusChanged",
            "onFadeCompleted",
            "onLabel",
            "getVisBuffer",
        ])?
        .rw_properties(&["posX", "posY", "posZ"])?
        .ro_properties(&["flags", "labels"])?
        .static_rw_properties(&["globalVolume", "globalFocusMode"])?;
    sound_props::register(&mut binding)?;
    Ok(())
}

impl Services {
    pub(crate) fn sound_call(
        &mut self,
        vm: &mut Vm,
        op_id: u16,
        operation: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        if op_id != 0 {
            let id = crate::NativeStore::<Sound>::id(context)?;
            if let Some(value) = self.sounds.dispatch_props(id, op_id, args, sound_props::dispatch)? {
                return Ok(value);
            }
        }
        if matches!(
            operation,
            "getSample"
                | "setDefaultCounts"
                | "setDefaultAheads"
                | "get:sampleCount"
                | "set:sampleCount"
                | "get:sampleAhead"
                | "set:sampleAhead"
                | "get:sampleValue"
        ) {
            return self.sample_call(vm, operation, context, args, budget, true);
        }
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("WaveSoundBuffer.{operation}: missing argument {i}"))
        };
        // Static properties also work with a class context.
        match operation {
            "get:globalVolume" => return Ok(Value::Integer(self.sound_global_volume.into())),
            "set:globalVolume" => {
                self.sound_global_volume = (arg(0)?.integer()? as i32).clamp(0, 100_000);
                return Ok(Value::Void);
            }
            "get:globalFocusMode" => return Ok(Value::Integer(self.sound_focus_mode.into())),
            "set:globalFocusMode" => {
                self.sound_focus_mode = arg(0)?.integer()? as i32;
                return Ok(Value::Void);
            }
            _ => {}
        }
        let id = crate::native_id(context, "WaveSoundBuffer")?;
        if operation == "@initialize" {
            if let std::collections::btree_map::Entry::Vacant(entry) = self.sounds.entry(id) {
                let filters = vm.new_native_array(vec![])?;
                entry.insert(Sound {
                    filters,
                    ..Sound::default()
                });
            }
            return Ok(Value::Void);
        }
        if operation == "@invalidate" {
            if let Some(sound) = self.sounds.remove(&id)
                && let Some(labels) = sound.labels_object
            {
                vm.invalidate(&labels, self, budget)?;
            }
            self.sample_plugin.instances.remove(&id);
            return Ok(Value::Void);
        }
        self.sounds.require(id)?;
        if operation == "open" {
            self.sounds.require_ready(id)?;
            let storage = arg(0)?.text();
            return self.sound_open(vm, context, id, &storage, budget);
        }
        if operation == "get:flags" {
            if let Some(value) = &self.sounds[&id].flags_object {
                return Ok(value.clone());
            }
            let class = self.wave_flags_class.clone();
            let value = vm.construct(&class, std::slice::from_ref(context), self, budget)?;
            self.sounds.get_mut(&id).unwrap().flags_object = Some(value.clone());
            return Ok(value);
        }
        if operation == "get:labels" {
            if let Some(value) = &self.sounds[&id].labels_object {
                return Ok(value.clone());
            }
            let value = vm.new_dictionary()?;
            if let Some(loaded) = &self.sounds[&id].loaded {
                for label in loaded.stream.labels() {
                    crate::charge_budget(budget, 1, "sound label")?;
                    let item = vm.new_dictionary()?;
                    for (key, val) in [
                        ("name", Value::string(&label.name)),
                        ("samplePosition", Value::Integer(label.position as i64)),
                        (
                            "position",
                            Value::Integer(
                                (label.position * 1000 / loaded.audio.sample_rate as u64) as i64,
                            ),
                        ),
                    ] {
                        vm.set_member(&item, &Value::string(key), val)?;
                    }
                    if !label.name.is_empty() {
                        vm.set_member(&value, &Value::string(&label.name), item)?;
                    }
                }
            }
            self.sounds.get_mut(&id).unwrap().labels_object = Some(value.clone());
            return Ok(value);
        }
        let sound = self.sounds.get_mut(&id).unwrap();
        if operation == "WaveSoundBuffer" {
            let owner = arg(0)?;
            ensure!(
                matches!(owner, Value::Object(_)),
                "sound action owner must be an object"
            );
            sound.owner = owner.clone();
            sound.constructed = true;
            return Ok(Value::Void);
        }
        ensure!(sound.constructed, "WaveSoundBuffer constructor has not run");
        match operation {
            "getVisBuffer" => {
                ensure!(args.len() >= 3, "getVisBuffer requires three arguments");
                let handle = arg(0)?.integer()?;
                let ahead = args.get(3).map_or(Ok(0), Value::integer)? as i32;
                let frames = arg(1)?.integer()? as i32;
                let channels = arg(2)?.integer()? as i32;
                return self.sound_visualization(id, handle, frames, channels, ahead);
            }
            "play" => {
                if sound.status != "play"
                    && let Some(loaded) = &mut sound.loaded
                {
                    sound.output_rate = loaded.audio.sample_rate;
                    sound.output_channels = loaded.audio.channels;
                    loaded.ended = false;
                    sound.generation += 1;
                    sound.events.clear();
                    self.sound_status(vm, context, id, "play", budget)?;
                }
            }
            "stop" => self.sound_stop(vm, context, id, budget)?,
            "finalize" => {}
            "stopFade" => {
                if let Some(fade) = sound.fade.take() {
                    sound.volume = fade.target.clamp(0, 100_000);
                    self.sound_event(vm, context, "onFadeCompleted", &[], budget)?;
                }
            }
            "fade" => {
                let target = arg(0)?.integer()? as i32;
                let duration = arg(1)?.integer()? as i32;
                let delay = args.get(2).map_or(Ok(0), Value::integer)? as i32;
                ensure!(
                    duration > 0 && delay >= 0,
                    "invalid sound fade duration or delay"
                );
                if sound.fade.take().is_some() {
                    self.sound_event(vm, context, "onFadeCompleted", &[], budget)?;
                }
                self.start_sound_fade(id, target, duration as u64, delay as u64)?;
                if duration < BEAT_MS as i32 && delay == 0 {
                    let sound = self.sounds.get_mut(&id).unwrap();
                    sound.fade = None;
                    sound.volume = target.clamp(0, 100_000);
                    self.sound_event(vm, context, "onFadeCompleted", &[], budget)?;
                }
            }
            "onStatusChanged" | "onFadeCompleted" | "onLabel" => {
                let owner = sound.owner.clone();
                if owner == Value::NULL {
                    return Ok(Value::Void);
                }
                let extra = match operation {
                    "onLabel" => vec![("name", arg(0)?.clone())],
                    "onStatusChanged" => vec![("status", arg(0)?.clone())],
                    _ => Vec::new(),
                };
                return self.dispatch_action_event(
                    vm,
                    &owner,
                    None,
                    operation,
                    id,
                    &extra,
                    false,
                    budget,
                );
            }
            _ => {
                return Err(unsupported(format!(
                    "WaveSoundBuffer.{operation} is not implemented"
                )));
            }
        }
        Ok(Value::Void)
    }

    pub(crate) fn sound_event(
        &mut self,
        vm: &mut Vm,
        sound: &Value,
        event: &str,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<()> {
        let callback = vm.get_member(sound, &Value::string(event), false)?;
        vm.call_function(&callback, sound, args, self, budget)?;
        Ok(())
    }

    fn start_sound_fade(
        &mut self,
        id: usize,
        target: i32,
        duration: u64,
        delay: u64,
    ) -> Result<()> {
        let sound = self
            .sounds
            .get_mut(&id)
            .context("sound invalidated during fade callback")?;
        let delta = target
            .wrapping_sub(sound.volume)
            .wrapping_mul(BEAT_MS as i32)
            / duration as i32;
        // Delayed sub-beat fades (`remaining == 0`) remain pending until stopFade.
        sound.fade = Some(Fade {
            target,
            delta,
            remaining: duration / BEAT_MS,
            last: self.time_ms / BEAT_MS + delay.div_ceil(BEAT_MS),
        });
        Ok(())
    }

    pub(crate) fn sound_advance(&mut self, time_ms: u64) -> Result<()> {
        let now = time_ms / BEAT_MS;
        for sound in self.sounds.values_mut() {
            if let Some(fade) = &mut sound.fade
                && fade.remaining > 0
                && now > fade.last
            {
                let beats = now - fade.last;
                fade.last = now;
                if beats >= fade.remaining {
                    sound.volume = fade.target.clamp(0, 100_000);
                    sound.fade = None;
                    sound.fade_pending = true;
                } else {
                    fade.remaining -= beats;
                    sound.volume = (sound.volume as i128 + fade.delta as i128 * beats as i128)
                        .clamp(0, 100_000) as i32;
                }
            }
        }
        Ok(())
    }
}

impl crate::NativeClass for Sound {
    const CLASS: &'static str = "WaveSoundBuffer";
    fn constructed(&self) -> bool {
        self.constructed
    }
    fn gc_trace(&self, out: &mut Vec<Value>) {
        out.extend([self.owner.clone(), self.filters.clone()]);
        out.extend(self.flags_object.iter().cloned());
        out.extend(self.labels_object.iter().cloned());
        out.extend(self.events.iter().map(|(_, _, value)| value.clone()));
    }
}
