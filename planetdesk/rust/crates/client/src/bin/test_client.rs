//! Headless controller: connects, decodes, and saves frames as PPM checkpoints.
//!
//! Usage: pd-client-test <addr> [seconds] [out.ppm]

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
    let out = args.next().unwrap_or_else(|| "frame.ppm".into());

    if let Ok(token) = std::env::var("PLANETDESK_AUTH_TOKEN") {
        planetdesk_client::set_auth_token(&token);
    }
    let client = Client::start(addr.clone());
    let shared = client.shared();
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut saved = false;

    let probe = std::env::var("PD_TEST_POINTER").is_ok();
    let mut tick = 0u32;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        tick += 1;
        if probe && saved {
            // Sweep the remote cursor so injection can be checked end to end.
            let x = 0.25 + 0.5 * ((tick % 10) as f32 / 10.0);
            let sent = client.pointer(x, 0.5, 0);
            println!("pointer x={x:.2} sent={sent}");
        }
        let guard = shared.lock().unwrap();
        let stats = guard.stats.clone();
        let has_frame = guard.frame.is_some();
        if let Some(err) = &guard.error {
            eprintln!("error: {err}");
        }
        drop(guard);
        println!(
            "connected={} frame={} fps={:.1} kbps={} rtt={:.2}ms drop={} size={}x{}",
            stats.frames > 0,
            has_frame,
            stats.fps,
            stats.kbps,
            stats.rtt_ms(),
            stats.dropped,
            stats.width,
            stats.height
        );
        if !saved && has_frame {
            let guard = shared.lock().unwrap();
            if let Some(f) = guard.frame.as_ref() {
                write_ppm(&out, f.width, f.height, &f.rgba)?;
                println!("saved {out} ({}x{})", f.width, f.height);
                saved = true;
            }
        }
    }
    Ok(())
}

fn write_ppm(path: &str, w: u32, h: u32, rgba: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::create(path)?;
    write!(f, "P6\n{w} {h}\n255\n")?;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    f.write_all(&rgb)?;
    Ok(())
}
