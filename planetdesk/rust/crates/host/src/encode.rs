//! H.264 encoding via OpenH264 (software). Hardware backends (NVENC/AMF/QSV)
//! plug in behind the same `VideoEncoder` trait later.

use anyhow::{anyhow, Result};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use openh264::OpenH264API;

pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// Video codec negotiated with the controller. Both are carried in Annex-B
/// byte streams; the controller picks its decoder from `CaptureState.codec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

impl VideoCodec {
    /// Accepts the aliases a controller or config file may send.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "hevc" | "h265" | "h.265" => Self::Hevc,
            _ => Self::H264,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

/// Selected H.264 encoder: a hardware Media Foundation MFT when one exists,
/// otherwise (and after any hardware failure) the software OpenH264 path.
pub struct VideoEncoder {
    inner: EncoderImpl,
    width: u32,
    height: u32,
    bitrate_bps: u32,
    fps: u32,
    /// Set when no encoder reads the capture GPU's textures: each one is copied
    /// to system memory first.
    #[cfg(windows)]
    readback: Option<crate::readback::Readback>,
}

/// Software encoding cannot keep up above 1080p, so larger screens are shrunk
/// by a whole factor first.
const SOFTWARE_MAX_PIXELS: u32 = 1920 * 1200;

/// Smallest whole divisor that brings the picture within `SOFTWARE_MAX_PIXELS`.
fn software_scale(width: u32, height: u32) -> u32 {
    (1..)
        .find(|f| (width / f) * (height / f) <= SOFTWARE_MAX_PIXELS)
        .unwrap_or(1)
}

enum EncoderImpl {
    #[cfg(windows)]
    Mf(crate::mf::MfEncoder),
    Software(H264Encoder),
}

impl VideoEncoder {
    pub fn new(width: u32, height: u32, bitrate_bps: u32, fps: u32) -> Result<Self> {
        Self::new_with_codec(width, height, bitrate_bps, fps, VideoCodec::H264)
    }

    /// Same as [`new`], but asks the hardware path for `codec`.
    pub fn new_with_codec(
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
    ) -> Result<Self> {
        let mut enc = Self {
            inner: EncoderImpl::Software(H264Encoder::new(width, height, bitrate_bps, fps)?),
            width,
            height,
            bitrate_bps,
            fps,
            #[cfg(windows)]
            readback: None,
        };
        // PD_ENCODER=sw skips the hardware probe entirely.
        let prefer_sw = std::env::var("PD_ENCODER")
            .map(|v| v.eq_ignore_ascii_case("sw"))
            .unwrap_or(false);
        #[cfg(windows)]
        if !prefer_sw {
            let mf = match crate::mf::MfEncoder::new(width, height, bitrate_bps, fps, codec) {
                Ok(mf) => Ok(mf),
                Err(e) if codec != VideoCodec::H264 => {
                    tracing::warn!(error = %e, codec = codec.as_str(), "codec encoder unavailable, trying H.264");
                    crate::mf::MfEncoder::new(width, height, bitrate_bps, fps, VideoCodec::H264)
                }
                Err(e) => Err(e),
            };
            match mf {
                Ok(mf) => {
                    tracing::info!(
                        mft = mf.name(),
                        hardware = mf.is_hardware(),
                        codec = mf.codec().as_str(),
                        "Media Foundation encoder selected"
                    );
                    enc.inner = EncoderImpl::Mf(mf);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "no Media Foundation encoder, using OpenH264");
                }
            }
        }
        Ok(enc)
    }

    /// Builds an encoder that reads textures from `device`, which is the device
    /// capture writes into. Required for the zero-copy path.
    #[cfg(windows)]
    pub fn new_shared(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
    ) -> Result<Self> {
        Self::new_shared_with_codec(device, width, height, bitrate_bps, fps, VideoCodec::H264)
    }

    /// Shared-device variant that also chooses the codec.
    #[cfg(windows)]
    pub fn new_shared_with_codec(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
    ) -> Result<Self> {
        let mf = match crate::mf::MfEncoder::new_shared(
            device,
            width,
            height,
            bitrate_bps,
            fps,
            codec,
        ) {
            Ok(mf) => Ok(mf),
            Err(e) if codec != VideoCodec::H264 => {
                tracing::warn!(error = %e, codec = codec.as_str(), "codec encoder unavailable, trying H.264");
                crate::mf::MfEncoder::new_shared(
                    device,
                    width,
                    height,
                    bitrate_bps,
                    fps,
                    VideoCodec::H264,
                )
            }
            Err(e) => Err(e),
        };
        let mf = match mf {
            Ok(mf) => mf,
            Err(e) => {
                tracing::warn!(error = %e, "no encoder reads the capture GPU, copying frames to memory");
                return Self::new_readback(device, width, height, bitrate_bps, fps, codec);
            }
        };
        tracing::info!(
            mft = mf.name(),
            hardware = mf.is_hardware(),
            codec = mf.codec().as_str(),
            "Media Foundation encoder bound to the capture device"
        );
        Ok(Self {
            inner: EncoderImpl::Mf(mf),
            width,
            height,
            bitrate_bps,
            fps,
            readback: None,
        })
    }

    /// Encoder for textures of `device` that no encoder can read directly.
    #[cfg(windows)]
    fn new_readback(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        width: u32,
        height: u32,
        bitrate_bps: u32,
        fps: u32,
        codec: VideoCodec,
    ) -> Result<Self> {
        let (even_w, even_h) = (width & !1, height & !1);
        let mut enc = Self::new_with_codec(even_w, even_h, bitrate_bps, fps, codec)?;
        let mut scale = 1;
        if matches!(enc.inner, EncoderImpl::Software(_)) {
            scale = software_scale(width, height);
            if scale > 1 {
                let (w, h) = ((width / scale) & !1, (height / scale) & !1);
                enc.inner = EncoderImpl::Software(H264Encoder::new(w, h, bitrate_bps, fps)?);
                (enc.width, enc.height) = (w, h);
            }
        }
        enc.readback = Some(crate::readback::Readback::new(
            device, width, height, scale,
        )?);
        Ok(enc)
    }

    /// Size of the encoded picture, smaller than the screen when it was shrunk.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn describe(&self) -> String {
        match &self.inner {
            #[cfg(windows)]
            EncoderImpl::Mf(e) => format!(
                "{} {} (hardware={})",
                e.codec().as_str(),
                e.name(),
                e.is_hardware()
            ),
            EncoderImpl::Software(_) => "openh264-software".to_string(),
        }
    }

    /// Codec actually being produced, which may be H.264 after a HEVC fallback.
    pub fn codec(&self) -> VideoCodec {
        match &self.inner {
            #[cfg(windows)]
            EncoderImpl::Mf(e) => e.codec(),
            EncoderImpl::Software(_) => VideoCodec::H264,
        }
    }

    pub fn encode_bgra(&mut self, bgra: &[u8]) -> Result<Vec<EncodedFrame>> {
        #[cfg(windows)]
        if let EncoderImpl::Mf(e) = &mut self.inner {
            match e.encode_bgra(bgra) {
                Ok(chunks) => return Ok(chunks),
                Err(err) => {
                    // A broken hardware encoder must never take the session down:
                    // degrade to software once and keep streaming.
                    tracing::warn!(error = %err, "hardware encoder failed, falling back to OpenH264");
                    self.inner = EncoderImpl::Software(H264Encoder::new(
                        self.width,
                        self.height,
                        self.bitrate_bps,
                        self.fps,
                    )?);
                }
            }
        }
        match &mut self.inner {
            #[cfg(windows)]
            EncoderImpl::Mf(e) => e.encode_bgra(bgra),
            EncoderImpl::Software(e) => Ok(vec![e.encode_bgra(bgra)?]),
        }
    }

    /// Encodes a texture that already lives on the hardware encoder's device.
    #[cfg(windows)]
    pub fn encode_texture(
        &mut self,
        texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ) -> Result<Vec<EncodedFrame>> {
        if let Some(mut readback) = self.readback.take() {
            let result = readback
                .read(texture)
                .and_then(|bgra| self.encode_bgra(bgra));
            self.readback = Some(readback);
            return result;
        }
        match &mut self.inner {
            EncoderImpl::Mf(e) => e.encode_texture(texture),
            EncoderImpl::Software(_) => Err(anyhow!("software encoder cannot read textures")),
        }
    }

    /// Hands a texture to the encoder without waiting for output.
    #[cfg(windows)]
    pub fn try_submit_texture(
        &mut self,
        texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    ) -> Result<bool> {
        match &mut self.inner {
            EncoderImpl::Mf(e) => e.try_submit_texture(texture),
            EncoderImpl::Software(_) => Err(anyhow!("software encoder cannot read textures")),
        }
    }

    /// Collects encoded chunks that are already finished.
    #[cfg(windows)]
    pub fn drain(&mut self) -> Result<Vec<EncodedFrame>> {
        match &mut self.inner {
            EncoderImpl::Mf(e) => e.drain(),
            EncoderImpl::Software(_) => Ok(Vec::new()),
        }
    }

    /// Retargets the bitrate of a running encoder; false if unsupported.
    #[cfg(windows)]
    pub fn set_bitrate(&mut self, bitrate_bps: u32) -> bool {
        match &mut self.inner {
            EncoderImpl::Mf(e) => e.set_bitrate(bitrate_bps),
            EncoderImpl::Software(_) => false,
        }
    }

    /// The D3D11 device the hardware encoder reads from, when there is one.
    #[cfg(windows)]
    pub fn device(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        match &self.inner {
            EncoderImpl::Mf(e) => e.device(),
            EncoderImpl::Software(_) => None,
        }
    }

    pub fn request_keyframe(&mut self) {
        match &mut self.inner {
            #[cfg(windows)]
            EncoderImpl::Mf(e) => e.request_keyframe(),
            EncoderImpl::Software(e) => e.request_keyframe(),
        }
    }

    pub fn stats(&self) -> (u64, u64) {
        match &self.inner {
            #[cfg(windows)]
            EncoderImpl::Mf(e) => e.stats(),
            EncoderImpl::Software(e) => e.stats(),
        }
    }
}

pub struct H264Encoder {
    enc: Encoder,
    yuv: YUVBuffer,
    width: usize,
    height: usize,
    frames: u64,
    keyframes: u64,
    keyframe_interval: u64,
}

impl H264Encoder {
    pub fn new(width: u32, height: u32, bitrate_bps: u32, fps: u32) -> Result<Self> {
        // OpenH264 requires even dimensions.
        let width = (width as usize) & !1;
        let height = (height as usize) & !1;
        if width < 16 || height < 16 {
            return Err(anyhow!("capture surface too small: {width}x{height}"));
        }
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .usage_type(UsageType::ScreenContentRealTime)
            .num_threads(0);
        let enc = Encoder::with_api_config(OpenH264API::from_source(), cfg)?;
        Ok(Self {
            enc,
            yuv: YUVBuffer::new(width, height),
            width,
            height,
            frames: 0,
            keyframes: 0,
            // Ask for a keyframe every 2 seconds worth of frames.
            keyframe_interval: (fps.max(1) as u64) * 2,
        })
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.frames, self.keyframes)
    }

    pub fn request_keyframe(&mut self) {
        self.enc.force_intra_frame();
    }

    /// Encodes one packed BGRA8 frame (already cropped to `width x height`).
    pub fn encode_bgra(&mut self, bgra: &[u8]) -> Result<EncodedFrame> {
        let need = self.width * self.height * 4;
        if bgra.len() < need {
            return Err(anyhow!(
                "frame buffer too small: got {} need {}",
                bgra.len(),
                need
            ));
        }
        self.yuv
            .read_bgra8(BgraSliceU8::new(&bgra[..need], (self.width, self.height)));
        if self.frames > 0 && self.frames % self.keyframe_interval == 0 {
            self.enc.force_intra_frame();
        }
        let stream = self.enc.encode(&self.yuv)?;
        let data = stream.to_vec();
        let keyframe = contains_idr(&data);
        self.frames += 1;
        if keyframe {
            self.keyframes += 1;
        }
        Ok(EncodedFrame { data, keyframe })
    }
}

/// True when the Annex-B stream contains an IDR slice (NAL type 5).
pub(crate) fn contains_idr(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let nal = data[i + 3] & 0x1f;
            if nal == 5 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// True when the HEVC Annex-B stream contains a random access slice
/// (NAL types 16 to 21).
pub(crate) fn contains_hevc_irap(data: &[u8]) -> bool {
    data.windows(4)
        .any(|w| w[..3] == [0, 0, 1] && (16..=21).contains(&((w[3] >> 1) & 0x3f)))
}

pub fn available_encoders() -> Vec<&'static str> {
    vec!["h264", "hevc", "h264-software"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hevc_keyframes_are_recognised() {
        // VPS (32), then IDR_W_RADL (19), against a plain TRAIL_R (1).
        assert!(contains_hevc_irap(&[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x26, 1]));
        assert!(!contains_hevc_irap(&[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x02, 1]));
    }

    #[test]
    fn software_scale_shrinks_only_large_screens() {
        assert_eq!(software_scale(1920, 1080), 1);
        assert_eq!(software_scale(1920, 1200), 1);
        assert_eq!(software_scale(2560, 1440), 2);
        assert_eq!(software_scale(3840, 2160), 2);
        assert_eq!(software_scale(7680, 4320), 4);
    }

    /// The black screen: a GPU no encoder accepts must still give a picture.
    /// Uses the WARP software GPU, which no vendor encoder reads.
    #[cfg(windows)]
    #[test]
    fn textures_no_encoder_reads_still_encode() {
        let device = crate::readback::tests::warp_device();
        let texture = crate::readback::tests::texture(&device, 2560, 1440, [10, 200, 30, 255]);
        let mut enc = VideoEncoder::new_shared_with_codec(
            &device,
            2560,
            1440,
            4_000_000,
            30,
            VideoCodec::H264,
        )
        .expect("an encoder for any GPU");
        assert!(enc.readback.is_some(), "WARP must take the readback path");
        let bytes: usize = (0..10)
            .flat_map(|_| enc.encode_texture(&texture).expect("encode"))
            .map(|f| f.data.len())
            .sum();
        assert!(bytes > 0, "no picture from {}", enc.describe());
    }
}
