//! Paths, hashes and folder rules shared by both ends of the updater.
//!
//! The host only ever installs a file it finds inside its own update folder,
//! so the path check here is a security boundary, not a convenience.

use std::path::{Component, Path, PathBuf};

/// Folder under `{app}` where the Inno installer caches its own setup program.
pub const SETUP_SUBDIR: &str = "setup";
/// Name of the cached installer.
pub const SETUP_NAME: &str = "PlanetDesk-Setup.exe";

/// `C:\ProgramData\PlanetDesk\update`, where a controller uploads a setup for
/// the host to run.
pub fn host_update_dir() -> PathBuf {
    let base = std::env::var_os("PROGRAMDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\ProgramData"));
    base.join("PlanetDesk").join("update")
}

/// The same folder, as a controller must spell it: the controller's own
/// `%PROGRAMDATA%` is the host's in every normal Windows install, and this is
/// the fallback the host uses when the variable is missing.
pub fn default_host_update_dir() -> PathBuf {
    PathBuf::from("C:\\ProgramData").join("PlanetDesk").join("update")
}

/// `%LOCALAPPDATA%\PlanetDesk\update`, where this PC downloads the host's
/// installer before running it.
pub fn local_update_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Users\\Public\\AppData\\Local"));
    base.join("PlanetDesk").join("update")
}

/// `{folder next to this exe}\setup\PlanetDesk-Setup.exe`, cached by the
/// installer so every install can hand its own version to a peer.
pub fn bundled_setup_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe
        .parent()?
        .join(SETUP_SUBDIR)
        .join(SETUP_NAME);
    candidate.is_file().then_some(candidate)
}

/// True when `candidate` resolves inside `dir`. Paths that do not exist yet
/// are checked through their deepest existing ancestor, and `..` is resolved
/// lexically so an escape attempt never compares equal on the happy path.
pub fn path_within(dir: &Path, candidate: &Path) -> bool {
    let Some(dir) = normalize(dir) else {
        return false;
    };
    let Some(candidate) = normalize(candidate) else {
        return false;
    };
    candidate.starts_with(&dir) && candidate != dir
}

fn normalize(path: &Path) -> Option<PathBuf> {
    // Prefer the real filesystem answer: it resolves symlinks and short names.
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Some(canonical);
    }
    let parent = nearest_existing_parent(path)?;
    let canonical_parent = std::fs::canonicalize(&parent).ok()?;
    let rest = path.strip_prefix(&parent).ok()?;
    Some(lexical(&canonical_parent.join(rest)))
}

fn nearest_existing_parent(path: &Path) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    loop {
        if current.exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// Resolves `.` and `..` without touching the filesystem.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// SHA-256 of a byte slice, as raw bytes (the protocol field is `bytes`).
pub fn sha256(bytes: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .to_vec()
}

/// SHA-256 of a file, streamed so a 200 MB installer does not sit in RAM.
pub fn sha256_file(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }
    Ok(context.finish().as_ref().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "planetdesk-update-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn paths_inside_the_update_folder_are_accepted() {
        let dir = temp_dir("inside");
        let file = dir.join("PlanetDesk-Setup.exe");
        std::fs::write(&file, b"x").unwrap();
        assert!(path_within(&dir, &file));
        assert!(!path_within(&dir, &dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn escaping_paths_are_refused() {
        let dir = temp_dir("escape");
        let sibling = dir.parent().unwrap().join("elsewhere.exe");
        assert!(!path_within(&dir, &sibling));
        assert!(!path_within(&dir, &dir.join("..").join("elsewhere.exe")));
        assert!(!path_within(&dir, Path::new(
            "C:\\Windows\\System32\\cmd.exe"
        )));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hashes_match_the_known_sha256() {
        // SHA-256("abc")
        let expected =
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let hex: String = sha256(b"abc").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, expected);
    }
}
