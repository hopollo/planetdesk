//! Opus encoding for system audio.
//!
//! WASAPI loopback hands us interleaved i16 at the endpoint's rate and channel
//! count, which is not always 48 kHz stereo. Opus only accepts 8/12/16/24/48
//! kHz, so this module downmixes to stereo, resamples to 48 kHz when needed,
//! and packs the result into 20 ms frames.

use anyhow::{anyhow, Result};
use opus::{Application, Bandwidth, Bitrate, Channels, Encoder};

/// Opus stream rate. Packets are always described as this, whatever the endpoint.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// 20 ms at 48 kHz.
const FRAME_SAMPLES: usize = SAMPLE_RATE as usize / 50;
const BITRATE: i32 = 96_000;

/// Turns endpoint PCM into 48 kHz stereo Opus packets.
pub struct AudioEncoder {
    encoder: Encoder,
    source_rate: u32,
    source_channels: usize,
    pending: Vec<i16>,
    packet: Vec<u8>,
    /// Input frames not yet consumed by the resampler, as interleaved stereo.
    carry: Vec<i16>,
    /// Fractional read position within `carry` + the next input chunk.
    phase: f64,
}

impl AudioEncoder {
    pub fn new(source_rate: u32, source_channels: u16) -> Result<Self> {
        let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Stereo, Application::Audio)
            .map_err(|e| anyhow!("opus encoder: {e}"))?;
        encoder
            .set_bitrate(Bitrate::Bits(BITRATE))
            .map_err(|e| anyhow!("opus bitrate: {e}"))?;
        encoder
            .set_max_bandwidth(Bandwidth::Fullband)
            .map_err(|e| anyhow!("opus bandwidth: {e}"))?;
        encoder
            .set_vbr(true)
            .map_err(|e| anyhow!("opus vbr: {e}"))?;

        Ok(Self {
            encoder,
            source_rate,
            source_channels: source_channels.max(1) as usize,
            pending: Vec::with_capacity(FRAME_SAMPLES * CHANNELS * 2),
            packet: vec![0u8; 4_000],
            carry: Vec::new(),
            phase: 0.0,
        })
    }

    /// Converts one endpoint chunk and returns every complete 20 ms packet.
    pub fn push(&mut self, pcm: &[i16]) -> Result<Vec<Vec<u8>>> {
        let stereo = self.to_stereo(pcm);
        if self.source_rate == SAMPLE_RATE {
            self.pending.extend_from_slice(&stereo);
        } else {
            let resampled = self.resample(&stereo);
            self.pending.extend_from_slice(&resampled);
        }

        let mut packets = Vec::new();
        while self.pending.len() >= FRAME_SAMPLES * CHANNELS {
            let frame: Vec<i16> = self.pending.drain(..FRAME_SAMPLES * CHANNELS).collect();
            let len = self
                .encoder
                .encode(&frame, &mut self.packet)
                .map_err(|e| anyhow!("opus encode: {e}"))?;
            if len > 0 {
                packets.push(self.packet[..len].to_vec());
            }
        }
        Ok(packets)
    }

    /// Downmixes to stereo, preserving the source sample rate.
    fn to_stereo(&self, pcm: &[i16]) -> Vec<i16> {
        let channels = self.source_channels;
        if channels == 2 {
            return pcm.to_vec();
        }

        let mut out = Vec::with_capacity(pcm.len() / channels * CHANNELS);
        for frame in pcm.chunks_exact(channels) {
            match channels {
                1 => {
                    out.push(frame[0]);
                    out.push(frame[0]);
                }
                _ => {
                    // FL, FR, FC, LFE, then back channels. LFE is dropped: Opus
                    // stereo has no discrete low-frequency channel, and folding
                    // it in only muddies the mix.
                    let mut left = frame[0] as f32;
                    let mut right = frame[1] as f32;
                    if channels >= 3 {
                        let center = frame[2] as f32 * 0.707;
                        left += center;
                        right += center;
                    }
                    if channels >= 5 {
                        let (back_left, back_right) = if channels >= 6 {
                            (frame[4], frame[5])
                        } else {
                            (frame[3], frame[4])
                        };
                        left += back_left as f32 * 0.707;
                        right += back_right as f32 * 0.707;
                    } else if channels == 4 {
                        left += frame[2] as f32 * 0.707;
                        right += frame[3] as f32 * 0.707;
                    }
                    out.push(clamp(left));
                    out.push(clamp(right));
                }
            }
        }
        out
    }

    /// Linear resampling to 48 kHz. Streaming-safe: the final input frame is
    /// kept between chunks so interpolation has a left neighbour.
    fn resample(&mut self, input: &[i16]) -> Vec<i16> {
        let mut buffer = Vec::with_capacity(self.carry.len() + input.len());
        buffer.extend_from_slice(&self.carry);
        buffer.extend_from_slice(input);

        let frames = buffer.len() / CHANNELS;
        let ratio = self.source_rate as f64 / SAMPLE_RATE as f64;
        let mut out = Vec::with_capacity(((frames as f64 / ratio) as usize + 2) * CHANNELS);
        let mut pos = self.phase;

        while (pos.floor() as usize) + 1 < frames {
            let index = pos.floor() as usize;
            let frac = pos - index as f64;
            let left = lerp(
                buffer[index * CHANNELS] as f64,
                buffer[(index + 1) * CHANNELS] as f64,
                frac,
            );
            let right = lerp(
                buffer[index * CHANNELS + 1] as f64,
                buffer[(index + 1) * CHANNELS + 1] as f64,
                frac,
            );
            out.push(left.round() as i16);
            out.push(right.round() as i16);
            pos += ratio;
        }

        let consumed = (pos.floor() as usize).min(frames);
        self.carry.clear();
        self.carry.extend_from_slice(&buffer[consumed * CHANNELS..]);
        self.phase = pos - consumed as f64;
        out
    }
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn clamp(value: f32) -> i16 {
    value.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

#[cfg(test)]
mod tests {
    use super::{AudioEncoder, FRAME_SAMPLES, SAMPLE_RATE};

    #[test]
    fn forty_eight_kilo_stereo_passes_through_as_twenty_ms_packets() {
        let mut encoder = AudioEncoder::new(SAMPLE_RATE, 2).unwrap();
        let pcm = vec![0i16; FRAME_SAMPLES * 2 * 2];
        let packets = encoder.push(&pcm).unwrap();
        assert_eq!(packets.len(), 2);
        assert!(!packets[0].is_empty());
    }

    #[test]
    fn mono_is_duplicated_into_both_channels() {
        let encoder = AudioEncoder::new(SAMPLE_RATE, 1).unwrap();
        let stereo = encoder.to_stereo(&[123, -456]);
        assert_eq!(stereo, vec![123, 123, -456, -456]);
    }

    #[test]
    fn resampling_preserves_roughly_the_same_duration() {
        let mut encoder = AudioEncoder::new(44_100, 2).unwrap();
        // 100 ms of silence at 44.1 kHz.
        let pcm = vec![0i16; 4_410 * 2];
        let packets = encoder.push(&pcm).unwrap();
        // 100 ms is five 20 ms frames; the streaming resampler keeps one input
        // frame for continuity, so the tail may stay partial.
        assert!(packets.len() >= 4);
        assert!(packets.len() <= 5);
    }
}
