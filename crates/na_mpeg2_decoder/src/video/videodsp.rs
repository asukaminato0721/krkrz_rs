/// Equivalent to `ff_emulated_edge_mc()` for 8-bit.
///
/// Copies a rectangle from `src` into `buf`, replicating edges when `src_x/src_y`
/// are outside the image bounds.
pub fn emulated_edge_mc(
    buf: &mut [u8],
    src: &[u8],
    buf_linesize: isize,
    src_linesize: isize,
    block_w: usize,
    block_h: usize,
    mut src_x: isize,
    mut src_y: isize,
    w: isize,
    h: isize,
) {
    if w == 0 || h == 0 {
        return;
    }

    // Clamp starting point similar to upstream.
    if src_y >= h {
        src_y = h - 1;
    } else if src_y <= -(block_h as isize) {
        src_y = 1 - block_h as isize;
    }
    if src_x >= w {
        src_x = w - 1;
    } else if src_x <= -(block_w as isize) {
        src_x = 1 - block_w as isize;
    }

    let buf_stride = buf_linesize.unsigned_abs();
    let src_stride = src_linesize as usize;
    for by in 0..block_h {
        let yy = (src_y + by as isize).clamp(0, h - 1) as usize;
        let src_row = &src[yy * src_stride..];
        let dst_row = &mut buf[by * buf_stride..by * buf_stride + block_w];
        for (bx, dst) in dst_row.iter_mut().enumerate() {
            let xx = (src_x + bx as isize).clamp(0, w - 1) as usize;
            *dst = src_row[xx];
        }
    }
}
