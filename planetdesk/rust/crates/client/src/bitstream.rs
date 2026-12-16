//! Annex-B helpers used to notice a stream changing shape.
//!
//! Switching monitors restarts the host encoder at the new panel's resolution
//! (1920x1200 virtual monitor against 1920x1080 physical panels, for example).
//! A MediaCodec instance configured for one geometry does not reconfigure
//! itself when a new SPS arrives: Unisoc's AVC decoder logs
//! `C2UnisocAvcDec: now, we don't take care of the decoder return: -9` and
//! stops producing pictures, so the Surface keeps the last frame it had. The
//! client therefore has to read the new parameter set itself and build a
//! decoder for it.

/// Picture size carried by the first SPS in an Annex-B access unit.
///
/// Returns `None` when the access unit has no SPS (the usual case between
/// monitor switches), or when the SPS is a profile this parser does not cover.
pub fn sps_dimensions(au: &[u8]) -> Option<(u32, u32)> {
    nal_units(au)
        .into_iter()
        .find(|nal| !nal.is_empty() && nal[0] & 0x1f == 7)
        .and_then(parse_sps)
}

/// Splits an Annex-B buffer into NAL units, start codes removed.
pub(crate) fn nal_units(au: &[u8]) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= au.len() {
        let len = if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            3
        } else if i + 4 <= au.len() && au[i..i + 4] == [0, 0, 0, 1] {
            4
        } else {
            i += 1;
            continue;
        };
        if let Some(s) = start {
            out.push(&au[s..i]);
        }
        start = Some(i + len);
        i += len;
    }
    if let Some(s) = start {
        out.push(&au[s..]);
    }
    out
}

/// Parses one H.264 SPS NAL unit (header byte included).
fn parse_sps(nal: &[u8]) -> Option<(u32, u32)> {
    let rbsp = unescape(&nal[1..]);
    let mut bits = Bits::new(&rbsp);

    let profile_idc = bits.bits(8)?;
    bits.bits(8)?; // constraint flags + reserved bits
    bits.bits(8)?; // level_idc
    bits.ue()?; // seq_parameter_set_id

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    let high_profile = matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    );
    if high_profile {
        chroma_format_idc = bits.ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = bits.bit()? == 1;
        }
        bits.ue()?; // bit_depth_luma_minus8
        bits.ue()?; // bit_depth_chroma_minus8
        bits.bit()?; // qpprime_y_zero_transform_bypass_flag
        if bits.bit()? == 1 {
            // seq_scaling_matrix_present_flag
            let lists = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..lists {
                if bits.bit()? == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    skip_scaling_list(&mut bits, size)?;
                }
            }
        }
    }
    bits.ue()?; // log2_max_frame_num_minus4
    let pic_order_cnt_type = bits.ue()?;
    match pic_order_cnt_type {
        0 => {
            bits.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            bits.bit()?; // delta_pic_order_always_zero_flag
            bits.se()?; // offset_for_non_ref_pic
            bits.se()?; // offset_for_top_to_bottom_field
            let cycle = bits.ue()?;
            for _ in 0..cycle {
                bits.se()?;
            }
        }
        _ => {}
    }
    bits.ue()?; // max_num_ref_frames
    bits.bit()?; // gaps_in_frame_num_value_allowed_flag

    let width_in_mbs = bits.ue()?.checked_add(1)?;
    let height_in_map_units = bits.ue()?.checked_add(1)?;
    let frame_mbs_only = bits.bit()? == 1;
    if !frame_mbs_only {
        bits.bit()?; // mb_adaptive_frame_field_flag
    }
    bits.bit()?; // direct_8x8_inference_flag

    // Every field above is host-controlled and can be up to 2^32-1, so the
    // arithmetic below must never overflow: a hostile or broken SPS must not
    // panic the decode thread.
    let mut width = width_in_mbs.saturating_mul(16);
    let mut height = height_in_map_units
        .saturating_mul(16)
        .saturating_mul(if frame_mbs_only { 1 } else { 2 });

    if bits.bit()? == 1 {
        // frame_cropping_flag
        let left = bits.ue()?;
        let right = bits.ue()?;
        let top = bits.ue()?;
        let bottom = bits.ue()?;
        // Crop units follow the chroma sampling, and interlaced streams crop
        // in field rows rather than frame rows.
        let (sub_width, sub_height) = match chroma_format_idc {
            1 => (2, 2),
            2 => (2, 1),
            3 => (1, 1),
            _ => (1, 1),
        };
        let (unit_x, unit_y) = if separate_colour_plane || chroma_format_idc == 0 {
            (1, if frame_mbs_only { 1 } else { 2 })
        } else {
            (sub_width, sub_height * if frame_mbs_only { 1 } else { 2 })
        };
        width = width.saturating_sub(left.saturating_add(right).saturating_mul(unit_x));
        height = height.saturating_sub(top.saturating_add(bottom).saturating_mul(unit_y));
    }

    (width >= 16 && height >= 16).then_some((width, height))
}

/// Removes H.264 emulation-prevention bytes: `00 00 03` becomes `00 00`.
fn unescape(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    let mut zeros = 0u8;
    for &b in payload {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
    }
    out
}

fn skip_scaling_list(bits: &mut Bits<'_>, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta = bits.se()?;
            next_scale = (last_scale + delta + 256) % 256;
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Some(())
}

struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        self.bits(1)
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = *self.data.get(self.bit / 8)?;
            let shift = 7 - (self.bit % 8);
            value = (value << 1) | ((byte >> shift) & 1) as u32;
            self.bit += 1;
        }
        Some(value)
    }

    /// Unsigned Exp-Golomb, `ue(v)`.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let suffix = if zeros == 0 { 0 } else { self.bits(zeros)? };
        Some(((1u32 << zeros) - 1) + suffix)
    }

    /// Signed Exp-Golomb, `se(v)`.
    fn se(&mut self) -> Option<i32> {
        let value = self.ue()? as i32;
        Some(if value % 2 == 0 {
            -(value / 2)
        } else {
            (value + 1) / 2
        })
    }
}

#[cfg(test)]
mod tests {
    use super::sps_dimensions;

    /// Builds a baseline-profile SPS for `width`x`height`, the same shape the
    /// host's encoder emits: macroblock-aligned size plus a crop rectangle.
    fn sps(width: u32, height: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.bits(66, 8); // profile_idc: baseline
        w.bits(0, 8); // constraint flags
        w.bits(31, 8); // level_idc
        w.ue(0); // seq_parameter_set_id
        w.ue(0); // log2_max_frame_num_minus4
        w.ue(2); // pic_order_cnt_type
        w.ue(1); // max_num_ref_frames
        w.bit(0); // gaps_in_frame_num_value_allowed_flag
        let mbs_w = width.div_ceil(16);
        let mbs_h = height.div_ceil(16);
        w.ue(mbs_w - 1);
        w.ue(mbs_h - 1);
        w.bit(1); // frame_mbs_only_flag
        w.bit(1); // direct_8x8_inference_flag
        let crop_right = mbs_w * 16 - width;
        let crop_bottom = mbs_h * 16 - height;
        if crop_right > 0 || crop_bottom > 0 {
            w.bit(1); // frame_cropping_flag
            w.ue(0); // crop_left
            w.ue(crop_right / 2);
            w.ue(0); // crop_top
            w.ue(crop_bottom / 2);
        } else {
            w.bit(0);
        }
        w.bit(0); // vui_parameters_present_flag
        w.bit(1); // rbsp_stop_one_bit
        while !w.bit.is_multiple_of(8) {
            w.bit(0);
        }
        let mut au = vec![0x00, 0x00, 0x00, 0x01, 0x67];
        au.extend_from_slice(&w.bytes);
        au
    }

    #[derive(Default)]
    struct Writer {
        bytes: Vec<u8>,
        bit: usize,
    }

    impl Writer {
        fn bit(&mut self, value: u32) {
            if self.bit.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value & 1 != 0 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 1 << (7 - self.bit % 8);
            }
            self.bit += 1;
        }

        fn bits(&mut self, value: u32, count: u32) {
            for i in (0..count).rev() {
                self.bit((value >> i) & 1);
            }
        }

        fn ue(&mut self, value: u32) {
            let code = value + 1;
            let len = 32 - code.leading_zeros();
            for _ in 1..len {
                self.bit(0);
            }
            self.bits(code, len);
        }
    }

    #[test]
    fn reads_the_picture_size_from_the_sps() {
        // An access unit is SPS + PPS + IDR, all Annex-B, the host's shape.
        let mut au = sps(1920, 1200);
        au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xee, 0x3c, 0x80]);
        au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]);
        assert_eq!(sps_dimensions(&au), Some((1920, 1200)));
        assert_eq!(sps_dimensions(&sps(1920, 1080)), Some((1920, 1080)));
    }

    #[test]
    fn reads_a_three_byte_start_code() {
        let mut au = vec![0x00, 0x00, 0x01, 0x67];
        au.extend_from_slice(&sps(1280, 720)[5..]);
        assert_eq!(sps_dimensions(&au), Some((1280, 720)));
    }

    #[test]
    fn ignores_an_access_unit_without_a_parameter_set() {
        let au = [0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x00, 0x11];
        assert_eq!(sps_dimensions(&au), None);
    }

    /// A hostile SPS can put any 32-bit value in the size and crop fields. The
    /// parser must saturate instead of overflowing, or a single bad frame would
    /// panic the decode thread.
    #[test]
    fn absurd_sps_values_never_overflow() {
        let mut w = Writer::default();
        w.bits(66, 8); // profile_idc: baseline
        w.bits(0, 8);
        w.bits(31, 8);
        w.ue(0); // seq_parameter_set_id
        w.ue(0); // log2_max_frame_num_minus4
        w.ue(2); // pic_order_cnt_type
        w.ue(1); // max_num_ref_frames
        w.bit(0); // gaps_in_frame_num_value_allowed_flag
        w.ue(0x0FFF_FFFF); // width_in_mbs_minus1
        w.ue(0x0FFF_FFFF); // height_in_map_units_minus1
        w.bit(0); // frame_mbs_only_flag: interlaced, doubles the height
        w.bit(0); // mb_adaptive_frame_field_flag
        w.bit(1); // direct_8x8_inference_flag
        w.bit(1); // frame_cropping_flag
        w.ue(0xFFFF_FFFF / 2); // crop_left
        w.ue(0xFFFF_FFFF / 2); // crop_right
        w.ue(0xFFFF_FFFF / 2); // crop_top
        w.ue(0xFFFF_FFFF / 2); // crop_bottom
        w.bit(0); // vui_parameters_present_flag
        w.bit(1); // rbsp_stop_one_bit
        while !w.bit.is_multiple_of(8) {
            w.bit(0);
        }
        let mut au = vec![0x00, 0x00, 0x00, 0x01, 0x67];
        au.extend_from_slice(&w.bytes);
        // Only the absence of a panic matters; the value itself is nonsense.
        let _ = sps_dimensions(&au);
    }
}
