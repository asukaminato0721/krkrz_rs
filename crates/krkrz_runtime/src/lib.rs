//! Shared deterministic session services. Presentation and full Kirikiri objects remain unimplemented.
mod alpha_movie;
mod app_lock;
mod async_trigger;
pub mod audio;
mod audio_mixer;
pub mod compositor;
mod continuous;
pub mod coroutine;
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

/// Exhaustive native host domain tag for O(1) method dispatch and targeted GC tracing.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeDomain {
    Global = 1,
    Debug = 2,
    Console = 3,
    System = 4,
    Scripts = 5,
    Storages = 6,
    Plugins = 7,
    Window = 8,
    Layer = 9,
    Font = 10,
    Timer = 11,
    AsyncTrigger = 12,
    KagParser = 13,
    WaveSoundBuffer = 14,
    WaveFlags = 15,
    PhaseVocoder = 16,
    VideoOverlay = 17,
    BasicDrawDevice = 18,
    MenuItem = 19,
    WindowEx = 20,
    AlphaMovie = 21,
    GdiPlus = 22,
    TextRenderBase = 23,
    Dialog = 24,
    PsbFile = 25,
    Motion = 26,
    CsvParser = 27,
}

impl NativeDomain {
    #[inline]
    pub(crate) const fn tag(self) -> HostTag {
        HostTag(self as u32)
    }

    #[inline]
    pub(crate) fn from_tag(tag: HostTag) -> Option<Self> {
        Some(match tag.0 {
            1 => Self::Global,
            2 => Self::Debug,
            3 => Self::Console,
            4 => Self::System,
            5 => Self::Scripts,
            6 => Self::Storages,
            7 => Self::Plugins,
            8 => Self::Window,
            9 => Self::Layer,
            10 => Self::Font,
            11 => Self::Timer,
            12 => Self::AsyncTrigger,
            13 => Self::KagParser,
            14 => Self::WaveSoundBuffer,
            15 => Self::WaveFlags,
            16 => Self::PhaseVocoder,
            17 => Self::VideoOverlay,
            18 => Self::BasicDrawDevice,
            19 => Self::MenuItem,
            20 => Self::WindowEx,
            21 => Self::AlphaMovie,
            22 => Self::GdiPlus,
            23 => Self::TextRenderBase,
            24 => Self::Dialog,
            25 => Self::PsbFile,
            26 => Self::Motion,
            27 => Self::CsvParser,
            _ => return None,
        })
    }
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
    pub windows: BTreeMap<usize, window::WindowState>,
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
    timers: BTreeMap<usize, timer::Timer>,
    timer_tasks: coroutine::CoroutineScheduler<usize>,
    layers: BTreeMap<usize, layer::Layer>,
    transition_tasks: coroutine::CoroutineScheduler<usize>,
    layer_managers: BTreeMap<usize, layer::Manager>,
    font_objects: BTreeMap<usize, font::Font>,
    cursors: cursor::Cursors,
    kag_parsers: BTreeMap<usize, std::rc::Rc<std::cell::RefCell<kag_parser::Parser>>>,
    csv_parsers: BTreeMap<usize, csv::Parser>,
    sounds: BTreeMap<usize, sound::Sound>,
    fade_tasks: coroutine::CoroutineScheduler<sound::FadeStep>,
    wave_flags_class: Value,
    wave_flags: BTreeMap<usize, Option<usize>>,
    vocoders: BTreeMap<usize, phase_vocoder::Settings>,
    videos: BTreeMap<usize, video_overlay::Video>,
    video_tasks: coroutine::CoroutineScheduler<usize>,
    psb_files: BTreeMap<usize, Option<psb_file::File>>,
    text_renderers: BTreeMap<usize, text_render::Renderer>,
    layer_draw: layer_draw::State,
    menus: menu::State,
    motion: motion::State,
    dialogs: dialog::State,
    sound_options: Option<Vec<u8>>,
    window_ex: window_ex::State,
    modal_windows: window_modal::State,
    alpha_movies: BTreeMap<usize, alpha_movie::Player>,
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
impl Services {
    fn read_storage(&mut self, name: &str) -> Result<Vec<u8>> {
        if let Some(path) = self.selected_file(name) {
            ensure!(path.canonicalize()? == path, "selected file path changed");
            ensure!(
                path.metadata()?.len() <= 512 << 20,
                "selected file exceeds size limit"
            );
            return Ok(std::fs::read(path)?);
        }
        if let Ok(path) = save_storage::path(&self.storage.project, &self.save_dir, name)
            && path.is_file()
        {
            ensure!(
                path.metadata()?.len() <= 512 << 20,
                "save resource exceeds size limit"
            );
            return Ok(std::fs::read(path)?);
        }
        Ok(self.storage.read(name)?.to_vec())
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
                if let Some(window) = self.windows.get(&id) {
                    window.gc_trace(edges);
                    self.layer_manager_gc_trace(id, edges);
                }
                self.window_ex.gc_trace(id, edges);
                self.menus.gc_trace_window(id, edges);
            }
            Some(NativeDomain::Layer) => {
                if let Some(layer) = self.layers.get(&id) {
                    layer.gc_trace(edges);
                    self.layer_shared_manager_gc_trace(id, edges);
                }
            }
            Some(NativeDomain::Timer) => {
                if let Some(timer) = self.timers.get(&id) {
                    timer.gc_trace(edges);
                }
            }
            Some(NativeDomain::KagParser) => {
                if let Some(parser) = self.kag_parsers.get(&id) {
                    parser.borrow().gc_trace(edges);
                }
            }
            Some(NativeDomain::WaveSoundBuffer) => {
                if let Some(sound) = self.sounds.get(&id) {
                    sound.gc_trace(edges);
                }
            }
            Some(NativeDomain::VideoOverlay) => {
                if let Some(video) = self.videos.get(&id) {
                    video.gc_trace(edges);
                }
            }
            Some(NativeDomain::TextRenderBase) => {
                if let Some(renderer) = self.text_renderers.get(&id) {
                    renderer.gc_trace(edges);
                }
            }
            Some(NativeDomain::WaveFlags) => {
                if let Some(Some(sound)) = self.wave_flags.get(&id) {
                    edges.push(Value::object(*sound));
                }
            }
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
        match NativeDomain::from_tag(tag) {
            Some(NativeDomain::Layer) => self.layer_call(vm, name, context, args, budget),
            Some(NativeDomain::Window) => self.window_call(vm, name, context, args, budget),
            Some(NativeDomain::Font) => self.font_call(name, context, args, budget),
            Some(NativeDomain::Timer) => self.timer_call(vm, name, context, args, budget),
            Some(NativeDomain::AsyncTrigger) => self.async_call(vm, name, context, args, budget),
            Some(NativeDomain::KagParser) => self.kag_call(vm, name, context, args, budget),
            Some(NativeDomain::WaveSoundBuffer) => {
                if name == "getSample" {
                    self.sample_call(vm, name, context, args, budget, result_needed)
                } else {
                    self.sound_call(vm, name, context, args, budget)
                }
            }
            Some(NativeDomain::WaveFlags) => self.wave_flags_call(name, context, args),
            Some(NativeDomain::PhaseVocoder) => self.vocoder_call(name, context, args),
            Some(NativeDomain::VideoOverlay) => self.video_call(vm, name, context, args, budget),
            Some(NativeDomain::BasicDrawDevice) => self.draw_device_call(name, context, args),
            Some(NativeDomain::MenuItem) => self.menu_call(vm, name, context, args, budget),
            Some(NativeDomain::WindowEx) => self.window_ex_call(vm, name, context, args, budget),
            Some(NativeDomain::AlphaMovie) => self.alpha_movie_call(name, context, args, budget),
            Some(NativeDomain::GdiPlus) => self.layer_draw_call(vm, name, context, args, budget),
            Some(NativeDomain::TextRenderBase) => {
                self.text_render_call(vm, name, context, args, budget)
            }
            Some(NativeDomain::Dialog) => self.dialog_call(vm, name, context, args, budget),
            Some(NativeDomain::PsbFile) => self.psb_call(vm, name, context, args, budget),
            Some(NativeDomain::Motion) => self.motion_call(vm, name, context, args, budget),
            Some(NativeDomain::CsvParser) => self.csv_call(vm, name, context, args, budget),
            Some(NativeDomain::System) => self.system_call(vm, name, args, budget),
            Some(NativeDomain::Scripts) => {
                self.scripts_call(vm, name, args, result_needed, budget)
            }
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
                "getList" => vm.new_native_array(
                    self.plugin_names.iter().map(|s| Value::string(s)).collect(),
                ),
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
                let program = vm.compile_cached(&storage, &source, name == "eval" && result_needed)?;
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
            "isExistentStorage" => Ok(Value::Integer(i64::from(
                self.selected_file(&arg(0)?.text())
                    .is_some_and(Path::is_file)
                    || save_storage::path(&self.storage.project, &self.save_dir, &arg(0)?.text())
                        .is_ok_and(|p| p.is_file())
                    || self.storage.resolve(&arg(0)?.text()).is_ok(),
            ))),
            "extractStorageName"
            | "extractStoragePath"
            | "extractStorageExt"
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
                if let Some(path) = self.selected_file(&name) {
                    return Ok(Value::string(&format!("file://.{}", path.display())));
                }
                if let Ok(path) = save_storage::path(&self.storage.project, &self.save_dir, &name)
                    && path.is_file()
                {
                    return Ok(Value::string(&path.to_string_lossy()));
                }
                match self.storage.placed_path(&name) {
                    Ok(path) => Ok(Value::string(&path)),
                    Err(_) => Ok(Value::string("")),
                }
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
                windows: BTreeMap::new(),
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
                timers: BTreeMap::new(),
                timer_tasks: coroutine::CoroutineScheduler::default(),
                layers: BTreeMap::new(),
                transition_tasks: coroutine::CoroutineScheduler::default(),
                layer_managers: BTreeMap::new(),
                font_objects: BTreeMap::new(),
                cursors: cursor::Cursors::default(),
                kag_parsers: BTreeMap::new(),
                fonts: fonts::FontBook::with_system_fallback(),
                csv_parsers: BTreeMap::new(),
                sounds: BTreeMap::new(),
                fade_tasks: coroutine::CoroutineScheduler::default(),
                wave_flags_class,
                wave_flags: BTreeMap::new(),
                vocoders: BTreeMap::new(),
                videos: BTreeMap::new(),
                video_tasks: coroutine::CoroutineScheduler::default(),
                psb_files: BTreeMap::new(),
                text_renderers: BTreeMap::new(),
                layer_draw: layer_draw::State::default(),
                motion: motion::State::default(),
                menus,
                dialogs: dialog::State::default(),
                sound_options: None,
                window_ex: window_ex::State::default(),
                modal_windows: window_modal::State::default(),
                alpha_movies: BTreeMap::new(),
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
