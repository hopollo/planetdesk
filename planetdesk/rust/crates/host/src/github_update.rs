//! Automatic updates from the public GitHub releases.
//!
//! An installed host asks GitHub for the latest release at startup and then
//! every few hours. When the release is newer than this build it downloads
//! `PlanetDesk-Setup.exe` into the update folder, checks it against the
//! SHA-256 digest GitHub publishes for the asset, waits until nobody is
//! connected, and runs the installer silently. A release without a digest,
//! a hash mismatch or a draft/prerelease is ignored.
//!
//! Downloads go through the `curl.exe` that ships with Windows 10 and later,
//! so the host does not need an HTTP client of its own.

use std::sync::Mutex;
use std::time::Duration;

use planetdesk_core::github;
use tracing::{info, warn};

const USER_AGENT: &str = "PlanetDesk-host";
const FIRST_CHECK: Duration = Duration::from_secs(120);
const INTERVAL: Duration = Duration::from_secs(6 * 3600);

pub const STATE_IDLE: &str = "idle";
pub const STATE_CHECKING: &str = "checking";
pub const STATE_DOWNLOADING: &str = "downloading";
pub const STATE_READY: &str = "ready";
pub const STATE_INSTALLING: &str = "installing";
pub const STATE_ERROR: &str = "error";

/// What the background checker is doing right now, for the controller window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub state: String,
    pub version: String,
    pub percent: u8,
    pub message: String,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            state: STATE_IDLE.to_string(),
            version: String::new(),
            percent: 0,
            message: String::new(),
        }
    }
}

static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);

fn set_progress(state: &str, version: &str, percent: u8, message: &str) {
    if let Ok(mut guard) = PROGRESS.lock() {
        *guard = Some(Progress {
            state: state.to_string(),
            version: version.to_string(),
            percent: percent.min(100),
            message: message.to_string(),
        });
    }
}

/// Current update state, `idle` before the first check.
pub fn snapshot() -> Progress {
    PROGRESS
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .unwrap_or_default()
}

/// Only automatic mode may install, and only once no controller is connected.
fn should_apply(mode: &str, session_active: bool) -> bool {
    mode == "auto" && !session_active
}

/// Starts the background checker. Does nothing on builds that were not
/// installed with the setup (a dev build must never replace itself).
pub fn start() {
    if !crate::update::can_self_update() {
        info!("GitHub auto-update disabled: not an installed build");
        return;
    }
    let _ = std::thread::Builder::new()
        .name("pd-gh-update".into())
        .spawn(|| {
            std::thread::sleep(FIRST_CHECK);
            loop {
                if let Err(e) = check_once() {
                    let version = snapshot().version;
                    set_progress(STATE_ERROR, &version, 0, &e);
                    warn!(error = %e, "GitHub update check failed");
                }
                wait_for_next_check();
            }
        });
}

/// A controller connecting also triggers a check, so a
/// PC that is only used remotely picks a release up on its next session
/// instead of up to 6 h later. It still installs only after the controller
/// leaves.
const NUDGE_MIN_GAP: Duration = Duration::from_secs(10 * 60);
static NUDGE: (std::sync::Mutex<bool>, std::sync::Condvar) =
    (std::sync::Mutex::new(false), std::sync::Condvar::new());

/// Asks the checker to look at GitHub now. Cheap and non-blocking.
pub fn nudge() {
    if let Ok(mut flag) = NUDGE.0.lock() {
        *flag = true;
        NUDGE.1.notify_one();
    }
}

fn wait_for_next_check() {
    let last = std::time::Instant::now();
    let Ok(mut flag) = NUDGE.0.lock() else {
        std::thread::sleep(INTERVAL);
        return;
    };
    *flag = false;
    loop {
        let elapsed = last.elapsed();
        if elapsed >= INTERVAL {
            return;
        }
        if *flag && elapsed >= NUDGE_MIN_GAP {
            info!("controller connected, checking GitHub for an update");
            return;
        }
        // A nudge too soon after the last check waits for the gap to pass.
        let wait = if *flag {
            NUDGE_MIN_GAP - elapsed
        } else {
            INTERVAL - elapsed
        };
        flag = match NUDGE.1.wait_timeout(flag, wait) {
            Ok((f, _)) => f,
            Err(_) => return,
        };
    }
}

fn check_once() -> Result<(), String> {
    if crate::settings::update_mode() == "off" {
        set_progress(STATE_IDLE, "", 0, "");
        return Ok(());
    }
    set_progress(STATE_CHECKING, "", 0, "");
    let Some(release) = github::latest(env!("CARGO_PKG_VERSION"), USER_AGENT)? else {
        set_progress(STATE_IDLE, "", 0, "");
        return Ok(());
    };
    if crate::settings::update_mode() == "off" {
        set_progress(STATE_IDLE, "", 0, "");
        return Ok(());
    }
    info!(version = %release.version, "new release on GitHub, downloading");
    let dir = crate::update::ensure_update_dir().map_err(|e| format!("update dir: {e}"))?;
    let target = dir.join(format!("PlanetDesk-Setup-{}.exe", release.version));
    set_progress(STATE_DOWNLOADING, &release.version, 0, "");
    github::download_with_progress(
        &release.url,
        &target,
        USER_AGENT,
        release.size,
        |percent| set_progress(STATE_DOWNLOADING, &release.version, percent, ""),
    )?;
    let path = crate::update::validate_apply(
        &target.display().to_string(),
        &release.version,
        &release.sha256,
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&target);
    })?;
    if crate::settings::update_mode() == "off" {
        set_progress(STATE_IDLE, "", 0, "");
        return Ok(());
    }
    set_progress(STATE_READY, &release.version, 100, "");
    if !should_apply(&crate::settings::update_mode(), false) {
        return Ok(());
    }
    // Never cut a live session: wait until the controller disconnects.
    while crate::state::snapshot().peer.is_some() {
        let mode = crate::settings::update_mode();
        if mode == "off" {
            set_progress(STATE_IDLE, "", 0, "");
            return Ok(());
        }
        if !should_apply(&mode, true) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(30));
    }
    let mode = crate::settings::update_mode();
    if mode == "off" {
        set_progress(STATE_IDLE, "", 0, "");
        return Ok(());
    }
    if !should_apply(&mode, false) {
        return Ok(());
    }
    info!(version = %release.version, "installing update from GitHub");
    set_progress(STATE_INSTALLING, &release.version, 100, "");
    crate::update::launch_installer(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_update_waits_for_an_active_controller() {
        assert!(should_apply("auto", false));
        assert!(!should_apply("auto", true));
    }

    #[test]
    fn notify_and_off_never_apply() {
        assert!(!should_apply("notify", false));
        assert!(!should_apply("notify", true));
        assert!(!should_apply("off", false));
        assert!(!should_apply("off", true));
    }

    #[test]
    fn idle_progress_is_safe_by_default() {
        let progress = Progress::default();
        assert_eq!(progress.state, STATE_IDLE);
        assert_eq!(progress.percent, 0);
        assert!(progress.version.is_empty());
        assert!(progress.message.is_empty());
    }
}
