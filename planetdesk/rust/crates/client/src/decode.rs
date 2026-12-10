//! Decoding of received H.264/HEVC frames.
//!
//! On Windows the stream goes to the GPU through Media Foundation at full
//! resolution. Everywhere else, and as a fallback when no hardware decoder is
//! available, openh264 decodes in software. The Android software path is the
//! only one that downscales: the phone's panel is smaller than the host
//! picture and its CPU cannot afford the full frame.

use crate::Frame;
use anyhow::Result;
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

pub struct VideoDecoder {
    decoder: Decoder,
    #[cfg(windows)]
    mf: Option<crate::mf_decode::MfDecoder>,
    /// Set after a Media Foundation failure so the rest of the session uses
    /// software decode instead of retrying a broken driver on every keyframe.
    #[cfg(windows)]
    mf_off: bool,
    // Only the Windows Media Foundation path reads these; Android always uses
    // the software decoder and ignores the host's announced codec.
    #[cfg_attr(not(windows), allow(dead_code))]
    codec: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    width: u32,
    #[cfg_attr(not(windows), allow(dead_code))]
    height: u32,
    rgba: Vec<u8>,
    target_width: usize,
    downscale: u32,
}

impl VideoDecoder {
    pub fn new(downscale: u32, codec: &str, width: u32, height: u32) -> Result<Self> {
        Ok(Self {
            decoder: Decoder::new()?,
            #[cfg(windows)]
            mf: None,
            #[cfg(windows)]
            mf_off: false,
            codec: codec.to_string(),
            width,
            height,
            rgba: Vec::new(),
            target_width: 0,
            downscale: downscale.max(1),
        })
    }

    /// Name of the decoder currently producing frames, for the host UI.
    pub fn name(&self) -> &str {
        #[cfg(windows)]
        if let Some(mf) = &self.mf {
            return mf.name();
        }
        "openh264"
    }

    /// True when pictures come from a hardware decoder.
    pub fn is_hw(&self) -> bool {
        #[cfg(windows)]
        {
            self.mf.as_ref().is_some_and(|mf| mf.is_hardware())
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Decodes one Annex-B access unit; returns a ready-to-upload RGBA frame.
    pub fn decode(&mut self, packet: &[u8], seq: u64) -> Result<Option<Frame>> {
        // While Media Foundation owns the stream, a `None` means "no picture
        // yet", not "try openh264": feeding the same access unit to both
        // decoders corrupts the software decoder's state and rebuilds it on
        // every frame.
        #[cfg(windows)]
        {
            if self.mf.is_some() || !self.mf_off {
                return self.decode_hw(packet, seq);
            }
        }
        self.decode_sw(packet, seq)
    }

    #[cfg(windows)]
    fn decode_hw(&mut self, packet: &[u8], seq: u64) -> Result<Option<Frame>> {
        if self.mf.is_none() {
            if self.mf_off {
                return Ok(None);
            }
            // The first keyframe carries the SPS, so the stream's real
            // geometry is known before the transform is configured.
            let (w, h) = crate::bitstream::sps_dimensions(packet)
                .filter(|&(w, h)| w >= 16 && h >= 16)
                .unwrap_or((self.width, self.height));
            if w < 16 || h < 16 {
                // No geometry yet: skip, the next keyframe will bring it.
                return Ok(None);
            }
            match crate::mf_decode::MfDecoder::new(&self.codec, w, h) {
                Ok(decoder) => {
                    tracing::info!(
                        decoder = decoder.name(),
                        codec = %self.codec,
                        width = w,
                        height = h,
                        hardware = decoder.is_hardware(),
                        "Media Foundation decode"
                    );
                    self.mf = Some(decoder);
                }
                Err(e) => {
                    tracing::warn!("hardware decode unavailable, using openh264: {e:#}");
                    self.mf_off = true;
                    // openh264 only speaks H.264; let the caller surface the
                    // codec mismatch instead of feeding HEVC to it.
                    if self.codec == "hevc" {
                        return Err(e);
                    }
                    self.decoder = Decoder::new()?;
                    return Ok(None);
                }
            }
        }
        let decoder = self.mf.as_mut().expect("decoder created above");
        match decoder.decode(packet, seq) {
            Ok(frame) => Ok(frame),
            Err(e) => {
                tracing::warn!("hardware decode failed, falling back to openh264: {e:#}");
                self.mf = None;
                self.mf_off = true;
                if self.codec == "hevc" {
                    return Err(e);
                }
                self.decoder = Decoder::new()?;
                Ok(None)
            }
        }
    }

    fn decode_sw(&mut self, packet: &[u8], seq: u64) -> Result<Option<Frame>> {
        let Some(yuv) = self.decoder.decode(packet)? else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        if self.rgba.len() != w * h * 4 {
            self.rgba.resize(w * h * 4, 0);
            self.target_width = w;
        }
        yuv.write_rgba8(&mut self.rgba);

        let d = self.downscale as usize;
        if d == 1 {
            return Ok(Some(Frame {
                width: w as u32,
                height: h as u32,
                rgba: self.rgba.clone(),
                seq,
            }));
        }

        let (ow, oh) = (w / d, h / d);
        let mut out = vec![0u8; ow * oh * 4];
        for oy in 0..oh {
            let sy = oy * d;
            for ox in 0..ow {
                let sx = ox * d;
                let si = (sy * w + sx) * 4;
                let di = (oy * ow + ox) * 4;
                out[di..di + 4].copy_from_slice(&self.rgba[si..si + 4]);
            }
        }
        Ok(Some(Frame {
            width: ow as u32,
            height: oh as u32,
            rgba: out,
            seq,
        }))
    }
}
