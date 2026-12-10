//! Full-resolution H.264/HEVC decoding through Media Foundation on Windows.
//!
//! The host streams the screen at panel resolution. The phone happily
//! downscales that in software because its own panel is smaller than the
//! picture, but a PC controller renders the frame at 1:1 and software
//! openh264 cannot keep up with 1080p60. Media Foundation hands the stream to
//! the GPU decoder (NVDEC/Quick Sync/AMF) and gives back either a D3D11
//! texture or NV12 system memory; both are converted to RGBA here so the rest
//! of the client keeps its single `pd_frame` upload path.
//!
//! A hardware decoder that cannot be configured (driver missing, protected
//! content, unsupported profile) is skipped, and the caller falls back to
//! openh264. Nothing in this module is fatal for the session.

use crate::Frame;
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFSample, IMFTransform, IMFVideoSampleAllocatorEx, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateVideoSampleAllocatorEx, MFMediaType_Video, MFStartup, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFSTARTUP_FULL,
    MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT, MF_E_NOTACCEPTING, MF_E_NO_EVENTS_AVAILABLE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

/// Media Foundation and COM are process-wide; starting them twice is legal but
/// wasteful, so the first decoder that needs them pays once.
fn ensure_media_foundation() -> Result<()> {
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let ok = *STARTED.get_or_init(|| unsafe {
        // A controller may already have initialised COM on this thread; both
        // RPC_E_CHANGED_MODE and S_FALSE are fine.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok()
            || MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok()
    });
    if ok {
        Ok(())
    } else {
        bail!("Media Foundation did not start");
    }
}

fn frame_size(width: u32, height: u32) -> u64 {
    ((width as u64) << 32) | height as u64
}

fn attr_u32(attrs: &IMFAttributes, key: &GUID) -> Option<u32> {
    unsafe { attrs.GetUINT32(key).ok() }
}

fn attr_u64(attrs: &IMFAttributes, key: &GUID) -> Option<u64> {
    unsafe { attrs.GetUINT64(key).ok() }
}

/// One configured Media Foundation decoder.
///
/// The transform is asynchronous on almost every hardware MFT, so input is
/// only accepted after `ProcessInput` stops returning `MF_E_NOTACCEPTING`;
/// that is the decoder's way of saying "drain an output first".
pub struct MfDecoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    allocator: Option<IMFVideoSampleAllocatorEx>,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    staging_desc: D3D11_TEXTURE2D_DESC,
    provides_samples: bool,
    output_hint: u32,
    uses_d3d: bool,
    name: String,
    codec: String,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
    stride: usize,
    rgba: Vec<u8>,
    nv12: Vec<u8>,
    pts: i64,
}

impl MfDecoder {
    /// Builds a decoder for `codec` ("h264" or "hevc") at the stream geometry.
    ///
    /// Only hardware transforms are considered: a software Media Foundation
    /// decoder would be no faster than the openh264 path we already have and
    /// adds another dependency on this machine's codec pack.
    pub fn new(codec: &str, width: u32, height: u32) -> Result<Self> {
        ensure_media_foundation()?;
        let subtype = match codec {
            "hevc" => MFVideoFormat_HEVC,
            _ => MFVideoFormat_H264,
        };
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            let levels = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("no D3D11 device with video support")?;
        }
        let device = device.ok_or_else(|| anyhow!("D3D11 returned no device"))?;
        let context = context.ok_or_else(|| anyhow!("D3D11 returned no context"))?;
        // The MFT drives this device from its own worker threads while we
        // copy and map frames from ours. Without multithread protection the
        // immediate context races and some drivers (AMD atidxx64) crash.
        unsafe {
            if let Ok(mt) = context.cast::<windows::Win32::Graphics::Direct3D11::ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let mut token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        unsafe {
            MFCreateDXGIDeviceManager(&mut token, &mut manager)
                .context("MFCreateDXGIDeviceManager")?;
        }
        let manager = manager.ok_or_else(|| anyhow!("no DXGI device manager"))?;
        unsafe { manager.ResetDevice(&device, token).context("ResetDevice")? };

        // Most drivers expose the decoder as a hardware MFT. Intel and some
        // AMD systems instead register Microsoft's decoder, which is still
        // GPU-accelerated through DXVA once it gets a D3D11 device manager.
        // Try hardware transforms first, then the full list.
        let mut activations = enumerate_decoders(&input, MFT_ENUM_FLAG_HARDWARE)?;
        let mut all = enumerate_decoders(&input, MFT_ENUM_FLAG_ALL)?;
        activations.append(&mut all);
        if activations.is_empty() {
            bail!("no {codec} decoder is registered");
        }

        let mut last = None;
        let mut tried: Vec<String> = Vec::new();
        for activate in activations {
            let name = activate_name(&activate);
            if tried.contains(&name) {
                continue;
            }
            tried.push(name.clone());
            match Self::configure(
                &activate, &name, codec, width, height, &device, &context, &manager,
            ) {
                Ok(decoder) => return Ok(decoder),
                Err(e) => {
                    tracing::info!(decoder = %name, error = %e, "hardware decoder rejected");
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("no usable hardware {codec} decoder")))
    }

    #[allow(clippy::too_many_arguments)]
    fn configure(
        activate: &IMFActivate,
        name: &str,
        codec: &str,
        width: u32,
        height: u32,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        manager: &IMFDXGIDeviceManager,
    ) -> Result<Self> {
        unsafe {
            // Asynchronous MFTs refuse to be used until this attribute is set,
            // and ActivateObject fails with MF_E_UNSUPPORTED_BYTESTREAM_TYPE
            // otherwise.
            if let Ok(attrs) = activate.cast::<IMFAttributes>() {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
            let transform: IMFTransform = activate
                .ActivateObject()
                .with_context(|| format!("ActivateObject for {name}"))?;

            let attrs = transform.GetAttributes().ok();
            // Without low-latency mode the decoder holds pictures back for
            // reordering, so on a still desktop the first image only shows up
            // once a few more frames arrive, and every frame lags in games.
            if let Some(a) = attrs.as_ref() {
                let _ = a.SetUINT32(&windows::Win32::Media::MediaFoundation::MF_LOW_LATENCY, 1);
            }
            let is_async = attrs
                .as_ref()
                .and_then(|a| attr_u32(a, &MF_TRANSFORM_ASYNC))
                .unwrap_or(0)
                != 0;
            let d3d_aware = attrs
                .as_ref()
                .and_then(|a| attr_u32(a, &MF_SA_D3D11_AWARE))
                .unwrap_or(0)
                != 0;

            let subtype = if codec == "hevc" {
                MFVideoFormat_HEVC
            } else {
                MFVideoFormat_H264
            };
            let width = width.max(16);
            let height = height.max(16);

            let input_type = MFCreateMediaType()?;
            input_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            input_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size(width, height))?;
            input_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform
                .SetInputType(0, &input_type, 0)
                .with_context(|| format!("SetInputType on {name}"))?;

            let output_type = MFCreateMediaType()?;
            output_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            output_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size(width, height))?;
            output_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let output_type = match transform.SetOutputType(0, &output_type, 0) {
                Ok(()) => output_type,
                Err(e) if d3d_aware => {
                    // Some decoders only accept a DXGI output type once they
                    // know which device will own the textures.
                    transform
                        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
                    transform
                        .SetOutputType(0, &output_type, 0)
                        .with_context(|| format!("SetOutputType on {name} ({e})"))?;
                    output_type
                }
                Err(e) => return Err(e).with_context(|| format!("SetOutputType on {name}")),
            };

            if d3d_aware {
                transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            }

            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & 0x100 != 0; // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES
            let hint = info.cbSize;

            let allocator = if d3d_aware && !provides_samples {
                let mut ptr: *mut c_void = std::ptr::null_mut();
                MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut ptr)?;
                let allocator = IMFVideoSampleAllocatorEx::from_raw(ptr);
                allocator.SetDirectXManager(manager)?;
                let attrs: IMFAttributes = {
                    let mut attrs = None;
                    MFCreateAttributes(&mut attrs, 2)?;
                    attrs.ok_or_else(|| anyhow!("no allocator attributes"))?
                };
                attrs.SetUINT32(&MF_SA_D3D11_AWARE, 1)?;
                allocator.InitializeSampleAllocatorEx(8, 16, &attrs, &output_type)?;
                Some(allocator)
            } else {
                None
            };

            if is_async {
                transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            }
            let events = if is_async {
                transform.cast::<IMFMediaEventGenerator>().ok()
            } else {
                None
            };

            let mut decoder = Self {
                transform,
                events,
                allocator,
                device: device.clone(),
                context: context.clone(),
                staging: None,
                staging_desc: D3D11_TEXTURE2D_DESC::default(),
                provides_samples,
                output_hint: hint,
                uses_d3d: d3d_aware,
                name: name.to_string(),
                codec: codec.to_string(),
                visible_w: width,
                visible_h: height,
                coded_w: width,
                coded_h: height,
                stride: width as usize,
                rgba: Vec::new(),
                nv12: Vec::new(),
                pts: 0,
            };
            decoder.refresh_geometry();
            Ok(decoder)
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// True when the decoder writes into D3D11 textures, i.e. when the GPU
    /// does the work instead of a CPU-only Media Foundation fallback.
    pub fn is_hardware(&self) -> bool {
        self.uses_d3d
    }

    /// Re-reads the negotiated output type so conversion uses the real coded
    /// size (H.264 pads 1080 to 1088) and stride.
    fn refresh_geometry(&mut self) {
        unsafe {
            let Ok(ty) = self.transform.GetOutputCurrentType(0) else {
                return;
            };
            if let Some(size) = attr_u64(&ty, &MF_MT_FRAME_SIZE) {
                let (w, h) = ((size >> 32) as u32, size as u32);
                if w >= 16 && h >= 16 {
                    self.coded_w = w;
                    self.coded_h = h;
                }
            }
            if let Some(stride) = attr_u32(&ty, &MF_MT_DEFAULT_STRIDE) {
                let stride = (stride as i32).unsigned_abs() as usize;
                if stride >= self.coded_w as usize {
                    self.stride = stride;
                }
            } else {
                self.stride = self.coded_w as usize;
            }
            self.visible_w = self.visible_w.min(self.coded_w);
            self.visible_h = self.visible_h.min(self.coded_h);
        }
    }

    /// Feeds one Annex-B access unit. Returns the newest picture the decoder
    /// produced, if any: an encoder in steady state emits one per input, but
    /// the first packets may only prime the pipeline.
    pub fn decode(&mut self, au: &[u8], seq: u64) -> Result<Option<Frame>> {
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(au.len() as u32)?;
            let mut dst: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut dst, None, None)?;
            std::ptr::copy_nonoverlapping(au.as_ptr(), dst, au.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(au.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            // Timestamps need only be monotonic; the client renders the newest
            // frame and never seeks.
            sample.SetSampleTime(self.pts)?;
            self.pts = self.pts.saturating_add(166_666);
            sample
        };
        self.feed(&sample)?;
        self.drain(seq)
    }

    fn feed(&mut self, sample: &IMFSample) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(40);
        loop {
            match unsafe { self.transform.ProcessInput(0, sample, 0) } {
                Ok(()) => return Ok(()),
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    // The MFT holds enough input. Pull events (async) or the
                    // picture itself (sync) and try again.
                    let _ = self.drain(u64::MAX)?;
                    self.pump_events(Duration::from_millis(1));
                    if Instant::now() > deadline {
                        bail!("decoder stayed busy for 40 ms");
                    }
                }
                Err(e) => return Err(anyhow!("ProcessInput: {e}")),
            }
        }
    }

    fn pump_events(&mut self, timeout: Duration) {
        let Some(events) = &self.events else {
            return;
        };
        let deadline = Instant::now() + timeout;
        loop {
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(_) => continue,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return,
            }
        }
    }

    /// Pulls finished pictures out of the decoder until it asks for input.
    fn drain(&mut self, seq: u64) -> Result<Option<Frame>> {
        let mut newest = None;
        for _ in 0..8 {
            match self.process_output() {
                Ok(Some(sample)) => {
                    if seq != u64::MAX {
                        newest = Some(self.copy_frame(&sample, seq)?);
                    }
                    self.pump_events(Duration::from_millis(1));
                }
                Ok(None) => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.renegotiate()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => return Err(anyhow!("ProcessOutput: {e}")),
            }
        }
        Ok(newest)
    }

    fn process_output(&mut self) -> windows::core::Result<Option<IMFSample>> {
        let provided = if self.provides_samples {
            None
        } else if let Some(allocator) = &self.allocator {
            unsafe { Some(allocator.AllocateSample()?) }
        } else {
            let size = if self.output_hint > 0 {
                self.output_hint
            } else {
                (self.coded_w * self.coded_h * 3 / 2).max(1)
            };
            unsafe {
                let buffer = MFCreateMemoryBuffer(size)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                Some(sample)
            }
        };
        let mut out = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(provided.clone()),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        let mut status = 0u32;
        let result = unsafe {
            self.transform
                .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status)
        };
        // Own the sample exactly once, never let the ManuallyDrop leak.
        let sample = unsafe { std::mem::ManuallyDrop::take(&mut out.pSample) };
        let sample = sample.or(provided);
        match result {
            Ok(()) => Ok(sample),
            Err(e) => Err(e),
        }
    }

    fn renegotiate(&mut self) -> Result<()> {
        unsafe {
            let Ok(ty) = self.transform.GetOutputAvailableType(0, 0) else {
                bail!("decoder offered no output type");
            };
            self.transform.SetOutputType(0, &ty, 0)?;
            if let Some(allocator) = &self.allocator {
                allocator.UninitializeSampleAllocator().ok();
                let attrs: IMFAttributes = {
                    let mut attrs = None;
                    MFCreateAttributes(&mut attrs, 1)?;
                    attrs.ok_or_else(|| anyhow!("no allocator attributes"))?
                };
                attrs.SetUINT32(&MF_SA_D3D11_AWARE, 1)?;
                allocator.InitializeSampleAllocatorEx(8, 16, &attrs, &ty)?;
            }
        }
        self.staging = None;
        self.refresh_geometry();
        Ok(())
    }

    fn copy_frame(&mut self, sample: &IMFSample, seq: u64) -> Result<Frame> {
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        if self.uses_d3d {
            self.read_texture(&buffer)?;
        } else {
            self.read_memory(&buffer)?;
        }
        let (w, h) = (self.visible_w as usize, self.visible_h as usize);
        let len = w * h * 4;
        if self.rgba.len() != len {
            self.rgba.resize(len, 0);
        }
        let stride = self.stride;
        let coded_h = self.coded_h as usize;
        let nv12 = &self.nv12;
        if nv12.len() < stride * coded_h * 3 / 2 {
            bail!("decoded buffer is shorter than the picture");
        }
        let uv = &nv12[stride * coded_h..];
        let rgba = &mut self.rgba;
        for y in 0..h {
            let yy = y * stride;
            let uvy = (y / 2) * stride;
            let row = y * w * 4;
            for x in 0..w {
                let c = nv12[yy + x] as i32;
                let ux = uvy + (x & !1);
                let u = uv[ux] as i32 - 128;
                let v = uv[ux + 1] as i32 - 128;
                let r = c + ((359 * v) >> 8);
                let g = c - ((88 * u + 183 * v) >> 8);
                let b = c + ((454 * u) >> 8);
                let i = row + x * 4;
                rgba[i] = r.clamp(0, 255) as u8;
                rgba[i + 1] = g.clamp(0, 255) as u8;
                rgba[i + 2] = b.clamp(0, 255) as u8;
                rgba[i + 3] = 255;
            }
        }
        Ok(Frame {
            width: w as u32,
            height: h as u32,
            rgba: std::mem::take(&mut self.rgba),
            seq,
        })
    }

    fn read_memory(&mut self, buffer: &IMFMediaBuffer) -> Result<()> {
        unsafe {
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let stride = self.stride;
            let coded_h = self.coded_h as usize;
            let needed = stride * coded_h * 3 / 2;
            if (len as usize) < needed {
                buffer.Unlock()?;
                bail!("NV12 buffer is {len} bytes, need {needed}");
            }
            self.nv12.resize(needed, 0);
            std::ptr::copy_nonoverlapping(ptr, self.nv12.as_mut_ptr(), needed);
            buffer.Unlock()?;
        }
        Ok(())
    }

    fn read_texture(&mut self, buffer: &IMFMediaBuffer) -> Result<()> {
        unsafe {
            let dxgi: IMFDXGIBuffer = buffer.cast()?;
            let subresource = dxgi.GetSubresourceIndex()?;
            let mut raw: *mut c_void = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            if raw.is_null() {
                bail!("decoder sample has no texture");
            }
            let texture = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12 && desc.Format != DXGI_FORMAT_P010 {
                bail!("decoder returned an unsupported texture format");
            }
            let recreate = self.staging.is_none()
                || self.staging_desc.Width != desc.Width
                || self.staging_desc.Height != desc.Height
                || self.staging_desc.Format != desc.Format;
            if recreate {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut staging = None;
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
                let staging = staging.ok_or_else(|| anyhow!("no staging texture"))?;
                self.staging = Some(staging);
                self.staging_desc = staging_desc;
            }
            let staging = self.staging.as_ref().expect("staging texture just created");
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, subresource, None);
            let mut mapped = Default::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row_pitch = mapped.RowPitch as usize;
            if desc.Format == DXGI_FORMAT_P010 {
                // 10-bit is out of scope for the SDR stream the host produces;
                // refuse rather than render a wrong-colour picture.
                self.context.Unmap(staging, 0);
                bail!("P010 output is not supported");
            }
            let coded_h = self.coded_h as usize;
            // Only copy what the staging texture really holds. A driver that
            // hands back a surface smaller than the negotiated type would
            // otherwise make us read past the end of the mapped region.
            if (desc.Width as usize) < self.coded_w as usize || (desc.Height as usize) < coded_h {
                let actual = (desc.Width, desc.Height);
                let expected = (self.coded_w, self.coded_h);
                self.context.Unmap(staging, 0);
                bail!(
                    "decoder texture is {}x{}, smaller than the negotiated {}x{}",
                    actual.0,
                    actual.1,
                    expected.0,
                    expected.1
                );
            }
            let needed = row_pitch * coded_h * 3 / 2;
            self.nv12.resize(needed, 0);
            std::ptr::copy_nonoverlapping(
                mapped.pData as *const u8,
                self.nv12.as_mut_ptr(),
                needed,
            );
            self.context.Unmap(staging, 0);
            self.stride = row_pitch;
        }
        Ok(())
    }
}

impl Drop for MfDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Some(allocator) = &self.allocator {
                let _ = allocator.UninitializeSampleAllocator();
            }
        }
    }
}

fn activate_name(activate: &IMFActivate) -> String {
    unsafe {
        let len = activate
            .GetStringLength(&windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute)
            .unwrap_or(0);
        if len == 0 {
            return "hardware decoder".into();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let mut written = 0u32;
        if activate
            .GetString(
                &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                &mut buf,
                Some(&mut written),
            )
            .is_ok()
        {
            String::from_utf16_lossy(&buf[..written as usize])
        } else {
            "hardware decoder".into()
        }
    }
}

fn enumerate_decoders(
    input: &MFT_REGISTER_TYPE_INFO,
    filter: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
) -> Result<Vec<IMFActivate>> {
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            filter | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(input as *const _),
            None,
            &mut ptr,
            &mut count,
        )?;
    }
    if ptr.is_null() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(count as usize);
    unsafe {
        for item in std::slice::from_raw_parts(ptr, count as usize) {
            if let Some(activate) = item.clone() {
                out.push(activate);
            }
        }
        CoTaskMemFree(Some(ptr as *const c_void));
    }
    Ok(out)
}

impl std::fmt::Debug for MfDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MfDecoder")
            .field("name", &self.name)
            .field("codec", &self.codec)
            .field("size", &(self.visible_w, self.visible_h))
            .field("coded", &(self.coded_w, self.coded_h))
            .field("stride", &self.stride)
            .finish()
    }
}
