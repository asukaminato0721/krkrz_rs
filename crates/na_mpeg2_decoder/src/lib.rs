//! na_mpeg2_decoder: MPEG-1/2 video plus MPEG audio (MP1/2/3), DVD private LPCM, and AC-3 decode helpers.

pub mod audio;
pub mod av;
pub mod convert;
pub mod demux;
pub mod error;
pub mod video;

pub use audio::{Ac3AudioChunk, Ac3AudioDecoder, MpaAudioChunk, MpaAudioDecoder};
pub use av::{MpegAudioF32, MpegAudioPipeline};
pub use convert::frame_to_rgba_bt601_limited;
pub use demux::{Demuxer, Packet, StreamType};
pub use error::{AvError, Result as AvResult};
pub use video::{Decoder, Frame, PixelFormat};

#[inline]
pub(crate) fn debug_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("SG_MOVIE_TRACE").is_some() || std::env::var_os("SG_DEBUG").is_some()
    })
}

/// Fast 3-byte-skip MPEG start code scanner (`00 00 01 xx`).
#[inline]
pub(crate) fn find_start_code(buf: &[u8], from: usize) -> Option<(usize, u8)> {
    let end = buf.len().checked_sub(1)?;
    let mut i = from + 2;
    while i < end {
        let b = buf[i];
        if b == 1 {
            if buf[i - 1] == 0 && buf[i - 2] == 0 {
                return Some((i - 2, buf[i + 1]));
            }
            i += 3;
        } else if b == 0 {
            i += 1;
        } else {
            i += 3;
        }
    }
    None
}
