//! Local control channel between the PlanetDesk service body and the controller.
//!
//! The service body runs as SYSTEM in the active session; the controller runs
//! as the interactive user. They share a named pipe whose DACL is SYSTEM,
//! Administrators and the interactive user, so another local account cannot
//! read settings or mint assistance codes. Messages are one JSON object per
//! line, which keeps the protocol inspectable with a debugger and avoids a
//! second protobuf schema.
//!
//! The service is the only server. The controller connects, sends one request,
//! reads one response and disconnects, so a crashed UI cannot wedge the host.

use std::io::{self, BufRead, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Default local pipe. A single service per machine owns it.
pub const PIPE_NAME: &str = r"\\.\pipe\PlanetDeskHost";
/// Longest request or response accepted, as a guard against a runaway peer.
const MAX_MESSAGE: usize = 256 * 1024;

/// Settings the controller may read. The password hash never crosses the pipe.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsView {
    pub allow_remote_control: bool,
    pub allow_file_transfer: bool,
    pub multi_viewer: bool,
    pub auto_lock: bool,
    pub allow_power_control: bool,
    pub prevent_sleep: bool,
    pub close_to_tray: bool,
    pub allow_remote_boot: bool,
    pub download_dir: String,
    pub language: String,
    pub has_password: bool,
    /// Automatic update mode: `auto`, `notify` or `off`.
    pub update_mode: String,
}

/// A partial update: `None` keeps the value the service already has.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsPatch {
    pub allow_remote_control: Option<bool>,
    pub allow_file_transfer: Option<bool>,
    pub multi_viewer: Option<bool>,
    pub auto_lock: Option<bool>,
    pub allow_power_control: Option<bool>,
    pub prevent_sleep: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub allow_remote_boot: Option<bool>,
    pub download_dir: Option<String>,
    pub language: Option<String>,
    /// Automatic update mode: `auto`, `notify` or `off`.
    pub update_mode: Option<String>,
    /// Empty string resets to the Windows computer name.
    pub device_name: Option<String>,
}

impl SettingsPatch {
    /// True when every field is `None`, which is never worth sending.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub device_id: String,
    pub host_name: String,
    pub address: String,
    pub version: String,
    pub assist_active: bool,
    pub assist_code: String,
    pub assist_seconds: u64,
    pub settings: SettingsView,
    pub update: UpdateView,
    /// Name of the device in control of this PC, empty when there is none.
    pub controller: String,
    /// Changes with every new controller connection, 0 when there is none.
    pub controller_session: u64,
}

/// Background update state reported by the host service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateView {
    /// `idle`, `checking`, `downloading`, `ready`, `installing` or `error`.
    pub state: String,
    /// Release version being downloaded or installed.
    pub version: String,
    /// Download progress, 0 to 100.
    pub percent: u8,
    /// Error detail when `state` is `error`.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    Status,
    SetSettings {
        patch: SettingsPatch,
    },
    /// `None` or an empty password removes the connection password.
    SetPassword {
        password: Option<String>,
    },
    StartCode,
    StopCode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "response", rename_all = "snake_case")]
pub enum Response {
    Status(Status),
    Ok,
    Error { message: String },
}

impl Response {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error {
            message: message.into(),
        }
    }
}

/// Writes one JSON line and flushes it.
pub fn write_message<W: Write, T: Serialize>(writer: &mut W, message: &T) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, message)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Reads one JSON line, rejecting an unbounded or empty message.
pub fn read_message<R: BufRead, T: DeserializeOwned>(reader: &mut R) -> io::Result<T> {
    let mut line = String::new();
    let read = reader
        .by_ref()
        .take((MAX_MESSAGE + 1) as u64)
        .read_line(&mut line)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "peer closed the pipe",
        ));
    }
    if line.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "pipe message too large",
        ));
    }
    serde_json::from_str(line.trim_end()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Sends one request to the service on the default pipe.
pub fn request(message: &Request) -> anyhow::Result<Response> {
    request_named(PIPE_NAME, message)
}

/// Sends one request to a named pipe. Used by `request` and by tests.
pub fn request_named(pipe: &str, message: &Request) -> anyhow::Result<Response> {
    use std::fs::OpenOptions;
    use std::time::Duration;

    // A busy service is still starting up; retrying briefly covers a logon
    // race without blocking the UI thread for long.
    let mut last = None;
    let mut file = None;
    for _ in 0..5 {
        match OpenOptions::new().read(true).write(true).open(pipe) {
            Ok(opened) => {
                file = Some(opened);
                break;
            }
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    }
    let file = file.ok_or_else(|| {
        last.map(anyhow::Error::from)
            .unwrap_or_else(|| anyhow::anyhow!("cannot open {pipe}"))
    })?;
    let mut reader = std::io::BufReader::new(file.try_clone()?);
    let mut writer = &file;
    write_message(&mut writer, message)?;
    Ok(read_message(&mut reader)?)
}

/// Runs the service side until the process exits. Each accepted connection is
/// handled in order; requests are tiny and infrequent.
#[cfg(windows)]
pub fn serve<H>(handler: H) -> anyhow::Result<()>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    serve_named(PIPE_NAME, handler)
}

/// Same as [`serve`] with an explicit pipe name, so tests do not fight over the
/// real service pipe.
#[cfg(windows)]
pub fn serve_named<H>(pipe: &'static str, handler: H) -> anyhow::Result<()>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    use std::sync::Arc;
    let handler: Arc<dyn Fn(Request) -> Response + Send + Sync> = Arc::new(handler);
    loop {
        if let Err(e) = accept_one(pipe, &handler) {
            tracing::warn!(error = %e, "control pipe connection failed");
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

#[cfg(not(windows))]
pub fn serve<H>(_handler: H) -> anyhow::Result<()>
where
    H: Fn(Request) -> Response + Send + Sync + 'static,
{
    anyhow::bail!("the local control pipe is only implemented on Windows")
}

#[cfg(windows)]
fn accept_one(
    pipe: &'static str,
    handler: &std::sync::Arc<dyn Fn(Request) -> Response + Send + Sync>,
) -> anyhow::Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL,
    };
    use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    // SYSTEM and Administrators get everything; an interactive local user gets
    // read/write so the controller can query and change settings. No network
    // principals are present, and remote pipe clients cannot authenticate as IU.
    const SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)";

    let mut sddl: Vec<u16> = SDDL.encode_utf16().chain([0]).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_mut_ptr()),
            1,
            &mut descriptor,
            None,
        )?
    };
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let mut name: Vec<u16> = pipe.encode_utf16().chain([0]).collect();
    let handle: HANDLE = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_mut_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            MAX_MESSAGE as u32,
            MAX_MESSAGE as u32,
            2000,
            Some(&attributes),
        )
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
    }
    if handle.is_invalid() {
        return Err(anyhow::Error::from(io::Error::last_os_error()));
    }

    if let Err(e) = unsafe { ConnectNamedPipe(handle, None) } {
        // A client can connect between CreateNamedPipe and ConnectNamedPipe,
        // which reports ERROR_PIPE_CONNECTED instead of success.
        if unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(e.into());
        }
    }

    let result = (|| -> anyhow::Result<()> {
        // The DACL admits the INTERACTIVE group, which on a machine that also
        // has RDP sessions includes every interactively logged-on account.
        // Settings and assistance codes belong to the person at this keyboard,
        // so the client must live in the session that owns the console.
        if let Err(e) = check_console_session(handle) {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(e);
        }
        let request: Request = read_line(handle)
            .map_err(anyhow::Error::from)
            .and_then(|line| serde_json::from_slice(&line).map_err(anyhow::Error::from))?;
        let response = handler(request);
        let mut bytes = serde_json::to_vec(&response)?;
        bytes.push(b'\n');
        write_all(handle, &bytes)?;
        Ok(())
    })();

    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

/// True when a pipe client belongs to the session that owns the console.
///
/// `u32::MAX` is what `WTSGetActiveConsoleSessionId` reports when nobody is
/// logged on, and no client session can match it, so the pipe stays shut
/// instead of falling back to "any session".
fn allow_console_session(client: u32, console: u32) -> bool {
    console != u32::MAX && client == console
}

/// Reads the client's session and compares it with the console session.
#[cfg(windows)]
fn check_console_session(handle: windows::Win32::Foundation::HANDLE) -> anyhow::Result<()> {
    use windows::Win32::System::Pipes::GetNamedPipeClientSessionId;
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;

    let mut client = 0u32;
    unsafe { GetNamedPipeClientSessionId(handle, &mut client) }
        .map_err(|e| anyhow::anyhow!("cannot read the pipe client session: {e}"))?;
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    if !allow_console_session(client, console) {
        anyhow::bail!(
            "refusing a control pipe client from session {client}: \
             the console session is {console}"
        );
    }
    Ok(())
}

/// Reads one newline-delimited message straight from a pipe handle. A std
/// `File` wrapper would close the handle at the wrong moment on an error.
#[cfg(windows)]
fn read_line(handle: windows::Win32::Foundation::HANDLE) -> io::Result<Vec<u8>> {
    use windows::Win32::Storage::FileSystem::ReadFile;

    let mut out = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let mut read = 0u32;
        unsafe { ReadFile(handle, Some(&mut buffer), Some(&mut read), None) }
            .map_err(|_| io::Error::last_os_error())?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "peer closed the pipe",
            ));
        }
        let bytes = &buffer[..read as usize];
        if let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            out.extend_from_slice(&bytes[..end]);
            return Ok(out);
        }
        out.extend_from_slice(bytes);
        if out.len() > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pipe message too large",
            ));
        }
    }
}

#[cfg(windows)]
fn write_all(handle: windows::Win32::Foundation::HANDLE, mut bytes: &[u8]) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::WriteFile;

    while !bytes.is_empty() {
        let mut written = 0u32;
        unsafe { WriteFile(handle, Some(bytes), Some(&mut written), None) }
            .map_err(|_| io::Error::last_os_error())?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "pipe accepted no bytes",
            ));
        }
        bytes = &bytes[written as usize..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn framing_round_trips_one_message() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &Request::Status).unwrap();
        let mut reader = Cursor::new(bytes);
        assert_eq!(
            read_message::<_, Request>(&mut reader).unwrap(),
            Request::Status
        );
    }

    #[test]
    fn a_second_message_stays_on_its_own_line() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &Request::StartCode).unwrap();
        write_message(&mut bytes, &Request::StopCode).unwrap();
        let mut reader = Cursor::new(bytes);
        assert_eq!(
            read_message::<_, Request>(&mut reader).unwrap(),
            Request::StartCode
        );
        assert_eq!(
            read_message::<_, Request>(&mut reader).unwrap(),
            Request::StopCode
        );
    }

    #[test]
    fn an_empty_peer_is_an_eof_not_an_empty_request() {
        let mut reader = Cursor::new(Vec::new());
        let error = read_message::<_, Request>(&mut reader).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn only_the_console_session_is_allowed() {
        assert!(allow_console_session(1, 1));
        assert!(!allow_console_session(2, 1), "an RDP session must be refused");
        assert!(!allow_console_session(1, 2));
        // No console (nobody logged on) closes the pipe instead of opening it
        // to every session.
        assert!(!allow_console_session(1, u32::MAX));
        assert!(!allow_console_session(u32::MAX, u32::MAX));
    }

    #[cfg(windows)]
    #[test]
    fn a_live_pipe_round_trip_returns_status() {
        use std::sync::mpsc;

        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = ready_tx.send(());
            let result = serve_named(
                r"\\.\pipe\PlanetDeskIpcTest",
                move |request| match request {
                    Request::Status => Response::Status(Status {
                        device_id: "123456789".into(),
                        host_name: "test-pc".into(),
                        ..Status::default()
                    }),
                    _ => Response::Ok,
                },
            );
            let _ = result;
        });
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("server did not start");
        // The server signals readiness before blocking in ConnectNamedPipe.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let response = match request_named(r"\\.\pipe\PlanetDeskIpcTest", &Request::Status) {
            Ok(response) => response,
            // A build box with no console session (or a session that is not the
            // console) refuses the pipe by design, which is the behaviour under
            // test elsewhere; the round trip only has meaning at a desktop.
            Err(e) if format!("{e:#}").contains("session") => return,
            Err(e) => panic!("pipe request failed: {e:#}"),
        };
        match response {
            Response::Status(status) => {
                assert_eq!(status.device_id, "123456789");
                assert_eq!(status.host_name, "test-pc");
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }
}
