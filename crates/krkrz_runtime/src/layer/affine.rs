//! Affine rasterization through tiny-skia; Layer storage remains straight RGBA.
use super::*;
use tiny_skia::{
    BlendMode, FillRule, FilterQuality, Paint, PathBuilder, Pattern, Pixmap, Rect, SpreadMode,
    Transform,
};

impl Services {
    pub(super) fn layer_operate_affine(
        &mut self,
        id: usize,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        ensure!(args.len() >= 12, "Layer.operateAffine: missing arguments");
        let source = object(&args[0])?.context("operateAffine source is null")?;
        let source = self
            .layers
            .get(&source)
            .context("operateAffine source is not a Layer")?;
        let call = crate::CallArgs::new(args, "Layer.operateAffine");
        let mode = match call.opt_int(12, 128)? {
            128 => match source.kind {
                2..=5 | 8..=28 => source.kind,
                _ => 1,
            },
            mode => mode,
        };
        if !matches!(mode, 1 | 2 | 12 | 16) {
            return Err(unsupported(format!(
                "Layer.operateAffine blend mode {mode}"
            )));
        }
        let opacity = call.opt_int(13, 255)?.clamp(0, 255);
        if opacity == 0 {
            return Ok(Value::Void);
        }
        let mut affine = args[..12].to_vec();
        affine.push(Value::Integer(call.opt_int(14, 0)?.into()));
        self.layer_affine(id, &affine, Some((mode, opacity)), budget)
    }

    pub(super) fn layer_affine_copy(
        &mut self,
        id: usize,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        self.layer_affine(id, args, None, budget)
    }

    pub(super) fn layer_affine(
        &mut self,
        id: usize,
        args: &[Value],
        operation: Option<(i32, i32)>,
        budget: &mut u64,
    ) -> Result<Value> {
        ensure!(args.len() >= 12, "Layer.affineCopy: missing arguments");
        let src_id = object(&args[0])?.context("affineCopy source is null")?;
        let src = self
            .layers
            .get(&src_id)
            .context("affineCopy source is not a Layer")?
            .bitmap()?;
        let dst = &self.layers[&id];
        let image = dst.bitmap()?;
        let face = dst.draw_face();
        ensure!(matches!(face, 0 | 1 | 4), "affineCopy: invalid draw face");
        let hold = face == 1 && dst.hold_alpha;
        let (sx, sy, sw, sh) = (
            int(&args[1])? as i64,
            int(&args[2])? as i64,
            int(&args[3])? as i64,
            int(&args[4])? as i64,
        );
        if sw <= 0 || sh <= 0 {
            return Ok(Value::Void);
        }
        ensure!(
            sx >= 0 && sy >= 0 && sx + sw <= src.width as i64 && sy + sh <= src.height as i64,
            "affineCopy source rectangle outside image"
        );
        let coordinates: Vec<f64> = args[6..12].iter().map(Value::real).collect::<Result<_>>()?;
        ensure!(
            coordinates.iter().all(|v| v.is_finite()),
            "affineCopy coordinates must be finite"
        );
        let mut points = [[0.0; 2]; 3];
        if args[5].truth()? {
            let [a, b, c, d, tx, ty]: [f64; 6] = coordinates.try_into().unwrap();
            for (point, [x, y]) in points.iter_mut().zip([
                [-0.5, -0.5],
                [sw as f64 - 0.5, -0.5],
                [-0.5, sh as f64 - 0.5],
            ]) {
                *point = [a * x + c * y + tx, b * x + d * y + ty];
            }
        } else {
            for (point, coordinates) in points.iter_mut().zip(coordinates.as_chunks::<2>().0) {
                *point = *coordinates;
            }
        }
        ensure!(
            points
                .iter()
                .flatten()
                .all(|v| v.is_finite() && v.abs() < 16384.0),
            "affineCopy transformed coordinates exceed coordinate range"
        );
        let [a, b, d] = points;
        let mode = args.get(12).map(int).transpose()?.unwrap_or(0);
        let clear = args.get(13).map(Value::truth).transpose()?.unwrap_or(false);
        let clip = [
            dst.clip[0].max(0),
            dst.clip[1].max(0),
            dst.clip[2].min(image.width as i32),
            dst.clip[3].min(image.height as i32),
        ];
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return Ok(Value::Void);
        }
        let (width, height) = ((clip[2] - clip[0]) as u32, (clip[3] - clip[1]) as u32);
        let bounds = if mode & 16 != 0 {
            [0, 0, src.width as i64, src.height as i64]
        } else {
            [sx, sy, sw, sh]
        };
        let pixels = width as u64 * height as u64;
        let source_pixels = bounds[2] as u64 * bounds[3] as u64;
        ensure!(
            (pixels * 2 + source_pixels) * 4 <= MAX_LAYER_IMAGE_BYTES as u64,
            "affineCopy temporary memory limit exceeded"
        );
        crate::charge_budget(budget, pixels * 4 + source_pixels * 2, "affineCopy")?;
        let available = image_available(&self.layers, id);
        ensure!(
            image.rgba.len() + dst.province.as_ref().map_or(0, |p| p.pixels.len()) <= available,
            "session layer image memory limit exceeded"
        );
        let xx = (b[0] - a[0]) / sw as f64;
        let yx = (b[1] - a[1]) / sw as f64;
        let xy = (d[0] - a[0]) / sh as f64;
        let yy = (d[1] - a[1]) / sh as f64;
        let determinant = xx * yy - xy * yx;
        ensure!(
            determinant == 0.0
                || [xx, xy, yx, yy]
                    .iter()
                    .all(|v| (v / determinant).abs() <= 32768.0),
            "affineCopy sampling step exceeds coordinate range"
        );
        let transform = Transform::from_row(
            xx as f32,
            yx as f32,
            xy as f32,
            yy as f32,
            (a[0] + 0.5
                - (sx - bounds[0]) as f64 * xx
                - (sy - bounds[1]) as f64 * xy
                - clip[0] as f64) as f32,
            (a[1] + 0.5
                - (sx - bounds[0]) as f64 * yx
                - (sy - bounds[1]) as f64 * yy
                - clip[1] as f64) as f32,
        );
        let path = PathBuilder::from_rect(
            Rect::from_xywh(
                (sx - bounds[0]) as f32,
                (sy - bounds[1]) as f32,
                sw as f32,
                sh as f32,
            )
            .context("invalid affineCopy rectangle")?,
        );
        let quality = if mode & 15 >= 1 && !hold {
            FilterQuality::Bilinear
        } else {
            FilterQuality::Nearest
        };
        let mut input = Pixmap::new(bounds[2] as u32, bounds[3] as u32)
            .context("invalid affineCopy source size")?;
        let mut colors =
            Pixmap::new(width, height).context("invalid affineCopy destination size")?;
        let mut alphas = colors.clone();
        // Two opaque planes avoid a premultiply/unpremultiply round trip. copyRect
        // semantics preserve hidden RGB and additive-alpha channels independently.
        let bw = bounds[2] as usize;
        let bh = bounds[3] as usize;
        let bx0 = bounds[0] as usize;
        let by0 = bounds[1] as usize;
        let src_stride = src.width as usize;
        for (alpha, target) in [(false, &mut colors), (true, &mut alphas)] {
            let dst_px = input.data_mut().as_chunks_mut::<4>().0;
            for y in 0..bh {
                let s_row = src.rgba[((by0 + y) * src_stride + bx0) * 4
                    ..((by0 + y) * src_stride + bx0 + bw) * 4]
                    .as_chunks::<4>()
                    .0;
                let d_row = &mut dst_px[y * bw..(y + 1) * bw];
                if alpha {
                    for (d, s) in d_row.iter_mut().zip(s_row) {
                        *d = [s[3], s[3], s[3], 255];
                    }
                } else {
                    for (d, s) in d_row.iter_mut().zip(s_row) {
                        *d = [s[0], s[1], s[2], 255];
                    }
                }
            }
            if determinant != 0.0 {
                let paint = Paint {
                    shader: Pattern::new(
                        input.as_ref(),
                        SpreadMode::Pad,
                        quality,
                        1.0,
                        Transform::identity(),
                    ),
                    blend_mode: BlendMode::Source,
                    anti_alias: false,
                    ..Paint::default()
                };
                target.fill_path(&path, &paint, FillRule::Winding, transform, None);
            }
        }
        let dst = self.layers.get_mut(&id).unwrap();
        let hold_alpha = dst.hold_alpha;
        let neutral = dst.neutral;
        dst.prepare_image_write(available)?;
        let output = Arc::make_mut(dst.image.as_mut().unwrap());
        let w = width as usize;
        let out_stride = output.width as usize;
        let clip_x = clip[0] as usize;
        let clip_y = clip[1] as usize;
        for y in 0..height as usize {
            let row_start = y * w * 4;
            if let Some((mode, opacity)) = operation {
                // Blend contiguous covered spans so native row rounding and
                // destination alpha rules match operateRect after sampling.
                let mut x = 0;
                while x < w {
                    if colors.data()[row_start + x * 4 + 3] == 0 {
                        x += 1;
                    } else {
                        let start = x;
                        while x < w && colors.data()[row_start + x * 4 + 3] != 0 {
                            let i = row_start + x * 4;
                            colors.data_mut()[i + 3] = alphas.data()[i];
                            x += 1;
                        }
                        let target = ((y + clip_y) * out_stride + start + clip_x) * 4;
                        blit::blend_row(
                            &mut output.rgba[target..target + (x - start) * 4],
                            &colors.data()[row_start + start * 4..row_start + x * 4],
                            start + clip_x,
                            face,
                            mode,
                            opacity,
                            hold_alpha,
                        );
                    }
                }
            } else {
                let c_row = colors.data()[row_start..row_start + w * 4]
                    .as_chunks::<4>()
                    .0;
                let a_row = alphas.data()[row_start..row_start + w * 4]
                    .as_chunks::<4>()
                    .0;
                let out_start = ((y + clip_y) * out_stride + clip_x) * 4;
                let d_row = output.rgba[out_start..out_start + w * 4]
                    .as_chunks_mut::<4>()
                    .0;
                let count = if hold { 3 } else { 4 };
                for ((d, c), a) in d_row.iter_mut().zip(c_row).zip(a_row) {
                    if c[3] != 0 {
                        let px = [c[0], c[1], c[2], a[0]];
                        d[..count].copy_from_slice(&px[..count]);
                    } else if clear {
                        d[..count].copy_from_slice(&neutral[..count]);
                    }
                }
            }
        }
        dst.image_modified = true;
        Ok(Value::Void)
    }
}
