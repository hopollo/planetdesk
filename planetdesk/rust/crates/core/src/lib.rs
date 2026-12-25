//! PlanetDesk shared runtime: wire framing, video packetization, session config.

pub mod congestion;
pub mod discovery;
pub mod frame;
pub mod github;
pub mod input;
pub mod packet;
pub mod quic;
pub mod relay;
pub mod session;
pub mod update;
pub mod version;

pub use frame::{
    decode_envelope, decode_frame, decode_video, decode_video_with_ts, encode_audio,
    encode_audio_into, encode_envelope, encode_frame, encode_frame_into, encode_video,
    encode_video_into, encode_video_ts,
};
pub use packet::{Defragmenter, ReassembledFrame, VideoPacketizer};
pub use session::{Role, SessionConfig};
