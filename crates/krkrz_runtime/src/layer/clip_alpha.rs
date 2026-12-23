//! PackinOne clipAlphaRect behavior, checked against the installed plugin.
use super::*;

impl Services {
    pub(super) fn layer_clip_alpha(
        &mut self,
        id: usize,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        ensure!(args.len() >= 7, "Layer.clipAlphaRect: missing arguments");
        let source_id = object(&args[2])?.context("clip alpha source is null")?;
        let source = self
            .layers
            .get(&source_id)
            .context("clip alpha source is not a Layer")?;
        let src = source.bitmap()?;
        let dst = &self.layers[&id];
        let dest = dst.bitmap()?;
        let (dx, dy, sx, sy, width, height) = (
            int(&args[0])? as i64,
            int(&args[1])? as i64,
            int(&args[3])? as i64,
            int(&args[4])? as i64,
            int(&args[5])? as i64,
            int(&args[6])? as i64,
        );
        let left = 0.max(-sx).max(-dx).max(dst.clip[0] as i64 - dx);
        let top = 0.max(-sy).max(-dy).max(dst.clip[1] as i64 - dy);
        let right = width
            .min(src.width as i64 - sx)
            .min(dest.width as i64 - dx)
            .min(dst.clip[2] as i64 - dx);
        let bottom = height
            .min(src.height as i64 - sy)
            .min(dest.height as i64 - dy)
            .min(dst.clip[3] as i64 - dy);
        if right <= left || bottom <= top {
            self.layers.get_mut(&id).unwrap().image_modified = true;
            return Ok(Value::Void);
        }
        let count = ((right - left) * (bottom - top)) as usize;
        *budget = budget
            .checked_sub(count as u64)
            .ok_or_else(|| unsupported("Layer clipAlphaRect execution budget exceeded"))?;
        // The original plugin walks self copies forward. Unlike copyRect, its
        // overlapping source pixels can include alpha values already modified.
        let shared_src = (source_id != id).then(|| Arc::clone(source.image.as_ref().unwrap()));
        let available = image_available(&self.layers, id);
        let dst = self.layers.get_mut(&id).unwrap();
        dst.prepare_image_write(available)?;
        let image = Arc::make_mut(dst.image.as_mut().unwrap());
        for y in top..bottom {
            for x in left..right {
                let source_alpha = match &shared_src {
                    Some(src_img) => {
                        src_img.rgba[((sy + y) * src_img.width as i64 + sx + x) as usize * 4 + 3]
                    }
                    None => image.rgba[((sy + y) * image.width as i64 + sx + x) as usize * 4 + 3],
                };
                let offset = ((dy + y) * image.width as i64 + dx + x) as usize * 4 + 3;
                // Original DLL exhaustive check: all 65,536 alpha pairs.
                let product = image.rgba[offset] as u16 * source_alpha as u16;
                image.rgba[offset] = ((product + (product >> 7)) >> 8) as u8;
            }
        }
        dst.image_modified = true;
        Ok(Value::Void)
    }
}
