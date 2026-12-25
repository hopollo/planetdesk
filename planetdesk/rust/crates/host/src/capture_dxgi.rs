//! DXGI Desktop Duplication capture that hands the encoder a GPU texture.
//!
//! It uses the `DxgiDuplicatorController` / `IDXGIOutputDuplication` API.
//! Unlike Windows.Graphics.Capture
//! it returns a plain `ID3D11Texture2D`, so the frame can go straight into the
//! hardware encoder without ever touching system memory.
//!
//! The duplication surface is only valid until `ReleaseFrame`, so each frame is
//! copied with `CopyResource` into our own pool texture (a GPU-side copy) and the
//! desktop frame is released immediately to keep the compositor unblocked.

#[cfg(windows)]
pub use imp::{
    adapter_devices, create_device, create_device_for_output, find_output_by_device_name,
    output_device_name, start_display_duplication, Duplicator, TextureFrame,
};

#[cfg(windows)]
mod imp {
    use anyhow::{anyhow, bail, Result};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::SyncSender;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput,
        IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    };

    /// Format the duplication output and our pool textures use.
    pub const TEXTURE_FORMAT: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT =
        DXGI_FORMAT_B8G8R8A8_UNORM;

    const POOL: usize = 4;

    /// An output identified by adapter + output index.
    #[derive(Debug, Clone, Copy)]
    pub struct OutputTarget {
        pub adapter_index: u32,
        pub output_index: u32,
    }

    fn wide_to_string(raw: &[u16]) -> String {
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..end])
    }

    /// The output named `device_name` (or `fallback_index`) on the adapter that
    /// `device` was created on, as the desktop looks right now.
    ///
    /// The lookup deliberately uses a brand new `IDXGIFactory1`: an adapter
    /// reached through a long-lived device keeps the output list from device
    /// creation, and duplicating such a stale output succeeds while every
    /// `AcquireNextFrame` then fails with `DXGI_ERROR_ACCESS_LOST`. That is what
    /// happens when the virtual monitor is attached after capture started.
    fn output_for(
        device: &ID3D11Device,
        device_name: Option<&str>,
        fallback_index: u32,
    ) -> Result<IDXGIOutput> {
        let dxgi_device: IDXGIDevice = device.cast()?;
        let device_adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter()? };
        let luid = unsafe { device_adapter.GetDesc()? }.AdapterLuid;

        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut index = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(index) } {
                Ok(a) => a,
                Err(_) => break,
            };
            index += 1;
            let desc = unsafe { adapter.GetDesc1() }?;
            if desc.AdapterLuid.LowPart != luid.LowPart
                || desc.AdapterLuid.HighPart != luid.HighPart
            {
                continue;
            }
            // Duplication only works on the output's own adapter, so once the
            // device's adapter is found there is nothing else to try.
            let adapter: IDXGIAdapter = adapter.cast()?;
            let mut fallback = None;
            let mut output_index = 0u32;
            loop {
                let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(output_index) } {
                    Ok(o) => o,
                    Err(_) => break,
                };
                let desc = unsafe { output.GetDesc() }?;
                if let Some(name) = device_name {
                    if wide_to_string(&desc.DeviceName).eq_ignore_ascii_case(name) {
                        return Ok(output);
                    }
                }
                if output_index == fallback_index {
                    fallback = Some(output);
                }
                output_index += 1;
            }
            if let Some(output) = fallback {
                return Ok(output);
            }
            return match device_name {
                Some(name) => Err(anyhow!("DXGI output {name} is not available")),
                None => Err(anyhow!("no DXGI output at index {fallback_index}")),
            };
        }
        Err(anyhow!(
            "the device's DXGI adapter ({:#x}:{:#x}) is not enumerated",
            luid.HighPart,
            luid.LowPart
        ))
    }

    /// Finds the DXGI output whose Windows `DeviceName` is `device_name`.
    ///
    /// Display enumeration order changes whenever a monitor is attached or
    /// removed, so the host never assumes the virtual display keeps the same
    /// index between sessions.
    pub fn find_output_by_device_name(device_name: &str) -> Result<Option<OutputTarget>> {
        if device_name.is_empty() {
            return Ok(None);
        }
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut adapter_index = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_index) } {
                Ok(a) => a,
                Err(_) => break,
            };
            let adapter: IDXGIAdapter = adapter.cast()?;
            let mut output_index = 0u32;
            loop {
                let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(output_index) } {
                    Ok(o) => o,
                    Err(_) => break,
                };
                let desc = unsafe { output.GetDesc() }?;
                if wide_to_string(&desc.DeviceName).eq_ignore_ascii_case(device_name) {
                    return Ok(Some(OutputTarget {
                        adapter_index,
                        output_index,
                    }));
                }
                output_index += 1;
            }
            adapter_index += 1;
        }
        Ok(None)
    }

    /// Windows device name of output `output_index` on the default adapter,
    /// which is the output a physical display index is duplicated from.
    pub fn output_device_name(output_index: u32) -> Option<String> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let adapter: IDXGIAdapter1 = unsafe { factory.EnumAdapters1(0) }.ok()?;
        let output = unsafe { adapter.EnumOutputs(output_index) }.ok()?;
        let desc = unsafe { output.GetDesc() }.ok()?;
        Some(wide_to_string(&desc.DeviceName))
    }

    /// Creates a D3D11 device on the adapter that drives `target`.
    ///
    /// A virtual display can live on a different adapter than the one Windows
    /// picks by default, and duplication only works on the output's own adapter.
    pub fn create_device_for_output(
        target: OutputTarget,
    ) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let adapter: IDXGIAdapter1 = unsafe { factory.EnumAdapters1(target.adapter_index) }?;
        let adapter: IDXGIAdapter = adapter.cast()?;
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            windows::Win32::Graphics::Direct3D11::D3D11CreateDevice(
                Some(&adapter),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| anyhow!("D3D11CreateDevice(adapter {}): {e}", target.adapter_index))?;
        let device = device.ok_or_else(|| anyhow!("no device"))?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Ok((device, context.ok_or_else(|| anyhow!("no context"))?))
    }

    /// One D3D11 device per GPU, in Windows' order (the default one first).
    pub fn adapter_devices() -> Vec<ID3D11Device> {
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return Vec::new();
        };
        (0..)
            .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok().map(|a| (i, a)))
            .filter(|(_, a)| {
                unsafe { a.GetDesc1() }
                    .is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            })
            .filter_map(|(adapter_index, _)| {
                create_device_for_output(OutputTarget {
                    adapter_index,
                    output_index: 0,
                })
                .ok()
            })
            .map(|(device, _)| device)
            .collect()
    }

    /// One captured frame, owned by the receiver until it drops it.
    #[derive(Clone)]
    pub struct TextureFrame {
        pub texture: ID3D11Texture2D,
        pub ts_us: u64,
    }

    pub struct Duplicator {
        context: ID3D11DeviceContext,
        dupl: IDXGIOutputDuplication,
        pool: Vec<ID3D11Texture2D>,
        next: usize,
        width: u32,
        height: u32,
        /// Draws the pointer into each frame (the cursor blend pass).
        /// `None` when shaders are unavailable or `PD_NO_CURSOR` is set.
        cursor: Option<crate::cursor_blend::CursorBlender>,
        shape_buf: Vec<u8>,
    }

    impl Duplicator {
        /// Opens duplication on the output that the encoder's device is driving.
        pub fn new(device: &ID3D11Device, output_index: u32) -> Result<Self> {
            Self::open(device, None, output_index)
        }

        /// Opens duplication on `device_name` when one is known, falling back to
        /// `fallback_index`.
        ///
        /// Both the output and the factory are re-created here, on every open.
        /// The adapter reachable from a long-lived device keeps the output list
        /// it saw when the device was created, so a monitor that arrives later
        /// (the virtual display) leaves that stale output duplicating "fine" and
        /// then failing every frame with `ACCESS_LOST`.
        pub fn open(
            device: &ID3D11Device,
            device_name: Option<&str>,
            fallback_index: u32,
        ) -> Result<Self> {
            // Follow the input desktop before duplicating: after a logon, lock
            // or UAC switch the old desktop keeps returning a black frame.
            crate::desktop::attach_input_desktop();
            let output = output_for(device, device_name, fallback_index)?;
            let desc = unsafe { output.GetDesc() }?;
            let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32;
            let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32;
            // Phone pointer coordinates are relative to exactly this output.
            crate::inject::set_target_rect(
                desc.DesktopCoordinates.left,
                desc.DesktopCoordinates.top,
                width as i32,
                height as i32,
            );
            let output1: IDXGIOutput1 = output.cast()?;
            let dupl = unsafe { output1.DuplicateOutput(device) }
                .map_err(|e| anyhow!("DuplicateOutput: {e}"))?;
            let context: ID3D11DeviceContext = unsafe { device.GetImmediateContext() }?;

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: TEXTURE_FORMAT,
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
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe { device.CreateTexture2D(&tex_desc, None, Some(&mut tex)) }
                    .map_err(|e| anyhow!("CreateTexture2D(pool): {e}"))?;
                pool.push(tex.ok_or_else(|| anyhow!("no pool texture"))?);
            }
            tracing::info!(
                width,
                height,
                output_index = fallback_index,
                display = %wide_to_string(&desc.DeviceName),
                "DXGI duplication opened"
            );
            let cursor = if std::env::var_os("PD_NO_CURSOR").is_some() {
                None
            } else {
                match crate::cursor_blend::CursorBlender::new(device) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        tracing::warn!(error = %e, "cursor blend unavailable, streaming without pointer");
                        None
                    }
                }
            };
            Ok(Self {
                context,
                dupl,
                pool,
                next: 0,
                width,
                height,
                cursor,
                shape_buf: Vec::new(),
            })
        }

        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// Waits up to `timeout_ms` for a new desktop frame and copies it into
        /// the next pool texture. `Ok(None)` means the desktop did not change.
        pub fn acquire(&mut self, timeout_ms: u32) -> Result<Option<TextureFrame>> {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match unsafe {
                self.dupl
                    .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            } {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    // The desktop changed (logon, lock, UAC, resolution). Attach
                    // now so the reopening `open` call finds the new one.
                    crate::desktop::attach_input_desktop();
                    bail!("desktop duplication lost (session or resolution change)")
                }
                Err(e) => return Err(anyhow!("AcquireNextFrame: {e}")),
            }
            let resource =
                resource.ok_or_else(|| anyhow!("AcquireNextFrame returned no resource"))?;
            let source: ID3D11Texture2D = resource.cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { source.GetDesc(&mut desc) };

            // A resolution change means the pool no longer matches.
            if desc.Width != self.width || desc.Height != self.height {
                self.width = desc.Width;
                self.height = desc.Height;
                let _ = unsafe { self.dupl.ReleaseFrame() };
                bail!(
                    "desktop resolution changed to {}x{}",
                    self.width,
                    self.height
                );
            }

            let texture = self.pool[self.next].clone();
            self.next = (self.next + 1) % self.pool.len();
            unsafe { self.context.CopyResource(&texture, &source) };
            // Pointer updates ride on the frame info; the shape must be read
            // before ReleaseFrame.
            if let Some(cursor) = self.cursor.as_mut() {
                if info.LastMouseUpdateTime != 0 {
                    cursor.visible = info.PointerPosition.Visible.as_bool();
                    cursor.x = info.PointerPosition.Position.x;
                    cursor.y = info.PointerPosition.Position.y;
                }
                if info.PointerShapeBufferSize > 0 {
                    self.shape_buf
                        .resize(info.PointerShapeBufferSize as usize, 0);
                    let mut needed = 0u32;
                    let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                    let got = unsafe {
                        self.dupl.GetFramePointerShape(
                            self.shape_buf.len() as u32,
                            self.shape_buf.as_mut_ptr() as _,
                            &mut needed,
                            &mut shape,
                        )
                    };
                    if got.is_ok() {
                        if let Err(e) = cursor.set_shape(&shape, &self.shape_buf[..needed as usize])
                        {
                            tracing::debug!(error = %e, "cursor shape upload failed");
                        }
                    }
                }
            }
            // Release before handing the copy on: the copied texture is ours.
            let _ = unsafe { self.dupl.ReleaseFrame() };
            let hidden = crate::cursor_blend::HIDDEN.load(std::sync::atomic::Ordering::Relaxed)
                || crate::cursor_blend::LOCAL_CURSOR.load(std::sync::atomic::Ordering::Relaxed);
            if let Some(cursor) = self.cursor.as_ref().filter(|_| !hidden) {
                if let Err(e) = cursor.draw(&self.context, &texture, self.width, self.height) {
                    tracing::debug!(error = %e, "cursor blend failed");
                }
            }

            Ok(Some(TextureFrame { texture, ts_us: 0 }))
        }
    }

    /// Creates a D3D11 device suitable for both duplication and encoding.
    pub fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            windows::Win32::Graphics::Direct3D11::D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| anyhow!("D3D11CreateDevice: {e}"))?;
        let device = device.ok_or_else(|| anyhow!("no device"))?;
        // Capture (copy + cursor blend) and the encoder MFT share this device
        // from different threads.
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        Ok((device, context.ok_or_else(|| anyhow!("no context"))?))
    }

    /// Duplicates `output_index` on its own thread and forwards each new frame.
    ///
    /// `device_name` is the Windows display the caller wants (for example
    /// `\\.\DISPLAY64`); it is re-resolved on every reopen because attaching a
    /// monitor renumbers the DXGI outputs.
    ///
    /// `fps` == 0 means "every frame the compositor produces".
    pub fn start_display_duplication(
        device: ID3D11Device,
        device_name: Option<String>,
        output_index: u32,
        fps: u32,
        tx: SyncSender<TextureFrame>,
        stop: Arc<AtomicBool>,
        refresh: Arc<AtomicBool>,
    ) -> Result<std::thread::JoinHandle<()>> {
        let min_interval = if fps == 0 {
            Duration::ZERO
        } else {
            Duration::from_micros(1_000_000 / fps as u64)
        };
        let started = Instant::now();
        let handle = std::thread::Builder::new()
            .name("pd-capture-dxgi".into())
            .spawn(move || {
                // Windows refuses SetThreadDesktop on a thread that already
                // used the old desktop, so after a lock/UAC/logon switch the
                // same thread can never follow. Each capture run therefore gets
                // a fresh thread that attaches before touching anything.
                let mut failures = 0u32;
                while !stop.load(Ordering::Relaxed) {
                    let run = {
                        let device = device.clone();
                        let device_name = device_name.clone();
                        let tx = tx.clone();
                        let stop = stop.clone();
                        let refresh = refresh.clone();
                        std::thread::Builder::new()
                            .name("pd-capture-run".into())
                            .spawn(move || {
                                capture_run(
                                    &device,
                                    device_name.as_deref(),
                                    output_index,
                                    min_interval,
                                    started,
                                    &tx,
                                    &stop,
                                    &refresh,
                                    failures,
                                )
                            })
                    };
                    failures = match run.map(|h| h.join()) {
                        Ok(Ok(next)) => next,
                        _ => failures + 1,
                    };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if failures == 1 || failures % 25 == 0 {
                        tracing::warn!(
                            attempts = failures,
                            "capture stopped, restarting on a fresh thread"
                        );
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            })?;
        Ok(handle)
    }

    /// When the next frame may be taken. Counting from the previous due time
    /// keeps the average rate exact; after a pause it restarts from now.
    fn next_due(due: Instant, now: Instant, interval: Duration) -> Instant {
        if now > due + interval {
            now + interval
        } else {
            due + interval
        }
    }

    /// One capture run on the current (fresh) thread. Returns the failure
    /// count to carry over when duplication is lost.
    #[allow(clippy::too_many_arguments)]
    fn capture_run(
        device: &ID3D11Device,
        device_name: Option<&str>,
        output_index: u32,
        min_interval: Duration,
        started: Instant,
        tx: &SyncSender<TextureFrame>,
        stop: &AtomicBool,
        refresh: &AtomicBool,
        mut failures: u32,
    ) -> u32 {
        crate::system::keep_display_on();
        let mut dupl = match Duplicator::open(device, device_name, output_index) {
            Ok(d) => d,
            Err(e) => {
                if failures % 25 == 0 {
                    tracing::warn!(error = %e, "could not open duplication, retrying");
                }
                return failures + 1;
            }
        };
        let mut due = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            // Wake a little early and wait in AcquireNextFrame: sleeping the
            // whole interval overshoots the vblank and picks frames up late.
            let early = (due - min_interval / 8).saturating_duration_since(Instant::now());
            if !early.is_zero() {
                std::thread::sleep(early);
                continue;
            }
            match dupl.acquire(8) {
                Ok(Some(mut frame)) => {
                    if failures > 0 {
                        // The controller's decoder was likely starved
                        // while duplication was invalid; the first
                        // recovered frame has to be an IDR.
                        refresh.store(true, Ordering::Relaxed);
                    }
                    failures = 0;
                    frame.ts_us = started.elapsed().as_micros() as u64;
                    due = next_due(due, Instant::now(), min_interval);
                    if tx.try_send(frame).is_err() {
                        // Consumer is behind: keep the newest frame only.
                        tracing::trace!("capture frame dropped, consumer busy");
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!(error = %e, "capture lost");
                    return failures + 1;
                }
            }
        }
        failures
    }
}
