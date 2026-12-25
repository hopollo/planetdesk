//! "Check for updates" from the tray: asks GitHub for the latest release and,
//! when it is newer than this build, downloads `PlanetDesk-Setup.exe`, checks
//! it against the SHA-256 GitHub publishes and runs it (UAC consent, the
//! installer is per-machine). The installer replaces both this app and the
//! host service, then restarts the app in the tray.

use planetdesk_core::github;
use planetdesk_core::update as shared_paths;

const USER_AGENT: &str = "PlanetDesk-desktop";

/// What a manual check ended with, shown in a tray notification.
#[derive(Debug)]
pub enum Outcome {
    UpToDate(String),
    Installing(String),
    Failed(String),
}

pub fn check_and_install() -> Outcome {
    let current = env!("CARGO_PKG_VERSION");
    match run(current) {
        Ok(Some(version)) => Outcome::Installing(version),
        Ok(None) => Outcome::UpToDate(current.to_string()),
        Err(e) => {
            tracing::warn!(error = %e, "manual update check failed");
            Outcome::Failed(e)
        }
    }
}

fn run(current: &str) -> Result<Option<String>, String> {
    // A dev build from `cargo run` must never replace itself.
    if shared_paths::bundled_setup_path().is_none() {
        return Err(
            "this copy was not installed with the setup, so it cannot update itself".into(),
        );
    }
    let Some(release) = github::latest(current, USER_AGENT)? else {
        return Ok(None);
    };
    tracing::info!(version = %release.version, "manual check found a release, downloading");
    let dir = shared_paths::local_update_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("update folder: {e}"))?;
    let target = dir.join(format!("PlanetDesk-Setup-{}.exe", release.version));
    if !shared_paths::path_within(&dir, &target) {
        return Err("the release version cannot name an installer".into());
    }
    github::download(&release.url, &target, USER_AGENT)?;
    let actual =
        shared_paths::sha256_file(&target).map_err(|e| format!("cannot hash installer: {e}"))?;
    if actual != release.sha256 {
        let _ = std::fs::remove_file(&target);
        return Err("the downloaded installer does not match GitHub's hash".into());
    }
    crate::update::launch_installer(&target, false)?;
    Ok(Some(release.version))
}
