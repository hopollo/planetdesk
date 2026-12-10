//! Minimal Media Foundation H.264 encoder self-test.
//!
//! Deliberately written as a standalone program with no shared code from the
//! host, so it can be compared call by call with the Microsoft "encode a video"
//! sample. It encodes ten green NV12 frames and prints every step.
//!
//! Usage: mf-selftest [width] [height] [software|hardware] [h264|hevc]

use anyhow::{anyhow, bail, Result};
use std::time::Instant;
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, CODECAPI_AVEncCommonLowLatency,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI,
    IMFActivate, IMFAttributes, IMFMediaBuffer, IMFSample, IMFTransform, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFSTARTUP_FULL, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

fn pack2(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn var_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_UI4;
        (*var.Anonymous.Anonymous).Anonymous.ulVal = v;
    }
    var
}

fn var_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        (*var.Anonymous.Anonymous).vt = VT_BOOL;
        (*var.Anonymous.Anonymous).Anonymous.boolVal = VARIANT_BOOL(if v { -1 } else { 0 });
    }
    var
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let width: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1920);
    let height: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1080);
    let want_hw = args
        .next()
        .map(|v| !v.eq_ignore_ascii_case("software"))
        .unwrap_or(true);
    let hevc = args
        .next()
        .map(|v| v.eq_ignore_ascii_case("hevc"))
        .unwrap_or(false);
    let subtype = if hevc {
        MFVideoFormat_HEVC
    } else {
        MFVideoFormat_H264
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| anyhow!("MFStartup: {e}"))?;
    }
    println!(
        "MFStartup ok, {width}x{height}, hardware={want_hw}, codec={}",
        if hevc { "hevc" } else { "h264" }
    );

    let activate = pick(want_hw, subtype)?;
    let name = friendly_name(&activate).unwrap_or_else(|| "mft".into());
    println!("encoder: {name}");
    let transform: IMFTransform = unsafe { activate.ActivateObject()? };

    // Unlock async transforms before touching media types.
    let attrs: IMFAttributes = unsafe { transform.GetAttributes()? };
    let is_async = unsafe {
        attrs.GetUINT32(&windows::Win32::Media::MediaFoundation::MF_TRANSFORM_ASYNC as *const _)
    }
    .map(|v| v != 0)
    .unwrap_or(false);
    println!("async={is_async}");
    if is_async {
        unsafe {
            attrs.SetUINT32(
                &windows::Win32::Media::MediaFoundation::MF_TRANSFORM_ASYNC_UNLOCK as *const _,
                1,
            )?
        };
        println!("async unlocked");
    }

    // 1. Output type first, as recommended for encoders with a fixed input.
    let out = unsafe { MFCreateMediaType()? };
    unsafe {
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, 8_000_000)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, if hevc { 1 } else { 77 })?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, pack2(width, height))?;
        out.SetUINT64(&MF_MT_FRAME_RATE, pack2(30, 1))?;
        out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
        transform.SetOutputType(0, &out, 0)?;
    }
    println!("SetOutputType ok");

    let input = unsafe { MFCreateMediaType()? };
    unsafe {
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, pack2(width, height))?;
        input.SetUINT64(&MF_MT_FRAME_RATE, pack2(30, 1))?;
        input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1))?;
        transform.SetInputType(0, &input, 0)?;
    }
    println!("SetInputType ok");

    if let Ok(codec) = transform.cast::<ICodecAPI>() {
        for (guid, var, label) in [
            (
                &CODECAPI_AVEncCommonLowLatency as *const GUID,
                var_bool(true),
                "low latency",
            ),
            (
                &CODECAPI_AVEncCommonRateControlMode as *const GUID,
                var_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
                "CBR",
            ),
            (
                &CODECAPI_AVEncCommonMeanBitRate as *const GUID,
                var_u32(8_000_000),
                "bitrate",
            ),
            (
                &CODECAPI_AVEncMPVDefaultBPictureCount as *const GUID,
                var_u32(0),
                "no B frames",
            ),
        ] {
            match unsafe { codec.SetValue(guid, &var) } {
                Ok(()) => println!("codecapi {label}: ok"),
                Err(e) => println!("codecapi {label}: {e}"),
            }
        }
        let _ = CODECAPI_AVEncVideoForceKeyFrame;
    }

    let info: MFT_OUTPUT_STREAM_INFO = unsafe { transform.GetOutputStreamInfo(0)? };
    let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES_FLAG != 0;
    let can_provide = info.dwFlags & MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES_FLAG != 0;
    println!(
        "output stream: size={} flags={:#x} provides={provides} can_provide={can_provide}",
        info.cbSize, info.dwFlags
    );

    unsafe {
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }
    println!("streaming started");

    let frame_len = (width * height * 3 / 2) as usize;
    // Mid-grey green: luma 128, neutral chroma.
    let mut nv12 = vec![128u8; frame_len];
    for px in nv12[0..(width * height) as usize].iter_mut() {
        *px = 96;
    }
    for px in nv12[(width * height) as usize..].iter_mut() {
        *px = 128;
    }

    let started = Instant::now();
    let mut total = 0usize;
    let mut frames = 0u64;
    let duration = 10_000_000i64 / 30;
    let events: Option<windows::Win32::Media::MediaFoundation::IMFMediaEventGenerator> = if is_async
    {
        transform.cast().ok()
    } else {
        None
    };

    for i in 0..60i64 {
        let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(frame_len as u32)? };
        unsafe {
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, frame_len);
            buffer.Unlock()?;
            buffer.SetCurrentLength(frame_len as u32)?;
        }
        let sample: IMFSample = unsafe { MFCreateSample()? };
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(i * duration)?;
            sample.SetSampleDuration(duration)?;
        }
        match unsafe { transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => frames += 1,
            Err(e) => println!("ProcessInput frame {i}: {e}"),
        }

        // Drain the event queue: async MFTs only allow ProcessOutput after they
        // announce METransformHaveOutput.
        if let Some(events) = events.as_ref() {
            let deadline = Instant::now() + std::time::Duration::from_millis(20);
            while Instant::now() < deadline {
                let event = match unsafe {
                    events.GetEvent(windows::Win32::Media::MediaFoundation::MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                } {
                    Ok(e) => e,
                    Err(_) => break,
                };
                let kind = unsafe { event.GetType()? };
                if kind == windows::Win32::Media::MediaFoundation::METransformHaveOutput.0 as u32 {
                    match collect(&transform, provides, info.cbSize) {
                        Ok(n) => {
                            total += n;
                            println!("frame {i}: {n} bytes");
                        }
                        Err(e) => println!("ProcessOutput frame {i}: {e}"),
                    }
                    continue;
                }
                if kind == windows::Win32::Media::MediaFoundation::METransformNeedInput.0 as u32 {
                    break;
                }
            }
            continue;
        }

        // Sync MFT: simply ask for whatever it has.
        match collect(&transform, provides, info.cbSize) {
            Ok(n) if n > 0 => {
                total += n;
                println!("frame {i}: {n} bytes");
            }
            Ok(_) => {}
            Err(e) => println!("ProcessOutput frame {i}: {e}"),
        }
    }

    unsafe {
        let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    }
    let secs = started.elapsed().as_secs_f32().max(0.001);
    println!(
        "frames={frames} bytes={total} ({:.1} fps, {:.0} kbit/s)",
        frames as f32 / secs,
        (total as f32 * 8.0 / 1000.0) / secs
    );
    if total == 0 {
        bail!("encoder produced no bitstream");
    }
    Ok(())
}

const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES_FLAG: u32 = 0x100;
const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES_FLAG: u32 = 0x200;

fn pick(want_hardware: bool, subtype: GUID) -> Result<IMFActivate> {
    let mut flags = MFT_ENUM_FLAG_SORTANDFILTER;
    if want_hardware {
        flags |= windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG_HARDWARE;
    }
    let input_info = windows::Win32::Media::MediaFoundation::MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output_info = windows::Win32::Media::MediaFoundation::MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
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
        bail!("no encoder MFT (hardware={want_hardware})");
    }
    let first = unsafe { (*activates).clone() };
    unsafe {
        windows::Win32::System::Com::CoTaskMemFree(Some(activates as *const _));
    }
    first.ok_or_else(|| anyhow!("MFTEnumEx returned an empty slot"))
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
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

/// Runs one ProcessOutput and returns the number of bytes produced.
fn collect(transform: &IMFTransform, provides: bool, hint: u32) -> Result<usize> {
    let out_sample: Option<IMFSample> = if provides {
        None
    } else {
        let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(hint.max(1 << 20))? };
        let s: IMFSample = unsafe { MFCreateSample()? };
        unsafe { s.AddBuffer(&buffer)? };
        Some(s)
    };
    let mut data = MFT_OUTPUT_DATA_BUFFER {
        dwStreamID: 0,
        pSample: std::mem::ManuallyDrop::new(out_sample.clone()),
        dwStatus: 0,
        pEvents: std::mem::ManuallyDrop::new(None),
    };
    let mut status = 0u32;
    match unsafe { transform.ProcessOutput(0, std::slice::from_mut(&mut data), &mut status) } {
        Ok(()) => {
            let produced =
                std::mem::ManuallyDrop::into_inner(data.pSample).or_else(|| out_sample.clone());
            let Some(sample) = produced else {
                return Ok(0);
            };
            let buffer: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer()? };
            let mut len = 0u32;
            unsafe {
                let _ = buffer.Lock(std::ptr::null_mut(), None, Some(&mut len));
                let _ = buffer.Unlock();
            }
            Ok(len as usize)
        }
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(0),
        Err(e) => Err(anyhow!("{e} (status {status:#x})")),
    }
}
