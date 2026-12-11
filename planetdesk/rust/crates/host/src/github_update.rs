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

use std::path::{Path, PathBuf};
use std::time::Duration;

use tracing::{info, warn};

const API: &str = "https://api.github.com/repos/hopollo/planetdesk/releases/latest";
const ASSET: &str = "PlanetDesk-Setup.exe";
const FIRST_CHECK: Duration = Duration::from_secs(120);
const INTERVAL: Duration = Duration::from_secs(6 * 3600);

/// A release worth installing.
#[derive(Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub sha256: Vec<u8>,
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
                    warn!(error = %e, "GitHub update check failed");
                }
                std::thread::sleep(INTERVAL);
            }
        });
}

fn check_once() -> Result<(), String> {
    let body = curl(&["-fsSL", "-H", "Accept: application/vnd.github+json", API])?;
    let Some(release) = parse_release(&body, env!("CARGO_PKG_VERSION"))? else {
        return Ok(());
    };
    info!(version = %release.version, "new release on GitHub, downloading");
    let dir = crate::update::ensure_update_dir().map_err(|e| format!("update dir: {e}"))?;
    let target = dir.join(format!("PlanetDesk-Setup-{}.exe", release.version));
    download(&release.url, &target)?;
    let path = crate::update::validate_apply(
        &target.display().to_string(),
        &release.version,
        &release.sha256,
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&target);
    })?;
    // Never cut a live session: wait until the controller disconnects.
    while crate::state::snapshot().peer.is_some() {
        std::thread::sleep(Duration::from_secs(30));
    }
    info!(version = %release.version, "installing update from GitHub");
    crate::update::launch_installer(&path)
}

fn download(url: &str, target: &Path) -> Result<(), String> {
    let out = target.display().to_string();
    curl(&["-fsSL", "--retry", "3", "-o", &out, url]).map(|_| ())
}

fn curl(args: &[&str]) -> Result<String, String> {
    let exe = curl_path();
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["--max-time", "600", "-A", "PlanetDesk-host"])
        .args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    if !output.status.success() {
        return Err(format!(
            "curl failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn curl_path() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    Path::new(&root).join("System32").join("curl.exe")
}

/// Reads the GitHub "latest release" JSON. `Ok(None)` means nothing to do.
pub fn parse_release(body: &str, current: &str) -> Result<Option<Release>, String> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("bad release JSON: {e}"))?;
    if json["draft"].as_bool() == Some(true) || json["prerelease"].as_bool() == Some(true) {
        return Ok(None);
    }
    let tag = json["tag_name"].as_str().unwrap_or_default();
    let version = tag.trim_start_matches('v').to_string();
    if !planetdesk_core::version::is_newer(&version, current) {
        return Ok(None);
    }
    let asset = json["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str() == Some(ASSET)))
        .ok_or_else(|| format!("release {tag} has no {ASSET}"))?;
    let url = asset["browser_download_url"]
        .as_str()
        .filter(|u| u.starts_with("https://github.com/hopollo/planetdesk/releases/download/"))
        .ok_or("unexpected download URL")?
        .to_string();
    let digest = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .ok_or_else(|| format!("release {tag} publishes no SHA-256 digest"))?;
    let sha256 = hex(digest).ok_or("malformed digest")?;
    Ok(Some(Release {
        version,
        url,
        sha256,
    }))
}

fn hex(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 {
        return None;
    }
    (0..32)
        .map(|i| u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(tag: &str, digest: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","draft":false,"prerelease":false,"assets":[{{"name":"PlanetDesk-Setup.exe","digest":"{digest}","browser_download_url":"https://github.com/hopollo/planetdesk/releases/download/{tag}/PlanetDesk-Setup.exe"}}]}}"#
        )
    }

    const D: &str = "sha256:6859ac275403c06b35ca9b766e7474594aae78446ebf27d895bae6cd776d8b39";

    #[test]
    fn newer_release_is_picked() {
        let r = parse_release(&body("v0.2.0", D), "0.1.0").unwrap().unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.sha256[0], 0x68);
        assert_eq!(r.sha256.len(), 32);
    }

    #[test]
    fn same_or_older_release_is_ignored() {
        assert!(parse_release(&body("v0.1.0", D), "0.1.0")
            .unwrap()
            .is_none());
        assert!(parse_release(&body("v0.0.9", D), "0.1.0")
            .unwrap()
            .is_none());
    }

    #[test]
    fn missing_digest_is_refused() {
        assert!(parse_release(&body("v0.2.0", ""), "0.1.0").is_err());
    }
}
