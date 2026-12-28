use crate::{audio_output::AudioOutput, gamepad::Gamepads, presenter::Presenter};
use anyhow::{Context, Result};
use krkrz_runtime::{InputEvent, Session, WindowFrameState, display::Monitor, window::WindowState};
use krkrz_tjs::Value;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    cursor::{CustomCursor, CustomCursorSource},
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    icon::{Icon, RgbaIcon},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    monitor::Fullscreen,
    window::{
        ImeCapabilities, ImeEnableRequest, ImeRequest, ImeRequestData, Window, WindowAttributes,
        WindowId,
    },
};

struct SyncedWindow {
    caption: String,
    visible: bool,
    minimized: bool,
    maximized: bool,
    border_style: i32,
    full_screen: bool,
    inner_width: i32,
    inner_height: i32,
    left: i32,
    top: i32,
    has_primary_layer: bool,
}
impl SyncedWindow {
    fn from_state(state: &WindowState) -> Self {
        Self {
            caption: state.caption.clone(),
            visible: state.visible,
            minimized: state.minimized,
            maximized: state.maximized,
            border_style: state.border_style,
            full_screen: state.is_full_screen(),
            inner_width: state.inner_width,
            inner_height: state.inner_height,
            left: state.left,
            top: state.top,
            has_primary_layer: state.primary_layer != Value::NULL,
        }
    }
}

struct FrameClock {
    next_ms: Option<u64>,
}
impl FrameClock {
    fn new() -> Self {
        Self { next_ms: Some(0) }
    }
    fn advance(&mut self, now: u64) -> bool {
        if self.next_ms.is_some_and(|deadline| now >= deadline) {
            self.next_ms = now.checked_add(16);
            true
        } else {
            false
        }
    }
}

struct NativeWindow {
    window: Arc<dyn Window>,
    presenter: Presenter,
    state: SyncedWindow,
    pointer: [i32; 2],
    modifiers: ModifiersState,
    buttons: u32,
    keys: BTreeSet<u32>,
    focused: bool,
    pressed_at: Option<[i32; 2]>,
    last_click: Option<(Instant, [i32; 2])>,
    suspended: bool,
    frame_state: WindowFrameState,
    frame: Option<krkrz_assets::media::Image>,
    frame_dirty: bool,
    cursor: Option<i32>,
}
impl NativeWindow {
    fn refresh_frame(&mut self, session: &mut Session, target: &Value) -> Result<bool> {
        if let Some(image) = session.capture_window_if_changed(target, &mut self.frame_state)? {
            self.frame = Some(image);
            self.frame_dirty = true;
            return Ok(true);
        }
        Ok(false)
    }
}
pub fn load_icon(path: &std::path::Path) -> Result<Icon> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= 16 * 1024 * 1024,
        "window icon exceeds 16 MiB"
    );
    let image = krkrz_assets::media::Image::decode(&bytes).context("decode window icon")?;
    square_icon(image)
}

/// Wayland's xdg-toplevel-icon protocol requires a square buffer. Preserve the
/// source pixels and center rectangular images on transparent padding.
fn square_icon(image: krkrz_assets::media::Image) -> Result<Icon> {
    let side = image.width.max(image.height) as usize;
    anyhow::ensure!(
        side > 0 && side <= 8192 && image.width > 0 && image.height > 0,
        "invalid window icon dimensions"
    );
    let (width, height) = (image.width as usize, image.height as usize);
    anyhow::ensure!(
        image.rgba.len() == width * height * 4,
        "invalid window icon pixel count"
    );
    if width == height {
        return Ok(RgbaIcon::new(image.rgba, image.width, image.height)?.into());
    }
    let mut rgba = vec![0; side * side * 4];
    let (left, top) = ((side - width) / 2, (side - height) / 2);
    for y in 0..height {
        let source = y * width * 4;
        let target = ((y + top) * side + left) * 4;
        rgba[target..target + width * 4].copy_from_slice(&image.rgba[source..source + width * 4]);
    }
    Ok(RgbaIcon::new(rgba, side as u32, side as u32)?.into())
}

/// Explicit image options take priority. Otherwise reuse the application's own
/// PE resource icon; an optional, malformed icon must not prevent game startup.
pub fn project_icon(
    project: &std::path::Path,
    explicit: Option<&std::path::Path>,
    executable: Option<&std::path::Path>,
) -> Result<Option<Icon>> {
    if let Some(path) = explicit {
        return load_icon(path).map(Some);
    }
    let load = || -> Result<Option<Icon>> {
        use std::io::Read;
        let Some(path) = krkrz_core::project_executable(project, executable)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        std::fs::File::open(&path)?
            .take(krkrz_assets::pe_icon::MAX_EXECUTABLE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        let Some(image) = krkrz_assets::pe_icon::decode(&bytes)
            .with_context(|| format!("extract icon from {}", path.display()))?
        else {
            return Ok(None);
        };
        Ok(Some(square_icon(image)?))
    };
    match load() {
        Ok(icon) => Ok(icon),
        Err(error) => {
            eprintln!("Could not load the game's window icon: {error:#}");
            Ok(None)
        }
    }
}

#[cfg(test)]
fn icon_executable(project: &std::path::Path) -> Result<Option<std::path::PathBuf>> {
    krkrz_core::project_executable(project, None)
}

fn timed<T>(wait: &Cell<Duration>, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = f();
    wait.set(wait.get() + start.elapsed());
    result
}

pub fn run(session: &mut Session, audio_enabled: bool, icon: Option<Icon>) -> Result<()> {
    let mut event_loop = EventLoop::new()?;
    let dialog_wait = Rc::new(Cell::new(Duration::ZERO));
    let wait = dialog_wait.clone();
    session
        .services
        .set_modal_window_handler(move || crate::modal_window::Process::start(wait.clone()));
    let wait = dialog_wait.clone();
    session.services.set_input_dialog_handler(move |request| {
        timed(&wait, || crate::input_dialog::show(request))
    });
    let wait = dialog_wait.clone();
    session.services.set_file_dialog_handler(move |request| {
        timed(&wait, || {
            crate::input_dialog::run_process("--file-dialog", request)
        })
    });
    let wait = dialog_wait.clone();
    session
        .services
        .set_inform_handler(move |request| timed(&wait, || crate::inform_dialog::show(request)));
    let project = session.services.storage.project.clone();
    let wait = dialog_wait.clone();
    session
        .services
        .set_shell_execute_handler(move |target, parameters| {
            timed(&wait, || {
                crate::shell_execute::execute(&project, target, parameters)
            })
        });
    let mut host = Host {
        session,
        audio: if audio_enabled {
            Some(AudioOutput::open()?)
        } else {
            None
        },
        windows: BTreeMap::new(),
        gamepads: Gamepads::new(),
        cursors: BTreeMap::new(),
        icon,
        started: false,
        origin: Instant::now(),
        dialog_wait,
        frame_clock: FrameClock::new(),
        error: None,
        messages: 0,
    };
    event_loop
        .run_on_demand_ext()
        .context("event loop does not support run_on_demand")?
        .run_app_on_demand(&mut host)?;
    host.flush_messages();
    host.error.map_or(Ok(()), Err)
}
struct Host<'a> {
    session: &'a mut Session,
    audio: Option<AudioOutput>,
    windows: BTreeMap<usize, NativeWindow>,
    gamepads: Gamepads,
    cursors: BTreeMap<i32, CustomCursor>,
    icon: Option<Icon>,
    started: bool,
    origin: Instant,
    dialog_wait: Rc<Cell<Duration>>,
    frame_clock: FrameClock,
    error: Option<anyhow::Error>,
    messages: usize,
}
impl Host<'_> {
    fn flush_messages(&mut self) {
        for message in &self.session.services.messages[self.messages..] {
            eprintln!("{message}");
        }
        self.messages = self.session.services.messages.len();
    }
    fn fail(&mut self, event_loop: &dyn ActiveEventLoop, error: anyhow::Error) {
        if error.downcast_ref::<krkrz_tjs::VmExit>().is_some() {
            event_loop.exit();
            return;
        }
        self.error = Some(error.context(format!(
            "native host at {} ms",
            self.session.services.time_ms
        )));
        event_loop.exit();
    }
    fn start(&mut self, event_loop: &dyn ActiveEventLoop) -> Result<()> {
        let primary = event_loop.primary_monitor();
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        let displays = monitors
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let p = m.position().unwrap_or_default();
                let size = m.current_video_mode()?.size();
                let bounds = [p.x, p.y, size.width as i32, size.height as i32];
                Some(Monitor {
                    name: m
                        .name()
                        .map(|name| name.into_owned())
                        .unwrap_or_else(|| format!("Monitor {i}")),
                    primary: primary.as_ref().map_or(i == 0, |p| p == m),
                    bounds,
                    work: bounds,
                })
            })
            .collect::<Vec<_>>();
        if let Some(primary) = displays.iter().find(|m| m.primary) {
            self.session.services.screen_size =
                (primary.bounds[2] as u32, primary.bounds[3] as u32);
        }
        if !displays.is_empty() {
            self.session.services.set_displays(displays)?;
        }
        self.session.startup()?;
        self.started = true;
        self.origin = Instant::now();
        self.dialog_wait.set(Duration::ZERO);
        self.sync_windows(event_loop)
    }
    fn sync_windows(&mut self, event_loop: &dyn ActiveEventLoop) -> Result<()> {
        self.windows
            .retain(|id, _| self.session.services.windows.contains_key(id));
        for state in self.session.services.windows.values_mut() {
            // KAG commonly uses bsSingle for its fixed-resolution game canvas.
            // Let desktop users resize it, keeping drawing and hit testing in sync.
            // Dialogs and tool windows retain their script-selected behavior.
            state.fit_to_client = state.border_style == 1;
        }
        for (&id, state) in &self.session.services.windows {
            if state.constructed {
                if let std::collections::btree_map::Entry::Vacant(entry) = self.windows.entry(id) {
                    let attributes = WindowAttributes::default()
                        .with_window_icon(self.icon.clone())
                        .with_title(&state.caption)
                        .with_visible(false)
                        .with_surface_size(PhysicalSize::new(
                            state.inner_width.max(1) as u32,
                            state.inner_height.max(1) as u32,
                        ))
                        .with_position(PhysicalPosition::new(state.left, state.top))
                        .with_decorations(state.border_style != 0)
                        .with_resizable(matches!(state.border_style, 1 | 2 | 5));
                    let window: Arc<dyn Window> = Arc::from(event_loop.create_window(attributes)?);
                    let presenter = Presenter::new(window.clone())?;
                    let request =
                        ImeEnableRequest::new(ImeCapabilities::new(), ImeRequestData::default())
                            .expect("empty IME capabilities match empty request data");
                    let _ = window.request_ime_update(ImeRequest::Enable(request));
                    window.set_visible(state.visible);
                    window.set_maximized(state.maximized);
                    window.set_minimized(state.minimized);
                    if state.is_full_screen() {
                        window
                            .set_fullscreen(Some(Fullscreen::Borderless(window.current_monitor())));
                    }
                    entry.insert(NativeWindow {
                        window,
                        presenter,
                        state: SyncedWindow::from_state(state),
                        pointer: [0; 2],
                        modifiers: ModifiersState::empty(),
                        buttons: 0,
                        keys: BTreeSet::new(),
                        focused: false,
                        pressed_at: None,
                        last_click: None,
                        suspended: false,
                        frame_state: WindowFrameState::default(),
                        frame: None,
                        frame_dirty: false,
                        cursor: None,
                    });
                }
                let native = self.windows.get_mut(&id).unwrap();
                if state.caption != native.state.caption {
                    native.window.set_title(&state.caption);
                }
                if state.visible != native.state.visible {
                    native.window.set_visible(state.visible);
                    if state.visible {
                        native.window.request_redraw();
                    }
                }
                if state.minimized != native.state.minimized {
                    native.window.set_minimized(state.minimized);
                }
                if state.maximized != native.state.maximized {
                    native.window.set_maximized(state.maximized);
                }
                if state.border_style != native.state.border_style {
                    native.window.set_decorations(state.border_style != 0);
                    native
                        .window
                        .set_resizable(matches!(state.border_style, 1 | 2 | 5));
                }
                if state.is_full_screen() != native.state.full_screen {
                    native.window.set_fullscreen(
                        state
                            .is_full_screen()
                            .then(|| Fullscreen::Borderless(native.window.current_monitor())),
                    );
                }
                if (state.inner_width, state.inner_height)
                    != (native.state.inner_width, native.state.inner_height)
                    && !state.is_full_screen()
                {
                    let _ = native.window.request_surface_size(
                        PhysicalSize::new(
                            state.inner_width.max(1) as u32,
                            state.inner_height.max(1) as u32,
                        )
                        .into(),
                    );
                }
                if (state.left, state.top) != (native.state.left, native.state.top)
                    && !state.is_full_screen()
                {
                    native
                        .window
                        .set_outer_position(PhysicalPosition::new(state.left, state.top).into());
                }
                let cursor = self.session.window_cursor(&Value::object(id))?;
                native
                    .window
                    .set_cursor_visible(state.mouse_cursor_state == 0 && cursor != -1);
                if native.cursor != Some(cursor) {
                    let shape = if let Some(image) = self.session.cursor_image(cursor) {
                        let custom = match self.cursors.entry(cursor) {
                            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                            std::collections::btree_map::Entry::Vacant(entry) => {
                                let [x, y] = image.hotspot();
                                let image = image.image();
                                let source = CustomCursorSource::from_rgba(
                                    image.rgba.clone(),
                                    image.width.try_into()?,
                                    image.height.try_into()?,
                                    x,
                                    y,
                                )?;
                                entry.insert(event_loop.create_custom_cursor(source)?)
                            }
                        };
                        custom.clone().into()
                    } else {
                        cursor_icon(cursor).into()
                    };
                    native.window.set_cursor(shape);
                    native.cursor = Some(cursor);
                }
                native.state = SyncedWindow::from_state(state);
            }
        }
        if self.started && self.windows.is_empty() {
            event_loop.exit();
        }
        Ok(())
    }
    fn event(&mut self, id: usize, event: WindowEvent) -> Result<()> {
        let target = Value::object(id);
        let native = self
            .windows
            .get_mut(&id)
            .context("event window disappeared")?;
        let mut input = Vec::new();
        match event {
            WindowEvent::CloseRequested => self.session.request_window_close(&target)?,
            WindowEvent::SurfaceResized(size) => {
                native.suspended = size.width == 0 || size.height == 0;
                if !native.suspended {
                    native.presenter.resize(size.width, size.height)?;
                    self.session
                        .resize_window(&target, size.width, size.height)?;
                    native.state.inner_width = size.width as i32;
                    native.state.inner_height = size.height as i32;
                }
            }
            WindowEvent::Moved(position) => {
                if let Some(state) = self.session.services.windows.get_mut(&id) {
                    state.left = position.x;
                    state.top = position.y;
                    native.state.left = position.x;
                    native.state.top = position.y;
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => native.modifiers = modifiers.state(),
            WindowEvent::PointerMoved {
                position,
                primary: true,
                ..
            } => {
                native.pointer = [position.x as i32, position.y as i32];
                input.push(InputEvent::PointerMove {
                    x: native.pointer[0],
                    y: native.pointer[1],
                    shift: shift(native),
                });
            }
            WindowEvent::PointerLeft { primary: true, .. } => input.push(InputEvent::PointerLeave),
            WindowEvent::PointerButton {
                state,
                button,
                position,
                primary: true,
                ..
            } => {
                native.pointer = [position.x as i32, position.y as i32];
                let Some(button) = button.mouse_button() else {
                    return Ok(());
                };
                let (button, bit) = match button {
                    MouseButton::Left => (0, 8),
                    MouseButton::Right => (1, 16),
                    MouseButton::Middle => (2, 32),
                    _ => return Ok(()),
                };
                let [x, y] = native.pointer;
                if state == ElementState::Pressed {
                    native.buttons |= bit;
                    input.push(InputEvent::PointerDown {
                        x,
                        y,
                        button,
                        shift: shift(native),
                    });
                    if button == 0 {
                        native.pressed_at = Some([x, y]);
                    }
                } else {
                    native.buttons &= !bit;
                    if button == 0
                        && native
                            .pressed_at
                            .take()
                            .is_some_and(|p| (p[0] - x).abs() <= 4 && (p[1] - y).abs() <= 4)
                    {
                        let now = Instant::now();
                        let double = native.last_click.is_some_and(|(time, p)| {
                            now.duration_since(time) < Duration::from_millis(500)
                                && (p[0] - x).abs() <= 4
                                && (p[1] - y).abs() <= 4
                        });
                        input.push(if double {
                            InputEvent::DoubleClick { x, y }
                        } else {
                            InputEvent::Click { x, y }
                        });
                        native.last_click = (!double).then_some((now, [x, y]));
                    }
                    input.push(InputEvent::PointerUp {
                        x,
                        y,
                        button,
                        shift: shift(native),
                    });
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 120.,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32,
                    _ => return Ok(()),
                };
                input.push(InputEvent::Wheel {
                    x: native.pointer[0],
                    y: native.pointer[1],
                    delta: delta.round() as i32,
                    shift: shift(native),
                });
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key
                    && let Some(key) = virtual_key(code)
                {
                    let shift = shift(native) | if event.repeat { 128 } else { 0 };
                    if event.state == ElementState::Pressed {
                        native.keys.insert(key);
                        input.push(InputEvent::KeyDown { key, shift });
                    } else {
                        native.keys.remove(&key);
                        input.push(InputEvent::KeyUp { key, shift });
                    }
                }
                if event.state == ElementState::Pressed
                    && let Some(text) = event.text
                    && !text.is_empty()
                {
                    input.push(InputEvent::Text(text.to_string()));
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => input.push(InputEvent::Text(text)),
            WindowEvent::Focused(focused) => {
                native.focused = focused;
                if !focused {
                    input.extend(
                        self.gamepads
                            .release_window(id)
                            .into_iter()
                            .map(|d| d.event),
                    );
                    for key in std::mem::take(&mut native.keys) {
                        input.push(InputEvent::KeyUp { key, shift: 0 });
                    }
                    native.buttons = 0;
                    native.modifiers = ModifiersState::empty();
                    native.pressed_at = None;
                }
                input.push(InputEvent::Focus(focused));
            }
            WindowEvent::RedrawRequested => {
                if !native.suspended
                    && let Some(state) = self.session.services.windows.get(&id)
                    && state.visible
                    && !state.minimized
                    && state.primary_layer != Value::NULL
                {
                    // OS exposure/resize redraws reuse the last completed frame.
                    // Completing again here would run transition callbacks twice.
                    if native.frame.is_none() {
                        native.refresh_frame(self.session, &target)?;
                    }
                    let image = native
                        .frame
                        .as_ref()
                        .context("window frame was not captured")?;
                    if let Some(state) = self.session.services.windows.get(&id) {
                        let upload = std::mem::take(&mut native.frame_dirty);
                        native.presenter.present(
                            image,
                            state.draw_rect(image.width as i32, image.height as i32),
                            upload,
                        )?;
                    }
                }
            }
            _ => {}
        }
        for event in input {
            if self.session.services.windows.contains_key(&id) {
                self.session.input(&target, event)?;
            }
        }
        Ok(())
    }

    fn poll_gamepads(&mut self, now: u64) -> Result<()> {
        let target = self.windows.iter().find_map(|(&id, native)| {
            let state = self.session.services.windows.get(&id)?;
            (native.focused && state.visible && !state.minimized && !native.suspended).then_some(id)
        });
        for delivery in self.gamepads.poll(target, now) {
            if self.session.services.windows.contains_key(&delivery.window) {
                let mut event = delivery.event;
                if let Some(native) = self.windows.get(&delivery.window) {
                    match &mut event {
                        InputEvent::KeyDown { shift: flags, .. }
                        | InputEvent::KeyUp { shift: flags, .. } => *flags |= shift(native),
                        _ => {}
                    }
                }
                self.session.input(&Value::object(delivery.window), event)?;
            }
        }
        Ok(())
    }
}
impl ApplicationHandler for Host<'_> {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if !self.started
            && let Err(error) = self.start(event_loop)
        {
            self.fail(event_loop, error);
        }
    }
    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        window: WindowId,
        event: WindowEvent,
    ) {
        if let Some(id) = self
            .windows
            .iter()
            .find_map(|(id, n)| (n.window.id() == window).then_some(*id))
            && let Err(error) = self.event(id, event)
        {
            self.fail(event_loop, error);
        }
    }
    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.error.is_some() || !self.started {
            return;
        }
        // A synchronous input dialog pauses the script clock while the user types.
        self.origin += self.dialog_wait.take();
        for (&id, native) in &mut self.windows {
            if let Some(state) = self.session.services.windows.get_mut(&id)
                && state.minimized == native.state.minimized
                && let Some(minimized) = native.window.is_minimized()
            {
                state.minimized = minimized;
                native.state.minimized = minimized;
            }
        }
        let now = self.origin.elapsed().as_millis().min(u64::MAX as u128) as u64;
        if self.frame_clock.advance(now) {
            if let Err(error) = self.poll_gamepads(now) {
                self.fail(event_loop, error);
                return;
            }
            if self.session.vm.should_collect_garbage() {
                let roots: Vec<Value> = self.windows.keys().copied().map(Value::object).collect();
                if let Err(error) = self.session.collect_garbage(&roots) {
                    self.fail(event_loop, error);
                    return;
                }
            }
            let time = self.origin.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let mut completed = BTreeMap::new();
            let result = self
                .session
                .tick_with_frame_sink(time, |id, image| {
                    completed.insert(id, image);
                })
                .and_then(|_| {
                    let samples = self.session.take_audio();
                    if let Some(audio) = &mut self.audio {
                        audio.submit(&samples)?;
                    }
                    self.sync_windows(event_loop)?;
                    for (&id, native) in &mut self.windows {
                        if native.focused
                            && native.state.visible
                            && !native.state.minimized
                            && let Some([x, y]) =
                                self.session.take_cursor_position(&Value::object(id))?
                            && native
                                .window
                                .set_cursor_position(PhysicalPosition::new(x, y).into())
                                .is_ok()
                        {
                            native.pointer = [x, y];
                        }
                        let completed = if let Some(image) = completed.remove(&id) {
                            native.frame = Some(image);
                            native.frame_dirty = true;
                            // The final transition callback can mutate the tree.
                            // Compare/capture that new state on the next tick.
                            native.frame_state = WindowFrameState::default();
                            true
                        } else {
                            false
                        };
                        if native.state.visible
                            && !native.state.minimized
                            && !native.suspended
                            && native.state.has_primary_layer
                            && (completed
                                || native.refresh_frame(self.session, &Value::object(id))?)
                        {
                            native.window.request_redraw();
                        }
                    }
                    Ok(())
                });
            if let Err(error) = result {
                self.fail(event_loop, error);
                return;
            }
            self.flush_messages();
        }
        event_loop.set_control_flow(match self.frame_clock.next_ms {
            Some(deadline) => ControlFlow::WaitUntil(self.origin + Duration::from_millis(deadline)),
            None => ControlFlow::Wait,
        });
    }
}

fn shift(native: &NativeWindow) -> u32 {
    native.buttons
        | u32::from(native.modifiers.shift_key())
        | (u32::from(native.modifiers.alt_key()) * 2)
        | (u32::from(native.modifiers.control_key()) * 4)
}
fn virtual_key(code: KeyCode) -> Option<u32> {
    use KeyCode::*;
    Some(match code {
        KeyA => 65,
        KeyB => 66,
        KeyC => 67,
        KeyD => 68,
        KeyE => 69,
        KeyF => 70,
        KeyG => 71,
        KeyH => 72,
        KeyI => 73,
        KeyJ => 74,
        KeyK => 75,
        KeyL => 76,
        KeyM => 77,
        KeyN => 78,
        KeyO => 79,
        KeyP => 80,
        KeyQ => 81,
        KeyR => 82,
        KeyS => 83,
        KeyT => 84,
        KeyU => 85,
        KeyV => 86,
        KeyW => 87,
        KeyX => 88,
        KeyY => 89,
        KeyZ => 90,
        Digit0 => 48,
        Digit1 => 49,
        Digit2 => 50,
        Digit3 => 51,
        Digit4 => 52,
        Digit5 => 53,
        Digit6 => 54,
        Digit7 => 55,
        Digit8 => 56,
        Digit9 => 57,
        F1 => 112,
        F2 => 113,
        F3 => 114,
        F4 => 115,
        F5 => 116,
        F6 => 117,
        F7 => 118,
        F8 => 119,
        F9 => 120,
        F10 => 121,
        F11 => 122,
        F12 => 123,
        Escape => 27,
        Enter | NumpadEnter => 13,
        Space => 32,
        Tab => 9,
        Backspace => 8,
        Delete => 46,
        Insert => 45,
        Home => 36,
        End => 35,
        PageUp => 33,
        PageDown => 34,
        ArrowLeft => 37,
        ArrowUp => 38,
        ArrowRight => 39,
        ArrowDown => 40,
        ShiftLeft | ShiftRight => 16,
        ControlLeft | ControlRight => 17,
        AltLeft | AltRight => 18,
        MetaLeft => 91,
        MetaRight => 92,
        ContextMenu => 93,
        CapsLock => 20,
        NumLock => 144,
        ScrollLock => 145,
        Pause => 19,
        PrintScreen => 44,
        Numpad0 => 96,
        Numpad1 => 97,
        Numpad2 => 98,
        Numpad3 => 99,
        Numpad4 => 100,
        Numpad5 => 101,
        Numpad6 => 102,
        Numpad7 => 103,
        Numpad8 => 104,
        Numpad9 => 105,
        NumpadMultiply => 106,
        NumpadAdd => 107,
        NumpadSubtract => 109,
        NumpadDecimal => 110,
        NumpadDivide => 111,
        Semicolon => 186,
        Equal => 187,
        Comma => 188,
        Minus => 189,
        Period => 190,
        Slash => 191,
        Backquote => 192,
        BracketLeft => 219,
        Backslash => 220,
        BracketRight => 221,
        Quote => 222,
        IntlBackslash => 226,
        _ => return None,
    })
}

fn cursor_icon(cursor: i32) -> winit::cursor::CursorIcon {
    use winit::cursor::CursorIcon::*;
    match cursor {
        -3 => Crosshair,
        -4 => Text,
        -5 | -22 => Move,
        -6 => NeswResize,
        -7 => NsResize,
        -8 => NwseResize,
        -9 => EwResize,
        -10 => NResize,
        -11 | -17 => Wait,
        -12 | -16 => Grab,
        -13 => NoDrop,
        -14 => ColResize,
        -15 => RowResize,
        -18 => NotAllowed,
        -19 => Progress,
        -20 => Help,
        -21 => Pointer,
        1 => VerticalText,
        _ => Default,
    }
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn rectangular_icons_keep_pixels_and_receive_transparent_padding() {
        for (width, height) in [(55, 58), (58, 55), (2, 2)] {
            let rgba: Vec<_> = (0..width * height)
                .flat_map(|i| [i as u8, 37, 91, 128])
                .collect();
            let icon = square_icon(krkrz_assets::media::Image {
                width,
                height,
                rgba: rgba.clone(),
            })
            .unwrap();
            let icon = icon.cast_ref::<RgbaIcon>().unwrap();
            let side = width.max(height);
            assert_eq!((icon.width(), icon.height()), (side, side));
            let (left, top) = ((side - width) / 2, (side - height) / 2);
            for y in 0..side {
                for x in 0..side {
                    let target = ((y * side + x) * 4) as usize;
                    let expected = if x >= left && x < left + width && y >= top && y < top + height
                    {
                        let source = (((y - top) * width + x - left) * 4) as usize;
                        &rgba[source..source + 4]
                    } else {
                        &[0, 0, 0, 0]
                    };
                    assert_eq!(&icon.buffer()[target..target + 4], expected);
                }
            }
        }
    }

    #[test]
    fn frame_clock_waits_and_skips_missed_frames() {
        let mut clock = FrameClock::new();
        assert!(clock.advance(0));
        assert_eq!(clock.next_ms, Some(16));
        assert!(!clock.advance(0));
        assert!(!clock.advance(15));
        assert!(clock.advance(16));
        assert_eq!(clock.next_ms, Some(32));
        assert!(clock.advance(1000));
        assert_eq!(clock.next_ms, Some(1016));
        assert!(!clock.advance(1000));
    }

    #[test]
    fn application_executable_is_preferred_to_updaters() {
        let project = tempfile::tempdir().unwrap();
        for name in ["updater.exe", "AnotherNovel.EXE", "readme.txt"] {
            std::fs::write(project.path().join(name), b"").unwrap();
        }
        assert_eq!(
            icon_executable(project.path())
                .unwrap()
                .unwrap()
                .file_name()
                .unwrap(),
            "AnotherNovel.EXE"
        );
        let generic = tempfile::tempdir().unwrap();
        assert!(icon_executable(generic.path()).unwrap().is_none());
        std::fs::write(generic.path().join("game.exe"), b"").unwrap();
        assert_eq!(
            icon_executable(generic.path())
                .unwrap()
                .unwrap()
                .file_name()
                .unwrap(),
            "game.exe"
        );
        std::fs::write(generic.path().join("updater.exe"), b"").unwrap();
        assert_eq!(
            icon_executable(generic.path()).unwrap(),
            Some(generic.path().join("game.exe"))
        );
        let matching = generic
            .path()
            .join(generic.path().file_name().unwrap())
            .with_extension("exe");
        std::fs::write(&matching, b"").unwrap();
        assert_eq!(icon_executable(generic.path()).unwrap(), Some(matching));
    }

    #[test]
    fn explicit_image_overrides_auto_detection_and_reports_invalid_input() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("novel.exe"), b"malformed PE").unwrap();
        assert!(project_icon(project.path(), None, None).unwrap().is_none());
        let icon = project.path().join("icon.png");
        krkrz_assets::media::Image {
            width: 2,
            height: 2,
            rgba: [1, 2, 3, 255].repeat(4),
        }
        .write_png(&icon)
        .unwrap();
        assert!(
            project_icon(project.path(), Some(&icon), None)
                .unwrap()
                .is_some()
        );
        assert!(
            project_icon(
                project.path(),
                Some(&project.path().join("missing.ico")),
                None
            )
            .is_err()
        );
    }
}
