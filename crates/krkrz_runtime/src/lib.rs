//! Shared deterministic session services. Presentation and full Kirikiri objects remain unimplemented.

/// Extract a non-null native object id from a host call context.
pub(crate) fn native_id(context: &Value, class: &str) -> Result<usize> {
    let Value::Object(r) = context else {
        anyhow::bail!("{class} requires an object context");
    };
    r.object()
        .with_context(|| format!("{class} requires a non-null context"))
}

/// Compile-time metadata and lifecycle contract for a native TJS class instance.
pub trait NativeClass {
    const CLASS: &'static str;
    fn constructed(&self) -> bool {
        true
    }
    fn gc_trace(&self, _out: &mut Vec<Value>) {}
}

/// Type-safe store of native TJS instances keyed by object id, enforcing consistent
/// `@initialize`, `@invalidate`, lookup, construction, and GC-trace invariants.
pub struct NativeStore<T>(BTreeMap<usize, T>);

impl<T> Default for NativeStore<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}
impl<T> std::ops::Deref for NativeStore<T> {
    type Target = BTreeMap<usize, T>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl<T> std::ops::DerefMut for NativeStore<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl<'a, T> IntoIterator for &'a NativeStore<T> {
    type Item = (&'a usize, &'a T);
    type IntoIter = std::collections::btree_map::Iter<'a, usize, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}
impl<'a, T> IntoIterator for &'a mut NativeStore<T> {
    type Item = (&'a usize, &'a mut T);
    type IntoIter = std::collections::btree_map::IterMut<'a, usize, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

#[allow(dead_code)]
impl<T: NativeClass> NativeStore<T> {
    #[inline]
    pub(crate) fn id(context: &Value) -> Result<usize> {
        native_id(context, T::CLASS)
    }
    #[inline]
    pub(crate) fn require(&self, id: usize) -> Result<&T> {
        self.0
            .get(&id)
            .with_context(|| format!("context has no {} native instance", T::CLASS))
    }
    #[inline]
    pub(crate) fn require_mut(&mut self, id: usize) -> Result<&mut T> {
        self.0
            .get_mut(&id)
            .with_context(|| format!("context has no {} native instance", T::CLASS))
    }
    #[inline]
    pub(crate) fn require_ready(&self, id: usize) -> Result<&T> {
        let item = self.require(id)?;
        ensure!(item.constructed(), "{} constructor has not run", T::CLASS);
        Ok(item)
    }
    #[inline]
    pub(crate) fn require_ready_mut(&mut self, id: usize) -> Result<&mut T> {
        let item = self.require_mut(id)?;
        ensure!(item.constructed(), "{} constructor has not run", T::CLASS);
        Ok(item)
    }
    #[inline]
    pub(crate) fn lifecycle(&mut self, id: usize, op: &str) -> Option<Value>
    where
        T: Default,
    {
        match op {
            "@initialize" => {
                self.0.entry(id).or_default();
                Some(Value::Void)
            }
            "@invalidate" => {
                self.0.remove(&id);
                Some(Value::Void)
            }
            _ => None,
        }
    }
    #[inline]
    pub(crate) fn dispatch_props(
        &mut self,
        id: usize,
        op_id: u16,
        args: &[Value],
        dispatch: impl FnOnce(&mut T, u16, &[Value]) -> Result<Option<Value>>,
    ) -> Result<Option<Value>> {
        if op_id == 0 {
            return Ok(None);
        }
        dispatch(self.require_ready_mut(id)?, op_id, args)
    }
    #[inline]
    pub(crate) fn trace(&self, id: usize, out: &mut Vec<Value>) {
        if let Some(item) = self.0.get(&id) {
            item.gc_trace(out);
        }
    }
}

/// Deduct `amount` from the shared deterministic VM execution budget.
#[inline]
pub(crate) fn charge_budget(budget: &mut u64, amount: u64, label: &str) -> Result<()> {
    *budget = budget
        .checked_sub(amount)
        .ok_or_else(|| unsupported(format!("{label} execution budget exceeded")))?;
    Ok(())
}

/// Typed argument extractor for native host operations.
#[derive(Clone, Copy)]
pub(crate) struct CallArgs<'a> {
    args: &'a [Value],
    op: &'a str,
}

#[allow(dead_code)]
impl<'a> CallArgs<'a> {
    #[inline]
    pub(crate) fn new(args: &'a [Value], op: &'a str) -> Self {
        Self { args, op }
    }
    #[inline]
    pub(crate) fn get(&self, index: usize) -> Result<&'a Value> {
        self.args
            .get(index)
            .with_context(|| format!("{}: missing argument {index}", self.op))
    }
    #[inline]
    pub(crate) fn int(&self, index: usize) -> Result<i32> {
        Ok(self.get(index)?.integer()? as i32)
    }
    #[inline]
    pub(crate) fn opt_int(&self, index: usize, default: i32) -> Result<i32> {
        match self.args.get(index) {
            None | Some(Value::Void) => Ok(default),
            Some(v) => Ok(v.integer()? as i32),
        }
    }
    #[inline]
    pub(crate) fn truth(&self, index: usize) -> Result<bool> {
        self.get(index)?.truth()
    }
    #[inline]
    pub(crate) fn real(&self, index: usize) -> Result<f64> {
        self.get(index)?.real()
    }
    #[inline]
    pub(crate) fn text(&self, index: usize) -> Result<String> {
        Ok(self.get(index)?.text())
    }
}

/// Bidirectional TJS conversion for plain native struct fields.
pub(crate) trait NativePropCodec: Sized {
    fn to_tjs(&self) -> Value;
    fn from_tjs(value: &Value) -> Result<Self>;
}
impl NativePropCodec for i32 {
    fn to_tjs(&self) -> Value {
        Value::Integer((*self).into())
    }
    fn from_tjs(v: &Value) -> Result<Self> {
        Ok(v.integer()? as i32)
    }
}
impl NativePropCodec for i64 {
    fn to_tjs(&self) -> Value {
        Value::Integer(*self)
    }
    fn from_tjs(v: &Value) -> Result<Self> {
        v.integer()
    }
}
impl NativePropCodec for bool {
    fn to_tjs(&self) -> Value {
        Value::Integer(i64::from(*self))
    }
    fn from_tjs(v: &Value) -> Result<Self> {
        v.truth()
    }
}
impl NativePropCodec for String {
    fn to_tjs(&self) -> Value {
        Value::string(self)
    }
    fn from_tjs(v: &Value) -> Result<Self> {
        Ok(v.text())
    }
}
impl NativePropCodec for f32 {
    fn to_tjs(&self) -> Value {
        Value::Real((*self).into())
    }
    fn from_tjs(v: &Value) -> Result<Self> {
        Ok(v.real()? as f32)
    }
}
impl NativePropCodec for f64 {
    fn to_tjs(&self) -> Value {
        Value::Real(*self)
    }
    fn from_tjs(v: &Value) -> Result<Self> {
        v.real()
    }
}

/// Single-source-of-truth declaration for native object properties.
/// Generates both `NativeBinding::tagged_property` registration and an O(1)
/// dense `u16` `op_id` jump table (plain fields via `NativePropCodec`, plus custom hooks).
macro_rules! define_native_props {
    (
        $mod_name:ident for $ty:ty $(, with ($ctx:ident : $ctx_ty:ty))? {
            $(fields { $( $f_id:ident $(=> $field:ident $([$idx:literal])?)? ),* $(,)? })?
            $(custom {
                $(
                    $c_id:ident $(($c_name:literal))? :
                        get($get_self:ident) $get_body:expr
                        $(, set($set_self:ident, $val:ident) $set_body:expr)?;
                )*
            })?
        }
    ) => {
        pub(crate) mod $mod_name {
            use super::*;
            #[allow(unused_imports)]
            use crate::NativePropCodec as _;

            #[repr(u16)]
            #[allow(non_camel_case_types)]
            enum PropId {
                $($($f_id,)*)?
                $($($c_id,)*)?
            }

            #[allow(non_upper_case_globals, dead_code)]
            pub(crate) mod get_id {
                $($(pub const $f_id: u16 = (super::PropId::$f_id as u16) * 2 + 1;)*)?
                $($(pub const $c_id: u16 = (super::PropId::$c_id as u16) * 2 + 1;)*)?
            }

            #[allow(non_upper_case_globals, dead_code)]
            pub(crate) mod set_id {
                $($(pub const $f_id: u16 = (super::PropId::$f_id as u16) * 2 + 2;)*)?
                $($(pub const $c_id: u16 = (super::PropId::$c_id as u16) * 2 + 2;)*)?
            }

            pub(crate) fn register(binding: &mut krkrz_tjs::NativeBinding<'_>) -> Result<()> {
                $($(
                    binding.tagged_property(stringify!($f_id), Some(get_id::$f_id), Some(set_id::$f_id))?;
                )*)?
                $($(
                    let name = define_native_props!(@name $c_id $(, $c_name)?);
                    let set_op = define_native_props!(@opt_set set_id::$c_id $(, $set_body)?);
                    binding.tagged_property(name, Some(get_id::$c_id), set_op)?;
                )*)?
                Ok(())
            }

            pub(super) fn dispatch(
                target: &mut $ty,
                op_id: u16,
                $($ctx: $ctx_ty,)?
                args: &[Value],
            ) -> Result<Option<Value>> {
                match op_id {
                    $($(
                        get_id::$f_id => Ok(Some(define_native_props!(@get_field target, $f_id $(, $field $(, $idx)?)?))),
                        set_id::$f_id => {
                            let v = args.first().with_context(|| concat!(stringify!($f_id), ": missing argument 0"))?;
                            define_native_props!(@set_field target, v, $f_id $(, $field $(, $idx)?)?);
                            Ok(Some(Value::Void))
                        }
                    )*)?
                    $($(
                        get_id::$c_id => {
                            let $get_self = &*target;
                            let v: Value = $get_body;
                            Ok(Some(v))
                        }
                        $(
                            set_id::$c_id => {
                                let $set_self = target;
                                let $val = args.first().with_context(|| {
                                    concat!(stringify!($c_id), ": missing argument 0")
                                })?;
                                let (): () = $set_body;
                                Ok(Some(Value::Void))
                            }
                        )?
                    )*)?
                    _ => Ok(None),
                }
            }
        }
    };
    (@name $id:ident) => { stringify!($id) };
    (@name $id:ident, $lit:literal) => { $lit };
    (@opt_set $id:expr) => { None };
    (@opt_set $id:expr, $e:expr) => { Some($id) };
    (@get_field $t:ident, $id:ident) => { crate::NativePropCodec::to_tjs(&$t.$id) };
    (@get_field $t:ident, $id:ident, $f:ident) => { crate::NativePropCodec::to_tjs(&$t.$f) };
    (@get_field $t:ident, $id:ident, $f:ident, $i:literal) => { crate::NativePropCodec::to_tjs(&$t.$f[$i]) };
    (@set_field $t:ident, $v:ident, $id:ident) => { $t.$id = crate::NativePropCodec::from_tjs($v)?; };
    (@set_field $t:ident, $v:ident, $id:ident, $f:ident) => { $t.$f = crate::NativePropCodec::from_tjs($v)?; };
    (@set_field $t:ident, $v:ident, $id:ident, $f:ident, $i:literal) => { $t.$f[$i] = crate::NativePropCodec::from_tjs($v)?; };
}

mod alpha_movie;
mod app_lock;
mod async_trigger;
pub mod audio;
mod audio_mixer;
mod continuous;
mod csv;
mod cursor;
pub mod dialog;
pub mod display;
mod draw_device;
mod fftgraph;
pub mod file_dialog;
mod font;
pub mod fonts;
pub mod gamepad;
mod get_sample;
pub mod graphics;
pub mod inform;
mod kag_parser;
mod layer;
mod layer_draw;
mod menu;
mod motion;
mod phase_vocoder;
mod plugins;
mod psb_file;
mod save_storage;
pub mod scheduler;
mod shell_execute;
mod sound;
mod sound_flags;
mod sound_options;
mod sound_stream;
mod storage_cd;
mod text_render;
mod timer;
mod video_overlay;
pub mod window;
mod window_ex;
pub mod window_modal;
use anyhow::{Context, Result, ensure};
use krkrz_assets::{cipher::Cipher, storage::Storage, text};
use krkrz_core::{Limits, save_directory};
use krkrz_tjs::{
    Host, HostCall, HostTag, Instruction, Value, Vm, compile_with_preprocessor, unsupported,
};
pub use layer::WindowFrameState;
pub use layer::input::InputEvent;
pub use menu::{MenuAppearance, MenuBitmap};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
pub use window_ex::SystemMenuItem;

macro_rules! native_domains {
    ($($variant:ident = $id:literal),* $(,)?) => {
        /// Exhaustive native host domain tag for O(1) method dispatch and targeted GC tracing.
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum NativeDomain {
            $($variant = $id,)*
        }

        impl NativeDomain {
            #[inline]
            pub(crate) const fn tag(self) -> HostTag {
                HostTag::pack(self as u8, 0)
            }

            #[inline]
            pub(crate) fn from_tag(tag: HostTag) -> Option<Self> {
                match tag.domain() {
                    $($id => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

native_domains! {
    Global = 1, Debug = 2, Console = 3, System = 4, Scripts = 5, Storages = 6,
    Plugins = 7, Window = 8, Layer = 9, Font = 10, Timer = 11, AsyncTrigger = 12,
    KagParser = 13, WaveSoundBuffer = 14, WaveFlags = 15, PhaseVocoder = 16,
    VideoOverlay = 17, BasicDrawDevice = 18, MenuItem = 19, WindowEx = 20,
    AlphaMovie = 21, GdiPlus = 22, TextRenderBase = 23, Dialog = 24,
    PsbFile = 25, Motion = 26, CsvParser = 27,
}
#[derive(Clone, Debug, Serialize)]
pub struct TraceEvent {
    pub time_ms: u64,
    pub storage: String,
    pub line: usize,
    pub column: usize,
    pub operation: String,
}
pub struct Services {
    pub storage: Storage,
    pub save_dir: PathBuf,
    pub time_ms: u64,
    /// Unix wall-clock origin; replay hosts can set a recorded value before startup.
    pub epoch_ms: i64,
    pub trace: Vec<TraceEvent>,
    pub messages: Vec<String>,
    pub trace_enabled: bool,
    /// A synchronous script exit request. Hosts return this process status.
    pub exit_code: Option<i32>,
    pub windows: NativeStore<window::WindowState>,
    main_window: Option<usize>,
    input_dispatch_depth: u32,
    draw_devices: draw_device::Devices,
    debug_console: Value,
    /// The headless display size. A native host replaces it before startup.
    pub screen_size: (u32, u32),
    displays: Vec<display::Monitor>,
    pub image_cache: graphics::ImageCache,
    pub fonts: fonts::FontBook,
    app_locks: app_lock::AppLocks,
    file_dialogs: file_dialog::State,
    inform: inform::State,
    shell_execute: shell_execute::State,
    async_triggers: async_trigger::State,
    continuous_handlers: Vec<Option<Value>>,
    events: scheduler::EventQueue,
    timers: NativeStore<timer::Timer>,
    layers: NativeStore<layer::Layer>,
    layer_managers: BTreeMap<usize, layer::Manager>,
    font_objects: NativeStore<font::Font>,
    cursors: cursor::Cursors,
    kag_parsers: NativeStore<std::rc::Rc<std::cell::RefCell<kag_parser::Parser>>>,
    csv_parsers: NativeStore<csv::Parser>,
    sounds: NativeStore<sound::Sound>,
    wave_flags_class: Value,
    wave_flags: NativeStore<sound_flags::WaveFlags>,
    vocoders: NativeStore<phase_vocoder::Settings>,
    videos: NativeStore<video_overlay::Video>,
    psb_files: NativeStore<Option<psb_file::File>>,
    text_renderers: NativeStore<text_render::Renderer>,
    layer_draw: layer_draw::State,
    menus: menu::State,
    motion: motion::State,
    dialogs: dialog::State,
    sound_options: Option<Vec<u8>>,
    window_ex: window_ex::State,
    modal_windows: window_modal::State,
    alpha_movies: NativeStore<alpha_movie::Player>,
    alpha_movie_links: BTreeSet<String>,
    sound_global_volume: i32,
    sound_focus_mode: i32,
    sample_plugin: get_sample::State,
    fftgraph: fftgraph::State,
    pub arguments: BTreeMap<String, String>,
    loaded_plugins: BTreeSet<String>,
    plugin_names: Vec<String>,
    depth: usize,
}
pub(crate) enum StorageLocation<'a> {
    Selected(&'a Path),
    Save(PathBuf),
    Project,
}

impl Services {
    pub(crate) fn locate_storage(&self, name: &str) -> StorageLocation<'_> {
        if let Some(path) = self.selected_file(name) {
            return StorageLocation::Selected(path);
        }
        if let Ok(path) = save_storage::path(&self.storage.project, &self.save_dir, name)
            && path.is_file()
        {
            return StorageLocation::Save(path);
        }
        StorageLocation::Project
    }

    pub(crate) fn dispatch_action_event(
        &mut self,
        vm: &mut Vm,
        owner: &Value,
        action_name: Option<&Value>,
        event_type: &str,
        target_id: usize,
        extra: &[(&str, Value)],
        use_property: bool,
        budget: &mut u64,
    ) -> Result<Value> {
        if !matches!(owner, Value::Object(r) if r.object().is_some()) {
            return Ok(Value::Void);
        }
        let callback = match action_name {
            Some(Value::String(s)) if s.is_empty() => owner.clone(),
            name => {
                let key = name.cloned().unwrap_or_else(|| Value::string("action"));
                if use_property {
                    vm.get_property(owner, &key, true, false, self, budget)?
                } else {
                    vm.get_member(owner, &key, true)?
                }
            }
        };
        if matches!(callback, Value::Void) {
            return Ok(Value::Void);
        }
        let event = vm.new_dictionary()?;
        vm.set_member(&event, &Value::string("type"), Value::string(event_type))?;
        vm.set_member(
            &event,
            &Value::string("target"),
            Value::bound_object(target_id),
        )?;
        for (k, v) in extra {
            vm.set_member(&event, &Value::string(k), v.clone())?;
        }
        vm.call_function(&callback, owner, &[event], self, budget)
    }

    fn read_storage(&mut self, name: &str) -> Result<Vec<u8>> {
        match self.locate_storage(name) {
            StorageLocation::Selected(path) => {
                ensure!(path.canonicalize()? == path, "selected file path changed");
                ensure!(
                    path.metadata()?.len() <= 512 << 20,
                    "selected file exceeds size limit"
                );
                Ok(std::fs::read(path)?)
            }
            StorageLocation::Save(path) => {
                ensure!(
                    path.metadata()?.len() <= 512 << 20,
                    "save resource exceeds size limit"
                );
                Ok(std::fs::read(path)?)
            }
            StorageLocation::Project => Ok(self.storage.read(name)?.to_vec()),
        }
    }
    fn script(
        &mut self,
        vm: &mut Vm,
        name: &str,
        context: &Value,
        expression: bool,
        mode: &str,
        budget: &mut u64,
    ) -> Result<Value> {
        if self.depth >= 128 {
            return Err(unsupported("script call stack depth exceeded"));
        }
        let bytes = self.read_storage(name)?;
        let (mode, offset) = save_storage::offset_mode(mode)?;
        if !mode.is_empty() {
            return Err(unsupported("unsupported script storage read mode"));
        }
        let bytes = bytes
            .get(offset.unwrap_or(0)..)
            .context("script read offset exceeds file size")?;
        if bytes.starts_with(b"TJS2") {
            return Err(unsupported(format!(
                "{name}: compiled TJS2 bytecode execution is not implemented"
            )));
        }
        let source = text::decode(bytes).with_context(|| format!("decode {name}"))?;
        let program = compile_with_preprocessor(name, &source, expression, &mut vm.preprocessor)?;
        self.depth += 1;
        let result = vm.execute_in_context(&program, context, self, budget);
        self.depth -= 1;
        result
    }
}
impl Host for Services {
    fn gc_roots(&self, roots: &mut Vec<Value>) {
        // Native window lists and mainWindow are weak references in Kirikiri.
        // An embedding host must explicitly retain any window handles it owns.
        roots.push(self.debug_console.clone());
        roots.extend(self.continuous_handlers.iter().flatten().cloned());
        roots.extend(self.draw_devices.class.iter().cloned());
        roots.push(self.wave_flags_class.clone());
        self.events.gc_roots(roots);
        self.menus.gc_roots(roots);
        self.layer_draw.gc_roots(roots);
    }

    fn gc_trace(&self, id: usize, tag: HostTag, edges: &mut Vec<Value>) {
        match NativeDomain::from_tag(tag) {
            Some(NativeDomain::Window) => {
                if self.windows.contains_key(&id) {
                    self.windows.trace(id, edges);
                    self.layer_manager_gc_trace(id, edges);
                }
                self.window_ex.gc_trace(id, edges);
                self.menus.gc_trace_window(id, edges);
            }
            Some(NativeDomain::Layer) => {
                if self.layers.contains_key(&id) {
                    self.layers.trace(id, edges);
                    self.layer_shared_manager_gc_trace(id, edges);
                }
            }
            Some(NativeDomain::Timer) => self.timers.trace(id, edges),
            Some(NativeDomain::KagParser) => self.kag_parsers.trace(id, edges),
            Some(NativeDomain::WaveSoundBuffer) => self.sounds.trace(id, edges),
            Some(NativeDomain::VideoOverlay) => self.videos.trace(id, edges),
            Some(NativeDomain::TextRenderBase) => self.text_renderers.trace(id, edges),
            Some(NativeDomain::WaveFlags) => self.wave_flags.trace(id, edges),
            Some(NativeDomain::AsyncTrigger) => self.async_triggers.gc_trace(id, edges),
            Some(NativeDomain::MenuItem) => self.menus.gc_trace_item(id, edges),
            Some(NativeDomain::Dialog) => self.dialogs.gc_trace(id, edges),
            Some(NativeDomain::Motion) => self.motion.gc_trace(id, edges),
            _ => {}
        }
    }

    fn trace_enabled(&self) -> bool {
        self.trace_enabled
    }

    fn unix_time_ms(&self) -> i64 {
        self.epoch_ms
            .saturating_add(self.time_ms.min(i64::MAX as u64) as i64)
    }

    fn call(&mut self, vm: &mut Vm, call: HostCall<'_>, budget: &mut u64) -> Result<Value> {
        let HostCall {
            tag,
            name,
            context,
            args,
            result_needed,
        } = call;
        let op_id = tag.op();
        match NativeDomain::from_tag(tag) {
            Some(NativeDomain::Layer) => self.layer_call(vm, op_id, name, context, args, budget),
            Some(NativeDomain::Window) => self.window_call(vm, op_id, name, context, args, budget),
            Some(NativeDomain::Font) => self.font_call(op_id, name, context, args, budget),
            Some(NativeDomain::Timer) => self.timer_call(vm, name, context, args, budget),
            Some(NativeDomain::AsyncTrigger) => self.async_call(vm, name, context, args, budget),
            Some(NativeDomain::KagParser) => self.kag_call(vm, op_id, name, context, args, budget),
            Some(NativeDomain::WaveSoundBuffer) => {
                if op_id == 0 && name == "getSample" {
                    self.sample_call(vm, name, context, args, budget, result_needed)
                } else {
                    self.sound_call(vm, op_id, name, context, args, budget)
                }
            }
            Some(NativeDomain::WaveFlags) => self.wave_flags_call(name, context, args),
            Some(NativeDomain::PhaseVocoder) => self.vocoder_call(op_id, name, context, args),
            Some(NativeDomain::VideoOverlay) => self.video_call(vm, name, context, args, budget),
            Some(NativeDomain::BasicDrawDevice) => self.draw_device_call(name, context, args),
            Some(NativeDomain::MenuItem) => self.menu_call(vm, op_id, name, context, args, budget),
            Some(NativeDomain::WindowEx) => self.window_ex_call(vm, name, context, args, budget),
            Some(NativeDomain::AlphaMovie) => {
                self.alpha_movie_call(op_id, name, context, args, budget)
            }
            Some(NativeDomain::GdiPlus) => self.layer_draw_call(vm, name, context, args, budget),
            Some(NativeDomain::TextRenderBase) => {
                self.text_render_call(vm, name, context, args, budget)
            }
            Some(NativeDomain::Dialog) => self.dialog_call(vm, name, context, args, budget),
            Some(NativeDomain::PsbFile) => self.psb_call(vm, name, context, args, budget),
            Some(NativeDomain::Motion) => self.motion_call(vm, op_id, name, context, args, budget),
            Some(NativeDomain::CsvParser) => self.csv_call(vm, name, context, args, budget),
            Some(NativeDomain::System) => self.system_call(vm, name, args, budget),
            Some(NativeDomain::Scripts) => self.scripts_call(vm, name, args, result_needed, budget),
            Some(NativeDomain::Storages) => self.storages_call(vm, name, args, budget),
            Some(NativeDomain::Plugins) => match name {
                "link" => {
                    let spelling = args
                        .first()
                        .context("Plugins.link: missing argument 0")?
                        .unary("string")?
                        .text();
                    self.plugins_link(vm, spelling, budget)
                }
                "getList" => vm
                    .new_native_array(self.plugin_names.iter().map(|s| Value::string(s)).collect()),
                _ => Err(unsupported(format!(
                    "unsupported Kirikiri native operation: Plugins.{name}"
                ))),
            },
            Some(NativeDomain::Debug) => match name {
                "message" | "notice" => {
                    self.messages
                        .push(args.iter().map(Value::text).collect::<Vec<_>>().join(" "));
                    Ok(Value::Void)
                }
                "get:console" => Ok(self.debug_console.clone()),
                _ => Err(unsupported(format!(
                    "unsupported Kirikiri native operation: Debug.{name}"
                ))),
            },
            Some(NativeDomain::Console) => match name {
                // There is no separate native console window on this host.
                "get:visible" => Ok(Value::Integer(0)),
                "set:visible" => {
                    args.first()
                        .context("Console.visible: missing argument 0")?
                        .truth()?;
                    Ok(Value::Void)
                }
                "@initialize" | "@invalidate" | "Console" | "finalize" => Ok(Value::Void),
                _ => Err(unsupported(format!(
                    "unsupported Kirikiri native operation: Console.{name}"
                ))),
            },
            Some(NativeDomain::Global) => match name {
                "layeredwindow" => self.layered_window(args, budget),
                "drawFFTGraph" => self.draw_fft_graph(vm, args, budget),
                "ktSndOptDlg_Init" | "ktSndOptDlg_GetState" | "ktSndOptDlg_Final" => {
                    self.sound_options_call(name, args)
                }
                _ => Err(unsupported(format!(
                    "unsupported Kirikiri native operation: {name}"
                ))),
            },
            None => self.text_stream_or_unsupported(name, args),
        }
    }

    fn trace(&mut self, instruction: &Instruction) -> Result<()> {
        if self.trace_enabled {
            ensure!(self.trace.len() < 1_000_000, "trace event limit exceeded");
            self.trace.push(TraceEvent {
                time_ms: self.time_ms,
                storage: instruction.location.storage.clone(),
                line: instruction.location.line,
                column: instruction.location.column,
                operation: format!("{:?}", instruction.op),
            });
        }
        Ok(())
    }
}

impl Services {
    fn text_stream_or_unsupported(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("{name}: missing argument {i}"))
        };
        match name {
            "TextStream.read" => {
                let bytes = self.read_storage(&arg(0)?.text())?;
                let (mode, offset) = save_storage::offset_mode(&arg(1)?.text())?;
                if !mode.is_empty() {
                    return Err(unsupported("unsupported text read mode"));
                }
                Ok(Value::from_utf16(text::decode_units(
                    bytes
                        .get(offset.unwrap_or(0)..)
                        .context("text read offset exceeds file size")?,
                )?))
            }
            "TextStream.write" | "TextStream.writePlugin" => {
                let Value::String(units) = arg(1)? else {
                    anyhow::bail!("text writer requires a string");
                };
                let path = self.write_storage_path(&arg(0)?.text())?;
                let (bytes, offset) = if name == "TextStream.write" {
                    let (mode, offset) = save_storage::offset_mode(&arg(2)?.text())?;
                    (text::encode_units(units, &mode)?, offset)
                } else {
                    let string = String::from_utf16(units)?;
                    let bytes = if arg(2)?.text() == "utf8" {
                        string.into_bytes()
                    } else {
                        let (bytes, _, errors) = encoding_rs::SHIFT_JIS.encode(&string);
                        if errors {
                            return Err(unsupported(
                                "saveStruct CP932 fallback escaping is not implemented",
                            ));
                        }
                        bytes.into_owned()
                    };
                    (bytes, None)
                };
                save_storage::write(&path, &bytes, offset)?;
                Ok(Value::Void)
            }
            _ => Err(unsupported(format!(
                "unsupported Kirikiri native operation: {name}"
            ))),
        }
    }

    fn system_call(
        &mut self,
        vm: &mut Vm,
        name: &str,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("System.{name}: missing argument {i}"))
        };
        match name {
            "exit" => {
                let code = args.first().map(Value::integer).transpose()?.unwrap_or(0) as i32;
                self.exit_code = Some(code);
                Err(anyhow::Error::new(krkrz_tjs::VmExit(code)))
            }
            "get:personalPath" | "get:appDataPath" => {
                let directory = if name == "get:personalPath" {
                    save_storage::UserDirectory::Personal
                } else {
                    save_storage::UserDirectory::AppData
                };
                Ok(Value::string(
                    &directory.storage_path(&self.storage.project),
                ))
            }
            "getKeyState" => {
                let key = args
                    .first()
                    .context("getKeyState requires a key")?
                    .integer()? as u32;
                let current = args.get(1).map(Value::truth).transpose()?.unwrap_or(true);
                let mut pressed = false;
                for window in self.windows.values_mut() {
                    pressed |= if key == gamepad::ANY_KEY_CODE {
                        let is_pad = |code: &u32| gamepad::PadKey::from_key_code(*code).is_some();
                        if current {
                            window.input.keys.iter().any(is_pad)
                        } else {
                            let recent = window.input.pressed.iter().any(is_pad);
                            window.input.pressed.retain(|code| !is_pad(code));
                            recent
                        }
                    } else if gamepad::PadKey::from_key_code(key).is_some() && current {
                        window.input.keys.contains(&key)
                    } else {
                        let recent = window.input.pressed.remove(&key);
                        if current {
                            window.input.keys.contains(&key)
                        } else {
                            recent
                        }
                    };
                }
                Ok(Value::Integer(pressed.into()))
            }
            "getTickCount" => Ok(Value::Integer(self.time_ms as i64)),
            "createUUID" => Ok(Value::string(
                &uuid::Uuid::new_v4().hyphenated().to_string(),
            )),
            "touchImages" => self.touch_images(vm, args, budget),
            "clearGraphicCache" => {
                self.image_cache.clear();
                Ok(Value::Void)
            }
            "addContinuousHandler" | "removeContinuousHandler" => {
                let handler = arg(0)?;
                ensure!(
                    matches!(handler, Value::Object(_)),
                    "continuous handler must be an Object"
                );
                let index = self
                    .continuous_handlers
                    .iter()
                    .position(|h| h.as_ref() == Some(handler));
                if name == "addContinuousHandler" {
                    if index.is_none() && handler != &Value::NULL {
                        ensure!(
                            self.continuous_handlers.len() < 100_000,
                            "continuous handler limit exceeded"
                        );
                        self.continuous_handlers.push(Some(handler.clone()));
                    }
                } else if let Some(index) = index {
                    self.continuous_handlers[index] = None;
                }
                Ok(Value::Void)
            }
            "readRegValue" => {
                arg(0)?.unary("string")?;
                // The Linux host has no Windows registry. Kirikiri SDL2 likewise
                // reports a missing value, allowing scripts to use their defaults.
                Ok(Value::Void)
            }
            "get:screenWidth" => Ok(Value::Integer(self.application_display().bounds[2].into())),
            "get:screenHeight" => Ok(Value::Integer(self.application_display().bounds[3].into())),
            "get:desktopLeft" => Ok(Value::Integer(self.desktop_bounds()[0].into())),
            "get:desktopTop" => Ok(Value::Integer(self.desktop_bounds()[1].into())),
            "get:desktopWidth" => Ok(Value::Integer(self.desktop_bounds()[2].into())),
            "get:desktopHeight" => Ok(Value::Integer(self.desktop_bounds()[3].into())),
            "addFont" => {
                let name = arg(0)?.text();
                if self.storage.resolve(&name).is_err() {
                    return Ok(Value::Void);
                }
                let data = self.read_storage(&name)?;
                self.fonts.add(data)?;
                // PackinOne's installed addFont wrapper discards the count.
                Ok(Value::Void)
            }
            "createAppLock" => Ok(Value::Integer(
                self.app_locks.acquire(&arg(0)?.text())?.into(),
            )),
            "shellExecute" => {
                let target = arg(0)?.text();
                let parameters = args.get(1).map(Value::text).unwrap_or_default();
                Ok(Value::Integer(
                    self.shell_execute(&target, &parameters).into(),
                ))
            }
            "inform" => self.system_inform(vm, args, budget),
            "get:graphicCacheLimit" => Ok(Value::Integer(self.image_cache.limit() as i64)),
            "set:graphicCacheLimit" => {
                self.image_cache.set_limit(arg(0)?.integer()?);
                Ok(Value::Void)
            }
            "getArgument" => Ok(self
                .arguments
                .get(&arg(0)?.text())
                .map(|v| Value::string(v))
                .unwrap_or(Value::Void)),
            "setArgument" => {
                let name = arg(0)?.unary("string")?.text();
                let value = arg(1)?.unary("string")?.text();
                self.arguments.insert(name, value);
                Ok(Value::Void)
            }
            "doCompact" => {
                let level = match args.first() {
                    None | Some(Value::Void) => 100,
                    Some(value) => value.integer()? as i32,
                };
                if level >= 10 {
                    for archive in &mut self.storage.archives {
                        archive.clear_cache();
                    }
                }
                if level >= 15 {
                    self.image_cache.clear();
                }
                Ok(Value::Void)
            }
            _ => Err(unsupported(format!(
                "unsupported Kirikiri native operation: System.{name}"
            ))),
        }
    }

    pub(crate) fn scripts_call(
        &mut self,
        vm: &mut Vm,
        name: &str,
        args: &[Value],
        result_needed: bool,
        budget: &mut u64,
    ) -> Result<Value> {
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("Scripts.{name}: missing argument {i}"))
        };
        match name {
            "setCallMissing" => {
                vm.set_call_missing(arg(0)?)?;
                Ok(Value::Void)
            }
            "getClassNames" => vm.class_names(arg(0)?),
            "getTraceString" => {
                let limit = args
                    .first()
                    .filter(|v| !matches!(v, Value::Void))
                    .map(Value::integer)
                    .transpose()?
                    .unwrap_or(0);
                let limit = if limit < 0 {
                    1
                } else {
                    usize::try_from(limit).unwrap_or(usize::MAX)
                };
                Ok(Value::string(&vm.stack_trace(limit)))
            }
            "execStorage" | "evalStorage" => {
                let context = script_context(args.get(2));
                self.script(
                    vm,
                    &arg(0)?.text(),
                    &context,
                    name == "evalStorage" && result_needed,
                    &args.get(1).map(Value::text).unwrap_or_default(),
                    budget,
                )
            }
            "exec" | "eval" => {
                let offset = args.get(2).map(Value::integer).transpose()?.unwrap_or(0);
                if !(0..=1_000_000).contains(&offset) {
                    return Err(unsupported("script line offset outside supported range"));
                }
                let source = "\n".repeat(offset as usize) + &arg(0)?.text();
                let storage = args
                    .get(1)
                    .filter(|v| !matches!(v, Value::Void))
                    .map(Value::text)
                    .unwrap_or_else(|| {
                        if name == "eval" {
                            "<eval>".into()
                        } else {
                            "<exec>".into()
                        }
                    });
                let program =
                    vm.compile_cached(&storage, &source, name == "eval" && result_needed)?;
                if self.depth >= 128 {
                    return Err(unsupported("dynamic script call depth exceeded"));
                }
                self.depth += 1;
                let result =
                    vm.execute_in_context(&program, &script_context(args.get(3)), self, budget);
                self.depth -= 1;
                result
            }
            _ => Err(unsupported(format!(
                "unsupported Kirikiri native operation: Scripts.{name}"
            ))),
        }
    }

    fn storages_call(
        &mut self,
        vm: &mut Vm,
        name: &str,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let arg = |i: usize| {
            args.get(i)
                .with_context(|| format!("Storages.{name}: missing argument {i}"))
        };
        match name {
            "selectFile" => self.select_file(vm, arg(0)?, budget),
            "addAutoPath" => {
                self.storage.add_search_path(&arg(0)?.text())?;
                Ok(Value::Void)
            }
            "isExistentStorage" => {
                let name = arg(0)?.text();
                let exists = match self.locate_storage(&name) {
                    StorageLocation::Selected(path) => path.is_file(),
                    StorageLocation::Save(_) => true,
                    StorageLocation::Project => self.storage.resolve(&name).is_ok(),
                };
                Ok(Value::Integer(i64::from(exists)))
            }
            "extractStorageName" | "extractStoragePath" | "extractStorageExt"
            | "chopStorageExt" => {
                let path = arg(0)?.text().replace('\\', "/");
                let begin = path.rfind(['/', '>']).map_or(0, |i| i + 1);
                let dot = path[begin..].rfind('.').map(|i| i + begin);
                let result = match name {
                    "extractStorageName" => &path[begin..],
                    "extractStoragePath" => &path[..begin],
                    "extractStorageExt" => dot.map_or("", |i| &path[i..]),
                    _ => dot.map_or(path.as_str(), |i| &path[..i]),
                };
                Ok(Value::string(result))
            }
            "getPlacedPath" => {
                let name = arg(0)?.text();
                let placed = match self.locate_storage(&name) {
                    StorageLocation::Selected(path) => format!("file://.{}", path.display()),
                    StorageLocation::Save(path) => path.to_string_lossy().into_owned(),
                    StorageLocation::Project => self.storage.placed_path(&name).unwrap_or_default(),
                };
                Ok(Value::string(&placed))
            }
            "getFullPath" => Ok(Value::string(&self.storage.full_path(&arg(0)?.text())?)),
            "getLocalName" => Ok(Value::string(&self.storage.local_name(&arg(0)?.text())?)),
            "searchCD" => Ok(Value::string(&storage_cd::search_cd(&arg(0)?.text()))),
            _ => Err(unsupported(format!(
                "unsupported Kirikiri native operation: Storages.{name}"
            ))),
        }
    }
}
pub struct Session {
    pub vm: Vm,
    pub services: Services,
    pub budget: u64,
    audio_output: Vec<f32>,
}
impl Session {
    /// Collect at a host boundary, preserving every Value retained by the caller.
    /// Native state and script globals are traced automatically.
    pub fn collect_garbage(&mut self, roots: &[Value]) -> Result<usize> {
        self.vm
            .collect_garbage(&mut self.services, roots, &mut self.budget)
    }

    pub fn open(
        project: &Path,
        save_dir: Option<&Path>,
        cipher: Option<Cipher>,
        budget: u64,
    ) -> Result<Self> {
        let storage = Storage::open(project, cipher, Limits::default())?;
        Self::from_storage(storage, save_dir, None, budget)
    }

    /// Start a runtime from a configured archive set. Encryption and executable
    /// selection belong to the caller, not to game-specific script behavior.
    pub fn from_storage(
        storage: Storage,
        save_dir: Option<&Path>,
        executable: Option<&Path>,
        budget: u64,
    ) -> Result<Self> {
        let save_dir = save_directory(&storage.project, save_dir)?;
        let executable = krkrz_core::project_executable(&storage.project, executable)?
            .unwrap_or_else(|| storage.project.join("krkrz_engine"));
        let version = krkrz_assets::pe_version::read(&executable).unwrap_or([1, 2, 0, 3]);
        let version = version.map(|part| part.to_string()).join(".");
        let mut vm = Vm::default();
        vm.preprocessor.set("kirikiriz", 1);
        let constants = krkrz_tjs::compile(
            "<core constants>",
            include_str!("../data/core_constants.tjs"),
        )?;
        // Trusted, fixed bootstrap data has its own bounded initialization
        // budget. User scripts retain the full caller-supplied budget.
        vm.execute(&constants, &mut (), &mut 100_000)?;
        window::register(&mut vm)?;
        // Kirikiri 2 exposes MenuItem and Window.menu without loading menu.dll.
        // Keep that core surface available to legacy KAG scripts as well.
        let menus = menu::register(&mut vm)?;
        // Legacy plugins extend Pad even when the game never opens an editor.
        // Constructing a Pad remains explicitly unsupported by this host.
        let pad = vm
            .new_class("Pad", HostTag::NONE, "Pad.@initialize", "Pad.@invalidate")?
            .value();
        vm.set_global("Pad", pad);
        let debug_console = {
            let mut binding = vm.new_class(
                "Console",
                NativeDomain::Console.tag(),
                "@initialize",
                "@invalidate",
            )?;
            binding
                .static_rw_properties(&["visible"])?
                .methods(&["Console", "finalize"])?;
            binding.value()
        };
        vm.bind_namespace("Debug", NativeDomain::Debug.tag())?
            .ro_properties(&["console"])?
            .methods(&["message", "notice"])?;
        kag_parser::register(&mut vm)?;
        let draw_device_class = draw_device::register(&mut vm)?;
        async_trigger::register(&mut vm)?;
        timer::register(&mut vm)?;
        layer::register(&mut vm)?;
        font::register(&mut vm)?;
        sound::register(&mut vm)?;
        let wave_flags_class = sound_flags::register(&mut vm)?;
        phase_vocoder::register(&mut vm)?;
        video_overlay::register(&mut vm)?;
        let system = {
            let mut binding = vm.bind_namespace("System", NativeDomain::System.tag())?;
            binding
                .ro_properties(&[
                    "screenWidth",
                    "screenHeight",
                    "desktopLeft",
                    "desktopTop",
                    "desktopWidth",
                    "desktopHeight",
                    "personalPath",
                    "appDataPath",
                ])?
                .rw_properties(&["graphicCacheLimit"])?
                .methods(&[
                    "getTickCount",
                    "exit",
                    "createUUID",
                    "touchImages",
                    "clearGraphicCache",
                    "getKeyState",
                    "addContinuousHandler",
                    "removeContinuousHandler",
                    "readRegValue",
                    "createAppLock",
                    "shellExecute",
                    "inform",
                    "getArgument",
                    "setArgument",
                    "doCompact",
                ])?;
            binding.value()
        };
        for (key, value) in [
            ("exePath", format!("{}/", storage.project.display())),
            ("exeName", executable.display().to_string()),
            ("title", "krkrz_rs".into()),
            ("osName", std::env::consts::OS.into()),
            ("platformName", std::env::consts::OS.into()),
            (
                "versionInformation",
                format!("吉里吉里[きりきり] Z 実行コア/{version} (krkrz_rs)"),
            ),
            ("versionString", version),
            ("dataPath", format!("file://.{}/", save_dir.display())),
        ] {
            vm.set_member(&system, &Value::string(key), Value::string(&value))?;
        }
        vm.bind_namespace("Scripts", NativeDomain::Scripts.tag())?
            .methods(&[
                "execStorage",
                "evalStorage",
                "getTraceString",
                "exec",
                "eval",
                "getClassNames",
                "setCallMissing",
            ])?;
        vm.bind_namespace("Storages", NativeDomain::Storages.tag())?
            .methods(&[
                "addAutoPath",
                "selectFile",
                "isExistentStorage",
                "getPlacedPath",
                "getFullPath",
                "getLocalName",
                "searchCD",
                "extractStorageName",
                "extractStoragePath",
                "extractStorageExt",
                "chopStorageExt",
            ])?;
        vm.bind_namespace("Plugins", NativeDomain::Plugins.tag())?
            .methods(&["link", "getList"])?;
        Ok(Self {
            vm,
            services: Services {
                storage,
                save_dir,
                time_ms: 0,
                epoch_ms: <() as Host>::unix_time_ms(&()),
                trace: vec![],
                messages: vec![],
                trace_enabled: false,
                exit_code: None,
                windows: NativeStore::default(),
                main_window: None,
                input_dispatch_depth: 0,
                draw_devices: draw_device::Devices::new(draw_device_class),
                debug_console,
                screen_size: (1280, 720),
                displays: Vec::new(),
                image_cache: graphics::ImageCache::new(graphics::automatic_limit()),
                app_locks: app_lock::AppLocks::default(),
                file_dialogs: file_dialog::State::default(),
                inform: inform::State::default(),
                shell_execute: shell_execute::State::default(),
                async_triggers: async_trigger::State::default(),
                continuous_handlers: Vec::new(),
                events: scheduler::EventQueue::default(),
                timers: NativeStore::default(),
                layers: NativeStore::default(),
                layer_managers: BTreeMap::new(),
                font_objects: NativeStore::default(),
                cursors: cursor::Cursors::default(),
                kag_parsers: NativeStore::default(),
                fonts: fonts::FontBook::with_system_fallback(),
                csv_parsers: NativeStore::default(),
                sounds: NativeStore::default(),
                wave_flags_class,
                wave_flags: NativeStore::default(),
                vocoders: NativeStore::default(),
                videos: NativeStore::default(),
                psb_files: NativeStore::default(),
                text_renderers: NativeStore::default(),
                layer_draw: layer_draw::State::default(),
                motion: motion::State::default(),
                menus,
                dialogs: dialog::State::default(),
                sound_options: None,
                window_ex: window_ex::State::default(),
                modal_windows: window_modal::State::default(),
                alpha_movies: NativeStore::default(),
                alpha_movie_links: BTreeSet::new(),
                sound_global_volume: 100_000,
                sound_focus_mode: 0,
                sample_plugin: get_sample::State::default(),
                fftgraph: fftgraph::State::default(),
                arguments: BTreeMap::from([("-debugwin".into(), "no".into())]),
                loaded_plugins: BTreeSet::new(),
                plugin_names: Vec::new(),
                depth: 0,
            },
            budget,
            audio_output: Vec::new(),
        })
    }
    pub fn startup(&mut self) -> Result<Value> {
        self.execute_storage("startup.tjs")
    }
    pub fn execute_storage(&mut self, name: &str) -> Result<Value> {
        self.services.script(
            &mut self.vm,
            name,
            &Value::object(0),
            false,
            "",
            &mut self.budget,
        )
    }
    pub fn evaluate(&mut self, source: &str) -> Result<Value> {
        let p = compile_with_preprocessor("<tool>", source, true, &mut self.vm.preprocessor)?;
        self.vm.execute(&p, &mut self.services, &mut self.budget)
    }
    pub fn advance_clock(&mut self, time_ms: u64) -> Result<()> {
        ensure!(
            time_ms >= self.services.time_ms,
            "session clock cannot move backwards"
        );
        self.services.advance_timers(time_ms)?;
        self.services.sound_advance(time_ms)?;
        self.services.video_advance(time_ms)?;
        self.services.time_ms = time_ms;
        self.dispatch_window_commands()?;
        self.dispatch_events()?;
        Ok(())
    }
    /// Advance one host tick, deliver queued callbacks, and prepare live window
    /// surfaces. Native presentation and headless inspection use the same path.
    pub fn tick(&mut self, time_ms: u64) -> Result<()> {
        self.tick_with_frame_sink(time_ms, |_, _| {})
    }

    /// Advance a tick and deliver surfaces already composed for transitions.
    /// A presenting host must use these frames instead of completing those
    /// windows again. Completion callbacks may have changed the next frame.
    /// Windows without transitions still use normal frame change detection.
    pub fn tick_with_frame_sink(
        &mut self,
        time_ms: u64,
        mut frame: impl FnMut(usize, krkrz_assets::media::Image),
    ) -> Result<()> {
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or_else(|| unsupported("host tick execution budget exceeded"))?;
        self.mix_clock_audio(time_ms)?;
        self.advance_clock(time_ms)?;
        self.dispatch_continuous()?;
        self.dispatch_layer_transitions()?;
        if self.services.events.exclusive_posted() {
            return Ok(());
        }
        let windows: Vec<_> = self.services.windows.keys().copied().collect();
        for id in windows {
            if self
                .services
                .windows
                .get(&id)
                .is_some_and(|w| w.constructed && w.visible && !w.minimized)
            {
                self.prepare_window_paint(&Value::object(id))?;
                if let Some(image) = self.complete_window_transitions(id)? {
                    frame(id, image);
                }
            }
        }
        Ok(())
    }
    /// Deliver one pending batch. Events posted by callbacks wait for the next
    /// batch, preventing native recursion and preserving the shared VM budget.
    pub fn dispatch_events(&mut self) -> Result<()> {
        self.dispatch_video_events()?;
        let through = self.services.events.begin_batch();
        self.services
            .dispatch_async(&mut self.vm, through, 1, &mut self.budget)?;
        if self.services.events.exclusive_posted() {
            return Ok(());
        }
        let pending_menus = std::mem::take(&mut self.services.menus.pending);
        let pending_audio = self
            .services
            .sounds
            .iter_mut()
            .map(|(id, sound)| (*id, std::mem::take(&mut sound.events)))
            .collect::<Vec<_>>();
        let pending_sounds = self
            .services
            .sounds
            .iter_mut()
            .filter_map(|(id, sound)| std::mem::take(&mut sound.fade_pending).then_some(*id))
            .collect::<Vec<_>>();
        let pending = self
            .services
            .windows
            .iter_mut()
            .filter_map(|(id, state)| std::mem::take(&mut state.resize_pending).then_some(*id))
            .collect::<Vec<_>>();
        for id in pending {
            // An earlier callback in this batch can invalidate another window.
            if !self.services.windows.contains_key(&id) {
                continue;
            }
            let window = Value::object(id);
            let callback = self
                .vm
                .get_member(&window, &Value::string("onResize"), false)?;
            self.vm.call_function(
                &callback,
                &window,
                &[],
                &mut self.services,
                &mut self.budget,
            )?;
        }
        for id in pending_menus {
            if self.services.menus.is_live(id) {
                let item = Value::object(id);
                let callback = self
                    .vm
                    .get_member(&item, &Value::string("onClick"), false)?;
                self.vm.call_function(
                    &callback,
                    &item,
                    &[],
                    &mut self.services,
                    &mut self.budget,
                )?;
            }
        }
        for (id, events) in pending_audio {
            for (generation, name, argument) in events {
                if !self
                    .services
                    .sounds
                    .get(&id)
                    .is_some_and(|s| s.generation == generation)
                {
                    break;
                }
                if name == "onStatusChanged" {
                    self.services.sound_status(
                        &mut self.vm,
                        &Value::object(id),
                        id,
                        "stop",
                        &mut self.budget,
                    )?;
                } else {
                    self.services.sound_event(
                        &mut self.vm,
                        &Value::object(id),
                        name,
                        &[argument],
                        &mut self.budget,
                    )?;
                }
            }
        }
        for id in pending_sounds {
            if self.services.sounds.contains_key(&id) {
                self.services.sound_event(
                    &mut self.vm,
                    &Value::object(id),
                    "onFadeCompleted",
                    &[],
                    &mut self.budget,
                )?;
            }
        }
        self.services
            .dispatch_async(&mut self.vm, through, 0, &mut self.budget)?;
        if !self.services.events.exclusive_posted() {
            self.services
                .dispatch_async(&mut self.vm, through, 2, &mut self.budget)?;
        }
        self.dispatch_cursor_moves()?;
        Ok(())
    }
}

fn script_context(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Void) => Value::object(0),
        Some(Value::Object(reference)) if reference.object().is_none() => Value::object(0),
        Some(value) => value.clone(),
    }
}
