//! Host annotation overlay.
//!
//! While the controller draws, a layered topmost popup covers the streamed
//! monitor. It is color-keyed transparent, takes no input (`WS_EX_TRANSPARENT`
//! and `WS_EX_NOACTIVATE`), and paints the controller's strokes in red with a
//! round 4 px pen. Because it sits on the desktop, it is also what the capture
//! path sees, so the annotation shows up in the stream and on the PC at once.
//!
//! Everything Win32 lives on one dedicated thread, which owns the window and
//! its message loop. The session thread only hands it stroke commands.

use anyhow::Result;
use planetdesk_protocol::v1;

/// Maps a normalized 0..1 coordinate to a pixel inside a `w` by `h` surface.
///
/// Values outside the surface clamp to its edges, and a zero-sized surface
/// collapses to `(0, 0)`. Kept pure so the boundary behavior is unit tested
/// without a window.
pub fn normalized_to_pixels(x: f32, y: f32, w: u32, h: u32) -> (i32, i32) {
    let max_x = w.saturating_sub(1) as f32;
    let max_y = h.saturating_sub(1) as f32;
    let px = if x.is_finite() {
        (x.clamp(0.0, 1.0) * max_x) as i32
    } else {
        0
    };
    let py = if y.is_finite() {
        (y.clamp(0.0, 1.0) * max_y) as i32
    } else {
        0
    };
    (px, py)
}

#[cfg(windows)]
mod imp {
    use anyhow::Result;
    use std::sync::Mutex;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, Ellipse, EndPaint, ExtCreatePen, FillRect,
        InvalidateRect, Polyline, SelectObject, BS_SOLID, HBRUSH, LOGBRUSH, PAINTSTRUCT,
        PS_ENDCAP_ROUND, PS_GEOMETRIC, PS_JOIN_ROUND, PS_SOLID,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, SetLayeredWindowAttributes,
        ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, HWND_TOP, LWA_COLORKEY, MSG,
        SW_SHOWNOACTIVATE, WM_APP, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_PAINT, WNDCLASSEXW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        WS_POPUP, WS_VISIBLE,
    };

    use super::{normalized_to_pixels, v1};

    const CLASS_NAME: PCWSTR = w!("PlanetDeskAnnotateOverlay");

    /// The key color is painted as the whole background and made transparent by
    /// the layered window attribute, so only the red strokes remain visible.
    const KEY_COLOR: COLORREF = COLORREF(0x00FF_00FF); // magenta
    const STROKE_COLOR: COLORREF = COLORREF(0x0000_00FF); // red

    /// One repaint request, posted from the session thread.
    const WM_APP_STROKE: u32 = WM_APP + 1;

    /// Window handle, size and painted polylines, shared with `stroke`/`clear`.
    struct State {
        hwnd: isize,
        width: u32,
        height: u32,
        /// Id of the stroke currently being received, so a fresh id starts a
        /// new polyline even when its start phase was lost.
        active_id: u32,
        strokes: Vec<Vec<windows::Win32::Foundation::POINT>>,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        hwnd: 0,
        width: 0,
        height: 0,
        active_id: 0,
        strokes: Vec::new(),
    });

    pub fn request_close() {
        let mut state = STATE.lock().unwrap();
        let raw = std::mem::replace(&mut state.hwnd, 0);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn run(
        display_index: u32,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<()> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(None)?;
            let background: HBRUSH = CreateSolidBrush(KEY_COLOR);

            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: HINSTANCE(instance.0),
                hbrBackground: background,
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 {
                const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
                let code = windows::Win32::Foundation::GetLastError().0;
                if code != ERROR_CLASS_ALREADY_EXISTS {
                    let _ = DeleteObject(background.into());
                    let msg = format!("RegisterClassExW failed: {code:#x}");
                    let _ = ready.send(Err(msg.clone()));
                    return Err(anyhow::anyhow!(msg));
                }
                // The live class already owns a background brush.
                let _ = DeleteObject(background.into());
            }

            // Same rectangle pointer injection uses: it comes from the DXGI
            // output being streamed, whose order differs from
            // EnumDisplayMonitors on multi-monitor PCs.
            let (x, y, w, h) = crate::inject::target_rect();
            let (width, height) = (w.max(1) as u32, h.max(1) as u32);
            let hwnd = match CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("PlanetDesk annotation"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width as i32,
                height as i32,
                None,
                None,
                Some(HINSTANCE(instance.0)),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(e) => {
                    let _ = DeleteObject(background.into());
                    let msg = format!("CreateWindowExW failed: {e}");
                    let _ = ready.send(Err(msg.clone()));
                    return Err(anyhow::anyhow!(msg));
                }
            };

            if let Err(e) = SetLayeredWindowAttributes(hwnd, KEY_COLOR, 0, LWA_COLORKEY) {
                let _ = DestroyWindow(hwnd);
                let _ = DeleteObject(background.into());
                let msg = format!("SetLayeredWindowAttributes failed: {e}");
                let _ = ready.send(Err(msg.clone()));
                return Err(anyhow::anyhow!(msg));
            }

            {
                let mut state = STATE.lock().unwrap();
                state.hwnd = hwnd.0 as isize;
                state.width = width;
                state.height = height;
                state.active_id = 0;
                state.strokes.clear();
            }

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = raise_topmost(hwnd);
            tracing::info!(
                display = display_index,
                x,
                y,
                width,
                height,
                "annotation overlay open"
            );
            let _ = ready.send(Ok(()));

            let mut msg = MSG::default();
            loop {
                let got = GetMessageW(&mut msg, None, 0, 0).0;
                if got <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            {
                let mut state = STATE.lock().unwrap();
                state.hwnd = 0;
                state.strokes.clear();
            }
            tracing::info!(display = display_index, "annotation overlay closed");
            let _ = DestroyWindow(hwnd);
            Ok(())
        }
    }

    /// Brings the overlay above every other topmost window without activating it.
    unsafe fn raise_topmost(hwnd: HWND) -> windows::core::Result<()> {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        };
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }

    /// `(x, y, w, h)` of monitor `index` in `EnumDisplayMonitors` order, which is
    /// the order the capture path uses. Falls back to the primary display.
    #[allow(dead_code)]
    fn monitor_rect(index: u32) -> (i32, i32, u32, u32) {
        use windows::Win32::Foundation::{LPARAM, RECT};
        use windows::Win32::Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        unsafe extern "system" fn collect(
            monitor: HMONITOR,
            _hdc: HDC,
            _clip: *mut RECT,
            data: LPARAM,
        ) -> windows::core::BOOL {
            let out = &mut *(data.0 as *mut Vec<RECT>);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                out.push(info.rcMonitor);
            }
            windows::core::BOOL(1)
        }
        let mut rects: Vec<RECT> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(collect),
                LPARAM(&mut rects as *mut _ as isize),
            );
        }
        if let Some(r) = rects.get(index as usize) {
            if r.right > r.left && r.bottom > r.top {
                return (
                    r.left,
                    r.top,
                    (r.right - r.left) as u32,
                    (r.bottom - r.top) as u32,
                );
            }
        }
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        (0, 0, w.max(1) as u32, h.max(1) as u32)
    }

    pub fn stroke(ev: &v1::DrawStroke, _display_index: u32) -> Result<()> {
        let mut state = STATE.lock().unwrap();
        if state.hwnd == 0 {
            return Ok(());
        }
        let (px, py) = normalized_to_pixels(ev.x, ev.y, state.width, state.height);
        let point = windows::Win32::Foundation::POINT { x: px, y: py };
        if ev.phase == 1 || state.active_id != ev.id {
            state.active_id = ev.id;
            state.strokes.push(vec![point]);
        } else if let Some(line) = state.strokes.last_mut() {
            line.push(point);
        } else {
            state.strokes.push(vec![point]);
        }
        let hwnd = HWND(state.hwnd as *mut _);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_STROKE, WPARAM(0), LPARAM(0));
        }
        Ok(())
    }

    pub fn clear() {
        let mut state = STATE.lock().unwrap();
        state.strokes.clear();
        state.active_id = 0;
        if state.hwnd != 0 {
            let hwnd = HWND(state.hwnd as *mut _);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_STROKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => unsafe {
                paint(hwnd);
                LRESULT(0)
            },
            WM_APP_STROKE => unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            },
            WM_CLOSE => unsafe {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            },
            WM_DESTROY => unsafe {
                PostQuitMessage(0);
                LRESULT(0)
            },
            WM_CREATE => LRESULT(0),
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    /// Repaints the key-colored background and every stroke on top of it.
    unsafe fn paint(hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);

        let background = CreateSolidBrush(KEY_COLOR);
        FillRect(dc, &rect, background);
        let _ = DeleteObject(background.into());

        // Geometric pen so `PS_ENDCAP_ROUND`/`PS_JOIN_ROUND` apply: the
        // controller's echo and the PC agree on a smooth 4 px line.
        let brush = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: STROKE_COLOR,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_ROUND,
            4,
            &brush,
            None,
        );
        let previous = SelectObject(dc, pen.into());
        // `Ellipse` also fills its interior, so dots need an explicit red brush
        // instead of whatever the paint DC happens to carry.
        let fill = CreateSolidBrush(STROKE_COLOR);
        let previous_brush = SelectObject(dc, fill.into());

        {
            let state = STATE.lock().unwrap();
            for line in &state.strokes {
                match line.len() {
                    0 => {}
                    1 => {
                        let p = line[0];
                        let _ = Ellipse(dc, p.x - 2, p.y - 2, p.x + 2, p.y + 2);
                    }
                    _ => {
                        let _ = Polyline(dc, line);
                    }
                }
            }
        }

        let _ = SelectObject(dc, previous_brush);
        let _ = DeleteObject(fill.into());
        let _ = SelectObject(dc, previous);
        let _ = DeleteObject(pen.into());
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Handle of the live overlay thread, when one exists. Dropping it closes the
/// window and joins the thread.
#[cfg(windows)]
static OVERLAY: std::sync::Mutex<Option<Overlay>> = std::sync::Mutex::new(None);

#[cfg(windows)]
struct Overlay {
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl Drop for Overlay {
    fn drop(&mut self) {
        imp::request_close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Turns the overlay on or off. Idempotent. Returns the state it is now in.
#[cfg(windows)]
pub fn set_enabled(enabled: bool, display_index: u32) -> Result<bool> {
    let mut guard = OVERLAY.lock().unwrap();
    if !enabled {
        *guard = None; // Drop closes the window and joins the thread.
        return Ok(false);
    }
    if guard.is_some() {
        return Ok(true);
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let thread = std::thread::Builder::new()
        .name("pd-annotate".into())
        .spawn(move || {
            if let Err(e) = imp::run(display_index, ready_tx.clone()) {
                let _ = ready_tx.send(Err(format!("{e:#}")));
            }
        })?;
    match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(Ok(())) => {
            *guard = Some(Overlay {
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
            Err(anyhow::anyhow!("annotation overlay timed out: {e}"))
        }
    }
}

/// Adds one controller point to the overlay. Safe to call with no overlay open:
/// the point is ignored.
#[cfg(windows)]
pub fn stroke(ev: &v1::DrawStroke, display_index: u32) -> Result<()> {
    imp::stroke(ev, display_index)
}

/// Removes every stroke from the overlay.
#[cfg(windows)]
pub fn clear() {
    imp::clear();
}

/// Closes the overlay, if any, and joins its thread.
pub fn shutdown() {
    #[cfg(windows)]
    {
        *OVERLAY.lock().unwrap() = None;
    }
}

#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool, _display_index: u32) -> Result<bool> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn stroke(_ev: &v1::DrawStroke, _display_index: u32) -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn clear() {}

#[cfg(test)]
mod tests {
    use super::normalized_to_pixels;

    #[test]
    fn maps_corners_to_surface_edges() {
        assert_eq!(normalized_to_pixels(0.0, 0.0, 1920, 1080), (0, 0));
        assert_eq!(normalized_to_pixels(1.0, 1.0, 1920, 1080), (1919, 1079));
    }

    #[test]
    fn maps_the_middle() {
        assert_eq!(normalized_to_pixels(0.5, 0.5, 1920, 1080), (959, 539));
    }

    #[test]
    fn clamps_out_of_range_values() {
        assert_eq!(normalized_to_pixels(-2.0, 3.0, 1920, 1080), (0, 1079));
        assert_eq!(normalized_to_pixels(2.0, -3.0, 1920, 1080), (1919, 0));
    }

    #[test]
    fn handles_zero_sized_surface() {
        assert_eq!(normalized_to_pixels(0.5, 0.5, 0, 0), (0, 0));
    }

    #[test]
    fn handles_non_finite_input() {
        assert_eq!(normalized_to_pixels(f32::NAN, f32::NAN, 800, 600), (0, 0));
    }
}
