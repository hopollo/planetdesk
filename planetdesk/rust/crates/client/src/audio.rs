//! Opus decoding for host system audio.
//!
//! The host sends 48 kHz stereo Opus in 20 ms packets once the controller
//! advertises `AUDIO_OPUS`. Older hosts keep sending interleaved PCM, so both
//! payload forms are accepted here.

use opus::{Channels, Decoder};

use planetdesk_core::frame::AUDIO_FLAG_OPUS;

/// A decoded audio chunk: interleaved i16 samples plus their format.
pub struct AudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm: Vec<i16>,
}

/// Persistent Opus decoder. One instance lives for the whole session so packet
/// loss concealment and stereo state survive between frames.
pub struct AudioDecoder {
    decoder: Decoder,
    scratch: Vec<i16>,
}

impl AudioDecoder {
    pub fn new() -> Option<Self> {
        let decoder = Decoder::new(48_000, Channels::Stereo).ok()?;
        Some(Self {
            decoder,
            scratch: Vec::new(),
        })
    }

    fn decode(&mut self, packet: &[u8]) -> Option<AudioChunk> {
        let samples = self.decoder.get_nb_samples(packet).ok()?;
        self.scratch.resize(samples * 2, 0);
        let decoded = self.decoder.decode(packet, &mut self.scratch, false).ok()?;
        self.scratch.truncate(decoded * 2);
        Some(AudioChunk {
            sample_rate: 48_000,
            channels: 2,
            pcm: self.scratch.clone(),
        })
    }
}

/// Parses `[u32 rate][u16 channels][u16 flags][payload...]`.
///
/// Opus payloads are decoded; anything else is treated as interleaved i16 PCM,
/// which is the format old hosts still produce.
pub fn parse_chunk(body: &[u8], decoder: Option<&mut AudioDecoder>) -> Option<AudioChunk> {
    if body.len() < 8 {
        return None;
    }
    let sample_rate = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    let channels = u16::from_le_bytes([body[4], body[5]]);
    let flags = u16::from_le_bytes([body[6], body[7]]);
    let payload = &body[8..];

    if flags & AUDIO_FLAG_OPUS != 0 {
        return decoder?.decode(payload);
    }

    #[allow(clippy::chunks_exact_to_as_chunks)] // keeps the MSRV-friendly slice API
    let pcm = payload
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(AudioChunk {
        sample_rate,
        channels,
        pcm,
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_chunk, AudioDecoder};
    use opus::{Application, Channels, Encoder};
    use planetdesk_core::frame::AUDIO_FLAG_OPUS;

    fn header(rate: u32, channels: u16, flags: u16) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&rate.to_le_bytes());
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&flags.to_le_bytes());
        body
    }

    #[test]
    fn decodes_a_20ms_opus_packet_to_48_kilo_stereo() {
        let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio).unwrap();
        let samples: Vec<i16> = (0..960 * 2)
            .map(|i| ((i as f32 * 0.02).sin() * 8_000.0) as i16)
            .collect();
        let mut packet = vec![0u8; 4_000];
        let len = encoder.encode(&samples, &mut packet).unwrap();

        let mut body = header(48_000, 2, AUDIO_FLAG_OPUS);
        body.extend_from_slice(&packet[..len]);

        let mut decoder = AudioDecoder::new().unwrap();
        let chunk = parse_chunk(&body, Some(&mut decoder)).expect("opus chunk");
        assert_eq!(chunk.sample_rate, 48_000);
        assert_eq!(chunk.channels, 2);
        assert_eq!(chunk.pcm.len(), 960 * 2);
    }

    #[test]
    fn still_accepts_legacy_pcm_payloads() {
        let mut body = header(44_100, 2, 0);
        for sample in [1i16, -2, 3, -4] {
            body.extend_from_slice(&sample.to_le_bytes());
        }
        let chunk = parse_chunk(&body, None).expect("pcm chunk");
        assert_eq!(chunk.sample_rate, 44_100);
        assert_eq!(chunk.pcm, vec![1, -2, 3, -4]);
    }
}
