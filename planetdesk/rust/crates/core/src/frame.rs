//! Typed framing for the session stream.
//!
//! `[kind:1][len:4 BE][payload..]`
//! kind 0 = control (protobuf `Envelope`), 1 = video (H.264 Annex-B, see below),
//! 2 = audio, 3 = file chunk.
//!
//! Video payload starts with one flags byte: bit0 = keyframe.
//! Audio payload starts with `[u32 rate][u16 channels][u16 flags]`, where
//! `AUDIO_FLAG_OPUS` marks an Opus packet. Without that bit the rest is
//! interleaved little-endian i16 PCM, which is what older controllers expect.

use anyhow::{bail, Result};
use bytes::{Buf, BufMut, BytesMut};
use planetdesk_protocol::Envelope;

/// Hard cap on a single control message, protects against malformed peers.
pub const MAX_CONTROL_FRAME: usize = 16 * 1024 * 1024;
pub const MAX_VIDEO_FRAME: usize = 64 * 1024 * 1024;

pub const KIND_CONTROL: u8 = 0;
pub const KIND_VIDEO: u8 = 1;
pub const KIND_AUDIO: u8 = 2;
pub const KIND_FILE: u8 = 3;

pub const VIDEO_FLAG_KEYFRAME: u8 = 1 << 0;
/// When set, an 8-byte little-endian host send time (epoch microseconds)
/// follows the flags byte, before the access unit.
pub const VIDEO_FLAG_HOST_TS: u8 = 1 << 1;

/// Audio payload flag: the remaining bytes are one Opus packet.
pub const AUDIO_FLAG_OPUS: u16 = 1 << 0;

pub fn encode_frame(kind: u8, body: &[u8]) -> BytesMut {
    let mut out = BytesMut::with_capacity(body.len() + 5);
    encode_frame_into(&mut out, kind, body);
    out
}

/// Appends one frame to `out`, so a caller that already owns a buffer pays no
/// allocation at all.
pub fn encode_frame_into(out: &mut BytesMut, kind: u8, body: &[u8]) {
    out.reserve(body.len() + 5);
    out.put_u8(kind);
    out.put_u32(body.len() as u32);
    out.extend_from_slice(body);
}

/// Decode one frame from `buf`, consuming it. `Ok(None)` means "need more bytes".
pub fn decode_frame(buf: &mut BytesMut) -> Result<Option<(u8, BytesMut)>> {
    if buf.len() < 5 {
        return Ok(None);
    }
    let kind = buf[0];
    let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    let cap = match kind {
        KIND_CONTROL => MAX_CONTROL_FRAME,
        KIND_VIDEO => MAX_VIDEO_FRAME,
        _ => MAX_VIDEO_FRAME,
    };
    if len > cap {
        bail!("frame kind {kind} exceeds cap: {len} > {cap}");
    }
    if buf.len() < 5 + len {
        return Ok(None);
    }
    buf.advance(5);
    let body = buf.split_to(len);
    Ok(Some((kind, body)))
}

pub fn encode_envelope(env: &Envelope) -> Result<BytesMut> {
    // Measure first so the header and the protobuf body land in one
    // allocation: the old path built a body Vec, then a frame buffer, then
    // copied that into the send queue.
    let len = prost::Message::encoded_len(env);
    if len > MAX_CONTROL_FRAME {
        bail!("control frame too large: {len}");
    }
    let mut out = BytesMut::with_capacity(len + 5);
    out.put_u8(KIND_CONTROL);
    out.put_u32(len as u32);
    prost::Message::encode(env, &mut out)?;
    Ok(out)
}

pub fn decode_envelope(buf: &mut BytesMut) -> Result<Option<Envelope>> {
    let Some((kind, body)) = decode_frame(buf)? else {
        return Ok(None);
    };
    if kind != KIND_CONTROL {
        bail!("expected control frame, got kind {kind}");
    }
    Ok(Some(prost::Message::decode(body)?))
}

pub fn encode_video(data: &[u8], keyframe: bool) -> BytesMut {
    let mut out = BytesMut::with_capacity(data.len() + 6);
    encode_video_into(&mut out, data, keyframe, None);
    out
}

/// Like [`encode_video`], plus the host send time in epoch microseconds. Used
/// by the zero-copy path so the controller can log a one-way delta.
pub fn encode_video_ts(data: &[u8], keyframe: bool, host_send_us: u64) -> BytesMut {
    let mut out = BytesMut::with_capacity(data.len() + 14);
    encode_video_into(&mut out, data, keyframe, Some(host_send_us));
    out
}

/// Writes one video frame (header, flags, optional host timestamp, access
/// unit) into `out` in a single pass. The access unit is copied once, which is
/// the minimum for putting it on the wire.
pub fn encode_video_into(
    out: &mut BytesMut,
    data: &[u8],
    keyframe: bool,
    host_send_us: Option<u64>,
) {
    let body_len = 1 + if host_send_us.is_some() { 8 } else { 0 } + data.len();
    out.reserve(body_len + 5);
    out.put_u8(KIND_VIDEO);
    out.put_u32(body_len as u32);
    let mut flags = if keyframe { VIDEO_FLAG_KEYFRAME } else { 0 };
    if host_send_us.is_some() {
        flags |= VIDEO_FLAG_HOST_TS;
    }
    out.put_u8(flags);
    if let Some(host_send_us) = host_send_us {
        out.put_u64_le(host_send_us);
    }
    out.put_slice(data);
}

/// Encodes one audio frame in a single allocation.
///
/// Payload layout: `[u32 rate][u16 channels][u16 flags][payload...]`.
pub fn encode_audio(rate: u32, channels: u16, flags: u16, payload: &[u8]) -> BytesMut {
    let body_len = 8 + payload.len();
    let mut out = BytesMut::with_capacity(5 + body_len);
    encode_audio_into(&mut out, rate, channels, flags, payload);
    out
}

/// Appends one audio frame to an existing buffer.
pub fn encode_audio_into(
    out: &mut BytesMut,
    rate: u32,
    channels: u16,
    flags: u16,
    payload: &[u8],
) {
    let body_len = 8 + payload.len();
    out.reserve(5 + body_len);
    out.put_u8(KIND_AUDIO);
    out.put_u32(body_len as u32);
    out.put_u32_le(rate);
    out.put_u16_le(channels);
    out.put_u16_le(flags);
    out.put_slice(payload);
}

pub fn decode_video(body: &[u8]) -> Result<(bool, &[u8])> {
    let (key, _, data) = decode_video_with_ts(body)?;
    Ok((key, data))
}

/// Decodes the flags, the optional host send time, and the access unit.
pub fn decode_video_with_ts(body: &[u8]) -> Result<(bool, Option<u64>, &[u8])> {
    if body.is_empty() {
        bail!("empty video payload");
    }
    let flags = body[0];
    let mut data = &body[1..];
    let ts = if flags & VIDEO_FLAG_HOST_TS != 0 {
        if data.len() < 8 {
            bail!("short video payload: missing host timestamp");
        }
        let ts = u64::from_le_bytes(data[..8].try_into().unwrap());
        data = &data[8..];
        Some(ts)
    } else {
        None
    };
    Ok((flags & VIDEO_FLAG_KEYFRAME != 0, ts, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetdesk_protocol::v1;

    fn ping(seq: u64) -> Envelope {
        Envelope {
            seq,
            body: Some(v1::envelope::Body::Ping(v1::Ping { sent_us: seq })),
        }
    }

    #[test]
    fn control_roundtrip() {
        let mut buf = encode_envelope(&ping(7)).unwrap();
        let got = decode_envelope(&mut buf).unwrap().unwrap();
        assert_eq!(got.seq, 7);
        assert!(buf.is_empty());
    }

    #[test]
    fn partial_frame_waits() {
        let full = encode_envelope(&ping(1)).unwrap();
        let mut partial = full.clone();
        partial.truncate(full.len() - 1);
        assert!(decode_envelope(&mut partial).unwrap().is_none());
    }

    #[test]
    fn mixed_frames_decode_in_order() {
        let mut buf = encode_envelope(&ping(1)).unwrap();
        buf.extend_from_slice(&encode_video(&[9, 9, 9], true));

        let (kind, body) = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(kind, KIND_CONTROL);
        assert!(!body.is_empty());

        let (kind, body) = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(kind, KIND_VIDEO);
        let (key, data) = decode_video(&body).unwrap();
        assert!(key);
        assert_eq!(data, &[9, 9, 9]);
        assert!(buf.is_empty());
    }

    #[test]
    fn video_timestamp_roundtrip() {
        let mut buf = encode_video_ts(&[1, 2, 3], false, 42);
        let (kind, body) = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(kind, KIND_VIDEO);
        let (key, ts, data) = decode_video_with_ts(&body).unwrap();
        assert!(!key);
        assert_eq!(ts, Some(42));
        assert_eq!(data, &[1, 2, 3]);
        // Old decoders still get the access unit without the metadata.
        let (key, data) = decode_video(&body).unwrap();
        assert!(!key);
        assert_eq!(data, &[1, 2, 3]);
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let mut buf = BytesMut::new();
        buf.put_u8(KIND_CONTROL);
        buf.put_u32(MAX_CONTROL_FRAME as u32 + 1);
        assert!(decode_frame(&mut buf).is_err());
    }
}
