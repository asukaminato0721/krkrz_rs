use crate::audio::{Ac3AudioChunk, Ac3AudioDecoder, MpaAudioChunk, MpaAudioDecoder};
use crate::debug_trace_enabled;
use crate::demux::{Demuxer, Packet, StreamType};
use crate::error::Result;

#[derive(Clone)]
pub struct MpegAudioF32 {
    pub pts_ms: i64,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Audio-only MPEG program/transport stream pipeline.
pub struct MpegAudioPipeline {
    demux: Demuxer,
    adec: MpaAudioDecoder,
    ac3dec: Ac3AudioDecoder,
    pkts: Vec<Packet>,
    first_video_pts_ms: Option<i64>,
}

impl Default for MpegAudioPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl MpegAudioPipeline {
    pub fn new() -> Self {
        Self {
            demux: Demuxer::new_auto(),
            adec: MpaAudioDecoder::new(),
            ac3dec: Ac3AudioDecoder::new(),
            pkts: Vec::new(),
            first_video_pts_ms: None,
        }
    }

    #[inline]
    pub fn first_video_pts_ms(&self) -> Option<i64> {
        self.first_video_pts_ms
    }

    pub fn push_with<F>(&mut self, data: &[u8], pts_90k: Option<i64>, mut on_audio: F) -> Result<()>
    where
        F: FnMut(MpegAudioF32),
    {
        self.pkts.clear();
        self.demux.push_into(data, pts_90k, &mut self.pkts);

        let mut local_pkts = std::mem::take(&mut self.pkts);
        for pkt in local_pkts.drain(..) {
            match pkt.stream_type {
                StreamType::MpegAudio => {
                    let pts_ms = pkt.pts_90k.map(pts90k_to_ms);
                    if let Err(err) =
                        self.adec
                            .push_with(&pkt.data, pts_ms, |ch: MpaAudioChunk| {
                                on_audio(MpegAudioF32 {
                                    pts_ms: ch.pts_ms,
                                    sample_rate: ch.sample_rate,
                                    channels: ch.channels,
                                    samples: ch.samples,
                                });
                            })
                        && debug_trace_enabled()
                    {
                        eprintln!("[SG_DEBUG][MOV] mpa.audio_packet.drop: {err}");
                    }
                }
                StreamType::DvdLpcmAudio => {
                    let pts_ms = pkt.pts_90k.map(pts90k_to_ms).unwrap_or(0);
                    if let Some((&substream_id, rest)) = pkt.data.split_first() {
                        if (0x80..=0x87).contains(&substream_id) {
                            let payload = if rest.len() >= 3 { &rest[3..] } else { rest };
                            if let Err(err) = self.ac3dec.push_with(
                                payload,
                                Some(pts_ms),
                                |ch: Ac3AudioChunk| {
                                    on_audio(MpegAudioF32 {
                                        pts_ms: ch.pts_ms,
                                        sample_rate: ch.sample_rate,
                                        channels: ch.channels,
                                        samples: ch.samples,
                                    });
                                },
                            ) && debug_trace_enabled()
                            {
                                eprintln!("[SG_DEBUG][MOV] ac3.audio_packet.drop: {err}");
                            }
                        } else if (0xA0..=0xAF).contains(&substream_id) {
                            if let Some(audio) = decode_dvd_private_lpcm(&pkt.data, pts_ms) {
                                on_audio(audio);
                            }
                        } else if debug_trace_enabled() {
                            eprintln!(
                                "[SG_DEBUG][MOV] dvd_private_audio.unsupported substream=0x{substream_id:02x} bytes={}",
                                pkt.data.len()
                            );
                        }
                    }
                }
                StreamType::MpegVideo => {
                    if self.first_video_pts_ms.is_none() {
                        self.first_video_pts_ms = pkt.pts_90k.map(pts90k_to_ms);
                    }
                }
                StreamType::Unknown => {}
            }
        }
        self.pkts = local_pkts;
        Ok(())
    }

    pub fn flush_with<F>(&mut self, _on_audio: F) -> Result<()>
    where
        F: FnMut(MpegAudioF32),
    {
        Ok(())
    }
}

#[inline]
fn pts90k_to_ms(v: i64) -> i64 {
    (v * 1000) / 90000
}

fn decode_dvd_private_lpcm(data: &[u8], pts_ms: i64) -> Option<MpegAudioF32> {
    if data.len() < 8 {
        return None;
    }
    let substream_id = data[0];
    // DVD private_stream_1 audio packets carry a substream id followed by a
    // 3-byte private-stream header, then the 3-byte DVD LPCM audio header.
    let lpcm = &data[4..];
    let format = lpcm[1];
    let bits_code = (format >> 6) & 0x03;
    let rate_code = (format >> 4) & 0x03;
    let channels = ((format & 0x07) + 1) as u16;
    let sample_rate = match rate_code {
        0 => 48_000,
        1 => 96_000,
        2 => 44_100,
        3 => 32_000,
        _ => return None,
    };
    let pcm = &lpcm[3..];
    let samples: Vec<f32> = match bits_code {
        0 => pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| (i16::from_be_bytes(b) as f32 / 32768.0).clamp(-1.0, 1.0))
            .collect(),
        2 => pcm
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[b0, b1, b2]| {
                let raw = ((b0 as i32) << 24) | ((b1 as i32) << 16) | ((b2 as i32) << 8);
                (raw as f32 / 2_147_483_648.0).clamp(-1.0, 1.0)
            })
            .collect(),
        1 => {
            if debug_trace_enabled() {
                eprintln!(
                    "[SG_DEBUG][MOV] dvd_lpcm_20bit.unsupported substream=0x{substream_id:02x} rate={sample_rate} channels={channels} bytes={}",
                    pcm.len()
                );
            }
            return None;
        }
        _ => return None,
    };
    if samples.is_empty() || channels == 0 {
        return None;
    }
    Some(MpegAudioF32 {
        pts_ms,
        sample_rate,
        channels,
        samples,
    })
}
