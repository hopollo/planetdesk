//! Windows service mode for the host.
//!
//! The host is normally started from the Run key in the user's session. That
//! cannot cover every case: the machine may sit at the logon screen, the user
//! may switch sessions, or the host may crash while nobody is looking. This
//! module adds a LocalSystem service that keeps exactly one host running in the
//! user's active session and puts it back after a crash, logon or session
//! switch.
//!
//! The service itself never captures the screen: SYSTEM lives in session 0,
//! which has no interactive desktop. It only supervises a `--service-session`
//! child that it launches in the console session with a duplicate of its own
//! SYSTEM token via `CreateProcessAsUser`. Running the child as SYSTEM is what
//! lets it open the secure desktop (`winsta0\winlogon`) for the logon screen,
//! the lock screen and UAC prompts; a user token cannot.
//!
//! Command line:
//!   planetdesk-host --install-service     register + start the service
//!   planetdesk-host --uninstall-service   stop + delete the service
//!   planetdesk-host --service             SCM entry point (not for humans)
//!   planetdesk-host --service-session     host body launched by the service

use anyhow::{Context, Result};
use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_NOT_ALL_ASSIGNED, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_EXISTS, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, LookupPrivilegeValueW, SecurityImpersonation,
    SetTokenInformation, TokenPrimary, TokenSessionId, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ALL_ACCESS, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::RemoteDesktop::{
    WTSActive, WTSDisconnected, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSQueryUserToken, WTS_CURRENT_SERVER_HANDLE,
    WTS_SESSION_INFOW,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
    ResetEvent, SetEvent, TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
};

use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

/// Short SCM name. Kept free of spaces so `sc` and netsh stay easy to script.
pub const SERVICE_NAME: &str = "PlanetDeskHost";
const SERVICE_DISPLAY_NAME: &str = "PlanetDesk Host";
const SERVICE_DESCRIPTION: &str =
    "Keeps the PlanetDesk remote desktop host running in the active user session.";
const SERVICE_LOG: &str = "service.log";

windows_service::define_windows_service!(ffi_service_main, service_main);

/// `planetdesk-host --install-service`
pub fn install() -> Result<()> {
    let exe = std::env::current_exe().context("cannot find the executable path")?;
    let manager = ServiceManager::local_computer(
        None::<&OsStr>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context("cannot open the service manager")?;

    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec![OsString::from("--service")],
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    };

    let service = match manager.create_service(
        &info,
        ServiceAccess::QUERY_STATUS
            | ServiceAccess::START
            | ServiceAccess::STOP
            | ServiceAccess::CHANGE_CONFIG
            | ServiceAccess::DELETE,
    ) {
        Ok(service) => service,
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_SERVICE_EXISTS.0 as i32) =>
        {
            // ERROR_SERVICE_EXISTS: reinstall over an existing one, but never
            // leave two copies pointing at different binaries.
            let service = manager
                .open_service(
                    SERVICE_NAME,
                    ServiceAccess::QUERY_STATUS
                        | ServiceAccess::START
                        | ServiceAccess::STOP
                        | ServiceAccess::CHANGE_CONFIG
                        | ServiceAccess::DELETE,
                )
                .context("cannot open the existing service")?;
            if service.query_status()?.current_state != ServiceState::Stopped {
                let _ = service.stop();
                wait_for_stopped(&service);
            }
            service
                .change_config(&info)
                .context("cannot update the existing service")?;
            service
        }
        Err(e) => return Err(e).context("cannot create the service"),
    };

    let _ = service.set_description(SERVICE_DESCRIPTION);
    // Belt and braces: the service restarts its child itself, but if the
    // service process itself dies the SCM should bring it back too.
    let _ = service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(15),
            },
        ]),
    });
    let _ = service.set_failure_actions_on_non_crash_failures(true);

    if service.query_status()?.current_state == ServiceState::Stopped {
        service
            .start::<&OsStr>(&[])
            .context("cannot start the service")?;
    }

    println!("{SERVICE_DISPLAY_NAME} installed and started.");
    println!(
        "It launches \"{}\" in the active user session.",
        exe.display()
    );
    Ok(())
}

/// `planetdesk-host --uninstall-service`
pub fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&OsStr>, ServiceManagerAccess::CONNECT)
        .context("cannot open the service manager")?;

    let service = match manager.open_service(
        SERVICE_NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    ) {
        Ok(service) => service,
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST.0 as i32) =>
        {
            println!("{SERVICE_DISPLAY_NAME} is not installed.");
            return Ok(());
        }
        Err(e) => return Err(e).context("cannot open the service"),
    };

    if service.query_status()?.current_state != ServiceState::Stopped {
        let _ = service.stop();
        wait_for_stopped(&service);
    }
    service.delete().context("cannot delete the service")?;
    println!("{SERVICE_DISPLAY_NAME} stopped and removed.");
    Ok(())
}

/// `planetdesk-host --service`: called by the service control manager.
pub fn run() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("cannot start the service dispatcher")
}

fn wait_for_stopped(service: &windows_service::service::Service) {
    for _ in 0..50 {
        if let Ok(status) = service.query_status() {
            if status.current_state == ServiceState::Stopped {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(e) = run_service() {
        service_log(&format!("service stopped with error: {e:#}"));
    }
}

struct Control {
    stop: AtomicBool,
    // HANDLE is a raw pointer in windows 0.62 and raw pointers are not Send,
    // so keep the address as an integer while the control handler holds the
    // event through an Arc.
    stop_event: usize,
    session_event: usize,
}

fn run_service() -> Result<()> {
    let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .context("cannot create the stop event")?;
    let session_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .context("cannot create the session event")?;

    let control = Arc::new(Control {
        stop: AtomicBool::new(false),
        stop_event: stop_event.0 as usize,
        session_event: session_event.0 as usize,
    });

    let handler_control = Arc::clone(&control);
    let status_handle = service_control_handler::register(SERVICE_NAME, move |event| {
        match event {
            ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
                handler_control.stop.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = SetEvent(event_handle(handler_control.stop_event));
                }
            }
            ServiceControl::SessionChange(_) => unsafe {
                let _ = SetEvent(event_handle(handler_control.session_event));
            },
            ServiceControl::Interrogate => {}
            _ => {}
        }
        ServiceControlHandlerResult::NoError
    })
    .context("cannot register the service control handler")?;

    let running = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP
            | ServiceControlAccept::SHUTDOWN
            | ServiceControlAccept::SESSION_CHANGE,
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 0,
        wait_hint: Duration::from_secs(0),
        process_id: None,
    };
    status_handle
        .set_service_status(running)
        .context("cannot report the running state")?;
    service_log("service running as LocalSystem");

    // The session lookup asks for a user token too, so these must be on before
    // the first call to active_session_id().
    enable_host_privileges();
    let result = supervise(&control);

    let stopping = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::StopPending,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 1,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    };
    let _ = status_handle.set_service_status(stopping);

    let stopped = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 0,
        wait_hint: Duration::from_secs(0),
        process_id: None,
    };
    let _ = status_handle.set_service_status(stopped);
    unsafe {
        let _ = CloseHandle(stop_event);
        let _ = CloseHandle(session_event);
    }
    result
}

struct Child {
    process: HANDLE,
    pid: u32,
    session: u32,
    started: Instant,
    /// Started before anyone signed in: it runs on `winlogon` with no UI, so it
    /// is replaced once a user appears.
    secure_only: bool,
}

fn supervise(control: &Control) -> Result<()> {
    let exe = std::env::current_exe().context("cannot find the executable path")?;
    let mut child: Option<Child> = None;
    let mut backoff = Duration::from_secs(1);

    while !control.stop.load(Ordering::SeqCst) {
        if let Some(current) = child.as_ref() {
            let handles = [
                event_handle(control.stop_event),
                event_handle(control.session_event),
                current.process,
            ];
            // A pre-logon host is re-checked every 2 s too: the logon event
            // can arrive before the user token exists, and missing it would
            // leave a host with no UI (and a frozen picture) until the next
            // session event.
            let timeout = if current.secure_only { 2_000 } else { INFINITE };
            let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
            match wait.0 {
                w if w == WAIT_OBJECT_0.0 => continue,
                w if w == WAIT_OBJECT_0.0 + 1 => {
                    unsafe {
                        let _ = ResetEvent(event_handle(control.session_event));
                    }
                    let target = target_session();
                    // No active session (logon screen, RDP disconnected) is not
                    // a reason to kill the host: the user may reconnect to the
                    // session it is already serving.
                    if let Some(target) = target {
                        if target != current.session {
                            service_log(&format!(
                                "session changed from {} to {target}",
                                current.session
                            ));
                            let old = child.take().expect("child present");
                            stop_child(old);
                        } else if current.secure_only && session_has_user(target) {
                            // Someone signed in. The pre-logon host has no UI, so
                            // replace it with one that shows the tray.
                            service_log("user signed in; restarting the host with its UI");
                            let old = child.take().expect("child present");
                            stop_child(old);
                        }
                    }
                }
                w if w == WAIT_OBJECT_0.0 + 2 => {
                    let session = current.session;
                    let uptime = current.started.elapsed();
                    let mut code = 0u32;
                    let _ = unsafe { GetExitCodeProcess(current.process, &mut code) };
                    unsafe {
                        let _ = CloseHandle(current.process);
                    }
                    child = None;
                    service_log(&format!(
                        "host in session {} exited after {}s (code {code}); restarting",
                        session,
                        uptime.as_secs()
                    ));
                    // A host that dies immediately is probably fighting for a
                    // port or missing something; back off instead of spinning.
                    if uptime < Duration::from_secs(10) {
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    } else {
                        backoff = Duration::from_secs(1);
                    }
                    interruptible_sleep(control, backoff);
                }
                w if w == WAIT_TIMEOUT.0 => {
                    if current.secure_only && session_has_user(current.session) {
                        service_log("user signed in (poll); restarting the host with its UI");
                        let old = child.take().expect("child present");
                        stop_child(old);
                    } else if target_session().is_some_and(|t| t != current.session) {
                        service_log("console moved to another session (poll)");
                        let old = child.take().expect("child present");
                        stop_child(old);
                    }
                }
                other => {
                    service_log(&format!("unexpected wait result {other}"));
                    interruptible_sleep(control, Duration::from_secs(1));
                }
            }
            continue;
        }

        // No child: find the session the console is showing. This is the
        // logged-on user's session, or the logon screen's session when nobody
        // is signed in.
        let Some(session) = target_session() else {
            interruptible_sleep(control, Duration::from_secs(2));
            continue;
        };
        if host_running_in_session(session) {
            // The Run key or a manual launch already provides a host in this
            // session. Monitor instead of starting a second copy that would
            // fight over port 47820.
            interruptible_sleep(control, Duration::from_secs(2));
            continue;
        }

        match spawn_in_session(session, &exe) {
            Ok(new_child) => {
                service_log(&format!(
                    "launched host pid {} in session {session}",
                    new_child.pid
                ));
                child = Some(new_child);
            }
            Err(e) => {
                service_log(&format!("cannot launch host in session {session}: {e:#}"));
                interruptible_sleep(control, backoff);
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }

    if let Some(current) = child.take() {
        stop_child(current);
    }
    Ok(())
}

fn interruptible_sleep(control: &Control, duration: Duration) {
    let handles = [
        event_handle(control.stop_event),
        event_handle(control.session_event),
    ];
    unsafe {
        let _ = WaitForMultipleObjects(
            &handles,
            false,
            duration.as_millis().min(u32::MAX as u128) as u32,
        );
    }
    unsafe {
        let _ = ResetEvent(event_handle(control.session_event));
    }
}

fn event_handle(address: usize) -> HANDLE {
    HANDLE(address as *mut c_void)
}

fn stop_child(child: Child) {
    unsafe {
        let _ = TerminateProcess(child.process, 0);
        let _ = WaitForSingleObject(child.process, 5_000);
        let _ = CloseHandle(child.process);
    }
}

/// First session that is logged on and active, preferring the console.
fn active_session_id() -> Option<u32> {
    let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut count).ok()?;
    }
    if info.is_null() {
        return None;
    }
    let sessions = unsafe { std::slice::from_raw_parts(info, count as usize) };
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    let mut active = None;
    let mut disconnected = None;
    for session in sessions {
        if session.SessionId == 0 {
            continue;
        }
        let is_active = session.State == WTSActive;
        let is_disconnected = session.State == WTSDisconnected;
        if !is_active && !is_disconnected {
            continue;
        }
        // WTSActive also covers a logon screen with no user token. Only pick a
        // session we can actually launch into.
        let mut token = HANDLE::default();
        if unsafe { WTSQueryUserToken(session.SessionId, &mut token) }.is_err() {
            continue;
        }
        unsafe {
            let _ = CloseHandle(token);
        }
        if is_active {
            if session.SessionId == console {
                active = Some(session.SessionId);
                break;
            }
            if active.is_none() {
                active = Some(session.SessionId);
            }
        } else if session.SessionId == console {
            disconnected = Some(session.SessionId);
        } else if disconnected.is_none() {
            disconnected = Some(session.SessionId);
        }
    }
    unsafe {
        WTSFreeMemory(info as *mut c_void);
    }
    // A disconnected session still has a logged-on user; keep serving it so a
    // remote client can reconnect even if the service restarted meanwhile.
    active.or(disconnected)
}

/// Session the console is showing right now.
///
/// Unlike `active_session_id` this does not need a logged-on user: the logon
/// screen also has a console session, and that is exactly where the host has to
/// run so it can open `winsta0\winlogon` before anyone signs in.
fn target_session() -> Option<u32> {
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    if console != u32::MAX && console != 0 {
        return Some(console);
    }
    // No console session (headless/RDP-only box): fall back to a session that
    // has a live user token.
    active_session_id()
}

/// Whether a user token exists in this session. Decides whether the logon UI
/// (`winlogon`) or the user desktop (`default`) is the right starting desktop.
fn session_has_user(session: u32) -> bool {
    let mut token = HANDLE::default();
    let found = unsafe { WTSQueryUserToken(session, &mut token) }.is_ok();
    if found {
        unsafe {
            let _ = CloseHandle(token);
        }
    }
    found
}

/// True when a capture host owns its `Local\PlanetDeskHost` mutex in that
/// session. Matching on the process name is wrong now that the controller
/// window is the same planetdesk.exe: it made the service believe a host was
/// running and never start one.
fn host_running_in_session(session: u32) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> isize;
        fn CloseHandle(handle: isize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let name: Vec<u16> = format!("Session\\{session}\\PlanetDeskHost\0")
        .encode_utf16()
        .collect();
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if handle == 0 {
        return false;
    }
    unsafe {
        CloseHandle(handle);
    }
    true
}


fn spawn_in_session(session: u32, exe: &Path) -> Result<Child> {
    enable_host_privileges();

    // Duplicate our own SYSTEM token. `WTSQueryUserToken` only works once a
    // user is signed in; a SYSTEM copy also covers the logon screen.
    let mut process_token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut process_token) }
        .context("OpenProcessToken failed")?;
    let mut primary = HANDLE::default();
    let duplicated = unsafe {
        DuplicateTokenEx(
            process_token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        )
    };
    unsafe {
        let _ = CloseHandle(process_token);
    }
    duplicated.context("DuplicateTokenEx failed")?;

    // The copy is still in session 0, which has no interactive desktop. Moving
    // it into the console session is what makes the desktops reachable.
    let session_id = session;
    if let Err(e) = unsafe {
        SetTokenInformation(
            primary,
            TokenSessionId,
            &session_id as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        )
    } {
        unsafe {
            let _ = CloseHandle(primary);
        }
        return Err(e).context("SetTokenInformation(TokenSessionId) failed");
    }

    // Start on `winlogon` when nobody is signed in, otherwise on the user's
    // desktop. Either way the host follows the input desktop afterwards.
    let logged_on = session_has_user(session);
    let desktop = if logged_on {
        "winsta0\\default\0"
    } else {
        "winsta0\\winlogon\0"
    };

    let mut application: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut command = OsString::from("\"");
    command.push(exe.as_os_str());
    command.push("\" --service-session");
    if !logged_on {
        // Nobody to show it to yet, and a window on the winlogon desktop would
        // only be in the way. The tray appears once the user signs in.
        command.push(" --console");
    }
    let mut command: Vec<u16> = command.encode_wide().chain(Some(0)).collect();
    let directory = exe.parent().unwrap_or_else(|| Path::new("C:\\"));
    let mut directory: Vec<u16> = directory.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut desktop: Vec<u16> = desktop.encode_utf16().collect();

    let mut startup = STARTUPINFOW::default();
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.lpDesktop = PWSTR(desktop.as_mut_ptr());

    let mut process = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessAsUserW(
            Some(primary),
            PCWSTR(application.as_mut_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR(directory.as_mut_ptr()),
            &startup,
            &mut process,
        )
    };

    unsafe {
        let _ = CloseHandle(primary);
    }
    created.context("CreateProcessAsUser failed")?;
    unsafe {
        let _ = CloseHandle(process.hThread);
    }

    Ok(Child {
        process: process.hProcess,
        pid: process.dwProcessId,
        session,
        started: Instant::now(),
        secure_only: !logged_on,
    })
}

/// LocalSystem holds these but starts with them disabled.
fn enable_host_privileges() {
    for privilege in [
        windows::core::w!("SeTcbPrivilege"),
        windows::core::w!("SeAssignPrimaryTokenPrivilege"),
        windows::core::w!("SeIncreaseQuotaPrivilege"),
    ] {
        if let Err(e) = enable_privilege(privilege) {
            service_log(&format!("could not enable privilege: {e:#}"));
        }
    }
}

fn enable_privilege(name: PCWSTR) -> Result<()> {
    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    }
    .context("OpenProcessToken failed")?;

    let mut luid = Default::default();
    let looked_up = unsafe { LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid) };
    if looked_up.is_err() {
        unsafe {
            let _ = CloseHandle(token);
        }
        return Err(anyhow::anyhow!("LookupPrivilegeValue failed"));
    }

    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    unsafe { SetLastError(ERROR_SUCCESS) };
    let adjusted = unsafe {
        AdjustTokenPrivileges(
            token,
            false,
            Some(&privileges as *const TOKEN_PRIVILEGES),
            0,
            None,
            None,
        )
    };
    let last_error = unsafe { GetLastError() };
    unsafe {
        let _ = CloseHandle(token);
    }
    adjusted.context("AdjustTokenPrivileges failed")?;
    if last_error == ERROR_NOT_ALL_ASSIGNED {
        return Err(anyhow::anyhow!("privilege not held by this account"));
    }
    Ok(())
}

/// Append a line to `%ProgramData%\PlanetDesk\service.log`. A service has no
/// console, and the SCM event log needs registry setup, so a file is the most
/// dependable trail for field support.
fn service_log(message: &str) {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string());
    let path = Path::new(&base).join("PlanetDesk").join(SERVICE_LOG);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{seconds}] {message}\n");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = file.write_all(line.as_bytes());
    }
}
