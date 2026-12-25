//! The controller's half of the peer-to-peer updater.
//!
//! Two directions, one prompt:
//! * the host is newer: download the host's cached setup, verify it, run it
//!   locally and let the installer restart this app;
//! * this controller is newer: upload its own cached setup to the host and ask
//!   the host to install it, then reconnect in a loop.
//!
//! Nothing here trusts the peer: downloads must match the advertised SHA-256
//! and size, and a host only runs what its own folder and hash checks accept.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use planetdesk_client::{ControlHandle, SharedHandle, UpdateOffer};
use planetdesk_core::update as shared_paths;
use planetdesk_core::version;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The remote PC is older: install this controller's setup there.
    UpdateHost,
    /// This PC is older: install the remote PC's setup here.
    UpdateLocal,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub direction: Direction,
    pub version: String,
    pub offer: Option<UpdateOffer>,
    pub local_setup: Option<PathBuf>,
}

impl Plan {
    pub fn is_local(&self) -> bool {
        self.direction == Direction::UpdateLocal
    }
}

/// One "Later" per device, per version, per direction, for this run of the
/// app only. Restarting the app clears it.
fn declined() -> &'static Mutex<BTreeSet<String>> {
    static DECLINED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    &DECLINED
}

fn decline_key(device: &str, plan: &Plan) -> String {
    format!(
        "{}|{}|{}",
        device,
        plan.version,
        match plan.direction {
            Direction::UpdateHost => "h",
            Direction::UpdateLocal => "l",
        }
    )
}

/// A peer's version string reaches a file name, so keep only characters that
/// cannot name a folder, a drive or a parent: semantic-version prerelease
/// identifiers accept almost anything, including `../`.
fn setup_file_name(version: &str) -> String {
    let mut name: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    // A leading dot hides the file and a trailing dot is dropped by Windows.
    name = name.trim_matches('.').to_string();
    if name.is_empty() {
        name = "unknown".to_string();
    }
    format!("PlanetDesk-Setup-{name}.exe")
}

pub fn is_declined(device: &str, plan: &Plan) -> bool {
    declined()
        .lock()
        .map(|set| set.contains(&decline_key(device, plan)))
        .unwrap_or(false)
}

pub fn decline(device: &str, plan: &Plan) {
    if let Ok(mut set) = declined().lock() {
        set.insert(decline_key(device, plan));
    }
}

/// Decides whether a prompt makes sense from what the host announced.
/// Equal or unparsable versions never prompt, and a downgrade is never offered.
pub fn plan(
    host_version: &str,
    can_self_update: bool,
    offer: Option<&UpdateOffer>,
) -> Option<Plan> {
    let local = env!("CARGO_PKG_VERSION");
    let host = host_version.trim();
    if host.is_empty() {
        return None;
    }
    let host_newer = version::is_newer(host, local);
    let local_newer = version::is_newer(local, host);
    if host_newer {
        // The host must both carry a setup and say where it is.
        let offer = offer?;
        if !can_self_update || !version::is_newer(&offer.version, local) {
            return None;
        }
        return Some(Plan {
            direction: Direction::UpdateLocal,
            version: host.to_string(),
            offer: Some(offer.clone()),
            local_setup: None,
        });
    }
    if local_newer {
        let local_setup = shared_paths::bundled_setup_path()?;
        return Some(Plan {
            direction: Direction::UpdateHost,
            version: local.to_string(),
            offer: None,
            local_setup: Some(local_setup),
        });
    }
    None
}

/// Persisted so a crash or a restart during the update can reopen the same
/// session instead of leaving the user to find the device again.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Resume {
    pub name: String,
    pub address: String,
    pub version: String,
    pub unix_s: u64,
}

fn resume_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Users\\Public\\AppData\\Local"));
    base.join("PlanetDesk").join("resume.json")
}

pub fn write_resume(name: &str, address: &str, version: &str) {
    let resume = Resume {
        name: name.to_string(),
        address: address.to_string(),
        version: version.to_string(),
        unix_s: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    };
    let path = resume_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_vec(&resume) {
        Ok(bytes) => {
            let _ = std::fs::write(&path, bytes);
        }
        Err(e) => tracing::warn!(error = %e, "cannot encode resume state"),
    }
}

pub fn clear_resume() {
    let _ = std::fs::remove_file(resume_path());
}

/// A resume older than five minutes is stale: the other side may be off now,
/// and silently opening a failed session is worse than showing the list.
pub fn read_resume() -> Option<Resume> {
    let bytes = std::fs::read(resume_path()).ok()?;
    let resume: Resume = serde_json::from_slice(&bytes).ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if now.saturating_sub(resume.unix_s) > 5 * 60 || resume.address.trim().is_empty() {
        let _ = std::fs::remove_file(resume_path());
        return None;
    }
    Some(resume)
}

/// Runs the chosen direction off the UI thread. Progress and failures land in
/// `Shared`, the same way every other background worker reports.
pub fn start(
    plan: Plan,
    control: ControlHandle,
    name: String,
    address: String,
) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = sent.clone();
    let shared = control.shared();
    let spawned = std::thread::Builder::new()
        .name("pd-update".into())
        .spawn(move || {
            let result = match plan.direction {
                Direction::UpdateLocal => run_local(&plan, &control, &shared),
                Direction::UpdateHost => run_host(&plan, &control, &shared, &name, &address),
            };
            if result.is_ok() {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if let Err(e) = result {
                tracing::warn!(error = %e, "update failed");
                if let Ok(mut s) = shared.lock() {
                    s.update_error = Some(e);
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "cannot start the update worker");
    }
    sent
}

fn run_local(plan: &Plan, control: &ControlHandle, shared: &SharedHandle) -> Result<(), String> {
    let offer = plan
        .offer
        .as_ref()
        .ok_or_else(|| "the remote PC did not say where its installer is".to_string())?;
    let dir = shared_paths::local_update_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("update folder: {e}"))?;
    let target = dir.join(setup_file_name(&plan.version));
    // The version came from the peer, so the file must still land in our folder.
    if !shared_paths::path_within(&dir, &target) {
        return Err("the announced version cannot name an installer".into());
    }
    let mut file =
        std::fs::File::create(&target).map_err(|e| format!("cannot create {target:?}: {e}"))?;
    let bytes = control
        .downloader()
        .fetch(&offer.path, offer.size.max(1), |chunk| {
            file.write_all(chunk).map_err(anyhow::Error::from)
        })
        .map_err(|e| format!("download failed: {e}"))?;
    file.flush()
        .map_err(|e| format!("cannot flush the installer: {e}"))?;
    // Close it: Windows refuses to run a file this process still has open
    // (ShellExecute error 26, sharing violation).
    drop(file);
    if offer.size != 0 && bytes != offer.size {
        return Err(format!(
            "the installer is {bytes} bytes, the remote PC announced {}",
            offer.size
        ));
    }
    let actual =
        shared_paths::sha256_file(&target).map_err(|e| format!("cannot hash installer: {e}"))?;
    if actual != offer.sha256 {
        return Err("the downloaded installer does not match its hash".into());
    }
    launch_installer(&target, true)?;
    if let Ok(mut s) = shared.lock() {
        s.updating = true;
        s.error = None;
        s.update_error = None;
    }
    Ok(())
}

fn run_host(
    plan: &Plan,
    control: &ControlHandle,
    shared: &SharedHandle,
    name: &str,
    address: &str,
) -> Result<(), String> {
    let setup = plan
        .local_setup
        .as_ref()
        .ok_or_else(|| "this build has no cached installer to send".to_string())?;
    let hash =
        shared_paths::sha256_file(setup).map_err(|e| format!("cannot hash {setup:?}: {e}"))?;
    let host_path = shared_paths::default_host_update_dir()
        .join(setup_file_name(&plan.version))
        .display()
        .to_string();

    let mut file = std::fs::File::open(setup).map_err(|e| format!("cannot open {setup:?}: {e}"))?;
    let mut offset = 0u64;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("cannot read the installer: {e}"))?;
        if read == 0 {
            break;
        }
        if !control.write_file(
            host_path.clone(),
            offset,
            buffer[..read].to_vec(),
            offset == 0,
        ) {
            return Err("the session closed while sending the installer".into());
        }
        offset += read as u64;
    }
    if offset == 0 {
        return Err("this build's cached installer is empty".into());
    }
    write_resume(name, address, &plan.version);
    if !control.apply_update(host_path, plan.version.clone(), hash) {
        clear_resume();
        return Err("the session closed before the remote PC could start".into());
    }
    if let Ok(mut s) = shared.lock() {
        s.update_error = None;
    }
    Ok(())
}

/// Starts a setup program through the shell, with the Inno switches that make
/// a silent update possible. `relaunch` asks the installer to reopen the
/// window when it is done, for an update the user started from that window.
/// Without it the app comes back in the tray with a short message.
///
/// The shell "runas" verb is what puts the UAC consent in front of the user:
/// the installer is per-machine, so a plain `Command::new` would fail with
/// ERROR_ELEVATION_REQUIRED for every non-elevated controller.
pub fn launch_installer(path: &Path, relaunch: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::core::{w, HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let mut parameters =
            String::from("/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS");
        if relaunch {
            parameters.push_str(" /RELAUNCH=1");
        }
        let file = HSTRING::from(path.as_os_str());
        let params = HSTRING::from(parameters);
        let directory = path
            .parent()
            .map(|parent| HSTRING::from(parent.as_os_str()))
            .unwrap_or_default();
        let workdir = if directory.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(directory.as_ptr())
        };
        let result = unsafe { ShellExecuteW(None, w!("runas"), &file, &params, workdir, SW_HIDE) };
        // ShellExecute returns a value above 32 on success, an error code below.
        let code = result.0 as usize;
        if code > 32 {
            Ok(())
        } else {
            Err(format!(
                "cannot start the installer (ShellExecute error {code})"
            ))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, relaunch);
        Err("updating is only implemented on Windows".into())
    }
}

/// Reconnect pacing shared by the view's retry loop.
pub const RETRY: Duration = Duration::from_millis(3000);
pub const TIMEOUT: Duration = Duration::from_secs(180);

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(version: &str) -> UpdateOffer {
        UpdateOffer {
            version: version.into(),
            path: r"C:\Program Files\PlanetDesk\setup\PlanetDesk-Setup.exe".into(),
            sha256: vec![0u8; 32],
            size: 1024,
        }
    }

    #[test]
    fn equal_or_unparsable_versions_never_prompt() {
        let current = env!("CARGO_PKG_VERSION");
        let offer = offer(current);
        assert!(plan(current, true, Some(&offer)).is_none());
        assert!(plan("not-a-version", true, Some(&offer)).is_none());
        assert!(plan("", true, Some(&offer)).is_none());
    }

    #[test]
    fn a_peer_version_cannot_escape_the_update_folder() {
        // A prerelease identifier accepts almost any character, so a hostile
        // host can announce separators and a drive inside the version and still
        // compare as newer.
        let hostile = "99.0.0-a/b\\c:d";
        assert!(version::is_newer(hostile, "0.1.0"));
        let name = setup_file_name(hostile);
        assert!(!name.contains('/'), "{name}");
        assert!(!name.contains('\\'), "{name}");
        assert!(!name.contains(':'), "{name}");
        assert!(name.starts_with("PlanetDesk-Setup-"));
        assert!(name.ends_with(".exe"));
    }

    #[test]
    fn ordinary_versions_keep_their_readable_name() {
        assert_eq!(
            setup_file_name("0.1.10"),
            "PlanetDesk-Setup-0.1.10.exe".to_string()
        );
        assert_eq!(
            setup_file_name(" v0.2.0-rc.1+build "),
            "PlanetDesk-Setup-_v0.2.0-rc.1+build_.exe".to_string()
        );
        // Nothing usable left after filtering: still a plain file in the folder.
        assert_eq!(setup_file_name("..."), "PlanetDesk-Setup-unknown.exe");
    }

    #[test]
    fn a_newer_host_needs_an_offer_and_update_support() {
        let newer = offer("99.0.0");
        assert!(plan("99.0.0", true, None).is_none());
        assert!(plan("99.0.0", false, Some(&newer)).is_none());
        let plan = plan("99.0.0", true, Some(&newer)).expect("prompt for the newer host");
        assert_eq!(plan.direction, Direction::UpdateLocal);
        assert_eq!(plan.version, "99.0.0");
    }

    #[test]
    fn an_older_host_is_never_a_download_target() {
        // A host on 0.0.1 is older: the controller should go the other way,
        // and without a cached local setup it must stay quiet here.
        let older = offer("0.0.1");
        if shared_paths::bundled_setup_path().is_none() {
            assert!(plan("0.0.1", true, Some(&older)).is_none());
        }
    }
}
