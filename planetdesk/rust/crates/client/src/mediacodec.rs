//! Android hardware H.264/HEVC decode straight into a Surface (Android only).
//!
//! The NDK `AMediaCodec` decoder renders into an `ANativeWindow` obtained with
//! `ANativeWindow_fromSurface`, so decoded pictures never touch the CPU. The
//! configure keys are `low-latency`, `priority`, `operating-rate` plus the
//! vendor low-latency switches, and we retry with a plainer config when a
//! vendor rejects the low-latency one.
//!
//! The Surface comes from a Flutter texture created by the Kotlin bridge,
//! which hands it over through `VideoBridge.nativeSetSurface`.
//!
//! Three `const` switches at the top of this file exist for on-device A/B
//! measurement of the decode stall (`queue_input_to_output` never drops below
//! one frame interval because the vendor decoder holds a picture until another
//! buffer arrives): `APPEND_AUD`, `VDEC_LOWLATENCY_KEY` and
//! `FORCE_DECODER_NAME`.

use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// --- A/B switches for on-device measurement -------------------------------
// Flip one at a time and measure `queue_input_to_output` from the device log.

/// Terminate every input access unit with an access-unit delimiter. Vendor
/// decoders (Unisoc/SPRD in particular) parse with their own bitstream framer,
/// which finishes the last slice of a buffer only when it sees the next start
/// code. Without a trailing start code the picture stays inside the decoder
/// until the *next* access unit arrives, which is exactly the one-frame-deep
/// output stall we see (frame N released after N+1/N+2 was queued). An AUD
/// makes every input buffer self-delimiting, so N is decodable on arrival.
/// The H.264 splitter feeds fully delimited access units for the same reason.
const APPEND_AUD: bool = true;

/// Plain `vdec-lowlatency` key, set next to `low-latency`. It is
/// not a libmediandk constant but a vendor key name that some SPRD/MTK builds
/// read directly. Unknown keys are ignored by every conforming decoder.
const VDEC_LOWLATENCY_KEY: bool = true;

/// Force a decoder component by name instead of `createDecoderByType`, so an
/// A/B can compare e.g. `c2.sprd.avc.decoder` against the default pick. Only
/// applied when the mime type matches the suffix; otherwise ignored.
const FORCE_DECODER_NAME: Option<&str> = None;

/// Access-unit delimiter NAL (`nal_unit_type` 9, `primary_pic_type` 7) with an
/// Annex-B 4-byte start code.
const AUD_NAL: [u8; 6] = [0x00, 0x00, 0x00, 0x01, 0x09, 0xf0];

/// `PROP_VALUE_MAX` in bionic.
const PROP_VALUE_MAX: usize = 92;

#[link(name = "android")]
extern "C" {
    fn __system_property_get(name: *const c_char, value: *mut c_char) -> i32;
}

/// Reads an Android system property; empty string when it is not set.
fn prop(name: &str) -> String {
    let mut buf = [0u8; PROP_VALUE_MAX];
    let n = unsafe { __system_property_get(cstr(name).as_ptr(), buf.as_mut_ptr() as *mut c_char) };
    if n <= 0 {
        return String::new();
    }
    let len = (n as usize).min(PROP_VALUE_MAX);
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

/// Boolean property with a compiled-in default: `0`/`false`/`off` disable.
fn prop_flag(name: &str, default: bool) -> bool {
    let v = prop(name);
    if v.is_empty() {
        default
    } else {
        !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
    }
}

/// Runtime A/B knobs, read from system properties every time a decoder is
/// configured, so a measurement round needs no APK rebuild:
///
/// ```text
/// adb shell setprop debug.planetdesk.decoder c2.unisoc.avc.decoder
/// adb shell setprop debug.planetdesk.aud 0
/// adb shell setprop debug.planetdesk.vdec 0
/// adb shell setprop debug.planetdesk.decoder ''      # back to the default
/// ```
///
/// A property change only affects the *next* decoder creation: switch the
/// streamed display, toggle the codec, or let a keyframe rebuild happen.
struct Switches {
    /// Component name forced through `AMediaCodec_createCodecByName`.
    decoder: Option<String>,
    /// Append an access-unit delimiter to every input buffer.
    aud: bool,
    /// Set the plain `vdec-lowlatency` vendor key.
    vdec: bool,
}

impl Switches {
    fn read() -> Self {
        let forced = prop("debug.planetdesk.decoder");
        Self {
            decoder: (!forced.is_empty() && forced != "0").then_some(forced),
            aud: prop_flag("debug.planetdesk.aud", APPEND_AUD),
            vdec: prop_flag("debug.planetdesk.vdec", VDEC_LOWLATENCY_KEY),
        }
    }
}

#[repr(C)]
struct AMediaCodecBufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

type Codec = c_void;
type Format = c_void;
type Window = c_void;

#[link(name = "mediandk")]
extern "C" {
    fn AMediaCodec_createDecoderByType(mime: *const c_char) -> *mut Codec;
    fn AMediaCodec_createCodecByName(name: *const c_char) -> *mut Codec;
    fn AMediaCodec_configure(
        codec: *mut Codec,
        format: *const Format,
        surface: *mut Window,
        crypto: *mut c_void,
        flags: u32,
    ) -> i32;
    fn AMediaCodec_start(codec: *mut Codec) -> i32;
    fn AMediaCodec_stop(codec: *mut Codec) -> i32;
    fn AMediaCodec_delete(codec: *mut Codec) -> i32;
    fn AMediaCodec_getName(codec: *mut Codec, out: *mut *mut c_char) -> i32;
    fn AMediaCodec_releaseName(codec: *mut Codec, name: *mut c_char);
    fn AMediaCodec_dequeueInputBuffer(codec: *mut Codec, timeout_us: i64) -> isize;
    fn AMediaCodec_getInputBuffer(codec: *mut Codec, idx: usize, out_size: *mut usize) -> *mut u8;
    fn AMediaCodec_queueInputBuffer(
        codec: *mut Codec,
        idx: usize,
        offset: i64,
        size: usize,
        time_us: u64,
        flags: u32,
    ) -> i32;
    fn AMediaCodec_dequeueOutputBuffer(
        codec: *mut Codec,
        info: *mut AMediaCodecBufferInfo,
        timeout_us: i64,
    ) -> isize;
    fn AMediaCodec_releaseOutputBuffer(codec: *mut Codec, idx: usize, render: bool) -> i32;
    fn AMediaCodec_getOutputFormat(codec: *mut Codec) -> *mut Format;

    fn AMediaFormat_new() -> *mut Format;
    fn AMediaFormat_delete(format: *mut Format) -> i32;
    fn AMediaFormat_setString(format: *mut Format, name: *const c_char, value: *const c_char);
    fn AMediaFormat_setInt32(format: *mut Format, name: *const c_char, value: i32);
    fn AMediaFormat_getInt32(format: *mut Format, name: *const c_char, out: *mut i32) -> bool;
}

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: *mut c_void) -> *mut Window;
    fn ANativeWindow_acquire(window: *mut Window);
    fn ANativeWindow_release(window: *mut Window);
}

const INFO_TRY_AGAIN_LATER: isize = -1;
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;

/// Rolling per-stage latency samples for the hardware decode path. Logs the
/// median about every two seconds; capped so a long session stays bounded.
struct RollingStage {
    name: &'static str,
    samples: VecDeque<u32>,
    last_log: Instant,
    /// True when the samples are counts (frames) rather than microseconds.
    count: bool,
}

impl RollingStage {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            samples: VecDeque::with_capacity(128),
            last_log: Instant::now(),
            count: false,
        }
    }

    fn new_count(name: &'static str) -> Self {
        Self {
            count: true,
            ..Self::new(name)
        }
    }

    fn record_us(&mut self, us: u64) {
        if self.samples.len() >= 128 {
            self.samples.pop_front();
        }
        self.samples.push_back(us.min(u32::MAX as u64) as u32);
    }

    fn log_if_due(&mut self, ctx: &str) {
        if self.last_log.elapsed() < Duration::from_secs(2) || self.samples.is_empty() {
            return;
        }
        let median = self.median().unwrap_or(0);
        let samples = self.samples.len();
        if self.count {
            tracing::info!(
                stage = self.name,
                decoder = ctx,
                median_frames = median,
                samples,
                "client video latency"
            );
        } else {
            tracing::info!(
                stage = self.name,
                decoder = ctx,
                median_ms = median as f64 / 1000.0,
                samples,
                "client video latency"
            );
        }
        self.last_log = Instant::now();
    }

    /// Median of the current window, in the stage's own unit.
    fn median(&self) -> Option<u32> {
        if self.samples.is_empty() {
            return None;
        }
        let mut sorted: Vec<u32> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        Some(sorted[sorted.len() / 2])
    }
}

struct DecodeLatency {
    recv_to_queue: RollingStage,
    queue_to_output: RollingStage,
    output_to_render: RollingStage,
    /// Network receive minus the host send time. Includes host/phone clock skew.
    one_way: RollingStage,
    /// Access units queued but not yet shown: the decoder's pipeline depth.
    in_flight: RollingStage,
    /// Spacing between consecutive access units: the streamed frame interval.
    au_interval: RollingStage,
    /// Decoded pictures discarded because a newer one was already waiting.
    skipped: u32,
    /// Decoder identity plus the A/B switches in force, repeated on every log
    /// line so a captured log is self-describing.
    label: String,
    last_summary: Instant,
}

impl DecodeLatency {
    fn new(label: String) -> Self {
        Self {
            recv_to_queue: RollingStage::new("recv_to_queue_input"),
            queue_to_output: RollingStage::new("queue_input_to_output"),
            output_to_render: RollingStage::new("output_to_render"),
            one_way: RollingStage::new("one_way_clock_skew_included"),
            in_flight: RollingStage::new_count("frames_in_flight"),
            au_interval: RollingStage::new("au_interval"),
            skipped: 0,
            label,
            last_summary: Instant::now(),
        }
    }

    fn note_skip(&mut self, pictures: u32) {
        self.skipped = self.skipped.saturating_add(pictures);
    }

    fn log_if_due(&mut self) {
        let label = self.label.clone();
        self.recv_to_queue.log_if_due(&label);
        self.queue_to_output.log_if_due(&label);
        self.output_to_render.log_if_due(&label);
        self.one_way.log_if_due(&label);
        self.in_flight.log_if_due(&label);
        if self.skipped > 0 {
            tracing::info!(
                pictures = self.skipped,
                "decoder showed newest picture, dropped stale ones"
            );
            self.skipped = 0;
        }
        // Turns the absolute stall into frames, which is what tells a
        // two-frame pipeline apart from a fixed ~30 ms codec cost.
        if self.last_summary.elapsed() >= Duration::from_secs(2) {
            if let (Some(interval), Some(lag)) =
                (self.au_interval.median(), self.queue_to_output.median())
            {
                if interval > 0 {
                    tracing::info!(
                        decoder = %label,
                        interval_ms = interval as f64 / 1000.0,
                        lag_ms = lag as f64 / 1000.0,
                        lag_frames = lag as f64 / interval as f64,
                        "decode stall in frames"
                    );
                    self.last_summary = Instant::now();
                }
            }
        }
    }
}

/// Pops the queue timestamp for `pts`. MediaCodec emits in presentation order,
/// so a bounded scan both finds it and discards stale entries for dropped input.
fn take_queued(queue: &Mutex<VecDeque<(i64, Instant)>>, pts: i64) -> Option<Instant> {
    let mut q = queue.lock().unwrap();
    for _ in 0..q.len() {
        let (p, at) = q.pop_front()?;
        if p == pts {
            return Some(at);
        }
        if p > pts {
            q.push_front((p, at));
            break;
        }
    }
    None
}

/// Owned reference to an `ANativeWindow`.
pub struct NativeWindow(*mut Window);
unsafe impl Send for NativeWindow {}
unsafe impl Sync for NativeWindow {}

impl Clone for NativeWindow {
    fn clone(&self) -> Self {
        unsafe { ANativeWindow_acquire(self.0) };
        Self(self.0)
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        unsafe { ANativeWindow_release(self.0) };
    }
}

/// The app's video Surface and a number that changes each time it is replaced.
/// Android destroys the Surface whenever the app leaves the screen and creates
/// another one on return, so a session must follow it instead of keeping the
/// one it started with. Generation 0 means the app never provided one.
static SURFACE: Mutex<(u64, Option<NativeWindow>)> = Mutex::new((0, None));

/// The current Surface with its generation; `None` while the app is hidden.
pub fn current_surface() -> (u64, Option<NativeWindow>) {
    SURFACE.lock().unwrap().clone()
}

pub fn surface_generation() -> u64 {
    SURFACE.lock().unwrap().0
}

/// JNI entry point: `net.planetdesk.planetdesk.VideoBridge.nativeSetSurface`.
/// Passing `null` detaches the surface (sessions wait for the next one).
#[no_mangle]
pub extern "C" fn Java_net_planetdesk_planetdesk_VideoBridge_nativeSetSurface(
    env: *mut c_void,
    _class: *mut c_void,
    surface: *mut c_void,
) {
    let window = if surface.is_null() {
        None
    } else {
        let w = unsafe { ANativeWindow_fromSurface(env, surface) };
        (!w.is_null()).then(|| NativeWindow(w))
    };
    let mut surface = SURFACE.lock().unwrap();
    if window.is_none() && surface.1.is_none() {
        return;
    }
    surface.0 += 1;
    surface.1 = window;
}

fn cstr(s: &str) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap()
}

struct CodecPtr(*mut Codec);
unsafe impl Send for CodecPtr {}
unsafe impl Sync for CodecPtr {}

/// One configure attempt on the low-latency ladder.
#[derive(Clone, Copy)]
struct Config {
    low_latency: bool,
    vendor: bool,
}

pub struct HwDecoder {
    codec: Arc<CodecPtr>,
    _window: NativeWindow,
    stop: Arc<AtomicBool>,
    output: Option<std::thread::JoinHandle<()>>,
    pub name: String,
    pub low_latency: bool,
    /// Decoded size packed as `w << 32 | h`, updated by the output thread.
    pub size: Arc<AtomicU64>,
    latency: Arc<Mutex<DecodeLatency>>,
    /// Presentation time of each queued access unit, for stage timing.
    queued: Arc<Mutex<VecDeque<(i64, Instant)>>>,
    pts_us: u64,
    /// Reused buffer for the AUD-terminated copy of an access unit.
    scratch: Vec<u8>,
    /// Append an AUD to each access unit (`debug.planetdesk.aud`).
    aud: bool,
    /// Arrival time of the previous access unit, for the frame-interval median.
    last_recv: Option<Instant>,
}

impl HwDecoder {
    /// Creates an H.264 or HEVC decoder rendering into `window`. `rendered` counts
    /// pictures released to the display.
    pub fn new(
        window: NativeWindow,
        width: u32,
        height: u32,
        codec: &str,
        rendered: Arc<AtomicU64>,
        shared: crate::SharedHandle,
    ) -> Result<Self> {
        crate::android_log::init();
        let mut sw = Switches::read();
        let ladder = [
            Config {
                low_latency: true,
                vendor: true,
            },
            Config {
                low_latency: true,
                vendor: false,
            },
            Config {
                low_latency: false,
                vendor: false,
            },
        ];
        let mut last = String::new();
        // A forced component that refuses to configure must not cost the
        // session its decoder, so the ladder is re-walked without it.
        loop {
            for &cfg in &ladder {
                match Self::try_new(&window, width, height, codec, &cfg, &sw) {
                    Ok(codec) => {
                        let name = codec_name(codec);
                        let mut keys = String::from("mime,width,height");
                        if cfg.low_latency {
                            keys.push_str(",low-latency,priority,operating-rate");
                        }
                        if sw.vdec {
                            keys.push_str(",vdec-lowlatency");
                        }
                        if cfg.vendor {
                            keys.push_str(",vendor-set");
                        }
                        tracing::info!(
                            %name,
                            low_latency = cfg.low_latency,
                            vendor = cfg.vendor,
                            aud = sw.aud,
                            vdec = sw.vdec,
                            keys = %keys,
                            "mediacodec configured"
                        );
                        // One-shot fact, written straight to logcat so it survives
                        // a long session's log rotation.
                        crate::android_log::note(&format!(
                            "mediacodec configured codec={name} low_latency={} vendor={} aud={} vdec={} keys={keys}",
                            cfg.low_latency, cfg.vendor, sw.aud, sw.vdec
                        ));
                        let codec = Arc::new(CodecPtr(codec));
                        let stop = Arc::new(AtomicBool::new(false));
                        let size = Arc::new(AtomicU64::new(((width as u64) << 32) | height as u64));
                        let label = format!(
                            "{name} aud={} vdec={} low_latency={}",
                            sw.aud, sw.vdec, cfg.low_latency
                        );
                        let latency = Arc::new(Mutex::new(DecodeLatency::new(label)));
                        let queued = Arc::new(Mutex::new(VecDeque::with_capacity(32)));
                        let output = std::thread::Builder::new()
                            .name("pd-vdec-out".into())
                            .spawn({
                                let codec = codec.clone();
                                let stop = stop.clone();
                                let size = size.clone();
                                let latency = latency.clone();
                                let queued = queued.clone();
                                let shared = shared.clone();
                                move || output_loop(codec, stop, size, rendered, latency, queued, shared)
                            })?;
                        return Ok(Self {
                            codec,
                            _window: window,
                            stop,
                            output: Some(output),
                            name,
                            low_latency: cfg.low_latency,
                            size,
                            latency,
                            queued,
                            pts_us: 0,
                            scratch: Vec::new(),
                            aud: sw.aud,
                            last_recv: None,
                        });
                    }
                    Err(e) => last = e.to_string(),
                }
            }
            match sw.decoder.take() {
                Some(name) => {
                    let msg = format!(
                        "forced decoder {name} unusable ({last}), retrying with the default pick"
                    );
                    tracing::warn!("{msg}");
                    crate::android_log::note(&msg);
                    last.clear();
                }
                None => break,
            }
        }
        bail!("no usable MediaCodec config: {last}")
    }

    fn try_new(
        window: &NativeWindow,
        width: u32,
        height: u32,
        codec: &str,
        cfg: &Config,
        sw: &Switches,
    ) -> Result<*mut Codec> {
        unsafe {
            // Qualcomm's low-latency component is H.264 only; HEVC uses the
            // platform decoder with the same configure keys.
            let hevc = codec.eq_ignore_ascii_case("hevc");
            let mime = if hevc { "video/hevc" } else { "video/avc" };
            // Qualcomm exposes a dedicated low-latency component; prefer it as
            // the vendor tier, then fall back to the default.
            let mut codec = std::ptr::null_mut();
            // `debug.planetdesk.decoder` wins over the compiled-in override.
            let forced = sw.decoder.as_deref().or(FORCE_DECODER_NAME);
            if let Some(forced) = forced {
                let matches = if forced.contains(".hevc") {
                    hevc
                } else if forced.contains(".avc") {
                    !hevc
                } else {
                    true
                };
                if matches {
                    codec = AMediaCodec_createCodecByName(cstr(forced).as_ptr());
                    if !codec.is_null() {
                        tracing::info!(forced, "mediacodec forced component");
                    } else {
                        tracing::warn!(forced, "mediacodec forced component not available");
                    }
                } else {
                    tracing::warn!(
                        forced,
                        mime,
                        "mediacodec forced component skipped, wrong mime"
                    );
                }
            }
            if codec.is_null() && cfg.vendor && !hevc {
                codec =
                    AMediaCodec_createCodecByName(cstr("c2.qti.avc.decoder.low_latency").as_ptr());
            }
            if codec.is_null() {
                codec = AMediaCodec_createDecoderByType(cstr(mime).as_ptr());
            }
            if codec.is_null() {
                bail!("createDecoderByType({mime}) failed");
            }
            let fmt = AMediaFormat_new();
            let set_i = |k: &str, v: i32| AMediaFormat_setInt32(fmt, cstr(k).as_ptr(), v);
            AMediaFormat_setString(fmt, cstr("mime").as_ptr(), cstr(mime).as_ptr());
            set_i("width", width.max(16) as i32);
            set_i("height", height.max(16) as i32);
            if cfg.low_latency {
                set_i("low-latency", 1);
                if sw.vdec {
                    set_i("vdec-lowlatency", 1);
                }
                // 0 = realtime priority; operating-rate at max asks for the
                // highest clocks, both straight from libstreamer.so.
                set_i("priority", 0);
                set_i("operating-rate", i16::MAX as i32);
            }
            if cfg.vendor {
                for key in [
                    "vendor.qti-ext-dec-low-latency.enable",
                    "vendor.qti-ext-dec-picture-order.enable",
                    "vendor.rtc-ext-dec-low-latency.enable",
                    "vendor.sec.dec.low-latency.enable",
                    "vendor.hisi-ext-dec-low-latency.enable",
                    "vendor.mtk.vdec.low-latency.mode",
                    "vendor.low-latency.enable",
                ] {
                    set_i(key, 1);
                }
            }
            let status = AMediaCodec_configure(codec, fmt, window.0, std::ptr::null_mut(), 0);
            AMediaFormat_delete(fmt);
            if status != 0 {
                AMediaCodec_delete(codec);
                bail!("configure failed {status}");
            }
            let status = AMediaCodec_start(codec);
            if status != 0 {
                AMediaCodec_delete(codec);
                bail!("start failed {status}");
            }
            Ok(codec)
        }
    }

    /// Queues one Annex-B access unit. Output is rendered by the output thread.
    /// Returns false when the frame was dropped (no free input slot): the
    /// caller must then resync on an IDR, since later P-frames reference it.
    pub fn decode(
        &mut self,
        au: &[u8],
        recv_at: Instant,
        recv_us: u64,
        host_send_us: Option<u64>,
    ) -> Result<bool> {
        let codec = self.codec.0;
        // A slow codec gets 20 ms to free an input slot before the frame is
        // dropped; the caller's queue already drops stale frames.
        let idx = unsafe { AMediaCodec_dequeueInputBuffer(codec, 20_000) };
        if idx == INFO_TRY_AGAIN_LATER {
            return Ok(false);
        }
        if idx < 0 {
            bail!("dequeueInputBuffer {idx}");
        }
        // The scratch buffer is taken out of `self` so the copy source can be
        // borrowed while `self` stays mutable; it is returned on every path.
        let mut scratch = std::mem::take(&mut self.scratch);
        let with_aud = self.aud && !ends_with_aud(au);
        if with_aud {
            scratch.clear();
            scratch.extend_from_slice(au);
            scratch.extend_from_slice(&AUD_NAL);
        }
        let (mut src, mut len) = if with_aud {
            (scratch.as_ptr(), scratch.len())
        } else {
            (au.as_ptr(), au.len())
        };
        let mut cap = 0usize;
        let buf = unsafe { AMediaCodec_getInputBuffer(codec, idx as usize, &mut cap) };
        if cap < len {
            // A tight codec buffer must not cost the whole frame: queue the bare
            // access unit instead of the delimited copy.
            src = au.as_ptr();
            len = au.len();
        }
        if buf.is_null() || cap < len {
            self.scratch = scratch;
            unsafe { AMediaCodec_queueInputBuffer(codec, idx as usize, 0, 0, self.pts_us, 0) };
            return Err(anyhow!("input buffer too small: {cap} < {len}"));
        }
        unsafe { std::ptr::copy_nonoverlapping(src, buf, len) };
        self.scratch = scratch;
        self.pts_us += 1_000;
        let queued_at = Instant::now();
        let status =
            unsafe { AMediaCodec_queueInputBuffer(codec, idx as usize, 0, len, self.pts_us, 0) };
        if status != 0 {
            bail!("queueInputBuffer {status}");
        }
        let depth = {
            let mut q = self.queued.lock().unwrap();
            if q.len() >= 32 {
                q.pop_front();
            }
            q.push_back((self.pts_us as i64, queued_at));
            q.len()
        };
        self.latency
            .lock()
            .unwrap()
            .in_flight
            .record_us(depth as u64);
        let mut stats = self.latency.lock().unwrap();
        // Spacing between access units: 16.7 ms means the host really streams
        // 60 fps, so a ~31 ms stall is two frames and not a fixed codec cost.
        if let Some(prev) = self.last_recv.replace(recv_at) {
            let interval = recv_at.saturating_duration_since(prev).as_micros() as u64;
            stats.au_interval.record_us(interval);
        }
        stats
            .recv_to_queue
            .record_us(queued_at.saturating_duration_since(recv_at).as_micros() as u64);
        if let Some(sent) = host_send_us {
            stats.one_way.record_us(recv_us.saturating_sub(sent));
        }
        Ok(true)
    }
}

/// True when the access unit already ends with an access-unit delimiter, in
/// which case appending another one would be wasted bytes.
fn ends_with_aud(au: &[u8]) -> bool {
    let n = au.len();
    if n >= 6 && au[n - 6..] == AUD_NAL {
        return true;
    }
    // 3-byte start code then `nal_unit_type` 9.
    n >= 5 && au[n - 5..n - 2] == [0x00, 0x00, 0x01] && au[n - 2] == 0x09
}

fn codec_name(codec: *mut Codec) -> String {
    unsafe {
        let mut out: *mut c_char = std::ptr::null_mut();
        if AMediaCodec_getName(codec, &mut out) != 0 || out.is_null() {
            return "mediacodec".into();
        }
        let name = CStr::from_ptr(out).to_string_lossy().into_owned();
        AMediaCodec_releaseName(codec, out);
        name
    }
}

/// Releases every decoded picture to the Surface as soon as it is ready:
/// no reordering, no pacing, newest picture wins.
fn output_loop(
    codec: Arc<CodecPtr>,
    stop: Arc<AtomicBool>,
    size: Arc<AtomicU64>,
    rendered: Arc<AtomicU64>,
    latency: Arc<Mutex<DecodeLatency>>,
    queued: Arc<Mutex<VecDeque<(i64, Instant)>>>,
    shared: crate::SharedHandle,
) {
    raise_display_priority();
    let mut info = AMediaCodecBufferInfo {
        offset: 0,
        size: 0,
        presentation_time_us: 0,
        flags: 0,
    };
    while !stop.load(Ordering::Relaxed) {
        // Block until the codec has a picture, then keep the newest of the
        // batch. Sleeping in the codec's own wait queue costs no CPU and wakes
        // the moment a frame is ready; a 200 us poll loop kept this thread at
        // 100% and stole cycles from the decoder on the tablet's little cores.
        let first = unsafe { AMediaCodec_dequeueOutputBuffer(codec.0, &mut info, 2_000) };
        let (picture, stale) = collect_newest(codec.0, first, &mut info, &size);
        if stale > 0 {
            latency.lock().unwrap().note_skip(stale);
        }
        let Some((idx, pts, available_at)) = picture else {
            continue;
        };
        if let Some(queued_at) = take_queued(&queued, pts) {
            latency.lock().unwrap().queue_to_output.record_us(
                available_at
                    .saturating_duration_since(queued_at)
                    .as_micros() as u64,
            );
        }
        unsafe { AMediaCodec_releaseOutputBuffer(codec.0, idx, true) };
        {
            let mut stats = latency.lock().unwrap();
            stats
                .output_to_render
                .record_us(available_at.elapsed().as_micros() as u64);
            stats.log_if_due();
        }
        rendered.fetch_add(1, Ordering::Relaxed);
        // A picture reached the Surface, so an earlier decode failure is no
        // longer what the user should see. Clearing it here (rather than on
        // the next arriving frame) also covers a still desktop where the host
        // stops sending after the first IDR.
        crate::connect::clear_decode_error(&mut crate::lock_shared(&shared));
    }
}

/// Returns the newest ready picture as `(buffer index, pts, ready at)`,
/// releasing any older decoded picture back to the codec without showing it.
/// A backlog therefore costs sharpness, never age: the Surface always gets the
/// freshest pixels the decoder has finished.
fn collect_newest(
    codec: *mut Codec,
    first: isize,
    info: &mut AMediaCodecBufferInfo,
    size: &AtomicU64,
) -> (Option<(usize, i64, Instant)>, u32) {
    let mut newest: Option<(usize, i64, Instant)> = None;
    let mut stale = 0u32;
    let mut next = first;
    // Bounded so a codec that never runs dry cannot pin this thread: eight
    // pictures is more than any 60 fps burst holds.
    for _ in 0..8 {
        if next >= 0 {
            if let Some((old, _, _)) = newest.take() {
                unsafe { AMediaCodec_releaseOutputBuffer(codec, old, false) };
                stale = stale.saturating_add(1);
            }
            newest = Some((next as usize, info.presentation_time_us, Instant::now()));
        } else if next == INFO_OUTPUT_FORMAT_CHANGED {
            unsafe { apply_output_format(codec, size) };
        } else {
            break;
        }
        next = unsafe { AMediaCodec_dequeueOutputBuffer(codec, info, 0) };
    }
    (newest, stale)
}

/// Applies a decoder output-format change to the reported picture size.
unsafe fn apply_output_format(codec: *mut Codec, size: &AtomicU64) {
    let fmt = AMediaCodec_getOutputFormat(codec);
    if fmt.is_null() {
        return;
    }
    let (mut w, mut h) = (0i32, 0i32);
    AMediaFormat_getInt32(fmt, cstr("width").as_ptr(), &mut w);
    AMediaFormat_getInt32(fmt, cstr("height").as_ptr(), &mut h);
    // Prefer the crop rectangle: 1080p streams decode as 1088 rows.
    let (mut r, mut b) = (0i32, 0i32);
    if AMediaFormat_getInt32(fmt, cstr("crop-right").as_ptr(), &mut r)
        && AMediaFormat_getInt32(fmt, cstr("crop-bottom").as_ptr(), &mut b)
    {
        w = r + 1;
        h = b + 1;
    }
    if w > 0 && h > 0 {
        size.store(((w as u64) << 32) | h as u64, Ordering::Relaxed);
    }
    AMediaFormat_delete(fmt);
}

/// `android.os.Process.setThreadPriority(THREAD_PRIORITY_DISPLAY)` without JNI:
/// the kernel niceness is per thread, and apps may raise their own threads.
/// Failure is fine, the thread simply keeps its inherited priority.
fn raise_display_priority() {
    const PRIO_PROCESS: i32 = 0;
    const THREAD_PRIORITY_DISPLAY: i32 = -4;
    extern "C" {
        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
    }
    let rc = unsafe { setpriority(PRIO_PROCESS, 0, THREAD_PRIORITY_DISPLAY) };
    if rc == 0 {
        tracing::debug!("decoder output thread at display priority");
    }
}

impl Drop for HwDecoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.output.take() {
            let _ = j.join();
        }
        unsafe {
            AMediaCodec_stop(self.codec.0);
            AMediaCodec_delete(self.codec.0);
        }
    }
}
