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
/// While it is on, the PC's speakers are muted too; the loopback capture still
/// streams the sound to the controller. The previous mute state is restored.
pub fn set_enabled(enabled: bool) -> Result<bool> {
    set_enabled_with_input(enabled, false)
}

/// Turns the privacy screen on or off, optionally also blocking keyboard and
/// mouse input at the PC. Remote input still works: the host injects it from
/// the same thread that called `BlockInput`. Idempotent.
pub fn set_enabled_with_input(enabled: bool, block_input: bool) -> Result<bool> {
    let state = set_shield(enabled)?;
    let blocked = crate::inject::set_block_input(enabled && block_input);
    speakers::set_privacy(state);
    if let Err(e) = blocked {
        // Keep the two toggles atomic: if the screen went up but input could
        // not be blocked, take the screen back down instead of leaving a
        // half-applied privacy state.
        if enabled {
            let _ = set_shield(false);
            speakers::set_privacy(false);
        }
        return Err(anyhow::anyhow!("local input block failed: {e}"));
    }
    Ok(state)
}

fn set_shield(enabled: bool) -> Result<bool> {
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

/// Speaker mute for the privacy screen. Endpoint mute is applied after the
/// mix that WASAPI loopback reads, so the stream keeps its sound.
///
/// Some drivers mute before the loopback tap instead, which silences the
/// stream too. The mute is checked against the stream's level and undone on
/// those PCs: the controller hearing the PC matters more than a silent PC.
pub mod speakers {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    /// `Some(previous mute)` while privacy owns the mute.
    static SAVED: Mutex<Option<bool>> = Mutex::new(None);
    /// Milliseconds since start when the stream last carried real sound.
    static LAST_LOUD_MS: AtomicU64 = AtomicU64::new(0);
    /// Bumped on every toggle so a stale check never undoes a newer one.
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    /// Set once muting was seen to silence the stream on this PC.
    static MUTE_SILENCES_STREAM: AtomicBool = AtomicBool::new(false);

    /// Below this an i16 sample is treated as silence (dither, noise floor).
    const LOUD: i16 = 64;
    /// How long after the mute the stream must still carry sound.
    const CHECK_AFTER: Duration = Duration::from_millis(1500);

    fn now_ms() -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
            + 1
    }

    /// Fed by the audio sender with every captured chunk.
    pub fn note_level(pcm: &[i16]) {
        if pcm.iter().any(|s| s.unsigned_abs() > LOUD as u16) {
            LAST_LOUD_MS.store(now_ms(), Ordering::Relaxed);
        }
    }

    fn loud_within(ms: u64) -> bool {
        let last = LAST_LOUD_MS.load(Ordering::Relaxed);
        last != 0 && now_ms().saturating_sub(last) <= ms
    }

    /// True when sound before the mute and silence after it point at a
    /// driver that mutes the loopback too.
    pub(crate) fn mute_silenced(loud_before: bool, loud_after: bool) -> bool {
        loud_before && !loud_after
    }

    pub fn set_privacy(on: bool) {
        let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        let mut saved = SAVED.lock().unwrap();
        if on && saved.is_none() {
            if MUTE_SILENCES_STREAM.load(Ordering::Relaxed) {
                tracing::info!("privacy: speakers left on, muting silences the stream on this PC");
                return;
            }
            let loud_before = loud_within(1000);
            match imp::set_mute(true) {
                Ok(prev) => {
                    *saved = Some(prev);
                    tracing::info!("privacy: PC speakers muted");
                    if loud_before {
                        std::thread::spawn(move || verify_mute(generation));
                    }
                }
                Err(e) => tracing::warn!(error = %e, "privacy: cannot mute the speakers"),
            }
        } else if !on {
            if let Some(prev) = saved.take() {
                if let Err(e) = imp::set_mute(prev) {
                    tracing::warn!(error = %e, "privacy: cannot restore the speakers");
                }
            }
        }
    }

    /// Undoes the mute when the stream went silent with it.
    fn verify_mute(generation: u64) {
        std::thread::sleep(CHECK_AFTER);
        if !mute_silenced(true, loud_within(CHECK_AFTER.as_millis() as u64 - 500)) {
            return;
        }
        let mut saved = SAVED.lock().unwrap();
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Some(prev) = saved.take() {
            MUTE_SILENCES_STREAM.store(true, Ordering::Relaxed);
            tracing::warn!("privacy: muting the speakers silenced the stream; speakers restored");
            if let Err(e) = imp::set_mute(prev) {
                tracing::warn!(error = %e, "privacy: cannot restore the speakers");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn only_sound_turned_to_silence_counts_as_a_broken_mute() {
            assert!(super::mute_silenced(true, false));
            assert!(!super::mute_silenced(true, true));
            assert!(!super::mute_silenced(false, false));
        }
    }

    #[cfg(windows)]
    pub mod imp {
        use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
        use windows::Win32::Media::Audio::{
            eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
        };

        /// Sets the default speakers' mute and returns the previous state.
        /// Runs on its own thread so the caller's COM apartment does not matter.
        pub fn set_mute(mute: bool) -> anyhow::Result<bool> {
            std::thread::spawn(move || unsafe {
                let init = CoInitializeEx(None, COINIT_MULTITHREADED);
                let result = (|| -> anyhow::Result<bool> {
                    let enumerator: IMMDeviceEnumerator =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                    let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
                    let prev = volume.GetMute()?.as_bool();
                    volume.SetMute(mute, std::ptr::null())?;
                    Ok(prev)
                })();
                if init.is_ok() {
                    CoUninitialize();
                }
                result
            })
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("mute thread panicked")))
        }
    }

    #[cfg(not(windows))]
    pub mod imp {
        pub fn set_mute(_mute: bool) -> anyhow::Result<bool> {
            Ok(false)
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
