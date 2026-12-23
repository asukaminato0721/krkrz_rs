//! Area downsampling through fast_image_resize, with the plugin's clipping rules.
use super::*;

struct Axis {
    offset: usize,
    count: u32,
    source: f64,
    extent: f64,
    dest: f64,
    size: f64,
}
struct Span {
    offset: usize,
    count: u32,
    source: f64,
    extent: f64,
}
impl Axis {
    fn spans(&self) -> Vec<Span> {
        let begin = self.offset as f64;
        let end = begin + self.count as f64;
        let mut cuts = [
            begin,
            self.dest.ceil().clamp(begin, end),
            (self.dest + self.size).floor().clamp(begin, end),
            end,
        ];
        cuts.sort_by(f64::total_cmp);
        cuts.windows(2)
            .filter_map(|p| {
                if p[1] <= p[0] {
                    return None;
                }
                let first = ((p[0] - self.dest) / self.size * self.extent).clamp(0.0, self.extent);
                let last = ((p[1] - self.dest) / self.size * self.extent).clamp(0.0, self.extent);
                Some(Span {
                    offset: p[0] as usize - self.offset,
                    count: (p[1] - p[0]) as u32,
                    source: self.source + first,
                    extent: last - first,
                })
            })
            .collect()
    }
}
fn axis(
    mut dest: f64,
    mut size: f64,
    mut src: i64,
    mut count: i64,
    source: u32,
    target: u32,
) -> Option<Axis> {
    let scale = size / count as f64;
    if src < 0 {
        count += src;
        let cut = scale * -src as f64;
        dest += cut;
        size -= cut;
        src = 0;
    }
    let cut = (src + count - source as i64).max(0);
    count -= cut;
    size -= scale * cut as f64;
    if count <= 0 || size <= 0.0 {
        return None;
    }
    let begin = dest.trunc().max(0.0).min(target as f64);
    let end = (dest + size).ceil().min(target as f64);
    if end <= begin {
        return None;
    }
    let first = ((begin - dest) / scale).clamp(0.0, count as f64);
    let last = ((end - dest) / scale).clamp(0.0, count as f64);
    if last <= first {
        return None;
    }
    Some(Axis {
        offset: begin as usize,
        count: (end - begin) as u32,
        source: src as f64,
        extent: count as f64,
        dest,
        size,
    })
}
impl Services {
    pub(super) fn layer_shrink_copy(
        &mut self,
        id: usize,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        ensure!(args.len() >= 9, "Layer.shrinkCopy: missing arguments");
        let d: Vec<f64> = args[..4].iter().map(Value::real).collect::<Result<_>>()?;
        ensure!(
            d.iter()
                .all(|x| x.is_finite() && x.abs() <= i32::MAX as f64),
            "invalid shrinkCopy destination"
        );
        let source_id = object(&args[4])?.context("shrinkCopy source is null")?;
        let source = self
            .layers
            .get(&source_id)
            .context("shrinkCopy source is not a Layer")?
            .bitmap()?;
        let dest = self.layers[&id].bitmap()?;
        let (sx, sy, sw, sh) = (
            int(&args[5])? as i64,
            int(&args[6])? as i64,
            int(&args[7])? as i64,
            int(&args[8])? as i64,
        );
        ensure!(
            sw > 0 && sh > 0 && d[2] > 0.0 && d[3] > 0.0 && sw >= d[2] as i64 && sh >= d[3] as i64,
            "invalid shrinkCopy size"
        );
        // shrinkCopy writes the bitmap, ignoring draw face and Layer.clip.
        let Some(x) = axis(d[0], d[2], sx, sw, source.width, dest.width) else {
            return Ok(Value::Void);
        };
        let Some(y) = axis(d[1], d[3], sy, sh, source.height, dest.height) else {
            return Ok(Value::Void);
        };
        // Keep the requested scale when the enclosing integer rectangle has
        // partial edge pixels. Resizing the entire crop to x.count/y.count
        // would shift interior samples as well as the two fractional edges.
        let pixels = x.count as u64 * y.count as u64;
        let intermediate = source.width as u64 * y.count as u64;
        let tables =
            (source.width as u64 + source.height as u64 + x.count as u64 + y.count as u64) * 128;
        ensure!(
            (pixels * 2 + intermediate) * 4 + tables <= MAX_LAYER_IMAGE_BYTES as u64,
            "shrinkCopy temporary memory limit exceeded"
        );
        let mut output = vec![0u8; pixels as usize * 4];
        for ys in y.spans() {
            for xs in x.spans() {
                let part = super::stretch::resize(
                    source,
                    [xs.source, ys.source, xs.extent, ys.extent],
                    xs.count,
                    ys.count,
                    fast_image_resize::FilterType::Box,
                    budget,
                )?;
                let row_bytes = xs.count as usize * 4;
                for (row, data) in part.chunks_exact(row_bytes).enumerate() {
                    let start = ((ys.offset + row) * x.count as usize + xs.offset) * 4;
                    output[start..start + row_bytes].copy_from_slice(data);
                }
            }
        }
        // Fractional destination edges cover only part of the boundary pixel.
        // Interior pixels always have coverage 1.0, so scale only the boundary
        // rows and columns in O(W + H) instead of O(W * H).
        let coverage = |axis: &Axis, i: usize| {
            let pos = (axis.offset + i) as f64;
            ((pos + 1.0).min(axis.dest + axis.size) - pos.max(axis.dest)).clamp(0.0, 1.0)
        };
        let w = x.count as usize;
        let h = y.count as usize;
        let x_cov_first = coverage(&x, 0);
        let x_cov_last = coverage(&x, w.saturating_sub(1));
        let y_cov_first = coverage(&y, 0);
        let y_cov_last = coverage(&y, h.saturating_sub(1));
        if w > 0 && h > 0 {
            let px = output.as_chunks_mut::<4>().0;
            for (row_idx, yc) in [(0, y_cov_first), (h - 1, y_cov_last)] {
                if yc < 1.0 && (row_idx == 0 || h > 1) {
                    for col in 0..w {
                        let xc = if col == 0 {
                            x_cov_first
                        } else if col + 1 == w {
                            x_cov_last
                        } else {
                            1.0
                        };
                        let p = &mut px[row_idx * w + col];
                        p[3] = (p[3] as f64 * xc * yc).round() as u8;
                    }
                }
            }
            let y_start = usize::from(y_cov_first < 1.0);
            let y_end = h.saturating_sub(usize::from(h > 1 && y_cov_last < 1.0));
            for (col_idx, xc) in [(0, x_cov_first), (w - 1, x_cov_last)] {
                if xc < 1.0 && (col_idx == 0 || w > 1) {
                    for row_idx in y_start..y_end {
                        let p = &mut px[row_idx * w + col_idx];
                        p[3] = (p[3] as f64 * xc).round() as u8;
                    }
                }
            }
        }
        let available = image_available(&self.layers, id);
        let dst = self.layers.get_mut(&id).unwrap();
        dst.prepare_image_write(available)?;
        let bitmap = Arc::make_mut(dst.image.as_mut().unwrap());
        let width = x.count as usize * 4;
        if width > 0 {
            for (row, data) in output.chunks_exact(width).enumerate() {
                let start = ((y.offset + row) * bitmap.width as usize + x.offset) * 4;
                bitmap.rgba[start..start + width].copy_from_slice(data);
            }
            dst.image_modified = true;
        }
        Ok(Value::Void)
    }
}
