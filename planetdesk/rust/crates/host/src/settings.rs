//! Host security settings and recent connections.
//!
//! Persisted as JSON under `%ProgramData%\PlanetDesk\settings.json` so a restart
//! keeps the switches the user set and a service running as SYSTEM at the login
//! screen reads the same copy as the user's window. The server reads the same
//! copy the window writes; every mutation goes through [`update`] and is saved
//! at once.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_RECENT: usize = 50;
/// PBKDF2 work factor. A single SHA-256 is far too cheap to guess offline.
const PBKDF2_ITERATIONS: u32 = 210_000;

/// One controller session that ended, newest first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RecentConnection {
    /// Name the controller announced in its Hello.
    pub name: String,
    /// Remote address the session came from.
    pub peer: String,
    /// Unix time the session started.
    pub started_unix: u64,
    /// Session length in seconds.
    pub duration_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// When false, every incoming controller is closed with 403.
    pub allow_remote_control: bool,
    /// When false, file list/read/upload requests are refused.
    pub allow_file_transfer: bool,
    /// Additional authenticated connections join view-only instead of taking
    /// over from the active controller.
    pub multi_viewer: bool,
    /// Lock the PC when a controller session ends.
    pub auto_lock: bool,
    /// When false, shutdown/restart/sleep requests are refused.
    pub allow_power_control: bool,
    /// Keep the PC awake while the host is running.
    pub prevent_sleep: bool,
    /// Closing the window keeps the host running in the notification area.
    pub close_to_tray: bool,
    /// Folder where files sent from a controller are written. Empty keeps the
    /// path the controller asked for.
    pub download_dir: String,
    /// Publish the wake address so a phone can start this PC from off.
    pub allow_remote_boot: bool,
    /// PBKDF2 hash (`pbkdf2$iters$salt$hash`); empty means no password.
    /// Legacy `sha256$salt$hash` values are still accepted.
    pub password_hash: String,
    /// Window language: `auto` follows Windows, `en` and `fr` pin one.
    pub language: String,
    /// Name this PC announces on the LAN and the account. Empty uses the
    /// Windows computer name.
    pub device_name: String,
    /// Automatic update mode: `auto`, `notify` or `off`.
    pub update_mode: String,
    /// Recent sessions, newest first.
    pub recent: Vec<RecentConnection>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            allow_remote_control: true,
            allow_file_transfer: true,
            multi_viewer: false,
            auto_lock: false,
            allow_power_control: true,
            prevent_sleep: true,
            close_to_tray: true,
            download_dir: String::new(),
            allow_remote_boot: true,
            password_hash: String::new(),
            language: "auto".to_string(),
            device_name: String::new(),
            update_mode: "auto".to_string(),
            recent: Vec::new(),
        }
    }
}

static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();

fn cell() -> &'static Mutex<Settings> {
    SETTINGS.get_or_init(|| Mutex::new(load_from_disk()))
}

/// Where the settings file lives. Windows uses PROGRAMDATA so the interactive
/// window and the SYSTEM service share one copy; other platforms fall back to
/// the config directory then the temp directory.
pub fn settings_path() -> PathBuf {
    if let Some(data) = std::env::var_os("PROGRAMDATA") {
        return PathBuf::from(data).join("PlanetDesk").join("settings.json");
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("PlanetDesk").join("settings.json")
}

/// The pre-ProgramData location. Read once so upgrading keeps the user's
/// switches and password instead of silently reverting to defaults.
fn legacy_settings_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|base| base.join("PlanetDesk").join("settings.json"))
}

fn read_settings(path: &Path) -> Option<Settings> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&text) {
        Ok(settings) => Some(settings),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "settings unreadable, using defaults");
            None
        }
    }
}

fn load_from_disk() -> Settings {
    let path = settings_path();
    if let Some(settings) = read_settings(&path) {
        return settings;
    }
    if !path.exists() {
        if let Some(legacy) = legacy_settings_path().filter(|p| *p != path) {
            if let Some(settings) = read_settings(&legacy) {
                tracing::info!(path = %path.display(), "migrating settings to ProgramData");
                save(&settings);
                return settings;
            }
        }
    }
    Settings::default()
}

fn save(settings: &Settings) {
    let path = settings_path();
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(settings)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        std::fs::write(&path, text)
    })();
    if let Err(e) = result {
        tracing::warn!(path = %path.display(), error = %e, "settings not saved");
    }
}

/// Reads a copy of the current settings.
pub fn snapshot() -> Settings {
    cell()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| Settings::default())
}

/// Mutates and persists the settings under the lock.
pub fn update(f: impl FnOnce(&mut Settings)) {
    if let Ok(mut guard) = cell().lock() {
        f(&mut guard);
        save(&guard);
    }
}

pub fn remote_control_enabled() -> bool {
    snapshot().allow_remote_control
}

pub fn file_transfer_enabled() -> bool {
    snapshot().allow_file_transfer
}

pub fn multi_viewer_enabled() -> bool {
    snapshot().multi_viewer
}

pub fn auto_lock_enabled() -> bool {
    snapshot().auto_lock
}

pub fn allow_power_control_enabled() -> bool {
    snapshot().allow_power_control
}

pub fn prevent_sleep_enabled() -> bool {
    snapshot().prevent_sleep
}

/// Configured received-files folder, empty when the controller chooses.
pub fn download_dir() -> String {
    snapshot().download_dir.trim().to_string()
}

/// The folder a received file lands in. Empty means the controller's path
/// wins, which is the behaviour from before the setting existed.
pub fn download_dir_path() -> PathBuf {
    let value = download_dir();
    if value.is_empty() {
        PathBuf::new()
    } else {
        PathBuf::from(value)
    }
}

pub fn allow_remote_boot_enabled() -> bool {
    snapshot().allow_remote_boot
}

/// Configured language code: `auto`, `en` or `fr`.
pub fn language() -> String {
    snapshot().language
}

/// Normalizes the update mode, defaulting unknown values to `auto`.
pub fn normalize_update_mode(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "notify" => "notify".to_string(),
        "off" => "off".to_string(),
        _ => "auto".to_string(),
    }
}

/// Configured automatic update mode: `auto`, `notify` or `off`.
pub fn update_mode() -> String {
    normalize_update_mode(&snapshot().update_mode)
}

/// True once a password is configured.
pub fn has_password() -> bool {
    !snapshot().password_hash.is_empty()
}

/// `None` or an empty string removes the password.
pub fn set_password(password: Option<&str>) {
    let hash = match password {
        Some(p) if !p.is_empty() => hash_password(p),
        _ => String::new(),
    };
    update(|s| s.password_hash = hash);
}

/// Checks a controller-supplied password in constant time. No password means
/// every controller may connect (subject to the other switches).
pub fn check_password(candidate: &str) -> bool {
    let stored = snapshot().password_hash;
    if stored.is_empty() {
        return true;
    }
    verify_password(candidate, &stored)
}

/// Records a finished session, newest first, capped at [`MAX_RECENT`].
pub fn record_connection(name: &str, peer: &str, ended: SystemTime, duration: Duration) {
    let ended_unix = ended
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let duration_secs = duration.as_secs();
    let started_unix = ended_unix.saturating_sub(duration_secs);
    let entry = RecentConnection {
        name: name.to_string(),
        peer: peer.to_string(),
        started_unix,
        duration_secs,
    };
    update(|s| {
        s.recent.insert(0, entry);
        s.recent.truncate(MAX_RECENT);
    });
}

fn hash_password(password: &str) -> String {
    use rand::RngCore;
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let digest = derive_pbkdf2(&salt, password, PBKDF2_ITERATIONS);
    format!(
        "pbkdf2${}${}${}",
        PBKDF2_ITERATIONS,
        hex(&salt),
        hex(&digest)
    )
}

fn verify_password(password: &str, stored: &str) -> bool {
    let mut parts = stored.split('$');
    match parts.next() {
        Some("pbkdf2") => {
            let (Some(iters), Some(salt), Some(expected), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return false;
            };
            let (Ok(iters), Ok(salt), Ok(expected)) =
                (iters.parse::<u32>(), unhex(salt), unhex(expected))
            else {
                return false;
            };
            let Some(iters) = NonZeroU32::new(iters) else {
                return false;
            };
            let actual = derive_pbkdf2(&salt, password, iters.get());
            constant_time_eq(&actual, &expected)
        }
        // Hashes written before the PBKDF2 upgrade still let the user in.
        Some("sha256") => {
            let (Some(salt), Some(expected), None) = (parts.next(), parts.next(), parts.next())
            else {
                return false;
            };
            let (Ok(salt), Ok(expected)) = (unhex(salt), unhex(expected)) else {
                return false;
            };
            let actual = derive_sha256(&salt, password);
            constant_time_eq(&actual, &expected)
        }
        _ => false,
    }
}

fn derive_pbkdf2(salt: &[u8], password: &str, iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(iterations).unwrap_or(NonZeroU32::MIN),
        salt,
        password.as_bytes(),
        &mut out,
    );
    out
}

fn derive_sha256(salt: &[u8], password: &str) -> [u8; 32] {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(salt);
    ctx.update(password.as_bytes());
    let digest = ctx.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// Compares equal-length byte slices without an early return.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn unhex(text: &str) -> Result<Vec<u8>, ()> {
    if text.len() % 2 != 0 {
        return Err(());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = hex_value(pair[0])?;
        let lo = hex_value(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Result<u8, ()> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_round_trip_and_reject_wrong_input() {
        let hash = hash_password("correct horse");
        assert!(hash.starts_with("pbkdf2$210000$"));
        assert!(verify_password("correct horse", &hash));
        assert!(!verify_password("correct hors", &hash));
        assert!(!verify_password("", &hash));
        // A fresh salt makes the stored form different every time.
        assert_ne!(hash, hash_password("correct horse"));
    }

    #[test]
    fn malformed_hashes_are_rejected() {
        assert!(!verify_password("x", ""));
        assert!(!verify_password("x", "plaintext"));
        assert!(!verify_password("x", "sha256$zz$x"));
        assert!(!verify_password("x", "sha256$00$00$extra"));
        assert!(!verify_password("x", "pbkdf2$0$00$00"));
        assert!(!verify_password("x", "pbkdf2$210000$zz$00"));
    }

    #[test]
    fn legacy_sha256_hashes_still_verify() {
        let salt = [7u8; 16];
        let legacy = format!(
            "sha256${}${}",
            hex(&salt),
            hex(&derive_sha256(&salt, "old secret"))
        );
        assert!(verify_password("old secret", &legacy));
        assert!(!verify_password("wrong", &legacy));
    }

    #[test]
    fn constant_time_eq_is_exact() {
        assert!(constant_time_eq(b"abcd", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abce"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }

    #[test]
    fn recent_connections_keep_newest_first() {
        let mut settings = Settings::default();
        for i in 0..(MAX_RECENT + 5) {
            settings.recent.insert(
                0,
                RecentConnection {
                    name: format!("device {i}"),
                    peer: "1.2.3.4:1".into(),
                    started_unix: i as u64,
                    duration_secs: 1,
                },
            );
            settings.recent.truncate(MAX_RECENT);
        }
        assert_eq!(settings.recent.len(), MAX_RECENT);
        assert_eq!(
            settings.recent[0].name,
            format!("device {}", MAX_RECENT + 4)
        );
    }

    #[test]
    fn settings_json_is_backward_compatible() {
        let old = r#"{"allow_remote_control":true,"allow_file_transfer":false}"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert!(settings.allow_remote_control);
        assert!(!settings.allow_file_transfer);
        assert!(!settings.auto_lock);
        assert!(settings.allow_power_control);
        assert!(settings.prevent_sleep);
        assert!(settings.close_to_tray);
        assert!(settings.download_dir.is_empty());
        assert!(settings.allow_remote_boot);
        assert!(settings.password_hash.is_empty());
        assert_eq!(settings.language, "auto");
        assert_eq!(settings.update_mode, "auto");
        assert!(settings.recent.is_empty());
    }

    #[test]
    fn update_mode_defaults_to_auto_for_old_files() {
        assert_eq!(Settings::default().update_mode, "auto");
        let old: Settings = serde_json::from_str(r#"{"auto_lock":true}"#).unwrap();
        assert_eq!(old.update_mode, "auto");
    }

    #[test]
    fn update_mode_accepts_only_known_values() {
        assert_eq!(normalize_update_mode("auto"), "auto");
        assert_eq!(normalize_update_mode(" notify "), "notify");
        assert_eq!(normalize_update_mode("OFF"), "off");
        assert_eq!(normalize_update_mode("sometimes"), "auto");
        assert_eq!(normalize_update_mode(""), "auto");
    }

    #[test]
    fn language_defaults_to_auto_for_old_files() {
        assert_eq!(Settings::default().language, "auto");
        let old: Settings = serde_json::from_str(r#"{"auto_lock":true}"#).unwrap();
        assert_eq!(old.language, "auto");
    }

    #[test]
    fn power_control_defaults_on() {
        assert!(Settings::default().allow_power_control);
    }

    #[test]
    fn prevent_sleep_defaults_on_for_old_files() {
        assert!(Settings::default().prevent_sleep);
        let old: Settings = serde_json::from_str(r#"{"auto_lock":true}"#).unwrap();
        assert!(old.prevent_sleep);
    }

    #[test]
    fn close_to_tray_defaults_on_for_old_files() {
        assert!(Settings::default().close_to_tray);
        let old: Settings = serde_json::from_str(r#"{"auto_lock":true}"#).unwrap();
        assert!(old.close_to_tray);
    }

    #[test]
    fn download_dir_defaults_empty_for_old_files() {
        assert!(Settings::default().download_dir.is_empty());
        let old: Settings = serde_json::from_str(r#"{"auto_lock":true}"#).unwrap();
        assert!(old.download_dir.is_empty());
    }

    #[test]
    fn remote_boot_defaults_on_for_old_files() {
        assert!(Settings::default().allow_remote_boot);
        let old: Settings = serde_json::from_str(r#"{"auto_lock":true}"#).unwrap();
        assert!(old.allow_remote_boot);
    }
}
