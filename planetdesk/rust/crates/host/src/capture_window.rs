//! Capture of one window, straight into GPU textures.
//!
//! Windows.Graphics.Capture renders the window itself, so whatever covers it
//! stays out of the picture. Cropping the monitor would show those windows.

use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::capture_dxgi::TextureFrame;

use windows::core::{factory, Interface, BOOL, PWSTR};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, ERROR_SERVICE_DOES_NOT_EXIST, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_MOUSE};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetForegroundWindow, GetWindowLongW, GetWindowTextW,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible,
    SetForegroundWindow, SetWindowPos, ShowWindowAsync, GA_ROOTOWNER, GWL_EXSTYLE, HWND_NOTOPMOST,
    HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_RESTORE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

/// Textures in flight: three queued, one waiting for room, two at the encoder.
pub const POOL: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct WindowRow {
    /// HWND. Window handles fit in 32 bits, on 64-bit Windows too.
    pub id: u32,
    pub title: String,
    /// Program name without its folder or `.exe`.
    pub app: String,
    pub width: u32,
    pub height: u32,
    pub minimized: bool,
}

fn handle(id: u32) -> HWND {
    // Handles are sign-extended when widened from 32 bits.
    HWND(id as i32 as isize as *mut c_void)
}

pub fn exists(id: u32) -> bool {
    id != 0 && unsafe { IsWindow(Some(handle(id))) }.as_bool()
}

pub fn minimized(id: u32) -> bool {
    unsafe { IsIconic(handle(id)) }.as_bool()
}

/// Visible desktop rectangle `(x, y, w, h)`, without the invisible resize
/// border that `GetWindowRect` includes. This is the area capture returns.
pub fn bounds(id: u32) -> Option<(i32, i32, i32, i32)> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            handle(id),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    (w > 0 && h > 0).then_some((r.left, r.top, w, h))
}

/// Whether this Windows can capture single windows.
pub fn supported() -> bool {
    match GraphicsCaptureSession::IsSupported() {
        Ok(yes) => yes,
        // Windows can, but not for LocalSystem: `window_helper` does it.
        Err(e) => crate::desktop::is_system() && e.code() == ERROR_SERVICE_DOES_NOT_EXIST.into(),
    }
}

/// True when the window, or a dialog it owns, has the keyboard focus.
pub fn in_front(id: u32) -> bool {
    unsafe {
        let front = GetForegroundWindow();
        front == handle(id) || GetAncestor(front, GA_ROOTOWNER) == handle(id)
    }
}

/// Restores the window and puts it on top. Input goes to whatever is on top,
/// and the controller cannot see a window that covers this one. Waits up to
/// 100 ms so that a click sent right after lands in it.
pub fn bring_to_front(id: u32) {
    let hwnd = handle(id);
    unsafe {
        if minimized(id) {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        if in_front(id) || IsHungAppWindow(hwnd).as_bool() {
            return;
        }
        // Windows refuses focus changes from a background process unless it sent
        // the last input. An empty mouse event counts and does nothing else.
        let nothing = INPUT {
            r#type: INPUT_MOUSE,
            ..Default::default()
        };
        SendInput(&[nothing], std::mem::size_of::<INPUT>() as i32);
        // Sharing the input queue of the window in front helps as well.
        let front = GetForegroundWindow();
        let owner = GetWindowThreadProcessId(front, None);
        let me = GetCurrentThreadId();
        let joined = owner != 0
            && owner != me
            && !IsHungAppWindow(front).as_bool()
            && AttachThreadInput(me, owner, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if joined {
            let _ = AttachThreadInput(me, owner, false);
        }
        if !in_front(id) {
            // At least uncover it: the click itself then gives it the focus.
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
            let topmost = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            if !topmost {
                let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            }
        }
    }
    for _ in 0..10 {
        if in_front(id) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        // Another window may have taken the focus back in the meantime.
        if !in_front(id) {
            let _ = unsafe { SetForegroundWindow(hwnd) };
        }
    }
    if !in_front(id) {
        tracing::warn!(id, "the picked window could not be brought to the front");
    }
}

fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut value as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && value != 0
}

fn app_name(hwnd: HWND) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let got = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(process);
    }
    if got.is_err() {
        return String::new();
    }
    program_from_path(&String::from_utf16_lossy(&buf[..len as usize]))
}

fn program_from_path(path: &str) -> String {
    let file = path.rsplit('\\').next().unwrap_or(path);
    match file.len().checked_sub(4) {
        Some(at) if file.is_char_boundary(at) && file[at..].eq_ignore_ascii_case(".exe") => {
            file[..at].to_string()
        }
        _ => file.to_string(),
    }
}

/// Whether a visible, titled, uncloaked window belongs in the list.
fn listed(title: &str, app: &str, tool_window: bool) -> bool {
    !title.trim().is_empty()
        && !tool_window
        && !app.eq_ignore_ascii_case("planetdesk")
        // The desktop itself is a window called "Program Manager".
        && !(app.eq_ignore_ascii_case("explorer") && title == "Program Manager")
}

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    let out = &mut *(data.0 as *mut Vec<WindowRow>);
    if !IsWindowVisible(hwnd).as_bool() || cloaked(hwnd) {
        return true.into();
    }
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
    let title = String::from_utf16_lossy(&buf[..len]);
    let app = app_name(hwnd);
    let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
    if listed(&title, &app, tool) {
        let id = hwnd.0 as usize as u32;
        let (_, _, w, h) = bounds(id).unwrap_or_default();
        out.push(WindowRow {
            id,
            title,
            app,
            width: w as u32,
            height: h as u32,
            minimized: minimized(id),
        });
    }
    true.into()
}

/// Windows a person would recognise, front to back.
pub fn list() -> Vec<WindowRow> {
    let mut out: Vec<WindowRow> = Vec::new();
    // SAFETY: the callback only writes into `out`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// Captures one window. Use it on the thread that opened it.
pub struct WindowCapturer {
    context: ID3D11DeviceContext,
    frames: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool: Vec<ID3D11Texture2D>,
    next: usize,
    width: u32,
    height: u32,
}

impl WindowCapturer {
    pub fn open(device: &ID3D11Device, id: u32, fps: u32, with_cursor: bool) -> Result<Self> {
        if !exists(id) {
            bail!("the window is closed");
        }
        // Fails harmlessly when the thread is already initialised.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(handle(id)) }
            .map_err(|e| anyhow!("CreateForWindow: {e}"))?;
        let size = item.Size()?;
        // Encoders need even sides.
        let (width, height) = (
            size.Width.max(0) as u32 & !1,
            size.Height.max(0) as u32 & !1,
        );
        if width < 16 || height < 16 {
            bail!("window too small to capture: {width}x{height}");
        }
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?.cast()?;
        let frames = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            SizeInt32 {
                Width: size.Width,
                Height: size.Height,
            },
        )
        .map_err(|e| anyhow!("frame pool: {e}"))?;
        let session = frames.CreateCaptureSession(&item)?;
        // Optional on older Windows builds, so failures are fine.
        let _ = session.SetIsCursorCaptureEnabled(with_cursor);
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIncludeSecondaryWindows(true);
        if fps > 0 {
            let _ = session.SetMinUpdateInterval(TimeSpan {
                Duration: 10_000_000 / fps as i64,
            });
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut pool = Vec::with_capacity(POOL);
        for _ in 0..POOL {
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
            pool.push(texture.ok_or_else(|| anyhow!("no pool texture"))?);
        }
        session
            .StartCapture()
            .map_err(|e| anyhow!("StartCapture: {e}"))?;
        Ok(Self {
            context: unsafe { device.GetImmediateContext() }?,
            frames,
            session,
            pool,
            next: 0,
            width,
            height,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn show_cursor(&self, on: bool) {
        let _ = self.session.SetIsCursorCaptureEnabled(on);
    }

    /// Newest picture of the window, or `None` when nothing changed. Fails when
    /// the window was resized: the encoder has to be rebuilt for the new size.
    pub fn acquire(&mut self) -> Result<Option<ID3D11Texture2D>> {
        let mut newest = None;
        while let Ok(frame) = self.frames.TryGetNextFrame() {
            if let Some(old) = newest.replace(frame) {
                let _ = old.Close();
            }
        }
        let Some(frame) = newest else {
            return Ok(None);
        };
        let size = frame.ContentSize()?;
        let now = (
            size.Width.max(0) as u32 & !1,
            size.Height.max(0) as u32 & !1,
        );
        if now != (self.width, self.height) {
            let _ = frame.Close();
            bail!("window resized to {}x{}", now.0, now.1);
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let source: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        let texture = self.pool[self.next].clone();
        self.next = (self.next + 1) % self.pool.len();
        let area = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.width,
            bottom: self.height,
            back: 1,
        };
        unsafe {
            self.context
                .CopySubresourceRegion(&texture, 0, 0, 0, 0, &source, 0, Some(&area))
        };
        let _ = frame.Close();
        Ok(Some(texture))
    }
}

impl Drop for WindowCapturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frames.Close();
    }
}

pub fn cursor_wanted() -> bool {
    !crate::cursor_blend::HIDDEN.load(Ordering::Relaxed)
        && !crate::cursor_blend::LOCAL_CURSOR.load(Ordering::Relaxed)
}

/// Captures window `id` on its own thread and returns the picture size.
/// `lost` is set when capture ended by itself, normally because the window was
/// resized: the caller then starts again with an encoder of the new size.
pub fn start(
    device: ID3D11Device,
    id: u32,
    fps: u32,
    tx: SyncSender<TextureFrame>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
) -> Result<(u32, u32)> {
    if crate::desktop::is_system() {
        crate::window_helper::start(device, id, fps, tx, stop, lost)
    } else {
        start_here(device, id, fps, tx, stop, lost)
    }
}

/// `start` within this process, which must belong to a normal user.
pub fn start_here(
    device: ID3D11Device,
    id: u32,
    fps: u32,
    tx: SyncSender<TextureFrame>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
) -> Result<(u32, u32)> {
    let (size_tx, size_rx) = sync_channel(1);
    // A fresh thread stays on the user's desktop, where the windows are.
    std::thread::Builder::new()
        .name("pd-capture-window".into())
        .spawn(move || {
            crate::system::keep_display_on();
            let mut cursor = cursor_wanted();
            // A window being restored has no usable size for a moment.
            let mut attempt = 0;
            let mut capture = loop {
                match WindowCapturer::open(&device, id, fps, cursor) {
                    Ok(c) if !minimized(id) => break c,
                    Err(e) if attempt >= 20 || !exists(id) => {
                        let _ = size_tx.send(Err(e));
                        return;
                    }
                    Ok(_) if attempt >= 20 => {
                        let _ = size_tx.send(Err(anyhow!("the window stays minimized")));
                        return;
                    }
                    _ if stop.load(Ordering::Relaxed) => return,
                    _ => attempt += 1,
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            let _ = size_tx.send(Ok(capture.size()));

            let started = Instant::now();
            let interval = Duration::from_micros(1_000_000 / u64::from(fps.max(1)));
            let mut due = started;
            let mut waiting: Option<TextureFrame> = None;
            while !stop.load(Ordering::Relaxed) {
                if cursor != cursor_wanted() {
                    cursor = !cursor;
                    capture.show_cursor(cursor);
                }
                let now = Instant::now();
                if waiting.is_none() && (fps == 0 || now >= due) {
                    match capture.acquire() {
                        Ok(Some(texture)) => {
                            due = if now > due + interval {
                                now + interval
                            } else {
                                due + interval
                            };
                            waiting = Some(TextureFrame {
                                texture,
                                ts_us: started.elapsed().as_micros() as u64,
                            });
                        }
                        Ok(None) => {}
                        Err(e) => {
                            tracing::info!(error = %e, "window capture stopped");
                            lost.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                }
                // Never drop the newest picture: a still window sends no other.
                if let Some(frame) = waiting.take() {
                    match tx.try_send(frame) {
                        Ok(()) => {}
                        Err(TrySendError::Full(frame)) => waiting = Some(frame),
                        Err(TrySendError::Disconnected(_)) => return,
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        })?;
    size_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| anyhow!("window capture did not start"))?
}

/// `--window-probe [id] [secs] [png]`: lists windows, or captures one and saves
/// its last picture. Shows whether this account may capture windows at all.
pub fn probe(id: Option<u32>, secs: u64, png: Option<&str>) -> Result<String> {
    use std::fmt::Write as _;
    let mut out = format!(
        "system={} supported={}\n",
        crate::desktop::is_system(),
        supported()
    );
    let Some(id) = id else {
        for w in list() {
            let _ = writeln!(
                out,
                "{} {}x{} min={} [{}] {}",
                w.id, w.width, w.height, w.minimized, w.app, w.title
            );
        }
        return Ok(out);
    };
    let (device, _) = crate::capture_dxgi::create_device()?;
    let (tx, rx) = sync_channel(3);
    let stop = Arc::new(AtomicBool::new(false));
    let lost = Arc::new(AtomicBool::new(false));
    let begun = Instant::now();
    let (w, h) = match start(device.clone(), id, 60, tx, stop.clone(), lost) {
        Ok(size) => size,
        Err(e) => {
            let _ = writeln!(out, "start failed: {e:#}");
            return Ok(out);
        }
    };
    let _ = writeln!(
        out,
        "size={w}x{h} bounds={:?} start_ms={}",
        bounds(id),
        begun.elapsed().as_millis()
    );
    let started = Instant::now();
    let (mut frames, mut last) = (0u32, None);
    while started.elapsed() < Duration::from_secs(secs) {
        if let Ok(frame) = rx.recv_timeout(Duration::from_millis(50)) {
            frames += 1;
            last = Some(frame.texture);
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = writeln!(out, "frames={frames} secs={secs}");
    if let Some(texture) = last {
        let mut readback = crate::readback::Readback::new(&device, w, h, 1)?;
        let mut pixels = readback.read(&texture)?.to_vec();
        let lit = pixels
            .chunks_exact(4)
            .filter(|p| p[0] > 8 || p[1] > 8 || p[2] > 8)
            .count();
        let _ = writeln!(out, "non_black={}%", lit * 100 / (w * h) as usize);
        if let Some(path) = png {
            for p in pixels.chunks_exact_mut(4) {
                p.swap(0, 2);
                p[3] = 255;
            }
            let file = std::io::BufWriter::new(std::fs::File::create(path)?);
            let mut encoder = png::Encoder::new(file, w, h);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&pixels)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_name_drops_folder_and_extension() {
        assert_eq!(program_from_path(r"C:\Windows\notepad.EXE"), "notepad");
        assert_eq!(program_from_path("é"), "é");
        assert_eq!(program_from_path(""), "");
    }

    #[test]
    fn only_recognisable_windows_are_listed() {
        assert!(listed("Notes", "notepad", false));
        assert!(listed("Documents", "explorer", false));
        assert!(!listed("  ", "notepad", false));
        assert!(!listed("Palette", "paint", true));
        assert!(!listed("PlanetDesk", "planetdesk", false));
        assert!(!listed("Program Manager", "explorer", false));
    }

    #[test]
    fn a_closed_window_is_refused() {
        assert!(!exists(0));
        assert!(!exists(u32::MAX - 6));
    }
}
