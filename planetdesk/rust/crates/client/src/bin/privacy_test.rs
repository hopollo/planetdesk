//! Verifies the host privacy screen: the physical monitor is covered, yet the
//! stream keeps delivering the real desktop (the shield window is created with
//! WDA_EXCLUDEFROMCAPTURE, so capture APIs see through it).
//!
//! Usage: pd-privacy-test <addr> [seconds] [block]
//!
//! With `block` it also verifies that the PC's local mouse is blocked while
//! remote pointer injection still works, and that both are released on disable.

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
    let block = args.any(|a| a == "block");

    if let Some(token) = saved_auth_token() {
        planetdesk_client::set_auth_token(&token);
        println!("using saved account token for host authentication");
    }

    let client = Client::start(addr);
    let shared = client.shared();
    std::thread::sleep(Duration::from_millis(1500));
    let original_cursor = if block {
        let cursor = wait_cursor(&shared, Duration::from_secs(3));
        println!("original cursor: {:?}", cursor);
        cursor
    } else {
        None
    };

    let before = sample(&shared);
    println!(
        "before: seq={} size={}x{} luminance={:.1}",
        before.seq, before.width, before.height, before.luma
    );

    println!("enabling privacy screen");
    if block {
        client.set_privacy_screen_with_input(true, true);
    } else {
        client.set_privacy_screen(true);
    }

    let mut remote_input_ok = true;
    let mut local_input_blocked = true;
    if block {
        std::thread::sleep(Duration::from_millis(300));
        println!("moving pointer through host while local input is blocked");
        client.pointer(0.3, 0.3, 0);
        remote_input_ok =
            wait_cursor_near(&shared, 0.3, 0.3, 0.12, Duration::from_secs(4)).is_some();
        if let Some(cur) = current_cursor(&shared) {
            println!("remote pointer landed at ({:.3}, {:.3})", cur.0, cur.1);
        }

        println!("trying local pointer injection while input is blocked");
        local_move_pointer(0.8, 0.8);
        std::thread::sleep(Duration::from_millis(2200));
        let cur = current_cursor(&shared);
        local_input_blocked = cur
            .map(|(x, y)| (x - 0.3).abs() < 0.15 && (y - 0.3).abs() < 0.15)
            .unwrap_or(false);
        println!("local pointer result: {:?}", cur);
    }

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
    if block {
        std::thread::sleep(Duration::from_millis(400));
    }
    let after = sample_for(&shared, Duration::from_secs(2));
    println!(
        "after: seq={} (+{}) luminance={:.1}",
        after.seq,
        after.seq.saturating_sub(during.seq),
        after.luma
    );

    let mut local_input_released = true;
    if block {
        println!("trying local pointer injection after disable");
        local_move_pointer(0.8, 0.8);
        std::thread::sleep(Duration::from_millis(2200));
        local_input_released = current_cursor(&shared)
            .map(|(x, y)| (x - 0.3).abs() > 0.15 || (y - 0.3).abs() > 0.15)
            .unwrap_or(false);
        if let Some((x, y)) = original_cursor {
            client.pointer(x, y, 0);
        }
        println!("local input released: {local_input_released}");
    }

    let streaming = during.seq > before.seq && after.seq > during.seq;
    let visible = during.luma > 2.0;
    println!(
        "verdict: streaming={} desktop_visible_while_shielded={} remote_input_during_block={} local_input_blocked={} local_input_released={} -> {}",
        streaming,
        visible,
        remote_input_ok,
        local_input_blocked,
        local_input_released,
        if streaming
            && visible
            && remote_input_ok
            && local_input_blocked
            && local_input_released
        {
            "OK"
        } else {
            "FAIL"
        }
    );
    if !(streaming && visible && remote_input_ok && local_input_blocked && local_input_released) {
        std::process::exit(1);
    }
    Ok(())
}

fn current_cursor(shared: &planetdesk_client::SharedHandle) -> Option<(f32, f32)> {
    let guard = shared.lock().unwrap();
    guard
        .stats
        .has_cursor
        .then_some((guard.stats.cursor_x, guard.stats.cursor_y))
}

fn wait_cursor(shared: &planetdesk_client::SharedHandle, dur: Duration) -> Option<(f32, f32)> {
    let deadline = Instant::now() + dur;
    loop {
        if let Some(cursor) = current_cursor(shared) {
            return Some(cursor);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_cursor_near(
    shared: &planetdesk_client::SharedHandle,
    x: f32,
    y: f32,
    tolerance: f32,
    dur: Duration,
) -> Option<(f32, f32)> {
    let deadline = Instant::now() + dur;
    loop {
        if let Some(cursor) = current_cursor(shared) {
            if (cursor.0 - x).abs() <= tolerance && (cursor.1 - y).abs() <= tolerance {
                return Some(cursor);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
fn local_move_pointer(x: f32, y: f32) {
    const MOUSEEVENTF_MOVE: u32 = 0x0001;
    const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
    #[allow(non_snake_case)]
    extern "system" {
        fn mouse_event(flags: u32, dx: i32, dy: i32, data: u32, extra: usize);
    }
    unsafe {
        mouse_event(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            (x.clamp(0.0, 1.0) * 65535.0) as i32,
            (y.clamp(0.0, 1.0) * 65535.0) as i32,
            0,
            0,
        );
    }
}

#[cfg(not(windows))]
fn local_move_pointer(_x: f32, _y: f32) {}

fn saved_auth_token() -> Option<String> {
    if let Ok(token) = std::env::var("PD_AUTH_TOKEN") {
        let token = token.trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    let path = std::path::PathBuf::from(std::env::var_os("APPDATA")?)
        .join("PlanetDesk")
        .join("account.json");
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("id_token")?.as_str().map(str::to_string)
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
