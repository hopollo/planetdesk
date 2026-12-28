//! Session connection: handshake, capture request, frame pump and stats.

use crate::decode::VideoDecoder;
use crate::remote::Credentials;
use crate::SharedHandle;
use anyhow::{anyhow, bail, Context, Result};
use bytes::BytesMut;
#[cfg(target_os = "android")]
use planetdesk_core::decode_video_with_ts;
use planetdesk_core::{decode_frame, decode_video, encode_envelope, frame::KIND_CONTROL};
use planetdesk_protocol::{features, v1, Envelope};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use webrtc::data_channel::DataChannel;
use webrtc::peer_connection::PeerConnection;

#[path = "audio.rs"]
mod audio;

#[derive(Default, Clone, Debug)]
pub struct SessionStats {
    /// Smoothed round-trip time in microseconds (loopback RTT is under 1 ms).
    pub rtt_us: u32,
    /// When the latest pong arrived, `None` until the first one.
    pub last_pong: Option<Instant>,
    pub fps: f32,
    pub kbps: u32,
    pub frames: u64,
    pub dropped: u64,
    pub width: u32,
    pub height: u32,
    pub codec: String,
    /// Monitors the host can stream, newest `CaptureState` wins.
    pub displays: Vec<DisplayRow>,
    /// Monitor currently being streamed.
    pub display_index: u32,
    /// Host created a virtual monitor for this session and is streaming it.
    pub virtual_display_active: bool,
    /// The host has the Virtual Display Driver installed and reachable.
    pub virtual_display_supported: bool,
    /// Why the last virtual display request failed, empty on success.
    pub virtual_display_error: String,
    /// Capture settings last requested by the controller.
    pub req_fps: u32,
    pub req_kbps: u32,
    /// Codec the controller asked the host to produce (`h264` or `hevc`).
    pub req_codec: String,
    /// Text mirrored from the host clipboard, with the host revision counter.
    pub clipboard: Option<String>,
    pub clipboard_rev: u64,
    /// Newest image from the host clipboard, already PNG-encoded.
    pub clipboard_image: Option<Vec<u8>>,
    pub clipboard_image_rev: u64,
    /// Files announced by the host clipboard (downloaded on demand).
    pub clipboard_files: Vec<crate::FileEntry>,
    pub clipboard_files_rev: u64,
    /// Host pointer position, straight from the latest pong.
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub has_cursor: bool,
    /// Keyboard lock toggles reported by the host's latest pong.
    pub caps_lock: bool,
    pub num_lock: bool,
    pub scroll_lock: bool,
    /// `lan` for the direct QUIC stream, `remote` for the WebRTC data channel.
    pub transport: String,
    /// Host power timer reported by `ShutdownScheduleState`.
    pub schedule_active: bool,
    pub schedule_deadline_unix_s: u64,
    pub schedule_action: u32,
    /// Host plays the phone microphone (`features::MIC`).
    pub mic_supported: bool,
    /// Host confirmed the microphone reaches VB-CABLE.
    pub mic_ready: bool,
    /// Why the host could not play the microphone, empty otherwise.
    pub mic_error: String,
    /// Host advertises `window_capture`.
    pub window_supported: bool,
    /// Window the controller asked for, 0 for the whole screen. Sent again
    /// after a reconnect.
    pub req_window_id: u32,
    /// Window the host is streaming now, 0 for the whole screen.
    pub window_id: u32,
    /// `closed`, `minimized`, `secure`, `failed` or empty.
    pub window_status: String,
    /// Bumped on each new non-empty status, so the app shows it once.
    pub window_status_rev: u64,
    /// Newest window list from the host, front to back.
    pub windows: Vec<WindowRow>,
    pub window_lists: u64,
}

#[derive(Default, Clone, Debug)]
pub struct WindowRow {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
    pub minimized: bool,
}

#[derive(Default, Clone, Debug)]
pub struct DisplayRow {
    pub index: u32,
    pub name: String,
    pub device_name: String,
    pub virtual_display: bool,
    pub width: u32,
    pub height: u32,
    /// Panel refresh rate, the most frames per second it can show.
    pub refresh_hz: u32,
    pub primary: bool,
}

impl SessionStats {
    /// Every `CaptureSelect` is built here so none can forget the window.
    pub(crate) fn capture_select(&self, display_index: u32) -> v1::CaptureSelect {
        v1::CaptureSelect {
            display_index,
            width: 0,
            height: 0,
            fps: self.req_fps,
            bitrate_kbps: self.req_kbps,
            codec: if self.req_codec.is_empty() {
                "h264".into()
            } else {
                self.req_codec.clone()
            },
            chroma: 0,
            hdr: false,
            window_id: self.req_window_id,
            local_cursor: crate::local_cursor(),
        }
    }

    /// Remembers the controller's choice; 0 is the whole screen. False when
    /// the host cannot capture windows.
    pub(crate) fn choose_window(&mut self, id: u32) -> bool {
        if id != 0 && !self.window_supported {
            return false;
        }
        self.req_window_id = id;
        self.window_status.clear();
        true
    }

    pub(crate) fn host_window_support(&mut self, supported: bool) {
        self.window_supported = supported;
        if !supported {
            self.req_window_id = 0;
            self.window_id = 0;
            self.window_status.clear();
            self.windows.clear();
        }
    }

    pub(crate) fn host_window_state(&mut self, window_id: u32, status: String) {
        self.window_id = window_id;
        let ended = |s: &str| s == "closed" || s == "failed";
        // The host is back on the whole screen: do not ask for that window
        // again. "minimized" and "secure" are temporary and keep it.
        if ended(&status) {
            self.req_window_id = 0;
        }
        // A later plain state must not erase the reason before the app reads it.
        if status.is_empty() && self.req_window_id == 0 && ended(&self.window_status) {
            return;
        }
        if status != self.window_status {
            if !status.is_empty() {
                self.window_status_rev += 1;
            }
            self.window_status = status;
        }
    }

    /// Round trip in ms. Pings leave every second, so once pongs stop coming the
    /// wait itself is the round trip: a frozen link must not keep a good value.
    pub fn rtt_ms(&self) -> f32 {
        let measured = self.rtt_us as f32 / 1000.0;
        match self.last_pong.map(|at| at.elapsed()) {
            Some(age) if age > Duration::from_secs(2) => {
                measured.max((age.as_secs_f32() - 1.0) * 1000.0)
            }
            _ => measured,
        }
    }
}

#[cfg(test)]
mod rtt_tests {
    use super::*;

    #[test]
    fn a_silent_link_does_not_keep_a_good_round_trip() {
        let mut stats = SessionStats { rtt_us: 20_000, ..Default::default() };
        assert_eq!(stats.rtt_ms(), 20.0);
        stats.last_pong = Some(Instant::now());
        assert_eq!(stats.rtt_ms(), 20.0);
        stats.last_pong = Instant::now().checked_sub(Duration::from_secs(5));
        assert!(stats.last_pong.is_some());
        assert!(stats.rtt_ms() >= 4000.0);
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;

    fn on_window() -> SessionStats {
        let mut stats = SessionStats::default();
        stats.host_window_support(true);
        assert!(stats.choose_window(42));
        stats.host_window_state(42, String::new());
        stats
    }

    #[test]
    fn every_capture_select_carries_the_chosen_window() {
        let mut stats = on_window();
        let select = stats.capture_select(1);
        assert_eq!((select.window_id, select.display_index), (42, 1));
        assert_eq!(select.codec, "h264");
        assert!(stats.choose_window(0));
        assert_eq!(stats.capture_select(1).window_id, 0);
    }

    #[test]
    fn a_host_without_the_feature_never_gets_a_window() {
        let mut stats = SessionStats::default();
        assert!(!stats.choose_window(7));
        assert!(stats.choose_window(0));
        // Reconnecting to an older host drops the earlier choice.
        let mut stats = on_window();
        stats.host_window_support(false);
        assert_eq!(stats.capture_select(0).window_id, 0);
    }

    #[test]
    fn closed_and_failed_clear_the_choice_and_stay_readable() {
        for end in ["closed", "failed"] {
            let mut stats = on_window();
            stats.host_window_state(0, end.into());
            stats.host_window_state(0, String::new());
            assert_eq!(stats.req_window_id, 0);
            assert_eq!(stats.window_status, end);
            assert_eq!(stats.window_status_rev, 1);
        }
    }

    #[test]
    fn minimized_and_secure_keep_the_choice() {
        for (id, pause) in [(42, "minimized"), (0, "secure")] {
            let mut stats = on_window();
            stats.host_window_state(id, pause.into());
            stats.host_window_state(id, pause.into());
            assert_eq!(stats.req_window_id, 42);
            assert_eq!(stats.window_status_rev, 1);
            stats.host_window_state(42, String::new());
            assert_eq!(stats.window_status, "");
        }
    }

    #[test]
    fn the_describe_reply_after_a_reconnect_keeps_the_choice() {
        let mut stats = on_window();
        stats.host_window_state(0, String::new());
        assert_eq!(stats.capture_select(0).window_id, 42);
    }
}

/// Only the Android software path downscales: the phone's panel is smaller
/// than the host picture and its CPU cannot decode 1080p in real time. A PC
/// controller renders at full resolution and uses the hardware decoder.
#[cfg(target_os = "android")]
const DOWNSCALE: u32 = 2;
#[cfg(not(target_os = "android"))]
const DOWNSCALE: u32 = 1;

/// Builds a decoder for the capture geometry the host last announced.
fn new_decoder(shared: &SharedHandle) -> anyhow::Result<VideoDecoder> {
    let (codec, width, height) = {
        let s = crate::lock_shared(shared);
        let codec = if !s.stats.codec.is_empty() {
            s.stats.codec.clone()
        } else if !s.stats.req_codec.is_empty() {
            s.stats.req_codec.clone()
        } else {
            "h264".to_string()
        };
        let width = if s.stats.width >= 16 {
            s.stats.width
        } else {
            1920
        };
        let height = if s.stats.height >= 16 {
            s.stats.height
        } else {
            1080
        };
        (codec, width, height)
    };
    VideoDecoder::new(DOWNSCALE, &codec, width, height)
}

/// How long a LAN handshake may take before the session tries the cloud path.
/// A reachable host answers in well under a second; this only bounds the wait
/// when the phone is away from home and the address is stale.
const DIRECT_TIMEOUT: Duration = Duration::from_secs(4);

/// The send half of a session stream, either direct QUIC or WebRTC.
enum FrameSend {
    Quic(quinn::SendStream),
    WebRtc(Arc<dyn DataChannel>),
}

impl FrameSend {
    async fn write_all(&mut self, data: &[u8]) -> Result<()> {
        match self {
            Self::Quic(stream) => stream
                .write_all(data)
                .await
                .map_err(|e| anyhow::anyhow!("quic write: {e}")),
            Self::WebRtc(channel) => {
                // A WebRTC data channel message is capped at 16 KiB. Frames can
                // be larger, so split them; the host feeds each message into
                // the same incremental frame reader, so the byte stream is
                // unchanged.
                const MAX_MESSAGE: usize = 16 * 1024;
                for chunk in data.chunks(MAX_MESSAGE) {
                    channel
                        .send(bytes::BytesMut::from(chunk))
                        .await
                        .map_err(|e| anyhow::anyhow!("webrtc write: {e}"))?;
                }
                Ok(())
            }
        }
    }

    async fn finish(&mut self) {
        match self {
            Self::Quic(stream) => {
                let _ = stream.finish();
            }
            Self::WebRtc(channel) => {
                let _ = channel.close().await;
            }
        }
    }
}

/// The receive half of a session stream.
enum FrameRecv {
    Quic(quinn::RecvStream),
    WebRtc(crate::remote::ChannelReceiver),
}

impl FrameRecv {
    async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        match self {
            Self::Quic(stream) => stream
                .read(buf)
                .await
                .map_err(|e| anyhow::anyhow!("quic read: {e}")),
            Self::WebRtc(receiver) => receiver.read(buf).await,
        }
    }
}

/// Keeps the QUIC endpoint (which owns the connection) and the WebRTC peer
/// connection alive for as long as the session runs.
struct Keepalive {
    // Only held to keep the connection's driver alive; never read.
    _endpoint: Option<quinn::Endpoint>,
    peer: Option<Arc<dyn PeerConnection>>,
    /// Unordered gamepad channel, only on the WebRTC paths.
    input: Option<Arc<dyn DataChannel>>,
}

pub async fn run(
    addr: String,
    remote: Option<Credentials>,
    shared: SharedHandle,
    stop: Arc<AtomicBool>,
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    out_rx: SharedOutbox,
    recording: crate::recording::RecorderHandle,
) -> Result<()> {
    let started = Instant::now();
    let network = crate::network_generation();
    let (send, recv, transport, keepalive) = open_transport(&addr, remote, &stop).await?;
    tracing::info!(transport, ms = started.elapsed().as_millis() as u64, "session transport open");
    crate::lock_shared(&shared).stats.transport = transport.to_string();
    let result = run_stream(
        send,
        recv,
        keepalive.input.clone(),
        shared,
        stop,
        out,
        out_rx,
        recording,
        network,
    )
    .await;
    if let Some(peer) = keepalive.peer {
        // Bounded: a dead network must not delay the reconnect.
        let _ = tokio::time::timeout(Duration::from_millis(500), peer.close()).await;
    }
    result
}

async fn open_transport(
    addr: &str,
    remote: Option<Credentials>,
    stop: &AtomicBool,
) -> Result<(FrameSend, FrameRecv, &'static str, Keepalive)> {
    // An assistance session may have no LAN address at all: the helper only
    // knows the public device ID. Skip the direct attempt when the app had no
    // address to give, instead of waiting out the timeout on a parse error.
    // The same holds when the account never published a certificate pin: the
    // peer could not be authenticated, so the relay path is the only safe one.
    let pin = crate::lan_pin();
    let direct_ok = !addr.trim().is_empty() && pin.is_some();
    if !direct_ok {
        let why = if addr.trim().is_empty() {
            "no direct address (internet assistance)"
        } else {
            "no certificate pin for the direct address"
        };
        return open_cloud(remote, stop, why.to_string()).await;
    }

    // Happy eyeballs: the LAN path gets a short head start, then the internet
    // path starts alongside it and the first one to open wins. Waiting out the
    // full LAN timeout first cost up to 4 s whenever the phone was away from
    // home or the PC's address had changed.
    let started = Instant::now();
    let pin = pin.unwrap_or_default();
    let direct = try_direct(addr, &pin, stop);
    tokio::pin!(direct);
    // On mobile data the PC's LAN address rarely answers (a hotspot is the
    // exception), so both paths start together.
    let head_start = if crate::on_cellular() {
        Duration::ZERO
    } else {
        DIRECT_HEAD_START
    };
    let direct_error = tokio::select! {
        result = &mut direct => match result {
            Ok((send, recv, endpoint)) => return Ok(lan(send, recv, endpoint)),
            Err(e) => Some(format!("{e:#}")),
        },
        _ = tokio::time::sleep(head_start) => None,
    };
    if let Some(error) = direct_error {
        return open_cloud(remote, stop, error).await;
    }
    tracing::info!(ms = started.elapsed().as_millis() as u64, "LAN slow, starting the internet path in parallel");
    let cloud = open_cloud(remote, stop, "still trying the LAN".to_string());
    tokio::pin!(cloud);
    tokio::select! {
        result = &mut direct => match result {
            Ok((send, recv, endpoint)) => Ok(lan(send, recv, endpoint)),
            Err(e) => cloud
                .await
                .with_context(|| format!("direct path: {e:#}")),
        },
        result = &mut cloud => match result {
            Ok(open) => Ok(open),
            Err(cloud_error) => match direct.await {
                Ok((send, recv, endpoint)) => Ok(lan(send, recv, endpoint)),
                Err(e) => Err(cloud_error.context(format!("direct path: {e:#}"))),
            },
        },
    }
}

/// Head start the LAN path gets before the internet path is tried too. A
/// slow tablet needs about 1.2 s for the LAN QUIC handshake; starting the
/// relay earlier left a half-open relay session on the PC for 10 s.
const DIRECT_HEAD_START: Duration = Duration::from_millis(1500);

fn lan(
    send: FrameSend,
    recv: FrameRecv,
    endpoint: quinn::Endpoint,
) -> (FrameSend, FrameRecv, &'static str, Keepalive) {
    (
        send,
        recv,
        "lan",
        Keepalive {
            _endpoint: Some(endpoint),
            peer: None,
            input: None,
        },
    )
}

/// The internet path: the assistance relay or the account relay.
async fn open_cloud(
    remote: Option<Credentials>,
    stop: &AtomicBool,
    direct_error: String,
) -> Result<(FrameSend, FrameRecv, &'static str, Keepalive)> {
    let direct_error = anyhow!(direct_error);
    // Attended assistance is its own door: the one-time code is the
    // credential, so the account path below is not used. The relay only pairs
    // the peers; the code never reaches it.
    if let Some((device_id, _code)) = crate::assist() {
        match crate::relay_address() {
            Some(relay_addr) => {
                tracing::info!(relay = %relay_addr, "trying the assistance relay");
                let session = crate::remote::connect_relay(&relay_addr, &device_id, stop)
                    .await
                    .with_context(|| {
                        format!("assistance relay failed (direct path: {direct_error:#})")
                    })?;
                let recv = crate::remote::ChannelReceiver::new(session.channel.clone());
                tracing::debug!(session = %session.session_id, "assistance session ready");
                return Ok((
                    FrameSend::WebRtc(session.channel),
                    FrameRecv::WebRtc(recv),
                    "relay",
                    Keepalive {
                        _endpoint: None,
                        peer: Some(session.peer),
                        input: Some(session.input),
                    },
                ));
            }
            None if remote.is_none() => {
                return Err(anyhow!(
                    "internet assistance needs a relay address; set PD_RELAY \
                     (direct path: {direct_error:#})"
                ))
            }
            None => {}
        }
    }

    let Some(creds) = remote else {
        return Err(direct_error);
    };
    tracing::info!(error = %direct_error, "direct connection failed, trying the cloud relay");
    let session = crate::remote::connect(&creds, stop)
        .await
        .with_context(|| format!("remote connection failed (direct path: {direct_error:#})"))?;
    let recv = crate::remote::ChannelReceiver::new(session.channel.clone());
    tracing::debug!(session = %session.session_id, "remote session ready");
    Ok((
        FrameSend::WebRtc(session.channel),
        FrameRecv::WebRtc(recv),
        "remote",
        Keepalive {
            _endpoint: None,
            peer: Some(session.peer),
            input: Some(session.input),
        },
    ))
}

async fn try_direct(
    addr: &str,
    pin: &str,
    stop: &AtomicBool,
) -> Result<(FrameSend, FrameRecv, quinn::Endpoint)> {
    let endpoint = planetdesk_core::quic::client_endpoint(pin)?;
    let addr: std::net::SocketAddr = addr.parse().context("invalid host address")?;
    let connecting = endpoint.connect(addr, planetdesk_core::quic::SERVER_NAME)?;
    let conn = tokio::select! {
        result = tokio::time::timeout(DIRECT_TIMEOUT, connecting) => {
            result.context("direct connection timed out")??
        }
        _ = cancelled(stop) => bail!("cancelled"),
    };
    let (send, recv) = conn.open_bi().await?;
    Ok((FrameSend::Quic(send), FrameRecv::Quic(recv), endpoint))
}

/// Resolves when the session is stopped. Only used while connecting, so a
/// 100 ms granularity never shows up in the session itself.
async fn cancelled(stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn run_stream(
    mut send: FrameSend,
    mut recv: FrameRecv,
    input: Option<Arc<dyn DataChannel>>,
    shared: SharedHandle,
    stop: Arc<AtomicBool>,
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    out_rx: SharedOutbox,
    recording: crate::recording::RecorderHandle,
    network: u64,
) -> Result<()> {
    // One task owns the send stream: control traffic, capture commands and user
    // input all arrive on this channel, so no caller has to wait on the link.
    // The receiver outlives this attempt so a reconnect reuses the same queue;
    // the guard aborts the writer when this attempt ends, freeing it.
    let _writer = AbortOnDrop(tokio::spawn(async move {
        let mut out_rx = out_rx.lock_owned().await;
        while let Some(bytes) = out_rx.recv().await {
            if send.write_all(&bytes).await.is_err() {
                break;
            }
        }
        send.finish().await;
    }));
    // 0 until the host's Capabilities arrive (nothing may precede Hello),
    // then 1 for the reliable stream or 2 for the unordered input channel.
    let host_input = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let _pads = AbortOnDrop(tokio::spawn(pad_sender(
        shared.clone(),
        input,
        host_input.clone(),
        out.clone(),
    )));
    {
        let mut s = crate::lock_shared(&shared);
        s.connected = true;
        s.error = None;
    }

    let mut buf = BytesMut::with_capacity(256 * 1024);
    let mut chunk = vec![0u8; 256 * 1024];
    let mut audio_decoder = audio::AudioDecoder::new();

    // Introduce ourselves first, always: the host checks the account token
    // before it streams anything, and shows the name to the person at the PC.
    // An assistance pair travels in the same Hello. It is only ever set by the
    // assistance entry point, so an ordinary connect sends two empty fields
    // and is checked exactly as before.
    {
        let (assist_id, assist_code) = crate::assist().unwrap_or_default();
        let session_id = crate::lock_shared(&shared).session_id.clone();
        let hello = Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::Hello(v1::Hello {
                client_name: crate::client_name().unwrap_or_default(),
                client_version: env!("CARGO_PKG_VERSION").to_string(),
                role: 0,
                session_id,
                auth_token: crate::auth_token().unwrap_or_default(),
                access_password: crate::access_password().unwrap_or_default(),
                assist_device_id: assist_id,
                assist_code,
            })),
        };
        let _ = out.send(encode_envelope(&hello)?.to_vec());
    }

    let hello = Envelope {
        seq: 1,
        body: Some(v1::envelope::Body::Capabilities(v1::Capabilities {
            feature_bits: {
                let mut bits = features::UPDATE;
                if audio_decoder.is_some() {
                    bits |= features::AUDIO_OPUS;
                }
                bits
            },
            features: {
                let mut list = vec!["update".to_string()];
                if audio_decoder.is_some() {
                    list.push("audio_opus".into());
                }
                list
            },
            max_fps: 240,
            max_width: 3840,
            max_height: 2160,
            codecs: Vec::new(),
            host_version: env!("CARGO_PKG_VERSION").to_string(),
            can_self_update: false,
            view_only: false,
        })),
    };
    let _ = out.send(encode_envelope(&hello)?.to_vec());

    let hello = Envelope {
        seq: 2,
        body: Some(v1::envelope::Body::CaptureDescribe(v1::CaptureDescribe {})),
    };
    let _ = out.send(encode_envelope(&hello)?.to_vec());

    // A decoder that joins mid-GOP cannot produce a picture until it sees an
    // IDR, so ask for one up front and again after any decode failure.
    let need_refresh = Arc::new(AtomicBool::new(true));
    // Bumped whenever the host starts a new capture (monitor switch, fps change,
    // virtual display on/off). A new capture is a new encoder: different
    // resolution, new parameter sets, and a decoder that was configured for the
    // old geometry cannot simply be fed the new stream. Frames carry the epoch
    // they arrived under so the decode thread can drop the old capture's tail.
    let stream_epoch = Arc::new(AtomicU64::new(0));

    // Software 1080p H.264 decoding costs tens of milliseconds per frame. Run it
    // on its own thread so control traffic (ping/pong, stats) is never queued
    // behind a decode, otherwise RTT measurements lie and input feels laggy.
    let (frame_tx, frame_rx) =
        std::sync::mpsc::sync_channel::<(bytes::BytesMut, u64, Instant, u64, u64)>(16);
    let decoded = Arc::new(std::sync::atomic::AtomicU64::new(0));
    // Set when the receive loop drops a frame because the decode queue is full.
    let gap = Arc::new(AtomicBool::new(false));
    std::thread::Builder::new()
        .name("pd-decode".into())
        .spawn({
            let shared = shared.clone();
            let decoded = decoded.clone();
            let need_refresh = need_refresh.clone();
            #[cfg(target_os = "android")]
            let gap = gap.clone();
            let stream_epoch = stream_epoch.clone();
            let started = Instant::now();
            let mut first = true;
            move || {
                // Android: hardware decode straight into the Flutter texture
                // Surface. Falls back to software if the codec
                // cannot be created.
                #[cfg(target_os = "android")]
                // A link that reconnects while the app is hidden has no Surface
                // yet, but it will get one: only an app that never provided one
                // goes straight to software.
                if crate::mediacodec::surface_generation() != 0
                    && hw_decode_loop(&frame_rx, &shared, &decoded, &need_refresh, &gap)
                {
                    return;
                }
                crate::lock_shared(&shared).decoder = "openh264".into();
                let mut decoder = match new_decoder(&shared) {
                    Ok(d) => d,
                    Err(e) => {
                        crate::lock_shared(&shared).error = Some(format!("decoder: {e}"));
                        return;
                    }
                };
                let mut fails = 0u32;
                let mut dec_epoch = 0u64;
                while let Ok((body, seq, _recv_at, _recv_us, epoch)) = frame_rx.recv() {
                    // A frame from a capture the host has already replaced can
                    // only confuse the decoder.
                    if epoch != stream_epoch.load(Ordering::Relaxed) {
                        continue;
                    }
                    // OpenH264 keeps the geometry of the stream it started on,
                    // so a new capture needs a new decoder. A hardware decoder
                    // must also be rebuilt: it was configured for the old
                    // picture size.
                    if dec_epoch != epoch {
                        dec_epoch = epoch;
                        if let Ok(fresh) = new_decoder(&shared) {
                            decoder = fresh;
                        }
                    }
                    let Ok((_key, data)) = decode_video(&body) else {
                        continue;
                    };
                    match decoder.decode(data, seq) {
                        Ok(Some(frame)) => {
                            fails = 0;
                            if first {
                                first = false;
                                tracing::info!(ms = started.elapsed().as_millis() as u64, "first picture decoded after the transport opened");
                            }
                            decoded.fetch_add(1, Ordering::Relaxed);
                            let mut s = crate::lock_shared(&shared);
                            s.decoder = decoder.name().to_string();
                            s.hw_decode = decoder.is_hw();
                            s.video_w = frame.width;
                            s.video_h = frame.height;
                            s.frame = Some(std::sync::Arc::new(frame));
                            s.error = None;
                        }
                        Ok(None) => fails = 0,
                        Err(e) => {
                            fails += 1;
                            // Joining mid-GOP always fails once; only report a
                            // codec that cannot recover.
                            if fails >= 3 {
                                crate::lock_shared(&shared).error = Some(format!("decode: {e}"));
                            }
                            // Restart the codec and pull a fresh IDR.
                            if let Ok(fresh) = new_decoder(&shared) {
                                decoder = fresh;
                            }
                            need_refresh.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
        })?;

    let mut seq = 3u64;
    let mut total_frames = 0u64;
    let mut bytes = 0u64;
    let mut dropped = 0u64;
    let mut window_start = Instant::now();
    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut capture_requested = false;
    // Stream shape of the capture the decode thread is working on.
    let mut last_shape: Option<(u32, u32, u32, u32, String)> = None;

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // The old network may trickle on for a while before Android cuts it,
        // but this link is bound to it: move now, with one short interruption.
        if crate::network_generation() != network {
            bail!("network changed");
        }
        if last_ping.elapsed() > Duration::from_millis(1000) {
            last_ping = Instant::now();
            let ping = Envelope {
                seq,
                body: Some(v1::envelope::Body::Ping(v1::Ping { sent_us: now_us() })),
            };
            seq += 1;
            if out.send(encode_envelope(&ping)?.to_vec()).is_err() {
                break;
            }
        }

        if need_refresh.swap(false, Ordering::Relaxed) {
            let refresh = Envelope {
                seq,
                body: Some(v1::envelope::Body::CaptureUpdate(v1::CaptureUpdate {
                    request_keyframe: true,
                    ..Default::default()
                })),
            };
            seq += 1;
            let _ = out.send(encode_envelope(&refresh)?.to_vec());
        }

        let n = match tokio::time::timeout(Duration::from_millis(250), recv.read(&mut chunk)).await
        {
            Ok(Ok(Some(n))) => {
                last_rx = Instant::now();
                n
            }
            Ok(Ok(None)) => bail!("host closed the stream"),
            Ok(Err(e)) => return Err(e),
            // The host answers a ping every second. Silence this long means the
            // network changed under us: give up on this link so the caller
            // reconnects instead of freezing on a dead socket.
            Err(_) if last_rx.elapsed() > link_lost_after(total_frames) => bail!("link lost"),
            Err(_) => continue,
        };
        buf.extend_from_slice(&chunk[..n]);
        // Timestamp the batch, not the post-decode handling, so RTT is real.
        let recv_us = now_us();
        let recv_at = Instant::now();

        while let Some((kind, body)) = decode_frame(&mut buf)? {
            if kind == KIND_CONTROL {
                let env: Envelope = prost::Message::decode(body)?;
                match env.body {
                    Some(v1::envelope::Body::Capabilities(caps)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.host_version = caps.host_version.clone();
                        s.can_self_update = caps.can_self_update && !caps.view_only;
                        let on = caps.feature_bits & features::INPUT_CHANNEL != 0;
                        s.stats.host_window_support(
                            caps.features.iter().any(|f| f == "window_capture"),
                        );
                        s.stats.mic_supported =
                            caps.feature_bits & features::MIC != 0 && !caps.view_only;
                        host_input.store(
                            if on && !caps.view_only { 2 } else { 1 },
                            Ordering::Relaxed,
                        );
                        let was_view_only = s.view_only;
                        let was_handover = s.handed_over;
                        s.view_only = caps.view_only;
                        s.control_request_id = 0;
                        s.control_request.clear();
                        s.control_pending = false;
                        s.handed_over = false;
                        if !caps.view_only && (was_view_only || was_handover) {
                            if was_handover || s.control_message.is_empty() {
                                s.control_message = "You now have control".into();
                            }
                        }
                        tracing::info!(
                            input_channel = on,
                            view_only = caps.view_only,
                            "host capabilities"
                        );
                    }
                    Some(v1::envelope::Body::ControlRequestNotice(n)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.control_request_id = n.request_id;
                        s.control_request = n.viewer_name;
                    }
                    Some(v1::envelope::Body::WindowList(list)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.stats.window_lists += 1;
                        s.stats.windows = list
                            .windows
                            .into_iter()
                            .map(|w| WindowRow {
                                id: w.id,
                                title: w.title,
                                app: w.app,
                                width: w.width,
                                height: w.height,
                                minimized: w.minimized,
                            })
                            .collect();
                    }
                    Some(v1::envelope::Body::ControlResult(r)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.control_pending = false;
                        s.control_message = r.message;
                        if r.accepted {
                            s.handed_over = true;
                        }
                    }
                    Some(v1::envelope::Body::UpdateOffer(offer)) => {
                        let mut s = crate::lock_shared(&shared);
                        // Keep the newest offer if the host sends several.
                        let newer = match s.update_offer.as_ref() {
                            None => true,
                            Some(old) => {
                                planetdesk_core::version::compare(&offer.version, &old.version)
                                    == Some(std::cmp::Ordering::Greater)
                            }
                        };
                        if newer {
                            s.update_offer = Some(crate::UpdateOffer {
                                version: offer.version,
                                path: offer.path,
                                sha256: offer.sha256,
                                size: offer.size,
                            });
                        }
                    }
                    Some(v1::envelope::Body::CaptureState(state)) => {
                        // A new capture means a new encoder at a new geometry.
                        // Compare the shape rather than trusting any single
                        // field: a monitor switch keeps the codec, a virtual
                        // display switch keeps the resolution.
                        let shape = (
                            state.display_index,
                            state.window_id,
                            state.width,
                            state.height,
                            state.codec.clone(),
                        );
                        if let Some(prev) = last_shape.as_ref() {
                            if *prev != shape {
                                stream_epoch.fetch_add(1, Ordering::Relaxed);
                                tracing::info!(
                                    display = state.display_index,
                                    width = state.width,
                                    height = state.height,
                                    codec = %state.codec,
                                    "capture changed, rebuilding the decoder"
                                );
                            }
                        }
                        last_shape = Some(shape);
                        if !capture_requested {
                            capture_requested = true;
                            // The host's describe reply names its primary
                            // screen; 0 is not always it.
                            let request = crate::lock_shared(&shared)
                                .stats
                                .capture_select(state.display_index);
                            let select = Envelope {
                                seq,
                                body: Some(v1::envelope::Body::CaptureSelect(request)),
                            };
                            seq += 1;
                            let _ = out.send(encode_envelope(&select)?.to_vec());
                            // Ask for host system audio alongside the video.
                            let audio_on = Envelope {
                                seq,
                                body: Some(v1::envelope::Body::AudioControl(v1::AudioControl {
                                    enabled: true,
                                })),
                            };
                            seq += 1;
                            let _ = out.send(encode_envelope(&audio_on)?.to_vec());
                        }
                        let mut s = crate::lock_shared(&shared);
                        s.stats.codec = state.codec;
                        s.stats.width = state.width;
                        s.stats.height = state.height;
                        s.stats.display_index = state.display_index;
                        s.stats.virtual_display_active = state.virtual_display_active;
                        s.stats.virtual_display_supported = state.virtual_display_supported;
                        s.stats.virtual_display_error = state.virtual_display_error;
                        s.stats
                            .host_window_state(state.window_id, state.window_status);
                        if !state.displays.is_empty() {
                            s.stats.displays = state
                                .displays
                                .iter()
                                .map(|d| DisplayRow {
                                    index: d.index,
                                    name: d.name.clone(),
                                    device_name: d.device_name.clone(),
                                    virtual_display: d.virtual_display,
                                    width: d.width,
                                    height: d.height,
                                    refresh_hz: d.refresh_hz,
                                    primary: d.primary,
                                })
                                .collect();
                        }
                    }
                    Some(v1::envelope::Body::FileList(list)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.file_lists += 1;
                        s.file_list = Some(crate::FileListing {
                            path: list.path,
                            entries: list
                                .entries
                                .into_iter()
                                .map(|e| crate::FileEntry {
                                    name: e.name,
                                    path: e.path,
                                    is_dir: e.is_dir,
                                    size: e.size,
                                    mtime: e.mtime,
                                })
                                .collect(),
                            error: list.error,
                        });
                    }
                    Some(v1::envelope::Body::FileChunk(chunk)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.file_rx += chunk.data.len() as u64;
                        s.file_chunks += 1;
                        s.file_chunk = Some(crate::FileChunk {
                            path: chunk.path,
                            offset: chunk.offset,
                            total: chunk.total,
                            data: chunk.data,
                            eof: chunk.eof,
                            error: chunk.error,
                        });
                    }
                    Some(v1::envelope::Body::FileUpload(done)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.file_writes += 1;
                        s.file_written = Some(crate::FileWritten {
                            path: done.path,
                            offset: done.offset,
                            written: done.written,
                            error: done.error,
                        });
                    }
                    Some(v1::envelope::Body::ClipboardNotify(c)) => {
                        let mut s = crate::lock_shared(&shared);
                        if c.revision >= s.stats.clipboard_rev {
                            s.stats.clipboard_rev = c.revision;
                            s.stats.clipboard = Some(c.text);
                        }
                    }
                    Some(v1::envelope::Body::ClipboardImage(c)) => {
                        let mut s = crate::lock_shared(&shared);
                        if c.revision >= s.stats.clipboard_image_rev {
                            s.stats.clipboard_image_rev = c.revision;
                            s.stats.clipboard_image = Some(c.png);
                        }
                    }
                    Some(v1::envelope::Body::ClipboardFiles(c)) => {
                        let mut s = crate::lock_shared(&shared);
                        if c.revision >= s.stats.clipboard_files_rev {
                            s.stats.clipboard_files_rev = c.revision;
                            s.stats.clipboard_files = c
                                .files
                                .into_iter()
                                .map(|e| crate::FileEntry {
                                    name: e.name,
                                    path: e.path,
                                    is_dir: e.is_dir,
                                    size: e.size,
                                    mtime: e.mtime,
                                })
                                .collect();
                        }
                    }
                    Some(v1::envelope::Body::TerminalOutput(out)) => {
                        let mut s = crate::lock_shared(&shared);
                        let tab = s.terminals.entry(out.id).or_default();
                        tab.open = true;
                        tab.output.extend_from_slice(&out.data);
                        // A tab nobody drains must not grow without bound.
                        const MAX_PENDING: usize = 4 * 1024 * 1024;
                        if tab.output.len() > MAX_PENDING {
                            let drop = tab.output.len() - MAX_PENDING;
                            tab.output.drain(..drop);
                        }
                    }
                    Some(v1::envelope::Body::TerminalClose(close)) => {
                        let mut s = crate::lock_shared(&shared);
                        let tab = s.terminals.entry(close.id).or_default();
                        tab.open = false;
                        tab.closed = true;
                        tab.exit_code = close.exit_code;
                        tab.error = close.error;
                    }
                    Some(v1::envelope::Body::Pong(p)) => {
                        let sample = recv_us.saturating_sub(p.sent_us);
                        let mut s = crate::lock_shared(&shared);
                        // The pong also says where the host pointer is, so the
                        // phone can park its on-screen mouse on the real cursor.
                        if p.cursor_x > 0.0 || p.cursor_y > 0.0 {
                            s.stats.cursor_x = p.cursor_x;
                            s.stats.cursor_y = p.cursor_y;
                            s.stats.has_cursor = true;
                        }
                        s.stats.caps_lock = p.caps_lock;
                        s.stats.num_lock = p.num_lock;
                        s.stats.scroll_lock = p.scroll_lock;
                        s.stats.last_pong = Some(Instant::now());
                        // Exponentially smoothed so the chip does not jitter every ping.
                        s.stats.rtt_us = if s.stats.rtt_us == 0 {
                            sample.min(u32::MAX as u64) as u32
                        } else {
                            ((s.stats.rtt_us as u64 * 3 + sample) / 4) as u32
                        };
                    }
                    Some(v1::envelope::Body::ShutdownScheduleState(s)) => {
                        let mut stats = crate::lock_shared(&shared);
                        stats.stats.schedule_active = s.active;
                        stats.stats.schedule_deadline_unix_s = s.deadline_unix_s;
                        stats.stats.schedule_action = s.action;
                    }
                    Some(v1::envelope::Body::MicState(m)) => {
                        let mut s = crate::lock_shared(&shared);
                        s.stats.mic_ready = m.ready;
                        s.stats.mic_error = m.message;
                    }
                    Some(v1::envelope::Body::ErrorReport(e)) => {
                        // Host-side refusals are informational: keep the session up.
                        tracing::warn!(code = e.code, message = %e.message, "host error");
                        let mut s = crate::lock_shared(&shared);
                        s.error = Some(format!("host error {}: {}", e.code, e.message));
                        // 409: another controller took this PC over; the host
                        // closes the link right after, so stop here cleanly.
                        if e.code == 409 {
                            s.replaced = true;
                            s.connected = false;
                            drop(s);
                            stop.store(true, Ordering::Relaxed);
                        } else if e.code == 410 {
                            // Host accepted the update and is restarting.
                            s.updating = true;
                            s.connected = false;
                            s.error = None;
                            drop(s);
                            stop.store(true, Ordering::Relaxed);
                        } else if e.code == 411 || e.code == 412 {
                            s.update_error = Some(e.message.clone());
                        }
                    }
                    _ => {}
                }
                continue;
            }

            bytes += body.len() as u64;
            if kind == planetdesk_core::frame::KIND_AUDIO {
                recording.push_audio(recv_at, &body);
                if let Some(audio) = audio::parse_chunk(&body, audio_decoder.as_mut()) {
                    if let Some(sink) = crate::audio_sink() {
                        sink(&audio.pcm, audio.sample_rate, audio.channels);
                    }
                    let mut s = crate::lock_shared(&shared);
                    s.audio_rate = audio.sample_rate;
                    s.audio_channels = audio.channels;
                    s.audio_chunks += 1;
                    let mut sum_sq = 0f64;
                    for x in &audio.pcm {
                        sum_sq += (*x as f64) * (*x as f64);
                    }
                    let rms = if audio.pcm.is_empty() {
                        0.0
                    } else {
                        (sum_sq / audio.pcm.len() as f64).sqrt()
                    };
                    s.audio_rms = rms as f32;
                    // Queue instead of overwriting: the app drains on its own
                    // clock, so keeping only the newest chunk dropped audio.
                    // Cap the backlog (~250 ms) so latency cannot grow.
                    let max = (audio.sample_rate as usize * audio.channels.max(1) as usize) / 4;
                    let q = s.audio.get_or_insert_with(Vec::new);
                    q.extend_from_slice(&audio.pcm);
                    if max > 0 && q.len() > max {
                        let drop = q.len() - max;
                        q.drain(..drop);
                    }
                }
                continue;
            }
            if kind == planetdesk_core::frame::KIND_VIDEO {
                if let Ok((key, host_send_us, data)) =
                    planetdesk_core::decode_video_with_ts(&body)
                {
                    recording.push_video(recv_at, host_send_us, key, data);
                }
            }
            // Drop instead of queueing when the decoder falls behind, like a
            // real player: stale frames are worthless.
            let epoch = stream_epoch.load(Ordering::Relaxed);
            if frame_tx
                .try_send((body, seq, recv_at, recv_us, epoch))
                .is_err()
            {
                dropped += 1;
                gap.store(true, Ordering::Relaxed);
            }
        }

        if window_start.elapsed() >= Duration::from_secs(1) {
            let secs = window_start.elapsed().as_secs_f32();
            let window = decoded.swap(0, Ordering::Relaxed);
            total_frames += window;
            let mut s = crate::lock_shared(&shared);
            s.stats.fps = window as f32 / secs;
            s.stats.frames = total_frames;
            s.stats.dropped = dropped;
            s.stats.kbps = ((bytes as f32 * 8.0) / 1000.0 / secs) as u32;
            bytes = 0;
            window_start = Instant::now();
        }
    }

    crate::lock_shared(&shared).connected = false;
    drop(out);
    Ok(())
}

/// The outgoing queue, shared across reconnect attempts.
pub type SharedOutbox =
    Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>>>;

/// No bytes from the host for this long means the link is dead. Before the
/// first picture the host may be busy starting its capture, so it gets longer.
fn link_lost_after(frames: u64) -> Duration {
    Duration::from_secs(if frames == 0 { 8 } else { 4 })
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

/// Sends gamepad states for one link. Over the unordered input channel each
/// state is one message and the newest is repeated while held, because a lost
/// message is never retransmitted. Otherwise states go once, in order, on the
/// reliable stream like any other input.
async fn pad_sender(
    shared: SharedHandle,
    input: Option<Arc<dyn DataChannel>>,
    host_input: Arc<std::sync::atomic::AtomicU8>,
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) {
    let wake = crate::lock_shared(&shared).pad_wake.clone();
    let mut tick = tokio::time::interval(crate::pads::REPEAT_EVERY / 2);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = wake.notified() => {}
            _ = tick.tick() => {}
        }
        let mode = host_input.load(Ordering::Relaxed);
        if mode == 0 {
            continue;
        }
        {
            let s = crate::lock_shared(&shared);
            if s.view_only || s.handed_over {
                continue;
            }
        }
        let unordered = input.as_ref().filter(|_| mode == 2);
        let due = crate::lock_shared(&shared)
            .pads
            .due(Instant::now(), unordered.is_some());
        for (env, _fresh) in due {
            let Ok(frame) = encode_envelope(&env) else {
                continue;
            };
            match unordered {
                Some(channel) => {
                    // Loss is expected here; the next repeat covers it.
                    let _ = channel.send(frame).await;
                }
                None => {
                    if out.send(frame.to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Feeds access units to `MediaCodec`. Returns false when no decoder could be
/// created at all, so the caller can fall back to software.
#[cfg(target_os = "android")]
fn hw_decode_loop(
    frame_rx: &std::sync::mpsc::Receiver<(bytes::BytesMut, u64, Instant, u64, u64)>,
    shared: &SharedHandle,
    decoded: &Arc<std::sync::atomic::AtomicU64>,
    need_refresh: &Arc<AtomicBool>,
    gap: &Arc<AtomicBool>,
) -> bool {
    let mut waiting_key = false;
    use crate::mediacodec::HwDecoder;
    let mut decoder: Option<HwDecoder> = None;
    let mut created_once = false;
    let mut fails = 0u32;
    let mut asked = false;
    let mut asked_at = Instant::now();
    let (mut generation, mut window) = crate::mediacodec::current_surface();
    let mut dec_codec = String::new();
    // Capture the current decoder was built for: epoch, picture size.
    let mut dec_epoch = 0u64;
    let mut dec_size: (u32, u32) = (0, 0);
    // Pictures released since the last check, and when the count last moved.
    // A vendor decoder that silently stops producing pictures has no error
    // return at all (Unisoc logs `-9` from inside the component and keeps
    // accepting input), so the only reliable signal is that output dried up.
    let mut rendered_seen = decoded.load(Ordering::Relaxed);
    let mut last_progress = Instant::now();
    // Frames fed since the last picture. A still desktop sends only a frame
    // or two per second and vendor decoders hold some back, so time alone
    // would rebuild a healthy decoder forever and leave the screen black.
    let mut fed_since_progress = 0u32;
    loop {
        // Wake up without frames too: a still desktop sends none, and the new
        // Surface must still get its picture.
        let received = frame_rx.recv_timeout(Duration::from_millis(100));
        if crate::mediacodec::surface_generation() != generation {
            // The app left the screen or came back. The decoder is bound to the
            // old Surface, so rebuild it from an IDR on the new one.
            decoder = None;
            (generation, window) = crate::mediacodec::current_surface();
            fails = 0;
            asked = window.is_some();
            if asked {
                asked_at = Instant::now();
                need_refresh.store(true, Ordering::Relaxed);
            }
            crate::android_log::note(if asked {
                "video surface is back, rebuilding the decoder"
            } else {
                "video surface is gone, waiting for the next one"
            });
        }
        // An IDR request can be lost to a full queue or a failed decoder, and
        // nothing shows until one arrives, so keep asking.
        if window.is_some() && decoder.is_none() && asked_at.elapsed() > Duration::from_secs(1) {
            asked_at = Instant::now();
            need_refresh.store(true, Ordering::Relaxed);
        }
        let (body, _seq, recv_at, recv_us, epoch) = match received {
            Ok(frame) => frame,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let Some(target) = window.as_ref() else {
            // Hidden: nothing to draw on. Still count the frame, because the
            // reconnect logic reads it as proof that this link worked.
            decoded.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Ok((key, host_send_us, data)) = decode_video_with_ts(&body) else {
            continue;
        };
        let now_rendered = decoded.load(Ordering::Relaxed);
        if now_rendered != rendered_seen {
            rendered_seen = now_rendered;
            last_progress = Instant::now();
            fed_since_progress = 0;
        } else if decoder.is_some()
            && fed_since_progress >= 30
            && last_progress.elapsed() > Duration::from_secs(2)
        {
            // Frames keep arriving but nothing reaches the Surface: the codec
            // is wedged. Rebuild from the next IDR.
            tracing::warn!("no picture for 2s, rebuilding the decoder");
            crate::android_log::note("decoder stalled, rebuilding from the next IDR");
            decoder = None;
            asked = false;
            need_refresh.store(true, Ordering::Relaxed);
            last_progress = Instant::now();
            fed_since_progress = 0;
        }
        // The host restarted its encoder for a different monitor (or a
        // different mode). The current MediaCodec cannot follow that, so drop
        // it and wait for the new capture's IDR.
        if epoch != dec_epoch {
            dec_epoch = epoch;
            decoder = None;
            asked = false;
            fails = 0;
        }
        // A codec switch restarts the host encoder with a fresh IDR. Drop the
        // old decoder instead of feeding HEVC to an H.264 one (or vice versa).
        // Compare in place: cloning the codec name allocated a String on every
        // decoded frame.
        let codec_changed = {
            let now = crate::lock_shared(&shared);
            decoder.is_some() && !now.stats.codec.is_empty() && now.stats.codec != dec_codec
        };
        if codec_changed {
            decoder = None;
            asked = false;
        }
        // A new SPS with a different geometry is the same situation one step
        // earlier: it can arrive before CaptureState does.
        if let Some((w, h)) = crate::bitstream::sps_dimensions(data) {
            if decoder.is_some() && (w, h) != dec_size {
                tracing::info!(width = w, height = h, "SPS changed, rebuilding the decoder");
                decoder = None;
                asked = false;
            }
            if decoder.is_none() {
                dec_size = (w, h);
            }
        }
        if decoder.is_none() {
            // Create lazily on the first IDR: by then CaptureState has told us
            // the stream size, and the codec never sees a broken GOP.
            if !key {
                if !asked {
                    asked = true;
                    need_refresh.store(true, Ordering::Relaxed);
                }
                continue;
            }
            let (w, h) = if dec_size.0 >= 16 && dec_size.1 >= 16 {
                dec_size
            } else {
                let s = crate::lock_shared(&shared);
                let (w, h) = (s.stats.width, s.stats.height);
                if w == 0 || h == 0 {
                    (1920, 1080)
                } else {
                    (w, h)
                }
            };
            // Decoder (re)start, not the per-frame path: a copy is fine here.
            let codec = {
                let now = crate::lock_shared(&shared);
                if now.stats.codec.is_empty() {
                    "h264".to_string()
                } else {
                    now.stats.codec.clone()
                }
            };
            match HwDecoder::new(
                target.clone(),
                w,
                h,
                &codec,
                decoded.clone(),
                shared.clone(),
            ) {
                Ok(d) => {
                    let mut s = crate::lock_shared(&shared);
                    s.decoder = format!(
                        "{}{}",
                        d.name,
                        if d.low_latency { " (low-latency)" } else { "" }
                    );
                    s.hw_decode = true;
                    decoder = Some(d);
                    created_once = true;
                    dec_codec = codec;
                    dec_size = (w, h);
                    rendered_seen = decoded.load(Ordering::Relaxed);
                    last_progress = Instant::now();
                }
                Err(e) => {
                    tracing::warn!("mediacodec unavailable: {e:#}");
                    // The Surface went away during setup: not the codec's fault.
                    if crate::mediacodec::surface_generation() != generation {
                        continue;
                    }
                    if !created_once {
                        if codec == "hevc" {
                            // The software path is H.264 only, so trying it
                            // would just report a confusing decode error.
                            crate::lock_shared(&shared).error = Some(format!(
                                "this device has no HEVC decoder ({e}); choose H.264"
                            ));
                            return true;
                        }
                        return false;
                    }
                    continue;
                }
            }
        }
        // A frame lost anywhere (full queue upstream, no codec slot here)
        // breaks the reference chain: every later P-frame would smear the
        // picture. Skip to the next IDR instead of feeding a broken GOP.
        if gap.swap(false, Ordering::Relaxed) && !waiting_key {
            waiting_key = true;
            need_refresh.store(true, Ordering::Relaxed);
        }
        if waiting_key {
            if !key {
                continue;
            }
            waiting_key = false;
        }
        let dec = decoder.as_mut().unwrap();
        fed_since_progress = fed_since_progress.saturating_add(1);
        match dec.decode(data, recv_at, recv_us, host_send_us) {
            Ok(false) => {
                waiting_key = true;
                need_refresh.store(true, Ordering::Relaxed);
            }
            Ok(true) => {
                fails = 0;
                let packed = dec.size.load(Ordering::Relaxed);
                let mut s = crate::lock_shared(&shared);
                s.video_w = (packed >> 32) as u32;
                s.video_h = packed as u32;
            }
            Err(e) => {
                fails += 1;
                tracing::warn!(error = %e, fails, "mediacodec decode failed");
                if fails >= 3 {
                    crate::lock_shared(&shared).error = Some(format!("decode: {e}"));
                }
                // Rebuild on the next IDR after a decode failure.
                decoder = None;
                asked = true;
                need_refresh.store(true, Ordering::Relaxed);
            }
        }
    }
    true
}

/// A decode error is transient: once a picture reaches the Surface again the
/// app must stop showing "The video could not be decoded on this device."
/// Hardware decoding keeps the session (and its audio) alive, so without this
/// the first failed decode leaves a permanent error over working video.
#[cfg(any(target_os = "android", test))]
pub(crate) fn clear_decode_error(s: &mut crate::Shared) {
    if s.error
        .as_deref()
        .is_some_and(|error| error.starts_with("decode:") || error.starts_with("decoder:"))
    {
        s.error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::clear_decode_error;

    #[test]
    fn a_decoded_picture_clears_a_stale_decode_error() {
        let mut shared = crate::Shared::default();
        shared.error = Some("decode: queueInputBuffer -5".into());
        clear_decode_error(&mut shared);
        assert!(shared.error.is_none());
    }

    #[test]
    fn a_decoded_picture_clears_a_decoder_setup_error() {
        let mut shared = crate::Shared::default();
        shared.error = Some("decoder: unsupported profile".into());
        clear_decode_error(&mut shared);
        assert!(shared.error.is_none());
    }

    #[test]
    fn a_host_error_is_not_hidden_by_a_decoded_picture() {
        let mut shared = crate::Shared::default();
        shared.error = Some("capture failed: display is locked".into());
        clear_decode_error(&mut shared);
        assert_eq!(
            shared.error.as_deref(),
            Some("capture failed: display is locked")
        );
    }
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}
