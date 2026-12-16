//! Session configuration shared by controller and host.

use planetdesk_protocol::{features, Capabilities};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Controller,
    Controlled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub role: Role,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub bitrate_kbps: u32,
    pub codec: String,
    pub chroma_444: bool,
    pub hdr: bool,
    pub audio: bool,
    pub adaptive_bitrate: bool,
    /// Reed-Solomon parity percentage kept for video, 0 disables FEC.
    pub fec_percent: u8,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            role: Role::Controller,
            fps: 60,
            width: 1920,
            height: 1080,
            bitrate_kbps: 8_100,
            codec: "h264".into(),
            chroma_444: false,
            hdr: false,
            audio: true,
            adaptive_bitrate: true,
            fec_percent: 15,
        }
    }
}

impl SessionConfig {
    /// Requested frame rate clamped to what the host can produce.
    pub fn clamp_fps(fps: u32) -> u32 {
        fps.clamp(1, 240)
    }

    pub fn host_capabilities() -> Capabilities {
        let bits = features::FPS_90
            | features::FPS_144
            | features::MULTI_MONITOR
            | features::PRIVACY_SCREEN
            | features::FILE_TRANSFER
            | features::CLIPBOARD
            | features::GAMEPAD
            | features::TERMINAL
            | features::VIRTUAL_DISPLAY
            | features::HEVC
            | features::AUDIO_OPUS
            | features::DRAW
            | features::UPDATE
            | features::MIC
            | features::MULTI_VIEWER;
        Capabilities {
            feature_bits: bits,
            features: vec![
                "fps_90".into(),
                "fps_144".into(),
                "multi_monitor".into(),
                "privacy_screen".into(),
                "file_transfer".into(),
                "clipboard".into(),
                "gamepad".into(),
                "terminal".into(),
                "virtual_display".into(),
                "hevc".into(),
                "audio_opus".into(),
                "draw".into(),
                "update".into(),
                "multi_viewer".into(),
                "mic".into(),
            ],
            max_fps: 144,
            max_width: 3840,
            max_height: 2160,
            codecs: vec!["h264".into(), "hevc".into()],
            // Filled by each side from its own build; a pre-update peer leaves
            // these empty/false and is simply not prompted.
            host_version: env!("CARGO_PKG_VERSION").to_string(),
            can_self_update: false,
            view_only: false,
        }
    }
}
