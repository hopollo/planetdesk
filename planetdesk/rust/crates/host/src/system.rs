//! System actions requested by the controller (lock, show desktop, mute, ...).
//!
//! Power actions (reboot/shutdown/sleep) are destructive. They are enabled by
//! default for account-verified controllers, can be turned off in the host
//! window, and `--allow-power` still forces them on.

use planetdesk_protocol::v1::system_action::Kind;
use std::sync::atomic::{AtomicBool, Ordering};

static ALLOW_POWER: AtomicBool = AtomicBool::new(false);

pub fn set_allow_power(allow: bool) {
    ALLOW_POWER.store(allow, Ordering::Relaxed);
}

pub fn allow_power() -> bool {
    ALLOW_POWER.load(Ordering::Relaxed) || crate::settings::allow_power_control_enabled()
}

/// Keeps the machine awake while `prevent_sleep` is on. Windows ties the
/// execution state to the calling thread, so the flag lives on this long-lived
/// thread rather than being set once at startup.
pub fn start_prevent_sleep() {
    let _ = std::thread::Builder::new()
        .name("pd-keep-awake".into())
        .spawn(|| {
            let mut applied = false;
            loop {
                let want = crate::settings::prevent_sleep_enabled();
                if want != applied {
                    imp::prevent_sleep(want);
                    applied = want;
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
}

/// Wakes the monitor and keeps it on while the calling (capture) thread runs.
pub fn keep_display_on() {
    imp::keep_display_on();
}

/// Returns Err(message) when the action is refused or unsupported.
pub fn dispatch(kind: Kind) -> Result<&'static str, String> {
    match kind {
        Kind::ShowDesktop => {
            imp::chord(&[imp::VK_LWIN], imp::VK_D, "show desktop");
            Ok("show_desktop")
        }
        Kind::ShowWindows => {
            imp::chord(&[imp::VK_LWIN], imp::VK_TAB, "show windows");
            Ok("show_windows")
        }
        Kind::Lock => {
            imp::lock()?;
            Ok("lock")
        }
        Kind::TaskManager => {
            imp::launch("taskmgr.exe")?;
            Ok("task_manager")
        }
        Kind::Mute => {
            imp::volume_mute();
            Ok("mute")
        }
        Kind::Unmute => {
            imp::volume_mute();
            Ok("unmute")
        }
        Kind::Reboot | Kind::Shutdown | Kind::Sleep => {
            if !allow_power() {
                return Err(
                    "power actions are disabled on this host (enable Allow power control)"
                        .to_string(),
                );
            }
            imp::power(kind)?;
            Ok(match kind {
                Kind::Reboot => "reboot",
                Kind::Shutdown => "shutdown",
                _ => "sleep",
            })
        }
        // Unlock needs stored credentials on the host; not implemented yet.
        Kind::Unlock => Err("unlock is not implemented".to_string()),
        Kind::Unspecified => Err("unspecified system action".to_string()),
    }
}

#[cfg(windows)]
mod imp {
    pub const VK_LWIN: u8 = 0x5B;
    pub const VK_TAB: u8 = 0x09;
    pub const VK_D: u8 = 0x44;
    const VK_VOLUME_MUTE: u8 = 0xAD;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
    const MOUSEEVENTF_MOVE: u32 = 0x0001;

    #[allow(non_snake_case)]
    extern "system" {
        fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
        fn mouse_event(flags: u32, dx: i32, dy: i32, data: u32, extra: usize);
        fn LockWorkStation() -> i32;
        fn SetThreadExecutionState(flags: u32) -> u32;
    }

    /// Presses a modifier, taps a key, releases the modifier.
    pub fn chord(modifiers: &[u8], key: u8, _what: &str) {
        unsafe {
            for m in modifiers {
                keybd_event(*m, 0, 0, 0);
            }
            keybd_event(key, 0, 0, 0);
            keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
            for m in modifiers.iter().rev() {
                keybd_event(*m, 0, KEYEVENTF_KEYUP, 0);
            }
        }
    }

    pub fn lock() -> Result<(), String> {
        // SAFETY: LockWorkStation takes no arguments and is thread safe.
        let ok = unsafe { LockWorkStation() } != 0;
        if ok {
            Ok(())
        } else {
            Err("lock failed".to_string())
        }
    }

    pub fn volume_mute() {
        unsafe {
            keybd_event(VK_VOLUME_MUTE, 0, 0, 0);
            keybd_event(VK_VOLUME_MUTE, 0, KEYEVENTF_KEYUP, 0);
        }
    }

    /// Applies or clears the sleep request for the calling thread.
    pub fn prevent_sleep(on: bool) {
        let flags = if on {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: the flag set is a plain bitmask and the call is thread safe.
        unsafe {
            SetThreadExecutionState(flags);
        }
    }

    /// Turns a sleeping monitor back on and keeps it on for as long as the
    /// calling thread lives. Desktop duplication produces no frames while the
    /// display is off, so a viewer would otherwise see nothing until someone
    /// touched the PC. A one-pixel jiggle counts as user input, which is what
    /// actually powers the panel back up; the execution state alone does not.
    pub fn keep_display_on() {
        // SAFETY: plain bitmask / relative move of one pixel and back.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
            mouse_event(MOUSEEVENTF_MOVE, 1, 0, 0, 0);
            mouse_event(MOUSEEVENTF_MOVE, -1, 0, 0, 0);
        }
    }

    pub fn launch(exe: &str) -> Result<(), String> {
        std::process::Command::new(exe)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("cannot start {exe}: {e}"))
    }

    pub fn power(kind: super::Kind) -> Result<(), String> {
        let mut cmd = std::process::Command::new("shutdown");
        match kind {
            super::Kind::Reboot => {
                cmd.args(["/r", "/t", "0"]);
            }
            super::Kind::Shutdown => {
                cmd.args(["/s", "/t", "0"]);
            }
            super::Kind::Sleep => {
                cmd = std::process::Command::new("rundll32.exe");
                cmd.args(["powrprof.dll,SetSuspendState", "0,1,0"]);
            }
            _ => return Err("not a power action".to_string()),
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("power action failed: {e}"))
    }
}

#[cfg(not(windows))]
mod imp {
    pub const VK_LWIN: u8 = 0;
    pub const VK_TAB: u8 = 0;
    pub const VK_D: u8 = 0;

    pub fn chord(_modifiers: &[u8], _key: u8, _what: &str) {}
    pub fn lock() -> Result<(), String> {
        Err("locking is only implemented on Windows".to_string())
    }
    pub fn volume_mute() {}
    pub fn prevent_sleep(_on: bool) {}
    pub fn keep_display_on() {}
    pub fn launch(_exe: &str) -> Result<(), String> {
        Err("launching apps is only implemented on Windows".to_string())
    }
    pub fn power(_kind: super::Kind) -> Result<(), String> {
        Err("power actions are only implemented on Windows".to_string())
    }
}
