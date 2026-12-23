//! CPU layer completion. Layer face/clip/holdAlpha affect drawing into a
//! surface; display type/opacity/parent bounds affect tree composition.
use super::*;

/// One native window's last completed visual state. Does not retain pixel
/// buffers or script objects. Use a separate state for each Session/window.
#[derive(Default)]
pub struct WindowFrameState {
    snapshot: Option<FrameSnapshot>,
}

#[derive(PartialEq)]
struct FrameSnapshot {
    root: usize,
    rect: [i32; 4],
    mask_generation: u64,
    layers: Vec<LayerSnapshot>,
}

// A Weak keeps the allocation identity unique without retaining the bitmap.
// Arc::make_mut dissociates weak references even for an otherwise unique image,
// so in-place drawing also changes this identity, without copying pixel bytes.
struct ImageIdentity(std::sync::Weak<Image>);
impl PartialEq for ImageIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

#[derive(PartialEq)]
struct LayerSnapshot {
    id: usize,
    children: Vec<usize>,
    bounds: [i32; 4],
    image_origin: [i32; 2],
    image: Option<ImageIdentity>,
    kind: i32,
    opacity: i32,
    visible: bool,
    neutral: [u8; 4],
}

#[derive(Clone, Copy)]
pub(super) struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}
impl Rect {
    fn intersection(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let w = (self.x + self.w).min(other.x + other.w) - x;
        let h = (self.y + self.h).min(other.y + other.h) - y;
        (w > 0 && h > 0).then_some(Self { x, y, w, h })
    }
}
fn charge(budget: &mut u64, count: u64) -> Result<()> {
    crate::charge_budget(budget, count, "layer composition")
}

impl FrameSnapshot {
    fn matches(
        &self,
        layers: &BTreeMap<usize, Layer>,
        window_id: usize,
        root: usize,
        rect: [i32; 4],
        mask_generation: u64,
    ) -> bool {
        if self.root != root || self.rect != rect || self.mask_generation != mask_generation {
            return false;
        }
        let mut iter = self.layers.iter();
        for (&id, l) in layers.iter().filter(|(_, l)| l.window == window_id) {
            let Some(prev) = iter.next() else {
                return false;
            };
            let same_image = match (&prev.image, &l.image) {
                (None, None) => true,
                (Some(prev_id), Some(img)) => prev_id.0.as_ptr() == Arc::as_ptr(img),
                _ => false,
            };
            if prev.id != id
                || prev.bounds != [l.left, l.top, l.width, l.height]
                || prev.image_origin != [l.image_left, l.image_top]
                || !same_image
                || prev.kind != l.kind
                || prev.opacity != l.opacity
                || prev.visible != l.visible
                || prev.neutral != l.neutral
                || prev.children != l.children
            {
                return false;
            }
        }
        iter.next().is_none()
    }
}

impl Services {
    fn layer_self_image(
        &self,
        id: usize,
        rect: Rect,
        budget: &mut u64,
        depth: usize,
        live_bytes: usize,
    ) -> Result<Image> {
        ensure!(depth < 128, "layer composition nesting limit exceeded");
        let n = pixel_count(rect.w as i32, rect.h as i32)?;
        ensure!(
            live_bytes + n * 4 <= MAX_LAYER_IMAGE_BYTES,
            "layer composition memory limit exceeded"
        );
        charge(budget, n as u64)?;
        let layer = self
            .layers
            .get(&id)
            .context("composition source is not a Layer")?;
        if let Some(image) = &layer.image {
            let img_l = layer.image_left as i64;
            let img_t = layer.image_top as i64;
            let img_w = image.width as i64;
            let img_h = image.height as i64;
            if img_l == rect.x && img_t == rect.y && img_w == rect.w && img_h == rect.h {
                return Ok(image.as_ref().clone());
            }
            if img_l <= rect.x
                && img_t <= rect.y
                && img_l + img_w >= rect.x + rect.w
                && img_t + img_h >= rect.y + rect.h
            {
                let mut rgba = Vec::with_capacity(n * 4);
                let sx = (rect.x - img_l) as usize;
                let row_bytes = rect.w as usize * 4;
                let stride = image.width as usize * 4;
                for y in 0..rect.h {
                    let sy = (rect.y + y - img_t) as usize;
                    let src = sy * stride + sx * 4;
                    rgba.extend_from_slice(&image.rgba[src..src + row_bytes]);
                }
                return Ok(Image {
                    width: rect.w as u32,
                    height: rect.h as u32,
                    rgba,
                });
            }
        }
        let mut result = Image {
            width: rect.w as u32,
            height: rect.h as u32,
            rgba: layer.neutral.repeat(n),
        };
        if let Some(image) = &layer.image {
            let left = 0.max(layer.image_left as i64 - rect.x);
            let right = rect
                .w
                .min(layer.image_left as i64 + image.width as i64 - rect.x);
            if right > left {
                let len = (right - left) as usize * 4;
                let y0 = 0.max(layer.image_top as i64 - rect.y);
                let y1 = rect
                    .h
                    .min(layer.image_top as i64 + image.height as i64 - rect.y);
                for y in y0..y1 {
                    let sy = rect.y + y - layer.image_top as i64;
                    let src = (sy * image.width as i64 + rect.x + left - layer.image_left as i64)
                        as usize
                        * 4;
                    let dst = (y * rect.w + left) as usize * 4;
                    result.rgba[dst..dst + len].copy_from_slice(&image.rgba[src..src + len]);
                }
            }
        }
        Ok(result)
    }

    pub(super) fn layer_complete(
        &self,
        id: usize,
        rect: Rect,
        budget: &mut u64,
        depth: usize,
        live_bytes: usize,
    ) -> Result<Image> {
        // Displacement effects sample other pixels. Complete the whole transition
        // surface before cropping a partial parent/dirty rectangle.
        let layer = &self.layers[&id];
        if let Some(t) = &layer.transition
            && t.needs_full_surface()
        {
            let full = if t.with_children {
                Rect {
                    x: 0,
                    y: 0,
                    w: layer.width as i64,
                    h: layer.height as i64,
                }
            } else {
                let image = layer.bitmap()?;
                Rect {
                    x: layer.image_left as i64,
                    y: layer.image_top as i64,
                    w: image.width as i64,
                    h: image.height as i64,
                }
            };
            if [rect.x, rect.y, rect.w, rect.h] != [full.x, full.y, full.w, full.h] {
                let complete = self.layer_complete(id, full, budget, depth + 1, live_bytes)?;
                let mut result = self.layer_self_image(
                    id,
                    rect,
                    budget,
                    depth,
                    live_bytes + complete.rgba.len(),
                )?;
                for y in 0..rect.h {
                    let sy = rect.y + y - full.y;
                    if sy < 0 || sy >= full.h {
                        continue;
                    }
                    let left = (full.x - rect.x).max(0);
                    let right = (full.x + full.w - rect.x).min(rect.w);
                    if right <= left {
                        continue;
                    }
                    let src = ((sy * full.w) + (rect.x + left - full.x)) as usize * 4;
                    let dst = (y * rect.w + left) as usize * 4;
                    let len = (right - left) as usize * 4;
                    result.rgba[dst..dst + len].copy_from_slice(&complete.rgba[src..src + len]);
                }
                return Ok(result);
            }
        }
        let mut result = self.layer_self_image(id, rect, budget, depth, live_bytes)?;
        let layer = &self.layers[&id];
        let bytes = live_bytes + result.rgba.len();
        if let Some(t) = &layer.transition
            && !t.with_children
        {
            let src_layer = self
                .layers
                .get(&t.source)
                .context("transition source was invalidated")?;
            let source = self.layer_self_image(
                t.source,
                Rect {
                    x: rect.x - layer.image_left as i64 + src_layer.image_left as i64,
                    y: rect.y - layer.image_top as i64 + src_layer.image_top as i64,
                    ..rect
                },
                budget,
                depth + 1,
                bytes,
            )?;
            t.blend(
                &mut result,
                &source,
                layer.kind,
                [
                    rect.x - layer.image_left as i64,
                    rect.y - layer.image_top as i64,
                ],
            );
        }
        self.layer_draw_children(
            id,
            &mut result,
            [0, 0],
            rect,
            layer.kind,
            rect.x,
            budget,
            depth,
            bytes,
        )?;
        if let Some(t) = &layer.transition
            && t.with_children
        {
            let source = if t.source == id {
                result.clone()
            } else {
                self.layer_complete(t.source, rect, budget, depth + 1, bytes)?
            };
            t.blend(&mut result, &source, layer.kind, [rect.x, rect.y]);
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn layer_draw_children(
        &self,
        id: usize,
        target: &mut Image,
        dst_offset: [usize; 2],
        rect: Rect,
        target_kind: i32,
        origin_x: i64,
        budget: &mut u64,
        depth: usize,
        live_bytes: usize,
    ) -> Result<()> {
        ensure!(depth < 128, "layer composition nesting limit exceeded");
        let face = match target_kind {
            2 | 13 | 16 => 0,
            12 => 4,
            _ => 1,
        };
        for child in &self.layers[&id].children {
            charge(budget, 1)?;
            let layer = &self.layers[child];
            if layer.visible
                && layer.opacity != 0
                && let Some(clipped) = rect.intersection(Rect {
                    x: layer.left as i64,
                    y: layer.top as i64,
                    w: layer.width as i64,
                    h: layer.height as i64,
                })
            {
                let local = Rect {
                    x: clipped.x - layer.left as i64,
                    y: clipped.y - layer.top as i64,
                    ..clipped
                };
                let rel_x = (clipped.x - rect.x) as usize;
                let rel_y = (clipped.y - rect.y) as usize;
                let dx = dst_offset[0] + rel_x;
                let dy = dst_offset[1] + rel_y;
                if matches!(layer.kind, 0 | 6 | 7) {
                    // Binders forward child pixels directly into `target` in-place,
                    // preserving nesting, memory, and budget bounds without an extra copy.
                    let bytes = piece_bytes(clipped);
                    ensure!(
                        live_bytes + bytes <= MAX_LAYER_IMAGE_BYTES,
                        "layer composition memory limit exceeded"
                    );
                    charge(budget, bytes as u64 / 4)?;
                    self.layer_draw_children(
                        *child,
                        target,
                        [dx, dy],
                        local,
                        target_kind,
                        origin_x + rel_x as i64,
                        budget,
                        depth + 1,
                        live_bytes + bytes,
                    )?;
                } else if !matches!(layer.kind, 1 | 2 | 12 | 16) {
                    return Err(unsupported(format!(
                        "layer composition blend type {}",
                        layer.kind
                    )));
                } else {
                    let hold = layer.kind == 16 && face != 1;
                    let leaf_image = layer.image.as_deref().filter(|img| {
                        layer.transition.is_none()
                            && layer.children.is_empty()
                            && layer.image_left as i64 <= local.x
                            && layer.image_top as i64 <= local.y
                            && layer.image_left as i64 + img.width as i64 >= local.x + local.w
                            && layer.image_top as i64 + img.height as i64 >= local.y + local.h
                    });
                    if let Some(src_img) = leaf_image {
                        ensure!(depth + 1 < 128, "layer composition nesting limit exceeded");
                        let n = pixel_count(local.w as i32, local.h as i32)?;
                        ensure!(
                            live_bytes + n * 4 <= MAX_LAYER_IMAGE_BYTES,
                            "layer composition memory limit exceeded"
                        );
                        charge(budget, n as u64)?;
                        let sx = (local.x - layer.image_left as i64) as usize;
                        let sy0 = (local.y - layer.image_top as i64) as usize;
                        let len = local.w as usize * 4;
                        let src_stride = src_img.width as usize * 4;
                        let dst_stride = target.width as usize * 4;
                        let blend_x = (origin_x + rel_x as i64) as usize;
                        for row in 0..local.h as usize {
                            let d_start = (dy + row) * dst_stride + dx * 4;
                            let s_start = (sy0 + row) * src_stride + sx * 4;
                            super::blit::blend_row(
                                &mut target.rgba[d_start..d_start + len],
                                &src_img.rgba[s_start..s_start + len],
                                blend_x,
                                face,
                                layer.kind,
                                layer.opacity,
                                hold,
                            );
                        }
                    } else {
                        let source =
                            self.layer_complete(*child, local, budget, depth + 1, live_bytes)?;
                        let len = source.width as usize * 4;
                        let dst_stride = target.width as usize * 4;
                        let blend_x = (origin_x + rel_x as i64) as usize;
                        for row in 0..source.height as usize {
                            let d_start = (dy + row) * dst_stride + dx * 4;
                            super::blit::blend_row(
                                &mut target.rgba[d_start..d_start + len],
                                &source.rgba[row * len..(row + 1) * len],
                                blend_x,
                                face,
                                layer.kind,
                                layer.opacity,
                                hold,
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn layer_piled_copy(
        &mut self,
        vm: &mut Vm,
        id: usize,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        ensure!(args.len() >= 7, "Layer.piledCopy: missing arguments");
        let source = object(&args[2])?.context("piledCopy source is null")?;
        let src = self
            .layers
            .get(&source)
            .context("piledCopy source is not a Layer")?;
        src.bitmap()?;
        let dst = &self.layers[&id];
        let image = dst.bitmap()?;
        let (dx, dy, sx, sy, w, h) = (
            int(&args[0])? as i64,
            int(&args[1])? as i64,
            int(&args[3])? as i64,
            int(&args[4])? as i64,
            int(&args[5])? as i64,
            int(&args[6])? as i64,
        );
        let left = 0.max(-sx).max(-dx).max(dst.clip[0] as i64 - dx);
        let top = 0.max(-sy).max(-dy).max(dst.clip[1] as i64 - dy);
        let right = w
            .min(src.width as i64 - sx)
            .min(image.width as i64 - dx)
            .min(dst.clip[2] as i64 - dx);
        let bottom = h
            .min(src.height as i64 - sy)
            .min(image.height as i64 - dy)
            .min(dst.clip[3] as i64 - dy);
        if right <= left || bottom <= top {
            return Ok(Value::Void);
        }
        let rect = Rect {
            x: sx + left,
            y: sy + top,
            w: right - left,
            h: bottom - top,
        };
        // Complete returns the MainImage directly for an unoffset leaf. It
        // does not run paint events or advance a transition on that path.
        let direct = src.image_left == 0
            && src.image_top == 0
            && src.bitmap()?.width == src.width as u32
            && src.bitmap()?.height == src.height as u32
            && !src
                .children
                .iter()
                .any(|c| self.layers[c].visible && self.layers[c].opacity != 0);
        let mut pixels = if direct {
            self.layer_self_image(source, rect, budget, 0, 0)?
        } else {
            self.layer_before_completion(vm, source, budget)?;
            let pixels = self.layer_complete(source, rect, budget, 0, 0)?;
            self.layer_after_completion(vm, source, budget)?;
            pixels
        };
        let available = image_available(&self.layers, id);
        let dst = self
            .layers
            .get_mut(&id)
            .context("piledCopy destination was invalidated")?;
        dst.prepare_image_write(available)?;
        copy_region(
            Arc::make_mut(dst.image.as_mut().unwrap()),
            &mut pixels,
            dx + left,
            dy + top,
            true,
        );
        dst.image_modified = true;
        Ok(Value::Void)
    }
}
fn piece_bytes(rect: Rect) -> usize {
    (rect.w * rect.h * 4) as usize
}
fn copy_region(target: &mut Image, piece: &mut Image, x: i64, y: i64, write: bool) {
    let left = 0.max(-x);
    let top = 0.max(-y);
    let right = (piece.width as i64).min(target.width as i64 - x);
    let bottom = (piece.height as i64).min(target.height as i64 - y);
    if right <= left || bottom <= top {
        return;
    }
    let len = (right - left) as usize * 4;
    for row in top..bottom {
        let start = ((y + row) * target.width as i64 + x + left) as usize * 4;
        let piece_start = (row * piece.width as i64 + left) as usize * 4;
        let large = &mut target.rgba[start..start + len];
        let small = &mut piece.rgba[piece_start..piece_start + len];
        if write {
            large.copy_from_slice(small);
        } else {
            small.copy_from_slice(large);
        }
    }
}

impl crate::Session {
    /// Run paint callbacks, then complete only changed visual state. Timers,
    /// audio and transition callbacks still run through the normal host tick.
    /// Active transitions and video overlays conservatively complete every frame.
    pub fn capture_window_if_changed(
        &mut self,
        window: &Value,
        state: &mut WindowFrameState,
    ) -> Result<Option<Image>> {
        self.prepare_window_paint(window)?;
        let id = object(window)?.context("capture requires a Window")?;
        let window_state = self
            .services
            .windows
            .get(&id)
            .context("capture requires a Window")?;
        let root = object(&window_state.primary_layer)?.context("window has no primary Layer")?;
        let root_layer = &self.services.layers[&root];
        let dynamic = window_state.layered_image.is_some()
            || self
                .services
                .layers
                .values()
                .any(|l| l.window == id && l.transition.is_some())
            || self
                .services
                .videos
                .values()
                .any(|v| v.overlay(id).is_some());
        let rect = window_state.draw_rect(root_layer.width, root_layer.height);
        let mask_generation = window_state.mask_generation;
        if !dynamic
            && state.snapshot.as_ref().is_some_and(|prev| {
                prev.matches(&self.services.layers, id, root, rect, mask_generation)
            })
        {
            return Ok(None);
        }
        let snapshot = (!dynamic).then(|| FrameSnapshot {
            root,
            rect,
            mask_generation,
            layers: self
                .services
                .layers
                .iter()
                .filter(|(_, l)| l.window == id)
                .map(|(&id, l)| LayerSnapshot {
                    id,
                    children: l.children.clone(),
                    bounds: [l.left, l.top, l.width, l.height],
                    image_origin: [l.image_left, l.image_top],
                    image: l
                        .image
                        .as_ref()
                        .map(|image| ImageIdentity(Arc::downgrade(image))),
                    kind: l.kind,
                    opacity: l.opacity,
                    visible: l.visible,
                    neutral: l.neutral,
                })
                .collect(),
        });
        let image = self.capture_window_prepared(window)?;
        // Completion callbacks can change the tree. Keep the pre-completion
        // snapshot so those changes cause another frame on the next tick.
        state.snapshot = snapshot;
        Ok(Some(image))
    }

    /// Complete the native Layer tree into an RGBA surface shared by replay and
    /// native presentation. The root's own opacity and visibility are ignored.
    pub fn capture_window(&mut self, window: &Value) -> Result<Image> {
        self.prepare_window_paint(window)?;
        self.capture_window_prepared(window)
    }
    pub(super) fn capture_window_prepared(&mut self, window: &Value) -> Result<Image> {
        self.services
            .capture_window_prepared(&mut self.vm, window, &mut self.budget)
    }
}

impl Services {
    pub(crate) fn layer_mask_region(
        &self,
        root: usize,
        threshold: i32,
        budget: &mut u64,
    ) -> Result<crate::window::MaskRegion> {
        let layer = self
            .layers
            .get(&root)
            .context("Window.setMaskRegion requires a live primary Layer")?;
        let image = layer.bitmap()?;
        let pixels = (layer.width.max(0) as u64).saturating_mul(layer.height.max(0) as u64);
        charge(budget, pixels)?;
        Ok(crate::window::MaskRegion::from_layer(
            layer.width,
            layer.height,
            layer.image_left,
            layer.image_top,
            image,
            threshold,
        ))
    }

    pub(crate) fn capture_window_prepared(
        &mut self,
        vm: &mut Vm,
        window: &Value,
        budget: &mut u64,
    ) -> Result<Image> {
        let window_id = object(window)?.context("capture requires a Window")?;
        let window = self
            .windows
            .get(&window_id)
            .context("capture requires a Window")?;
        if let Some(image) = &window.layered_image {
            charge(budget, (image.rgba.len() / 4) as u64)?;
            let mut image = image.as_ref().clone();
            // layeredwindow consumes bottom-up DIB rows. The compositor and
            // both native presenters use top-down RGBA rows.
            super::flip::flip_rows(
                &mut image.rgba,
                image.width as usize * 4,
                image.height as usize,
            );
            return Ok(image);
        }
        let root = object(&window.primary_layer)?.context("window has no primary Layer")?;
        let layer = &self.layers[&root];
        let mut image = self.layer_complete(
            root,
            Rect {
                x: 0,
                y: 0,
                w: layer.width as i64,
                h: layer.height as i64,
            },
            budget,
            0,
            0,
        )?;
        self.layer_after_completion(vm, root, budget)?;
        for video in self.videos.values() {
            if let Some((frame, [x, y, width, height])) = video.overlay(window_id)
                && width > 0
                && height > 0
            {
                let left = i64::from(x).max(0);
                let top = i64::from(y).max(0);
                let right = (i64::from(x) + i64::from(width)).min(i64::from(image.width));
                let bottom = (i64::from(y) + i64::from(height)).min(i64::from(image.height));
                if left < right && top < bottom {
                    charge(budget, ((right - left) * (bottom - top)) as u64)?;
                    let x_map: Vec<usize> = (left..right)
                        .map(|dx| {
                            ((dx - i64::from(x)) * i64::from(frame.width) / i64::from(width))
                                as usize
                                * 4
                        })
                        .collect();
                    let dst_stride = image.width as usize * 4;
                    let src_stride = frame.width as usize * 4;
                    let dst_left = left as usize * 4;
                    for dy in top..bottom {
                        let sy = ((dy - i64::from(y)) * i64::from(frame.height) / i64::from(height))
                            as usize;
                        let src_row = &frame.rgba[sy * src_stride..(sy + 1) * src_stride];
                        let dst_row = &mut image.rgba[dy as usize * dst_stride + dst_left..];
                        for (i, &sx) in x_map.iter().enumerate() {
                            dst_row[i * 4..i * 4 + 4].copy_from_slice(&src_row[sx..sx + 4]);
                        }
                    }
                }
            }
        }
        if let Some(mask) = self
            .windows
            .get(&window_id)
            .and_then(|window| window.mask_region.as_ref())
        {
            charge(budget, (image.rgba.len() / 4) as u64)?;
            mask.apply(&mut image);
        }
        Ok(image)
    }
}
