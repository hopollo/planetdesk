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
        let mut enc = Self {
            inner: EncoderImpl::Software(H264Encoder::new(width, height, bitrate_bps, fps)?),
            width,
            height,
            bitrate_bps,
            fps,
        };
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
        match mf {
            Ok(mf) => {
                tracing::info!(
                    mft = mf.name(),
                    hardware = mf.is_hardware(),
                    codec = mf.codec().as_str(),
                    "Media Foundation encoder bound to the capture device"
                );
                enc.inner = EncoderImpl::Mf(mf);
            }
            Err(e) => {
                tracing::warn!(error = %e, "shared-device encoder unavailable, using OpenH264")
            }
        }
        Ok(enc)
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

pub fn available_encoders() -> Vec<&'static str> {
    vec!["h264", "hevc", "h264-software"]
}
