//! Media Foundation H.264 encoder.
//!
//! This module exists because software OpenH264 tops out around 13 fps at
//! 1080p, which is unusable for a remote desktop. Windows exposes the GPU
//! encoders as Media Foundation transforms (AMD AMF, NVIDIA NVENC, Intel QSV,
//! Microsoft AVC DX12), so we enumerate them, prefer hardware, and fall back
//! to the software MFT.
//!
//! The MFT is driven synchronously from the caller's thread: hardware MFTs are
//! asynchronous (event driven), so `encode_bgra` pumps the transform's event
//! queue until it asks for input, then drains every produced sample.

#![cfg(windows)]

use crate::encode::{EncodedFrame, VideoCodec};
use anyhow::{anyhow, bail, Result};
use std::sync::OnceLock;
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_MAP_WRITE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, CODECAPI_AVEncCommonBufferSize,
    CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncCommonRealTime, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoMaxKeyframeDistance, ICodecAPI,
    IMFActivate, IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator,
    IMFSample, IMFTransform, METransformHaveOutput, METransformNeedInput,
    MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFStartup, MFTEnumEx, MFVideoFormat_ARGB32,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFSTARTUP_FULL, MFSTARTUP_LITE,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

/// `Pack2UINT32AsUINT64` from mfapi.h: Media Foundation packs frame sizes and
/// ratios into a single 64-bit attribute value.
/// In-flight frames the GPU encoder may still be reading.
const SLOTS: usize = 3;

fn pack2(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// Hardware MFTs refuse system memory: they want DXGI surfaces from their D3D11
/// device. This owns that device and one reusable NV12 texture.
struct D3dInput {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Ping-pong slots: the encoder may still sample the texture we handed it
    /// last frame, so each in-flight frame gets its own staging + GPU pair.
    slots: Vec<(ID3D11Texture2D, ID3D11Texture2D)>,
    next_slot: usize,
    width: usize,
    height: usize,
    /// True when the textures hold BGRA and the GPU converts the colour.
    bgra: bool,
}

impl D3dInput {
    fn new(
        transform: &IMFTransform,
        width: u32,
        height: u32,
        bgra: bool,
        device: &ID3D11Device,
    ) -> Result<Self> {
        // A shared device lets capture and encode share textures with no copy.
        let context: ID3D11DeviceContext = unsafe { device.GetImmediateContext() }?;
        let device = device.clone();

        let mut token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }
            .map_err(|e| anyhow!("MFCreateDXGIDeviceManager: {e}"))?;
        let manager = manager.ok_or_else(|| anyhow!("no DXGI device manager"))?;
        unsafe {
            manager
                .ResetDevice(&device, token)
                .map_err(|e| anyhow!("ResetDevice: {e}"))?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(|e| anyhow!("SetD3DManager: {e}"))?;
        }

        // Staging textures are CPU-writable; the default-usage copies are what
        // the encoder samples. BGRA in means the GPU does the colour conversion.
        let format = if bgra {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            DXGI_FORMAT_NV12
        };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32 | D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut slots = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let mut staging: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
                .map_err(|e| anyhow!("CreateTexture2D(staging): {e}"))?;
            let staging = staging.ok_or_else(|| anyhow!("no staging texture"))?;

            let mut desc = staging_desc;
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            desc.CPUAccessFlags = 0;
            let mut texture: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
                .map_err(|e| anyhow!("CreateTexture2D(input): {e}"))?;
            let texture = texture.ok_or_else(|| anyhow!("no input texture"))?;
            slots.push((staging, texture));
        }

        Ok(Self {
            device,
            context,
            slots,
            next_slot: 0,
            width: width as usize,
            height: height as usize,
            bgra,
        })
    }

    /// Wraps a texture that already lives on this device: no copy at all.
    ///
    /// This is the path a game capture uses. The encoder reads the texture the
    /// compositor just wrote, so the only GPU work per frame is the encode.
    fn texture_sample(&self, texture: &ID3D11Texture2D) -> Result<IMFSample> {
        let buffer =
            unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)? };
        let sample: IMFSample = unsafe { MFCreateSample()? };
        unsafe { sample.AddBuffer(&buffer)? };
        Ok(sample)
    }

    /// Uploads one frame and wraps the surface in a Media Foundation sample.
    ///
    /// The pixels are written once, straight into the mapped staging texture:
    /// BGRA is a plain row copy, NV12 is converted in place. Anything else costs
    /// a second full-frame pass, which is what 4K cannot afford.
    fn sample(&mut self, bgra: &[u8]) -> Result<IMFSample> {
        let (staging, texture) = self.slots[self.next_slot].clone();
        self.next_slot = (self.next_slot + 1) % self.slots.len();
        let mut mapped = Default::default();
        unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))?
        };
        let pitch = mapped.RowPitch as usize;
        let base = mapped.pData as *mut u8;
        let (w, h) = (self.width, self.height);
        unsafe {
            if self.bgra {
                let row_bytes = w * 4;
                for row in 0..h {
                    std::ptr::copy_nonoverlapping(
                        bgra.as_ptr().add(row * row_bytes),
                        base.add(row * pitch),
                        row_bytes,
                    );
                }
            } else {
                // BT.709 limited-range Y plus interleaved U/V, written directly.
                let (y_out, uv_out) = (base, base.add(h * pitch));
                for y in 0..h {
                    let src = bgra.as_ptr().add(y * w * 4);
                    let dst = y_out.add(y * pitch);
                    for x in 0..w {
                        let px = src.add(x * 4);
                        let b = *px as i32;
                        let g = *px.add(1) as i32;
                        let r = *px.add(2) as i32;
                        let luma = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                        *dst.add(x) = luma.clamp(16, 235) as u8;
                    }
                }
                for y in (0..h).step_by(2) {
                    let dst = uv_out.add((y / 2) * pitch);
                    for x in (0..w).step_by(2) {
                        let mut u_sum = 0i32;
                        let mut v_sum = 0i32;
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let px = bgra.as_ptr().add(((y + dy) * w + x + dx) * 4);
                                let b = *px as i32;
                                let g = *px.add(1) as i32;
                                let r = *px.add(2) as i32;
                                u_sum += ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                                v_sum += ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                            }
                        }
                        *dst.add(x) = (u_sum / 4).clamp(16, 240) as u8;
                        *dst.add(x + 1) = (v_sum / 4).clamp(16, 240) as u8;
                    }
                }
            }
            self.context.Unmap(&staging, 0);
            self.context.CopyResource(&texture, &staging);
        }
        let buffer =
            unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, 0, false)? };
        let sample: IMFSample = unsafe { MFCreateSample()? };
        unsafe { sample.AddBuffer(&buffer)? };
        Ok(sample)
    }
}

/// One MF platform initialisation for the process.
fn ensure_mf() -> Result<()> {
    static STARTED: OnceLock<bool> = OnceLock::new();
    let ok = *STARTED.get_or_init(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok()
            || MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok()
    });
    if ok {
        Ok(())
    } else {
        Err(anyhow!("Media Foundation failed to start"))
    }
}

pub struct MfEncoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    output_provides_samples: bool,
    output_size_hint: u32,
    need_input: bool,
    /// Frames in a row that came out only after the next input. Such an encoder
    /// really holds pictures, so waiting for them would only cost time.
    late_outputs: u32,
    width: u32,
    height: u32,
    fps: u32,
    /// True when we feed NV12 planes instead of BGRA.
    input_nv12: bool,
    force_keyframe: bool,
    frames: u64,
    keyframes: u64,
    /// Media Foundation sample clock, in 100 ns units.
    time: i64,
    nv12: Vec<u8>,
    d3d: Option<D3dInput>,
    /// Encoded chunks produced while we were waiting for input capacity.
    pending: Vec<EncodedFrame>,
    name: String,
    hardware: bool,
    codec: VideoCodec,
}

impl std::fmt::Debug for MfEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MfEncoder")
            .field("name", &self.name)
            .field("hardware", &self.hardware)
            .field("codec", &self.codec)
            .field("input_nv12", &self.input_nv12)
            .field("size", &(self.width, self.height))
            .finish()
    }
}

impl MfEncoder {
    pub fn new(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
    ) -> Result<Self> {
        Self::build_with(width, height, bitrate_bps, fps, codec, None)
    }

    /// Same, but the encoder reads textures from `device`.
    ///
    /// Capture creates the device and renders into it, so the encoder must use
    /// that exact device or every frame needs a copy between two GPUs.
    pub fn new_shared(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
    ) -> Result<Self> {
        Self::build_with(width, height, bitrate_bps, fps, codec, Some(device.clone()))
    }

    fn build_with(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
        shared: Option<ID3D11Device>,
    ) -> Result<Self> {
        ensure_mf()?;
        // PD_FORCE_SW_MFT=1 pins the software Media Foundation encoder, which is
        // how the async/sync driver code gets exercised without a GPU.
        let force_sw = std::env::var("PD_FORCE_SW_MFT")
            .map(|v| v == "1")
            .unwrap_or(false);
        if force_sw {
            if codec != VideoCodec::H264 {
                tracing::warn!(codec = codec.as_str(), "software MFT only encodes H.264");
            }
            return Self::build_any(
                width,
                height,
                bitrate_bps,
                fps,
                VideoCodec::H264,
                true,
                false,
                shared.as_ref(),
            );
        }
        // An encoder only accepts the GPU it belongs to. With a shared device
        // that GPU is fixed; otherwise every adapter is worth a try, and system
        // memory (no device) comes last.
        let devices: Vec<Option<ID3D11Device>> = match &shared {
            Some(device) => vec![Some(device.clone())],
            None => crate::capture_dxgi::adapter_devices()
                .into_iter()
                .map(Some)
                .chain([None])
                .collect(),
        };
        // BGRA in means the transform does the colour conversion itself; NV12
        // is the fallback for MFTs that only accept YUV from system memory.
        // AMD's HEVC MFT faults on NV12 surfaces from the D3D allocator, so it
        // stays on the BGRA path that both it and the H.264 MFT accept.
        let order: &[bool] = if codec == VideoCodec::Hevc {
            &[false]
        } else {
            &[false, true]
        };
        let mut last_err = None;
        for device in &devices {
            for &nv12 in order {
                match Self::build_any(
                    width,
                    height,
                    bitrate_bps,
                    fps,
                    codec,
                    nv12,
                    true,
                    device.as_ref(),
                ) {
                    Ok(enc) => return Ok(enc),
                    Err(e) => last_err = Some(e),
                }
            }
        }
        // The software MFT cannot read textures, so it is no use to a caller
        // that shares a device.
        if shared.is_some() {
            return Err(last_err.unwrap_or_else(|| anyhow!("no encoder for the capture GPU")));
        }
        // Software MFT as the last resort. It only speaks H.264, so a HEVC
        // request degrades to H.264 rather than failing the session.
        Self::build_any(
            width,
            height,
            bitrate_bps,
            fps,
            VideoCodec::H264,
            true,
            false,
            None,
        )
        .map_err(|e| last_err.unwrap_or(e))
    }

    /// Tries every matching MFT in turn. A PC with two GPUs lists both vendors'
    /// encoders and the first is often the one that does not drive the screen.
    #[allow(clippy::too_many_arguments)]
    fn build_any(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
        input_nv12: bool,
        want_hardware: bool,
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        let input = if input_nv12 {
            MFVideoFormat_NV12
        } else {
            MFVideoFormat_ARGB32
        };
        let output = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let mut last_err = anyhow!("no usable encoder MFT");
        for (activate, name, hardware) in pick_mfts(input, output, want_hardware)? {
            match Self::build(
                width,
                height,
                bitrate_bps,
                fps,
                codec,
                input_nv12,
                (activate, name.clone(), hardware),
                device,
            ) {
                Ok(enc) => return Ok(enc),
                Err(e) => {
                    tracing::info!(mft = %name, input_nv12, gpu = device.is_some(), error = %e, "encoder rejected, trying the next one");
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
        input_nv12: bool,
        (activate, name, hardware): (IMFActivate, String, bool),
        device: Option<&ID3D11Device>,
    ) -> Result<Self> {
        let input_subtype = if input_nv12 {
            MFVideoFormat_NV12
        } else {
            MFVideoFormat_ARGB32
        };
        let output_subtype = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        let transform: IMFTransform = unsafe { activate.ActivateObject()? };

        // Async MFTs refuse SetInputType/SetOutputType until unlocked.
        let attrs: IMFAttributes = unsafe { transform.GetAttributes()? };
        let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC as *const _) }
            .map(|v| v != 0)
            .unwrap_or(false);
        if is_async {
            unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK as *const _, 1)? };
        }

        // Hardware MFTs consume DXGI surfaces, not system memory. If the
        // transform advertises D3D11 awareness, give it a device manager and
        // upload NV12 into a texture instead.
        let d3d_aware = unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE as *const _) }
            .map(|v| v != 0)
            .unwrap_or(false);
        // A caller that names a device needs textures on it, so refusing that
        // device is a failure here, not a reason to fall back to system memory.
        let d3d = match device {
            Some(_) if !d3d_aware => bail!("encoder does not read D3D11 textures"),
            Some(device) => Some(D3dInput::new(
                &transform,
                width,
                height,
                !input_nv12,
                device,
            )?),
            None => None,
        };

        if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
            // Low latency, constant bitrate, no B frames: a remote desktop must
            // never trade latency for compression efficiency.
            let _ = unsafe {
                codec_api.SetValue(&CODECAPI_AVEncCommonLowLatency as *const _, &var_bool(true))
            };
            let _ = unsafe {
                codec_api.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode as *const _,
                    &var_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
                )
            };
            let _ = unsafe {
                codec_api.SetValue(
                    &CODECAPI_AVEncCommonMeanBitRate as *const _,
                    &var_u32(bitrate_bps),
                )
            };
            let _ = unsafe {
                codec_api.SetValue(
                    &CODECAPI_AVEncMPVDefaultBPictureCount as *const _,
                    &var_u32(0),
                )
            };
            let _ = unsafe {
                codec_api.SetValue(
                    &CODECAPI_AVEncCommonQualityVsSpeed as *const _,
                    &var_u32(30),
                )
            };
            // Realtime mode plus an unbounded GOP: an IDR is only produced when
            // the controller asks for one, so a still desktop costs almost
            // nothing and recovery does not wait for a periodic keyframe.
            let _ = unsafe {
                codec_api.SetValue(&CODECAPI_AVEncCommonRealTime as *const _, &var_bool(true))
            };
            let _ = unsafe {
                codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize as *const _, &var_u32(u32::MAX))
            };
            let _ = unsafe {
                codec_api.SetValue(
                    &CODECAPI_AVEncVideoMaxKeyframeDistance as *const _,
                    &var_u32(u32::MAX),
                )
            };
            // Small VBV (~4 frames at 60 fps) so a burst or scene change cannot
            // queue more than a few frames' worth of data on the link.
            let _ = unsafe {
                codec_api.SetValue(
                    &CODECAPI_AVEncCommonBufferSize as *const _,
                    &var_u32((bitrate_bps / 15).max(1)),
                )
            };
        }

        let out_type = unsafe { MFCreateMediaType()? };
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &output_subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // H.264 Main (77) has the widest decoder support; HEVC Main is 1.
            out_type.SetUINT32(
                &MF_MT_MPEG2_PROFILE,
                if codec == VideoCodec::Hevc { 1 } else { 77 },
            )?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack2(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack2(fps, 1))?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
            transform.SetOutputType(0, &out_type, 0)?;
        }

        let in_type = unsafe { MFCreateMediaType()? };
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &input_subtype)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack2(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack2(fps, 1))?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
            if !input_nv12 {
                // Negative stride: top-down BGRA, matching the capture buffer.
                in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, (-(width as i32 * 4)) as u32)?;
            }
            transform.SetInputType(0, &in_type, 0)?;
        }

        let stream_info = unsafe { transform.GetOutputStreamInfo(0)? };
        // Hardware MFTs hand out their own output samples; forcing a
        // caller-supplied buffer on them makes ProcessOutput fail with
        // E_UNEXPECTED (0x8000FFFF), which is what AMD's encoder does.
        let flags = stream_info.dwFlags;
        let provides = flags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let can_provide = flags & MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32 != 0;
        tracing::debug!(
            provides_samples = provides,
            can_provide_samples = can_provide,
            size = stream_info.cbSize,
            "encoder output stream info"
        );

        let events = if is_async {
            Some(transform.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };

        unsafe {
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        let mut enc = Self {
            transform,
            events,
            output_provides_samples: provides,
            output_size_hint: stream_info.cbSize.max(2 * 1024 * 1024),
            need_input: true,
            late_outputs: 0,
            width,
            height,
            fps,
            input_nv12,
            force_keyframe: false,
            frames: 0,
            keyframes: 0,
            time: 0,
            nv12: Vec::new(),
            d3d,
            pending: Vec::new(),
            name,
            hardware,
            codec,
        };
        // Prove the transform actually encodes before the session starts: some
        // vendor MFTs accept every type and then fail at the first frame, and a
        // dead encoder discovered mid-session means a black screen for the user.
        let probe = vec![0u8; (width * height * 4) as usize];
        let mut produced = 0usize;
        // AMD's HEVC MFT buffers several frames before it emits anything, so
        // the warm-up has to be longer than the H.264 one.
        let warmup = if codec == VideoCodec::Hevc { 16 } else { 3 };
        for _ in 0..warmup {
            produced += enc
                .encode_bgra(&probe)
                .map_err(|e| anyhow!("encoder smoke test failed: {e}"))?
                .len();
        }
        if produced == 0 {
            bail!("encoder smoke test produced no bitstream");
        }
        enc.frames = 0;
        enc.keyframes = 0;
        enc.time = 0;
        Ok(enc)
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.frames, self.keyframes)
    }

    pub fn request_keyframe(&mut self) {
        // Applied on the next frame, when there is a sample to attach it to.
        self.force_keyframe = true;
    }

    /// Changes the CBR target on a running encoder. Returns false when the
    /// MFT refuses, in which case the caller should build a new one.
    pub fn set_bitrate(&mut self, bitrate_bps: u32) -> bool {
        let Ok(codec) = self.transform.cast::<ICodecAPI>() else {
            return false;
        };
        unsafe {
            codec
                .SetValue(
                    &CODECAPI_AVEncCommonMeanBitRate as *const _,
                    &var_u32(bitrate_bps),
                )
                .is_ok()
        }
    }

    /// The D3D11 device the encoder reads from. Capture must hand over textures
    /// created on this device for the zero-copy path to apply.
    pub fn device(&self) -> Option<ID3D11Device> {
        self.d3d.as_ref().map(|d| d.device.clone())
    }

    pub fn encode_bgra(&mut self, bgra: &[u8]) -> Result<Vec<EncodedFrame>> {
        if bgra.len() < (self.width * self.height * 4) as usize {
            bail!("short BGRA frame: {} bytes", bgra.len());
        }

        self.apply_forced_keyframe();
        let sample = self.build_sample(bgra)?;
        self.encode_sample(sample)
    }

    /// Encodes a texture that already lives on this encoder's D3D11 device.
    ///
    /// Nothing is copied to the CPU: the transform samples the captured texture
    /// directly, which is how the hardware encoder keeps up with 4K.
    pub fn encode_texture(&mut self, texture: &ID3D11Texture2D) -> Result<Vec<EncodedFrame>> {
        let sample = match self.d3d.as_ref() {
            Some(d3d) => d3d.texture_sample(texture)?,
            None => bail!("encoder has no D3D11 input path"),
        };
        self.apply_forced_keyframe();
        self.encode_sample(sample)
    }

    /// Hands one texture to the transform without waiting for its output.
    ///
    /// Hardware encoders run a frame or two behind: blocking on every frame
    /// serialises input and encode and halves the achievable frame rate.
    /// Returns false when the transform is busy and the frame was not taken.
    pub fn try_submit_texture(&mut self, texture: &ID3D11Texture2D) -> Result<bool> {
        let sample = match self.d3d.as_ref() {
            Some(d3d) => d3d.texture_sample(texture)?,
            None => bail!("encoder has no D3D11 input path"),
        };
        self.apply_forced_keyframe();
        let dur = 10_000_000i64 / self.fps.max(1) as i64;
        unsafe {
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(dur)?;
        }
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => {
                self.time += dur;
                self.frames += 1;
                Ok(true)
            }
            Err(e) if e.code() == windows::Win32::Media::MediaFoundation::MF_E_NOTACCEPTING => {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Collects whatever output the transform already has, without blocking.
    pub fn drain(&mut self) -> Result<Vec<EncodedFrame>> {
        let mut out = std::mem::take(&mut self.pending);
        let Some(events) = self.events.clone() else {
            out.extend(self.collect()?);
            return Ok(out);
        };
        // Flag 1 = do not wait for the event.
        loop {
            match unsafe { events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(1)) } {
                Ok(event) => {
                    let kind = unsafe { event.GetType()? };
                    if kind == METransformHaveOutput.0 as u32 {
                        out.extend(self.collect_once()?);
                    } else if kind == METransformNeedInput.0 as u32 {
                        self.need_input = true;
                    }
                }
                Err(_) => break,
            }
        }
        Ok(out)
    }

    fn apply_forced_keyframe(&mut self) {
        if self.force_keyframe {
            self.force_keyframe = false;
            if let Ok(codec) = self.transform.cast::<ICodecAPI>() {
                let _ = unsafe {
                    codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame as *const _, &var_u32(1))
                };
            }
        }
    }

    fn encode_sample(&mut self, sample: IMFSample) -> Result<Vec<EncodedFrame>> {
        self.submit(sample)?;
        self.frames += 1;
        let mut out = std::mem::take(&mut self.pending);
        if self.events.is_some() {
            self.need_input = false;
            out.extend(self.pump_output()?);
        } else {
            out.extend(self.collect()?);
        }
        Ok(out)
    }

    /// Async MFTs announce output with `METransformHaveOutput`; calling
    /// ProcessOutput before that returns E_UNEXPECTED.
    fn pump_output(&mut self) -> Result<Vec<EncodedFrame>> {
        let Some(events) = self.events.clone() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
        // Encoders that queue several inputs ask for the next one before this
        // frame is out. Returning then left each picture inside the encoder
        // until later calls, so wait for it, unless it never comes in time.
        let mut asked = false;
        while std::time::Instant::now() < deadline {
            // Flag 1 = do not wait: once input was asked for, no event may follow.
            let flag = MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(asked as u32);
            match unsafe { events.GetEvent(flag) } {
                Ok(event) => {
                    let kind = unsafe { event.GetType()? };
                    tracing::trace!(kind, "mft event");
                    if kind == METransformHaveOutput.0 as u32 {
                        // Exactly one ProcessOutput per event: draining in a loop
                        // makes async MFTs answer E_UNEXPECTED.
                        out.extend(self.collect_once()?);
                        if asked && !out.is_empty() {
                            self.late_outputs = 0;
                            break;
                        }
                        continue;
                    }
                    if kind == METransformNeedInput.0 as u32 {
                        self.need_input = true;
                        if !out.is_empty() || self.late_outputs >= 10 {
                            break;
                        }
                        if !asked {
                            asked = true;
                            deadline = std::time::Instant::now()
                                + std::time::Duration::from_millis(15);
                        }
                    }
                    // Status/other notifications: draining the queue is enough.
                    if kind
                        == windows::Win32::Media::MediaFoundation::METransformDrainComplete.0 as u32
                    {
                        break;
                    }
                }
                Err(_) if asked => std::thread::sleep(std::time::Duration::from_micros(200)),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
        if asked && out.is_empty() {
            self.late_outputs += 1;
        }
        Ok(out)
    }

    fn build_sample(&mut self, bgra: &[u8]) -> Result<IMFSample> {
        // The texture path converts to NV12 itself while uploading. Converting
        // here too made it read NV12 as BGRA, past the end of the buffer.
        let payload: &[u8] = if self.input_nv12 && self.d3d.is_none() {
            self.nv12 = bgra_to_nv12(bgra, self.width, self.height);
            &self.nv12
        } else {
            bgra
        };

        let sample: IMFSample = match self.d3d.as_mut() {
            Some(d3d) => d3d.sample(payload)?,
            None => {
                let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(payload.len() as u32)? };
                unsafe {
                    let mut ptr = std::ptr::null_mut();
                    buffer.Lock(&mut ptr, None, None)?;
                    std::ptr::copy_nonoverlapping(payload.as_ptr(), ptr, payload.len());
                    buffer.Unlock()?;
                    buffer.SetCurrentLength(payload.len() as u32)?;
                }
                let sample: IMFSample = unsafe { MFCreateSample()? };
                unsafe { sample.AddBuffer(&buffer)? };
                sample
            }
        };
        Ok(sample)
    }

    fn submit(&mut self, sample: IMFSample) -> Result<()> {
        unsafe {
            let dur = 10_000_000i64 / self.fps.max(1) as i64;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(dur)?;
            self.time += dur;
        }
        let mut tries = 0;
        loop {
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {
                    tracing::trace!(time = self.time, "ProcessInput accepted");
                    return Ok(());
                }
                Err(e) if tries < 4 => {
                    tries += 1;
                    if e.code() != windows::Win32::Media::MediaFoundation::MF_E_NOTACCEPTING {
                        return Err(e.into());
                    }
                    // Not ready for more input: drain what it produced instead
                    // of dropping the frame.
                    if self.events.is_some() {
                        let chunks = self.pump_output()?;
                        self.pending.extend(chunks);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn collect(&mut self) -> Result<Vec<EncodedFrame>> {
        let mut out = Vec::new();
        loop {
            let produced = self.collect_once()?;
            if produced.is_empty() {
                break;
            }
            out.extend(produced);
        }
        Ok(out)
    }

    /// One `ProcessOutput` call, used for async MFTs which expect exactly one
    /// pull per `METransformHaveOutput` event.
    fn collect_once(&mut self) -> Result<Vec<EncodedFrame>> {
        let sample = if self.output_provides_samples {
            None
        } else {
            let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(self.output_size_hint)? };
            let sample: IMFSample = unsafe { MFCreateSample()? };
            unsafe { sample.AddBuffer(&buffer)? };
            Some(sample)
        };

        let mut data = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(sample.clone()),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        };
        let mut status = 0u32;
        let mut hr = unsafe {
            self.transform
                .ProcessOutput(0, std::slice::from_mut(&mut data), &mut status)
        };
        if let Err(e) = &hr {
            // Some encoders refuse a caller-supplied sample with E_UNEXPECTED and
            // only work when they allocate their own.
            if e.code() == windows::Win32::Foundation::E_UNEXPECTED {
                let mut alt = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(None),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut alt_status = 0u32;
                let retry = unsafe {
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut alt), &mut alt_status)
                };
                if retry.is_ok() {
                    data = alt;
                    status = alt_status;
                    hr = retry;
                }
            }
        }

        match hr {
            Ok(()) => {}
            Err(e) => {
                let code = e.code();
                if code == windows::Win32::Media::MediaFoundation::MF_E_TRANSFORM_NEED_MORE_INPUT
                    || code == windows::Win32::Media::MediaFoundation::MF_E_TRANSFORM_STREAM_CHANGE
                {
                    return Ok(Vec::new());
                }
                return Err(anyhow!(
                    "ProcessOutput failed: {e} (status {status:#x}, provides_samples={}, async={})",
                    self.output_provides_samples,
                    self.events.is_some()
                ));
            }
        }

        // The MFT either filled our supplied sample or handed us its own.
        let produced = std::mem::ManuallyDrop::into_inner(data.pSample).or_else(|| sample.clone());
        let Some(sample) = produced else {
            return Ok(Vec::new());
        };
        let Some(bytes) = sample_bytes(&sample)? else {
            tracing::trace!("collect: no contiguous buffer");
            return Ok(Vec::new());
        };
        tracing::trace!(len = bytes.len(), status, "collect");
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let keyframe = match self.codec {
            VideoCodec::Hevc => crate::encode::contains_hevc_irap(&bytes),
            _ => crate::encode::contains_idr(&bytes),
        };
        if keyframe {
            self.keyframes += 1;
        }
        Ok(vec![EncodedFrame {
            data: bytes,
            keyframe,
        }])
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

fn sample_bytes(sample: &IMFSample) -> Result<Option<Vec<u8>>> {
    let buffer: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer()? };
    let mut ptr = std::ptr::null_mut();
    let mut len = 0u32;
    unsafe {
        buffer.Lock(&mut ptr, None, Some(&mut len))?;
        let slice = std::slice::from_raw_parts(ptr, len as usize);
        let bytes = slice.to_vec();
        buffer.Unlock()?;
        Ok(Some(bytes))
    }
}

/// Enumerates matching encoder MFTs, best first, with a display name and
/// whether each is a hardware one.
fn pick_mfts(
    input: GUID,
    output: GUID,
    want_hardware: bool,
) -> Result<Vec<(IMFActivate, String, bool)>> {
    let mut flags = MFT_ENUM_FLAG_SORTANDFILTER;
    if want_hardware {
        flags |= MFT_ENUM_FLAG_HARDWARE;
    }
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let input_info = windows::Win32::Media::MediaFoundation::MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: input,
    };
    let output_info = windows::Win32::Media::MediaFoundation::MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: output,
    };
    let hr = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input_info),
            Some(&output_info),
            &mut activates,
            &mut count,
        )
    };
    if hr.is_err() || count == 0 {
        bail!("no encoder MFT for that codec and input type (hardware={want_hardware})");
    }
    // Diagnostics: PD_MFT_INDEX / PD_MFT_NAME pick a specific instance, which
    // matters on machines where several GPUs expose the same encoder.
    let want_index: usize = std::env::var("PD_MFT_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let want_name = std::env::var("PD_MFT_NAME")
        .ok()
        .map(|v| v.to_ascii_lowercase());
    let mut found = Vec::new();
    for i in 0..count as usize {
        // Taking the value releases our reference along with the array.
        let Some(activate) = (unsafe { (*activates.add(i)).take() }) else {
            continue;
        };
        let name = mft_name(&activate).unwrap_or_else(|| format!("mft#{i}"));
        let hardware = mft_is_hardware(&activate);
        tracing::debug!(index = i, %name, hardware, "encoder MFT candidate");
        if let Some(filter) = want_name.as_ref() {
            if !name.to_ascii_lowercase().contains(filter) {
                continue;
            }
        }
        found.push((activate, name, hardware));
    }
    unsafe {
        windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const _));
    }
    let mut found: Vec<_> = found.into_iter().skip(want_index).collect();
    if want_hardware {
        // Stable sort: hardware first, Windows' own ranking within each group.
        found.sort_by_key(|(_, _, hardware)| !*hardware);
    }
    if found.is_empty() {
        bail!("no usable encoder MFT");
    }
    Ok(found)
}

fn mft_name(activate: &IMFActivate) -> Option<String> {
    let attrs: IMFAttributes = activate.cast().ok()?;
    let key = &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute as *const _;
    let mut len = unsafe { attrs.GetStringLength(key) }.ok()?;
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    unsafe { attrs.GetString(key, &mut buf, Some(&mut len)) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn mft_is_hardware(activate: &IMFActivate) -> bool {
    let Ok(attrs) = activate.cast::<IMFAttributes>() else {
        return false;
    };
    let key = &windows::Win32::Media::MediaFoundation::MFT_ENUM_HARDWARE_URL_Attribute as *const _;
    unsafe { attrs.GetUINT32(key) }.is_ok()
        || unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC as *const _) }
            .map(|v| v != 0)
            .unwrap_or(false)
}

fn var_u32(value: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_UI4;
        (*var.Anonymous.Anonymous).Anonymous.ulVal = value;
    }
    var
}

fn var_bool(value: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_BOOL;
        (*var.Anonymous.Anonymous).Anonymous.boolVal = if value {
            VARIANT_BOOL(-1)
        } else {
            VARIANT_BOOL(0)
        };
    }
    var
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hardware-only smoke test. Run it by hand on a machine with a HEVC MFT:
    /// `cargo test -p planetdesk-host hevc_encoder -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn hevc_encoder_produces_frames() {
        let mut enc =
            MfEncoder::new(1280, 720, 4_000_000, 60, VideoCodec::Hevc).expect("HEVC encoder init");
        assert_eq!(enc.codec(), VideoCodec::Hevc);
        let frame = vec![0u8; 1280 * 720 * 4];
        let mut bytes = 0;
        for _ in 0..3 {
            for out in enc.encode_bgra(&frame).expect("encode") {
                bytes += out.data.len();
            }
        }
        assert!(bytes > 0, "HEVC encoder produced no bytes");
    }

    /// Control for the HEVC test: the same path with H.264 must pass.
    #[test]
    #[ignore]
    fn h264_encoder_produces_frames() {
        let mut enc =
            MfEncoder::new(1280, 720, 4_000_000, 60, VideoCodec::H264).expect("H.264 encoder init");
        let frame = vec![0u8; 1280 * 720 * 4];
        let mut bytes = 0;
        for _ in 0..3 {
            for out in enc.encode_bgra(&frame).expect("encode") {
                bytes += out.data.len();
            }
        }
        assert!(bytes > 0, "H.264 encoder produced no bytes");
    }
}

/// BT.709 limited-range BGRA -> NV12, the input layout every H.264 MFT accepts.
fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut out = vec![0u8; w * h * 3 / 2];
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let b = bgra[i] as i32;
            let g = bgra[i + 1] as i32;
            let r = bgra[i + 2] as i32;
            let luma = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            y_plane[y * w + x] = luma.clamp(16, 235) as u8;
        }
    }
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let mut u_sum = 0i32;
            let mut v_sum = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = ((y + dy) * w + (x + dx)) * 4;
                    let b = bgra[i] as i32;
                    let g = bgra[i + 1] as i32;
                    let r = bgra[i + 2] as i32;
                    u_sum += ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                    v_sum += ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                }
            }
            let uv = (y / 2) * w + x;
            uv_plane[uv] = (u_sum / 4).clamp(16, 240) as u8;
            uv_plane[uv + 1] = (v_sum / 4).clamp(16, 240) as u8;
        }
    }
    out
}

/// Needs a real GPU encoder, so it only runs on request:
/// `cargo test -p planetdesk-host --release encoder_output_lag -- --ignored --nocapture`
#[cfg(test)]
mod lag_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Forces a keyframe on one call and counts how many calls later it comes
    /// out. Anything above 0 is a whole frame of added delay.
    #[test]
    #[ignore]
    fn encoder_output_lag() {
        for (w, h) in [(1920u32, 1080u32), (3840, 2160)] {
            for codec in [VideoCodec::H264, VideoCodec::Hevc] {
                measure(w, h, codec);
            }
        }
    }

    fn measure(w: u32, h: u32, codec: VideoCodec) {
        let (device, _context) = crate::capture_dxgi::create_device().expect("device");
        let mut enc = match MfEncoder::new_shared(&device, w, h, 20_000_000, 60, codec) {
            Ok(e) => e,
            Err(e) => {
                println!("{w}x{h} {}: no encoder ({e})", codec.as_str());
                return;
            }
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let textures: Vec<ID3D11Texture2D> = (0..4)
            .map(|_| {
                let mut t = None;
                unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }.expect("texture");
                t.expect("texture")
            })
            .collect();
        let mut call_ms = Vec::new();
        let mut lags = Vec::new();
        let mut asked: Option<usize> = None;
        let mut empty = 0;
        let mut several = 0;
        for i in 0..180usize {
            let tick = Instant::now();
            if i >= 30 && i % 30 == 0 {
                enc.request_keyframe();
                asked = Some(i);
            }
            let out = enc.encode_texture(&textures[i % 4]).expect("encode");
            call_ms.push(tick.elapsed().as_secs_f64() * 1000.0);
            match out.len() {
                0 => empty += 1,
                1 => {}
                _ => several += 1,
            }
            if out.iter().any(|f| f.keyframe) {
                if let Some(at) = asked.take() {
                    lags.push(i - at);
                }
            }
            if let Some(rest) = Duration::from_micros(16_667).checked_sub(tick.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        call_ms.sort_by(|a, b| a.total_cmp(b));
        println!(
            "{w}x{h} {} [{}] async={} call median={:.2} ms p95={:.2} ms, keyframe lag in frames={lags:?}, empty={empty} several={several}",
            codec.as_str(),
            enc.name(),
            enc.events.is_some(),
            call_ms[call_ms.len() / 2],
            call_ms[call_ms.len() * 95 / 100],
        );
    }
}
