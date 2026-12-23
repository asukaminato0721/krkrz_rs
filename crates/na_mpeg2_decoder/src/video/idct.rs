use super::utils::clip_u8;

// Constants for BIT_DEPTH=8 path.
const W1: i64 = 22725;
const W2: i64 = 21407;
const W3: i64 = 19266;
const W4: i64 = 16383;
const W5: i64 = 12873;
const W6: i64 = 8867;
const W7: i64 = 4520;

const ROW_SHIFT: i64 = 11;
const COL_SHIFT: i64 = 20;
const COL_ADD: i64 = (1i64 << (COL_SHIFT - 1)) / W4;

#[inline]
fn idct_1d(x: &[i16; 8], a0_init: i64) -> [i64; 8] {
    let x1 = x[1] as i64;
    let x2 = x[2] as i64;
    let x3 = x[3] as i64;
    let x4 = x[4] as i64;
    let x5 = x[5] as i64;
    let x6 = x[6] as i64;
    let x7 = x[7] as i64;

    let mut a0 = a0_init + W2 * x2;
    let mut a1 = a0_init + W6 * x2;
    let mut a2 = a0_init - W6 * x2;
    let mut a3 = a0_init - W2 * x2;

    let mut b0 = W1 * x1 + W3 * x3;
    let mut b1 = W3 * x1 - W7 * x3;
    let mut b2 = W5 * x1 - W1 * x3;
    let mut b3 = W7 * x1 - W5 * x3;

    if (x4 | x5 | x6 | x7) != 0 {
        a0 += W4 * x4 + W6 * x6;
        a1 += -W4 * x4 - W2 * x6;
        a2 += -W4 * x4 + W2 * x6;
        a3 += W4 * x4 - W6 * x6;

        b0 += W5 * x5 + W7 * x7;
        b1 += -W1 * x5 - W5 * x7;
        b2 += W7 * x5 + W3 * x7;
        b3 += W3 * x5 - W1 * x7;
    }

    [
        a0 + b0,
        a1 + b1,
        a2 + b2,
        a3 + b3,
        a3 - b3,
        a2 - b2,
        a1 - b1,
        a0 - b0,
    ]
}

#[inline]
fn idct_row(row: &mut [i16; 8]) {
    let ac = row[1] | row[2] | row[3] | row[4] | row[5] | row[6] | row[7];
    if ac == 0 {
        if row[0] != 0 {
            let dc = ((W4 * row[0] as i64 + (1 << (ROW_SHIFT - 1))) >> ROW_SHIFT) as i16;
            row.fill(dc);
        }
        return;
    }
    let out = idct_1d(row, W4 * row[0] as i64 + (1 << (ROW_SHIFT - 1)));
    for (dst, v) in row.iter_mut().zip(out) {
        *dst = (v >> ROW_SHIFT) as i16;
    }
}

#[inline]
fn simple_idct_impl<const ADD: bool>(dest: &mut [u8], stride: usize, block: &mut [i16; 64]) {
    for row in block.chunks_exact_mut(8) {
        let row: &mut [i16; 8] = row.try_into().unwrap();
        idct_row(row);
    }

    for x in 0..8 {
        let col = std::array::from_fn(|y| block[y * 8 + x]);
        let out = idct_1d(&col, W4 * (col[0] as i64 + COL_ADD));
        for y in 0..8 {
            let v = (out[y] >> COL_SHIFT) as i32;
            let cell = &mut dest[y * stride + x];
            *cell = clip_u8(if ADD { *cell as i32 + v } else { v });
        }
    }
}

pub fn simple_idct_put(dest: &mut [u8], stride: usize, block: &mut [i16; 64]) {
    simple_idct_impl::<false>(dest, stride, block);
}

pub fn simple_idct_add(dest: &mut [u8], stride: usize, block: &mut [i16; 64]) {
    simple_idct_impl::<true>(dest, stride, block);
}
