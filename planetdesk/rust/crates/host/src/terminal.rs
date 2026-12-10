//! Remote terminal: a real ConPTY shell per tab.
//!
//! Each controller session owns at most [`MAX_SESSIONS`] shells. Output is
//! pumped from the pseudoconsole on a blocking thread and delivered to the
//! session loop as [`TerminalEvent`], which forwards it as a `TerminalOutput`
//! envelope. Everything is torn down when the controller disconnects, so a
//! dropped phone never leaves a hidden `cmd.exe` running.

use std::collections::HashMap;
use tokio::sync::mpsc::UnboundedSender;

/// Maximum concurrent shells per controller.
pub const MAX_SESSIONS: usize = 5;

/// One thing that happened in a shell, handed to the session loop.
#[derive(Debug)]
pub enum TerminalEvent {
    Output {
        id: u32,
        data: Vec<u8>,
    },
    Closed {
        id: u32,
        exit_code: i32,
        error: String,
    },
}

/// Owns the live shells for one controller.
pub struct TerminalManager {
    sessions: HashMap<u32, imp::Session>,
    tx: UnboundedSender<TerminalEvent>,
}

impl TerminalManager {
    pub fn new(tx: UnboundedSender<TerminalEvent>) -> Self {
        Self {
            sessions: HashMap::new(),
            tx,
        }
    }

    /// Starts a shell. `shell` is `cmd`, `powershell` or empty (cmd).
    pub fn open(&mut self, id: u32, cols: u32, rows: u32, shell: &str) -> Result<(), String> {
        if self.sessions.contains_key(&id) {
            return Err(format!("terminal {id} is already open"));
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(format!("at most {MAX_SESSIONS} terminals per session"));
        }
        let session = imp::spawn(id, cols, rows, shell, self.tx.clone())?;
        self.sessions.insert(id, session);
        Ok(())
    }

    pub fn input(&mut self, id: u32, data: &[u8]) {
        match self.sessions.get(&id) {
            Some(session) => session.input(data),
            None => {}
        }
    }

    pub fn resize(&mut self, id: u32, cols: u32, rows: u32) {
        if let Some(session) = self.sessions.get(&id) {
            session.resize(cols, rows);
        }
    }

    /// Kills one shell. The exit event that follows is ignored because the
    /// entry is already gone.
    pub fn close(&mut self, id: u32) {
        if let Some(session) = self.sessions.remove(&id) {
            session.kill();
        }
    }

    /// Removes a shell that exited on its own. Returns false when it was
    /// already closed by the controller, so the caller can skip the reply.
    pub fn closed(&mut self, id: u32) -> bool {
        self.sessions.remove(&id).is_some()
    }

    /// Kills every shell owned by this controller.
    pub fn close_all(&mut self) {
        for (_, session) in self.sessions.drain() {
            session.kill();
        }
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

#[cfg(windows)]
mod imp {
    use super::TerminalEvent;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::io::FromRawHandle;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc::UnboundedSender;
    use windows::core::{BOOL, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::System::Console::{
        ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
    };
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, OpenProcess, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_TERMINATE,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTUPINFOEXW,
    };

    pub struct Session {
        pty: Arc<Mutex<Option<HPCON>>>,
        process: HANDLE,
        input: Arc<Mutex<File>>,
        alive: Arc<AtomicBool>,
    }

    // Raw Win32 handles are not `Send` by their type, but every field here is
    // either immutable after spawn or behind a mutex/atomic.
    unsafe impl Send for Session {}
    unsafe impl Sync for Session {}

    impl Session {
        pub fn input(&self, data: &[u8]) {
            if let Ok(mut file) = self.input.lock() {
                // A shell may close its stdin before the socket notices; a
                // failed write is not worth tearing the tab down.
                let _ = file.write_all(data);
                let _ = file.flush();
            }
        }

        pub fn resize(&self, cols: u32, rows: u32) {
            if let Ok(guard) = self.pty.lock() {
                if let Some(pty) = *guard {
                    let size = COORD {
                        X: cols.clamp(1, 500) as i16,
                        Y: rows.clamp(1, 500) as i16,
                    };
                    unsafe {
                        let _ = ResizePseudoConsole(pty, size);
                    }
                }
            }
        }

        pub fn kill(&self) {
            if !self.alive.swap(false, Ordering::SeqCst) {
                return;
            }
            unsafe {
                if !self.process.is_invalid() {
                    let _ = TerminateProcess(self.process, 1);
                }
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // Safety net: the waiter normally closes the pseudoconsole, but a
            // tab dropped before its shell exits must not leak a conhost.
            if let Ok(mut guard) = self.pty.lock() {
                if let Some(pty) = guard.take() {
                    unsafe {
                        ClosePseudoConsole(pty);
                    }
                }
            }
            // The waiter thread owns the original process handle and closes it
            // after the exit code; this is the separate terminate handle.
            if !self.process.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.process);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The account a shell must run as.
    ///
    /// A host installed as a service runs as LocalSystem, so a shell started
    /// here would hand the remote controller SYSTEM on the user's machine.
    /// Instead the shell gets the token of the user signed in at the console.
    /// `None` when this host already runs as that user (the normal case).
    fn shell_account() -> Result<Option<crate::desktop::ConsoleUser>, String> {
        if !crate::desktop::is_system() {
            return Ok(None);
        }
        // Nobody signed in means no user to be: refuse rather than fall back to
        // a SYSTEM shell.
        crate::desktop::console_user()
            .map(Some)
            .map_err(|_| "sign in to Windows to open a terminal".to_string())
    }

    pub fn spawn(
        id: u32,
        cols: u32,
        rows: u32,
        shell: &str,
        tx: UnboundedSender<TerminalEvent>,
    ) -> Result<Session, String> {
        let shell = match shell.trim().to_ascii_lowercase().as_str() {
            "powershell" | "pwsh" => "powershell.exe",
            "cmd" | "" => "cmd.exe",
            other if !other.is_empty() => {
                return Err(format!(
                    "unsupported shell `{other}` (use cmd or powershell)"
                ))
            }
            _ => "cmd.exe",
        };

        // Resolved before any handle is created so a pre-logon refusal costs
        // nothing but the error.
        let account = shell_account()?;

        let cols = cols.clamp(1, 500);
        let rows = rows.clamp(1, 500);

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: BOOL(1),
        };

        let mut in_read = HANDLE(std::ptr::null_mut());
        let mut in_write = HANDLE(std::ptr::null_mut());
        let mut out_read = HANDLE(std::ptr::null_mut());
        let mut out_write = HANDLE(std::ptr::null_mut());

        unsafe {
            CreatePipe(&mut in_read, &mut in_write, Some(&sa), 0)
                .map_err(|e| format!("CreatePipe(stdin): {e}"))?;
            CreatePipe(&mut out_read, &mut out_write, Some(&sa), 0)
                .map_err(|e| format!("CreatePipe(stdout): {e}"))?;
        }

        let pty = unsafe {
            CreatePseudoConsole(
                COORD {
                    X: cols as i16,
                    Y: rows as i16,
                },
                in_read,
                out_write,
                0,
            )
        };
        let pty = match pty {
            Ok(pty) => pty,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(in_read);
                    let _ = CloseHandle(in_write);
                    let _ = CloseHandle(out_read);
                    let _ = CloseHandle(out_write);
                }
                return Err(format!("CreatePseudoConsole: {e}"));
            }
        };
        // The pseudoconsole duplicated these; our copies are done.
        unsafe {
            let _ = CloseHandle(in_read);
            let _ = CloseHandle(out_write);
        }

        // Build the attribute list carrying the pseudoconsole handle. The first
        // call returns the needed size (and an error); that is expected.
        let mut list_size = 0usize;
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut list_size);
        }
        let words = (list_size + std::mem::size_of::<usize>() - 1) / std::mem::size_of::<usize>();
        let mut list_buf = vec![0usize; words.max(1)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(list_buf.as_mut_ptr() as *mut _);

        let mut si_ex = STARTUPINFOEXW::default();
        si_ex.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si_ex.lpAttributeList = list;
        // Only meaningful on the cross-account path, but harmless either way:
        // the console user's shells belong on the interactive desktop.
        let mut desktop = wide("winsta0\\default");
        if account.is_some() {
            si_ex.StartupInfo.lpDesktop = PWSTR(desktop.as_mut_ptr());
        }

        let setup = (|| -> Result<(), String> {
            unsafe {
                InitializeProcThreadAttributeList(Some(list), 1, None, &mut list_size)
                    .map_err(|e| format!("InitializeProcThreadAttributeList: {e}"))?;
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    Some(&pty as *const HPCON as *const _),
                    std::mem::size_of::<HPCON>(),
                    None,
                    None,
                )
                .map_err(|e| format!("UpdateProcThreadAttribute: {e}"))?;
            }
            Ok(())
        })();

        if let Err(e) = setup {
            unsafe {
                DeleteProcThreadAttributeList(list);
                ClosePseudoConsole(pty);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
            }
            return Err(e);
        }

        let mut command = wide(shell);
        let mut pi = PROCESS_INFORMATION::default();
        let created = match account.as_ref() {
            // As the console user: the pseudoconsole attribute list still rides
            // along in `STARTUPINFOEXW`, and the environment block supplies
            // that user's paths and profile.
            Some(account) => unsafe {
                CreateProcessAsUserW(
                    Some(account.token),
                    PCWSTR::null(),
                    Some(PWSTR(command.as_mut_ptr())),
                    None,
                    None,
                    false,
                    PROCESS_CREATION_FLAGS(
                        EXTENDED_STARTUPINFO_PRESENT.0 | CREATE_UNICODE_ENVIRONMENT.0,
                    ),
                    Some(account.environment as *const _),
                    PCWSTR::null(),
                    &si_ex.StartupInfo,
                    &mut pi,
                )
            },
            None => unsafe {
                CreateProcessW(
                    PCWSTR::null(),
                    Some(PWSTR(command.as_mut_ptr())),
                    None,
                    None,
                    false,
                    EXTENDED_STARTUPINFO_PRESENT,
                    None,
                    PCWSTR::null(),
                    &si_ex.StartupInfo,
                    &mut pi,
                )
            },
        };
        unsafe {
            DeleteProcThreadAttributeList(list);
        }
        if let Err(e) = created {
            unsafe {
                ClosePseudoConsole(pty);
                let _ = CloseHandle(in_write);
                let _ = CloseHandle(out_read);
            }
            return Err(format!("CreateProcessW ({shell}): {e}"));
        }
        unsafe {
            let _ = CloseHandle(pi.hThread);
        }

        // Terminating goes through its own handle: the wait thread owns and
        // closes `pi.hProcess`, so `kill` must never touch it.
        let term = unsafe { OpenProcess(PROCESS_TERMINATE, false, pi.dwProcessId) }
            .unwrap_or_else(|_| HANDLE(std::ptr::null_mut()));

        let pty = Arc::new(Mutex::new(Some(pty)));
        let alive = Arc::new(AtomicBool::new(true));

        let mut input = unsafe { File::from_raw_handle(in_write.0) };
        let mut output = unsafe { File::from_raw_handle(out_read.0) };

        // Pump pseudoconsole output until conhost closes the pipe (the waiter
        // thread closes the pseudoconsole when the shell exits).
        let out_tx = tx.clone();
        let out_alive = alive.clone();
        std::thread::Builder::new()
            .name(format!("pd-term-out-{id}"))
            .spawn(move || {
                let mut buf = [0u8; 8192];
                while out_alive.load(Ordering::Relaxed) {
                    match output.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if out_tx
                                .send(TerminalEvent::Output {
                                    id,
                                    data: buf[..n].to_vec(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("terminal output thread: {e}"))?;

        // Wait for the shell to exit, then release the pseudoconsole. Closing
        // it is what makes the output thread see EOF.
        let wait_pty = pty.clone();
        // win32 HANDLE wraps a raw pointer, which is not `Send`; carry the
        // value as an integer so the waiter thread may own it.
        let process = pi.hProcess.0 as usize;
        std::thread::Builder::new()
            .name(format!("pd-term-wait-{id}"))
            .spawn(move || {
                let process = HANDLE(process as *mut _);
                unsafe {
                    WaitForSingleObject(process, INFINITE);
                    let mut code = 0u32;
                    let _ = GetExitCodeProcess(process, &mut code);
                    // `take` makes this the only closer, whether the shell
                    // exited on its own or was killed.
                    if let Some(pty) = wait_pty.lock().unwrap().take() {
                        ClosePseudoConsole(pty);
                    }
                    let _ = CloseHandle(process);
                    let _ = tx.send(TerminalEvent::Closed {
                        id,
                        exit_code: code as i32,
                        error: String::new(),
                    });
                }
            })
            .map_err(|e| format!("terminal wait thread: {e}"))?;

        // Keep the write side buffered-free: input is written immediately.
        input.flush().ok();

        Ok(Session {
            pty,
            process: term,
            input: Arc::new(Mutex::new(input)),
            alive,
        })
    }
}

#[cfg(not(windows))]
mod imp {
    use super::TerminalEvent;
    use tokio::sync::mpsc::UnboundedSender;

    pub struct Session;

    impl Session {
        pub fn input(&self, _data: &[u8]) {}
        pub fn resize(&self, _cols: u32, _rows: u32) {}
        pub fn kill(&self) {}
    }

    pub fn spawn(
        _id: u32,
        _cols: u32,
        _rows: u32,
        _shell: &str,
        _tx: UnboundedSender<TerminalEvent>,
    ) -> Result<Session, String> {
        Err("remote terminals are only supported on the Windows host".into())
    }
}
