//! Box blur using summed-area tables and clipped neighborhoods.
use super::*;

struct SummedAreaTable {
    stride: usize,
    width: usize,
    height: usize,
    // Max layer size is 16M px -> max prefix sum 16_777_216 * 255 = 4_278_190_080 < u32::MAX.
    prefix: Vec<u32>,
}

impl SummedAreaTable {
    fn new(width: usize, height: usize) -> Self {
        let stride = width + 1;
        Self {
            stride,
            width,
            height,
            prefix: vec![0u32; stride * (height + 1)],
        }
    }

    fn refill(&mut self, mut sample: impl FnMut(usize, usize) -> u8) {
        let stride = self.stride;
        for y in 0..self.height {
            let prev_row = y * stride;
            let curr_row = (y + 1) * stride;
            let mut row_sum = 0u32;
            for x in 0..self.width {
                row_sum += u32::from(sample(x, y));
                self.prefix[curr_row + x + 1] = self.prefix[prev_row + x + 1] + row_sum;
            }
        }
    }

    #[inline]
    fn rect_sum(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> u32 {
        debug_assert!(x0 <= x1 && x1 <= self.width);
        debug_assert!(y0 <= y1 && y1 <= self.height);
        let top = y0 * self.stride;
        let bottom = y1 * self.stride;
        self.prefix[bottom + x1] + self.prefix[top + x0]
            - self.prefix[top + x1]
            - self.prefix[bottom + x0]
    }
}

impl Services {
    pub(super) fn layer_box_blur(
        &mut self,
        id: usize,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        let radius = |i| -> Result<usize> {
            Ok(match args.get(i) {
                None | Some(Value::Void) => 1,
                Some(v) => int(v)?.unsigned_abs() as usize,
            })
        };
        let (rx, ry) = (radius(0)?, radius(1)?);
        let layer = &self.layers[&id];
        let source = layer.bitmap()?;
        let [left, top, right, bottom] = layer.clip.map(|v| v as usize);
        if right <= left || bottom <= top || rx == 0 && ry == 0 {
            return Ok(Value::Void);
        }
        let area = (rx as u64 * 2 + 1)
            .checked_mul(ry as u64 * 2 + 1)
            .context("Layer.doBoxBlur area overflow")?;
        ensure!(
            area < 1 << 24,
            "Layer.doBoxBlur area must be smaller than 16 million pixels"
        );
        let (width, height) = (source.width as usize, source.height as usize);
        let (start, end) = (left.saturating_sub(rx), (right + rx).min(width));
        let (first, last) = (top.saturating_sub(ry), (bottom + ry).min(height));
        let (columns, rows) = (end - start, last - first);
        let out_w = right - left;
        let pixels = out_w * (bottom - top);
        ensure!(
            (columns + 1) * (rows + 1) * 8 + pixels * 4 <= MAX_LAYER_IMAGE_BYTES,
            "Layer.doBoxBlur temporary memory limit exceeded"
        );
        crate::charge_budget(
            budget,
            (columns * rows + pixels) as u64 * 4,
            "Layer.doBoxBlur",
        )?;
        let alpha = layer.draw_face() == 0;
        let mut output = vec![0; pixels * 4];
        let mut table = SummedAreaTable::new(columns, rows);
        // Reuse one u32 summed-area table across all 4 channels.
        for channel in 0..4 {
            let premul = alpha && channel != 3;
            table.refill(|x, y| {
                let pos = (((first + y) * width) + start + x) * 4;
                let mut value = source.rgba[pos + channel] as u32;
                if premul {
                    let a = source.rgba[pos + 3] as u32;
                    value = (value * (a + (a >> 7))) >> 8;
                }
                value as u8
            });
            for y in top..bottom {
                let t = y.saturating_sub(ry);
                let b = (y + ry + 1).min(height);
                let ty = t - first;
                let by = b - first;
                let row_h = (b - t) as u32;
                let out_row = (y - top) * out_w;
                for x in left..right {
                    let l = x.saturating_sub(rx);
                    let r = (x + rx + 1).min(width);
                    let count = (r - l) as u32 * row_h;
                    let sum = table.rect_sum(l - start, ty, r - start, by);
                    output[(out_row + x - left) * 4 + channel] =
                        ((sum + (count >> 1)) / count) as u8;
                }
            }
        }
        if alpha {
            for pixel in output.as_chunks_mut::<4>().0 {
                let a = pixel[3] as u32;
                if a == 0 {
                    pixel[0] = 0;
                    pixel[1] = 0;
                    pixel[2] = 0;
                } else if a < 255 {
                    for color in &mut pixel[..3] {
                        *color = ((*color as u32 * 255) / a).min(255) as u8;
                    }
                }
            }
        }
        let available = image_available(&self.layers, id);
        let layer = self.layers.get_mut(&id).unwrap();
        layer.prepare_image_write(available)?;
        let image = Arc::make_mut(layer.image.as_mut().unwrap());
        for (row, data) in output.chunks_exact(out_w * 4).enumerate() {
            let pos = ((top + row) * width + left) * 4;
            image.rgba[pos..pos + data.len()].copy_from_slice(data);
        }
        layer.image_modified = true;
        Ok(Value::Void)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_budget_does_not_modify_image() {
        let project = tempfile::tempdir().unwrap();
        let saves = tempfile::tempdir().unwrap();
        let mut session =
            crate::Session::open(project.path(), Some(saves.path()), None, 1000).unwrap();
        let pixels = vec![17, 31, 57, 255, 91, 0, 11, 32];
        session.services.layers.insert(
            123,
            Layer {
                image: Some(Arc::new(Image {
                    width: 2,
                    height: 1,
                    rgba: pixels.clone(),
                })),
                clip: [0, 0, 2, 1],
                image_modified: false,
                ..Layer::default()
            },
        );
        assert!(session.services.layer_box_blur(123, &[], &mut 0).is_err());
        assert_eq!(
            session.services.layers[&123].image.as_ref().unwrap().rgba,
            pixels
        );
        assert!(!session.services.layers[&123].image_modified);
    }
}
