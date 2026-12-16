//! Host-side file system access for the controller: browse, download, upload.
//!
//! Everything is anchored on plain `std::fs` paths. An empty path lists the
//! drives, `~` expands to the user profile, and a bare drive letter (`C:`) is
//! completed to `C:\` so the controller can navigate naturally.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use planetdesk_protocol::v1;

/// Largest slice a single `FileRequest` may pull, so one reply stays small
/// enough for a datagram-friendly control stream.
pub const MAX_CHUNK: u32 = 256 * 1024;

/// Resolves a requested path into something the host can open.
pub fn resolve(path: &str) -> PathBuf {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    if let Some(rest) = trimmed.strip_prefix("~") {
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
        let rest = rest.trim_start_matches(['/', '\\']);
        return if rest.is_empty() {
            PathBuf::from(home)
        } else {
            Path::new(&home).join(rest)
        };
    }
    // "C:" -> "C:\" so the drive listing becomes the current directory.
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        return PathBuf::from(format!("{trimmed}\\"));
    }
    PathBuf::from(trimmed)
}

/// Where an uploaded file lands. A bare file name (no folder chosen by the
/// controller) goes to the configured received-files folder; a full path
/// picked in the remote file browser is respected.
pub fn incoming_target(path: &str) -> PathBuf {
    let configured = crate::settings::download_dir_path();
    let dir = if configured.as_os_str().is_empty() {
        // No folder configured: a bare name belongs in the signed-in user's
        // Downloads, not in SYSTEM's working directory (`C:\Windows\System32`).
        writes_root()
            .map(|profile| profile.join("Downloads"))
            .unwrap_or_default()
    } else {
        configured
    };
    incoming_target_for(path, &dir)
}

fn incoming_target_for(path: &str, dir: &Path) -> PathBuf {
    let trimmed = path.trim();
    // Files dropped onto a controller session carry this marker instead of a
    // remote path: the host chooses the configured received-files folder (or
    // the signed-in user's Downloads) and ignores any folder in the local path.
    if let Some(name) = trimmed.strip_prefix("@drop/") {
        if !name.is_empty() && !name.contains(['\\', '/', ':']) {
            return incoming_target_in(name, dir);
        }
        return PathBuf::new();
    }
    incoming_target_in(trimmed, dir)
}

fn incoming_target_in(path: &str, dir: &Path) -> PathBuf {
    let trimmed = path.trim();
    let bare = !trimmed.contains(['\\', '/', ':']);
    if dir.as_os_str().is_empty() || !bare {
        return resolve(path);
    }
    if trimmed.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(trimmed)
    }
}

/// Lists a directory, folders first then files, both alphabetically.
pub fn list(path: &str) -> v1::FileList {
    let target = resolve(path);
    if target.as_os_str().is_empty() {
        return v1::FileList {
            path: String::new(),
            entries: drives(),
            error: String::new(),
        };
    }

    let read = match std::fs::read_dir(&target) {
        Ok(r) => r,
        Err(e) => {
            return v1::FileList {
                path: target.display().to_string(),
                entries: Vec::new(),
                error: e.to_string(),
            }
        }
    };

    let mut entries: Vec<v1::FileEntry> = Vec::new();
    for entry in read.flatten() {
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('$') {
            // NTFS bookkeeping folders are noise for a file browser.
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        entries.push(v1::FileEntry {
            name,
            path: entry.path().display().to_string(),
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    v1::FileList {
        path: target.display().to_string(),
        entries,
        error: String::new(),
    }
}

/// Fixed-size drive listing ("C:\", "D:\", ...).
fn drives() -> Vec<v1::FileEntry> {
    let mut out = Vec::new();
    for letter in b'A'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        if Path::new(&root).exists() {
            out.push(v1::FileEntry {
                name: format!("{}:", letter as char),
                path: root,
                is_dir: true,
                size: 0,
                mtime: 0,
            });
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        if !home.is_empty() {
            out.push(v1::FileEntry {
                name: "Home".into(),
                path: home,
                is_dir: true,
                size: 0,
                mtime: 0,
            });
        }
    }
    out
}

/// Reads one chunk of a file. Never returns more than [`MAX_CHUNK`] bytes.
pub fn read_chunk(path: &str, offset: u64, length: u32) -> v1::FileChunk {
    let target = resolve(path);
    let mut reply = v1::FileChunk {
        path: target.display().to_string(),
        offset,
        total: 0,
        data: Vec::new(),
        eof: false,
        error: String::new(),
    };

    let meta = match std::fs::metadata(&target) {
        Ok(m) => m,
        Err(e) => {
            reply.error = e.to_string();
            return reply;
        }
    };
    if meta.is_dir() {
        reply.error = "is a directory".into();
        return reply;
    }
    reply.total = meta.len();

    let want = length.clamp(1, MAX_CHUNK) as usize;
    let mut file = match std::fs::File::open(&target) {
        Ok(f) => f,
        Err(e) => {
            reply.error = e.to_string();
            return reply;
        }
    };
    if offset > 0 {
        if let Err(e) = file.seek(SeekFrom::Start(offset)) {
            reply.error = e.to_string();
            return reply;
        }
    }
    let mut buf = vec![0u8; want];
    match file.read(&mut buf) {
        Ok(n) => {
            buf.truncate(n);
            reply.eof = offset + n as u64 >= meta.len();
            reply.data = buf;
        }
        Err(e) => reply.error = e.to_string(),
    }
    reply
}

/// The only tree an upload may write into: the profile of the user signed in
/// at the console. The service runs as SYSTEM, so its own `USERPROFILE` is the
/// system profile and never the right answer.
pub fn writes_root() -> Option<PathBuf> {
    static CACHE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CACHE.get_or_init(compute_writes_root).clone()
}

fn compute_writes_root() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(profile) = console_profile() {
        return Some(profile);
    }
    let home = std::env::var_os("USERPROFILE")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home))
}

/// Asks the console user's own token for its profile directory.
#[cfg(windows)]
fn console_profile() -> Option<PathBuf> {
    use windows::core::PWSTR;
    use windows::Win32::UI::Shell::GetUserProfileDirectoryW;

    let user = crate::desktop::console_user().ok()?;
    let mut len = 260u32;
    loop {
        let mut buffer = vec![0u16; len as usize];
        match unsafe {
            GetUserProfileDirectoryW(user.token, Some(PWSTR(buffer.as_mut_ptr())), &mut len)
        } {
            Ok(()) => {
                let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
                let text = String::from_utf16_lossy(&buffer[..end]);
                return if text.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(text))
                };
            }
            // The call reports the size it needs, so retry once with the hint
            // instead of failing on a long profile path.
            Err(_) if len as usize > buffer.len() => continue,
            Err(_) => return None,
        }
    }
}

/// Writes bytes at `offset`, optionally truncating first. Refused unless the
/// target resolves inside [`writes_root`]: a controller is not allowed to drop
/// files into another account's profile or a system directory.
pub fn write_chunk(path: &str, offset: u64, data: &[u8], truncate: bool) -> v1::FileUpload {
    let requested = incoming_target(path);
    let mut reply = v1::FileUpload {
        path: requested.display().to_string(),
        offset,
        data: Vec::new(),
        truncate: false,
        written: 0,
        error: String::new(),
    };

    let Some(root) = writes_root() else {
        reply.error = "file transfer needs a user signed in at this PC".into();
        return reply;
    };
    let target = match confine_to(&root, &requested) {
        Ok(target) => target,
        Err(error) => {
            reply.error = error;
            return reply;
        }
    };
    reply.path = target.display().to_string();

    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                reply.error = e.to_string();
                return reply;
            }
        }
    }

    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(&target);
    let mut file = match file {
        Ok(f) => f,
        Err(e) => {
            reply.error = e.to_string();
            return reply;
        }
    };

    if truncate {
        if let Err(e) = file.set_len(0) {
            reply.error = e.to_string();
            return reply;
        }
    }
    if offset > 0 {
        if let Err(e) = file.seek(SeekFrom::Start(offset)) {
            reply.error = e.to_string();
            return reply;
        }
    }
    match file.write_all(data) {
        Ok(()) => reply.written = data.len() as u64,
        Err(e) => reply.error = e.to_string(),
    }
    reply
}

/// Resolves `requested` to the path the file system would really touch,
/// then refuses it unless it stays inside `root`.
///
/// Both sides are canonicalised so `..`, junctions and symlinks cannot
/// escape, and a name containing `:` is refused outright: `notes.txt:evil`
/// is an alternate data stream, not the file the browser showed.
fn confine_to(root: &Path, requested: &Path) -> Result<PathBuf, String> {
    if requested.as_os_str().is_empty() {
        return Err("no upload target".into());
    }
    for part in requested.components() {
        if let std::path::Component::Normal(name) = part {
            if name.to_string_lossy().contains(':') {
                return Err("file names may not contain ':'".into());
            }
        }
    }
    let root = std::fs::canonicalize(root)
        .map_err(|e| format!("cannot resolve {}: {e}", root.display()))?;
    let resolved = real_path(requested)?;
    if resolved == root {
        return Err("choose a file name".into());
    }
    if !inside(&root, &resolved) {
        return Err(format!(
            "uploads are limited to {}: {} is outside it",
            root.display(),
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// Canonicalises the deepest existing ancestor of `requested` and appends
/// the parts that do not exist yet, so the comparison sees real targets.
fn real_path(requested: &Path) -> Result<PathBuf, String> {
    let mut probe = requested.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    // A dangling link still counts as existing here: canonicalising it
    // fails, which is the answer we want instead of guessing past it.
    while probe.symlink_metadata().is_err() {
        match probe.file_name() {
            Some(name) => {
                tail.push(name.to_owned());
                if !probe.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    if probe.as_os_str().is_empty() {
        return Err("no upload target".into());
    }
    let base = std::fs::canonicalize(&probe)
        .map_err(|e| format!("cannot resolve {}: {e}", probe.display()))?;
    let mut out = base;
    for part in tail.iter().rev() {
        out.push(part);
    }
    Ok(out)
}

/// True when `path` is `root` or lives below it, compared by component so
/// `C:\Users\me2` is not "inside" `C:\Users\me`.
fn inside(root: &Path, path: &Path) -> bool {
    let mut root_parts = root.components();
    let mut path_parts = path.components();
    loop {
        match (root_parts.next(), path_parts.next()) {
            (None, _) => return true,
            (Some(a), Some(b)) if same_part(a, b) => {}
            _ => return false,
        }
    }
}

fn same_part(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory that removes itself.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            let unique = format!(
                "planetdesk-files-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            path.push(unique);
            std::fs::create_dir_all(&path).expect("scratch dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn incoming_files_use_the_configured_folder() {
        let dir = Path::new("D:\\Received");
        assert_eq!(
            incoming_target_in("report.txt", dir),
            PathBuf::from("D:\\Received\\report.txt")
        );
        assert_eq!(incoming_target_in("", dir), PathBuf::from("D:\\Received"));
        // A folder picked in the remote file browser wins.
        assert_eq!(
            incoming_target_in("C:\\Users\\me\\report.txt", dir),
            resolve("C:\\Users\\me\\report.txt")
        );
    }

    #[test]
    fn dropped_files_land_in_the_received_folder() {
        let dir = Path::new("D:\\Received");
        assert_eq!(
            incoming_target_for("@drop/report.txt", dir),
            PathBuf::from("D:\\Received\\report.txt")
        );
        assert_eq!(incoming_target_for("@drop/..\\escape.txt", dir), PathBuf::new());
    }

    #[test]
    fn empty_folder_keeps_the_requested_path() {
        assert_eq!(
            incoming_target_in("C:\\Temp\\a.txt", Path::new("")),
            PathBuf::from("C:\\Temp\\a.txt")
        );
    }

    #[test]
    fn a_file_inside_the_profile_is_accepted() {
        let root = TempDir::new("inside");
        std::fs::create_dir_all(root.path().join("Documents")).unwrap();
        let target = root.path().join("Documents").join("report.txt");
        let resolved = confine_to(root.path(), &target).unwrap();
        assert!(resolved.ends_with("report.txt"));
        // The directory itself is not a file name.
        assert!(confine_to(root.path(), root.path()).is_err());
    }

    #[test]
    fn a_dot_dot_walk_out_of_the_profile_is_refused() {
        let root = TempDir::new("dotdot");
        let target = root.path().join("..").join("escaped.txt");
        let error = confine_to(root.path(), &target).unwrap_err();
        assert!(error.contains("outside"), "{error}");
    }

    #[test]
    fn a_sibling_with_the_same_prefix_is_refused() {
        let root = TempDir::new("prefix");
        // `.../prefix-2` shares the string prefix with `.../prefix` but is a
        // different folder, which a naive name comparison would accept.
        let sibling = PathBuf::from(format!("{}-2", root.path().display()));
        std::fs::create_dir_all(&sibling).unwrap();
        let target = sibling.join("evil.dll");
        let error = confine_to(root.path(), &target).unwrap_err();
        assert!(error.contains("outside"), "{error}");
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn an_alternate_data_stream_is_refused() {
        let root = TempDir::new("ads");
        let target = root.path().join("notes.txt:payload");
        let error = confine_to(root.path(), &target).unwrap_err();
        assert!(error.contains(':'), "{error}");
    }

    #[test]
    fn a_symlink_out_of_the_profile_is_refused() {
        let root = TempDir::new("link");
        let outside = TempDir::new("link-out");
        let link = root.path().join("shortcut");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(outside.path(), &link).is_ok();
        #[cfg(not(windows))]
        let created = std::os::unix::fs::symlink(outside.path(), &link).is_ok();
        if !created {
            // Windows needs developer mode or an elevated shell for symlinks;
            // the canonicalising rule is covered by the `..` test above.
            return;
        }
        let target = link.join("evil.txt");
        let error = confine_to(root.path(), &target).unwrap_err();
        assert!(error.contains("outside"), "{error}");
    }

    #[test]
    fn a_relative_upload_lands_in_the_profile_not_the_working_directory() {
        let root = TempDir::new("relative");
        let requested = Path::new("report.txt");
        // Not anchored: refused rather than written next to the service binary.
        assert!(confine_to(root.path(), requested).is_err());
        // Once anchored in the profile it is fine.
        assert!(confine_to(root.path(), &root.path().join(requested)).is_ok());
    }
}
