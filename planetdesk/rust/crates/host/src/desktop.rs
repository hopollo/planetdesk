//! Which desktop the capture and input threads talk to.
//!
//! Normally that is `winsta0\default`, the user's desktop. At the logon screen,
//! on the lock screen and at a UAC prompt Windows switches the *input desktop*
//! to `winlogon` on a separate, tighter window station. A thread that never
//! attaches keeps seeing the desktop it started on, so capture returns a black
//! frame and injected input goes nowhere.
//!
//! A host running as LocalSystem is allowed on the secure desktop, so before
//! every capture and input batch it re-opens the current input desktop and
#![allow(dead_code)]
//! attaches the calling thread to it. Everything here is best effort: a normal
//! user process cannot open the secure desktop, and that is not an error.

#[cfg(windows)]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
        DESKTOP_ENUMERATE, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS, HDESK,
        UOI_NAME,
    };

    /// Read/write so SendInput lands on it, journal playback because Windows
    /// silently drops injected input on a thread whose desktop handle lacks it,
    /// switch so the thread can follow the input desktop, enumerate for the name.
    const DESKTOP_JOURNALPLAYBACK: u32 = 0x0020;
    const DESKTOP_CREATEWINDOW: u32 = 0x0002;
    const DESKTOP_HOOKCONTROL: u32 = 0x0008;
    fn input_desktop_access() -> windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS {
        windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS(
            DESKTOP_READOBJECTS.0
                | DESKTOP_WRITEOBJECTS.0
                | DESKTOP_SWITCHDESKTOP.0
                | DESKTOP_ENUMERATE.0
                | DESKTOP_JOURNALPLAYBACK
                | DESKTOP_CREATEWINDOW
                | DESKTOP_HOOKCONTROL,
        )
    }

    thread_local! {
        /// Desktop the calling thread is attached to, as a raw handle address.
        static ATTACHED: Cell<isize> = Cell::new(0);
        static ATTACHED_NAME: RefCell<Option<String>> = RefCell::new(None);
    }

    fn desktop_name(desktop: HDESK) -> Option<String> {
        let mut buffer = [0u16; 128];
        let mut needed = 0u32;
        unsafe {
            GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_NAME,
                Some(buffer.as_mut_ptr() as *mut c_void),
                (buffer.len() * 2) as u32,
                Some(&mut needed),
            )
        }
        .ok()?;
        let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..len]))
    }

    /// True on the lock screen, at logon and at a UAC prompt. A normal user
    /// process cannot open that desktop at all, which means the same thing.
    pub fn on_secure_desktop() -> bool {
        let Ok(desktop) = (unsafe {
            OpenInputDesktop(
                windows::Win32::System::StationsAndDesktops::DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_READOBJECTS,
            )
        }) else {
            return true;
        };
        let name = desktop_name(desktop);
        unsafe {
            let _ = CloseDesktop(desktop);
        }
        name.is_some_and(|n| !n.eq_ignore_ascii_case("default"))
    }

    /// Attaches the calling thread to the current input desktop.
    ///
    /// Returns true when the thread is on the input desktop (already or after
    /// switching). Never fatal: the caller keeps using the desktop it has.
    pub fn attach_input_desktop() -> bool {
        let access = input_desktop_access();
        let Ok(desktop) = (unsafe {
            OpenInputDesktop(
                windows::Win32::System::StationsAndDesktops::DESKTOP_CONTROL_FLAGS(0),
                false,
                access,
            )
        }) else {
            // Called at input rate on the secure desktop too, where this fails
            // every time: keep it at trace so the log stays readable.
            tracing::trace!("cannot open the input desktop");
            return false;
        };

        let name = desktop_name(desktop);
        // Always switch, even when the name looks unchanged: the lock screen and
        // a UAC prompt are both called "Winlogon" but are different desktops.
        match unsafe { SetThreadDesktop(desktop) } {
            Ok(()) => {
                let previous = ATTACHED.with(|slot| slot.replace(desktop.0 as isize));
                let changed =
                    ATTACHED_NAME.with(|slot| slot.borrow().as_deref() != name.as_deref());
                ATTACHED_NAME.with(|slot| *slot.borrow_mut() = name.clone());
                if previous != 0 {
                    // The thread no longer uses the old desktop, so its handle
                    // can go. The desktop itself lives while the thread does.
                    unsafe {
                        let _ = CloseDesktop(HDESK(previous as *mut c_void));
                    }
                }
                if changed {
                    tracing::info!(
                        desktop = name.as_deref().unwrap_or("?"),
                        "attached to the input desktop"
                    );
                }
                true
            }
            Err(e) => {
                unsafe {
                    let _ = CloseDesktop(desktop);
                }
                let wanted_new =
                    ATTACHED_NAME.with(|slot| slot.borrow().as_deref() != name.as_deref());
                if wanted_new {
                    tracing::warn!(
                        error = %e,
                        desktop = name.as_deref().unwrap_or("?"),
                        "cannot attach to the input desktop"
                    );
                } else {
                    tracing::trace!(error = %e, "SetThreadDesktop failed");
                }
                false
            }
        }
    }

    /// Profile of the user whose desktop a SYSTEM host serves.
    ///
    /// The service host runs with SYSTEM's own, empty profile. The pairing
    /// settings, the trusted devices and the account session belong to whoever
    /// used the machine last, so as SYSTEM we borrow that profile's data
    /// directory instead of starting from scratch after every reboot.
    pub fn active_profile() -> Option<std::path::PathBuf> {
        static CACHE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        CACHE.get_or_init(compute_active_profile).clone()
    }

    fn compute_active_profile() -> Option<std::path::PathBuf> {
        if !super::is_system() {
            return None;
        }
        let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
        for profile in profile_dirs() {
            for marker in [
                ["AppData", "Roaming", "PlanetDesk", "account.json"].as_slice(),
                ["AppData", "Local", "PlanetDesk", "settings.json"].as_slice(),
            ] {
                let mut path = profile.clone();
                for part in marker {
                    path.push(part);
                }
                let Ok(written) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
                    continue;
                };
                if best.as_ref().map_or(true, |(newest, _)| written > *newest) {
                    best = Some((written, profile.clone()));
                }
            }
        }
        best.map(|(_, profile)| profile)
    }

    /// Local profiles from `HKLM\...\ProfileList`.
    fn profile_dirs() -> Vec<std::path::PathBuf> {
        use windows::core::{PCWSTR, PWSTR};
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
            KEY_READ, REG_EXPAND_SZ, REG_VALUE_TYPE,
        };

        const PROFILE_LIST: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList";

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(Some(0)).collect()
        }

        let mut dirs = Vec::new();
        let mut root = HKEY::default();
        let subkey = wide(PROFILE_LIST);
        if unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(subkey.as_ptr()),
                None,
                KEY_READ,
                &mut root,
            )
        } != ERROR_SUCCESS
        {
            return dirs;
        }

        let value = wide("ProfileImagePath");
        let mut index = 0;
        loop {
            let mut name = [0u16; 256];
            let mut name_len = name.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    root,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status != ERROR_SUCCESS {
                break;
            }
            index += 1;

            let mut key = HKEY::default();
            if unsafe { RegOpenKeyExW(root, PCWSTR(name.as_ptr()), None, KEY_READ, &mut key) }
                != ERROR_SUCCESS
            {
                continue;
            }
            let mut data = [0u8; 1024];
            let mut len = data.len() as u32;
            let mut kind = REG_VALUE_TYPE(0);
            let status = unsafe {
                RegQueryValueExW(
                    key,
                    PCWSTR(value.as_ptr()),
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            unsafe {
                let _ = RegCloseKey(key);
            }
            if status != ERROR_SUCCESS {
                continue;
            }

            let units: Vec<u16> = data[..len as usize]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|unit| *unit != 0)
                .collect();
            let mut path = String::from_utf16_lossy(&units);
            if kind == REG_EXPAND_SZ {
                // Usually `%SystemDrive%\Users\<name>`.
                let mut expanded = [0u16; 512];
                let source = wide(&path);
                let written = unsafe {
                    ExpandEnvironmentStringsW(PCWSTR(source.as_ptr()), Some(&mut expanded))
                };
                if written > 0 && written as usize <= expanded.len() {
                    path = String::from_utf16_lossy(&expanded[..written as usize - 1]);
                }
            }
            if !path.is_empty() {
                dirs.push(std::path::PathBuf::from(path));
            }
        }
        unsafe {
            let _ = RegCloseKey(root);
        }
        dirs
    }
}

#[cfg(windows)]
pub use imp::{active_profile, attach_input_desktop, on_secure_desktop};

/// True when this process runs as LocalSystem (the service-supervised host).
#[cfg(windows)]
pub fn is_system() -> bool {
    use std::ffi::c_void;

    use windows::core::BOOL;
    use windows::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, WinLocalSystemSid, PSID, SECURITY_MAX_SID_SIZE,
    };

    let mut sid_buffer = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = sid_buffer.len() as u32;
    let sid = PSID(sid_buffer.as_mut_ptr() as *mut c_void);
    if unsafe { CreateWellKnownSid(WinLocalSystemSid, None, Some(sid), &mut size) }.is_err() {
        return false;
    }
    let mut member = BOOL(0);
    if unsafe { CheckTokenMembership(None, sid, &mut member) }.is_err() {
        return false;
    }
    member.as_bool()
}

#[cfg(not(windows))]
pub fn attach_input_desktop() -> bool {
    false
}

/// Enables the privileges needed to launch a process as another account.
///
/// LocalSystem holds `SeTcbPrivilege`, `SeAssignPrimaryTokenPrivilege` and
/// `SeIncreaseQuotaPrivilege` but starts with them disabled. Fetching the
/// console user's token (`WTSQueryUserToken`) needs the first, and starting a
/// process with it (`CreateProcessAsUser`) needs the other two.
///
/// Best effort: a normal user host simply cannot enable them, and none of the
/// code below runs there.
#[cfg(windows)]
fn enable_launch_privileges() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, SetLastError, ERROR_NOT_ALL_ASSIGNED, ERROR_SUCCESS, HANDLE,
    };
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = HANDLE::default();
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    }
    .is_err()
    {
        return false;
    }

    let mut all = true;
    for name in [
        windows::core::w!("SeTcbPrivilege"),
        windows::core::w!("SeAssignPrimaryTokenPrivilege"),
        windows::core::w!("SeIncreaseQuotaPrivilege"),
    ] {
        let mut luid = Default::default();
        if unsafe { LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid) }.is_err() {
            all = false;
            continue;
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // AdjustTokenPrivileges reports success even when a privilege was not
        // held, so the error code is the only reliable signal.
        unsafe { SetLastError(ERROR_SUCCESS) };
        let adjusted =
            unsafe { AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None) };
        if adjusted.is_err() || unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
            all = false;
        }
    }
    unsafe {
        let _ = CloseHandle(token);
    }
    all
}

/// The user signed in at the console, and the environment a child of theirs
/// should inherit.
///
/// A host installed as a service runs as LocalSystem, so anything the remote
/// controller or the local tray starts must be launched *as the console user*
/// instead: a browser or shell running as SYSTEM is a privilege escalation.
#[cfg(windows)]
pub struct ConsoleUser {
    pub token: windows::Win32::Foundation::HANDLE,
    /// `CreateEnvironmentBlock` output, null when it could not be built.
    pub environment: *mut std::ffi::c_void,
}

#[cfg(windows)]
impl Drop for ConsoleUser {
    fn drop(&mut self) {
        use windows::Win32::System::Environment::DestroyEnvironmentBlock;

        unsafe {
            if !self.environment.is_null() {
                let _ = DestroyEnvironmentBlock(self.environment);
            }
            let _ = windows::Win32::Foundation::CloseHandle(self.token);
        }
    }
}

/// Fetches the console user's token. Fails before anyone signs in: there is no
/// user to be, and running as SYSTEM instead is exactly what we refuse.
#[cfg(windows)]
pub fn console_user() -> Result<ConsoleUser, String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Environment::CreateEnvironmentBlock;
    use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};

    enable_launch_privileges();

    let session = unsafe { WTSGetActiveConsoleSessionId() };
    let mut token = HANDLE::default();
    if session == u32::MAX
        || unsafe { WTSQueryUserToken(session, &mut token) }.is_err()
        || token.is_invalid()
    {
        return Err("nobody is signed in at the console".to_string());
    }

    // Without this the child starts with SYSTEM's paths and profile.
    let mut environment = std::ptr::null_mut();
    if unsafe { CreateEnvironmentBlock(&mut environment, Some(token), false) }.is_err() {
        environment = std::ptr::null_mut();
    }

    Ok(ConsoleUser { token, environment })
}

/// Starts `exe args` as the console user on their interactive desktop, without
/// waiting for it. Used for the sign-in browser page.
#[cfg(windows)]
pub fn launch_as_console_user(exe: &str, args: &[&str]) -> Result<(), String> {
    let process = create_as_console_user(exe, args, None)?;
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(process);
    }
    Ok(())
}

/// A process of the console user, killed when this is dropped.
#[cfg(windows)]
pub struct PipedChild {
    pub process: windows::Win32::Foundation::HANDLE,
    pub stdin: std::fs::File,
    pub stdout: Option<std::fs::File>,
}

// SAFETY: a process handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for PipedChild {}

#[cfg(windows)]
impl Drop for PipedChild {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::TerminateProcess(self.process, 0);
            let _ = windows::Win32::Foundation::CloseHandle(self.process);
        }
    }
}

/// Like `launch_as_console_user`, windowless and with its stdin and stdout.
#[cfg(windows)]
pub fn pipe_as_console_user(exe: &str, args: &[&str]) -> Result<PipedChild, String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
    use windows::Win32::System::Pipes::CreatePipe;

    let pipe = || -> Result<(std::fs::File, std::fs::File), String> {
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        unsafe {
            CreatePipe(&mut read, &mut write, None, 0).map_err(|e| format!("CreatePipe: {e}"))?;
            Ok((
                std::fs::File::from_raw_handle(read.0),
                std::fs::File::from_raw_handle(write.0),
            ))
        }
    };
    let (their_in, stdin) = pipe()?;
    let (stdout, their_out) = pipe()?;
    let theirs = [
        HANDLE(their_in.as_raw_handle()),
        HANDLE(their_out.as_raw_handle()),
    ];
    for handle in theirs {
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }
            .map_err(|e| format!("SetHandleInformation: {e}"))?;
    }
    let process = create_as_console_user(exe, args, Some(&theirs))?;
    Ok(PipedChild {
        process,
        stdin,
        stdout: Some(stdout),
    })
}

/// Returns the process handle. `stdio` is stdin and stdout, both inheritable.
#[cfg(windows)]
fn create_as_console_user(
    exe: &str,
    args: &[&str],
    stdio: Option<&[windows::Win32::Foundation::HANDLE; 2]>,
) -> Result<windows::Win32::Foundation::HANDLE, String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
        UpdateProcThreadAttribute, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
        EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    let user = console_user()?;

    let mut command = String::with_capacity(exe.len() + 16);
    command.push('"');
    command.push_str(&exe.replace('"', ""));
    command.push('"');
    for arg in args {
        command.push_str(" \"");
        command.push_str(&arg.replace('"', ""));
        command.push('"');
    }
    let mut command: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();

    let mut desktop: Vec<u16> = "winsta0\\default"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.lpDesktop = PWSTR(desktop.as_mut_ptr());
    let mut flags = CREATE_UNICODE_ENVIRONMENT;

    // The child inherits these two handles and no other: the rest of this
    // process belongs to SYSTEM. Usize elements keep the list aligned.
    let mut attributes: Vec<usize> = Vec::new();
    if let Some(stdio) = stdio {
        si.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdio[0];
        si.StartupInfo.hStdOutput = stdio[1];
        let mut size = 0usize;
        unsafe {
            // The first call only reports the size, as an error.
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            attributes.resize(size.div_ceil(std::mem::size_of::<usize>()), 0);
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(attributes.as_mut_ptr() as *mut _);
            InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)
                .map_err(|e| format!("InitializeProcThreadAttributeList: {e}"))?;
            si.lpAttributeList = list;
            if let Err(e) = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(stdio.as_ptr() as *const _),
                std::mem::size_of_val(stdio),
                None,
                None,
            ) {
                DeleteProcThreadAttributeList(list);
                return Err(format!("UpdateProcThreadAttribute: {e}"));
            }
        }
        flags |= EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW;
    }

    let mut pi = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessAsUserW(
            Some(user.token),
            windows::core::PCWSTR::null(),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            stdio.is_some(),
            flags,
            Some(user.environment as *const _),
            windows::core::PCWSTR::null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if stdio.is_some() {
        unsafe { DeleteProcThreadAttributeList(si.lpAttributeList) };
    }
    if let Err(e) = created {
        return Err(format!("CreateProcessAsUserW ({exe}): {e:?}"));
    }
    unsafe {
        let _ = CloseHandle(pi.hThread);
    }
    Ok(pi.hProcess)
}

#[cfg(not(windows))]
pub fn is_system() -> bool {
    false
}

#[cfg(not(windows))]
pub fn active_profile() -> Option<std::path::PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    /// Ignored: needs a session with a real desktop, and switching the hostile
    /// CI agent's thread desktop is not something to do silently.
    /// Run with `cargo test -p planetdesk-host -- --ignored` on a desktop.
    #[test]
    #[ignore = "needs an interactive desktop"]
    #[cfg(windows)]
    fn attaches_to_the_input_desktop() {
        assert!(super::attach_input_desktop());
        assert!(!super::is_system());
    }
}
