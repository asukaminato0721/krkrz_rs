use crate::video::Frame;

/// Convert a decoded YUV frame to RGBA (BT.601 limited range).
///
/// `out_rgba` must have length `frame.width * frame.height * 4`.
/// The function does not allocate.
pub fn frame_to_rgba_bt601_limited(frame: &Frame, out_rgba: &mut [u8]) {
    debug_assert_eq!(out_rgba.len(), frame.width * frame.height * 4);
    let (cx, cy) = frame.chroma_shifts();
    let w_uv = frame.width >> cx;

    for (y, out_row) in out_rgba.chunks_exact_mut(frame.width * 4).enumerate() {
        let y_row = &frame.data_y[y * frame.linesize_y..][..frame.width];
        let uv_y = y >> cy;
        let u_row = &frame.data_u[uv_y * frame.linesize_u..][..w_uv];
        let v_row = &frame.data_v[uv_y * frame.linesize_v..][..w_uv];

        if cx == 1 {
            let (y_pairs, y_tail) = y_row.as_chunks::<2>();
            let (out_pairs, out_tail) = out_row.as_chunks_mut::<8>();
            for (((&[y0, y1], &u), &v), dst) in y_pairs
                .iter()
                .zip(u_row)
                .zip(v_row)
                .zip(out_pairs)
            {
                let d = i32::from(u) - 128;
                let e = i32::from(v) - 128;
                let r_uv = 409 * e + 128;
                let g_uv = -100 * d - 208 * e + 128;
                let b_uv = 516 * d + 128;

                let c0 = 298 * (i32::from(y0) - 16).max(0);
                dst[0] = ((c0 + r_uv) >> 8).clamp(0, 255) as u8;
                dst[1] = ((c0 + g_uv) >> 8).clamp(0, 255) as u8;
                dst[2] = ((c0 + b_uv) >> 8).clamp(0, 255) as u8;
                dst[3] = 255;

                let c1 = 298 * (i32::from(y1) - 16).max(0);
                dst[4] = ((c1 + r_uv) >> 8).clamp(0, 255) as u8;
                dst[5] = ((c1 + g_uv) >> 8).clamp(0, 255) as u8;
                dst[6] = ((c1 + b_uv) >> 8).clamp(0, 255) as u8;
                dst[7] = 255;
            }
            if let Some(&y_last) = y_tail.first() {
                let u = i32::from(u_row[(frame.width - 1) >> 1]);
                let v = i32::from(v_row[(frame.width - 1) >> 1]);
                let (r, g, b) = yuv_to_rgb_bt601_limited(i32::from(y_last), u, v);
                out_tail[0..4].copy_from_slice(&[r, g, b, 255]);
            }
        } else {
            for (((&yv, &u), &v), dst) in y_row
                .iter()
                .zip(u_row)
                .zip(v_row)
                .zip(out_row.as_chunks_mut::<4>().0)
            {
                let (r, g, b) = yuv_to_rgb_bt601_limited(i32::from(yv), i32::from(u), i32::from(v));
                *dst = [r, g, b, 255];
            }
        }
    }
}

#[inline]
fn yuv_to_rgb_bt601_limited(y: i32, u: i32, v: i32) -> (u8, u8, u8) {
    let c = 298 * (y - 16).max(0);
    let d = u - 128;
    let e = v - 128;
    (
        ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8,
        ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8,
        ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8,
    )
}
