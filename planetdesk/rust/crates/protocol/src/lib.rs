//! Shared wire types for PlanetDesk controllers and hosts.

pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/planetdesk.v1.rs"));
}

pub use v1::*;

/// Datagram kind prefix, first byte of every unreliable packet.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramKind {
    Video = 1,
    Audio = 2,
    Input = 3,
}

impl DatagramKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Video),
            2 => Some(Self::Audio),
            3 => Some(Self::Input),
            _ => None,
        }
    }
}

/// Header for video datagrams: `[kind:1][frame_id:4][frag_index:2][frag_count:2][flags:1][seq:2]`.
pub const VIDEO_HEADER_LEN: usize = 12;
pub const AUDIO_HEADER_LEN: usize = 9;
pub const MAX_DATAGRAM: usize = 1200;

/// Feature bits gating optional behavior; host and client share this map.
pub mod features {
    pub const FPS_90: u64 = 1 << 0;
    pub const FPS_144: u64 = 1 << 1;
    pub const HDR: u64 = 1 << 2;
    pub const CHROMA_444: u64 = 1 << 3;
    pub const MULTI_MONITOR: u64 = 1 << 4;
    pub const PRIVACY_SCREEN: u64 = 1 << 5;
    pub const FILE_TRANSFER: u64 = 1 << 6;
    pub const CLIPBOARD: u64 = 1 << 7;
    pub const GAMEPAD: u64 = 1 << 8;
    pub const TERMINAL: u64 = 1 << 9;
    pub const VIRTUAL_DISPLAY: u64 = 1 << 10;
    pub const AV1: u64 = 1 << 11;
    pub const HEVC: u64 = 1 << 12;
    pub const DRAW: u64 = 1 << 13;
    /// Controller can decode Opus audio frames; otherwise the host sends PCM.
    pub const AUDIO_OPUS: u64 = 1 << 14;
    /// This build can hand its installer to the peer and apply one received.
    pub const UPDATE: u64 = 1 << 15;
    /// The host reads gamepad states from the unordered input data channel
    /// ([`INPUT_CHANNEL_ID`](crate::INPUT_CHANNEL_ID)), dropping stale ones by
    /// envelope `seq`.
    pub const INPUT_CHANNEL: u64 = 1 << 16;
    /// The host plays controller microphone packets (`MicAudio`) into a
    /// virtual Windows microphone.
    pub const MIC: u64 = 1 << 17;
    /// The host can admit additional view-only connections and relay a
    /// control handover request to the active controller.
    pub const MULTI_VIEWER: u64 = 1 << 18;
    /// The host lists its windows and can stream a single one.
    pub const WINDOW_CAPTURE: u64 = 1 << 19;
}

/// SCTP stream id of the unordered, no-retransmit WebRTC data channel that
/// carries gamepad states. Negotiated out of band: both peers create it with
/// this id, so no in-band OPEN message can be lost on it.
pub const INPUT_CHANNEL_ID: u16 = 7;
/// Label of that channel (informational, both sides create it themselves).
pub const INPUT_CHANNEL_LABEL: &str = "planetdesk-input";

/// Annotation bodies, built in one place so the controller and the host always
/// agree on field meaning. Stroke coordinates are normalized 0..1 of the
/// streamed monitor and clamped here, since a stray drag past the edge must not
/// paint off-screen.
pub mod draw {
    use crate::v1;

    /// Stroke phases used by [`DrawStroke::phase`](v1::DrawStroke).
    pub const PHASE_START: u32 = 1;
    pub const PHASE_MOVE: u32 = 2;
    pub const PHASE_END: u32 = 3;

    pub fn toggle(enabled: bool) -> v1::DrawToggle {
        v1::DrawToggle { enabled }
    }

    pub fn stroke(id: u32, phase: u32, x: f32, y: f32) -> v1::DrawStroke {
        v1::DrawStroke {
            id,
            phase,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        }
    }

    pub fn clear() -> v1::DrawClear {
        v1::DrawClear {}
    }
}
