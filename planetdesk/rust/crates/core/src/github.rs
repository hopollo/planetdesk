//! The public GitHub release feed, shared by the host's background updater and
//! the controller's "Check for updates" tray item.
//!
//! Requests go through the `curl.exe` that ships with Windows 10 and later, so
//! neither binary needs an HTTP client of its own.

use std::path::{Path, PathBuf};

pub const API: &str = "https://api.github.com/repos/hopollo/planetdesk/releases/latest";
/// Hosts only install an asset with exactly this name.
pub const ASSET: &str = "PlanetDesk-Setup.exe";

/// A release worth installing.
#[derive(Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub sha256: Vec<u8>,
    /// Asset size in bytes, 0 when GitHub did not report it.
    pub size: u64,
}

/// Asks GitHub for the latest release. `Ok(None)` means `current` is up to date.
pub fn latest(current: &str, user_agent: &str) -> Result<Option<Release>, String> {
    let body = curl(
        user_agent,
        &["-fsSL", "-H", "Accept: application/vnd.github+json", API],
    )?;
    parse_release(&body, current)
}

/// Downloads a release asset to `target`.
pub fn download(url: &str, target: &Path, user_agent: &str) -> Result<(), String> {
    let out = target.display().to_string();
    curl(user_agent, &["-fsSL", "--retry", "3", "-o", &out, url]).map(|_| ())
}

/// Downloads a release asset while reporting progress from 0 to 100.
pub fn download_with_progress(
    url: &str,
    target: &Path,
    user_agent: &str,
    total: u64,
    mut progress: impl FnMut(u8),
) -> Result<(), String> {
    let _ = std::fs::remove_file(target);
    let exe = curl_path();
    let out = target.display().to_string();
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["--max-time", "600", "-A", user_agent, "-fsSL", "--retry", "3", "-o", &out, url]);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    progress(0);
    let mut last = 0u8;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(format!("curl failed ({status})"));
                }
                progress(100);
                return Ok(());
            }
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for curl: {e}")),
        }
        if total > 0 {
            if let Ok(meta) = std::fs::metadata(target) {
                let pct = ((meta.len().min(total) * 100) / total) as u8;
                if pct != last {
                    last = pct;
                    progress(pct);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

fn curl(user_agent: &str, args: &[&str]) -> Result<String, String> {
    let exe = curl_path();
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["--max-time", "600", "-A", user_agent]).args(args);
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
    if !crate::version::is_newer(&version, current) {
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
    let size = asset["size"].as_u64().unwrap_or(0);
    Ok(Some(Release {
        version,
        url,
        sha256,
        size,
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
            r#"{{"tag_name":"{tag}","draft":false,"prerelease":false,"assets":[{{"name":"PlanetDesk-Setup.exe","size":12345,"digest":"{digest}","browser_download_url":"https://github.com/hopollo/planetdesk/releases/download/{tag}/PlanetDesk-Setup.exe"}}]}}"#
        )
    }

    const D: &str = "sha256:6859ac275403c06b35ca9b766e7474594aae78446ebf27d895bae6cd776d8b39";

    #[test]
    fn newer_release_is_picked() {
        let r = parse_release(&body("v0.2.0", D), "0.1.0").unwrap().unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.sha256[0], 0x68);
        assert_eq!(r.sha256.len(), 32);
        assert_eq!(r.size, 12345);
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
