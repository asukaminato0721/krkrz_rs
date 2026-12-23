//! Kirikiri TVPDoGrayScale: integer luminance, clipped RGB, unchanged alpha.
use super::*;

impl Services {
    pub(super) fn layer_grayscale(&mut self, id: usize, budget: &mut u64) -> Result<Value> {
        // DrawFace and holdAlpha do not affect this whole-main-image operation.
        self.mutate_clipped_pixels(id, budget, "Layer.doGrayScale", None, 0, |row| {
            for pixel in row {
                let gray = ((pixel[0] as u32 * 54
                    + pixel[1] as u32 * 183
                    + pixel[2] as u32 * 19)
                    >> 8) as u8;
                pixel[..3].fill(gray);
            }
        })?;
        Ok(Value::Void)
    }
}
