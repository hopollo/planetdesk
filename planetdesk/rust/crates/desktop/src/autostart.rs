//! Start-with-Windows for the controller.
//!
//! The service keeps the capture body alive, but the tray and the window are
//! per-user, so the controller needs its own Run entry. HKCU needs no admin
//! rights and disappears cleanly when the user removes it.

use anyhow::{Context, Result};
use windows::core::HSTRING;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "PlanetDesk";

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open(write: bool) -> Result<Key> {
    open_in(HKEY_CURRENT_USER, write)
}

fn open_in(root: HKEY, write: bool) -> Result<Key> {
    let mut key = HKEY::default();
    let access = if write {
        KEY_READ | KEY_SET_VALUE
    } else {
        KEY_READ
    };
    unsafe {
        RegOpenKeyExW(
            root,
            &HSTRING::from(RUN_KEY),
            Some(0),
            access,
            &mut key,
        )
        .ok()
        .context("cannot open the Run key")?;
    }
    Ok(Key(key))
}

fn command() -> Result<String> {
    let exe = std::env::current_exe().context("cannot find the executable path")?;
    Ok(format!("\"{}\" --minimized", exe.display()))
}

/// True when a Run entry (per-user, or the machine-wide one the installer
/// writes) points at this executable.
pub fn enabled() -> bool {
    entry_matches(HKEY_CURRENT_USER) || entry_matches(HKEY_LOCAL_MACHINE)
}

fn entry_matches(root: HKEY) -> bool {
    let Some(stored) = read_value(root) else {
        return false;
    };
    match command() {
        Ok(expected) => {
            let have = stored.split('"').nth(1).unwrap_or("").to_ascii_lowercase();
            let want = expected
                .split('"')
                .nth(1)
                .unwrap_or("")
                .to_ascii_lowercase();
            !have.is_empty() && have == want
        }
        Err(_) => !stored.is_empty(),
    }
}

fn read_value(root: HKEY) -> Option<String> {
    let guard = open_in(root, false).ok()?;
    let key = guard.0;
    let name = HSTRING::from(VALUE_NAME);
    let mut size: u32 = 0;
    let status =
        unsafe { RegQueryValueExW(key, &name, None, None, None, Some(&mut size as *mut u32)) };
    if status == ERROR_FILE_NOT_FOUND || size == 0 {
        return None;
    }
    let mut buffer = vec![0u8; size as usize + 2];
    let mut kind = Default::default();
    let status = unsafe {
        RegQueryValueExW(
            key,
            &name,
            None,
            Some(&mut kind as *mut _),
            Some(buffer.as_mut_ptr()),
            Some(&mut size as *mut u32),
        )
    };
    if status.is_err() {
        return None;
    }
    let units: Vec<u16> = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Adds or removes the Run entry.
pub fn set(enabled: bool) -> Result<()> {
    let guard = open(true)?;
    let key = guard.0;
    let name = HSTRING::from(VALUE_NAME);
    if !enabled {
        // The installer's HKLM entry needs admin to remove; best effort.
        if entry_matches(HKEY_LOCAL_MACHINE) {
            if let Ok(hklm) = open_in(HKEY_LOCAL_MACHINE, true) {
                let _ = unsafe { RegDeleteValueW(hklm.0, &name) };
            }
        }
        let status = unsafe { RegDeleteValueW(key, &name) };
        if status.is_err() && status != ERROR_FILE_NOT_FOUND {
            return Err(anyhow::anyhow!("cannot remove the Run entry: {status:?}"));
        }
        return Ok(());
    }
    let command = command()?;
    let wide: Vec<u16> = command.encode_utf16().chain([0]).collect();
    unsafe {
        let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
        RegSetValueExW(key, &name, Some(0), REG_SZ, Some(bytes))
            .ok()
            .context("cannot write the Run entry")?;
    }
    Ok(())
}

fn marker_path() -> std::path::PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("APPDATA"))
        .unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(base)
        .join("PlanetDesk")
        .join("controller-autostart.default")
}

/// Start-with-Windows is on unless the user explicitly turned it off (the
/// marker then holds "off"); anything else re-enables it at launch.
pub fn ensure_default() {
    // An older build may have written the per-user entry without
    // --minimized, which opens the window at every boot: rewrite it.
    if entry_matches(HKEY_CURRENT_USER)
        && read_value(HKEY_CURRENT_USER).is_some_and(|v| !v.contains("--minimized"))
    {
        tracing::info!("fixing the start-with-Windows entry to start in the tray");
        let _ = set(true);
    }
    let marker = marker_path();
    if std::fs::read_to_string(&marker).is_ok_and(|s| s.trim() == "off") || enabled() {
        return;
    }
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = set(true) {
        tracing::warn!(error = %e, "could not enable start-with-Windows by default");
        return;
    }
    let _ = std::fs::write(&marker, b"on\n");
}

pub fn toggle() -> bool {
    let next = !enabled();
    match set(next) {
        Ok(()) => {
            let marker = marker_path();
            if let Some(dir) = marker.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&marker, if next { "on\n" } else { "off\n" });
            next
        }
        Err(e) => {
            tracing::warn!(error = %e, "autostart toggle failed");
            enabled()
        }
    }
}
