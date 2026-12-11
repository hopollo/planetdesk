//! Peer-to-peer host side of the updater.
//!
//! The controller may upload one installer into `%ProgramData%\PlanetDesk\update`
//! and ask the host to run it. Everything here is deliberately paranoid: only
//! that folder, only an `.exe`, only a hash the controller already knows, and
//! only a version strictly newer than this build.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use planetdesk_core::update as shared;
use planetdesk_protocol::v1;

/// Path of the setup program this install carries (put there by the Inno
/// installer). `None` when this build was not installed with the updater.
pub fn setup_path() -> Option<PathBuf> {
    shared::bundled_setup_path()
}

pub fn can_self_update() -> bool {
    setup_path().is_some()
}

/// SHA-256 of the bundled setup, computed once per process.
fn setup_hash(path: &Path) -> Option<Vec<u8>> {
    static CACHE: Mutex<Option<Vec<u8>>> = Mutex::new(None);
    if let Ok(cache) = CACHE.lock() {
        if let Some(hash) = cache.as_ref() {
            return Some(hash.clone());
        }
    }
    let hash = shared::sha256_file(path).ok()?;
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some(hash.clone());
    }
    Some(hash)
}

/// What the controller needs in order to download this install's setup.
pub fn offer() -> Option<v1::UpdateOffer> {
    let path = setup_path()?;
    let size = std::fs::metadata(&path).ok()?.len();
    let sha256 = setup_hash(&path)?;
    Some(v1::UpdateOffer {
        version: env!("CARGO_PKG_VERSION").to_string(),
        path: path.display().to_string(),
        sha256,
        size,
    })
}

/// The update folder, created if the controller has not uploaded anything yet.
pub fn ensure_update_dir() -> std::io::Result<PathBuf> {
    let dir = shared::host_update_dir();
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// True for a path inside the host update folder. Used to let the update
/// upload through even when ordinary file transfer is switched off.
pub fn is_update_path(path: &str) -> bool {
    let dir = shared::host_update_dir();
    // The folder may not exist yet when the first chunk arrives.
    let _ = std::fs::create_dir_all(&dir);
    shared::path_within(&dir, Path::new(path.trim()))
}

/// Writes one chunk of an uploaded installer into the update folder.
///
/// The ordinary file writer confines writes to the signed-in user's profile,
/// so it refused every installer chunk and the apply then found nothing.
/// `path` must already have passed `is_update_path`.
pub fn write_update_chunk(path: &str, offset: u64, data: &[u8], truncate: bool) -> v1::FileUpload {
    use std::io::{Seek, SeekFrom, Write};
    let mut reply = v1::FileUpload {
        path: path.to_string(),
        offset,
        data: Vec::new(),
        truncate: false,
        written: 0,
        error: String::new(),
    };
    let target = Path::new(path.trim());
    let is_exe = target
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    let in_folder = ensure_update_dir()
        .and_then(std::fs::canonicalize)
        .ok()
        .zip(
            target
                .parent()
                .and_then(|parent| std::fs::canonicalize(parent).ok()),
        )
        .is_some_and(|(dir, parent)| dir == parent);
    if !is_exe || !in_folder {
        reply.error = "only an installer directly in the update folder".into();
        return reply;
    }
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(truncate)
            .open(target)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(data)
    })();
    match result {
        Ok(()) => reply.written = data.len() as u64,
        Err(e) => reply.error = e.to_string(),
    }
    reply
}

/// True for this install's own cached setup: the one file the controller may
/// always read, even with ordinary file transfer switched off.
pub fn is_own_setup(path: &str) -> bool {
    let Some(setup) = setup_path() else {
        return false;
    };
    let Ok(requested) = std::fs::canonicalize(path) else {
        return false;
    };
    std::fs::canonicalize(setup).is_ok_and(|own| own == requested)
}

/// Checks an `UpdateApply` before anything is executed. Every failure is a
/// human-readable reason the controller logs; nothing is launched.
pub fn validate_apply(path: &str, version: &str, sha256: &[u8]) -> Result<PathBuf, String> {
    let dir = ensure_update_dir().map_err(|e| format!("update folder: {e}"))?;
    let candidate = Path::new(path.trim());
    if path.trim().is_empty() {
        return Err("no installer path".into());
    }
    let is_exe = candidate
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return Err("the update must be an .exe".into());
    }
    if !shared::path_within(&dir, candidate) {
        return Err("the update path is outside the update folder".into());
    }
    let meta = std::fs::metadata(candidate).map_err(|e| format!("installer missing: {e}"))?;
    if !meta.is_file() {
        return Err("the update path is not a file".into());
    }
    if !planetdesk_core::version::is_newer(version, env!("CARGO_PKG_VERSION")) {
        return Err(format!(
            "{} is not newer than this host ({})",
            version,
            env!("CARGO_PKG_VERSION")
        ));
    }
    if sha256.len() != 32 {
        return Err("bad installer hash".into());
    }
    let actual =
        shared::sha256_file(candidate).map_err(|e| format!("cannot hash installer: {e}"))?;
    if actual != sha256 {
        return Err("installer hash mismatch".into());
    }
    Ok(candidate.to_path_buf())
}

/// Starts the installer detached from this process. The installer stops the
/// service (which kills us), replaces the files and starts everything again.
pub fn launch_installer(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS: no console, and the parent's console is not
        // inherited. CREATE_NEW_PROCESS_GROUP lets it survive the service
        // shutdown that follows. The service has no job object, so the child
        // is not killed with us.
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        std::process::Command::new(path)
            .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
            .current_dir(path.parent().unwrap_or_else(|| Path::new("C:\\")))
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("cannot start the installer: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("updating is only implemented on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_executables_inside_the_update_folder_pass_the_cheap_checks() {
        assert!(!is_update_path("C:\\Windows\\System32\\cmd.exe"));
        // A path that looks inside but escapes through `..` is rejected.
        let escaped = shared::host_update_dir().join("..").join("evil.exe");
        assert!(!is_update_path(&escaped.display().to_string()));
    }

    #[test]
    fn a_non_exe_is_refused_before_touching_the_disk() {
        let err = validate_apply(
            "C:\\ProgramData\\PlanetDesk\\update\\a.txt",
            "9.9.9",
            &[0u8; 32],
        )
        .unwrap_err();
        assert!(err.contains(".exe"), "{err}");
    }
}
