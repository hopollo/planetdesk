//! PlanetDesk desktop controller.
//!
//! The same executable also runs the capture service, so this crate is a
//! library with a small binary wrapper: the host's dispatch decides whether a
//! run is the controller window or the service body.

mod aliases;
mod app;
mod assist;
mod audio;
mod autostart;
mod gamepad;
mod github_check;
mod i18n;
mod input;
mod session;
mod tray;
mod update;

use eframe::egui;

/// Opens the controller window.
pub fn run() -> eframe::Result<()> {
    run_with(false, false)
}

/// Opens the controller window, optionally straight into the tray. `updated`
/// adds a tray message saying a new version was just installed.
pub fn run_with(minimized: bool, updated: bool) -> eframe::Result<()> {
    // The controller usually runs without a console (Run key, Start menu), so
    // everything goes to %LOCALAPPDATA%\PlanetDesk\desktop.log as well.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let log_path = log_path();
    let file = log_path
        .parent()
        .map(std::fs::create_dir_all)
        .and_then(|_| std::fs::File::create(&log_path).ok());
    match file {
        Some(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .try_init();
        }
        None => {
            let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
        }
    }
    std::panic::set_hook(Box::new(|info| {
        tracing::error!("controller panicked: {info}");
        fatal_box(&format!("PlanetDesk crashed:\n{info}"));
    }));
    tracing::info!(
        minimized,
        updated,
        version = env!("CARGO_PKG_VERSION"),
        "controller starting"
    );

    // One controller per session. A second launch just raises the first one.
    #[cfg(windows)]
    if std::env::var_os("PLANETDESK_DESKTOP_SMOKE").is_none()
        && !tray::claim_single_instance(!minimized)
    {
        tracing::info!("another controller is running, asked it to show itself");
        return Ok(());
    }

    // OpenGL first: wgpu hung forever on LAPTOPGaming while creating its
    // adapter (no error, no window), and an egui control panel gains nothing
    // from it. wgpu stays as the fallback. winit allows one event loop per
    // process, so a retry is always a relaunch.
    let wanted = std::env::var("PLANETDESK_RENDERER").unwrap_or_default();
    let (renderer, other) = if wanted == "wgpu" {
        (eframe::Renderer::Wgpu, "glow")
    } else {
        (eframe::Renderer::Glow, "wgpu")
    };
    let is_retry = !wanted.is_empty();

    // A renderer that hangs never returns an error, so a watchdog swaps it.
    if !is_retry {
        let other = other.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(15));
            if !READY.load(std::sync::atomic::Ordering::SeqCst) {
                tracing::warn!("window not created after 15 s, relaunching with {other}");
                relaunch(&other);
                std::process::exit(0);
            }
        });
    }

    let result = launch(renderer, minimized, updated);
    let Err(error) = result else {
        return Ok(());
    };
    if !is_retry {
        tracing::warn!(%error, "renderer failed, relaunching with {other}");
        if relaunch(other) {
            return Ok(());
        }
    }
    tracing::error!(%error, "no renderer could open the window");
    fatal_box(&format!(
        "PlanetDesk could not open its window.\n\n{error}\n\nLog: {}",
        log_path.display()
    ));
    Err(error)
}

static READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called by the app once the renderer is up; disarms the watchdog.
pub(crate) fn mark_ready() {
    READY.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn relaunch(renderer: &str) -> bool {
    #[cfg(windows)]
    tray::release_single_instance();
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env("PLANETDESK_RENDERER", renderer)
            .spawn()
    });
    if let Err(e) = &spawned {
        tracing::error!(error = %e, "relaunch failed");
    }
    spawned.is_ok()
}

fn launch(renderer: eframe::Renderer, minimized: bool, updated: bool) -> eframe::Result<()> {
    tracing::info!(?renderer, "opening the window");
    let options = eframe::NativeOptions {
        renderer,
        viewport: egui::ViewportBuilder::default()
            .with_title("PlanetDesk")
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!(
                    "../../host/assets/planetdesk-32.png"
                ))
                .unwrap_or_default(),
            )
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([820.0, 560.0])
            // A Run-key launch starts in the notification area, so the logon
            // desktop is not covered by a window nobody asked for.
            .with_visible(!minimized),
        ..Default::default()
    };
    eframe::run_native(
        "PlanetDesk",
        options,
        Box::new(move |cc| Ok(Box::new(app::PlanetDeskApp::new(cc, minimized, updated)))),
    )
}

fn log_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("PlanetDesk").join("desktop.log")
}

/// A visible error, since a windowless failure looks like a silent process.
fn fatal_box(text: &str) {
    #[cfg(windows)]
    unsafe {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from("PlanetDesk"),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(windows))]
    eprintln!("{text}");
}
