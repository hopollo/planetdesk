//! PlanetDesk host agent.
//!
//! Usage:
//!   planetdesk                      open the controller
//!   planetdesk --minimized          start the controller in the tray
//!   planetdesk --minimized --updated  same, plus an "updated" tray message
//!   planetdesk --console            serve on :47820 without a controller
//!   planetdesk --service-session    host body launched by the service
//!   planetdesk --probe [secs]       capture+encode locally and print stats
//!   planetdesk --capture-bench [secs] [fps]  capture-only frame rate
//!   planetdesk --encode-bench W H [secs]     encoder-only frame rate
//!   planetdesk --displays           list capture displays

// Release builds are GUI apps: a double-click opens the controller, not a console.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use planetdesk_core::{Role, SessionConfig};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::info;

mod account;
mod assist;
mod audio;
mod capture;
#[cfg(windows)]
mod capture_dxgi;
#[cfg(windows)]
mod capture_window;
mod clipboard;
mod cloud;
mod control;
mod cursor_blend;
mod desktop;
mod draw;
mod encode;
mod files;
mod gamepad;
mod github_update;
mod i18n;
mod inject;
mod link_window;
mod mf;
mod mic;
mod multi;
mod net;
mod privacy;
#[cfg(windows)]
mod readback;
mod rendezvous;
mod schedule;
mod server;
mod service;
mod settings;
mod state;
mod system;
mod terminal;
mod update;
mod virtual_display;
mod webrtc_signaling;
mod webtransport;
#[cfg(windows)]
mod window_helper;
#[cfg(all(test, windows))]
mod window_live;
mod wol;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Service management and the SCM entry point never touch the capture or
    // logging paths below; hand them off before any of that starts.
    if args.iter().any(|a| a == "--install-service") {
        return service::install();
    }
    if args.iter().any(|a| a == "--uninstall-service") {
        return service::uninstall();
    }
    if args.iter().any(|a| a == "--service") {
        return service::run();
    }

    // The capture helper of a host running as SYSTEM.
    #[cfg(windows)]
    if args.iter().any(|a| a == window_helper::FLAG) {
        window_helper::run(&args);
        return Ok(());
    }

    // The service launches this copy with the logged-on user's token: no window,
    // logs to a file.
    let service_session = args.iter().any(|a| a == "--service-session");
    // A plain launch is the controller. Benchmarks, probes and --console stay
    // headless, so only an empty command line (or the flags of the Run key and
    // the installer) opens a window.
    if let Some((minimized, updated)) = controller_flags(&args) {
        // An update started by the service runs its installer as SYSTEM, which
        // then starts this. Hand over to the signed-in user: the controller
        // needs their profile, and must never be a SYSTEM window.
        #[cfg(windows)]
        if desktop::is_system() {
            init_logging(true);
            let exe = std::env::current_exe()?;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(e) = desktop::launch_as_console_user(&exe.display().to_string(), &args) {
                // Nobody signed in: the Run key starts the tray at logon.
                tracing::warn!(error = %e, "controller not started");
            }
            return Ok(());
        }
        return planetdesk_desktop::run_with(minimized, updated)
            .map_err(|e| anyhow::anyhow!("controller failed: {e}"));
    }

    init_logging(service_session);
    import_profile_credentials();

    if service_session {
        // One host per user session: a second copy (Run key plus a manual
        // launch, or the service plus a manual launch) would fight over the
        // port and show two tray icons.
        #[cfg(windows)]
        if !single_instance() {
            info!("PlanetDesk is already running");
            return Ok(());
        }
    }

    // Keep the PC awake while the setting is on. The worker polls the saved
    // switch so a change in the window takes effect without a restart.
    system::start_prevent_sleep();

    // Installed hosts follow the public GitHub releases.
    if service_session {
        github_update::start();
    }

    if args.iter().any(|a| a == "--allow-power") {
        system::set_allow_power(true);
    }

    if args.iter().any(|a| a == "--displays") {
        for d in capture::list_displays() {
            println!(
                "#{}{} {} {}x{}",
                d.index,
                if d.primary { " (primary)" } else { "" },
                d.name,
                d.width,
                d.height
            );
        }
        return Ok(());
    }

    // `--window-probe [id] [secs] [--out file]`: the report goes to a file too,
    // because a release build has no console.
    #[cfg(windows)]
    if args.iter().any(|a| a == "--window-probe") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u32>().ok());
        let (id, secs) = (nums.next(), nums.next().unwrap_or(3));
        let base = args
            .iter()
            .position(|a| a == "--out")
            .and_then(|at| args.get(at + 1));
        let png = base.map(|b| format!("{b}.png"));
        let report = capture_window::probe(id, secs as u64, png.as_deref())
            .unwrap_or_else(|e| format!("failed: {e:#}\n"));
        print!("{report}");
        if let Some(base) = base {
            std::fs::write(format!("{base}.txt"), &report)?;
        }
        return Ok(());
    }

    if args.iter().any(|a| a == "--encode-bench") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u32>().ok());
        let width = nums.next().unwrap_or(1920);
        let height = nums.next().unwrap_or(1080);
        let secs = nums.next().unwrap_or(5) as u64;
        return encode_bench(width, height, secs);
    }

    if args.iter().any(|a| a == "--capture-bench") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u64>().ok());
        let secs = nums.next().unwrap_or(5);
        let fps = nums.next().unwrap_or(0) as u32;
        return capture_bench(secs, fps);
    }

    if args.iter().any(|a| a == "--gpu-bench") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u32>().ok());
        let width = nums.next().unwrap_or(1920);
        let height = nums.next().unwrap_or(1080);
        let secs = nums.next().unwrap_or(5) as u64;
        return gpu_bench(width, height, secs);
    }

    if args.iter().any(|a| a == "--gpu-pipe") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u32>().ok());
        let width = nums.next().unwrap_or(1920);
        let height = nums.next().unwrap_or(1080);
        let secs = nums.next().unwrap_or(5) as u64;
        return gpu_pipe(width, height, secs);
    }

    if args.iter().any(|a| a == "--probe-gpu") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u64>().ok());
        let secs = nums.next().unwrap_or(5);
        let fps = nums.next().unwrap_or(144) as u32;
        return probe_gpu(secs, fps);
    }

    if args.iter().any(|a| a == "--probe") {
        let mut nums = args.iter().filter_map(|a| a.parse::<u64>().ok());
        let secs = nums.next().unwrap_or(3);
        let fps = nums.next().unwrap_or(60) as u32;
        return probe(secs, fps);
    }

    if args.iter().any(|a| a == "--audio-probe") {
        let secs = args.iter().find_map(|a| a.parse::<u64>().ok()).unwrap_or(3);
        // `--muted`: same probe with the speakers muted the way privacy does.
        if args.iter().any(|a| a == "--muted") {
            privacy::speakers::set_privacy(true);
            let result = audio_probe(secs);
            privacy::speakers::set_privacy(false);
            return result;
        }
        return audio_probe(secs);
    }

    let cfg = SessionConfig {
        role: Role::Controlled,
        ..SessionConfig::default()
    };
    info!(
        displays = capture::list_displays().len(),
        encoders = ?encode::available_encoders(),
        "planetdesk host starting"
    );

    // Answer LAN probes so controllers can list this machine without being told
    // its IP. The thread lives as long as the process.
    let primary = capture::list_displays()
        .into_iter()
        .find(|d| d.primary)
        .or_else(|| capture::list_displays().into_iter().next());
    let screen = primary
        .map(|d| (d.width, d.height))
        .unwrap_or((cfg.width, cfg.height));
    let host_name = hostname();
    let disco_name = hostname;
    let disco_port = server::DEFAULT_PORT;
    // Create or reuse the assistance identity before discovery advertises it,
    // and paint it into the window snapshot the settings card reads.
    let assist_id = assist::init();
    assist::sync_state();
    // The controller reads and writes this host through the local pipe.
    control::start();
    std::thread::Builder::new()
        .name("pd-discovery".into())
        .spawn(move || {
            if let Err(e) =
                planetdesk_core::discovery::serve(disco_port, disco_name, screen, assist_id, || {
                    false
                })
            {
                tracing::warn!(error = %e, "LAN discovery unavailable");
            }
        })?;
    info!(name = %host_name, port = server::DEFAULT_PORT, "advertising on the LAN");

    let address = planetdesk_core::discovery::primary_address(server::DEFAULT_PORT);
    info!(address = %address, "host reachable at");
    state::identify(host_name.clone(), address.clone());

    // The web client pins the certificate by hash, so generate or reuse the
    // identity before publishing the device and starting either listener.
    let webtransport_tls = match webtransport::load_or_create() {
        Ok(tls) => {
            info!(
                port = webtransport::DEFAULT_PORT,
                cert_hash = %tls.cert_hash_hex,
                "webtransport endpoint ready"
            );
            Some(tls)
        }
        Err(e) => {
            tracing::warn!(error = %e, "webtransport endpoint disabled");
            None
        }
    };
    let webtransport_cert_hash = webtransport_tls
        .as_ref()
        .map(|tls| tls.cert_hash_hex.clone())
        .unwrap_or_default();

    // The LAN listener presents a self-signed certificate, so the controller
    // can only trust it by pinning the hash. That hash travels to the phone
    // through the signed-in account, never from the host being dialled.
    let quic_identity = planetdesk_core::quic::Identity::load_or_generate(
        &webtransport::data_dir()?.join("lan-identity.bin"),
    )
    .context("quic identity")?;
    let lan_cert_hash = quic_identity.cert_hash.clone();

    // Install the bundled virtual display driver on first run, so "Match my
    // screen" works without any manual setup.
    let _ = std::thread::Builder::new()
        .name("pd-vdd-install".into())
        .spawn(|| {
            if let Err(e) = virtual_display::ensure_installed() {
                tracing::warn!(error = %e, "virtual display driver unavailable");
            }
        });

    // Vendor encoders take seconds to start on some machines; build one now so
    // the first controller does not wait for it.
    #[cfg(windows)]
    server::prewarm_encoder(cfg.fps, cfg.bitrate_kbps, &cfg.codec);

    // The server owns its own thread so the main thread can pump window
    // messages, which Win32 requires to be the thread that created the window.
    let server_cfg = cfg.clone();
    std::thread::Builder::new()
        .name("pd-server".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(error = %e, "runtime init failed");
                    return;
                }
            };
            // Assisted sessions off the LAN meet through the relay while a
            // one-time code is armed. The relay never sees that code.
            // Signed-in controllers reach this PC over the account link that
            // `cloud` holds, so WebRTC signaling needs no poller of its own.
            let rendezvous_cfg = server_cfg.clone();
            rt.spawn(async move {
                rendezvous::run(rendezvous_cfg).await;
            });
            if let Err(e) = rt.block_on(server::run(server_cfg, webtransport_tls, quic_identity)) {
                tracing::error!(error = %e, "server stopped");
            }
        })?;

    // The service is what starts at boot; the controller has its own Run key
    // entry that must not fight over the port.
    state::set_autostart(service_session);

    // Link this PC to the account before the window opens so the first paint
    // already shows the stored sign-in.
    cloud::start(address.clone(), webtransport_cert_hash, lan_cert_hash);

    // The server thread runs until the process is killed.
    loop {
        std::thread::park();
    }
}

/// `(minimized, updated)` when the command line asks for the controller, `None`
/// for the service body, probes and benchmarks.
fn controller_flags(args: &[String]) -> Option<(bool, bool)> {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    args.iter()
        .all(|a| a == "--minimized" || a == "--updated")
        .then(|| (has("--minimized"), has("--updated")))
}

#[cfg(test)]
mod tests {
    use super::controller_flags;

    fn flags(args: &[&str]) -> Option<(bool, bool)> {
        controller_flags(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn an_update_restart_stays_in_the_tray() {
        assert_eq!(flags(&["--minimized", "--updated"]), Some((true, true)));
        assert_eq!(flags(&["--minimized"]), Some((true, false)));
        assert_eq!(flags(&[]), Some((false, false)));
        assert_eq!(flags(&["--service-session"]), None);
        assert_eq!(flags(&["--minimized", "--console"]), None);
    }

    /// Setup must never open the window on a PC that updates silently.
    #[test]
    fn silent_setup_only_starts_the_tray() {
        let iss = include_str!("../../../../tools/installer/planetdesk.iss");
        let postinstall = iss
            .lines()
            .find(|l| l.contains("Flags:") && l.contains("postinstall"))
            .expect("postinstall entry");
        assert!(postinstall.contains("skipifsilent"), "{postinstall}");
        assert!(iss.contains(r#"Parameters: "--minimized --updated""#));
    }
}

/// stdout for scripts, a file for the window build that has no console.
fn init_logging(to_file: bool) {
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    if !to_file {
        tracing_subscriber::fmt().with_env_filter(filter).init();
        return;
    }
    let path = log_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Keep one previous log and start fresh past 5 MB, so an always-on host
    // does not grow its log forever.
    if std::fs::metadata(&path)
        .map(|m| m.len() > 5_000_000)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(_) => {
            tracing_subscriber::fmt().with_env_filter(filter).init();
            return;
        }
    };
    let shared = std::sync::Arc::new(std::sync::Mutex::new(file));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(move || FileWriter {
            file: std::sync::Arc::clone(&shared),
        })
        .init();
}

struct FileWriter {
    file: std::sync::Arc<std::sync::Mutex<std::fs::File>>,
}

impl std::io::Write for FileWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if let Ok(mut file) = self.file.lock() {
            let _ = file.flush();
        }
        Ok(())
    }
}

/// The service host runs as SYSTEM, whose %APPDATA% never holds
/// `host-oauth.env`. Without it every controller is refused ("connection
/// lost" on the other side), so borrow the file from the profile of the user
/// this host serves. Env vars win in `Credentials::load`, so setting them here
/// is enough. Nothing is compiled in.
fn import_profile_credentials() {
    if planetdesk_account::account::Credentials::load().is_ok() {
        return;
    }
    let Some(profile) = desktop::active_profile() else {
        tracing::warn!("no account credentials and no user profile to borrow them from");
        return;
    };
    let path = profile
        .join("AppData")
        .join("Roaming")
        .join("PlanetDesk")
        .join("host-oauth.env");
    let Ok(text) = std::fs::read_to_string(&path) else {
        tracing::warn!(path = %path.display(), "no account credentials: controllers will be refused");
        return;
    };
    for line in text.lines() {
        if let Some((key, value)) = line.trim().split_once('=') {
            let key = key.trim();
            if key.starts_with("PD_") && std::env::var_os(key).is_none() {
                std::env::set_var(key, value.trim());
            }
        }
    }
    info!(path = %path.display(), ok = planetdesk_account::account::Credentials::load().is_ok(), "account credentials borrowed from the user profile");
}

/// `%LOCALAPPDATA%\PlanetDesk\host.log`, or `%ProgramData%\PlanetDesk\host.log`
/// for the SYSTEM service host so the user can read it.
fn log_file() -> std::path::PathBuf {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    if local.to_ascii_lowercase().contains("systemprofile") {
        if let Ok(data) = std::env::var("ProgramData") {
            return std::path::PathBuf::from(data)
                .join("PlanetDesk")
                .join("host.log");
        }
    }
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("APPDATA"))
        .unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(base)
        .join("PlanetDesk")
        .join("host.log")
}

/// False when another host already runs in this user session.
#[cfg(windows)]
fn single_instance() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *const std::ffi::c_void, owner: i32, name: *const u16) -> isize;
        fn GetLastError() -> u32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let name: Vec<u16> = "Local\\PlanetDeskHost\0".encode_utf16().collect();
    // Leaked on purpose: the mutex must live as long as the process.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    handle == 0 || unsafe { GetLastError() } != ERROR_ALREADY_EXISTS
}

/// Name this PC announces: the one typed in the window, else the Windows
/// computer name.
pub(crate) fn hostname() -> String {
    let custom = settings::snapshot().device_name;
    if !custom.trim().is_empty() {
        return custom.trim().to_string();
    }
    computer_name()
}

/// Windows computer name, which is what the user sees in the phone's list.
fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PlanetDesk host".to_string())
}

/// Captures system audio for `secs` seconds and prints level statistics.
///
/// Silence is expected unless something is playing on the host.
fn audio_probe(secs: u64) -> Result<()> {
    let (tx, rx) = sync_channel::<Vec<i16>>(16);
    let stop = Arc::new(AtomicBool::new(false));
    let format = audio::start(tx, stop.clone())?;
    println!(
        "audio format: {} Hz, {} ch, {} bit {}{}",
        format.sample_rate,
        format.channels,
        format.bits,
        if format.float { "float" } else { "int" },
        ""
    );

    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut chunks = 0usize;
    let mut frames = 0usize;
    let mut peak = 0i32;
    let mut sum_sq = 0f64;
    let mut samples = 0usize;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(pcm) => {
                chunks += 1;
                frames += pcm.len() / format.channels.max(1) as usize;
                for s in &pcm {
                    peak = peak.max((*s as i32).abs());
                    sum_sq += (*s as f64) * (*s as f64);
                }
                samples += pcm.len();
            }
            Err(_) => continue,
        }
    }
    stop.store(true, Ordering::Relaxed);
    let rms = if samples > 0 {
        (sum_sq / samples as f64).sqrt()
    } else {
        0.0
    };
    println!(
        "captured {chunks} chunks, {frames} frames, {samples} samples, peak={peak}, rms={rms:.1}"
    );
    if chunks == 0 {
        println!("no audio data (loopback is silent until something plays)");
    }
    Ok(())
}

/// Captures the primary display for `secs` seconds, encodes it, prints stats.
fn probe(secs: u64, capture_fps: u32) -> Result<()> {
    let (tx, rx) = sync_channel(2);
    let stop = Arc::new(AtomicBool::new(false));
    capture::start_primary(capture_fps, tx, stop.clone())?;

    let first = rx.recv_timeout(Duration::from_secs(5))?;
    let (w, h) = (first.width, first.height);
    println!("capture surface: {w}x{h}");
    let mut enc = encode::VideoEncoder::new(w, h, 40_000_000, capture_fps.max(1))?;
    println!("encoder: {}", enc.describe());

    let start = Instant::now();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut keyframes = 0u64;
    let mut frame = Some(first);

    while start.elapsed() < Duration::from_secs(secs) {
        let f = match frame.take() {
            Some(f) => f,
            None => match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(f) => f,
                Err(_) => continue,
            },
        };
        for out in enc.encode_bgra(&f.bgra)? {
            frames += 1;
            bytes += out.data.len() as u64;
            if out.keyframe {
                keyframes += 1;
            }
        }
    }
    stop.store(true, Ordering::Relaxed);

    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "frames={frames} keyframes={keyframes} bytes={bytes} avg_kbps={:.0} fps={:.1} avg_frame={:.0}B",
        (bytes as f64 * 8.0 / 1000.0) / elapsed,
        frames as f64 / elapsed,
        bytes as f64 / frames.max(1) as f64
    );
    Ok(())
}

/// Captures the primary display for `secs` seconds and counts frames, with no
/// encoder in the way. Isolates the capture ceiling from the encode cost.
fn capture_bench(secs: u64, requested_fps: u32) -> Result<()> {
    let (tx, rx) = sync_channel(2);
    let stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    capture::start_primary(requested_fps, tx, stop.clone())?;

    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut gaps: Vec<f64> = Vec::new();
    let mut last = Instant::now();
    let mut first_size = None;
    while started.elapsed() < Duration::from_secs(secs) {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(f) => {
                if first_size.is_none() {
                    first_size = Some((f.width, f.height));
                }
                let now = Instant::now();
                if frames > 0 {
                    gaps.push(now.duration_since(last).as_secs_f64() * 1000.0);
                }
                last = now;
                frames += 1;
                bytes += f.bgra.len() as u64;
            }
            Err(_) => continue,
        }
    }
    stop.store(true, Ordering::Relaxed);

    let elapsed = started.elapsed().as_secs_f64();
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = gaps.get(gaps.len() / 2).copied().unwrap_or(0.0);
    let p95 = gaps
        .get((gaps.len() as f64 * 0.95) as usize)
        .copied()
        .unwrap_or(0.0);
    println!(
        "capture {:?} requested_fps={requested_fps} frames={frames} fps={:.1} avg_frame={:.0}B median_gap={median:.2}ms p95_gap={p95:.2}ms",
        first_size,
        frames as f64 / elapsed,
        bytes as f64 / frames.max(1) as f64
    );
    Ok(())
}

/// Encodes synthetic frames as fast as the encoder allows, with no capture and
/// no network in the way. This is the ceiling the host can reach on this GPU.
fn encode_bench(width: u32, height: u32, secs: u64) -> Result<()> {
    let mut enc = encode::VideoEncoder::new(width, height, 40_000_000, 144)?;
    println!("encoder: {}", enc.describe());

    let mut frame = vec![0u8; (width * height * 4) as usize];
    let started = Instant::now();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut keyframes = 0u64;
    let mut worst_ms = 0.0f64;
    let mut encode_ms = 0.0f64;

    while started.elapsed() < Duration::from_secs(secs) {
        // Cheap animation so the encoder cannot cheat on identical frames.
        let tick = frames as u32;
        for (i, px) in frame.chunks_exact_mut(4).enumerate().step_by(37) {
            let v = ((i as u32).wrapping_mul(31).wrapping_add(tick * 7) & 0xff) as u8;
            px[0] = v;
            px[1] = 0x40;
            px[2] = 0xff - v;
            px[3] = 0xff;
        }
        let t0 = Instant::now();
        let out = enc.encode_bgra(&frame)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        encode_ms += ms;
        worst_ms = worst_ms.max(ms);
        frames += 1;
        for f in out {
            bytes += f.data.len() as u64;
            if f.keyframe {
                keyframes += 1;
            }
        }
    }

    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "{width}x{height}: frames={frames} fps={:.1} avg_encode={:.2}ms worst={worst_ms:.2}ms keyframes={keyframes} avg_kbps={:.0}",
        frames as f64 / elapsed,
        encode_ms / frames.max(1) as f64,
        (bytes as f64 * 8.0 / 1000.0) / elapsed
    );
    Ok(())
}

/// Encodes a GPU texture that never touches the CPU, which is the path a
/// zero-copy capture uses. This is the real ceiling for 144 fps and above.
#[cfg(windows)]
fn noise_texture(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    width: u32,
    height: u32,
) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    // Noise, so the encoder cannot shortcut identical frames.
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let mut seed = 0x9e37_79b9u32;
    for px in pixels.chunks_exact_mut(4) {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let v = (seed >> 24) as u8;
        px[0] = v;
        px[1] = v.wrapping_mul(5);
        px[2] = v.wrapping_add(31);
        px[3] = 255;
    }

    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr() as *const _,
        SysMemPitch: width * 4,
        SysMemSlicePitch: 0,
    };
    let mut texture: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut texture)) }?;
    texture.ok_or_else(|| anyhow::anyhow!("no texture"))
}

#[cfg(windows)]
fn gpu_bench(width: u32, height: u32, secs: u64) -> Result<()> {
    let mut enc = encode::VideoEncoder::new(width, height, 40_000_000, 144)?;
    println!("encoder: {}", enc.describe());
    let device = enc
        .device()
        .ok_or_else(|| anyhow::anyhow!("encoder has no D3D11 device"))?;
    let texture = noise_texture(&device, width, height)?;

    let started = Instant::now();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut worst_ms = 0.0f64;
    let mut encode_ms = 0.0f64;
    while started.elapsed() < Duration::from_secs(secs) {
        let t0 = Instant::now();
        let out = enc.encode_texture(&texture)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        encode_ms += ms;
        worst_ms = worst_ms.max(ms);
        frames += 1;
        for f in out {
            bytes += f.data.len() as u64;
        }
    }

    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "{width}x{height} zero-copy texture: frames={frames} fps={:.1} avg_encode={:.2}ms worst={worst_ms:.2}ms avg_kbps={:.0}",
        frames as f64 / elapsed,
        encode_ms / frames.max(1) as f64,
        (bytes as f64 * 8.0 / 1000.0) / elapsed
    );
    Ok(())
}

/// Same as `gpu_bench` but submitted as a pipeline: input is never blocked on
/// output, which is how a real capture loop feeds a hardware encoder.
#[cfg(windows)]
fn gpu_pipe(width: u32, height: u32, secs: u64) -> Result<()> {
    let mut enc = encode::VideoEncoder::new(width, height, 40_000_000, 144)?;
    println!("encoder: {}", enc.describe());
    let device = enc
        .device()
        .ok_or_else(|| anyhow::anyhow!("encoder has no D3D11 device"))?;
    let texture = noise_texture(&device, width, height)?;

    let started = Instant::now();
    let mut submitted = 0u64;
    let mut rejected = 0u64;
    let mut bytes = 0u64;
    let mut encoded = 0u64;
    while started.elapsed() < Duration::from_secs(secs) {
        if enc.try_submit_texture(&texture)? {
            submitted += 1;
        } else {
            rejected += 1;
            std::thread::yield_now();
        }
        for f in enc.drain()? {
            encoded += 1;
            bytes += f.data.len() as u64;
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "{width}x{height} pipelined texture: submitted={submitted} encoded={encoded} rejected={rejected} \
         submit_fps={:.1} encode_fps={:.1} avg_kbps={:.0}",
        submitted as f64 / elapsed,
        encoded as f64 / elapsed,
        (bytes as f64 * 8.0 / 1000.0) / elapsed
    );
    Ok(())
}

#[cfg(not(windows))]
fn gpu_bench(_width: u32, _height: u32, _secs: u64) -> Result<()> {
    anyhow::bail!("--gpu-bench needs Windows")
}

/// The product path: DXGI duplication straight into the hardware encoder.
///
/// Nothing crosses the CPU, so this is the frame rate a session can sustain.
#[cfg(windows)]
fn probe_gpu(secs: u64, fps: u32) -> Result<()> {
    let (device, _context) = capture_dxgi::create_device()?;
    let mut dupl = capture_dxgi::Duplicator::new(&device, 0)?;
    let (width, height) = dupl.size();
    println!("duplication surface: {width}x{height}");

    let mut enc = encode::VideoEncoder::new_shared(&device, width, height, 40_000_000, fps)?;
    println!("encoder: {}", enc.describe());

    let started = Instant::now();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut encoded = 0u64;
    let mut keyframes = 0u64;
    let mut encode_ms = 0.0f64;
    let mut worst_ms = 0.0f64;
    while started.elapsed() < Duration::from_secs(secs) {
        let Some(frame) = dupl.acquire(8)? else {
            continue;
        };
        frames += 1;
        let t0 = Instant::now();
        let out = enc.encode_texture(&frame.texture)?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        encode_ms += ms;
        worst_ms = worst_ms.max(ms);
        for f in out {
            encoded += 1;
            bytes += f.data.len() as u64;
            if f.keyframe {
                keyframes += 1;
            }
        }
    }
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "{width}x{height} capture+encode zero-copy: captured={frames} encoded={encoded} keyframes={keyframes} \
         fps={:.1} avg_encode={:.2}ms worst={worst_ms:.2}ms avg_kbps={:.0}",
        encoded as f64 / elapsed,
        encode_ms / frames.max(1) as f64,
        (bytes as f64 * 8.0 / 1000.0) / elapsed
    );
    Ok(())
}

#[cfg(not(windows))]
fn probe_gpu(_secs: u64, _fps: u32) -> Result<()> {
    anyhow::bail!("--probe-gpu needs Windows")
}
