//! Verifies live capture reconfiguration: connects, changes fps/bitrate, and
//! reports the stats the host sends back.
//!
//! Usage: pd-quality-test <addr> [fps] [kbps] [seconds]

use planetdesk_client::Client;
use planetdesk_protocol::{v1, Envelope};
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:47820".into());
    let fps: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(60);
    let kbps: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(4000);
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(6);

    let client = Client::start(addr);
    let shared = client.shared();

    // Let the session negotiate capture before reconfiguring it.
    std::thread::sleep(Duration::from_millis(1500));

    let update = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::CaptureUpdate(v1::CaptureUpdate {
            fps,
            bitrate_kbps: kbps,
            codec: String::new(),
            request_keyframe: true,
        })),
    };
    println!(
        "requesting fps={fps} kbps={kbps} -> sent={}",
        client.send(update)
    );

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut reported = false;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(300));
        let guard = shared.lock().unwrap();
        let stats = guard.stats.clone();
        let err = guard.error.clone();
        drop(guard);
        if let Some(e) = err {
            println!("host error: {e}");
            break;
        }
        if stats.width > 0 && !reported {
            println!(
                "state: {}x{} codec={} frames={} fps={:.1} kbps={} rtt={:.2}ms",
                stats.width,
                stats.height,
                stats.codec,
                stats.frames,
                stats.fps,
                stats.kbps,
                stats.rtt_ms()
            );
            reported = stats.frames > 0;
        }
    }
    Ok(())
}
