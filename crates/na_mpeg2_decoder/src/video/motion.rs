use super::frame::Frame;
use super::utils::avg_u8;
use super::videodsp::emulated_edge_mc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionOp {
    Put,
    Avg,
}

#[inline]
fn store<const AVG: bool>(dst: &mut u8, val: u8) {
    *dst = if AVG { avg_u8(*dst, val) } else { val };
}

#[inline]
fn interp_4tap(a: u8, b: u8, c: u8, d: u8) -> u8 {
    // Bilinear interpolation at half-pel in both directions: (a + b + c + d + 2) >> 2.
    ((a as u16 + b as u16 + c as u16 + d as u16 + 2) >> 2) as u8
}

fn mc_rows<const AVG: bool>(
    dst: &mut [u8],
    dst_stride: usize,
    src: &[u8],
    src_stride: usize,
    bw: usize,
    bh: usize,
    dxy: u32,
) {
    match dxy & 3 {
        0 => {
            for yy in 0..bh {
                let d = &mut dst[yy * dst_stride..yy * dst_stride + bw];
                let s = &src[yy * src_stride..yy * src_stride + bw];
                if !AVG {
                    d.copy_from_slice(s);
                } else {
                    for (dp, &sp) in d.iter_mut().zip(s) {
                        *dp = avg_u8(*dp, sp);
                    }
                }
            }
        }
        1 => {
            for yy in 0..bh {
                let d = &mut dst[yy * dst_stride..yy * dst_stride + bw];
                let s = &src[yy * src_stride..yy * src_stride + bw + 1];
                for xx in 0..bw {
                    store::<AVG>(&mut d[xx], avg_u8(s[xx], s[xx + 1]));
                }
            }
        }
        2 => {
            for yy in 0..bh {
                let d = &mut dst[yy * dst_stride..yy * dst_stride + bw];
                let s0 = &src[yy * src_stride..yy * src_stride + bw];
                let s1 = &src[(yy + 1) * src_stride..(yy + 1) * src_stride + bw];
                for xx in 0..bw {
                    store::<AVG>(&mut d[xx], avg_u8(s0[xx], s1[xx]));
                }
            }
        }
        _ => {
            for yy in 0..bh {
                let d = &mut dst[yy * dst_stride..yy * dst_stride + bw];
                let s0 = &src[yy * src_stride..yy * src_stride + bw + 1];
                let s1 = &src[(yy + 1) * src_stride..(yy + 1) * src_stride + bw + 1];
                for xx in 0..bw {
                    store::<AVG>(
                        &mut d[xx],
                        interp_4tap(s0[xx], s0[xx + 1], s1[xx], s1[xx + 1]),
                    );
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct MotionCompensator {
    edge: [u8; 17 * 17],
}

impl MotionCompensator {
    pub fn new() -> Self {
        Self {
            edge: [0u8; 17 * 17],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mc_plane(
        dst: &mut [u8],
        dst_stride: usize,
        src: &[u8],
        src_stride: usize,
        w: isize,
        h: isize,
        dst_x: usize,
        dst_y: usize,
        src_x: isize,
        src_y: isize,
        bw: usize,
        bh: usize,
        dxy: u32,
        op: MotionOp,
        scratch: &mut [u8; 17 * 17],
    ) {
        let need_w = bw + (dxy & 1) as usize;
        let need_h = bh + ((dxy >> 1) & 1) as usize;
        let dst_off = dst_y * dst_stride + dst_x;
        let interior = need_w > 0
            && need_h > 0
            && src_x >= 0
            && src_y >= 0
            && (src_x as usize) + need_w <= w as usize
            && (src_y as usize) + need_h <= h as usize
            && (src_y as usize + need_h - 1)
                .checked_mul(src_stride)
                .and_then(|o| o.checked_add(src_x as usize + need_w))
                .is_some_and(|end| end <= src.len());

        let (mc_src, mc_stride) = if interior {
            let off = src_y as usize * src_stride + src_x as usize;
            (&src[off..], src_stride)
        } else {
            emulated_edge_mc(
                scratch,
                src,
                17,
                src_stride as isize,
                bw + 1,
                bh + 1,
                src_x,
                src_y,
                w,
                h,
            );
            (&scratch[..], 17)
        };

        match op {
            MotionOp::Put => mc_rows::<false>(
                &mut dst[dst_off..],
                dst_stride,
                mc_src,
                mc_stride,
                bw,
                bh,
                dxy,
            ),
            MotionOp::Avg => mc_rows::<true>(
                &mut dst[dst_off..],
                dst_stride,
                mc_src,
                mc_stride,
                bw,
                bh,
                dxy,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mpeg_motion_internal(
        &mut self,
        cur: &mut Frame,
        op: MotionOp,
        ref_frame: &Frame,
        field_based: bool,
        bottom_field: bool,
        field_select: bool,
        mb_x: usize,
        mb_y: usize,
        motion_x: i32,
        motion_y: i32,
        h: usize,
        is_16x8: bool,
    ) {
        let (chroma_x_shift, chroma_y_shift) = cur.chroma_shifts();

        let block_y_half = usize::from(field_based || is_16x8);

        let dxy = (((motion_y & 1) << 1) | (motion_x & 1)) as u32;
        let src_x = (mb_x as i32) * 16 + (motion_x >> 1);
        let src_y = ((mb_y as i32) << (4 - block_y_half)) + (motion_y >> 1);

        let (uvdxy, uvsrc_x, uvsrc_y) = if chroma_y_shift != 0 {
            let mx = motion_x / 2;
            let my = motion_y / 2;
            (
                (((my & 1) << 1) | (mx & 1)) as u32,
                (mb_x as i32) * 8 + (mx >> 1),
                ((mb_y as i32) << (3 - block_y_half)) + (my >> 1),
            )
        } else if chroma_x_shift != 0 {
            let mx = motion_x / 2;
            (
                (((motion_y & 1) << 1) | (mx & 1)) as u32,
                (mb_x as i32) * 8 + (mx >> 1),
                src_y,
            )
        } else {
            (dxy, src_x, src_y)
        };

        let (base_y, stride_y) = if field_based {
            (
                if bottom_field { cur.linesize_y } else { 0 },
                cur.linesize_y * 2,
            )
        } else {
            (0, cur.linesize_y)
        };
        let (base_uv, stride_uv) = if field_based {
            (
                if bottom_field { cur.linesize_u } else { 0 },
                cur.linesize_u * 2,
            )
        } else {
            (0, cur.linesize_u)
        };

        let ref_stride_y = if field_based {
            ref_frame.linesize_y * 2
        } else {
            ref_frame.linesize_y
        };
        let ref_stride_uv = if field_based {
            ref_frame.linesize_u * 2
        } else {
            ref_frame.linesize_u
        };
        let ref_base_y = if field_select {
            ref_frame.linesize_y
        } else {
            0
        };
        let ref_base_uv = if field_select {
            ref_frame.linesize_u
        } else {
            0
        };

        let dst_x = mb_x * 16;
        let dst_y = if field_based { mb_y * 8 } else { mb_y * 16 };

        Self::mc_plane(
            &mut cur.data_y[base_y..],
            stride_y,
            &ref_frame.data_y[ref_base_y..],
            ref_stride_y,
            ref_frame.width as isize,
            ref_frame.height as isize,
            dst_x,
            dst_y,
            src_x as isize,
            src_y as isize,
            16,
            h,
            dxy,
            op,
            &mut self.edge,
        );

        let bw_uv = 16 >> chroma_x_shift;
        let bh_uv = h >> chroma_y_shift;
        let dst_x_uv = mb_x * bw_uv;
        let dst_y_uv = if field_based {
            mb_y * (8 >> chroma_y_shift)
        } else {
            mb_y * (16 >> chroma_y_shift)
        };
        let w_uv = (ref_frame.width >> chroma_x_shift) as isize;
        let h_uv = (ref_frame.height >> chroma_y_shift) as isize;

        for (dst_plane, src_plane) in [
            (&mut cur.data_u[base_uv..], &ref_frame.data_u[ref_base_uv..]),
            (&mut cur.data_v[base_uv..], &ref_frame.data_v[ref_base_uv..]),
        ] {
            Self::mc_plane(
                dst_plane,
                stride_uv,
                src_plane,
                ref_stride_uv,
                w_uv,
                h_uv,
                dst_x_uv,
                dst_y_uv,
                uvsrc_x as isize,
                uvsrc_y as isize,
                bw_uv,
                bh_uv,
                uvdxy,
                op,
                &mut self.edge,
            );
        }
    }

    /// Motion compensation driver corresponding to MPEG-1/2 subset of `mpv_motion_internal()`.
    #[allow(clippy::too_many_arguments)]
    pub fn mpv_motion(
        &mut self,
        cur: &mut Frame,
        ref_frame: &Frame,
        dir: usize,
        op: MotionOp,
        mv_type: i32,
        picture_structure: i32,
        mb_x: usize,
        mb_y: usize,
        mv: &[[[i32; 2]; 4]; 2],
        field_select: &[[i32; 2]; 2],
    ) {
        match mv_type {
            0 => {
                // MV_TYPE_16X16
                self.mpeg_motion_internal(
                    cur,
                    op,
                    ref_frame,
                    false,
                    false,
                    false,
                    mb_x,
                    mb_y,
                    mv[dir][0][0],
                    mv[dir][0][1],
                    16,
                    false,
                );
            }
            2 => {
                // MV_TYPE_FIELD
                if picture_structure == 3 {
                    for i in 0..2 {
                        self.mpeg_motion_internal(
                            cur,
                            op,
                            ref_frame,
                            true,
                            i == 1,
                            field_select[dir][i] != 0,
                            mb_x,
                            mb_y,
                            mv[dir][i][0],
                            mv[dir][i][1],
                            8,
                            false,
                        );
                    }
                } else {
                    self.mpeg_motion_internal(
                        cur,
                        op,
                        ref_frame,
                        false,
                        false,
                        field_select[dir][0] != 0,
                        mb_x,
                        mb_y >> 1,
                        mv[dir][0][0],
                        mv[dir][0][1],
                        16,
                        false,
                    );
                }
            }
            1 => {
                // MV_TYPE_16X8
                for i in 0..2 {
                    self.mpeg_motion_internal(
                        cur,
                        op,
                        ref_frame,
                        false,
                        false,
                        field_select[dir][i] != 0,
                        mb_x,
                        (mb_y & !1) + i,
                        mv[dir][i][0],
                        mv[dir][i][1],
                        8,
                        true,
                    );
                }
            }
            3 => {
                // MV_TYPE_DMV
                if picture_structure == 3 {
                    let mut op2 = op;
                    for i in 0..2 {
                        for j in 0..2 {
                            self.mpeg_motion_internal(
                                cur,
                                op2,
                                ref_frame,
                                true,
                                j == 1,
                                (j ^ i) != 0,
                                mb_x,
                                mb_y,
                                mv[dir][2 * i + j][0],
                                mv[dir][2 * i + j][1],
                                8,
                                false,
                            );
                        }
                        op2 = MotionOp::Avg;
                    }
                } else {
                    let mut op2 = op;
                    for i in 0..2 {
                        self.mpeg_motion_internal(
                            cur,
                            op2,
                            ref_frame,
                            false,
                            false,
                            picture_structure != (i as i32 + 1),
                            mb_x,
                            mb_y >> 1,
                            mv[dir][2 * i][0],
                            mv[dir][2 * i][1],
                            16,
                            false,
                        );
                        op2 = MotionOp::Avg;
                    }
                }
            }
            _ => {}
        }
    }
}
