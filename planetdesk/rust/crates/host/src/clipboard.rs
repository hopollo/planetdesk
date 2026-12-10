//! Windows clipboard access for text, images and file lists.
//!
//! Uses the plain Win32 clipboard API (not OLE) so it works from the host's
//! runtime thread without a COM apartment. Text travels as CF_UNICODETEXT,
//! images as CF_DIB/CF_DIBV5 converted to PNG with the `png` crate, and file
//! lists as CF_HDROP.

#[cfg(windows)]
mod win {
    use anyhow::{anyhow, bail, Context, Result};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    const CF_UNICODETEXT: u32 = 13;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;

    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;
    const BI_PNG: u32 = 5;

    /// Largest image edge we are willing to move between the two clipboards.
    const MAX_EDGE: u32 = 16_384;
    /// Largest pixel count we allocate for. Two edges of [`MAX_EDGE`] alone
    /// would be a gigabyte of RGBA, and both the PNG and the DIB header that
    /// announce a size come from outside this process.
    const MAX_PIXELS: u64 = 16 * 1024 * 1024;

    /// Rejects a declared image size before anything is allocated for it.
    fn check_pixels(width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            bail!("empty image {width}x{height}");
        }
        if width > MAX_EDGE || height > MAX_EDGE {
            bail!("image too large {width}x{height}");
        }
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            bail!("image has too many pixels {width}x{height}");
        }
        Ok(())
    }

    /// Clipboard state observed in one read.
    #[derive(Clone, Default, Debug)]
    pub struct Snapshot {
        /// Clipboard sequence number; a change means the clipboard was written.
        pub seq: u32,
        pub text: Option<String>,
        /// Image on the clipboard, re-encoded as PNG.
        pub image_png: Option<Vec<u8>>,
        /// Absolute paths in a CF_HDROP file list.
        pub files: Vec<String>,
    }

    /// The clipboard is a single global resource; concurrent access fails fast.
    fn open() -> Result<()> {
        for _ in 0..20 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(anyhow!("clipboard is busy"))
    }

    fn available(format: u32) -> bool {
        unsafe { IsClipboardFormatAvailable(format) }.is_ok()
    }

    /// Runs `read` while the clipboard is open, always releasing it.
    fn read_with<T>(read: impl FnOnce() -> Result<T>) -> Result<T> {
        open()?;
        let out = read();
        let _ = unsafe { CloseClipboard() };
        out
    }

    /// Current clipboard sequence number. 0 means the platform could not tell.
    pub fn sequence() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    /// Longest text this bridge will copy into a session, in UTF-16 units.
    const MAX_TEXT_UNITS: usize = 1 << 22;

    fn read_text() -> Result<Option<String>> {
        if !available(CF_UNICODETEXT) {
            return Ok(None);
        }
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT)? };
        let global = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(global) };
        if size < 2 {
            return Ok(Some(String::new()));
        }
        let ptr = unsafe { GlobalLock(global) } as *const u16;
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock failed"));
        }
        // Any process can put text on the clipboard, so the string is untrusted
        // input: never scan past the block Windows says we own, and stop at the
        // first NUL. A missing terminator is treated as "ends with the block".
        let units = (size / 2).min(MAX_TEXT_UNITS);
        // SAFETY: GlobalLock guarantees `size` bytes, i.e. `size / 2` u16.
        let all = unsafe { std::slice::from_raw_parts(ptr, units) };
        let len = all.iter().position(|unit| *unit == 0).unwrap_or(units);
        let s = String::from_utf16_lossy(&all[..len]);
        let _ = unsafe { GlobalUnlock(global) };
        Ok(Some(s))
    }

    fn read_dib_bytes() -> Result<Option<Vec<u8>>> {
        let format = if available(CF_DIBV5) {
            CF_DIBV5
        } else if available(CF_DIB) {
            CF_DIB
        } else {
            return Ok(None);
        };
        let handle = unsafe { GetClipboardData(format)? };
        let global = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(global) };
        if size == 0 {
            return Err(anyhow!("empty clipboard image"));
        }
        let ptr = unsafe { GlobalLock(global) } as *const u8;
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock failed"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
        let _ = unsafe { GlobalUnlock(global) };
        Ok(Some(bytes))
    }

    fn read_files() -> Result<Vec<String>> {
        if !available(CF_HDROP) {
            return Ok(Vec::new());
        }
        let handle = unsafe { GetClipboardData(CF_HDROP)? };
        let drop = HDROP(handle.0);
        let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
        let mut out = Vec::with_capacity(count as usize);
        for index in 0..count {
            let need = unsafe { DragQueryFileW(drop, index, None) };
            if need == 0 {
                continue;
            }
            let mut buf = vec![0u16; need as usize + 1];
            let written = unsafe { DragQueryFileW(drop, index, Some(&mut buf)) };
            if written == 0 {
                continue;
            }
            buf.truncate(written as usize);
            out.push(String::from_utf16_lossy(&buf));
        }
        Ok(out)
    }

    /// Reads text, image and file list in one clipboard open.
    pub fn snapshot() -> Snapshot {
        let seq = sequence();
        let has_any = available(CF_UNICODETEXT)
            || available(CF_DIBV5)
            || available(CF_DIB)
            || available(CF_HDROP);
        if !has_any {
            return Snapshot {
                seq,
                ..Default::default()
            };
        }
        let raw = read_with(|| {
            let text = read_text().ok().flatten();
            let dib = read_dib_bytes().ok().flatten();
            let files = read_files().unwrap_or_default();
            Ok((text, dib, files))
        });
        let Ok((text, dib, files)) = raw else {
            return Snapshot {
                seq,
                ..Default::default()
            };
        };
        // Convert outside the clipboard lock: a 4K image takes tens of ms.
        // Explorer also puts a thumbnail DIB next to CF_HDROP; the file list is
        // the meaningful payload there, so skip the image in that case.
        let image_png = if files.is_empty() {
            dib.as_deref().and_then(|bytes| dib_to_png(bytes).ok())
        } else {
            None
        };
        Snapshot {
            seq,
            text,
            image_png,
            files,
        }
    }

    fn alloc_global(bytes: &[u8]) -> Result<HGLOBAL> {
        let Some(global) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }).ok() else {
            bail!("GlobalAlloc failed");
        };
        let ptr = unsafe { GlobalLock(global) } as *mut u8;
        if ptr.is_null() {
            let _ = unsafe { GlobalFree(Some(global)) };
            bail!("GlobalLock failed");
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
        let _ = unsafe { GlobalUnlock(global) };
        Ok(global)
    }

    /// Hands a heap block to the clipboard; on success the clipboard owns it.
    fn put(format: u32, global: HGLOBAL) -> Result<()> {
        unsafe { SetClipboardData(format, Some(HANDLE(global.0))) }
            .map(|_| ())
            .map_err(|e| {
                let _ = unsafe { GlobalFree(Some(global)) };
                e.into()
            })
    }

    pub fn set_text(text: &str) -> Result<()> {
        open()?;
        let result = (|| -> Result<()> {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes =
                unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
            let global = alloc_global(bytes)?;
            let _ = unsafe { EmptyClipboard() };
            put(CF_UNICODETEXT, global)
        })();
        let _ = unsafe { CloseClipboard() };
        result
    }

    /// Replaces the clipboard with a PNG image, exposed as CF_DIBV5 and CF_DIB.
    pub fn set_image_png(png: &[u8]) -> Result<()> {
        let (rgba, width, height) = decode_png(png).context("decode clipboard PNG")?;
        let dibv5 = rgba_to_dibv5(&rgba, width as usize, height as usize)?;
        let dib = rgba_to_dib(&rgba, width as usize, height as usize)?;
        open()?;
        let result = (|| -> Result<()> {
            let global_v5 = alloc_global(&dibv5)?;
            let global_dib = alloc_global(&dib)?;
            let _ = unsafe { EmptyClipboard() };
            put(CF_DIBV5, global_v5)?;
            // A CF_DIB copy keeps older apps (and Paint) happy; losing it is
            // not fatal because CF_DIBV5 is already on the clipboard.
            if let Err(e) = put(CF_DIB, global_dib) {
                tracing::debug!(error = %e, "CF_DIB companion put failed");
            }
            Ok(())
        })();
        let _ = unsafe { CloseClipboard() };
        result
    }

    /// Replaces the clipboard with a file list (CF_HDROP).
    pub fn set_files(paths: &[String]) -> Result<()> {
        let existing: Vec<&String> = paths
            .iter()
            .filter(|p| !p.trim().is_empty() && std::path::Path::new(p.as_str()).exists())
            .collect();
        if existing.is_empty() {
            bail!("no existing files to put on the clipboard");
        }
        let mut wide = Vec::new();
        for path in &existing {
            wide.extend(path.encode_utf16());
            wide.push(0);
        }
        wide.push(0);
        // DROPFILES is 20 bytes: pFiles, POINT(0,0), fNC=0, fWide=1.
        let mut bytes = vec![0u8; 20];
        bytes[0..4].copy_from_slice(&20u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&1i32.to_le_bytes());
        let mut payload = vec![0u8; wide.len() * 2];
        for (i, unit) in wide.iter().enumerate() {
            payload[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&payload);

        open()?;
        let result = (|| -> Result<()> {
            let global = alloc_global(&bytes)?;
            let _ = unsafe { EmptyClipboard() };
            put(CF_HDROP, global)
        })();
        let _ = unsafe { CloseClipboard() };
        result
    }

    // ---- DIB -> RGBA -----------------------------------------------------

    fn le_u16(data: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([data[at], data[at + 1]])
    }

    fn le_u32(data: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
    }

    fn le_i32(data: &[u8], at: usize) -> i32 {
        le_u32(data, at) as i32
    }

    fn mask_component(pixel: u32, mask: u32) -> u8 {
        if mask == 0 {
            return 0;
        }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        let value = (pixel & mask) >> shift;
        if max == 0 {
            0
        } else {
            ((value * 255 + max / 2) / max).min(255) as u8
        }
    }

    /// Decodes a CF_DIB or CF_DIBV5 block (BITMAPINFOHEADER + pixels) as RGBA8.
    fn dib_to_png(data: &[u8]) -> Result<Vec<u8>> {
        if data.len() < 40 {
            bail!("truncated DIB");
        }
        let header_size = le_u32(data, 0) as usize;
        if header_size < 40 || header_size > data.len() {
            bail!("bad DIB header size {header_size}");
        }
        let compression = le_u32(data, 16);
        if compression == BI_PNG {
            // Some apps hand a complete PNG file through CF_DIB.
            return Ok(data[header_size..].to_vec());
        }
        if compression != BI_RGB && compression != BI_BITFIELDS {
            bail!("unsupported DIB compression {compression}");
        }
        let width = le_i32(data, 4);
        let height_raw = le_i32(data, 8);
        let bpp = le_u16(data, 14) as u32;
        if width <= 0 || height_raw == 0 {
            bail!("bad DIB size {width}x{height_raw}");
        }
        let height = height_raw.unsigned_abs();
        check_pixels(width as u32, height)?;
        let (w, h) = (width as usize, height as usize);
        let clr_used = le_u32(data, 32);

        let mut mask_r = 0u32;
        let mut mask_g = 0u32;
        let mut mask_b = 0u32;
        let mut mask_a = 0u32;
        if compression == BI_BITFIELDS {
            if header_size >= 52 && data.len() >= 56 {
                mask_r = le_u32(data, 40);
                mask_g = le_u32(data, 44);
                mask_b = le_u32(data, 48);
                mask_a = le_u32(data, 52);
            } else {
                // A 40-byte BITMAPINFOHEADER follows with three masks.
                if data.len() < 52 {
                    bail!("truncated DIB bitfields");
                }
                mask_r = le_u32(data, 40);
                mask_g = le_u32(data, 44);
                mask_b = le_u32(data, 48);
            }
        }
        let mut masks_after_header = 0usize;
        if compression == BI_BITFIELDS {
            masks_after_header = if header_size == 40 { 12 } else { 0 };
        }
        if bpp == 32 && mask_r == 0 {
            mask_r = 0x00FF_0000;
            mask_g = 0x0000_FF00;
            mask_b = 0x0000_00FF;
        } else if bpp == 16 && mask_r == 0 {
            mask_r = 0x7C00;
            mask_g = 0x03E0;
            mask_b = 0x001F;
        }

        let palette_len = if bpp <= 8 {
            let count = if clr_used == 0 {
                1usize << bpp
            } else {
                clr_used as usize
            };
            count.min(256)
        } else {
            0
        };
        let bits_offset = header_size + masks_after_header + palette_len * 4;
        let stride = ((w * bpp as usize + 31) / 32) * 4;
        let needed = bits_offset
            .checked_add(
                stride
                    .checked_mul(h)
                    .ok_or_else(|| anyhow!("DIB too large"))?,
            )
            .ok_or_else(|| anyhow!("DIB too large"))?;
        if data.len() < needed {
            bail!("truncated DIB pixels");
        }

        let top_down = height_raw < 0;
        let mut rgba = vec![0u8; w * h * 4];
        for row in 0..h {
            let src_row = if top_down { row } else { h - 1 - row };
            let row_start = bits_offset + src_row * stride;
            for col in 0..w {
                let (r, g, b, a) = match bpp {
                    32 => {
                        let px = le_u32(data, row_start + col * 4);
                        (
                            mask_component(px, mask_r),
                            mask_component(px, mask_g),
                            mask_component(px, mask_b),
                            if mask_a == 0 {
                                255
                            } else {
                                mask_component(px, mask_a)
                            },
                        )
                    }
                    24 => {
                        let at = row_start + col * 3;
                        (data[at + 2], data[at + 1], data[at], 255)
                    }
                    16 => {
                        let px = le_u16(data, row_start + col * 2) as u32;
                        (
                            mask_component(px, mask_r),
                            mask_component(px, mask_g),
                            mask_component(px, mask_b),
                            if mask_a == 0 {
                                255
                            } else {
                                mask_component(px, mask_a)
                            },
                        )
                    }
                    8 | 4 | 1 => {
                        let per_byte = 8 / bpp as usize;
                        let byte = data[row_start + col / per_byte];
                        let shift = (per_byte - 1 - (col % per_byte)) * bpp as usize;
                        let index = ((byte >> shift) as usize) & ((1usize << bpp) - 1);
                        if index >= palette_len {
                            (0, 0, 0, 255)
                        } else {
                            let at = header_size + masks_after_header + index * 4;
                            (data[at + 2], data[at + 1], data[at], 255)
                        }
                    }
                    other => bail!("unsupported DIB depth {other}"),
                };
                let at = (row * w + col) * 4;
                rgba[at] = r;
                rgba[at + 1] = g;
                rgba[at + 2] = b;
                rgba[at + 3] = a;
            }
        }

        // Some 32-bit producers leave the alpha mask zeroed even though the
        // image is opaque. Treat a fully transparent result as opaque.
        if mask_a != 0 && rgba.chunks_exact(4).all(|px| px[3] == 0) {
            for px in rgba.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        encode_png(&rgba, w as u32, h as u32)
    }

    fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(rgba)?;
        }
        Ok(out)
    }

    // ---- PNG -> RGBA -----------------------------------------------------

    fn decode_png(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
        decoder.set_transformations(
            png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info()?;
        // The header announces the size, so refuse an absurd one before the
        // buffer for it is allocated.
        check_pixels(reader.info().width, reader.info().height)?;
        let size = reader
            .output_buffer_size()
            .ok_or_else(|| anyhow!("PNG is too large"))?;
        let mut buf = vec![0u8; size];
        let info = reader.next_frame(&mut buf)?;
        let (w, h) = (info.width, info.height);
        check_pixels(w, h)?;
        let pixels = &buf[..info.buffer_size()];
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        match info.color_type {
            png::ColorType::Rgba => rgba.copy_from_slice(pixels),
            png::ColorType::Rgb => {
                for (dst, src) in rgba.chunks_exact_mut(4).zip(pixels.chunks_exact(3)) {
                    dst[0] = src[0];
                    dst[1] = src[1];
                    dst[2] = src[2];
                    dst[3] = 255;
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for (dst, src) in rgba.chunks_exact_mut(4).zip(pixels.chunks_exact(2)) {
                    dst[0] = src[0];
                    dst[1] = src[0];
                    dst[2] = src[0];
                    dst[3] = src[1];
                }
            }
            png::ColorType::Grayscale => {
                for (dst, src) in rgba.chunks_exact_mut(4).zip(pixels.iter()) {
                    dst[0] = *src;
                    dst[1] = *src;
                    dst[2] = *src;
                    dst[3] = 255;
                }
            }
            png::ColorType::Indexed => bail!("indexed PNG was not expanded"),
        }
        Ok((rgba, w, h))
    }

    /// BITMAPV5HEADER (124 bytes) + bottom-up BGRA pixels.
    fn rgba_to_dibv5(rgba: &[u8], w: usize, h: usize) -> Result<Vec<u8>> {
        let mut out = vec![0u8; 124];
        out[0..4].copy_from_slice(&124u32.to_le_bytes());
        out[4..8].copy_from_slice(&(w as i32).to_le_bytes());
        out[8..12].copy_from_slice(&(h as i32).to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes());
        out[14..16].copy_from_slice(&32u16.to_le_bytes());
        out[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
        let image_size = (w as u32).saturating_mul(h as u32).saturating_mul(4);
        out[20..24].copy_from_slice(&image_size.to_le_bytes());
        out[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        out[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        out[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        out[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        // LCS_sRGB
        out[56..60].copy_from_slice(&0x7352_4742u32.to_le_bytes());
        push_bgra(&mut out, rgba, w, h);
        Ok(out)
    }

    /// BITMAPINFOHEADER (40 bytes) + bottom-up BGRA pixels, opaque.
    fn rgba_to_dib(rgba: &[u8], w: usize, h: usize) -> Result<Vec<u8>> {
        let mut out = vec![0u8; 40];
        out[0..4].copy_from_slice(&40u32.to_le_bytes());
        out[4..8].copy_from_slice(&(w as i32).to_le_bytes());
        out[8..12].copy_from_slice(&(h as i32).to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes());
        out[14..16].copy_from_slice(&32u16.to_le_bytes());
        out[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
        let image_size = (w as u32).saturating_mul(h as u32).saturating_mul(4);
        out[20..24].copy_from_slice(&image_size.to_le_bytes());
        push_bgra(&mut out, rgba, w, h);
        Ok(out)
    }

    fn push_bgra(out: &mut Vec<u8>, rgba: &[u8], w: usize, h: usize) {
        out.reserve(w * h * 4);
        for row in (0..h).rev() {
            for col in 0..w {
                let at = (row * w + col) * 4;
                out.push(rgba[at + 2]);
                out.push(rgba[at + 1]);
                out.push(rgba[at]);
                out.push(rgba[at + 3]);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 40-byte BITMAPINFOHEADER + bottom-up 24-bit pixels.
        fn dib24(width: i32, height: i32, pixels: &[u8]) -> Vec<u8> {
            let mut data = vec![0u8; 40];
            data[0..4].copy_from_slice(&40u32.to_le_bytes());
            data[4..8].copy_from_slice(&width.to_le_bytes());
            data[8..12].copy_from_slice(&height.to_le_bytes());
            data[12..14].copy_from_slice(&1u16.to_le_bytes());
            data[14..16].copy_from_slice(&24u16.to_le_bytes());
            data[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
            data.extend_from_slice(pixels);
            data
        }

        #[test]
        fn a_24bit_dib_decodes_to_png() {
            // 2x1: blue, red, bottom-up so stored left to right here.
            let data = dib24(2, 1, &[255, 0, 0, 0, 0, 255, 0, 0]);
            let png = dib_to_png(&data).expect("decodes");
            assert_eq!(&png[1..4], b"PNG");
        }

        #[test]
        fn a_truncated_bitfields_header_is_an_error_not_a_panic() {
            // Claims a 52-byte BITMAPV4 header but stops right after it, so the
            // alpha mask would be read past the end of the block.
            let mut data = vec![0u8; 52];
            data[0..4].copy_from_slice(&52u32.to_le_bytes());
            data[4..8].copy_from_slice(&1i32.to_le_bytes());
            data[8..12].copy_from_slice(&1i32.to_le_bytes());
            data[12..14].copy_from_slice(&1u16.to_le_bytes());
            data[14..16].copy_from_slice(&32u16.to_le_bytes());
            data[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
            assert!(dib_to_png(&data).is_err());
        }

        #[test]
        fn a_header_larger_than_the_block_is_rejected() {
            let mut data = vec![0u8; 32];
            data[0..4].copy_from_slice(&124u32.to_le_bytes());
            assert!(dib_to_png(&data).is_err());
            assert!(dib_to_png(&[0u8; 4]).is_err());
        }

        #[test]
        fn huge_edges_are_refused() {
            let data = dib24(MAX_EDGE as i32 + 1, 1, &[]);
            assert!(dib_to_png(&data).is_err());
        }

        #[test]
        fn a_huge_pixel_count_is_refused_before_it_is_allocated() {
            // Both edges are legal, so only the pixel budget can stop this one.
            assert!(check_pixels(8_192, 8_192).is_err());
            assert!(check_pixels(16_384, 16_384).is_err());
            assert!(check_pixels(0, 1080).is_err());
            assert!(check_pixels(1920, 0).is_err());
            assert!(check_pixels(3_840, 2_160).is_ok());
        }

        #[test]
        fn a_wide_dib_header_cannot_ask_for_a_gigabyte() {
            let data = dib24(8_192, 8_192, &[]);
            assert!(dib_to_png(&data).is_err());
        }
    }
}

#[cfg(windows)]
pub use win::{sequence, set_files, set_image_png, set_text, snapshot};

/// Builds protocol file entries for paths on the host clipboard.
#[cfg(windows)]
pub fn file_entries(paths: &[String]) -> Vec<planetdesk_protocol::v1::FileEntry> {
    paths
        .iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(path).ok()?;
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone());
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some(planetdesk_protocol::v1::FileEntry {
                name,
                path: path.clone(),
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                mtime,
            })
        })
        .collect()
}

/// Non-Windows hosts have no clipboard bridge yet.
#[cfg(not(windows))]
#[derive(Clone, Default, Debug)]
pub struct Snapshot {
    pub seq: u32,
    pub text: Option<String>,
    pub image_png: Option<Vec<u8>>,
    pub files: Vec<String>,
}

#[cfg(not(windows))]
pub fn sequence() -> u32 {
    0
}

#[cfg(not(windows))]
pub fn snapshot() -> Snapshot {
    Snapshot::default()
}

#[cfg(not(windows))]
pub fn get_text() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn get_image_png() -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
pub fn get_files() -> Vec<String> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn set_text(_text: &str) -> anyhow::Result<()> {
    Err(anyhow::anyhow!(
        "clipboard sync is only implemented on Windows"
    ))
}

#[cfg(not(windows))]
pub fn set_image_png(_png: &[u8]) -> anyhow::Result<()> {
    Err(anyhow::anyhow!(
        "clipboard sync is only implemented on Windows"
    ))
}

#[cfg(not(windows))]
pub fn set_files(_paths: &[String]) -> anyhow::Result<()> {
    Err(anyhow::anyhow!(
        "clipboard sync is only implemented on Windows"
    ))
}

#[cfg(not(windows))]
pub fn file_entries(_paths: &[String]) -> Vec<planetdesk_protocol::v1::FileEntry> {
    Vec::new()
}
