//! Video datagram packetization and reassembly.
//!
//! Layout: `[kind:1][frame_id:4][frag_index:2][frag_count:2][flags:1][seq:2][payload..]`
//! `flags` bit0 = keyframe, bit1 = last fragment of an encoded frame.

use planetdesk_protocol::{DatagramKind, MAX_DATAGRAM, VIDEO_HEADER_LEN};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const FLAG_KEYFRAME: u8 = 1 << 0;
pub const FLAG_END_OF_FRAME: u8 = 1 << 1;

/// Upper bound on `frag_count` accepted from the wire. At a LAN MTU this is
/// roughly a 16 MiB frame, well above anything a real encoder produces, and it
/// keeps a hostile `frag_count` from reserving 65535 slots per frame id.
pub const MAX_FRAGMENTS: u16 = 16_384;
/// Incomplete frames held at once. A receiver this far behind is not going to
/// finish them anyway, and video is disposable.
pub const MAX_PENDING_FRAMES: usize = 8;

#[derive(Debug, Clone)]
pub struct ReassembledFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// Splits one encoded frame into MTU-sized datagrams.
pub struct VideoPacketizer {
    frame_id: u32,
    seq: u16,
    mtu: usize,
}

impl Default for VideoPacketizer {
    fn default() -> Self {
        Self::new(MAX_DATAGRAM)
    }
}

impl VideoPacketizer {
    pub fn new(mtu: usize) -> Self {
        Self {
            frame_id: 0,
            seq: 0,
            mtu: mtu.max(VIDEO_HEADER_LEN + 64),
        }
    }

    pub fn packetize(&mut self, frame: &[u8], keyframe: bool) -> Vec<Vec<u8>> {
        let payload_max = self.mtu - VIDEO_HEADER_LEN;
        let count = frame.len().div_ceil(payload_max).max(1);
        assert!(count <= u16::MAX as usize, "frame too large to fragment");
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let start = i * payload_max;
            let end = ((i + 1) * payload_max).min(frame.len());
            let chunk = &frame[start..end];
            let mut pkt = Vec::with_capacity(VIDEO_HEADER_LEN + chunk.len());
            pkt.push(DatagramKind::Video as u8);
            pkt.extend_from_slice(&self.frame_id.to_be_bytes());
            pkt.extend_from_slice(&(i as u16).to_be_bytes());
            pkt.extend_from_slice(&(count as u16).to_be_bytes());
            let mut flags = 0u8;
            if keyframe {
                flags |= FLAG_KEYFRAME;
            }
            if i + 1 == count {
                flags |= FLAG_END_OF_FRAME;
            }
            pkt.push(flags);
            pkt.extend_from_slice(&self.seq.to_be_bytes());
            pkt.extend_from_slice(chunk);
            self.seq = self.seq.wrapping_add(1);
            out.push(pkt);
        }
        self.frame_id = self.frame_id.wrapping_add(1);
        out
    }
}

struct Partial {
    created: Instant,
    keyframe: bool,
    total: u16,
    parts: Vec<Option<Vec<u8>>>,
    received: u16,
}

/// Reassembles frames, dropping incomplete ones after `timeout`.
pub struct Defragmenter {
    partial: HashMap<u32, Partial>,
    timeout: Duration,
    /// Highest frame id already delivered, used to discard late fragments.
    delivered: Option<u32>,
}

impl Default for Defragmenter {
    fn default() -> Self {
        Self::new(Duration::from_millis(120))
    }
}

impl Defragmenter {
    pub fn new(timeout: Duration) -> Self {
        Self {
            partial: HashMap::new(),
            timeout,
            delivered: None,
        }
    }

    pub fn push(&mut self, packet: &[u8]) -> Option<ReassembledFrame> {
        if packet.len() <= VIDEO_HEADER_LEN {
            return None;
        }
        if packet[0] != DatagramKind::Video as u8 {
            return None;
        }
        let frame_id = u32::from_be_bytes([packet[1], packet[2], packet[3], packet[4]]);
        let index = u16::from_be_bytes([packet[5], packet[6]]);
        let total = u16::from_be_bytes([packet[7], packet[8]]);
        let flags = packet[9];
        if total == 0 || total > MAX_FRAGMENTS || index >= total {
            return None;
        }
        if let Some(last) = self.delivered {
            if frame_id <= last {
                return None;
            }
        }
        let known = self.partial.contains_key(&frame_id);
        if !known && self.partial.len() >= MAX_PENDING_FRAMES {
            return None;
        }
        let entry = self.partial.entry(frame_id).or_insert_with(|| Partial {
            created: Instant::now(),
            keyframe: flags & FLAG_KEYFRAME != 0,
            total,
            parts: vec![None; total as usize],
            received: 0,
        });
        // Every fragment of one frame must agree on the count, otherwise the
        // index below would address a slot this frame does not have.
        if entry.total != total {
            return None;
        }
        if entry.parts[index as usize].is_none() {
            entry.parts[index as usize] = Some(packet[VIDEO_HEADER_LEN..].to_vec());
            entry.received += 1;
        }
        if entry.received == entry.total {
            let done = self.partial.remove(&frame_id).unwrap();
            let mut data = Vec::new();
            for part in done.parts.into_iter() {
                data.extend_from_slice(&part?);
            }
            self.delivered = Some(frame_id);
            return Some(ReassembledFrame {
                frame_id,
                keyframe: done.keyframe,
                data,
            });
        }
        None
    }

    /// Call periodically to free memory held by frames that will never complete.
    pub fn reap(&mut self) {
        let timeout = self.timeout;
        self.partial.retain(|_, p| p.created.elapsed() < timeout);
    }

    pub fn pending_frames(&self) -> usize {
        self.partial.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_frame_roundtrips() {
        let mut p = VideoPacketizer::new(140);
        let frame = vec![7u8; 1000];
        let packets = p.packetize(&frame, true);
        assert!(packets.len() > 1);
        let mut d = Defragmenter::default();
        let mut got = None;
        for pkt in packets {
            if let Some(f) = d.push(&pkt) {
                got = Some(f);
            }
        }
        let f = got.expect("frame reassembled");
        assert_eq!(f.data, frame);
        assert!(f.keyframe);
    }

    #[test]
    fn out_of_order_still_delivers() {
        let mut p = VideoPacketizer::new(140);
        let frame = vec![3u8; 500];
        let mut packets = p.packetize(&frame, false);
        packets.reverse();
        let mut d = Defragmenter::default();
        let mut got = None;
        for pkt in packets {
            if let Some(f) = d.push(&pkt) {
                got = Some(f);
            }
        }
        assert_eq!(got.unwrap().data, frame);
    }

    #[test]
    fn inconsistent_fragment_counts_are_ignored_not_a_panic() {
        let mut d = Defragmenter::default();
        // Starts a frame that claims two fragments...
        let mut first = vec![DatagramKind::Video as u8];
        first.extend_from_slice(&7u32.to_be_bytes());
        first.extend_from_slice(&0u16.to_be_bytes());
        first.extend_from_slice(&2u16.to_be_bytes());
        first.push(0);
        first.extend_from_slice(&0u16.to_be_bytes());
        first.push(1);
        assert!(d.push(&first).is_none());

        // ...then a late fragment claiming a much larger count and an index
        // past the slots the frame reserved.
        let mut odd = vec![DatagramKind::Video as u8];
        odd.extend_from_slice(&7u32.to_be_bytes());
        odd.extend_from_slice(&40u16.to_be_bytes());
        odd.extend_from_slice(&64u16.to_be_bytes());
        odd.push(0);
        odd.extend_from_slice(&1u16.to_be_bytes());
        odd.push(2);
        assert!(d.push(&odd).is_none());
        assert_eq!(d.pending_frames(), 1);
    }

    #[test]
    fn a_hostile_fragment_count_is_refused() {
        let mut d = Defragmenter::default();
        for (index, total) in [(0u16, u16::MAX), (0, MAX_FRAGMENTS + 1), (5, 0)] {
            let mut packet = vec![DatagramKind::Video as u8];
            packet.extend_from_slice(&1u32.to_be_bytes());
            packet.extend_from_slice(&index.to_be_bytes());
            packet.extend_from_slice(&total.to_be_bytes());
            packet.push(0);
            packet.extend_from_slice(&0u16.to_be_bytes());
            packet.push(9);
            assert!(d.push(&packet).is_none());
        }
        // Nothing was reserved for any of them.
        assert_eq!(d.pending_frames(), 0);
    }

    #[test]
    fn pending_frames_are_capped() {
        let mut d = Defragmenter::default();
        for frame_id in 0..(MAX_PENDING_FRAMES as u32 + 4) {
            let mut packet = vec![DatagramKind::Video as u8];
            packet.extend_from_slice(&frame_id.to_be_bytes());
            packet.extend_from_slice(&0u16.to_be_bytes());
            packet.extend_from_slice(&4u16.to_be_bytes());
            packet.push(0);
            packet.extend_from_slice(&0u16.to_be_bytes());
            packet.push(1);
            d.push(&packet);
        }
        assert_eq!(d.pending_frames(), MAX_PENDING_FRAMES);
    }

    #[test]
    fn incomplete_frame_is_dropped() {
        let mut p = VideoPacketizer::new(140);
        let packets = p.packetize(&vec![1u8; 900], false);
        let mut d = Defragmenter::new(Duration::from_millis(0));
        for pkt in packets.iter().take(packets.len() - 1) {
            assert!(d.push(pkt).is_none());
        }
        std::thread::sleep(Duration::from_millis(2));
        d.reap();
        assert_eq!(d.pending_frames(), 0);
    }
}
