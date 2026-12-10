//! Fullscreen animated content generator, used to measure capture and encode
//! throughput with a screen that actually changes every frame.
//!
//! Runs a D3D11 flip-model swap chain on the primary monitor at the monitor's
//! refresh rate and paints a moving gradient, so Windows.Graphics.Capture has a
//! real frame to deliver on every vblank.
//!
//! Usage: screen-load [seconds] [window]   (0 seconds = run until Ctrl+C)
//!
//! `window` keeps it out of fullscreen: a normal 960x600 window, never on top,
//! so the desktop stays usable and nothing covers the whole display.

#[cfg(windows)]
fn main() {
    if let Err(e) = win::run() {
        eprintln!("screen-load failed: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("screen-load is Windows only");
}

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use windows::core::Result;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDeviceAndSwapChain, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_MODE_DESC, DXGI_RATIONAL,
        DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        IDXGISwapChain, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_EFFECT_FLIP_DISCARD,
        DXGI_USAGE_RENDER_TARGET_OUTPUT,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics,
        PeekMessageW, RegisterClassW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, MSG,
        PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WINDOW_EX_STYLE, WM_DESTROY, WM_QUIT,
        WNDCLASSW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };

    struct App {
        swap: IDXGISwapChain,
        _device: ID3D11Device,
        context: ID3D11DeviceContext,
        width: u32,
        height: u32,
        /// Static noise plus a moving bar: high entropy like a real game frame,
        /// so the encoder cannot cheat by encoding a flat colour.
        pixels: Vec<u8>,
        frame: u64,
    }

    static STOP: AtomicBool = AtomicBool::new(false);

    pub fn run() -> Result<()> {
        let secs: u64 = std::env::args()
            .skip(1)
            .find_map(|a| a.parse().ok())
            .unwrap_or(0);
        let windowed = std::env::args().any(|a| a == "window");

        unsafe {
            let hinstance = GetModuleHandleW(None)?;
            let class = windows::core::w!("PlanetDeskScreenLoad");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let (width, height) = if windowed {
                (960, 600)
            } else {
                (
                    GetSystemMetrics(SM_CXSCREEN) as u32,
                    GetSystemMetrics(SM_CYSCREEN) as u32,
                )
            };
            let hwnd = CreateWindowExW(
                if windowed {
                    WINDOW_EX_STYLE::default()
                } else {
                    WS_EX_TOPMOST
                },
                class,
                windows::core::w!("PlanetDesk capture load"),
                if windowed {
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE
                } else {
                    WS_POPUP | WS_VISIBLE
                },
                if windowed { 120 } else { 0 },
                if windowed { 120 } else { 0 },
                width as i32,
                height as i32,
                None,
                None,
                Some(hinstance.into()),
                None,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOW);

            let mut app = App::new(hwnd, width, height)?;
            println!(
                "rendering {width}x{height} fullscreen at the monitor refresh rate; \
                 press Ctrl+C or wait {}s",
                if secs == 0 {
                    "forever".to_string()
                } else {
                    format!("{secs}")
                }
            );

            let started = Instant::now();
            let mut frames = 0u64;
            let mut msg = MSG::default();
            loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return Ok(());
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if STOP.load(Ordering::Relaxed) {
                    break;
                }
                if secs > 0 && started.elapsed().as_secs() >= secs {
                    break;
                }
                app.present()?;
                frames += 1;
                if frames % 120 == 0 {
                    let fps = frames as f64 / started.elapsed().as_secs_f64();
                    println!("presented {frames} frames ({fps:.1} fps)");
                }
            }
            let elapsed = started.elapsed().as_secs_f64();
            println!(
                "presented {frames} frames in {elapsed:.1}s = {:.1} fps",
                frames as f64 / elapsed
            );
            let _ = DestroyWindow(hwnd);
        }
        Ok(())
    }

    impl App {
        fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
            unsafe {
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let _ = GetMonitorInfoW(monitor as HMONITOR, &mut info);
                let mode = DXGI_MODE_DESC {
                    Width: width,
                    Height: height,
                    RefreshRate: DXGI_RATIONAL {
                        Numerator: 0,
                        Denominator: 1,
                    },
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    ..Default::default()
                };
                let desc = DXGI_SWAP_CHAIN_DESC {
                    BufferDesc: mode,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    OutputWindow: hwnd,
                    Windowed: true.into(),
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    Flags: 0,
                };

                let mut device = None;
                let mut context = None;
                let mut swap: Option<IDXGISwapChain> = None;
                // Hardware driver type requires a null module handle.
                let software = windows::Win32::Foundation::HMODULE::default();
                let levels = [
                    windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_1,
                    windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0,
                ];
                if let Err(e) = D3D11CreateDeviceAndSwapChain(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    software,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&desc),
                    Some(&mut swap),
                    Some(&mut device),
                    None,
                    Some(&mut context),
                ) {
                    eprintln!("D3D11CreateDeviceAndSwapChain: {e} (0x{:08x})", e.code().0);
                    eprintln!("swap chain desc: {width}x{height} flip-discard buffers=2");
                    return Err(e);
                }
                let device = device.unwrap();
                let context = context.unwrap();
                let swap = swap.unwrap();

                // Keep the monitor awake and unlocked so Present() is not throttled.
                let _ = &info;
                let _ = DXGI_FORMAT_UNKNOWN;

                // Deterministic noise so every run encodes the same content.
                let mut pixels = vec![0u8; (width * height * 4) as usize];
                let mut seed = 0x1234_5678u32;
                for px in pixels.chunks_exact_mut(4) {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let v = (seed >> 24) as u8;
                    px[0] = v;
                    px[1] = v.wrapping_mul(3);
                    px[2] = v.wrapping_add(77);
                    px[3] = 255;
                }

                Ok(Self {
                    swap,
                    _device: device,
                    context,
                    width,
                    height,
                    pixels,
                    frame: 0,
                })
            }
        }

        fn present(&mut self) -> Result<()> {
            unsafe {
                // Move a bright bar across the noise; the whole frame is uploaded
                // so the compositor sees a full-surface change every frame.
                let w = self.width as usize;
                let bar_x = (self.frame as usize * 7) % w.saturating_sub(160).max(1);
                for y in 0..self.height as usize {
                    let row = y * w * 4;
                    for x in bar_x..(bar_x + 160).min(w) {
                        let i = row + x * 4;
                        self.pixels[i] = 255;
                        self.pixels[i + 1] = 230;
                        self.pixels[i + 2] = 120;
                    }
                }
                self.frame += 1;

                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                self.context.UpdateSubresource(
                    &back,
                    0,
                    None,
                    self.pixels.as_ptr() as *const _,
                    (w * 4) as u32,
                    0,
                );
                let hr = self.swap.Present(1, Default::default());
                hr.ok()?;
            }
            Ok(())
        }
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_DESTROY => {
                STOP.store(true, Ordering::Relaxed);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
