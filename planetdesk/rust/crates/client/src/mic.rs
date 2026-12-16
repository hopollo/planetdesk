//! Microphone encoding: 48 kHz mono PCM from the phone into the 20 ms Opus
//! packets the host plays into VB-CABLE (`MicAudio`).

use opus::{Application, Bitrate, Channels, Encoder};

/// Samples in one 20 ms packet at 48 kHz mono.
pub const FRAME: usize = 960;

/// Most PCM held while waiting for a full frame. A stalled caller that dumps a
/// big buffer only sends its newest second; older voice is useless.
const MAX_PENDING: usize = 48_000;

pub struct MicEncoder {
    encoder: Encoder,
    pending: Vec<i16>,
    out: Vec<u8>,
}

impl MicEncoder {
    pub fn new() -> Option<Self> {
        let mut encoder = Encoder::new(48_000, Channels::Mono, Application::Voip).ok()?;
        encoder.set_bitrate(Bitrate::Bits(32_000)).ok()?;
        // Voice over a lossy path: in-band FEC lets the decoder rebuild a lost
        // packet from the next one.
        let _ = encoder.set_inband_fec(true);
        let _ = encoder.set_packet_loss_perc(10);
        Some(Self {
            encoder,
            pending: Vec::with_capacity(FRAME * 4),
            out: vec![0; 1_500],
        })
    }

    /// Buffers `pcm` and returns every full 20 ms packet it completes.
    pub fn push(&mut self, pcm: &[i16]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(pcm);
        if self.pending.len() > MAX_PENDING {
            let extra = self.pending.len() - MAX_PENDING;
            self.pending.drain(..extra);
        }
        let mut packets = Vec::new();
        let mut start = 0;
        while self.pending.len() - start >= FRAME {
            let frame = &self.pending[start..start + FRAME];
            if let Ok(n) = self.encoder.encode(frame, &mut self.out) {
                packets.push(self.out[..n].to_vec());
            }
            start += FRAME;
        }
        self.pending.drain(..start);
        packets
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_whole_frames_and_keeps_the_rest() {
        let mut enc = MicEncoder::new().unwrap();
        assert!(enc.push(&vec![0; FRAME - 1]).is_empty());
        let packets = enc.push(&vec![100; FRAME + 2]);
        assert_eq!(packets.len(), 2);
        assert_eq!(enc.pending.len(), 1);
    }

    #[test]
    fn packets_decode_back_to_20ms() {
        let mut enc = MicEncoder::new().unwrap();
        let tone: Vec<i16> = (0..FRAME)
            .map(|i| ((i as f32 * 0.05).sin() * 6_000.0) as i16)
            .collect();
        let packet = enc.push(&tone).pop().unwrap();
        let mut dec = opus::Decoder::new(48_000, Channels::Mono).unwrap();
        let mut pcm = vec![0i16; FRAME * 6];
        assert_eq!(dec.decode(&packet, &mut pcm, false).unwrap(), FRAME);
    }
}
