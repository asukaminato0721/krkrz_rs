//! Bounded image, integer WAVE PCM / MS ADPCM, and Vorbis decoding.
use crate::binary::Reader;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::io::Cursor;
const MAX_PIXELS: usize = 64 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}
mod indexed;
mod metadata;
pub use indexed::IndexedImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PngColor {
    Rgba,
    Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegQuality(u8);

impl JpegQuality {
    pub const DEFAULT: Self = Self(90);

    pub fn clamped(quality: u32) -> Self {
        Self(quality.clamp(1, 100) as u8)
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

impl Image {
    fn validate_rgba(&self) -> Result<()> {
        ensure!(
            self.rgba.len() == self.width as usize * self.height as usize * 4,
            "invalid RGBA image size"
        );
        Ok(())
    }
    fn rgb_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len() / 4 * 3);
        for p in self.rgba.as_chunks::<4>().0 {
            out.extend_from_slice(&p[..3]);
        }
        out
    }
    fn write_png_to<W: std::io::Write>(&self, writer: W, color: PngColor) -> Result<()> {
        self.validate_rgba()?;
        use image::ImageEncoder;
        let encoder = image::codecs::png::PngEncoder::new(writer);
        match color {
            PngColor::Rgba => encoder.write_image(
                &self.rgba,
                self.width,
                self.height,
                image::ExtendedColorType::Rgba8,
            )?,
            PngColor::Rgb => encoder.write_image(
                &self.rgb_bytes(),
                self.width,
                self.height,
                image::ExtendedColorType::Rgb8,
            )?,
        }
        Ok(())
    }
    pub fn metadata(bytes: &[u8]) -> Result<std::collections::BTreeMap<String, String>> {
        metadata::metadata(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.starts_with(b"TLG") {
            return tlg(bytes);
        }
        let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some((MAX_PIXELS * 4) as u64);
        reader.limits(limits);
        let decoded = reader.decode()?.into_rgba8();
        let (width, height) = decoded.dimensions();
        ensure!(
            width as usize * height as usize <= MAX_PIXELS,
            "image exceeds pixel limit"
        );
        Ok(Self {
            width,
            height,
            rgba: decoded.into_raw(),
        })
    }
    pub fn encode_png(&self, color: PngColor) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        self.write_png_to(&mut output, color)?;
        Ok(output)
    }
    pub fn encode_jpeg(&self, quality: JpegQuality) -> Result<Vec<u8>> {
        self.validate_rgba()?;
        let rgb = self.rgb_bytes();
        let mut output = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, quality.get()).encode(
            &rgb,
            self.width,
            self.height,
            image::ExtendedColorType::Rgb8,
        )?;
        Ok(output)
    }
    pub fn write_png(&self, path: &std::path::Path) -> Result<()> {
        // Caller chooses an output; refuse to overwrite any existing file.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        self.write_png_to(file, PngColor::Rgba)
    }
}
pub(super) fn check_dimensions(width: u32, height: u32, label: &str) -> Result<()> {
    ensure!(
        width > 0
            && height > 0
            && width <= 16384
            && height <= 16384
            && width as usize * height as usize <= MAX_PIXELS,
        "invalid {label} dimensions"
    );
    Ok(())
}
fn tlg(bytes: &[u8]) -> Result<Image> {
    let bytes = if bytes.starts_with(b"TLG0.0\0sds\x1a") {
        let mut r = Reader::new(&bytes[11..]);
        let len = r.u32()? as usize;
        r.take(len)?
    } else {
        bytes
    };
    if bytes.starts_with(b"TLG6.0\0raw\x1a") {
        return tlg6(bytes);
    }
    ensure!(
        bytes.starts_with(b"TLG5.0\0raw\x1a"),
        "unsupported TLG image version"
    );
    let mut r = Reader::new(&bytes[11..]);
    let channels = r.take(1)?[0] as usize;
    ensure!(channels == 3 || channels == 4, "invalid TLG5 channel count");
    let width = r.u32()?;
    let height = r.u32()?;
    let block_height = r.u32()? as usize;
    check_dimensions(width, height, "TLG5")?;
    ensure!(
        block_height > 0 && block_height <= 16384,
        "invalid TLG5 block height"
    );
    let blocks = (height as usize).div_ceil(block_height);
    r.take(blocks * 4)?;
    // libtlg allocates its plane buffers using the declared block height.
    ensure!(
        block_height * width as usize * (channels + 1) <= MAX_PIXELS * 4,
        "TLG5 block buffers exceed memory limit"
    );
    for top in (0..height as usize).step_by(block_height) {
        let size = block_height.min(height as usize - top) * width as usize;
        for _ in 0..channels {
            let mode = r.take(1)?[0];
            let packed = r.u32()? as usize;
            let plane = r.take(packed)?;
            match mode {
                0 => {
                    ensure!(
                        packed <= block_height * width as usize + 10,
                        "TLG5 compressed plane exceeds decoder buffer"
                    );
                    validate_slide(plane, size)?;
                }
                1 => ensure!(packed == size, "TLG5 raw plane length mismatch"),
                _ => anyhow::bail!("unsupported TLG5 plane encoding {mode}"),
            }
        }
    }
    ensure!(r.done(), "trailing TLG5 raw data");
    decode_tlg(bytes, width, height, channels)
}

fn tlg6(bytes: &[u8]) -> Result<Image> {
    // Validate allocation sizes and all outer compressed spans before entering
    // the community decoder. Its safe indexing can panic on malformed entropy
    // data, so translate that into the same recoverable error as other formats.
    let mut r = Reader::new(&bytes[11..]);
    let colors = r.take(1)?[0];
    ensure!(matches!(colors, 1 | 3 | 4), "invalid TLG6 channel count");
    ensure!(r.take(3)? == [0, 0, 0], "unsupported TLG6 flags");
    let width = r.u32()?;
    let height = r.u32()?;
    check_dimensions(width, height, "TLG6")?;
    let max_bits = r.u32()?;
    ensure!(
        max_bits as usize / 8 <= bytes.len() && max_bits <= 64 * 1024 * 1024,
        "TLG6 bit pool exceeds limit"
    );
    let filters = r.u32()? as usize;
    r.take(filters)?;
    for _ in 0..height.div_ceil(8) {
        for _ in 0..colors {
            let bits = r.u32()?;
            ensure!(
                bits >> 30 == 0 && bits <= max_bits,
                "invalid TLG6 entropy length"
            );
            r.take((bits as usize).div_ceil(8))?;
        }
    }
    ensure!(r.done(), "trailing TLG6 raw data");
    decode_tlg(bytes, width, height, colors as usize)
}

fn decode_tlg(bytes: &[u8], width: u32, height: u32, colors: usize) -> Result<Image> {
    let mut decoded = std::panic::catch_unwind(|| libtlg_rs::load_tlg(Cursor::new(bytes)))
        .map_err(|_| anyhow::anyhow!("malformed TLG compressed data"))??;
    let expected = width as usize * height as usize * 4;
    let rgba = match colors {
        4 => {
            ensure!(decoded.data.len() == expected, "invalid TLG output size");
            for p in decoded.data.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            decoded.data
        }
        3 => {
            let mut rgba = Vec::with_capacity(expected);
            for p in decoded.data.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[p[2], p[1], p[0], 255]);
            }
            ensure!(rgba.len() == expected, "invalid TLG output size");
            rgba
        }
        _ => {
            let mut rgba = Vec::with_capacity(expected);
            for &g in &decoded.data {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
            ensure!(rgba.len() == expected, "invalid TLG output size");
            rgba
        }
    };
    Ok(Image {
        width,
        height,
        rgba,
    })
}
// Validate token lengths without maintaining a dictionary or decoding pixels.
// The upstream decoder does not reject incomplete or overlong planes itself.
fn validate_slide(bytes: &[u8], size: usize) -> Result<()> {
    let mut r = Reader::new(bytes);
    let mut flags = 0u16;
    let mut produced = 0usize;
    while !r.done() {
        flags >>= 1;
        if flags & 256 == 0 {
            flags = u16::from(r.take(1)?[0]) | 0xff00;
        }
        let count = if flags & 1 != 0 {
            let pair = r.take(2)?;
            let length = (pair[1] as usize >> 4) + 3;
            if length == 18 {
                length + r.take(1)?[0] as usize
            } else {
                length
            }
        } else {
            r.take(1)?;
            1
        };
        produced += count;
        ensure!(produced <= size, "TLG5 LZSS output exceeds plane");
    }
    ensure!(produced == size, "incomplete TLG5 plane");
    Ok(())
}
const MS_ADPCM_ADAPTATION_TABLE: [i32; 16] = [
    230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
];
const MS_ADPCM_MAX_DELTA: i32 = i32::MAX / 768;

#[derive(Clone, Copy)]
struct AdpcmCoef {
    coef1: i16,
    coef2: i16,
}

#[derive(Clone, Copy)]
struct AdpcmChannelState {
    coef: AdpcmCoef,
    delta: i32,
    samp1: i16,
    samp2: i16,
}

impl AdpcmChannelState {
    fn step(&mut self, nibble: u8) -> i16 {
        let idx = usize::from(nibble & 0x0f);
        let idelta = self.delta;
        self.delta = ((MS_ADPCM_ADAPTATION_TABLE[idx] * idelta) >> 8).clamp(16, MS_ADPCM_MAX_DELTA);
        let pred = ((i64::from(self.samp1) * i64::from(self.coef.coef1)
            + i64::from(self.samp2) * i64::from(self.coef.coef2))
            >> 8) as i32;
        let signed = if nibble >= 8 {
            i32::from(nibble) - 16
        } else {
            i32::from(nibble)
        };
        let current =
            (signed * idelta + pred).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        self.samp2 = self.samp1;
        self.samp1 = current;
        current
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Audio {
    pub channels: u8,
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}
impl Audio {
    /// Decode integer PCM or Microsoft ADPCM WAVE data into the mixer's signed 16-bit format.
    pub fn decode_wave(bytes: &[u8], max_frames: usize) -> Result<Self> {
        ensure!(
            bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE",
            "invalid WAVE header"
        );
        let length = u64::from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])) + 8;
        ensure!(
            length >= 12 && length <= bytes.len() as u64,
            "invalid RIFF size"
        );
        let mut chunks = Reader::new(&bytes[12..length as usize]);
        let mut format = None;
        let mut data = None;
        while !chunks.done() {
            let tag = chunks.take(4)?;
            let length = chunks.u32()? as usize;
            let body = chunks.take(length)?;
            match tag {
                b"fmt " => {
                    ensure!(format.is_none(), "duplicate wave format chunk");
                    ensure!(body.len() >= 16, "invalid wave format chunk");
                    format = Some(body);
                }
                b"data" => {
                    ensure!(data.is_none(), "duplicate wave data chunk");
                    data = Some(body);
                }
                _ => {}
            }
            if !length.is_multiple_of(2) {
                chunks.take(1)?;
            }
        }
        let format = format.ok_or_else(|| anyhow::anyhow!("wave format chunk missing"))?;
        let data = data.ok_or_else(|| anyhow::anyhow!("wave data chunk missing"))?;
        let mut fmt = Reader::new(format);
        let format_tag = fmt.u16()?;
        let channels = fmt.u16()?;
        let sample_rate = fmt.u32()?;
        let avg_byte_rate = fmt.u32()?;
        let block_align = fmt.u16()?;
        let bits_per_sample = fmt.u16()?;
        match format_tag {
            1 => Self::decode_wave_pcm(
                channels,
                sample_rate,
                avg_byte_rate,
                block_align,
                bits_per_sample,
                data,
                max_frames,
            ),
            2 => Self::decode_wave_ms_adpcm(
                channels,
                sample_rate,
                block_align,
                bits_per_sample,
                &mut fmt,
                data,
                max_frames,
            ),
            _ => anyhow::bail!("unsupported wave PCM format"),
        }
    }

    fn decode_wave_pcm(
        channels: u16,
        sample_rate: u32,
        avg_byte_rate: u32,
        block_align: u16,
        bits_per_sample: u16,
        data: &[u8],
        max_frames: usize,
    ) -> Result<Self> {
        ensure!(
            matches!(bits_per_sample, 8 | 16 | 24 | 32),
            "unsupported wave PCM format"
        );
        ensure!(
            (1..=8).contains(&channels) && (1..=768_000).contains(&sample_rate),
            "invalid wave channel count or rate"
        );
        ensure!(
            block_align == channels * (bits_per_sample / 8),
            "invalid wave block alignment"
        );
        ensure!(
            sample_rate.checked_mul(u32::from(block_align)) == Some(avg_byte_rate),
            "invalid wave byte rate"
        );
        ensure!(
            data.len().is_multiple_of(usize::from(block_align)),
            "incomplete wave PCM frame"
        );
        let frames = data.len() / usize::from(block_align);
        ensure!(frames <= max_frames, "decoded audio exceeds frame limit");
        let samples = match bits_per_sample {
            8 => data.iter().map(|&b| (i16::from(b) - 128) << 8).collect(),
            16 => data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| i16::from_le_bytes(b))
                .collect(),
            24 => data
                .as_chunks::<3>()
                .0
                .iter()
                .map(|&[_, b1, b2]| i16::from_le_bytes([b1, b2]))
                .collect(),
            _ => data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&[_, _, b2, b3]| i16::from_le_bytes([b2, b3]))
                .collect(),
        };
        Ok(Self {
            channels: channels as u8,
            sample_rate,
            samples,
        })
    }

    fn decode_wave_ms_adpcm(
        channels: u16,
        sample_rate: u32,
        block_align: u16,
        bits_per_sample: u16,
        fmt: &mut Reader<'_>,
        data: &[u8],
        max_frames: usize,
    ) -> Result<Self> {
        ensure!(
            channels == 1 || channels == 2,
            "invalid MS ADPCM channel count"
        );
        ensure!(
            (1..=768_000).contains(&sample_rate),
            "invalid wave channel count or rate"
        );
        ensure!(bits_per_sample == 4, "unsupported MS ADPCM bit depth");
        let cb_size = fmt.u16()?;
        let samples_per_block = fmt.u16()?;
        let num_coef = fmt.u16()?;
        ensure!(
            (1..=256).contains(&num_coef),
            "invalid MS ADPCM coefficient count"
        );
        let coef_bytes = usize::from(num_coef) * 4;
        ensure!(
            usize::from(cb_size) >= 4 + coef_bytes,
            "invalid MS ADPCM format extension"
        );
        let mut coefs = Vec::with_capacity(usize::from(num_coef));
        for _ in 0..num_coef {
            coefs.push(AdpcmCoef {
                coef1: fmt.u16()? as i16,
                coef2: fmt.u16()? as i16,
            });
        }
        let ch = usize::from(channels);
        let header_bytes = 7 * ch;
        let block_align = usize::from(block_align);
        let spb = usize::from(samples_per_block);
        ensure!(
            spb >= 2 && block_align >= header_bytes,
            "invalid MS ADPCM block geometry"
        );
        let required_payload = ((spb - 2) * ch).div_ceil(2);
        ensure!(
            block_align - header_bytes >= required_payload,
            "MS ADPCM block too small for samples per block"
        );
        let full_blocks = data.len() / block_align;
        let rem = data.len() % block_align;
        ensure!(rem == 0 || rem >= header_bytes, "incomplete MS ADPCM block");
        let rem_frames = if rem >= header_bytes {
            (2 + ((rem - header_bytes) * 2) / ch).min(spb)
        } else {
            0
        };
        let total_frames = full_blocks
            .checked_mul(spb)
            .and_then(|n| n.checked_add(rem_frames))
            .ok_or_else(|| anyhow::anyhow!("MS ADPCM frame count overflow"))?;
        ensure!(
            total_frames <= max_frames,
            "decoded audio exceeds frame limit"
        );
        let total_samples = total_frames
            .checked_mul(ch)
            .ok_or_else(|| anyhow::anyhow!("MS ADPCM sample count overflow"))?;
        let mut samples = Vec::with_capacity(total_samples);
        for block in data.chunks(block_align) {
            let block_frames = if block.len() == block_align {
                spb
            } else {
                rem_frames
            };
            let mut states = [AdpcmChannelState {
                coef: coefs[0],
                delta: 16,
                samp1: 0,
                samp2: 0,
            }; 2];
            for (c, state) in states[..ch].iter_mut().enumerate() {
                let pred = usize::from(block[c]);
                let coef = *coefs
                    .get(pred)
                    .ok_or_else(|| anyhow::anyhow!("invalid MS ADPCM predictor index"))?;
                let delta = i16::from_le_bytes([block[ch + c * 2], block[ch + c * 2 + 1]]);
                let samp1 = i16::from_le_bytes([block[ch * 3 + c * 2], block[ch * 3 + c * 2 + 1]]);
                let samp2 = i16::from_le_bytes([block[ch * 5 + c * 2], block[ch * 5 + c * 2 + 1]]);
                *state = AdpcmChannelState {
                    coef,
                    delta: i32::from(delta),
                    samp1,
                    samp2,
                };
            }
            for state in &states[..ch] {
                samples.push(state.samp2);
            }
            for state in &states[..ch] {
                samples.push(state.samp1);
            }
            for nibble_idx in 0..(block_frames - 2) * ch {
                let byte = block[header_bytes + nibble_idx / 2];
                let nibble = if nibble_idx.is_multiple_of(2) {
                    byte >> 4
                } else {
                    byte & 0x0f
                };
                samples.push(states[nibble_idx % ch].step(nibble));
            }
        }
        Ok(Self {
            channels: channels as u8,
            sample_rate,
            samples,
        })
    }

    pub fn decode_vorbis(bytes: &[u8], max_frames: usize) -> Result<Self> {
        let mut stream = lewton::inside_ogg::OggStreamReader::new(Cursor::new(bytes))?;
        let channels = stream.ident_hdr.audio_channels;
        let sample_rate = stream.ident_hdr.audio_sample_rate;
        ensure!(
            (1..=8).contains(&channels) && (1..=768_000).contains(&sample_rate),
            "invalid Vorbis stream format"
        );
        let limit = max_frames
            .checked_mul(channels as usize)
            .ok_or_else(|| anyhow::anyhow!("audio limit overflow"))?;
        let mut samples = Vec::with_capacity(bytes.len().saturating_mul(8).min(limit).min(4 << 20));
        while let Some(packet) = stream.read_dec_packet_itl()? {
            ensure!(
                samples.len() + packet.len() <= limit,
                "decoded audio exceeds frame limit"
            );
            samples.extend(packet);
        }
        ensure!(
            samples.len().is_multiple_of(channels as usize),
            "incomplete Vorbis frame"
        );
        Ok(Self {
            channels,
            sample_rate,
            samples,
        })
    }
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels as usize
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn wave(bits: u16, data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36u32 + data.len() as u32 + data.len() as u32 % 2).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(44100u32.to_le_bytes());
        bytes.extend((44100u32 * (bits as u32 / 8)).to_le_bytes());
        bytes.extend((bits / 8).to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        if !data.len().is_multiple_of(2) {
            bytes.push(0);
        }
        bytes
    }
    #[test]
    fn wave_pcm_depths_and_bounds() {
        for (bits, data, expected) in [
            (8, vec![0, 128, 255], vec![-32768, 0, 32512]),
            (16, vec![0, 128, 0, 0, 255, 127], vec![-32768, 0, 32767]),
            (
                24,
                vec![0, 0, 128, 255, 255, 255, 255, 255, 127],
                vec![-32768, -1, 32767],
            ),
            (
                32,
                vec![0, 0, 0, 128, 255, 255, 255, 255, 255, 255, 255, 127],
                vec![-32768, -1, 32767],
            ),
        ] {
            let bytes = wave(bits, &data);
            let decoded = Audio::decode_wave(&bytes, 3).unwrap();
            assert_eq!(decoded.samples, expected);
            assert_eq!((decoded.channels, decoded.sample_rate), (1, 44100));
            assert!(Audio::decode_wave(&bytes, 2).is_err());
            for end in 0..bytes.len() {
                assert!(Audio::decode_wave(&bytes[..end], 3).is_err());
            }
        }
        assert!(Audio::decode_wave(&wave(16, &[0]), 3).is_err());
        let mut bytes = wave(16, &[0, 0]);
        bytes[32] = 1; // invalid block alignment
        assert!(Audio::decode_wave(&bytes, 3).is_err());
        bytes[32] = 2;
        bytes[20] = 3; // IEEE float is not integer PCM
        assert!(Audio::decode_wave(&bytes, 3).is_err());
    }
    #[test]
    fn wave_chunk_order_padding_and_duplicates() {
        let bytes = wave(8, &[128]);
        let mut reordered = bytes[..12].to_vec();
        reordered.extend(&bytes[36..]);
        reordered.extend(b"JUNK");
        reordered.extend(1u32.to_le_bytes());
        reordered.extend([23, 0]);
        reordered.extend(&bytes[12..36]);
        let size = (reordered.len() as u32 - 8).to_le_bytes();
        reordered[4..8].copy_from_slice(&size);
        assert_eq!(Audio::decode_wave(&reordered, 1).unwrap().samples, [0]);
        reordered.extend(&bytes[36..]);
        let size = (reordered.len() as u32 - 8).to_le_bytes();
        reordered[4..8].copy_from_slice(&size);
        assert!(Audio::decode_wave(&reordered, 2).is_err());
        let mut no_data = bytes[..36].to_vec();
        no_data[4..8].copy_from_slice(&28u32.to_le_bytes());
        assert!(Audio::decode_wave(&no_data, 3).is_err());
    }
    #[test]
    fn wave_stereo_scaling_extended_fmt_and_format_rejection() {
        for bits in [8u16, 16, 24, 32] {
            let values = [i16::MIN, 0, i16::MAX - 255, -256];
            let mut data = Vec::new();
            for value in values {
                if bits == 8 {
                    data.push(((value as i32 >> 8) + 128) as u8);
                } else {
                    let sample = (value as i32) << (bits - 16);
                    data.extend_from_slice(&sample.to_le_bytes()[..(bits / 8) as usize]);
                }
            }
            let mut bytes = wave(bits, &data);
            bytes[22..24].copy_from_slice(&2u16.to_le_bytes());
            bytes[28..32].copy_from_slice(&(44100 * 2 * u32::from(bits / 8)).to_le_bytes());
            bytes[32..34].copy_from_slice(&(2 * (bits / 8)).to_le_bytes());
            // A PCM fmt extension is ignored by the compatibility adapter.
            bytes.splice(36..36, [0u8; 6]);
            bytes[16..20].copy_from_slice(&22u32.to_le_bytes());
            let length = bytes.len() as u32 - 8;
            bytes[4..8].copy_from_slice(&length.to_le_bytes());
            let decoded = Audio::decode_wave(&bytes, 2).unwrap();
            assert_eq!(decoded.channels, 2);
            assert_eq!(decoded.samples, values);
            assert!(Audio::decode_wave(&bytes, 1).is_err());

            let mut duplicate = bytes.clone();
            duplicate.extend_from_slice(&bytes[12..42]);
            let length = duplicate.len() as u32 - 8;
            duplicate[4..8].copy_from_slice(&length.to_le_bytes());
            assert!(Audio::decode_wave(&duplicate, 2).is_err());
        }
        for channels in [0u16, 9, u16::MAX] {
            let mut bytes = wave(16, &[]);
            bytes[22..24].copy_from_slice(&channels.to_le_bytes());
            assert!(Audio::decode_wave(&bytes, 0).is_err());
        }
        for rate in [0u32, 768_001] {
            let mut bytes = wave(16, &[]);
            bytes[24..28].copy_from_slice(&rate.to_le_bytes());
            bytes[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
            assert!(Audio::decode_wave(&bytes, 0).is_err());
        }
        // Matching average byte rate does not excuse overpadded samples.
        let mut bytes = wave(16, &[0; 4]);
        bytes[32..34].copy_from_slice(&4u16.to_le_bytes());
        bytes[28..32].copy_from_slice(&(44100u32 * 4).to_le_bytes());
        assert!(Audio::decode_wave(&bytes, 2).is_err());
    }

    fn ms_adpcm_wave(
        channels: u16,
        block_align: u16,
        samples_per_block: u16,
        coefs: &[(i16, i16)],
        data: &[u8],
    ) -> Vec<u8> {
        let cb_size = (4 + coefs.len() * 4) as u16;
        let fmt_size = 18 + u32::from(cb_size);
        let riff_size = 4 + 8 + fmt_size + 8 + data.len() as u32 + (data.len() as u32 % 2);
        let mut bytes = b"RIFF".to_vec();
        bytes.extend(riff_size.to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(fmt_size.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(44100u32.to_le_bytes());
        bytes.extend(22050u32.to_le_bytes());
        bytes.extend(block_align.to_le_bytes());
        bytes.extend(4u16.to_le_bytes());
        bytes.extend(cb_size.to_le_bytes());
        bytes.extend(samples_per_block.to_le_bytes());
        bytes.extend((coefs.len() as u16).to_le_bytes());
        for &(c1, c2) in coefs {
            bytes.extend(c1.to_le_bytes());
            bytes.extend(c2.to_le_bytes());
        }
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        if !data.len().is_multiple_of(2) {
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn wave_ms_adpcm_mono_stereo_and_bounds() {
        let coefs = [(256, 0), (512, -256)];
        // Mono: 1 block, 4 frames: samp2=100, samp1=200, delta=64, coef=(256,0)
        // nibble 0 = +2 -> pred=200, cur=200+128=328, next_delta=(230*64)>>8=57
        // nibble 1 = -1 (0xf) -> pred=328, cur=328-57=271
        let mut mono_block = Vec::new();
        mono_block.push(0u8);
        mono_block.extend(64i16.to_le_bytes());
        mono_block.extend(200i16.to_le_bytes());
        mono_block.extend(100i16.to_le_bytes());
        mono_block.push(0x2f);
        let mono_wav = ms_adpcm_wave(1, 8, 4, &coefs, &mono_block);
        let decoded = Audio::decode_wave(&mono_wav, 4).unwrap();
        assert_eq!((decoded.channels, decoded.sample_rate), (1, 44100));
        assert_eq!(decoded.samples, [100, 200, 328, 271]);
        assert!(Audio::decode_wave(&mono_wav, 3).is_err());

        // Stereo: 1 block, 3 frames:
        // L: coef=(256,0), delta=32, samp2=10, samp1=20, nibble=+1 -> 20+32=52
        // R: coef=(512,-256), delta=16, samp2=100, samp1=150, nibble=-2(0xe) -> pred=200, cur=200-32=168
        let mut stereo_block = Vec::new();
        stereo_block.extend([0u8, 1u8]);
        stereo_block.extend(32i16.to_le_bytes());
        stereo_block.extend(16i16.to_le_bytes());
        stereo_block.extend(20i16.to_le_bytes());
        stereo_block.extend(150i16.to_le_bytes());
        stereo_block.extend(10i16.to_le_bytes());
        stereo_block.extend(100i16.to_le_bytes());
        stereo_block.push(0x1e);
        let stereo_wav = ms_adpcm_wave(2, 15, 3, &coefs, &stereo_block);
        let decoded = Audio::decode_wave(&stereo_wav, 3).unwrap();
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.samples, [10, 100, 20, 150, 52, 168]);

        // Invalid predictor index must fail cleanly.
        mono_block[0] = 2;
        let bad_pred = ms_adpcm_wave(1, 8, 4, &coefs, &mono_block);
        assert!(Audio::decode_wave(&bad_pred, 4).is_err());
    }

    #[test]
    fn tlg5_pixels_and_truncation() {
        let mut bytes = b"TLG5.0\0raw\x1a\x03".to_vec();
        for n in [2u32, 2, 2, 0] {
            bytes.extend(n.to_le_bytes());
        }
        for plane in [[10u8, 1, 2, 0], [20, 2, 3, 0], [30, 3, 4, 0]] {
            bytes.push(1);
            bytes.extend(4u32.to_le_bytes());
            bytes.extend(plane);
        }
        let image = Image::decode(&bytes).unwrap();
        assert_eq!(
            image.rgba,
            [
                50, 20, 30, 255, 55, 22, 33, 255, 57, 23, 35, 255, 62, 25, 38, 255
            ]
        );
        for n in 0..bytes.len() {
            assert!(Image::decode(&bytes[..n]).is_err());
        }
    }
    #[test]
    fn compressed_tlg5_overlap_and_bounds() {
        let mut bytes = b"TLG5.0\0raw\x1a\x03".to_vec();
        for n in [4u32, 1, 1, 0] {
            bytes.extend(n.to_le_bytes());
        }
        for _ in 0..3 {
            bytes.push(0);
            bytes.extend(4u32.to_le_bytes());
            bytes.extend([2, 1, 0, 0]); // literal 1, then overlapping three-byte copy
        }
        assert_eq!(
            Image::decode(&bytes).unwrap().rgba,
            [2, 1, 2, 255, 4, 2, 4, 255, 6, 3, 6, 255, 8, 4, 8, 255]
        );
        assert!(validate_slide(&[1, 0, 0xf0, 255], 10).is_err());
        assert!(validate_slide(&[0, 1], 4).is_err());
        for end in 0..bytes.len() {
            assert!(Image::decode(&bytes[..end]).is_err());
        }
    }
}
