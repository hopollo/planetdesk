//! Receives host system audio and reports chunk/level statistics.
//!
//! Usage: pd-audio-rx <addr> [seconds]

use planetdesk_client::Client;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:47820".into());
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(8);

    let client = Client::start(addr);
    let shared = client.shared();

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut last_chunks = 0u64;
    let mut peak_rms = 0f32;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let guard = shared.lock().unwrap();
        let chunks = guard.audio_chunks;
        let rate = guard.audio_rate;
        let channels = guard.audio_channels;
        let rms = guard.audio_rms;
        drop(guard);
        if rms > peak_rms {
            peak_rms = rms;
        }
        if chunks != last_chunks {
            last_chunks = chunks;
            println!("audio chunk #{chunks} {rate} Hz {channels} ch rms={rms:.0}");
        }
    }

    if last_chunks == 0 {
        println!("no audio frames received");
        std::process::exit(1);
    }
    println!("received {last_chunks} chunks, peak rms={peak_rms:.0}");
    if peak_rms < 1.0 {
        println!("warning: stream is silent (nothing was playing on the host)");
    }
    Ok(())
}
