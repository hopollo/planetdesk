//! Grabs one decoded frame from a chosen host display and writes it as BMP,
//! plus a 4x zoom crop around a point. Used to check the cursor blend pass.
//!
//! Usage: pd-frame-grab <addr> <display> <out.bmp> [crop_x crop_y]
//! (crop coordinates are in host display pixels).

use planetdesk_client::Client;
use std::time::{Duration, Instant};

fn write_bmp(path: &str, w: usize, h: usize, rgba: &[u8]) -> std::io::Result<()> {
    let row = (w * 3 + 3) & !3;
    let size = 54 + row * h;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for y in (0..h).rev() {
        let start = out.len();
        for x in 0..w {
            let i = (y * w + x) * 4;
            out.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i]]);
        }
        out.resize(start + row, 0);
    }
    std::fs::write(path, out)
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr = args
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:47820".into());
    let display: u32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let out = args.get(2).cloned().unwrap_or_else(|| "grab.bmp".into());
    let crop: Option<(usize, usize)> = match (args.get(3), args.get(4)) {
        (Some(x), Some(y)) => Some((x.parse()?, y.parse()?)),
        _ => None,
    };

    // The installed host verifies the controller against the PC's account.
    // CI and local checks reuse the host's own saved session instead of
    // signing in again.
    if let Ok(token) = std::env::var("PLANETDESK_AUTH_TOKEN") {
        planetdesk_client::set_auth_token(&token);
    }
    let client = Client::start(addr);
    let shared = client.shared();
    std::thread::sleep(Duration::from_millis(1500));
    client.select_display(display);
    // Let the switch settle, then wait for a frame from the new display.
    std::thread::sleep(Duration::from_millis(2500));
    let deadline = Instant::now() + Duration::from_secs(8);
    let frame = loop {
        if let Some(f) = shared.lock().unwrap().frame.clone() {
            break Some(f);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let Some(f) = frame else {
        println!("no frame");
        return Ok(());
    };
    let (w, h) = (f.width as usize, f.height as usize);
    write_bmp(&out, w, h, &f.rgba)?;
    println!("frame {}x{} -> {out}", w, h);

    if let Some((cx, cy)) = crop {
        let (hw, hh) = {
            let s = shared.lock().unwrap();
            (
                s.stats.width.max(1) as usize,
                s.stats.height.max(1) as usize,
            )
        };
        // Map host pixels to the (downscaled) frame.
        let (fx, fy) = (cx * w / hw, cy * h / hh);
        let half = 24usize;
        let zoom = 4usize;
        let side = half * 2 * zoom;
        let mut crop = vec![0u8; side * side * 4];
        for y in 0..side {
            for x in 0..side {
                let sx = (fx + x / zoom).saturating_sub(half).min(w - 1);
                let sy = (fy + y / zoom).saturating_sub(half).min(h - 1);
                let si = (sy * w + sx) * 4;
                let di = (y * side + x) * 4;
                crop[di..di + 4].copy_from_slice(&f.rgba[si..si + 4]);
            }
        }
        let crop_path = out.replace(".bmp", "-crop.bmp");
        write_bmp(&crop_path, side, side, &crop)?;
        println!("crop around ({cx},{cy}) -> {crop_path}");
    }
    Ok(())
}
