//! PackinOne fillAlpha sets clipped main-image alpha to 255; arguments are ignored.
use super::*;

impl Services {
    pub(super) fn layer_fill_alpha(&mut self, id: usize, budget: &mut u64) -> Result<Value> {
        // The plugin rejects empty destinations before requesting a writable buffer.
        self.mutate_clipped_pixels(
            id,
            budget,
            "Layer.fillAlpha",
            Some("dest must be Layer."),
            0,
            |row| {
                for pixel in row {
                    pixel[3] = 255;
                }
            },
        )?;
        Ok(Value::Void)
    }
}
