//! Notification-area icon for the controller.
//!
//! The GUI runs on eframe's main thread, which must own its window, so the tray
//! lives on a second thread with a hidden message-only window. It reports clicks
//! to the GUI through a channel: Open shows the window, Quit closes the process.

use std::os::windows::ffi::OsStrExt;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    ExtractIconW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, LoadIconW, PostMessageW,
    PostQuitMessage, RegisterClassW, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
    GWLP_USERDATA, IDI_APPLICATION, MF_GRAYED, MF_SEPARATOR, MF_STRING, TPM_NONOTIFY,
    TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

const CALLBACK: u32 = WM_APP + 1;
/// Posted by a second launch so the running controller comes to the front.
const SHOW_MSG: u32 = WM_APP + 2;
const CLASS_NAME: PCWSTR = w!("PlanetDeskTrayWindow");
const OPEN_ID: usize = 1;
const QUIT_ID: usize = 2;
const CHECK_ID: usize = 3;
/// A manual update check is running; its menu item is greyed meanwhile.
static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the tray asks the GUI to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Open,
    Quit,
}

/// Live tray. Dropping it removes the icon and stops the helper thread.
pub struct Tray {
    rx: Receiver<Event>,
    hwnd: HWND,
}

impl Tray {
    /// Starts the tray thread. Returns `None` on a headless or broken session.
    pub fn start() -> Option<Self> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        std::thread::Builder::new()
            .name("pd-tray".into())
            .spawn(move || {
                let hwnd = match unsafe { create_window(tx) } {
                    Ok(hwnd) => hwnd,
                    Err(e) => {
                        tracing::warn!(error = %e, "tray icon unavailable");
                        let _ = ready_tx.send(None);
                        return;
                    }
                };
                // HWND is a raw pointer and so not Send; the thread that owns
                // it keeps it, and only its address crosses the channel.
                let _ = ready_tx.send(Some(hwnd.0 as usize));
                message_loop();
            })
            .ok()?;
        let address = ready_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .ok()??;
        Some(Self {
            rx,
            hwnd: HWND(address as *mut _),
        })
    }

    /// The only visible sign of a silent update.
    pub fn notify_updated(&self, lang: crate::i18n::Lang) -> bool {
        use crate::i18n::{tr, Key};
        notify(
            self.hwnd,
            tr(lang, Key::UpdatedTitle),
            &format!("Version {}", env!("CARGO_PKG_VERSION")),
        )
    }

    /// Says which device takes control of this PC. Runs on its own thread: a
    /// window hidden in the tray gets no frames to poll from.
    pub fn watch_controller(&self, lang: crate::i18n::Lang) {
        use crate::i18n::{tr, Key, Lang};
        // HWND is not Send; the shell accepts the address from any thread.
        let address = self.hwnd.0 as usize;
        let spawned = std::thread::Builder::new()
            .name("pd-control-watch".into())
            .spawn(move || {
                let mut watch = ControlWatch::default();
                loop {
                    // An unreachable service is a restart or an update; keep trying.
                    if let Ok(planetdesk_ipc::Response::Status(status)) =
                        planetdesk_ipc::request(&planetdesk_ipc::Request::Status)
                    {
                        let now = std::time::Instant::now();
                        if watch.is_new(&status.controller, status.controller_session, now) {
                            let lang = Lang::from_code(&status.settings.language).unwrap_or(lang);
                            notify(
                                HWND(address as *mut _),
                                tr(lang, Key::ControlledTitle),
                                &tr(lang, Key::ControlledBy).replace("{}", &status.controller),
                            );
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "control messages unavailable");
        }
    }

    /// Non-blocking peek at the next tray action.
    pub fn poll(&self) -> Option<Event> {
        match self.rx.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const State;
    match msg {
        SHOW_MSG => {
            show_main_window();
            if let Some(state) = unsafe { state.as_ref() } {
                let _ = state.tx.send(Event::Open);
            }
            LRESULT(0)
        }
        CALLBACK => {
            let event = (lparam.0 as u32) & 0xffff;
            if event == WM_LBUTTONUP || event == WM_CONTEXTMENU {
                if event == WM_LBUTTONUP {
                    show_main_window();
                    if let Some(state) = unsafe { state.as_ref() } {
                        let _ = state.tx.send(Event::Open);
                    }
                } else {
                    unsafe { show_menu(hwnd, state) };
                }
            } else if event == WM_RBUTTONUP {
                unsafe { show_menu(hwnd, state) };
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(state) = unsafe { state.as_ref() } {
                match wparam.0 & 0xffff {
                    OPEN_ID => {
                        show_main_window();
                        let _ = state.tx.send(Event::Open);
                    }
                    CHECK_ID => start_update_check(hwnd),
                    QUIT_ID => {
                        let _ = state.tx.send(Event::Quit);
                        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let icon = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: 1,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct State {
    tx: std::sync::mpsc::Sender<Event>,
}

unsafe fn show_menu(hwnd: HWND, state: *const State) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let open = to_wide("Open PlanetDesk");
    let quit = to_wide("Quit PlanetDesk");
    let checking = CHECKING.load(std::sync::atomic::Ordering::SeqCst);
    let check = to_wide(if checking {
        "Checking for updates…"
    } else {
        "Check for updates"
    });
    let check_flags = if checking {
        MF_STRING | MF_GRAYED
    } else {
        MF_STRING
    };
    let _ = unsafe { AppendMenuW(menu, MF_STRING, OPEN_ID, PCWSTR(open.as_ptr())) };
    let _ = unsafe { AppendMenuW(menu, check_flags, CHECK_ID, PCWSTR(check.as_ptr())) };
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    let _ = unsafe { AppendMenuW(menu, MF_STRING, QUIT_ID, PCWSTR(quit.as_ptr())) };
    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    // TrackPopupMenu posts WM_COMMAND for a normal menu; TPM_RETURNCMD would
    // return the id instead. WM_COMMAND is already handled above and keeps one
    // code path for both clicks and menu picks.
    unsafe {
        let _ = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_NONOTIFY,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
    let _ = state;
}

unsafe fn create_window(tx: std::sync::mpsc::Sender<Event>) -> windows::core::Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None) }?;
    let class_name = CLASS_NAME;
    let class = WNDCLASSW {
        hInstance: HINSTANCE(instance.0),
        lpszClassName: class_name,
        lpfnWndProc: Some(wndproc),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            class_name,
            w!("PlanetDesk tray"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(HINSTANCE(instance.0)),
            None,
        )
    }?;

    let state = Box::into_raw(Box::new(State { tx }));
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };

    let mut icon_data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    icon_data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    icon_data.hWnd = hwnd;
    icon_data.uID = 1;
    icon_data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    icon_data.uCallbackMessage = CALLBACK;
    icon_data.hIcon = unsafe { exe_icon() };
    let tip = to_wide("PlanetDesk");
    icon_data.szTip[..tip.len().min(127)].copy_from_slice(&tip[..tip.len().min(127)]);
    if !unsafe { Shell_NotifyIconW(NIM_ADD, &icon_data) }.as_bool() {
        tracing::warn!("could not add the notification-area icon");
    }
    Ok(hwnd)
}

/// The icon embedded in this executable, or the stock app icon when the exe
/// has no resource section (a debug build from `cargo run`).
unsafe fn exe_icon() -> windows::Win32::UI::WindowsAndMessaging::HICON {
    let Ok(exe) = std::env::current_exe() else {
        return unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
    };
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let extracted = unsafe { ExtractIconW(None, PCWSTR(path.as_ptr()), 0) };
    if !extracted.is_invalid() {
        return extracted;
    }
    unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
}

fn message_loop() {
    let mut msg = Default::default();
    loop {
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Runs the GitHub check off the tray thread and reports the result in a
/// notification. A second click while it runs does nothing.
fn start_update_check(hwnd: HWND) {
    use std::sync::atomic::Ordering;
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    // HWND is not Send; the shell accepts the address from any thread.
    let address = hwnd.0 as usize;
    let spawned = std::thread::Builder::new()
        .name("pd-update-check".into())
        .spawn(move || {
            use crate::github_check::Outcome;
            let (title, text) = match crate::github_check::check_and_install() {
                Outcome::UpToDate(v) => (
                    "PlanetDesk is up to date".to_string(),
                    format!("Version {v} is the latest."),
                ),
                Outcome::Installing(v) => (
                    format!("Updating to {v}"),
                    "Accept the Windows prompt. PlanetDesk restarts when it is done.".to_string(),
                ),
                Outcome::Failed(e) => ("Update check failed".to_string(), e),
            };
            notify(HWND(address as *mut _), &title, &text);
            CHECKING.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        CHECKING.store(false, Ordering::SeqCst);
    }
}

/// Decides when a controller deserves a message: once per session, and not
/// again when the same device drops and reconnects on a weak link.
#[derive(Default)]
struct ControlWatch {
    session: u64,
    last: Option<(String, std::time::Instant)>,
}

impl ControlWatch {
    const RECONNECT: std::time::Duration = std::time::Duration::from_secs(30);

    fn is_new(&mut self, name: &str, session: u64, now: std::time::Instant) -> bool {
        if name.is_empty() {
            return false;
        }
        let same_device = self
            .last
            .as_ref()
            .is_some_and(|(last, seen)| last == name && now - *seen < Self::RECONNECT);
        let new = session != self.session && !same_device;
        self.session = session;
        self.last = Some((name.to_string(), now));
        new
    }
}

/// Shows a balloon / toast from the tray icon.
fn notify(hwnd: HWND, title: &str, text: &str) -> bool {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_INFO;
    let title = to_wide(title);
    let n = title.len().min(data.szInfoTitle.len() - 1);
    data.szInfoTitle[..n].copy_from_slice(&title[..n]);
    let text = to_wide(text);
    let n = text.len().min(data.szInfo.len() - 1);
    data.szInfo[..n].copy_from_slice(&text[..n]);
    let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool();
    tracing::info!(shown, "tray notification");
    shown
}

/// Shows and focuses this process's egui window from the tray thread.
///
/// A hidden winit window gets no frames, so `update` never runs to read the
/// tray channel: showing it through Win32 is what wakes the GUI up.
fn show_main_window() {
    unsafe extern "system" fn find(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() {
            let mut title = [0u16; 32];
            let n = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
            if String::from_utf16_lossy(&title[..n]) == "PlanetDesk" {
                unsafe { *(lparam.0 as *mut isize) = hwnd.0 as isize };
                return false.into();
            }
        }
        true.into()
    }
    let mut found: isize = 0;
    unsafe {
        let _ = EnumWindows(Some(find), LPARAM(&mut found as *mut isize as isize));
    }
    if found == 0 {
        return;
    }
    let hwnd = HWND(found as *mut _);
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        let _ = SetForegroundWindow(hwnd);
    }
}

/// True when this is the only controller in the session. Otherwise asks the
/// running one to show its window, so a Start-menu click after a Run-key
/// launch opens the existing app instead of a second copy.
pub fn claim_single_instance(show_existing: bool) -> bool {
    let mutex = unsafe { CreateMutexW(None, true, w!("Local\\PlanetDeskController")) };
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if let Ok(handle) = &mutex {
        if !already {
            // Kept for the whole process, released only for a renderer relaunch.
            INSTANCE_MUTEX.store(handle.0 as isize, std::sync::atomic::Ordering::SeqCst);
        }
    }
    if mutex.is_err() || !already {
        return true;
    }
    if show_existing {
        // A twin without a tray window is stuck (or still starting). Give it a
        // moment, then open anyway rather than leave the user with nothing.
        for _ in 0..20 {
            if let Ok(hwnd) = unsafe { FindWindowW(CLASS_NAME, PCWSTR::null()) } {
                let _ = unsafe { PostMessageW(Some(hwnd), SHOW_MSG, WPARAM(0), LPARAM(0)) };
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        tracing::warn!("a controller holds the instance lock but has no tray; opening anyway");
        return true;
    }
    false
}

static INSTANCE_MUTEX: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Lets a relaunched copy (OpenGL fallback) become the single instance.
pub fn release_single_instance() {
    let raw = INSTANCE_MUTEX.swap(0, std::sync::atomic::Ordering::SeqCst);
    if raw != 0 {
        let handle = windows::Win32::Foundation::HANDLE(raw as *mut _);
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(handle);
            let _ = windows::Win32::Foundation::CloseHandle(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_message_per_controller_not_per_reconnect() {
        let start = std::time::Instant::now();
        let at = |secs| start + std::time::Duration::from_secs(secs);
        let mut watch = ControlWatch::default();
        assert!(!watch.is_new("", 0, at(0)));
        assert!(watch.is_new("Phone", 1, at(1)));
        assert!(!watch.is_new("Phone", 1, at(2)));
        // Dropped, then back within the grace period.
        assert!(!watch.is_new("", 0, at(3)));
        assert!(!watch.is_new("Phone", 2, at(10)));
        // Another device takes over.
        assert!(watch.is_new("Laptop", 3, at(11)));
        // A long session stays quiet even after a stall in polling.
        assert!(!watch.is_new("Laptop", 3, at(500)));
        // The same device much later is news again.
        assert!(watch.is_new("Laptop", 4, at(900)));
    }

    /// Needs a signed-in desktop: shows the real message for a few seconds.
    #[test]
    #[ignore]
    fn update_message_reaches_the_shell() {
        let tray = Tray::start().expect("tray");
        assert!(tray.notify_updated(crate::i18n::Lang::En));
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
}
