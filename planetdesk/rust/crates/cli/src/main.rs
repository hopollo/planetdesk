//! Headless controller used to smoke-test a host without the Flutter app.
//!
//! Usage: planetdesk-cli [host:port] [seconds] [--save out.h264]

use anyhow::Result;
use bytes::BytesMut;
use planetdesk_core::{decode_frame, decode_video, encode_envelope, frame::KIND_VIDEO};
use planetdesk_protocol::{v1, Envelope};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::info;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1).peekable();
    let mut addr = "127.0.0.1:47820".to_string();
    let mut secs = 5u64;
    let mut save_path: Option<String> = None;
    let mut decode = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--save" => save_path = args.next(),
            "--decode" => decode = true,
            other => {
                if let Ok(n) = other.parse::<u64>() {
                    secs = n;
                } else {
                    addr = other.to_string();
                }
            }
        }
    }

    let mut sock = TcpStream::connect(&addr).await?;
    info!(%addr, "connected");

    let mut buf = BytesMut::new();
    let mut chunk = vec![0u8; 256 * 1024];

    // Host sends capabilities first.
    let n = sock.read(&mut chunk).await?;
    buf.extend_from_slice(&chunk[..n]);
    while let Some((kind, body)) = decode_frame(&mut buf)? {
        if kind != planetdesk_core::frame::KIND_CONTROL {
            continue;
        }
        let env: Envelope = prost::Message::decode(body)?;
        if let Some(v1::envelope::Body::Capabilities(caps)) = env.body {
            info!(bits = caps.feature_bits, codecs = ?caps.codecs, "host capabilities");
        }
    }

    let describe = Envelope {
        seq: 1,
        body: Some(v1::envelope::Body::CaptureDescribe(v1::CaptureDescribe {})),
    };
    sock.write_all(&encode_envelope(&describe)?).await?;

    let select = Envelope {
        seq: 2,
        body: Some(v1::envelope::Body::CaptureSelect(v1::CaptureSelect {
            display_index: 0,
            width: 0,
            height: 0,
            fps: 60,
            bitrate_kbps: 8_100,
            codec: "h264".into(),
            chroma: 0,
            hdr: false,
            window_id: 0,
            local_cursor: false,
        })),
    };
    sock.write_all(&encode_envelope(&select)?).await?;

    let ping = Envelope {
        seq: 3,
        body: Some(v1::envelope::Body::Ping(v1::Ping { sent_us: now_us() })),
    };
    sock.write_all(&encode_envelope(&ping)?).await?;

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut keyframes = 0u64;
    let mut first_frame_at: Option<Instant> = None;
    let mut sink: Option<std::fs::File> = match &save_path {
        Some(p) => Some(std::fs::File::create(p)?),
        None => None,
    };
    let mut decoder = if decode {
        Some(openh264::decoder::Decoder::new()?)
    } else {
        None
    };
    let mut decoded_frames = 0u64;
    let mut decoded_bytes = 0u64;

    while Instant::now() < deadline {
        let n = match tokio::time::timeout(Duration::from_millis(500), sock.read(&mut chunk)).await
        {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => continue,
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some((kind, body)) = decode_frame(&mut buf)? {
            if kind == KIND_VIDEO {
                let (key, data) = decode_video(&body)?;
                frames += 1;
                bytes += data.len() as u64;
                if key {
                    keyframes += 1;
                }
                first_frame_at.get_or_insert_with(Instant::now);
                if let Some(f) = sink.as_mut() {
                    use std::io::Write;
                    f.write_all(data)?;
                }
                if let Some(dec) = decoder.as_mut() {
                    if let Some(yuv) = dec.decode(data)? {
                        let (w, h) = {
                            use openh264::formats::YUVSource;
                            yuv.dimensions()
                        };
                        let mut rgba = vec![0u8; w * h * 4];
                        yuv.write_rgba8(&mut rgba);
                        decoded_frames += 1;
                        decoded_bytes += rgba.len() as u64;
                        if decoded_frames == 1 {
                            println!("decoded first frame: {w}x{h}");
                        }
                    }
                }
                continue;
            }
            let env: Envelope = prost::Message::decode(body)?;
            match env.body {
                Some(v1::envelope::Body::CaptureState(s)) => {
                    info!(
                        active = s.active,
                        width = s.width,
                        height = s.height,
                        codec = %s.codec,
                        displays = s.displays.len(),
                        "capture state"
                    );
                }
                Some(v1::envelope::Body::Pong(p)) => {
                    let rtt_ms = (now_us().saturating_sub(p.sent_us)) as f64 / 1000.0;
                    info!(rtt_ms, "pong");
                }
                Some(v1::envelope::Body::ErrorReport(e)) => {
                    info!(code = e.code, message = %e.message, "host error");
                }
                _ => {}
            }
        }
    }

    let window = first_frame_at
        .map(|t| t.elapsed().as_secs_f64())
        .unwrap_or(1.0)
        .max(0.001);
    println!(
        "frames={frames} keyframes={keyframes} bytes={bytes} fps={:.1} kbps={:.0}",
        frames as f64 / window,
        (bytes as f64 * 8.0 / 1000.0) / window
    );
    if decode {
        println!("decoded_frames={decoded_frames} decoded_bytes={decoded_bytes}");
    }
    Ok(())
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}
