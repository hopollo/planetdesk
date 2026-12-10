//! Lists Media Foundation H.264 encoder MFTs and whether each one is hardware.
//!
//! Run with: cargo run -p planetdesk-host --example mft_probe
//!
//! This is the discovery step for hardware encoding: enumerate what the
//! machine actually has before choosing a codec.

use windows::core::{Interface, Result};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFTransform, MFStartup, MFTEnumEx, MFVideoFormat_ARGB32, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ALL,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;

fn main() -> Result<()> {
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;

        for (label, flags) in [
            (
                "hardware",
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            ),
            ("all", MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER),
        ] {
            for (in_name, in_sub) in [
                ("NV12", MFVideoFormat_NV12),
                ("ARGB32", MFVideoFormat_ARGB32),
            ] {
                let mut activates = std::ptr::null_mut();
                let mut count = 0u32;
                let input = output_type_pair(in_sub, MFVideoFormat_H264);
                let status = MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    Some(&input.0),
                    Some(&input.1),
                    &mut activates,
                    &mut count,
                );
                if status.is_err() || count == 0 {
                    println!("{label:>8} in={in_name:<7} -> none ({:?})", status.err());
                    continue;
                }
                for i in 0..count as usize {
                    let Some(activate) = (*activates.add(i)).as_ref() else {
                        continue;
                    };
                    let attrs = activate.cast::<IMFAttributes>()?;
                    let key = &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute
                        as *const _;
                    let mut len = attrs.GetStringLength(key).unwrap_or(0);
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let name = if len > 0 && attrs.GetString(key, &mut buf, Some(&mut len)).is_ok()
                    {
                        String::from_utf16_lossy(&buf[..len as usize])
                    } else {
                        "<unnamed>".to_string()
                    };
                    let hw_key =
                        &windows::Win32::Media::MediaFoundation::MFT_ENUM_HARDWARE_URL_Attribute
                            as *const _;
                    let hw = attrs.GetUINT32(hw_key).ok();
                    let mut hardware = hw.is_some();
                    if !hardware {
                        // Fall back to the transform attribute when the friendly
                        // enum attribute is absent.
                        if let Ok(t) = activate.ActivateObject::<IMFTransform>() {
                            let attrs = t.GetAttributes().ok();
                            if let Some(a) = attrs {
                                if a.GetUINT32(
                                    &windows::Win32::Media::MediaFoundation::MF_TRANSFORM_FLAGS_Attribute
                                        as *const _,
                                )
                                    .map(|f| f & 1 != 0)
                                    .unwrap_or(false)
                                {
                                    hardware = true;
                                }
                            }
                        }
                    }
                    println!(
                        "{label:>8} in={in_name:<7} #{i} {} [{}]",
                        name,
                        if hardware { "hw" } else { "sw" }
                    );
                }
                CoTaskMemFree(Some(activates as *const _));
            }
        }
        Ok(())
    }
}

fn output_type_pair(
    input: windows::core::GUID,
    output: windows::core::GUID,
) -> (
    windows::Win32::Media::MediaFoundation::MFT_REGISTER_TYPE_INFO,
    windows::Win32::Media::MediaFoundation::MFT_REGISTER_TYPE_INFO,
) {
    use windows::Win32::Media::MediaFoundation::{MFMediaType_Video, MFT_REGISTER_TYPE_INFO};
    (
        MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: input,
        },
        MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: output,
        },
    )
}
