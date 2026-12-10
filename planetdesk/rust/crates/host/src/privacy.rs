//! Host privacy screen.
//!
//! Covers every monitor with a black, always-on-top window marked with
//! `WDA_EXCLUDEFROMCAPTURE`, so the person in front of the PC sees nothing while
//! Windows.Graphics.Capture keeps sending the real desktop to the controller.
//! This is the same mechanism DRM players use; it needs Windows 10 2004+.
//!
//! If the exclusion is refused (older builds, no DWM) the window would also show
//! up in the stream, so we refuse instead of silently blacking out the session.

use anyhow::Result;
use std::sync::Mutex;

/// Handle of the live shield window thread, when one exists.
static SHIELD: Mutex<Option<Shield>> = Mutex::new(None);

struct Shield {
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Shield {
    fn drop(&mut self) {
        imp::request_close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Turns the privacy screen on or off. Idempotent.
pub fn set_enabled(enabled: bool) -> Result<bool> {
    let mut guard = SHIELD.lock().unwrap();
    if !enabled {
        *guard = None; // Drop closes the window and joins the thread.
        return Ok(false);
    }
    if guard.is_some() {
        return Ok(true);
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let thread = std::thread::Builder::new()
        .name("pd-privacy".into())
        .spawn(move || {
            if let Err(e) = imp::run(ready_tx.clone()) {
                let _ = ready_tx.send(Err(format!("{e:#}")));
            }
        })?;
    match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(Ok(())) => {
            *guard = Some(Shield {
                thread: Some(thread),
            });
            Ok(true)
        }
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(anyhow::anyhow!(e))
        }
        Err(e) => {
            imp::request_close();
            let _ = thread.join();
            Err(anyhow::anyhow!("privacy screen timed out: {e}"))
        }
    }
}

pub fn is_enabled() -> bool {
    SHIELD.lock().unwrap().is_some()
}

#[cfg(windows)]
mod imp {
    use anyhow::Result;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, GetSystemMetrics, LoadCursorW, PostMessageW, PostQuitMessage,
        RegisterClassExW, SetCursor, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
        TranslateMessage, CS_HREDRAW, CS_VREDRAW, HCURSOR, HWND_TOPMOST, IDC_ARROW, MSG,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE,
        WM_CLOSE, WM_CREATE, WM_DESTROY, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    const CLASS_NAME: PCWSTR = windows::core::w!("PlanetDeskPrivacyShield");

    /// Live shield window handle, so any thread can ask it to close.
    static SHIELD_HWND: AtomicIsize = AtomicIsize::new(0);

    /// The shield owns a plain arrow. Without one the shell falls back to the
    /// "working in background" cursor, which looks like the PC is hung.
    static ARROW: AtomicIsize = AtomicIsize::new(0);

    pub fn request_close() {
        let raw = SHIELD_HWND.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn run(ready: std::sync::mpsc::Sender<Result<(), String>>) -> Result<()> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(None)?;
            let brush: HBRUSH = CreateSolidBrush(COLORREF(0));
            let arrow = LoadCursorW(None, IDC_ARROW)?;
            ARROW.store(arrow.0 as isize, Ordering::SeqCst);

            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: HINSTANCE(instance.0),
                hbrBackground: brush,
                hCursor: arrow,
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 {
                // The class survives the window, so a second toggle finds it.
                const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
                let code = windows::Win32::Foundation::GetLastError().0;
                if code != ERROR_CLASS_ALREADY_EXISTS {
                    return Err(anyhow::anyhow!(
                        "RegisterClassExW failed: {code:#x} ({})",
                        windows::core::Error::from_hresult(windows::core::HRESULT(code as i32))
                    ));
                }
            }

            let (x, y, x2, y2) = virtual_screen();
            // No activation: the shield is a picture, not a window to click,
            // and an activating overlay makes Windows treat the desktop as
            // busy while it is up.
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS_NAME,
                windows::core::w!("PlanetDesk privacy screen"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                x2 - x,
                y2 - y,
                None,
                None,
                Some(HINSTANCE(instance.0)),
                None,
            )?;

            // Hide it from every capture API, including our own WGC capture.
            if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                let _ = DestroyWindow(hwnd);
                let _ = ready.send(Err(format!(
                    "SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed: {e}"
                )));
                return Ok(());
            }

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            SHIELD_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            tracing::info!(
                width = x2 - x,
                height = y2 - y,
                affinity = "WDA_EXCLUDEFROMCAPTURE",
                "privacy shield up over the virtual desktop"
            );
            let _ = ready.send(Ok(()));

            // Message loop until the session closes the window (WM_CLOSE/WM_QUIT).
            let mut msg = MSG::default();
            loop {
                let got = GetMessageW(&mut msg, None, 0, 0).0;
                if got <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            tracing::info!("privacy shield down");
            let _ = DestroyWindow(hwnd);
            let _ = DeleteObject(brush.into());
            Ok(())
        }
    }

    /// Virtual screen bounds as (x, y, x2, y2), in physical pixels.
    fn virtual_screen() -> (i32, i32, i32, i32) {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            (
                x,
                y,
                x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
                y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        }
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let brush = CreateSolidBrush(COLORREF(0));
                FillRect(dc, &rect, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            },
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            },
            WM_DESTROY => unsafe {
                SHIELD_HWND.store(0, Ordering::SeqCst);
                PostQuitMessage(0);
                LRESULT(0)
            },
            WM_SETCURSOR => unsafe {
                let arrow = ARROW.load(Ordering::SeqCst);
                if arrow != 0 {
                    let _ = SetCursor(Some(HCURSOR(arrow as *mut _)));
                }
                LRESULT(1)
            },
            WM_CREATE => LRESULT(0),
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use anyhow::Result;
    pub fn run(_ready: std::sync::mpsc::Sender<Result<(), String>>) -> Result<()> {
        Err(anyhow::anyhow!(
            "privacy screen is only implemented on Windows"
        ))
    }
    pub fn request_close() {}
}
