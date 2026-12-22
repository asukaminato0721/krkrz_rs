//! Window state shared by headless execution and the future platform presenter.
//! Bindings follow krkrz visual/WindowIntf.cpp; no OS window is created here.
use anyhow::{Context, Result, bail, ensure};
use krkrz_tjs::{Value, Vm, unsupported};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShowCommand {
    Minimize,
    Maximize,
    Restore,
}

/// Binary window clip captured by `Window.setMaskRegion(threshold = 1)`.
/// Invariant: `alpha.len() == width as usize * height as usize`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskRegion {
    width: u32,
    height: u32,
    alpha: Vec<u8>,
}

impl MaskRegion {
    pub(crate) fn from_layer(
        width: i32,
        height: i32,
        image_left: i32,
        image_top: i32,
        image: &krkrz_assets::media::Image,
        threshold: i32,
    ) -> Self {
        let w = width.max(0) as u32;
        let h = height.max(0) as u32;
        let img_w = image.width as i64;
        let img_h = image.height as i64;
        let mut alpha = Vec::with_capacity(w as usize * h as usize);
        for y in 0..i64::from(h) {
            let sy = y - i64::from(image_top);
            for x in 0..i64::from(w) {
                let sx = x - i64::from(image_left);
                let sample = if (0..img_w).contains(&sx) && (0..img_h).contains(&sy) {
                    image.rgba[(sy * img_w + sx) as usize * 4 + 3]
                } else {
                    0
                };
                alpha.push(if i32::from(sample) > threshold {
                    255
                } else {
                    0
                });
            }
        }
        Self {
            width: w,
            height: h,
            alpha,
        }
    }

    pub(crate) fn has_transparent_pixels(&self) -> bool {
        self.alpha.contains(&0)
    }

    pub(crate) fn apply(&self, image: &mut krkrz_assets::media::Image) {
        let img_w = image.width as usize;
        let mask_w = self.width as usize;
        let mask_h = self.height as usize;
        for (index, pixel) in image.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = index % img_w;
            let y = index / img_w;
            let visible = x < mask_w && y < mask_h && self.alpha[y * mask_w + x] != 0;
            if visible {
                pixel[3] = 255;
            } else {
                *pixel = [0, 0, 0, 0];
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct WindowState {
    pub constructed: bool,
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
    normal_bounds: Option<[i32; 4]>,
    restore_maximized: bool,
    pub caption: String,
    pub mouse_cursor_state: i32,
    pub border_style: i32,
    pub inner_sunken: bool,
    pub show_scroll_bars: bool,
    pub(crate) modal: bool,
    pub(crate) close_pending: bool,
    pub(crate) focused: Option<bool>,
    pub inner_width: i32,
    pub inner_height: i32,
    /// Host-provided left, top, right and bottom non-client extents. Headless
    /// windows have no decorations; full-screen windows ignore these extents.
    pub frame_insets: [i32; 4],
    pub zoom_numer: i32,
    pub zoom_denom: i32,
    /// Native hosts can make a fixed game canvas resizable without changing
    /// script zoom. Presentation and input then share an aspect-preserving fit.
    pub fit_to_client: bool,
    full_screen: Option<WindowedBounds>,
    pub left: i32,
    pub top: i32,
    /// Legacy KAG quake offset in unscaled layer coordinates.
    pub layer_left: i32,
    pub layer_top: i32,
    pub primary_layer: Value,
    pub(crate) pointer: [i32; 2],
    pub(crate) cursor_warp: Option<crate::layer::input::ClientPoint>,
    pub(crate) input: crate::layer::input::State,
    pub(crate) draw_device: Value,
    pub(crate) registered_objects: Vec<Value>,
    pub(crate) invalidating: bool,
    pub(crate) resize_pending: bool,
    pub(crate) layered_image: Option<std::sync::Arc<krkrz_assets::media::Image>>,
    pub(crate) mask_region: Option<MaskRegion>,
    pub(crate) mask_generation: u64,
}
#[derive(Clone, Debug)]
struct WindowedBounds {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    scale: [i32; 2],
    origin: [i32; 2],
}
impl Default for WindowState {
    fn default() -> Self {
        Self {
            constructed: false,
            visible: false,
            minimized: false,
            maximized: false,
            normal_bounds: None,
            restore_maximized: false,
            caption: String::new(),
            mouse_cursor_state: 0,
            border_style: 2,
            inner_sunken: false,
            show_scroll_bars: true,
            modal: false,
            close_pending: false,
            focused: None,
            inner_width: 10,
            inner_height: 10,
            frame_insets: [0; 4],
            zoom_numer: 1,
            zoom_denom: 1,
            fit_to_client: false,
            full_screen: None,
            left: 0,
            top: 0,
            layer_left: 0,
            layer_top: 0,
            primary_layer: Value::NULL,
            pointer: [0; 2],
            cursor_warp: None,
            input: Default::default(),
            draw_device: Value::Void,
            registered_objects: Vec::new(),
            invalidating: false,
            resize_pending: false,
            layered_image: None,
            mask_region: None,
            mask_generation: 0,
        }
    }
}
pub(crate) fn register(vm: &mut Vm) -> Result<()> {
    vm.register_class("Window", crate::NativeDomain::Window.tag())?
        .ro_properties(&["mainWindow", "HWND", "primaryLayer"])?
        .methods(&[
            "Window",
            "finalize",
            "add",
            "remove",
            "setInnerSize",
            "setSize",
            "setZoom",
            "setPos",
            "setLayerPos",
            "setMaskRegion",
            "removeMaskRegion",
            "update",
            "showModal",
            "onResize",
            "onClick",
            "onDoubleClick",
            "onMouseDown",
            "onMouseUp",
            "onMouseMove",
            "onMouseEnter",
            "onMouseLeave",
            "onMouseWheel",
            "onKeyDown",
            "onKeyUp",
            "onKeyPress",
            "onActivate",
            "onDeactivate",
            "onCloseQuery",
            "close",
            "hideMouseCursor",
            "postInputEvent",
        ])?
        .rw_properties(&[
            "focusedLayer",
            "mouseCursorState",
            "fullScreen",
            "visible",
            "caption",
            "borderStyle",
            "innerSunken",
            "showScrollBars",
            "innerWidth",
            "innerHeight",
            "width",
            "height",
            "zoomNumer",
            "zoomDenom",
            "left",
            "top",
            "layerLeft",
            "layerTop",
        ])?;
    Ok(())
}
fn coordinate(value: &Value) -> Result<i32> {
    Ok(value.integer()? as i32)
}
fn dimension(value: &Value) -> Result<i32> {
    let value = coordinate(value)?;
    ensure!(value >= 0, "negative window dimension");
    if value > 32768 {
        return Err(unsupported("window dimension exceeds surface limit"));
    }
    Ok(value)
}
impl WindowState {
    pub fn client_rect(&self) -> [i32; 4] {
        let insets = self.effective_insets();
        [
            self.left.saturating_add(insets[0]),
            self.top.saturating_add(insets[1]),
            self.inner_width,
            self.inner_height,
        ]
    }
    pub fn window_rect(&self) -> [i32; 4] {
        let insets = self.effective_insets();
        [
            self.left,
            self.top,
            self.inner_width
                .saturating_add(insets[0])
                .saturating_add(insets[2]),
            self.inner_height
                .saturating_add(insets[1])
                .saturating_add(insets[3]),
        ]
    }
    pub fn normal_rect(&self) -> [i32; 4] {
        self.normal_bounds.unwrap_or_else(|| self.window_rect())
    }
    pub(crate) fn apply_show_command(&mut self, command: ShowCommand, work: [i32; 4]) {
        match command {
            ShowCommand::Maximize => {
                if !self.maximized {
                    if self.normal_bounds.is_none() {
                        self.normal_bounds = Some(self.window_rect());
                    }
                    self.left = work[0];
                    self.top = work[1];
                    self.set_outer_size(work[2], work[3]);
                }
                self.minimized = false;
                self.maximized = true;
                self.visible = true;
            }
            ShowCommand::Minimize => {
                if !self.minimized {
                    if self.normal_bounds.is_none() {
                        self.normal_bounds = Some(self.window_rect());
                    }
                    self.restore_maximized = self.maximized;
                    self.minimized = true;
                    self.maximized = false;
                    self.visible = true;
                }
            }
            ShowCommand::Restore => {
                if self.minimized && self.restore_maximized {
                    self.apply_show_command(ShowCommand::Maximize, work);
                } else {
                    if let Some([x, y, w, h]) = self.normal_bounds.take() {
                        self.left = x;
                        self.top = y;
                        self.set_outer_size(w, h);
                    }
                    self.minimized = false;
                    self.maximized = false;
                    self.visible = true;
                }
                self.restore_maximized = false;
            }
        }
    }
    fn effective_insets(&self) -> [i32; 4] {
        if self.is_full_screen() || self.border_style == 0 {
            [0; 4]
        } else {
            self.frame_insets
        }
    }
    pub fn is_full_screen(&self) -> bool {
        self.full_screen.is_some()
    }

    /// Destination rectangle for the primary layer in physical client pixels.
    /// A native presenter uses this same layout as a headless frame capture.
    pub fn draw_rect(&self, width: i32, height: i32) -> [i32; 4] {
        if self.fit_to_client {
            let (width, height) = (i64::from(width.max(1)), i64::from(height.max(1)));
            let (cw, ch) = (
                i64::from(self.inner_width.max(1)),
                i64::from(self.inner_height.max(1)),
            );
            let (w, h) = if cw * height <= ch * width {
                (cw, (cw * height / width).max(1))
            } else {
                ((ch * width / height).max(1), ch)
            };
            return [
                (((cw - w) / 2) as i32).saturating_add(scaled_offset(
                    self.layer_left,
                    w as i32,
                    width as i32,
                )),
                (((ch - h) / 2) as i32).saturating_add(scaled_offset(
                    self.layer_top,
                    h as i32,
                    height as i32,
                )),
                w as i32,
                h as i32,
            ];
        }
        let (scale, origin) = self
            .full_screen
            .as_ref()
            .map_or(([self.zoom_numer, self.zoom_denom], [0, 0]), |saved| {
                (saved.scale, saved.origin)
            });
        [
            origin[0].saturating_add(scaled_offset(self.layer_left, scale[0], scale[1])),
            origin[1].saturating_add(scaled_offset(self.layer_top, scale[0], scale[1])),
            mul_div(width, scale[0], scale[1]).max(1),
            mul_div(height, scale[0], scale[1]).max(1),
        ]
    }

    pub(crate) fn leave_full_screen(&mut self) {
        if let Some(saved) = self.full_screen.take() {
            self.left = saved.left;
            self.top = saved.top;
            self.set_size(saved.width, saved.height);
            self.visible = true;
        }
    }
    pub(crate) fn enter_full_screen(&mut self, screen: [i32; 4]) -> Result<()> {
        if self.is_full_screen() {
            return Ok(());
        }
        ensure!(
            screen[2] > 0 && screen[3] > 0 && screen[2] <= 32768 && screen[3] <= 32768,
            "invalid full-screen display size"
        );
        let (width, height) = (self.inner_width.max(1), self.inner_height.max(1));
        let (sw, sh) = (screen[2], screen[3]);
        let mut scale = if i64::from(sw) * i64::from(height) < i64::from(sh) * i64::from(width) {
            [sw, width]
        } else {
            [sh, height]
        };
        let ratio = scale[0] as f64 / scale[1] as f64;
        // Kirikiri avoids stretching for a negligible increase in size.
        if ratio > 1.0 && ratio < 1.034 {
            scale = [1, 1];
        }
        let target_width = (i64::from(width) * i64::from(scale[0]) / i64::from(scale[1])) as i32;
        let target_height = (i64::from(height) * i64::from(scale[0]) / i64::from(scale[1])) as i32;
        self.full_screen = Some(WindowedBounds {
            left: self.left,
            top: self.top,
            width: self.inner_width,
            height: self.inner_height,
            scale,
            origin: [(sw - target_width) / 2, (sh - target_height) / 2],
        });
        self.left = screen[0];
        self.top = screen[1];
        self.set_size(sw, sh);
        self.visible = true;
        self.minimized = false;
        Ok(())
    }
    fn set_zoom(&mut self, numer: i32, denom: i32) -> Result<()> {
        // Preserve the sign chosen by the original signed Euclidean algorithm.
        // Widen intermediates to avoid i32::MIN / -1 overflow.
        let (mut a, mut b) = (i64::from(numer), i64::from(denom));
        while b != 0 {
            (a, b) = (b, a % b);
        }
        ensure!(a != 0, "window zoom ratio is undefined (0/0)");
        self.zoom_numer = (i64::from(numer) / a) as i32;
        self.zoom_denom = (i64::from(denom) / a) as i32;
        Ok(())
    }

    pub(crate) fn call(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        ensure!(self.constructed, "Window constructor has not run");
        let arg = |index: usize| {
            args.get(index)
                .with_context(|| format!("Window.{name}: missing argument {index}"))
        };
        if let Some(key) = name.strip_prefix("get:") {
            return Ok(match key {
                "mouseCursorState" => Value::Integer(self.mouse_cursor_state.into()),
                "visible" => Value::Integer(i64::from(self.visible)),
                "fullScreen" => Value::Integer(self.is_full_screen().into()),
                "caption" => Value::string(&self.caption),
                "borderStyle" => Value::Integer(self.border_style.into()),
                "innerSunken" => Value::Integer(self.inner_sunken.into()),
                "showScrollBars" => Value::Integer(self.show_scroll_bars.into()),
                "innerWidth" => Value::Integer(self.inner_width.into()),
                "innerHeight" => Value::Integer(self.inner_height.into()),
                "width" => Value::Integer(self.window_rect()[2].into()),
                "height" => Value::Integer(self.window_rect()[3].into()),
                "zoomNumer" => Value::Integer(self.zoom_numer.into()),
                "zoomDenom" => Value::Integer(self.zoom_denom.into()),
                "left" => Value::Integer(self.left.into()),
                "top" => Value::Integer(self.top.into()),
                "layerLeft" => Value::Integer(self.layer_left.into()),
                "layerTop" => Value::Integer(self.layer_top.into()),
                "primaryLayer" => {
                    ensure!(self.primary_layer != Value::NULL, "Window has no layer");
                    self.primary_layer.clone()
                }
                "drawDevice" => self.draw_device.clone(),
                _ => return Err(unsupported(format!("unsupported Window property: {key}"))),
            });
        }
        match name {
            "finalize" => {}
            "add" | "remove" => {
                let object = arg(0)?;
                ensure!(
                    matches!(object, Value::Object(_)),
                    "Window.{name} requires an Object"
                );
                if !self.invalidating {
                    if name == "remove" {
                        self.registered_objects.retain(|value| value != object);
                    } else if !self.registered_objects.contains(object) {
                        ensure!(
                            self.registered_objects.len() < 100_000,
                            "Window object limit exceeded"
                        );
                        self.registered_objects.push(object.clone());
                    }
                }
            }
            "hideMouseCursor" => self.mouse_cursor_state = 1,
            "set:mouseCursorState" => self.mouse_cursor_state = coordinate(arg(0)?)?,
            "set:visible" => self.visible = arg(0)?.truth()?,
            "set:caption" => self.caption = arg(0)?.text(),
            "set:borderStyle" => self.border_style = coordinate(arg(0)?)?,
            "set:innerSunken" => self.inner_sunken = arg(0)?.truth()?,
            "set:showScrollBars" => self.show_scroll_bars = arg(0)?.truth()?,
            "set:innerWidth" => self.set_size(dimension(arg(0)?)?, self.inner_height),
            "set:innerHeight" => self.set_size(self.inner_width, dimension(arg(0)?)?),
            "set:width" => self.set_outer_size(dimension(arg(0)?)?, self.window_rect()[3]),
            "set:height" => self.set_outer_size(self.window_rect()[2], dimension(arg(0)?)?),
            "setSize" => self.set_outer_size(dimension(arg(0)?)?, dimension(arg(1)?)?),
            "set:zoomNumer" => self.set_zoom(coordinate(arg(0)?)?, self.zoom_denom)?,
            "set:zoomDenom" => self.set_zoom(self.zoom_numer, coordinate(arg(0)?)?)?,
            "setZoom" => self.set_zoom(coordinate(arg(0)?)?, coordinate(arg(1)?)?)?,
            "set:left" => self.left = coordinate(arg(0)?)?,
            "set:top" => self.top = coordinate(arg(0)?)?,
            "set:layerLeft" => self.layer_left = coordinate(arg(0)?)?,
            "set:layerTop" => self.layer_top = coordinate(arg(0)?)?,
            "setInnerSize" => self.set_size(dimension(arg(0)?)?, dimension(arg(1)?)?),
            "setPos" => {
                self.left = coordinate(arg(0)?)?;
                self.top = coordinate(arg(1)?)?;
            }
            "setLayerPos" => {
                let left = coordinate(arg(0)?)?;
                let top = coordinate(arg(1)?)?;
                self.layer_left = left;
                self.layer_top = top;
            }
            _ => bail!("unknown registered Window operation: {name}"),
        }
        Ok(Value::Void)
    }
    fn set_size(&mut self, width: i32, height: i32) {
        if (width, height) != (self.inner_width, self.inner_height) {
            self.inner_width = width;
            self.inner_height = height;
            self.resize_pending = true;
        }
    }
    fn set_outer_size(&mut self, width: i32, height: i32) {
        let [l, t, r, b] = self.effective_insets();
        self.set_size(
            width.saturating_sub(l).saturating_sub(r).max(0),
            height.saturating_sub(t).saturating_sub(b).max(0),
        );
    }
}

fn scaled_offset(value: i32, numer: i32, denom: i32) -> i32 {
    if denom == 0 {
        return 0;
    }
    // Layer placement uses signed integer division (truncation toward zero),
    // unlike the rounded MulDiv used for the destination size.
    (i64::from(value) * i64::from(numer) / i64::from(denom))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn mul_div(value: i32, numer: i32, denom: i32) -> i32 {
    // Win32 MulDiv rounds to the nearest integer and returns -1 on failure.
    if denom == 0 {
        return -1;
    }
    let product = i64::from(value) * i64::from(numer);
    let denominator = i64::from(denom).abs();
    let rounded = (product.abs() + denominator / 2) / denominator;
    let rounded = if (product < 0) != (denom < 0) {
        -rounded
    } else {
        rounded
    };
    i32::try_from(rounded).unwrap_or(-1)
}

impl crate::Services {
    pub(crate) fn window_full_screen(&mut self, id: usize, enabled: bool) -> Result<()> {
        ensure!(
            self.windows.get(&id).is_some_and(|w| w.constructed),
            "context has no constructed Window native instance"
        );
        if enabled {
            let screen = self
                .display_for_rect(self.windows[&id].window_rect(), true)
                .context("no full-screen display is available")?
                .bounds;
            ensure!(
                screen[2] > 0 && screen[3] > 0 && screen[2] <= 32768 && screen[3] <= 32768,
                "invalid full-screen display size"
            );
            for (&other, window) in &mut self.windows {
                if other != id {
                    window.leave_full_screen();
                }
            }
            self.windows
                .get_mut(&id)
                .unwrap()
                .enter_full_screen(screen)?;
        } else {
            self.windows.get_mut(&id).unwrap().leave_full_screen();
        }
        Ok(())
    }

    pub(crate) fn window_call(
        &mut self,
        vm: &mut Vm,
        operation: &str,
        context: &Value,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        if operation == "get:menu" {
            return self.window_menu(vm, context, budget);
        }
        if operation == "get:HWND" {
            return self.window_handle(context);
        }
        if operation == "get:mainWindow" {
            return Ok(self.main_window.map_or(Value::NULL, Value::bound_object));
        }
        let Value::Object(reference) = context else {
            anyhow::bail!("Window requires an object context")
        };
        let id = reference
            .object()
            .context("Window requires a non-null context")?;
        if operation == "@initialize" {
            self.windows.entry(id).or_default();
            return Ok(Value::Void);
        }
        if operation == "@invalidate" {
            if self.main_window == Some(id) {
                self.main_window = None;
            }
            self.cancel_window_timers(id);
            let registered = if let Some(window) = self.windows.get_mut(&id) {
                window.invalidating = true;
                std::mem::take(&mut window.registered_objects)
            } else {
                Vec::new()
            };
            for object in registered {
                if let Err(error) = vm.invalidate(&object, self, budget) {
                    if error.downcast_ref::<krkrz_tjs::VmAbort>().is_some()
                        || error.downcast_ref::<krkrz_tjs::VmExit>().is_some()
                    {
                        return Err(error);
                    }
                    self.messages.push(format!("{error:#}"));
                }
            }
            if let Some(window) = self.windows.get(&id) {
                let device = window.draw_device.clone();
                if matches!(device, Value::Object(_)) && device != Value::NULL {
                    vm.invalidate(&device, self, budget)?;
                }
            }
            self.windows.remove(&id);
            self.window_ex.windows.remove(&id);
            return Ok(Value::Void);
        }
        if matches!(operation, "get:focusedLayer" | "set:focusedLayer") {
            return self.window_focus(vm, id, operation == "set:focusedLayer", args, budget);
        }
        if operation == "set:fullScreen" {
            let enabled = args
                .first()
                .context("Window.fullScreen: missing value")?
                .truth()?;
            self.window_full_screen(id, enabled)?;
            return Ok(Value::Void);
        }
        if operation == "set:drawDevice" {
            let value = args
                .first()
                .context("Window.drawDevice: missing value")?
                .clone();
            self.set_draw_device(vm, id, value, budget)?;
            return Ok(Value::Void);
        }
        if operation == "update" {
            let window = self
                .windows
                .get(&id)
                .filter(|window| window.constructed)
                .context("Window.update requires a constructed Window")?;
            if let Some(root) = crate::layer::object(&window.primary_layer)? {
                self.layer_before_completion(vm, root, budget)?;
            }
            return Ok(Value::Void);
        }
        if operation == "showModal" {
            return self.show_window_modal(vm, context, budget);
        }
        if operation == "setMaskRegion" {
            let threshold = match args.first() {
                Some(value) if *value != Value::Void => coordinate(value)?,
                _ => 1,
            };
            let root = {
                let window = self
                    .windows
                    .get(&id)
                    .filter(|w| w.constructed)
                    .context("Window.setMaskRegion requires a constructed Window")?;
                crate::layer::object(&window.primary_layer)?
                    .context("Window.setMaskRegion requires a primary Layer")?
            };
            let region = self.layer_mask_region(root, threshold, budget)?;
            let window = self.windows.get_mut(&id).unwrap();
            window.mask_region = Some(region);
            window.mask_generation = window.mask_generation.wrapping_add(1);
            return Ok(Value::Void);
        }
        if operation == "removeMaskRegion" {
            let window = self
                .windows
                .get_mut(&id)
                .filter(|w| w.constructed)
                .context("Window.removeMaskRegion requires a constructed Window")?;
            window.mask_region = None;
            window.mask_generation = window.mask_generation.wrapping_add(1);
            return Ok(Value::Void);
        }
        let first_window = !self
            .windows
            .values()
            .any(|window| window.constructed && !window.invalidating);
        let window = self
            .windows
            .get_mut(&id)
            .context("context has no Window native instance")?;
        if operation == "Window" {
            if args
                .first()
                .is_some_and(|v| !matches!(v, Value::Void) && *v != Value::NULL)
            {
                return Err(unsupported("parented windows are not implemented"));
            }
            ensure!(!window.constructed, "Window constructor has already run");
            let system = vm.global("System").context("System namespace is missing")?;
            window.caption = vm
                .get_member(&system, &Value::string("title"), false)?
                .text();
            window.constructed = true;
            if first_window {
                self.main_window = Some(id);
            }
            let class = self
                .draw_devices
                .class
                .clone()
                .context("BasicDrawDevice class is missing")?;
            let device = vm.construct(&class, &[], self, budget)?;
            self.set_draw_device(vm, id, device, budget)?;
            return Ok(Value::Void);
        }
        if operation == "close" {
            let callback = vm.get_member(context, &Value::string("onCloseQuery"), false)?;
            vm.call_function(&callback, context, &[Value::Integer(1)], self, budget)?;
            return Ok(Value::Void);
        }
        if operation == "onCloseQuery" {
            if args.first().is_some_and(|v| v.truth().unwrap_or(false)) {
                if window.modal {
                    window.modal = false;
                    window.visible = false;
                } else if self.input_dispatch_depth != 0 {
                    window.close_pending = true;
                } else {
                    vm.invalidate(context, self, budget)?;
                }
            }
            return Ok(Value::Void);
        }
        if operation == "postInputEvent" {
            use crate::layer::input::PostedKeyEvent;
            let name = args
                .first()
                .context("postInputEvent requires an event name")?
                .text();
            ensure!(
                matches!(name.as_str(), "onKeyDown" | "onKeyUp" | "onKeyPress"),
                "postInputEvent: unknown event {name}"
            );
            let params = args
                .get(1)
                .context("postInputEvent requires event parameters")?;
            let parameter = |vm: &mut Vm, name: &str| -> Result<u32> {
                let member = Value::string(name);
                ensure!(
                    vm.has_member(params, &member)?,
                    "postInputEvent requires {name}"
                );
                Ok(vm.get_member(params, &member, false)?.integer()? as u32)
            };
            let key = parameter(vm, "key")?;
            let event = if name == "onKeyPress" {
                PostedKeyEvent::Press { key: key as u16 }
            } else {
                let shift = parameter(vm, "shift")?;
                if name == "onKeyDown" {
                    PostedKeyEvent::Down { key, shift }
                } else {
                    PostedKeyEvent::Up { key, shift }
                }
            };
            self.events
                .post(id, crate::scheduler::EventKind::Input(event), 0)?;
            return Ok(Value::Void);
        }
        if let Some(keys) = crate::layer::input::window_event_keys(operation) {
            ensure!(window.constructed, "Window constructor has not run");
            // WindowIntf's default event methods forward an event Dictionary
            // to `action`. An absent action is ignored by the native engine.
            let action = vm.get_member(context, &Value::string("action"), true)?;
            if !matches!(action, Value::Void) {
                let event = vm.new_dictionary()?;
                vm.set_member(&event, &Value::string("type"), Value::string(operation))?;
                vm.set_member(&event, &Value::string("target"), Value::bound_object(id))?;
                for (key, value) in keys.iter().zip(args) {
                    vm.set_member(&event, &Value::string(key), value.clone())?;
                }
                return vm.call_function(&action, context, &[event], self, budget);
            }
            return Ok(Value::Void);
        }
        window.call(operation, args)
    }
}

impl WindowState {
    pub fn gc_trace(&self, out: &mut Vec<Value>) {
        // The layer manager stores Primary without AddRef.
        out.push(self.draw_device.clone());
        out.extend(self.registered_objects.iter().cloned());
        self.input.gc_trace(out);
    }
}
