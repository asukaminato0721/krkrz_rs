use super::*;

impl Services {
    pub(super) fn layer_blit(
        &mut self,
        id: usize,
        op: &str,
        args: &[Value],
        budget: &mut u64,
    ) -> Result<Value> {
        ensure!(args.len() >= 7, "Layer.{op}: missing arguments");
        let source_id = object(&args[2])?.context("copy source is null")?;
        let source = self
            .layers
            .get(&source_id)
            .context("copy source is not a Layer")?;
        let src = source.bitmap()?;
        let dst = &self.layers[&id];
        let face = dst.draw_face();
        let mode = match args
            .get(7)
            .filter(|_| op == "operateRect")
            .filter(|v| !matches!(v, Value::Void))
            .map(int)
            .transpose()?
            .unwrap_or(128)
        {
            128 => match source.kind {
                2..=5 | 8..=28 => source.kind,
                _ => 1,
            },
            mode => mode,
        };
        let opacity = args
            .get(8)
            .filter(|_| op == "operateRect")
            .filter(|v| !matches!(v, Value::Void))
            .map(int)
            .transpose()?
            .unwrap_or(255)
            .clamp(0, 255);
        let (dx, dy, sx, sy, w, h) = (
            int(&args[0])? as i64,
            int(&args[1])? as i64,
            int(&args[3])? as i64,
            int(&args[4])? as i64,
            int(&args[5])? as i64,
            int(&args[6])? as i64,
        );
        let dest = dst.bitmap()?;
        let left = 0.max(-sx).max(dst.clip[0] as i64 - dx).max(-dx);
        let top = 0.max(-sy).max(dst.clip[1] as i64 - dy).max(-dy);
        let right = w
            .min(src.width as i64 - sx)
            .min(dst.clip[2] as i64 - dx)
            .min(dest.width as i64 - dx);
        let bottom = h
            .min(src.height as i64 - sy)
            .min(dst.clip[3] as i64 - dy)
            .min(dest.height as i64 - dy);
        if right <= left || bottom <= top {
            return Ok(Value::Void);
        }
        if op == "operateRect" {
            ensure!(matches!(face, 0 | 1 | 4), "invalid operateRect draw face");
            if !matches!(mode, 1 | 2 | 12 | 16) {
                return Err(unsupported(format!("Layer.operateRect blend mode {mode}")));
            }
            if opacity == 0 {
                return Ok(Value::Void);
            }
        } else {
            ensure!(matches!(face, 0..=4), "invalid copyRect draw face");
        }
        let count = (right - left) as usize;
        let n = count * (bottom - top) as usize;
        crate::charge_budget(budget, n as u64, "Layer blit")?;

        // Zero-copy source borrow for cross-layer blits (99%+ of calls);
        // snapshot only the clipped rectangle when blitting a layer onto itself.
        enum SourcePixels {
            Shared(Arc<Image>),
            Snapshot(Vec<u8>),
        }
        let has_province = source.province.is_some();
        let (src_pixels, provinces) = if source_id != id {
            let shared = Arc::clone(source.image.as_ref().unwrap());
            let provinces = if op == "copyRect" && face == 3 {
                let mut buf = Vec::with_capacity(n);
                for y in top..bottom {
                    if let Some(p) = &source.province {
                        let start = (sy + y) as usize * p.width + (sx + left) as usize;
                        buf.extend_from_slice(&p.pixels[start..start + count]);
                    } else {
                        buf.resize(buf.len() + count, 0);
                    }
                }
                buf
            } else {
                Vec::new()
            };
            (SourcePixels::Shared(shared), provinces)
        } else {
            let mut pixels = Vec::with_capacity(n * 4);
            let mut provinces = Vec::new();
            if op == "copyRect" && face == 3 {
                provinces.reserve(n);
            }
            for y in top..bottom {
                let row_start = ((sy + y) * src.width as i64 + sx + left) as usize * 4;
                pixels.extend_from_slice(&src.rgba[row_start..row_start + count * 4]);
                if op == "copyRect" && face == 3 {
                    if let Some(p) = &source.province {
                        let start = (sy + y) as usize * p.width + (sx + left) as usize;
                        provinces.extend_from_slice(&p.pixels[start..start + count]);
                    } else {
                        provinces.resize(provinces.len() + count, 0);
                    }
                }
            }
            (SourcePixels::Snapshot(pixels), provinces)
        };
        let used = image_bytes(&self.layers, Some(id));
        let dst = self.layers.get_mut(&id).unwrap();
        if op == "copyRect" && face == 3 && has_province {
            dst.allocate_province(MAX_LAYER_IMAGE_BYTES.saturating_sub(used))?;
        }
        let hold = dst.hold_alpha;
        dst.prepare_image_write(MAX_LAYER_IMAGE_BYTES.saturating_sub(used))?;
        let image = Arc::make_mut(dst.image.as_mut().unwrap());
        let direct_copy = op == "copyRect" && (face == 0 || face == 4 || (face == 1 && !hold));
        let mut sample = 0;
        for y in top..bottom {
            let start = ((dy + y) * image.width as i64 + dx + left) as usize * 4;
            let row = &mut image.rgba[start..start + count * 4];
            let source_row = match &src_pixels {
                SourcePixels::Shared(img) => {
                    let s_start = ((sy + y) * img.width as i64 + sx + left) as usize * 4;
                    &img.rgba[s_start..s_start + count * 4]
                }
                SourcePixels::Snapshot(buf) => &buf[sample * 4..(sample + count) * 4],
            };
            if op == "operateRect" {
                blend_row(
                    row,
                    source_row,
                    (dx + left) as usize,
                    face,
                    mode,
                    opacity,
                    hold,
                );
            } else if direct_copy {
                row.copy_from_slice(source_row);
            } else if face == 3 {
                if let Some(province) = &mut dst.province {
                    let p_start = start / 4;
                    province.pixels[p_start..p_start + count]
                        .copy_from_slice(&provinces[sample..sample + count]);
                }
            } else {
                for (p, s) in row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(source_row.as_chunks::<4>().0.iter())
                {
                    if face != 2 {
                        p[..3].copy_from_slice(&s[..3]);
                    }
                    if face != 1 || !hold {
                        p[3] = s[3];
                    }
                }
            }
            sample += count;
        }
        dst.image_modified = true;
        Ok(Value::Void)
    }
}

/// Bit-exact SWAR 4-channel linear blend: `d + (((s - d) * alpha) >> 8)`
/// rewritten as `(d * (256 - alpha) + s * alpha) >> 8` in four 16-bit lanes.
#[inline(always)]
pub(super) fn swar_lerp_rgba(d: [u8; 4], s: [u8; 4], alpha: u64) -> [u8; 4] {
    let dl = (d[0] as u64) | ((d[1] as u64) << 16) | ((d[2] as u64) << 32) | ((d[3] as u64) << 48);
    let sl = (s[0] as u64) | ((s[1] as u64) << 16) | ((s[2] as u64) << 32) | ((s[3] as u64) << 48);
    let res = (dl * (256 - alpha) + sl * alpha) >> 8;
    [
        res as u8,
        (res >> 16) as u8,
        (res >> 32) as u8,
        (res >> 48) as u8,
    ]
}

// The original IA32 routines process pairs differently from scalar tails.
// Share these row boundaries with tree composition and operateRect.
pub(super) fn blend_row(
    dst: &mut [u8],
    src: &[u8],
    x: usize,
    face: i32,
    mode: i32,
    opacity: i32,
    hold: bool,
) {
    // Ordinary opaque targets dominate window composition. Select their
    // operation once per row instead of branching over every blend mode for
    // every pixel. Keep the native alpha/pair rounding paths below unchanged.
    if face == 1 && !hold {
        if mode == 1 {
            if opacity == 255 {
                dst.copy_from_slice(src);
            } else {
                let alpha = opacity as u64;
                for (d, s) in dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0)
                {
                    *d = swar_lerp_rgba(*d, *s, alpha);
                }
            }
            return;
        }
        if mode == 2 {
            let dst_px = dst.as_chunks_mut::<4>().0;
            let src_px = src.as_chunks::<4>().0;
            if opacity == 255 {
                for (d, s) in dst_px.iter_mut().zip(src_px) {
                    let alpha = s[3] as u64;
                    if alpha == 255 {
                        *d = *s;
                    } else if alpha != 0 {
                        *d = swar_lerp_rgba(*d, *s, alpha);
                    }
                }
            } else {
                let opacity = opacity as u64;
                for (d, s) in dst_px.iter_mut().zip(src_px) {
                    let alpha = (s[3] as u64 * opacity) >> 8;
                    if alpha == 255 {
                        *d = *s;
                    } else if alpha != 0 {
                        *d = swar_lerp_rgba(*d, *s, alpha);
                    }
                }
            }
            return;
        }
    }
    let count = dst.len() / 4;
    let alpha_pairs = mode == 2 && face == 0 && opacity == 255;
    let add_pairs = mode == 12 && (face == 4 || (face == 1 && !hold)) && opacity == 255;
    let pair_start = if add_pairs { x & 1 } else { 0 };
    let pair_end = if alpha_pairs {
        count / 2 * 2
    } else if add_pairs {
        pair_start + count.saturating_sub(pair_start + 1) / 2 * 2
    } else {
        0
    };
    for (column, (p, s)) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0.iter())
        .enumerate()
    {
        let s = *s;
        let paired = column >= pair_start && column < pair_end;
        let partner = if column.wrapping_sub(pair_start) & 1 == 0 {
            column + 1
        } else {
            column.saturating_sub(1)
        };
        if paired && s[3] == 255 && src[partner * 4 + 3] == 255 {
            p.copy_from_slice(&s);
        } else if !(paired && alpha_pairs && s[3] == 0 && src[partner * 4 + 3] == 0) {
            let dest_alpha = p[3];
            blend(p, s, face, mode, opacity, hold);
            if paired && alpha_pairs {
                p[3] = (255 - (((255 - dest_alpha as i32) * (255 - s[3] as i32)) >> 8)) as u8;
            }
        }
    }
}

fn blend(d: &mut [u8], mut s: [u8; 4], face: i32, mode: i32, opacity: i32, hold: bool) {
    if mode == 16 {
        // TVPPsMulBlend: multiply first, then interpolate with source alpha.
        // Both stages divide by 256, including at full opacity. Unlike normal
        // alpha blending, Photoshop modes only retain alpha when HDA is set.
        let alpha = if opacity == 255 {
            s[3] as i32
        } else {
            (s[3] as i32 * opacity) >> 8
        };
        for c in 0..3 {
            let multiplied = (d[c] as i32 * s[c] as i32) >> 8;
            d[c] = (d[c] as i32 + (((multiplied - d[c] as i32) * alpha) >> 8)) as u8;
        }
        if !hold {
            d[3] = 0;
        }
        return;
    }
    let opacity = if mode == 12 && face == 1 && !hold && opacity != 255 {
        opacity + (opacity >> 7)
    } else {
        opacity
    };
    let alpha = if mode == 1 {
        opacity
    } else if opacity == 255 {
        s[3] as i32
    } else {
        (s[3] as i32 * opacity) >> 8
    };
    // Kirikiri 1.2.0.3's bmAddAlphaOnAlpha branch leaves pixels unchanged.
    if mode == 12 && face == 0 {
        return;
    }
    if mode == 1 && opacity == 255 {
        d[..3].copy_from_slice(&s[..3]);
        if face != 1 {
            d[3] = 255;
        } else if !hold {
            d[3] = s[3];
        }
    } else if face == 0 {
        let weight = straight_alpha_weight(d[3], alpha as u8);
        for c in 0..3 {
            d[c] = (d[c] as i32 + (((s[c] as i32 - d[c] as i32) * weight) >> 8)) as u8;
        }
        d[3] = (255 - (255 - d[3] as i32) * (255 - alpha) / 255) as u8;
    } else if face == 4 || mode == 12 {
        if mode == 12 {
            if opacity != 255 {
                for c in &mut s {
                    *c = ((*c as i32 * opacity) >> 8) as u8;
                }
            }
        } else if mode == 2 {
            let a = alpha;
            for c in &mut s[..3] {
                *c = ((*c as i32 * a) >> 8) as u8;
            }
        }
        for c in 0..3 {
            let remaining = if mode == 12 && (opacity == 255 || (face == 1 && !hold)) {
                d[c] as i32 - ((d[c] as i32 * alpha) >> 8)
            } else {
                (d[c] as i32 * (255 - alpha)) >> 8
            };
            d[c] = (remaining + s[c] as i32).min(255) as u8;
        }
        if face == 4 || !hold {
            d[3] = (d[3] as i32 + alpha - ((d[3] as i32 * alpha) >> 8)).min(255) as u8;
        }
    } else {
        for c in 0..if hold { 3 } else { 4 } {
            d[c] = if alpha == 255 && !hold {
                s[c]
            } else {
                (d[c] as i32 + (((s[c] as i32 - d[c] as i32) * alpha) >> 8)) as u8
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photoshop_multiply_matches_original_packed_scalar() {
        // Independently use tvpps.c's packed unsigned arithmetic, including
        // wraparound between the red/blue lanes, as the reference for RGBA.
        fn reference(d: u32, s: u32, opacity: u32, hold: bool) -> u32 {
            let a = if opacity == 255 {
                s >> 24
            } else {
                ((s >> 24) * opacity) >> 8
            };
            let s = (((((d >> 16) & 255) * (s & 0xff0000)) & 0xff000000)
                | ((((d >> 8) & 255) * (s & 0xff00)) & 0xff0000)
                | ((d & 255) * (s & 255)))
                >> 8;
            let d1 = d & 0xff00ff;
            let d2 = d & 0xff00;
            let rgb = (((s & 0xff00ff).wrapping_sub(d1).wrapping_mul(a) >> 8).wrapping_add(d1)
                & 0xff00ff)
                | (((s & 0xff00).wrapping_sub(d2).wrapping_mul(a) >> 8).wrapping_add(d2) & 0xff00);
            rgb | if hold { d & 0xff000000 } else { 0 }
        }
        for opacity in 0..=255 {
            for hold in [false, true] {
                let src: Vec<_> = (0..=255u32)
                    .flat_map(|alpha| [alpha as u8, (255 - alpha) as u8, 255, alpha as u8])
                    .collect();
                let mut dst: Vec<_> = (0..=255u32)
                    .flat_map(|v| [(255 - v) as u8, v as u8, 255, 93])
                    .collect();
                let expected: Vec<_> = dst
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(src.as_chunks::<4>().0)
                    .flat_map(|(d, s)| {
                        reference(
                            u32::from_le_bytes(*d),
                            u32::from_le_bytes(*s),
                            opacity,
                            hold,
                        )
                        .to_le_bytes()
                    })
                    .collect();
                blend_row(&mut dst, &src, 1, 1, 16, opacity as i32, hold);
                assert_eq!(dst, expected, "opacity={opacity}, hold={hold}");
            }
        }
    }

    #[test]
    fn opaque_target_fast_rows_match_scalar_rounding() {
        // Include every source alpha at every layer opacity, with odd row
        // length and nonzero origin to exercise the dispatch boundaries.
        let src: Vec<_> = (0..=256usize)
            .flat_map(|i| [i as u8, (255 - i.min(255)) as u8, 93, i as u8])
            .collect();
        for mode in [1, 2] {
            for opacity in 0..=255 {
                let mut expected = [171, 21, 238, 53].repeat(257);
                for (d, s) in expected
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0)
                {
                    blend(d, *s, 1, mode, opacity, false);
                }
                let mut actual = [171, 21, 238, 53].repeat(257);
                blend_row(&mut actual, &src, 1, 1, mode, opacity, false);
                assert_eq!(actual, expected, "mode={mode}, opacity={opacity}");
            }
        }
    }
}
