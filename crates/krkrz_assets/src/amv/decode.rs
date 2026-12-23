//! AJPM entropy reconstruction. Block order and shared DC predictors follow
//! xmoezzz/amv_decoder's format research; scaling is checked against AlphaMovie.
use super::tables::*;
use super::{AlphaEncoding, Movie};
use crate::media::Image;
use anyhow::{Context, Result, bail, ensure};
use std::{io::Read, sync::OnceLock};

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Precompiled canonical Huffman decoder with an 8-bit fast lookup table.
struct HuffmanTable {
    fast: [(u8, u8); 256], // (symbol, bit_len); bit_len == 0 means >8 bits
    counts: &'static [u8; 16],
    values: &'static [u8],
}

impl HuffmanTable {
    fn new(counts: &'static [u8; 16], values: &'static [u8]) -> Self {
        let mut fast = [(0u8, 0u8); 256];
        let mut code = 0usize;
        let mut idx = 0usize;
        for (len_minus_1, &count) in counts.iter().enumerate() {
            let len = len_minus_1 + 1;
            for _ in 0..count {
                let sym = values[idx];
                idx += 1;
                if len <= 8 {
                    let shift = 8 - len;
                    let base = code << shift;
                    for entry in &mut fast[base..base + (1 << shift)] {
                        *entry = (sym, len as u8);
                    }
                }
                code += 1;
            }
            code <<= 1;
        }
        Self {
            fast,
            counts,
            values,
        }
    }
}

struct HuffmanTables {
    luma_dc: HuffmanTable,
    luma_ac: HuffmanTable,
    chroma_dc: HuffmanTable,
    chroma_ac: HuffmanTable,
}

fn huffman_tables() -> &'static HuffmanTables {
    static TABLES: OnceLock<HuffmanTables> = OnceLock::new();
    TABLES.get_or_init(|| HuffmanTables {
        luma_dc: HuffmanTable::new(&LUMA_DC_CODE_LENGTHS, &LUMA_DC_VALUES),
        luma_ac: HuffmanTable::new(&LUMA_AC_CODE_LENGTHS, &LUMA_AC_VALUES),
        chroma_dc: HuffmanTable::new(&CHROMA_DC_CODE_LENGTHS, &CHROMA_DC_VALUES),
        chroma_ac: HuffmanTable::new(&CHROMA_AC_CODE_LENGTHS, &CHROMA_AC_VALUES),
    })
}

/// MSB-first `u64` bit reservoir for AJPM entropy streams.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        while self.bits <= 56 && self.pos < self.data.len() {
            self.buf |= u64::from(self.data[self.pos]) << (56 - self.bits);
            self.pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    fn read(&mut self, n: u8) -> Result<i32> {
        let n = u32::from(n);
        if n == 0 {
            return Ok(0);
        }
        if self.bits < n {
            self.refill();
        }
        ensure!(self.bits >= n, "truncated AlphaMovie entropy stream");
        let v = (self.buf >> (64 - n)) as i32;
        self.buf <<= n;
        self.bits -= n;
        Ok(v)
    }

    #[inline]
    fn signed(&mut self, n: u8) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        ensure!(n <= 11, "invalid AlphaMovie coefficient size");
        // JPEG-style magnitude encoding is not a two's-complement signed read.
        let v = self.read(n)?;
        Ok(if v < 1 << (n - 1) {
            v - ((1 << n) - 1)
        } else {
            v
        })
    }

    #[inline]
    fn symbol(&mut self, table: &HuffmanTable) -> Result<u8> {
        if self.bits < 8 {
            self.refill();
        }
        if self.bits >= 8 {
            let (sym, len) = table.fast[(self.buf >> 56) as usize];
            if len != 0 {
                let len = u32::from(len);
                self.buf <<= len;
                self.bits -= len;
                return Ok(sym);
            }
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0usize);
        for &count in table.counts {
            code = (code << 1) | self.read(1)?;
            if code >= first && code < first + count as i32 {
                return Ok(table.values[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count as i32) << 1;
        }
        bail!("invalid AlphaMovie Huffman code")
    }

    fn block(
        &mut self,
        dc: &HuffmanTable,
        ac: &HuffmanTable,
        predictor: &mut i32,
        quant: &[u8; 64],
    ) -> Result<[u8; 64]> {
        let size = self.symbol(dc)?;
        *predictor = predictor
            .checked_add(self.signed(size)?)
            .context("AlphaMovie DC predictor overflow")?;
        let mut coeff = [0i16; 64];
        coeff[0] = (*predictor)
            .try_into()
            .context("AlphaMovie DC coefficient overflow")?;
        let mut k = 1;
        let mut done = false;
        while k < 64 && !done {
            let symbol = self.symbol(ac)?;
            if symbol == 0 {
                done = true;
            } else if symbol == 0xf0 {
                k += 16;
                ensure!(k <= 64, "AlphaMovie AC run exceeds block");
            } else {
                k += (symbol >> 4) as usize;
                ensure!(k < 64 && symbol & 15 != 0, "invalid AlphaMovie AC run");
                coeff[ZIGZAG[k]] = self.signed(symbol & 15)? as i16;
                k += 1;
            }
        }
        let mut out = [0; 64];
        super::idct::dequantize_and_idct_block_8x8(&coeff, quant, &mut out);
        Ok(out)
    }
}

impl Movie {
    /// Decode the packet's own rectangle, without carrying pixels from an
    /// earlier frame. Empty packets contain no bitmap.
    pub fn decode_packet(&self, index: usize) -> Result<Option<Image>> {
        let p = self
            .packets
            .get(index)
            .context("AlphaMovie packet index out of range")?;
        if p.width == 0 {
            return Ok(None);
        }
        let width = p.width as usize;
        let height = p.height as usize;
        let alpha = if let Some(compressed) = self.compressed_alpha(index)? {
            let mut alpha = Vec::with_capacity(width * height);
            flate2::read::ZlibDecoder::new(compressed)
                .take((width * height + 1) as u64)
                .read_to_end(&mut alpha)?;
            ensure!(
                alpha.len() == width * height,
                "AlphaMovie alpha plane size mismatch"
            );
            Some(alpha)
        } else {
            None
        };
        let tables = huffman_tables();
        let q_luma: &[u8; 64] = self.quantization[0].as_slice().try_into()?;
        let q_chroma: &[u8; 64] = self.quantization[1].as_slice().try_into()?;
        let q_alpha: Option<&[u8; 64]> = (self.header.alpha_encoding == AlphaEncoding::Dct)
            .then(|| self.quantization[2].as_slice().try_into())
            .transpose()?;
        let mut bits = Bits::new(self.entropy(index)?);
        let (mut chroma, mut luma) = (0, 0);
        let mut rgba = vec![0; width * height * 4];
        for my in (0..height).step_by(16) {
            for mx in (0..width).step_by(16) {
                let cb = bits.block(&tables.chroma_dc, &tables.chroma_ac, &mut chroma, q_chroma)?;
                let cr = bits.block(&tables.chroma_dc, &tables.chroma_ac, &mut chroma, q_chroma)?;
                let mut ys = [[0; 64]; 4];
                for block in &mut ys {
                    *block = bits.block(&tables.luma_dc, &tables.luma_ac, &mut luma, q_luma)?;
                }
                let alphas = if let Some(q_a) = q_alpha {
                    let mut a = [[0; 64]; 4];
                    for block in &mut a {
                        *block = bits.block(&tables.luma_dc, &tables.luma_ac, &mut luma, q_a)?;
                    }
                    Some(a)
                } else {
                    None
                };
                // 4:2:0 chroma: compute chroma deltas once per 2x2 quad.
                for cy in 0..8 {
                    for cx in 0..8 {
                        let c_idx = cy * 8 + cx;
                        let u = cb[c_idx] as f64 - 128.0;
                        let v = cr[c_idx] as f64 - 128.0;
                        let dr = 1.402 * v;
                        let dg = -0.344136 * u - 0.714136 * v;
                        let db = 1.772 * u;
                        let block = (cy / 4) * 2 + cx / 4;
                        let y_block = &ys[block];
                        let a_block = alphas.as_ref().map(|a| &a[block]);
                        for dy in 0..2 {
                            let y = cy * 2 + dy;
                            let row_base = (my + y) * width + mx + cx * 2;
                            let at_base = (y % 8) * 8 + (cx * 2) % 8;
                            for dx in 0..2 {
                                let at = at_base + dx;
                                let pixel = row_base + dx;
                                let yy = y_block[at] as f64;
                                let out = &mut rgba[pixel * 4..pixel * 4 + 4];
                                out[0] = (yy + dr).round().clamp(0.0, 255.0) as u8;
                                out[1] = (yy + dg).round().clamp(0.0, 255.0) as u8;
                                out[2] = (yy + db).round().clamp(0.0, 255.0) as u8;
                                out[3] = match (&alpha, a_block) {
                                    (Some(a), _) => a[pixel],
                                    (None, Some(ab)) => ab[at],
                                    (None, None) => 255,
                                };
                            }
                        }
                    }
                }
            }
        }
        Ok(Some(Image {
            width: width as u32,
            height: height as u32,
            rgba,
        }))
    }
}
