//! Probes Media Foundation H.264/HEVC encoder MFTs for 4:4:4 input support.
//!
//! Run with: cargo run -p planetdesk-host --example chroma_probe
//!
//! `docs/paid-features-audit.md` asks whether a `screen_chroma` (4:4:4) mode
//! can be offered on this PC. H.264/HEVC hardware encoders are
//! usually 4:2:0 only, so this enumerates what the installed MFTs actually
//! accept instead of assuming. A 4:4:4 input type here is necessary but not
//! sufficient: the encoder output must also carry a 4:4:4 profile and the
//! Android decoder must accept it.
//!
//! Two independent views are printed per encoder:
//!   registered  - what the MFT registered with MFTEnumEx (MFTGetInfo)
//!   activated   - what a configured IMFTransform advertises (GetInputAvailableType)
//! Hardware MFTs often defer their input list until a D3D manager is attached,
//! so "no types yet" on the activated view is not proof either way. The
//! registered view is the authoritative answer for "can this PC encode 4:4:4".

use std::collections::HashSet;

use windows::core::{Interface, Result, GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaType, IMFTransform, MFMediaType_Video, MFTEnumEx,
    MFTGetInfo, MFT_FRIENDLY_NAME_Attribute, MFT_TRANSFORM_CLSID_Attribute, MFVideoFormat_ARGB32,
    MFVideoFormat_AYUV, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_IYUV,
    MFVideoFormat_NV12, MFVideoFormat_UYVY, MFVideoFormat_Y410, MFVideoFormat_Y416,
    MFVideoFormat_YUY2, MFVideoFormat_YV12, MFVideoFormat_v410, MFSTARTUP_LITE,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_REGISTER_TYPE_INFO, MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;

fn main() -> Result<()> {
    unsafe {
        windows::Win32::Media::MediaFoundation::MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let mut seen = HashSet::new();
        let mut any_444 = false;
        for (codec_name, codec) in [("H264", MFVideoFormat_H264), ("HEVC", MFVideoFormat_HEVC)] {
            for (label, flags) in [
                (
                    "hardware",
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                ),
                ("all", MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER),
            ] {
                probe(codec_name, codec, label, flags, &mut seen, &mut any_444)?;
            }
        }
        println!(
            "\n4:4:4 input on any encoder MFT: {}",
            if any_444 { "YES" } else { "NO" }
        );
        Ok(())
    }
}

fn probe(
    codec_name: &str,
    codec: GUID,
    label: &str,
    flags: MFT_ENUM_FLAG,
    seen: &mut HashSet<GUID>,
    any_444: &mut bool,
) -> Result<()> {
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: codec,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let status = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output),
            &mut activates,
            &mut count,
        )
    };
    if status.is_err() || count == 0 {
        println!("{codec_name:>4} {label:>8}: no MFT");
        return Ok(());
    }
    for i in 0..count as usize {
        let Some(activate) = (unsafe { (*activates.add(i)).as_ref() }) else {
            continue;
        };
        let name = unsafe { friendly_name(activate) };
        let clsid = unsafe { activate.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) }.ok();
        // The same COM class is returned by both the hardware and the "all"
        // enumeration, so print it once.
        if let Some(clsid) = clsid {
            if !seen.insert(clsid) {
                continue;
            }
        }
        println!("\n{codec_name:>4} {label:>8} {name}");

        let registered = clsid
            .map(|c| unsafe { registered_inputs(c) })
            .unwrap_or_else(|| "<no CLSID>".into());
        if contains_444(&registered) {
            *any_444 = true;
        }
        println!("       registered: {registered}");

        let activated = unsafe { activated_inputs(activate) };
        if contains_444(&activated) {
            *any_444 = true;
        }
        println!("        activated: {activated}");
    }
    unsafe { CoTaskMemFree(Some(activates as *const _)) };
    Ok(())
}

/// Input subtypes the encoder registered for MFTEnumEx, e.g. "NV12, ARGB32".
unsafe fn registered_inputs(clsid: GUID) -> String {
    let mut name = PWSTR::null();
    let mut inputs: *mut MFT_REGISTER_TYPE_INFO = std::ptr::null_mut();
    let mut input_count = 0u32;
    let mut outputs: *mut MFT_REGISTER_TYPE_INFO = std::ptr::null_mut();
    let mut output_count = 0u32;
    let status = unsafe {
        MFTGetInfo(
            clsid,
            Some(&mut name),
            Some(&mut inputs),
            Some(&mut input_count),
            Some(&mut outputs),
            Some(&mut output_count),
            None,
        )
    };
    if status.is_err() {
        return format!("MFTGetInfo failed ({status:?})");
    }
    let mut names = Vec::new();
    for i in 0..input_count as usize {
        let info = unsafe { *inputs.add(i) };
        names.push(known(info.guidSubtype).unwrap_or("other"));
    }
    unsafe {
        CoTaskMemFree(Some(name.0 as *const _));
        CoTaskMemFree(Some(inputs as *const _));
        CoTaskMemFree(Some(outputs as *const _));
    }
    if names.is_empty() {
        "<none>".into()
    } else {
        names.join(", ")
    }
}

/// Input types an activated transform advertises. Hardware MFTs may return
/// `MF_E_TRANSFORM_TYPE_NOT_SET` here until a D3D manager is configured.
unsafe fn activated_inputs(activate: &IMFActivate) -> String {
    let transform: IMFTransform = match unsafe { activate.ActivateObject() } {
        Ok(t) => t,
        Err(e) => return format!("activate failed ({e:?})"),
    };
    let mut inputs = 0u32;
    let mut outputs = 0u32;
    if unsafe { transform.GetStreamCount(&mut inputs, &mut outputs) }.is_ok()
        && (inputs != 1 || outputs != 1)
    {
        return format!("{inputs} in / {outputs} out");
    }
    let mut names = Vec::new();
    let mut first_error = None;
    for index in 0..32u32 {
        match unsafe { transform.GetInputAvailableType(0, index) } {
            Ok(t) => names.push(unsafe { subtype_name(&t) }),
            Err(e) => {
                if index == 0 {
                    first_error = Some(format!("{e:?}"));
                }
                break;
            }
        }
    }
    if names.is_empty() {
        return match first_error {
            Some(e) => format!("<no types: {e}>"),
            None => "<none>".into(),
        };
    }
    names.join(", ")
}

unsafe fn friendly_name(activate: &IMFActivate) -> String {
    let Ok(attrs) = activate.cast::<IMFAttributes>() else {
        return "<unnamed>".into();
    };
    let key = &MFT_FRIENDLY_NAME_Attribute as *const _;
    let mut len = unsafe { attrs.GetStringLength(key) }.unwrap_or(0);
    let mut buf = vec![0u16; (len + 1) as usize];
    if len > 0 && unsafe { attrs.GetString(key, &mut buf, Some(&mut len)) }.is_ok() {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        "<unnamed>".into()
    }
}

unsafe fn subtype_name(media_type: &IMFMediaType) -> String {
    let Ok(subtype) = (unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) }) else {
        return "?".into();
    };
    known(subtype)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{subtype:?}"))
}

/// All four 4:4:4 layouts Media Foundation defines for encoder input.
fn contains_444(inputs: &str) -> bool {
    ["AYUV", "Y410", "Y416", "v410"]
        .iter()
        .any(|n| inputs.split(", ").any(|part| part == *n))
}

fn known(guid: GUID) -> Option<&'static str> {
    Some(match guid {
        g if g == MFVideoFormat_ARGB32 => "ARGB32",
        g if g == MFVideoFormat_NV12 => "NV12",
        g if g == MFVideoFormat_YUY2 => "YUY2",
        g if g == MFVideoFormat_UYVY => "UYVY",
        g if g == MFVideoFormat_IYUV => "IYUV",
        g if g == MFVideoFormat_YV12 => "YV12",
        g if g == MFVideoFormat_AYUV => "AYUV",
        g if g == MFVideoFormat_Y410 => "Y410",
        g if g == MFVideoFormat_Y416 => "Y416",
        g if g == MFVideoFormat_v410 => "v410",
        _ => return None,
    })
}
