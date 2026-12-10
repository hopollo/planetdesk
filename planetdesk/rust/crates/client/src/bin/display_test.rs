//! Verifies monitor switching: connects, lists host displays, selects each one
//! in turn and reports the frame size the host actually streams.
//!
//! Usage: pd-display-test <addr> [seconds-per-display]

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
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(4);

    let client = Client::start(addr);
    let shared = client.shared();

    std::thread::sleep(Duration::from_millis(1500));

    let displays = {
        let guard = shared.lock().unwrap();
        guard.stats.displays.clone()
    };
    if displays.is_empty() {
        println!("no displays reported by host");
        return Ok(());
    }
    for d in &displays {
        println!(
            "display {}: {} {}x{}{}",
            d.index,
            d.name,
            d.width,
            d.height,
            if d.primary { " (primary)" } else { "" }
        );
    }

    // Switch away from whatever is streaming so the change is observable.
    let target = displays
        .iter()
        .find(|d| d.index != 0)
        .or_else(|| displays.last())
        .map(|d| d.index)
        .unwrap_or(0);
    let expect = displays.iter().find(|d| d.index == target).cloned();

    let before = {
        let guard = shared.lock().unwrap();
        (guard.stats.width, guard.stats.height, guard.stats.frames)
    };
    // Wait for one decoded frame so the pixel comparison has a baseline.
    let baseline_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < baseline_deadline && frame_checksum(&shared).is_none() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let before_sum = frame_checksum(&shared);

    println!("selecting display {target}");
    client.select_display(target);

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut seen = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let guard = shared.lock().unwrap();
        let stats = guard.stats.clone();
        drop(guard);
        if stats.frames > before.2 && stats.width > 0 {
            seen = Some((stats.width, stats.height, stats.frames));
            break;
        }
    }

    match (seen, expect) {
        (Some((w, h, frames)), Some(d)) => {
            let ok = w == d.width && h == d.height;
            let after_sum = frame_checksum(&shared);
            println!(
                "after switch: {w}x{h} frames={frames} (before {}x{} frames={}) expected {w0}x{h0} from display {i} -> {verdict}",
                before.0,
                before.1,
                before.2,
                w0 = d.width,
                h0 = d.height,
                i = d.index,
                verdict = if ok { "OK" } else { "MISMATCH" }
            );
            println!(
                "pixels: before={before_sum:?} after={after_sum:?} -> {}",
                if before_sum.is_some() && before_sum != after_sum {
                    "different content (different monitor)"
                } else {
                    "same content (both screens look identical or no baseline)"
                }
            );
            if !ok {
                std::process::exit(1);
            }
        }
        (None, _) => {
            println!("no frames arrived after switching display");
            std::process::exit(1);
        }
        (Some(_), None) => println!("switched but no display metadata"),
    }
    Ok(())
}

/// Cheap FNV-1a over a sample of the newest frame, to tell monitors apart.
fn frame_checksum(shared: &planetdesk_client::SharedHandle) -> Option<u64> {
    let guard = shared.lock().unwrap();
    let frame = guard.frame.as_ref()?;
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for (i, b) in frame.rgba.iter().enumerate().step_by(97) {
        hash ^= (*b as u64).wrapping_add(i as u64);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    Some(hash)
}
