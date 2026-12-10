//! Verifies the host privacy screen: the physical monitor is covered, yet the
//! stream keeps delivering the real desktop (the shield window is created with
//! WDA_EXCLUDEFROMCAPTURE, so capture APIs see through it).
//!
//! Usage: pd-privacy-test <addr> [seconds]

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
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(3);

    let client = Client::start(addr);
    let shared = client.shared();
    std::thread::sleep(Duration::from_millis(1500));

    let before = sample(&shared);
    println!(
        "before: seq={} size={}x{} luminance={:.1}",
        before.seq, before.width, before.height, before.luma
    );

    println!("enabling privacy screen");
    client.set_privacy_screen(true);
    let during = sample_for(&shared, Duration::from_secs(secs));
    println!(
        "during: seq={} (+{}) size={}x{} luminance={:.1}",
        during.seq,
        during.seq.saturating_sub(before.seq),
        during.width,
        during.height,
        during.luma
    );

    if let Some(err) = shared.lock().unwrap().error.clone() {
        println!("host reported: {err}");
    }

    println!("disabling privacy screen");
    client.set_privacy_screen(false);
    let after = sample_for(&shared, Duration::from_secs(2));
    println!(
        "after: seq={} (+{}) luminance={:.1}",
        after.seq,
        after.seq.saturating_sub(during.seq),
        after.luma
    );

    let streaming = during.seq > before.seq && after.seq > during.seq;
    let visible = during.luma > 2.0;
    println!(
        "verdict: streaming={} desktop_visible_while_shielded={} -> {}",
        streaming,
        visible,
        if streaming && visible { "OK" } else { "FAIL" }
    );
    if !(streaming && visible) {
        std::process::exit(1);
    }
    Ok(())
}

struct Sample {
    seq: u64,
    width: u32,
    height: u32,
    luma: f32,
}

fn sample(shared: &planetdesk_client::SharedHandle) -> Sample {
    let guard = shared.lock().unwrap();
    let luma = guard
        .frame
        .as_ref()
        .map(|frame| luminance(frame.as_ref()))
        .unwrap_or(-1.0);
    let seq = guard.frame.as_ref().map(|f| f.seq).unwrap_or(0);
    Sample {
        seq,
        width: guard.stats.width,
        height: guard.stats.height,
        luma,
    }
}

/// Waits until a fresh frame arrives, then reports it.
fn sample_for(shared: &planetdesk_client::SharedHandle, dur: Duration) -> Sample {
    let start = sample(shared);
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
        let now = sample(shared);
        if now.seq > start.seq {
            return now;
        }
    }
    start
}

/// Mean luminance of the newest RGBA frame, in 0..255.
fn luminance(frame: &planetdesk_client::Frame) -> f32 {
    let mut sum = 0u64;
    let mut count = 0u64;
    for px in frame.rgba.as_chunks::<4>().0.iter().step_by(37) {
        sum += (px[0] as u64 * 299 + px[1] as u64 * 587 + px[2] as u64 * 114) / 1000;
        count += 1;
    }
    if count == 0 {
        return -1.0;
    }
    sum as f32 / count as f32
}
