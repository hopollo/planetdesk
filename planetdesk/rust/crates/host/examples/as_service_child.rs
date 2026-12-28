//! Runs a command the way the service runs the host: as SYSTEM, inside the
//! console session, on the user's desktop. Start it as SYSTEM (session 0).
//!
//!   as_service_child <exe> [args...]

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::*;
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows::Win32::System::Threading::*;

    let mut command: Vec<u16> = std::env::args()
        .skip(1)
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(" ")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
        for name in [
            w!("SeTcbPrivilege"),
            w!("SeAssignPrimaryTokenPrivilege"),
            w!("SeIncreaseQuotaPrivilege"),
        ] {
            let mut luid = Default::default();
            LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid)?;
            let on = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            AdjustTokenPrivileges(own, false, Some(&on), 0, None, None)?;
        }
        let mut token = HANDLE::default();
        DuplicateTokenEx(
            own,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        )?;
        let session = WTSGetActiveConsoleSessionId();
        SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const _, 4)?;
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            Some(token),
            PCWSTR::null(),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &startup,
            &mut process,
        )?;
        WaitForSingleObject(process.hProcess, 30_000);
        let mut code = 0u32;
        GetExitCodeProcess(process.hProcess, &mut code)?;
        println!("child exit code {code:#x}");
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
