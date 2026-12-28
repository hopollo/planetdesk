//! Host session server.
//!
//! P1: control messages and the video stream share one TCP connection.
//! `[kind:1][len:4][payload]` framing from `planetdesk-core`; video frames are
//! H.264 Annex-B produced by the OpenH264 software encoder.

use crate::encode::VideoCodec;
use anyhow::{anyhow, Result};
use planetdesk_core::{
    decode_frame, encode_envelope, encode_video, encode_video_ts, SessionConfig,
};
use planetdesk_protocol::{features, v1, Envelope};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::PeerConnection;

#[path = "audio_opus.rs"]
mod audio_opus;

pub const DEFAULT_PORT: u16 = 47820;

/// Receives the reliable framed stream, whichever listener accepted it.
pub enum SessionRecv {
    Quic(quinn::RecvStream),
    WebTransport(wtransport::RecvStream),
    /// A WebRTC data channel. Messages arrive in order and at most 16 KiB, so
    /// a partially drained message is kept until the caller reads the rest.
    WebRtc {
        channel: Arc<dyn DataChannel>,
        pending: bytes::BytesMut,
        /// Fires when the link failed. The channel itself never says so when
        /// the controller vanishes, it just stays silent.
        gone: mpsc::Receiver<()>,
    },
}

impl SessionRecv {
    pub async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        match self {
            Self::Quic(stream) => stream
                .read(buf)
                .await
                .map_err(|e| anyhow!("quic read: {e}")),
            Self::WebTransport(stream) => stream
                .read(buf)
                .await
                .map_err(|e| anyhow!("webtransport read: {e}")),
            Self::WebRtc {
                channel,
                pending,
                gone,
            } => {
                if pending.is_empty() {
                    loop {
                        let event = tokio::select! {
                            Some(()) = gone.recv() => return Err(anyhow!("webrtc link lost")),
                            event = channel.poll() => event,
                        };
                        match event {
                            Some(DataChannelEvent::OnMessage(message)) => {
                                *pending = message.data;
                                break;
                            }
                            Some(DataChannelEvent::OnClose)
                            | Some(DataChannelEvent::OnClosing)
                            | None => return Ok(None),
                            Some(DataChannelEvent::OnError) => {
                                return Err(anyhow!("webrtc data channel error"))
                            }
                            Some(_) => {}
                        }
                    }
                }
                let n = pending.len().min(buf.len());
                buf[..n].copy_from_slice(&pending[..n]);
                let _ = pending.split_to(n);
                Ok(Some(n))
            }
        }
    }
}

/// Sends the reliable framed stream, whichever listener accepted it.
pub enum SessionSend {
    Quic(quinn::SendStream),
    WebTransport(wtransport::SendStream),
    WebRtc { channel: Arc<dyn DataChannel> },
}

impl SessionSend {
    pub async fn write_all(&mut self, data: &[u8]) -> Result<()> {
        match self {
            Self::Quic(stream) => stream
                .write_all(data)
                .await
                .map_err(|e| anyhow!("quic write: {e}")),
            Self::WebTransport(stream) => stream
                .write_all(data)
                .await
                .map_err(|e| anyhow!("webtransport write: {e}")),
            Self::WebRtc { channel } => {
                // A WebRTC data channel message is capped at 16 KiB. Frames can
                // be larger, so split them; the browser feeds each message into
                // the same incremental FrameReader. Order and reliability are
                // guaranteed by the channel, so the byte stream is unchanged.
                const MAX_MESSAGE: usize = 16 * 1024;
                for chunk in data.chunks(MAX_MESSAGE) {
                    channel
                        .send(bytes::BytesMut::from(chunk))
                        .await
                        .map_err(|e| anyhow!("webrtc write: {e}"))?;
                }
                Ok(())
            }
        }
    }

    pub async fn finish(&mut self) -> Result<()> {
        match self {
            Self::Quic(stream) => stream.finish().map_err(|e| anyhow!("quic finish: {e}")),
            Self::WebTransport(stream) => stream
                .finish()
                .await
                .map_err(|e| anyhow!("webtransport finish: {e}")),
            Self::WebRtc { channel } => channel
                .close()
                .await
                .map_err(|e| anyhow!("webrtc finish: {e}")),
        }
    }
}

/// Closes the transport connection with a protocol error code.
pub enum SessionConnection {
    Quic(quinn::Connection),
    WebTransport(wtransport::Connection),
    WebRtc(Arc<dyn PeerConnection>),
}

impl SessionConnection {
    pub async fn close(&self, code: u32, reason: &[u8]) {
        match self {
            Self::Quic(conn) => conn.close(quinn::VarInt::from_u32(code), reason),
            Self::WebTransport(conn) => conn.close(wtransport::VarInt::from_u32(code), reason),
            Self::WebRtc(pc) => {
                let _ = pc.close().await;
            }
        }
    }
}

/// One accepted session's reliable stream, independent of the transport.
pub struct SessionIo {
    pub peer: String,
    pub send: SessionSend,
    pub recv: SessionRecv,
    pub conn: SessionConnection,
    /// Optional WebRTC input channel: unordered and unreliable, so a dropped
    /// gamepad state never delays the newer one behind it. `None` for QUIC and
    /// WebTransport, whose gamepad states stay on the reliable stream.
    pub input: Option<Arc<dyn DataChannel>>,
}

impl SessionIo {
    pub async fn quic(conn: quinn::Connection) -> Result<Self> {
        let peer = conn.remote_address().to_string();
        let (send, recv) = conn.accept_bi().await?;
        crate::link_window::spawn(conn.clone());
        Ok(Self {
            peer,
            send: SessionSend::Quic(send),
            recv: SessionRecv::Quic(recv),
            conn: SessionConnection::Quic(conn),
            input: None,
        })
    }

    pub async fn webtransport(conn: wtransport::Connection) -> Result<Self> {
        let peer = conn.remote_address().to_string();
        let (send, recv) = conn.accept_bi().await?;
        Ok(Self {
            peer,
            send: SessionSend::WebTransport(send),
            recv: SessionRecv::WebTransport(recv),
            conn: SessionConnection::WebTransport(conn),
            input: None,
        })
    }

    pub fn webrtc(
        peer: String,
        channel: Arc<dyn DataChannel>,
        pc: Arc<dyn PeerConnection>,
        input: Option<Arc<dyn DataChannel>>,
        gone: mpsc::Receiver<()>,
    ) -> Self {
        Self {
            peer,
            send: SessionSend::WebRtc {
                channel: channel.clone(),
            },
            recv: SessionRecv::WebRtc {
                channel,
                pending: bytes::BytesMut::new(),
                gone,
            },
            conn: SessionConnection::WebRtc(pc),
            input,
        }
    }
}

/// Announces a session in the shared state and runs the handler on its own task.
pub fn spawn_session(io: SessionIo, cfg: SessionConfig) {
    let peer = io.peer.clone();
    // The master switch stops every incoming session, assistance included: a
    // person who turned remote control off should not be reachable just
    // because a code happens to be armed.
    if !crate::settings::remote_control_enabled() {
        info!(%peer, "controller refused: remote control disabled");
        tokio::spawn(async move {
            io.conn.close(403, b"remote control disabled").await;
        });
        return;
    }
    info!(%peer, "controller connected");
    // Dropping a peer connection does not stop its driver, so a session that
    // ends without closing it leaves sockets and timers running forever.
    let rtc = match &io.conn {
        SessionConnection::WebRtc(pc) => Some(pc.clone()),
        _ => None,
    };
    tokio::spawn(async move {
        let mut controller_gen = None;
        match handle(io, cfg, &mut controller_gen).await {
            Err(e) => {
                warn!(%peer, error = %e, "session ended");
                if let Some(generation) = controller_gen {
                    crate::state::peer_gone(generation, &e.to_string());
                }
            }
            Ok(()) => {
                if let Some(generation) = controller_gen {
                    crate::state::peer_gone(generation, "closed");
                }
            }
        }
        if let Some(pc) = rtc {
            // Let the last queued messages leave first.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = pc.close().await;
        }
    });
}

pub async fn run(
    cfg: SessionConfig,
    webtransport_tls: Option<crate::webtransport::Tls>,
    quic_identity: planetdesk_core::quic::Identity,
) -> Result<()> {
    // The power timer outlives any controller session; start it once here.
    crate::schedule::init();
    let addr = std::net::SocketAddr::from(([0, 0, 0, 0], DEFAULT_PORT));
    let endpoint = planetdesk_core::quic::server_endpoint(addr, &quic_identity)?;
    info!(port = DEFAULT_PORT, "host listening (quic)");
    crate::state::listening();

    // The browser path carries exactly the same frames as the QUIC path. It
    // runs alongside it, so a failure there never takes the native listener
    // down.
    if let Some(tls) = webtransport_tls {
        let wt_cfg = cfg.clone();
        tokio::spawn(async move {
            if let Err(e) = crate::webtransport::run(wt_cfg, tls).await {
                tracing::error!(error = %e, "webtransport server stopped");
            }
        });
    }

    while let Some(incoming) = endpoint.accept().await {
        let conn = match incoming.await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "quic handshake failed");
                continue;
            }
        };
        match SessionIo::quic(conn).await {
            Ok(io) => spawn_session(io, cfg.clone()),
            Err(e) => warn!(error = %e, "quic stream setup failed"),
        }
    }
    Ok(())
}

struct CaptureSession {
    stop: Arc<AtomicBool>,
    refresh: Arc<AtomicBool>,
    width: u32,
    height: u32,
    /// Codec the encoder really selected, which may differ from the request
    /// when the machine has no HEVC MFT.
    codec: VideoCodec,
    /// Window being streamed, 0 for a whole display.
    window_id: u32,
    /// Set when a window capture ended by itself (the window was resized).
    lost: Arc<AtomicBool>,
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // Any exit path, including `?` errors, must release the capture threads.
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Stops a capture/encoder pair when startup returns early with an error.
struct StopOnDrop {
    stop: Arc<AtomicBool>,
    armed: bool,
}

impl StopOnDrop {
    fn new(stop: Arc<AtomicBool>) -> Self {
        Self { stop, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A capture being started on a worker thread. The control loop keeps
/// answering pings and audio while a slow laptop GPU/WGC initializes.
struct PendingCapture {
    generation: u64,
    window_id: u32,
    stop: Arc<AtomicBool>,
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    kbps: u32,
    codec: VideoCodec,
    reconfigure: bool,
}

#[allow(clippy::too_many_arguments)]
fn spawn_capture_start(
    done: tokio::sync::mpsc::UnboundedSender<(u64, Result<CaptureSession>)>,
    generation: u64,
    window_id: u32,
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    kbps: u32,
    codec: VideoCodec,
    out_tx: mpsc::Sender<bytes::BytesMut>,
    stop: Arc<AtomicBool>,
) {
    let report = done.clone();
    let spawned = std::thread::Builder::new()
        .name("pd-capture-start".into())
        .spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(start_video(
                    window_id,
                    display_index,
                    device_name,
                    fps,
                    kbps.saturating_mul(1000),
                    codec,
                    out_tx,
                    stop,
                )),
                Err(e) => Err(anyhow!("capture runtime: {e}")),
            };
            let _ = done.send((generation, result));
        });
    if let Err(e) = spawned {
        warn!(error = %e, "could not start capture task");
        let _ = report.send((generation, Err(anyhow!("capture task failed: {e}"))));
    }
}

/// Stops any start still in progress and begins a new one. The caller drops the
/// running capture first when there is one.
#[allow(clippy::too_many_arguments)]
fn begin_capture(
    pending: &mut Option<PendingCapture>,
    generation: &mut u64,
    done: &tokio::sync::mpsc::UnboundedSender<(u64, Result<CaptureSession>)>,
    media: &mpsc::Sender<bytes::BytesMut>,
    window_id: u32,
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    kbps: u32,
    codec: VideoCodec,
    reconfigure: bool,
) {
    if let Some(p) = pending.take() {
        p.stop.store(true, Ordering::Relaxed);
    }
    *generation = generation.wrapping_add(1);
    let stop = Arc::new(AtomicBool::new(false));
    *pending = Some(PendingCapture {
        generation: *generation,
        window_id,
        stop: stop.clone(),
        display_index,
        device_name: device_name.clone(),
        fps,
        kbps,
        codec,
        reconfigure,
    });
    spawn_capture_start(
        done.clone(),
        *generation,
        window_id,
        display_index,
        device_name,
        fps,
        kbps,
        codec,
        media.clone(),
        stop,
    );
}

/// Points input at the streamed window, wherever it is now.
fn target_window(id: u32) {
    if let Some((x, y, w, h)) = crate::capture_window::bounds(id) {
        crate::inject::set_target_rect(x, y, w, h);
    }
}

/// Applies a gamepad snapshot only when it is not stale. The unordered input
/// channel can deliver duplicates and reorder states, so the newest sequence
/// wins. `seq == 0` means a sender that predates sequencing, which always
/// applies (and is not recorded, so a later sequenced peer is not blocked).
fn input_is_fresh(last: &mut std::collections::HashMap<u32, u64>, index: u32, seq: u64) -> bool {
    if seq == 0 {
        return true;
    }
    match last.get(&index) {
        Some(&previous) if seq <= previous => false,
        _ => {
            last.insert(index, seq);
            true
        }
    }
}

/// Aborts the input reader when the session ends, on any exit path.
struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDrop {
    fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    /// Stops the task and waits for it to drop anything it owns (such as a
    /// cloned sender that would otherwise keep the writer alive).
    async fn stop(mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.as_ref() {
            handle.abort();
        }
    }
}

/// Removes a viewer from the hub on every exit path.
struct ViewerGuard(u64);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        crate::multi::hub().remove_viewer(self.0);
    }
}

/// Runs an authenticated view-only connection: it receives the controller's
/// media fan-out, answers pings, and can ask for handover, but never injects
/// input or starts capture.
#[allow(clippy::too_many_arguments)]
async fn run_viewer(
    mut recv: SessionRecv,
    conn: SessionConnection,
    out_tx: mpsc::Sender<bytes::BytesMut>,
    writer: tokio::task::JoinHandle<()>,
    mut buf: bytes::BytesMut,
    mut chunk: Vec<u8>,
    client_name: String,
    viewer_id: u64,
    capture_state: Option<bytes::BytesMut>,
    mut media: tokio::sync::broadcast::Receiver<bytes::BytesMut>,
    mut viewer_rx: mpsc::UnboundedReceiver<crate::multi::ViewerEvent>,
) -> Result<()> {
    let _guard = ViewerGuard(viewer_id);
    let mut seq = 0u64;
    let mut caps = SessionConfig::host_capabilities();
    caps.view_only = true;
    caps.host_version = env!("CARGO_PKG_VERSION").to_string();
    caps.can_self_update = false;
    let hello = Envelope {
        seq,
        body: Some(v1::envelope::Body::Capabilities(caps)),
    };
    out_tx.send(encode_envelope(&hello)?).await.ok();
    if let Some(state) = capture_state {
        out_tx.send(state).await.ok();
    }
    info!(client = %client_name, viewer = viewer_id, "view-only viewer joined");

    loop {
        while let Some((kind, body)) = decode_frame(&mut buf)? {
            if kind != planetdesk_core::frame::KIND_CONTROL {
                continue;
            }
            let env: Envelope = prost::Message::decode(body)?;
            seq += 1;
            match env.body {
                Some(v1::envelope::Body::Ping(p)) => {
                    let (cursor_x, cursor_y) = crate::inject::cursor_normalized();
                    let (caps_lock, num_lock, scroll_lock) = crate::inject::lock_state();
                    let pong = reply(
                        seq,
                        v1::envelope::Body::Pong(v1::Pong {
                            sent_us: p.sent_us,
                            recv_us: now_us(),
                            cursor_x,
                            cursor_y,
                            caps_lock,
                            num_lock,
                            scroll_lock,
                        }),
                    );
                    out_tx.send(encode_envelope(&pong)?).await.ok();
                }
                Some(v1::envelope::Body::ControlRequest(_)) => {
                    let result = match crate::multi::hub().request_control(viewer_id) {
                        crate::multi::RequestOutcome::Sent { .. } => None,
                        crate::multi::RequestOutcome::AlreadyPending => Some(v1::ControlResult {
                            accepted: false,
                            message: "A control request is already pending".into(),
                        }),
                        crate::multi::RequestOutcome::NoController => Some(v1::ControlResult {
                            accepted: false,
                            message: "No controller is available".into(),
                        }),
                    };
                    if let Some(result) = result {
                        let message = reply(seq, v1::envelope::Body::ControlResult(result));
                        out_tx.send(encode_envelope(&message)?).await.ok();
                    }
                }
                Some(v1::envelope::Body::CaptureUpdate(u)) if u.request_keyframe => {
                    crate::multi::hub().request_keyframe();
                }
                _ => {}
            }
        }
        tokio::select! {
            read = recv.read(&mut chunk) => match read {
                Ok(Some(n)) => buf.extend_from_slice(&chunk[..n]),
                Ok(None) => break,
                Err(e) => {
                    debug!(error = %e, "viewer link lost");
                    break;
                }
            },
            event = viewer_rx.recv() => match event {
                Some(crate::multi::ViewerEvent::Frame(bytes)) => {
                    if out_tx.send(bytes).await.is_err() {
                        break;
                    }
                }
                Some(crate::multi::ViewerEvent::Close { code, reason }) => {
                    // Let the writer flush the control result queued just before.
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    conn.close(code, reason.as_bytes()).await;
                    break;
                }
                None => break,
            },
            frame = media.recv() => match frame {
                Ok(frame) => {
                    if out_tx.send(frame).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    crate::multi::hub().request_keyframe();
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        }
    }
    drop(out_tx);
    // Bounded for the same reason as the controller's writer: a dead link.
    let mut writer = writer;
    if tokio::time::timeout(Duration::from_secs(2), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        conn.close(0, b"session over").await;
    }
    Ok(())
}

async fn handle(io: SessionIo, cfg: SessionConfig, controller_gen: &mut Option<u64>) -> Result<()> {
    let SessionIo {
        mut send,
        mut recv,
        conn,
        peer,
        input,
    } = io;
    let started = Instant::now();
    // A replacement session kicks this one; it must not auto-lock the PC or
    // report a disconnect while the new controller is already in control.
    let mut replaced = false;
    // The encoder writes the whole wire frame into one BytesMut and hands
    // ownership to the writer, so a frame is never copied into a Vec first.
    let (out_tx, mut out_rx) = mpsc::channel::<bytes::BytesMut>(32);
    // Remote shells owned by this controller, and the events they produce.
    let (term_tx, mut term_rx) = mpsc::unbounded_channel::<crate::terminal::TerminalEvent>();
    let mut terminals = crate::terminal::TerminalManager::new(term_tx);

    // Dedicated writer: never block the control loop on a slow link.
    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if send.write_all(&frame).await.is_err() {
                break;
            }
        }
        let _ = send.finish().await;
    });

    let mut buf = bytes::BytesMut::with_capacity(64 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];

    // Nothing leaves this PC (no capabilities, no clipboard, no pixels) and no
    // input is taken until the controller proves it is on this PC's account.
    // Anyone on the same Wi-Fi can reach this port, so this is the door lock.
    let hello = tokio::time::timeout(
        Duration::from_secs(10),
        read_hello(&mut recv, &mut buf, &mut chunk),
    )
    .await
    .map_err(|_| anyhow::anyhow!("controller sent no hello"))??;
    let token = hello.auth_token.clone();
    // Two doors. The account door is unchanged. The assistance door exists
    // only while the person at this PC has armed a one-time code, and the
    // code is checked and burned here, before anything leaves the machine.
    // An assistance window is explicit sitting-at-the-PC consent, so it also
    // stands in for the optional access password.
    let wants_assist =
        !hello.assist_code.trim().is_empty() || !hello.assist_device_id.trim().is_empty();
    if wants_assist {
        if let Err(e) = crate::assist::authorize(&hello.assist_device_id, &hello.assist_code, &peer)
        {
            warn!(error = %e, %peer, "assistance refused");
            conn.close(401, b"assistance refused").await;
            anyhow::bail!("refused: {e}");
        }
        info!(%peer, "assistance session accepted");
    } else {
        if let Err(e) =
            tokio::task::spawn_blocking(move || crate::cloud::verify_controller(&token)).await?
        {
            warn!(error = %e, "controller refused");
            conn.close(401, b"not your account").await;
            anyhow::bail!("refused: {e}");
        }
        // An optional password on top of the account token: the host may require a
        // second secret that never leaves this PC except as a salted hash.
        if crate::settings::has_password()
            && !crate::settings::check_password(&hello.access_password)
        {
            warn!("controller refused: password required");
            conn.close(401, b"password required").await;
            anyhow::bail!("refused: password required");
        }
    }
    let name = hello.client_name.trim();
    if !name.is_empty() {
        info!(client = name, "controller introduced itself");
    }
    // Controller name from Hello, kept for the recent-connections list.
    let client_name = if name.is_empty() {
        "Unknown device".to_string()
    } else {
        name.to_string()
    };

    // Decide whether this authenticated connection owns input/capture or joins
    // the existing session as a view-only viewer.
    let kick = Arc::new(tokio::sync::Notify::new());
    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<bytes::BytesMut>();
    let (viewer_tx, viewer_rx) = mpsc::unbounded_channel::<crate::multi::ViewerEvent>();
    let session_id = hello.session_id.trim().to_string();
    let multi_enabled = crate::settings::multi_viewer_enabled();
    let admission = crate::multi::hub().admit(
        &client_name,
        &session_id,
        multi_enabled,
        ctrl_tx,
        kick.clone(),
        viewer_tx,
    );
    let controller_token = match admission {
        crate::multi::Admission::Viewer {
            id,
            capture_state,
            media,
        } => {
            return run_viewer(
                recv,
                conn,
                out_tx,
                writer,
                buf,
                chunk,
                client_name,
                id,
                capture_state,
                media,
                viewer_rx,
            )
            .await;
        }
        crate::multi::Admission::Controller { token, .. } => token,
    };
    if !name.is_empty() {
        crate::state::peer_named(name.to_string());
    }
    *controller_gen = Some(crate::state::peer_connected(peer.clone()));
    // Authenticated controller: a good moment to look for a host update.
    crate::github_update::nudge();
    let out_ctrl = out_tx.clone();
    let ctrl_forward = AbortOnDrop::new(tokio::spawn(async move {
        let out = out_ctrl;
        while let Some(bytes) = ctrl_rx.recv().await {
            if out.send(bytes).await.is_err() {
                break;
            }
        }
    }));
    let (media_tx, mut media_rx) = mpsc::channel::<bytes::BytesMut>(32);
    let out_media = out_tx.clone();
    let media_forward = AbortOnDrop::new(tokio::spawn(async move {
        let out = out_media;
        while let Some(frame) = media_rx.recv().await {
            crate::multi::hub().broadcast_media(frame.clone());
            // Hold media here while the link is behind, so `media_tx` fills and
            // the encoder's skip check sees it. Passing frames straight on hid
            // 32 of them in `out_tx`: many seconds of old picture on weak Wi-Fi.
            while !out.is_closed() && queued(&out) >= 1 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            if out.send(frame).await.is_err() {
                break;
            }
        }
    }));

    // Gamepad states get their own reader when the transport offers the
    // unordered channel. Nothing here runs before Hello auth succeeded, so an
    // unauthenticated peer can never reach the injector. The freshness map is
    // shared with the reliable stream below so a duplicate that arrives on
    // both paths is still filtered.
    let has_input = input.is_some();
    let input_fresh: Arc<std::sync::Mutex<std::collections::HashMap<u32, u64>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let _input_task = input.map(|channel| {
        let fresh = input_fresh.clone();
        AbortOnDrop::new(tokio::spawn(async move {
            let mut pending = bytes::BytesMut::new();
            loop {
                match channel.poll().await {
                    Some(DataChannelEvent::OnMessage(message)) => {
                        // Each message is one complete `[kind][len][payload]`
                        // frame, but decode defensively so a split or a stray
                        // byte never wedges the reader permanently.
                        pending.extend_from_slice(&message.data);
                        loop {
                            match decode_frame(&mut pending) {
                                Ok(Some((kind, body))) => {
                                    if kind != planetdesk_core::frame::KIND_CONTROL {
                                        continue;
                                    }
                                    let env: Envelope = match prost::Message::decode(body) {
                                        Ok(env) => env,
                                        Err(e) => {
                                            debug!(error = %e, "input channel: bad envelope");
                                            continue;
                                        }
                                    };
                                    let env_seq = env.seq;
                                    if let Some(v1::envelope::Body::InputGamepad(g)) = env.body {
                                        let apply = {
                                            let mut last = fresh.lock().unwrap();
                                            input_is_fresh(&mut last, g.index, env_seq)
                                        };
                                        if apply {
                                            crate::inject::gamepad(&g);
                                        }
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    warn!(error = %e, "input channel: bad frame");
                                    pending.clear();
                                    break;
                                }
                            }
                        }
                    }
                    Some(DataChannelEvent::OnClose)
                    | Some(DataChannelEvent::OnClosing)
                    | Some(DataChannelEvent::OnError)
                    | None => break,
                    Some(_) => {}
                }
            }
        }))
    });

    let mut seq = 0u64;
    let mut caps = SessionConfig::host_capabilities();
    // Only say the fast path exists when this transport actually created it.
    if has_input {
        caps.feature_bits |= features::INPUT_CHANNEL;
        caps.features.push("input_channel".into());
    }
    if crate::capture_window::supported() {
        caps.feature_bits |= features::WINDOW_CAPTURE;
        caps.features.push("window_capture".into());
    }
    caps.host_version = env!("CARGO_PKG_VERSION").to_string();
    caps.can_self_update = crate::update::can_self_update();
    let hello = Envelope {
        seq,
        body: Some(v1::envelope::Body::Capabilities(caps)),
    };
    out_tx.send(encode_envelope(&hello)?).await.ok();

    // Tell the controller where this install's setup program lives, so it can
    // download it when this host is the newer side. A build installed without
    // the updater simply has no offer.
    if let Some(offer) = crate::update::offer() {
        let message = reply(seq, v1::envelope::Body::UpdateOffer(offer));
        let _ = out_tx.send(encode_envelope(&message)?).await;
    }

    // Tell a freshly connected controller whether a power timer is already
    // armed, then follow live changes through the broadcast.
    let mut schedule_rx = crate::schedule::subscribe();
    seq += 1;
    let timer = reply(
        seq,
        v1::envelope::Body::ShutdownScheduleState(schedule_state(crate::schedule::current())),
    );
    out_tx.send(encode_envelope(&timer)?).await.ok();

    let mut capture: Option<CaptureSession> = None;
    let (capture_start_tx, mut capture_start_rx) =
        tokio::sync::mpsc::unbounded_channel::<(u64, Result<CaptureSession>)>();
    let mut capture_start_gen = 0u64;
    let mut pending_capture: Option<PendingCapture> = None;
    // A new controller starts with the pointer drawn; it hides it if it wants.
    crate::cursor_blend::HIDDEN.store(false, Ordering::Relaxed);
    // Settings currently applied, so CaptureUpdate only restarts when they differ.
    let mut cur_fps = cfg.fps;
    let mut cur_kbps = cfg.bitrate_kbps;
    // Start on the Windows primary screen. Enumeration order is not the
    // primary order (on GROS PC index 0 is \\.\DISPLAY2), so index 0 opened
    // the wrong screen.
    let primary_display = crate::capture::list_displays()
        .into_iter()
        .find(|d| d.primary);
    let mut cur_display = primary_display.as_ref().map_or(0, |d| d.index);
    let mut cur_codec = VideoCodec::parse(&cfg.codec);
    // Windows device name of the display being captured (`\\.\DISPLAYn`).
    // Indexes are not stable once a virtual monitor is attached or removed.
    let mut cur_display_name: Option<String> = primary_display
        .map(|d| d.device_name)
        .filter(|n| !n.is_empty());
    // Monitor created for this session, removed when the session ends.
    let mut virtual_monitor: Option<crate::virtual_display::VirtualMonitor> = None;
    let mut virtual_active = false;
    let mut virtual_supported = crate::virtual_display::supported();
    let mut virtual_error = String::new();

    // Single-window view: the window the controller picked, 0 for the whole
    // screen. While Windows shows the lock screen or a UAC prompt the whole
    // screen is streamed instead, and the choice is kept.
    let mut window = 0u32;
    let mut window_secure = false;
    let mut window_status = "";
    let mut window_bounds = None;
    // While a button is down the input area stays put. Following a window that
    // is being dragged by its title bar would make it run away.
    let mut pointer_held = false;
    let mut window_tick = tokio::time::interval(Duration::from_millis(200));
    window_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    macro_rules! send_state {
        ($active:expr) => {{
            let state = reply(
                seq,
                capture_state(
                    &cfg,
                    capture.as_ref(),
                    $active,
                    cur_fps,
                    cur_codec,
                    cur_display,
                    cur_display_name.as_deref(),
                    virtual_active,
                    virtual_supported,
                    &virtual_error,
                    window_status,
                ),
            );
            let bytes = encode_envelope(&state)?;
            crate::multi::hub().set_capture_state(bytes.clone());
            crate::multi::hub().broadcast_media(bytes.clone());
            out_tx.send(bytes).await.ok();
        }};
    }
    // Restarts the stream with the current settings and window choice.
    macro_rules! restart_capture {
        () => {{
            drop(capture.take());
            begin_capture(
                &mut pending_capture,
                &mut capture_start_gen,
                &capture_start_tx,
                &media_tx,
                if window_secure { 0 } else { window },
                cur_display,
                cur_display_name.clone(),
                cur_fps,
                cur_kbps,
                cur_codec,
                true,
            );
        }};
    }
    // Clicks and keys go to whatever is in front, so the picked window has to
    // be there before they are sent.
    macro_rules! focus_window {
        () => {{
            if window != 0 && !window_secure {
                let id = window;
                if !crate::capture_window::in_front(id) || crate::capture_window::minimized(id) {
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::capture_window::bring_to_front(id)
                    })
                    .await;
                }
                if capture.as_ref().is_some_and(|c| c.window_id == id) {
                    target_window(id);
                }
            }
        }};
    }

    // Clipboard mirroring: text, images and file lists are pushed to the
    // controller when the host clipboard changes, and applied here when the
    // controller sends its own clipboard contents.
    let mut clip = crate::clipboard::snapshot();
    let mut clip_rev: u64 = 1;
    let mut clip_tick = tokio::time::interval(Duration::from_millis(400));
    clip_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut audio: Option<AudioStream> = None;
    // Only send Opus to controllers that said they can decode it.
    let mut audio_opus = false;
    // Controller microphone playing into VB-CABLE, started by the first packet.
    let mut mic: Option<crate::mic::MicSink> = None;
    // Set after a failed start so every packet does not retry; a stop clears it.
    let mut mic_failed = false;
    // Seed the controller with the clipboard as it is right now.
    if let Some(text) = clip.text.clone() {
        let notify = Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::ClipboardNotify(v1::ClipboardNotify {
                text,
                revision: clip_rev,
            })),
        };
        let _ = out_tx.send(encode_envelope(&notify)?).await;
    }
    if let Some(png) = clip.image_png.clone() {
        let notify = Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::ClipboardImage(v1::ClipboardImage {
                png,
                revision: clip_rev,
            })),
        };
        let _ = out_tx.send(encode_envelope(&notify)?).await;
    }
    if !clip.files.is_empty() {
        let notify = Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::ClipboardFiles(v1::ClipboardFiles {
                files: crate::clipboard::file_entries(&clip.files),
                revision: clip_rev,
            })),
        };
        let _ = out_tx.send(encode_envelope(&notify)?).await;
    }

    loop {
        let n = tokio::select! {
            read = recv.read(&mut chunk) => match read {
                Ok(Some(n)) => n,
                Ok(None) => break,
                // A dropped link must still run the cleanup below, otherwise the
                // DXGI duplication leaks and every later session falls back to
                // the slower CPU capture path.
                Err(e) => {
                    warn!(error = %e, "controller link lost");
                    break;
                }
            },
            _ = kick.notified() => {
                info!("replaced by a newer controller");
                replaced = true;
                // Free the screen first. The old link is often dead (that is why
                // the controller reconnected), and Windows refuses the new
                // session's duplication while this one still holds it.
                if let Some(p) = pending_capture.take() {
                    p.stop.store(true, Ordering::Relaxed);
                }
                if let Some(c) = capture.take() {
                    c.stop.store(true, Ordering::Relaxed);
                }
                // Say why before closing: WebRTC carries no close reason, and
                // the old controller should show "taken over", not a failure.
                let notice = reply(
                    seq,
                    v1::envelope::Body::ErrorReport(v1::ErrorReport {
                        code: 409,
                        message: "replaced".into(),
                    }),
                );
                if let Ok(bytes) = encode_envelope(&notice) {
                    // Bounded: on a dead link the queue is full and never drains.
                    let _ = tokio::time::timeout(Duration::from_millis(300), out_tx.send(bytes))
                        .await;
                }
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                conn.close(409, b"replaced").await;
                break;
            }
            Some((generation, result)) = capture_start_rx.recv() => {
                if pending_capture
                    .as_ref()
                    .map_or(true, |p| p.generation != generation)
                {
                    // A newer request cancelled this startup. Dropping an Ok
                    // capture session below stops its threads.
                    continue;
                }
                let pending = pending_capture.take().expect("checked above");
                match result {
                    Ok(c) => {
                        if pending.reconfigure {
                            info!(
                                display = pending.display_index,
                                fps = pending.fps,
                                bitrate_kbps = pending.kbps,
                                width = c.width,
                                height = c.height,
                                "capture reconfigured"
                            );
                        } else {
                            info!(
                                display = pending.display_index,
                                fps = pending.fps,
                                bitrate_kbps = pending.kbps,
                                width = c.width,
                                height = c.height,
                                "capture started"
                            );
                        }
                        cur_display = pending.display_index;
                        cur_display_name = pending.device_name.clone();
                        cur_fps = pending.fps;
                        cur_kbps = pending.kbps;
                        cur_codec = c.codec;
                        crate::state::capturing(cur_fps, cur_kbps);
                        virtual_active = virtual_monitor
                            .as_ref()
                            .zip(cur_display_name.as_deref())
                            .map(|(vm, name)| vm.device_name.eq_ignore_ascii_case(name))
                            .unwrap_or(false);
                        crate::multi::hub().set_refresh(c.refresh.clone());
                        if c.window_id != 0 {
                            target_window(c.window_id);
                            window_status = "";
                        }
                        capture = Some(c);
                        send_state!(true);
                        // The encoder may have sent its first keyframe before
                        // this state. The controller rebuilds its decoder on
                        // the state, so it needs a keyframe that follows it.
                        if let Some(c) = capture.as_ref() {
                            c.refresh.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "capture start failed");
                        if pending.window_id != 0 {
                            // Show the whole screen rather than nothing.
                            window_status = if crate::capture_window::exists(window) {
                                "failed"
                            } else {
                                "closed"
                            };
                            window = 0;
                            cur_display = pending.display_index;
                            cur_display_name = pending.device_name;
                            cur_fps = pending.fps;
                            cur_kbps = pending.kbps;
                            restart_capture!();
                            continue;
                        }
                        let message = if pending.reconfigure {
                            format!("capture reconfigure failed: {e}")
                        } else {
                            format!("capture failed: {e}")
                        };
                        let err = reply(
                            seq,
                            v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                code: 1,
                                message,
                            }),
                        );
                        out_tx.send(encode_envelope(&err)?).await.ok();
                    }
                }
                continue;
            }
            Some(event) = term_rx.recv() => {
                match event {
                    crate::terminal::TerminalEvent::Output { id, data } => {
                        let msg = reply(
                            seq,
                            v1::envelope::Body::TerminalOutput(v1::TerminalOutput { id, data }),
                        );
                        let _ = out_tx.send(encode_envelope(&msg)?).await;
                    }
                    crate::terminal::TerminalEvent::Closed { id, exit_code, error } => {
                        // A controller-initiated close already removed the
                        // entry, so only a shell that exited on its own is
                        // reported here.
                        if terminals.closed(id) {
                            let msg = reply(
                                seq,
                                v1::envelope::Body::TerminalClose(v1::TerminalClose {
                                    id,
                                    exit_code,
                                    error,
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&msg)?).await;
                        }
                    }
                }
                seq += 1;
                continue;
            }
            _ = window_tick.tick(), if window != 0 => {
                if !crate::capture_window::exists(window) {
                    info!("the streamed window was closed");
                    window = 0;
                    window_secure = false;
                    window_status = "closed";
                    restart_capture!();
                    continue;
                }
                let secure = crate::desktop::on_secure_desktop();
                if secure != window_secure {
                    info!(secure, "secure desktop changed, switching the stream");
                    window_secure = secure;
                    window_status = if secure { "secure" } else { "" };
                    restart_capture!();
                    continue;
                }
                let Some(c) = capture.as_ref().filter(|c| c.window_id == window) else {
                    continue;
                };
                if crate::capture_window::minimized(window) {
                    if window_status != "minimized" {
                        window_status = "minimized";
                        send_state!(true);
                    }
                    continue;
                }
                let bounds = crate::capture_window::bounds(window);
                let settled = bounds == window_bounds;
                window_bounds = bounds;
                if c.lost.load(Ordering::Relaxed) {
                    // Wait for the end of a resize, not every step of it.
                    if settled {
                        window_status = "";
                        restart_capture!();
                    }
                    continue;
                }
                if window_status == "minimized" {
                    window_status = "";
                    c.refresh.store(true, Ordering::Relaxed);
                    send_state!(true);
                }
                if !pointer_held {
                    target_window(window);
                }
                continue;
            }
            _ = clip_tick.tick() => {
                let now = crate::clipboard::sequence();
                // Sequence 0 means Windows could not tell us, so fall back to
                // reading the clipboard on every tick.
                if now != clip.seq || now == 0 {
                    let next = crate::clipboard::snapshot();
                    if next.text != clip.text {
                        clip_rev += 1;
                        let text = next.text.clone().unwrap_or_default();
                        let notify = Envelope {
                            seq: 0,
                            body: Some(v1::envelope::Body::ClipboardNotify(
                                v1::ClipboardNotify { text, revision: clip_rev },
                            )),
                        };
                        let _ = out_tx.send(encode_envelope(&notify)?).await;
                    }
                    if next.image_png != clip.image_png {
                        clip_rev += 1;
                        let png = next.image_png.clone().unwrap_or_default();
                        let notify = Envelope {
                            seq: 0,
                            body: Some(v1::envelope::Body::ClipboardImage(
                                v1::ClipboardImage { png, revision: clip_rev },
                            )),
                        };
                        let _ = out_tx.send(encode_envelope(&notify)?).await;
                    }
                    if next.files != clip.files {
                        clip_rev += 1;
                        let notify = Envelope {
                            seq: 0,
                            body: Some(v1::envelope::Body::ClipboardFiles(
                                v1::ClipboardFiles {
                                    files: crate::clipboard::file_entries(&next.files),
                                    revision: clip_rev,
                                },
                            )),
                        };
                        let _ = out_tx.send(encode_envelope(&notify)?).await;
                    }
                    clip = next;
                }
                continue;
            }
            _ = schedule_rx.recv() => {
                // Any change (armed, changed, fired, cancelled) is reported
                // with the current snapshot; lagging merely skips states.
                seq += 1;
                let msg = reply(
                    seq,
                    v1::envelope::Body::ShutdownScheduleState(schedule_state(
                        crate::schedule::current(),
                    )),
                );
                let _ = out_tx.send(encode_envelope(&msg)?).await;
                continue;
            }
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some((kind, body)) = decode_frame(&mut buf)? {
            if kind != planetdesk_core::frame::KIND_CONTROL {
                continue;
            }
            let env: Envelope = prost::Message::decode(body)?;
            seq += 1;
            match env.body {
                Some(v1::envelope::Body::Hello(_)) => {}
                Some(v1::envelope::Body::Ping(p)) => {
                    let (cursor_x, cursor_y) = crate::inject::cursor_normalized();
                    let (caps_lock, num_lock, scroll_lock) = crate::inject::lock_state();
                    let pong = reply(
                        seq,
                        v1::envelope::Body::Pong(v1::Pong {
                            sent_us: p.sent_us,
                            recv_us: now_us(),
                            cursor_x,
                            cursor_y,
                            caps_lock,
                            num_lock,
                            scroll_lock,
                        }),
                    );
                    out_tx.send(encode_envelope(&pong)?).await.ok();
                }
                Some(v1::envelope::Body::CaptureDescribe(_)) => {
                    send_state!(false);
                }
                Some(v1::envelope::Body::CaptureSelect(sel)) => {
                    crate::cursor_blend::LOCAL_CURSOR.store(sel.local_cursor, Ordering::Relaxed);
                    if let Some(p) = pending_capture.take() {
                        p.stop.store(true, Ordering::Relaxed);
                    }
                    if capture.is_some() {
                        if let Some(c) = capture.take() {
                            c.stop.store(true, Ordering::Relaxed);
                        }
                    }
                    window = sel.window_id;
                    window_status = "";
                    pointer_held = false;
                    if window != 0 && !crate::capture_window::exists(window) {
                        window = 0;
                        window_status = "closed";
                    }
                    window_secure = window != 0 && crate::desktop::on_secure_desktop();
                    if window_secure {
                        window_status = "secure";
                    }
                    focus_window!();
                    let (device_name, _) = display_target(sel.display_index);
                    let fps = clamp_fps(
                        if sel.fps == 0 { cfg.fps } else { sel.fps },
                        sel.display_index,
                        device_name.as_deref(),
                    );
                    let bitrate = if sel.bitrate_kbps == 0 {
                        cfg.bitrate_kbps
                    } else {
                        sel.bitrate_kbps
                    };
                    // No installed encoder MFT accepts a 4:4:4 input (see
                    // crates/host/examples/chroma_probe.rs) and capture is
                    // 8-bit BGRA, so say so instead of silently pretending.
                    if sel.chroma != 0 || sel.hdr {
                        warn!(
                            chroma = sel.chroma,
                            hdr = sel.hdr,
                            "requested chroma/HDR is unsupported; encoding 4:2:0 8-bit"
                        );
                    }
                    if !sel.codec.is_empty() {
                        cur_codec = VideoCodec::parse(&sel.codec);
                    }
                    begin_capture(
                        &mut pending_capture,
                        &mut capture_start_gen,
                        &capture_start_tx,
                        &media_tx,
                        if window_secure { 0 } else { window },
                        sel.display_index,
                        device_name,
                        fps,
                        bitrate,
                        cur_codec,
                        false,
                    );
                }
                Some(v1::envelope::Body::WindowListRequest(_)) => {
                    let rows = tokio::task::spawn_blocking(crate::capture_window::list)
                        .await
                        .unwrap_or_default();
                    let windows = rows
                        .into_iter()
                        .map(|w| v1::WindowInfo {
                            id: w.id,
                            title: w.title,
                            app: w.app,
                            width: w.width,
                            height: w.height,
                            minimized: w.minimized,
                        })
                        .collect();
                    let list = reply(
                        seq,
                        v1::envelope::Body::WindowList(v1::WindowList { windows }),
                    );
                    out_tx.send(encode_envelope(&list)?).await.ok();
                }
                Some(v1::envelope::Body::CaptureUpdate(u)) => {
                    if u.request_keyframe {
                        // The encoder loop turns this into an IDR on its next frame.
                        if let Some(c) = capture.as_ref() {
                            c.refresh.store(true, Ordering::Relaxed);
                            info!("keyframe requested by controller");
                        }
                    }
                    // fps/bitrate live changes restart capture with the new
                    // settings, which is what the quality steppers in the app do.
                    let base_display = pending_capture
                        .as_ref()
                        .map(|p| p.display_index)
                        .unwrap_or(cur_display);
                    let base_name = pending_capture
                        .as_ref()
                        .and_then(|p| p.device_name.clone())
                        .or_else(|| cur_display_name.clone());
                    let base_fps = pending_capture.as_ref().map(|p| p.fps).unwrap_or(cur_fps);
                    let base_kbps = pending_capture.as_ref().map(|p| p.kbps).unwrap_or(cur_kbps);
                    let base_codec = pending_capture
                        .as_ref()
                        .map(|p| p.codec)
                        .unwrap_or(cur_codec);
                    let fps = if u.fps == 0 { base_fps } else { u.fps };
                    let kbps = if u.bitrate_kbps == 0 {
                        base_kbps
                    } else {
                        u.bitrate_kbps
                    };
                    let codec = if u.codec.is_empty() {
                        base_codec
                    } else {
                        VideoCodec::parse(&u.codec)
                    };
                    let fps = clamp_fps(fps, base_display, base_name.as_deref());
                    if fps != base_fps || kbps != base_kbps || codec != base_codec {
                        if let Some(p) = pending_capture.take() {
                            p.stop.store(true, Ordering::Relaxed);
                        }
                        if let Some(c) = capture.take() {
                            c.stop.store(true, Ordering::Relaxed);
                        }
                        begin_capture(
                            &mut pending_capture,
                            &mut capture_start_gen,
                            &capture_start_tx,
                            &media_tx,
                            if window_secure { 0 } else { window },
                            base_display,
                            base_name,
                            fps,
                            kbps,
                            codec,
                            true,
                        );
                    }
                }
                Some(v1::envelope::Body::VirtualDisplay(v)) => {
                    virtual_supported = crate::virtual_display::supported();
                    if v.enabled && !virtual_supported {
                        // No driver means no monitor to create. Report it and
                        // leave the current capture untouched.
                        virtual_active = false;
                        virtual_error =
                            "Virtual Display Driver is not installed on this PC".to_string();
                    } else if !v.enabled {
                        if let Some(p) = pending_capture.take() {
                            p.stop.store(true, Ordering::Relaxed);
                        }
                        // Stop duplication before the monitor goes away, then
                        // fall back to a real display if we were streaming it.
                        let was_virtual = virtual_active;
                        if was_virtual {
                            if let Some(c) = capture.take() {
                                c.stop.store(true, Ordering::Relaxed);
                            }
                        }
                        match tokio::task::spawn_blocking(crate::virtual_display::remove).await {
                            Ok(Ok(())) => virtual_error.clear(),
                            Ok(Err(e)) => {
                                warn!(error = %e, "virtual display removal failed");
                                virtual_error = e.to_string();
                            }
                            Err(e) => {
                                warn!(error = %e, "virtual display removal task failed");
                                virtual_error = e.to_string();
                            }
                        }
                        virtual_monitor = None;
                        virtual_active = false;
                        if was_virtual {
                            if let Some(d) = crate::capture::list_displays().into_iter().find(|d| {
                                !crate::virtual_display::is_virtual_device(&d.name)
                                    && !crate::virtual_display::is_virtual_device(&d.device_name)
                            }) {
                                let fps = clamp_fps(cur_fps, d.index, Some(d.device_name.as_str()));
                                begin_capture(
                                    &mut pending_capture,
                                    &mut capture_start_gen,
                                    &capture_start_tx,
                                    &media_tx,
                                    if window_secure { 0 } else { window },
                                    d.index,
                                    // Physical displays keep the historical index mapping; only
                                    // virtual monitors are resolved by device name.
                                    None,
                                    fps,
                                    cur_kbps,
                                    cur_codec,
                                    true,
                                );
                            }
                        }
                    } else {
                        let width = if v.width == 0 { cfg.width } else { v.width };
                        let height = if v.height == 0 { cfg.height } else { v.height };
                        let refresh = if v.refresh_hz == 0 {
                            cur_fps
                        } else {
                            v.refresh_hz.clamp(24, 240)
                        };
                        virtual_error.clear();
                        let added = tokio::task::spawn_blocking(move || {
                            crate::virtual_display::add(width, height, refresh)
                        })
                        .await;
                        match added {
                            Ok(Ok(vm)) => {
                                info!(
                                    device = %vm.device_name,
                                    width = vm.width,
                                    height = vm.height,
                                    refresh = vm.refresh_hz,
                                    "virtual display added"
                                );
                                virtual_monitor = Some(vm.clone());
                                // Windows attaches the monitor asynchronously;
                                // give it a few seconds to show up in the list.
                                let mut found = None;
                                for _ in 0..40 {
                                    if let Some(d) =
                                        crate::capture::list_displays().into_iter().find(|d| {
                                            d.device_name.eq_ignore_ascii_case(&vm.device_name)
                                                || (d.device_name.is_empty()
                                                    && crate::virtual_display::is_virtual_device(
                                                        &d.name,
                                                    ))
                                        })
                                    {
                                        found = Some(d);
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                                match found {
                                    Some(d) => {
                                        // Keep streaming the screen the user is on: the
                                        // virtual monitor is an extra screen they switch
                                        // to with the monitor button, not a surprise.
                                        info!(display = d.index, device = %vm.device_name, "virtual display ready");
                                        virtual_active = true;
                                    }
                                    None => {
                                        virtual_active = false;
                                        virtual_error = format!(
                                            "Windows did not attach {} within 4s",
                                            vm.device_name
                                        );
                                    }
                                }
                            }
                            Ok(Err(e)) => {
                                warn!(error = %e, "virtual display creation failed");
                                virtual_active = false;
                                virtual_error = e.to_string();
                            }
                            Err(e) => {
                                warn!(error = %e, "virtual display task failed");
                                virtual_active = false;
                                virtual_error = e.to_string();
                            }
                        }
                    }
                    send_state!(capture.is_some());
                }
                Some(v1::envelope::Body::InputPointer(p)) => {
                    if p.buttons != 0 && !pointer_held {
                        focus_window!();
                    }
                    pointer_held = p.buttons != 0;
                    if p.relative {
                        tracing::debug!(
                            dx = p.move_dx,
                            dy = p.move_dy,
                            buttons = p.buttons,
                            "pointer relative"
                        );
                        crate::inject::pointer_relative(p.move_dx, p.move_dy, p.buttons);
                    } else {
                        tracing::debug!(x = p.x, y = p.y, buttons = p.buttons, "pointer");
                        crate::inject::pointer(&p);
                    }
                }
                Some(v1::envelope::Body::InputTouch(t)) => {
                    if t.action == 0 && !pointer_held {
                        focus_window!();
                    }
                    pointer_held = t.action <= 1;
                    crate::inject::touch(&t);
                }
                Some(v1::envelope::Body::InputKey(k)) => {
                    if k.down {
                        focus_window!();
                    }
                    crate::inject::key(&k);
                }
                Some(v1::envelope::Body::InputGamepad(g)) => {
                    // Old controllers send unsequenced states (seq == 0); a
                    // sequenced sender is filtered so a state that was
                    // overtaken by the unordered channel is not applied twice.
                    let apply = {
                        let mut last = input_fresh.lock().unwrap();
                        input_is_fresh(&mut last, g.index, env.seq)
                    };
                    if apply {
                        crate::inject::gamepad(&g);
                    }
                }
                Some(v1::envelope::Body::InputScroll(s)) => {
                    focus_window!();
                    crate::inject::scroll(s.dx, s.dy);
                }
                Some(v1::envelope::Body::Capabilities(caps)) => {
                    audio_opus = caps.feature_bits & features::AUDIO_OPUS != 0;
                }
                Some(v1::envelope::Body::ControlResponse(r)) => {
                    let ok = crate::multi::hub().respond_control(
                        controller_token,
                        r.request_id,
                        r.accepted,
                    );
                    if !ok {
                        debug!(
                            request_id = r.request_id,
                            "ignored control response for unknown request"
                        );
                    }
                }
                Some(v1::envelope::Body::AudioControl(a)) => {
                    if a.enabled && audio.is_none() {
                        match start_audio(media_tx.clone(), audio_opus) {
                            Ok(stream) => {
                                info!(
                                    rate = stream.format.sample_rate,
                                    channels = stream.format.channels,
                                    "audio streaming started"
                                );
                                audio = Some(stream);
                            }
                            Err(e) => {
                                warn!(error = %e, "audio capture unavailable");
                                let err = reply(
                                    seq,
                                    v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                        code: 3,
                                        message: format!("audio failed: {e}"),
                                    }),
                                );
                                let _ = out_tx.send(encode_envelope(&err)?).await;
                            }
                        }
                    } else if !a.enabled {
                        if let Some(stream) = audio.take() {
                            stream.stop.store(true, Ordering::Relaxed);
                            info!("audio streaming stopped");
                        }
                    }
                }
                Some(v1::envelope::Body::ClipboardSet(cs)) => {
                    match crate::clipboard::set_text(&cs.text) {
                        Ok(()) => {
                            clip_rev += 1;
                            clip.seq = crate::clipboard::sequence();
                            clip.text = Some(cs.text.clone());
                            clip.image_png = None;
                            clip.files.clear();
                            info!(
                                chars = cs.text.chars().count(),
                                "clipboard set from controller"
                            );
                            let notify = Envelope {
                                seq,
                                body: Some(v1::envelope::Body::ClipboardNotify(
                                    v1::ClipboardNotify {
                                        text: cs.text,
                                        revision: clip_rev,
                                    },
                                )),
                            };
                            let _ = out_tx.send(encode_envelope(&notify)?).await;
                        }
                        Err(e) => warn!(error = %e, "clipboard write failed"),
                    }
                }
                Some(v1::envelope::Body::ClipboardImage(img)) => {
                    match crate::clipboard::set_image_png(&img.png) {
                        Ok(()) => {
                            clip_rev += 1;
                            clip.seq = crate::clipboard::sequence();
                            clip.text = None;
                            clip.image_png = Some(img.png.clone());
                            clip.files.clear();
                            info!(bytes = img.png.len(), "clipboard image set from controller");
                            let notify = Envelope {
                                seq,
                                body: Some(v1::envelope::Body::ClipboardImage(
                                    v1::ClipboardImage {
                                        png: img.png,
                                        revision: clip_rev,
                                    },
                                )),
                            };
                            let _ = out_tx.send(encode_envelope(&notify)?).await;
                        }
                        Err(e) => warn!(error = %e, "clipboard image write failed"),
                    }
                }
                Some(v1::envelope::Body::ClipboardFiles(cf)) => {
                    let paths: Vec<String> = cf
                        .files
                        .iter()
                        .map(|f| f.path.clone())
                        .filter(|p| !p.trim().is_empty())
                        .collect();
                    match crate::clipboard::set_files(&paths) {
                        Ok(()) => {
                            clip_rev += 1;
                            clip.seq = crate::clipboard::sequence();
                            clip.text = None;
                            clip.image_png = None;
                            clip.files = paths.clone();
                            info!(files = paths.len(), "clipboard files set from controller");
                            let notify = Envelope {
                                seq,
                                body: Some(v1::envelope::Body::ClipboardFiles(
                                    v1::ClipboardFiles {
                                        files: crate::clipboard::file_entries(&paths),
                                        revision: clip_rev,
                                    },
                                )),
                            };
                            let _ = out_tx.send(encode_envelope(&notify)?).await;
                        }
                        Err(e) => warn!(error = %e, "clipboard file list write failed"),
                    }
                }
                Some(v1::envelope::Body::SystemAction(a)) => {
                    let kind = v1::system_action::Kind::try_from(a.kind).unwrap_or_default();
                    match crate::system::dispatch(kind) {
                        Ok(what) => info!(action = what, "system action"),
                        Err(msg) => {
                            warn!(%msg, "system action refused");
                            let err = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 2,
                                    message: msg,
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&err)?).await;
                        }
                    }
                }
                Some(v1::envelope::Body::ShutdownSchedule(s)) => {
                    // The host owns the timer, so this survives a disconnect.
                    match crate::schedule::set(s.minutes, s.action) {
                        Ok(state) => info!(
                            active = state.active,
                            action = crate::schedule::describe_action(state.action),
                            deadline_unix_s = state.deadline_unix_s,
                            "power timer updated"
                        ),
                        Err(msg) => {
                            warn!(%msg, "power timer refused");
                            let err = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 7,
                                    message: msg,
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&err)?).await;
                        }
                    }
                }
                // Host-to-controller report; ignore if a controller echoes it.
                Some(v1::envelope::Body::ShutdownScheduleState(_)) => {}
                Some(v1::envelope::Body::CursorOverlay(c)) => {
                    crate::cursor_blend::HIDDEN.store(c.hidden, Ordering::Relaxed);
                    info!(hidden = c.hidden, "streamed pointer");
                }
                Some(v1::envelope::Body::PrivacyScreenSet(ps)) => {
                    match crate::privacy::set_enabled_with_input(ps.enabled, ps.block_input) {
                        Ok(state) => info!(
                            enabled = state,
                            block_input = ps.enabled && ps.block_input,
                            "privacy screen"
                        ),
                        Err(e) => {
                            warn!(error = %e, "privacy screen refused");
                            let err = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 4,
                                    message: format!("privacy screen: {e}"),
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&err)?).await;
                        }
                    }
                }
                Some(v1::envelope::Body::DrawToggle(d)) => {
                    match crate::draw::set_enabled(d.enabled, cur_display) {
                        Ok(state) => {
                            info!(enabled = state, display = cur_display, "annotation overlay")
                        }
                        Err(e) => {
                            warn!(error = %e, "annotation overlay refused");
                            let err = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 5,
                                    message: format!("annotation overlay: {e}"),
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&err)?).await;
                        }
                    }
                }
                Some(v1::envelope::Body::DrawStroke(s)) => {
                    if let Err(e) = crate::draw::stroke(&s, cur_display) {
                        warn!(error = %e, "annotation stroke dropped");
                    }
                }
                Some(v1::envelope::Body::DrawClear(_)) => crate::draw::clear(),
                Some(v1::envelope::Body::MicAudio(m)) => {
                    if m.opus.is_empty() {
                        mic = None;
                        mic_failed = false;
                    } else {
                        if mic.is_none() && !mic_failed {
                            let state = match crate::mic::MicSink::start() {
                                Ok(sink) => {
                                    info!("controller microphone playing");
                                    mic = Some(sink);
                                    v1::MicState {
                                        ready: true,
                                        message: String::new(),
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "controller microphone unavailable");
                                    mic_failed = true;
                                    v1::MicState {
                                        ready: false,
                                        message: format!("{e:#}"),
                                    }
                                }
                            };
                            let msg = reply(seq, v1::envelope::Body::MicState(state));
                            let _ = out_tx.send(encode_envelope(&msg)?).await;
                        }
                        if let Some(sink) = mic.as_ref() {
                            sink.push(m.opus);
                        }
                    }
                }
                Some(v1::envelope::Body::FileList(req)) => {
                    let listing = if crate::settings::file_transfer_enabled() {
                        crate::files::list(&req.path)
                    } else {
                        v1::FileList {
                            path: req.path,
                            entries: Vec::new(),
                            error: "file transfer disabled".into(),
                        }
                    };
                    debug!(
                        path = %listing.path,
                        entries = listing.entries.len(),
                        "file listing"
                    );
                    let msg = reply(seq, v1::envelope::Body::FileList(listing));
                    let _ = out_tx.send(encode_envelope(&msg)?).await;
                }
                Some(v1::envelope::Body::FileRequest(req)) => {
                    let chunk = if crate::settings::file_transfer_enabled()
                        || crate::update::is_own_setup(&req.path)
                    {
                        crate::files::read_chunk(&req.path, req.offset, req.length)
                    } else {
                        v1::FileChunk {
                            path: req.path,
                            offset: req.offset,
                            total: 0,
                            data: Vec::new(),
                            eof: true,
                            error: "file transfer disabled".into(),
                        }
                    };
                    if !chunk.error.is_empty() {
                        warn!(path = %chunk.path, error = %chunk.error, "file read failed");
                    }
                    let msg = reply(seq, v1::envelope::Body::FileChunk(chunk));
                    let _ = out_tx.send(encode_envelope(&msg)?).await;
                }
                Some(v1::envelope::Body::FileUpload(up)) => {
                    // The updater needs to drop its installer even when the
                    // user has switched ordinary file transfer off; only the
                    // dedicated update folder is reachable this way.
                    let is_update = crate::update::is_update_path(&up.path);
                    let allowed = crate::settings::file_transfer_enabled() || is_update;
                    let result = if is_update {
                        crate::update::write_update_chunk(
                            &up.path,
                            up.offset,
                            &up.data,
                            up.truncate,
                        )
                    } else if allowed {
                        crate::files::write_chunk(&up.path, up.offset, &up.data, up.truncate)
                    } else {
                        v1::FileUpload {
                            path: up.path,
                            offset: up.offset,
                            data: Vec::new(),
                            truncate: false,
                            written: 0,
                            error: "file transfer disabled".into(),
                        }
                    };
                    if result.error.is_empty() {
                        debug!(path = %result.path, bytes = result.written, "file write");
                    } else {
                        warn!(path = %result.path, error = %result.error, "file write failed");
                    }
                    let msg = reply(seq, v1::envelope::Body::FileUpload(result));
                    let _ = out_tx.send(encode_envelope(&msg)?).await;
                }
                Some(v1::envelope::Body::UpdateApply(apply)) => {
                    // Authenticated controller only: this branch is inside the
                    // session loop, which is reached after Hello auth. It
                    // checks the folder, the extension, the hash and that the
                    // claimed version is strictly newer than this build.
                    match crate::update::validate_apply(&apply.path, &apply.version, &apply.sha256)
                    {
                        Ok(path) => {
                            info!(
                                version = %apply.version,
                                path = %path.display(),
                                "controller update accepted, launching the installer"
                            );
                            // Tell the controller first: it switches to the
                            // "updating, reconnecting" view before the
                            // installer stops this service and kills us.
                            let notice = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 410,
                                    message: "updating".into(),
                                }),
                            );
                            if let Ok(bytes) = encode_envelope(&notice) {
                                let _ = out_tx.send(bytes).await;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                            if let Err(e) = crate::update::launch_installer(&path) {
                                warn!(error = %e, "cannot launch the update installer");
                                let err = reply(
                                    seq,
                                    v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                        code: 411,
                                        message: format!("update failed: {e}"),
                                    }),
                                );
                                let _ = out_tx.send(encode_envelope(&err)?).await;
                            } else {
                                // The installer stops the service in a moment;
                                // end this session cleanly without the
                                // auto-lock/reconnect noise.
                                replaced = true;
                                conn.close(410, b"updating").await;
                                break;
                            }
                        }
                        Err(reason) => {
                            warn!(version = %apply.version, %reason, "controller update refused");
                            let err = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 412,
                                    message: format!("update refused: {reason}"),
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&err)?).await;
                        }
                    }
                }
                Some(v1::envelope::Body::TerminalOpen(t)) => {
                    match terminals.open(t.id, t.cols, t.rows, &t.shell) {
                        Ok(()) => info!(
                            id = t.id,
                            cols = t.cols,
                            rows = t.rows,
                            shell = %t.shell,
                            "terminal opened"
                        ),
                        Err(e) => {
                            warn!(id = t.id, error = %e, "terminal open failed");
                            let msg = reply(
                                seq,
                                v1::envelope::Body::TerminalClose(v1::TerminalClose {
                                    id: t.id,
                                    exit_code: -1,
                                    error: e,
                                }),
                            );
                            let _ = out_tx.send(encode_envelope(&msg)?).await;
                        }
                    }
                }
                Some(v1::envelope::Body::TerminalInput(t)) => terminals.input(t.id, &t.data),
                Some(v1::envelope::Body::TerminalResize(t)) => {
                    terminals.resize(t.id, t.cols, t.rows)
                }
                Some(v1::envelope::Body::TerminalClose(t)) => {
                    terminals.close(t.id);
                    let msg = reply(
                        seq,
                        v1::envelope::Body::TerminalClose(v1::TerminalClose {
                            id: t.id,
                            exit_code: 0,
                            error: String::new(),
                        }),
                    );
                    let _ = out_tx.send(encode_envelope(&msg)?).await;
                }
                _ => {}
            }
        }
    }

    // Never leave the host screen blanked once the session is over.
    if crate::privacy::is_enabled() {
        let _ = crate::privacy::set_enabled(false);
        info!("privacy screen released");
    }
    crate::draw::shutdown();
    crate::inject::gamepad_reset();
    // No shell outlives the controller that asked for it.
    terminals.close_all();

    if let Some(p) = pending_capture.take() {
        p.stop.store(true, Ordering::Relaxed);
    }
    if let Some(c) = capture.take() {
        c.stop.store(true, Ordering::Relaxed);
    }
    // The virtual monitor belongs to this session; never leave it attached.
    if virtual_monitor.take().is_some() {
        match crate::virtual_display::remove() {
            Ok(()) => info!("virtual display removed"),
            Err(e) => warn!(error = %e, "virtual display cleanup failed"),
        }
    }
    crate::multi::hub().leave_controller(controller_token);
    media_forward.stop().await;
    ctrl_forward.stop().await;
    drop(media_tx);
    drop(out_tx);
    // The writer waits for the link to take data, so a dead link could hold it,
    // and the auto-lock below, forever. Give it a moment, then cut the link.
    let mut writer = writer;
    if tokio::time::timeout(Duration::from_secs(2), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        conn.close(0, b"session over").await;
    }

    // Record the session and apply the auto-lock switch. A session replaced by
    // a newer controller is not a disconnect, so it does neither.
    if !replaced {
        crate::settings::record_connection(
            &client_name,
            &peer,
            std::time::SystemTime::now(),
            started.elapsed(),
        );
        if crate::settings::auto_lock_enabled() {
            match crate::system::dispatch(planetdesk_protocol::v1::system_action::Kind::Lock) {
                Ok(action) => info!(action, "auto-lock on disconnect"),
                Err(e) => warn!(error = %e, "auto-lock failed"),
            }
        }
    }
    Ok(())
}

/// A live system-audio stream, stopped by flipping the flag.
struct AudioStream {
    stop: Arc<AtomicBool>,
    format: crate::audio::AudioFormat,
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Messages waiting in a bounded channel.
fn queued<T>(tx: &mpsc::Sender<T>) -> usize {
    tx.max_capacity() - tx.capacity()
}

/// Starts loopback capture and forwards KIND_AUDIO frames.
///
/// Payload layout: `[u32 rate][u16 channels][u16 flags][payload...]`. With
/// `use_opus` the payload is 48 kHz stereo Opus; otherwise it stays the raw
/// interleaved i16 PCM old controllers understand.
fn start_audio(out_tx: mpsc::Sender<bytes::BytesMut>, use_opus: bool) -> Result<AudioStream> {
    let (pcm_tx, pcm_rx) = sync_channel::<Vec<i16>>(16);
    let stop = Arc::new(AtomicBool::new(false));
    let format = crate::audio::start(pcm_tx, stop.clone())?;

    let out = out_tx.clone();
    std::thread::Builder::new()
        .name("pd-audio-tx".into())
        .spawn(move || {
            let mut encoder = if use_opus {
                match audio_opus::AudioEncoder::new(format.sample_rate, format.channels) {
                    Ok(encoder) => Some(encoder),
                    Err(e) => {
                        // A new controller can still fall back to PCM because
                        // the flags field stays zero.
                        warn!(error = %e, "opus encoder unavailable, sending PCM");
                        None
                    }
                }
            } else {
                None
            };

            let send = |rate: u32, channels: u16, flags: u16, payload: &[u8]| {
                let frame = planetdesk_core::frame::encode_audio(rate, channels, flags, payload);
                // Session is gone or congested; audio is disposable. It shares
                // the queue with video, so it stays under the depth at which
                // the encoder skips frames, or sound would starve the picture.
                if queued(&out) < 3 {
                    let _ = out.try_send(frame);
                }
            };

            while let Ok(pcm) = pcm_rx.recv() {
                crate::privacy::speakers::note_level(&pcm);
                let mut encoded = false;
                if let Some(active) = encoder.as_mut() {
                    match active.push(&pcm) {
                        Ok(packets) => {
                            encoded = true;
                            for packet in packets {
                                send(
                                    audio_opus::SAMPLE_RATE,
                                    audio_opus::CHANNELS as u16,
                                    planetdesk_core::frame::AUDIO_FLAG_OPUS,
                                    &packet,
                                );
                            }
                        }
                        Err(e) => {
                            warn!(error = %e, "opus encode failed, sending PCM");
                        }
                    }
                }
                if !encoded {
                    encoder = None;
                    send_pcm(&send, &format, &pcm);
                }
            }
        })?;

    Ok(AudioStream { stop, format })
}

fn send_pcm(send: &impl Fn(u32, u16, u16, &[u8]), format: &crate::audio::AudioFormat, pcm: &[i16]) {
    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for sample in pcm {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    send(format.sample_rate, format.channels, 0, &bytes);
}

/// Reads frames until the first control envelope, which must be a Hello.
/// Bytes after it stay in `buf` for the session loop.
async fn read_hello(
    recv: &mut SessionRecv,
    buf: &mut bytes::BytesMut,
    chunk: &mut [u8],
) -> Result<v1::Hello> {
    loop {
        while let Some((kind, body)) = decode_frame(buf)? {
            if kind != planetdesk_core::frame::KIND_CONTROL {
                continue;
            }
            let env: Envelope = prost::Message::decode(body)?;
            return match env.body {
                Some(v1::envelope::Body::Hello(hello)) => Ok(hello),
                _ => Err(anyhow::anyhow!("controller spoke before saying hello")),
            };
        }
        // A hello is tiny; a peer that streams megabytes first is not a client.
        if buf.len() > 64 * 1024 {
            anyhow::bail!("oversized hello");
        }
        match recv.read(chunk).await? {
            Some(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => anyhow::bail!("controller left before saying hello"),
        }
    }
}

fn reply(seq: u64, body: v1::envelope::Body) -> Envelope {
    Envelope {
        seq,
        body: Some(body),
    }
}

fn schedule_state(state: crate::schedule::State) -> v1::ShutdownScheduleState {
    v1::ShutdownScheduleState {
        deadline_unix_s: state.deadline_unix_s,
        action: state.action,
        active: state.active,
    }
}

fn capture_state(
    cfg: &SessionConfig,
    capture: Option<&CaptureSession>,
    active: bool,
    fps: u32,
    codec: VideoCodec,
    display_index: u32,
    display_name: Option<&str>,
    virtual_active: bool,
    virtual_supported: bool,
    virtual_error: &str,
    window_status: &str,
) -> v1::envelope::Body {
    let displays = crate::capture::list_displays();
    // Enumeration order is not stable when a monitor is attached (the virtual
    // display does exactly that), so the index that names the captured monitor
    // can move under us. Report the index of the device we are actually
    // streaming, otherwise the controller labels the previous monitor.
    let display_index = display_index_by_name(&displays, display_name, display_index);
    v1::envelope::Body::CaptureState(v1::CaptureState {
        active,
        width: capture.map(|c| c.width).unwrap_or(cfg.width),
        height: capture.map(|c| c.height).unwrap_or(cfg.height),
        fps,
        codec: codec.as_str().to_string(),
        displays: displays
            .iter()
            .map(|d| {
                let virtual_display = crate::virtual_display::is_virtual_device(&d.name)
                    || crate::virtual_display::is_virtual_device(&d.device_name);
                v1::DisplayInfo {
                    index: d.index,
                    name: d.name.clone(),
                    x: 0,
                    y: 0,
                    width: d.width,
                    height: d.height,
                    refresh_hz: d.max_fps,
                    primary: d.primary,
                    device_name: d.device_name.clone(),
                    virtual_display,
                }
            })
            .collect(),
        display_index,
        virtual_display_active: virtual_active,
        virtual_display_supported: virtual_supported,
        virtual_display_error: virtual_error.to_string(),
        window_id: capture.map_or(0, |c| c.window_id),
        window_status: window_status.to_string(),
    })
}

/// Index of the display with `name` in the current enumeration, falling back to
/// `fallback` when there is no device name (synthetic display) or it vanished.
fn display_index_by_name(
    displays: &[crate::capture::Display],
    name: Option<&str>,
    fallback: u32,
) -> u32 {
    name.and_then(|name| {
        displays
            .iter()
            .find(|d| d.device_name.eq_ignore_ascii_case(name))
            .map(|d| d.index)
    })
    .unwrap_or(fallback)
}

/// Frames above the monitor's refresh only cost bandwidth, so the host caps a
/// controller's request at the refresh rate of the display being captured.
fn clamp_fps(requested: u32, display_index: u32, device_name: Option<&str>) -> u32 {
    let displays = crate::capture::list_displays();
    // A physical index is a DXGI output index, which need not match the
    // monitor enumeration order, so resolve it to the output's device name.
    #[cfg(windows)]
    let dxgi_name = device_name
        .is_none()
        .then(|| crate::capture_dxgi::output_device_name(display_index))
        .flatten();
    #[cfg(not(windows))]
    let dxgi_name: Option<String> = None;
    let display = device_name
        .or(dxgi_name.as_deref())
        .and_then(|name| {
            displays
                .iter()
                .find(|d| d.device_name.eq_ignore_ascii_case(name))
        })
        .or_else(|| displays.iter().find(|d| d.index == display_index));
    let max = display.map(|d| d.max_fps).unwrap_or(144);
    SessionConfig::clamp_fps(requested).min(max.max(1))
}

/// Finds the capture target for a display index.
///
/// Physical displays use the historical index mapping, which is what DXGI
/// output order has always matched for the desktop. Only a virtual monitor is
/// resolved by its Windows device name, because adding one renumbers outputs.
fn display_target(display_index: u32) -> (Option<String>, u32) {
    let displays = crate::capture::list_displays();
    match displays.into_iter().find(|d| d.index == display_index) {
        Some(d) => (capture_name_for(&d), d.max_fps),
        None => (None, 144),
    }
}

/// Windows device name used to resolve the capture target, when one exists.
///
/// Every display is resolved by name, not just the virtual one: the app picks
/// from `list_displays()` order, and DXGI output order is not guaranteed to
/// match it once a virtual monitor is attached. Index-addressing a physical
/// panel after that can duplicate a different monitor than the one the person
/// selected.
fn capture_name_for(display: &crate::capture::Display) -> Option<String> {
    (!display.device_name.is_empty()).then(|| display.device_name.clone())
}

#[cfg(test)]
mod stop_mirror_tests {
    use super::mirror_stop;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn wait_until(flag: &AtomicBool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if flag.load(Ordering::Relaxed) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_session_stop_reaches_the_gpu_attempt() {
        let (session, gpu) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        mirror_stop(session.clone(), gpu.clone());
        session.store(true, Ordering::Relaxed);
        assert!(wait_until(&gpu));
    }

    /// Regression: a failed zero-copy start (no hardware encoder) tripped the
    /// session stop, so the CPU fallback started already cancelled.
    #[test]
    fn a_failed_gpu_attempt_does_not_stop_the_session() {
        let (session, gpu) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        mirror_stop(session.clone(), gpu.clone());
        gpu.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!session.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod input_freshness_tests {
    use super::input_is_fresh;
    use std::collections::HashMap;

    #[test]
    fn first_state_applies() {
        let mut last = HashMap::new();
        assert!(input_is_fresh(&mut last, 0, 5));
        assert_eq!(last.get(&0), Some(&5));
    }

    #[test]
    fn duplicate_is_dropped() {
        let mut last = HashMap::new();
        assert!(input_is_fresh(&mut last, 0, 5));
        assert!(!input_is_fresh(&mut last, 0, 5));
        assert_eq!(last.get(&0), Some(&5));
    }

    #[test]
    fn older_state_is_dropped() {
        let mut last = HashMap::new();
        assert!(input_is_fresh(&mut last, 0, 7));
        assert!(!input_is_fresh(&mut last, 0, 6));
        assert_eq!(last.get(&0), Some(&7));
    }

    #[test]
    fn unsequenced_always_applies_without_recording() {
        let mut last = HashMap::new();
        assert!(input_is_fresh(&mut last, 0, 0));
        assert!(input_is_fresh(&mut last, 0, 0));
        assert!(last.is_empty());
        // A real sequence after unsequenced states still applies.
        assert!(input_is_fresh(&mut last, 0, 1));
        assert_eq!(last.get(&0), Some(&1));
    }

    #[test]
    fn pad_indexes_are_tracked_separately() {
        let mut last = HashMap::new();
        assert!(input_is_fresh(&mut last, 0, 9));
        // A lower sequence on pad 1 is fresh for that pad.
        assert!(input_is_fresh(&mut last, 1, 1));
        assert!(!input_is_fresh(&mut last, 0, 8));
        assert_eq!(last.get(&0), Some(&9));
        assert_eq!(last.get(&1), Some(&1));
    }
}

#[cfg(test)]
mod display_target_tests {
    use super::{capture_name_for, display_index_by_name};
    use crate::capture::Display;

    fn display(name: &str, device_name: &str) -> Display {
        Display {
            index: 0,
            name: name.to_string(),
            device_name: device_name.to_string(),
            width: 1920,
            height: 1080,
            primary: true,
            max_fps: 60,
        }
    }

    #[test]
    fn physical_display_is_addressed_by_name() {
        let d = display("Generic PnP Monitor", r"\\.\DISPLAY2");
        assert_eq!(capture_name_for(&d).as_deref(), Some(r"\\.\DISPLAY2"));
    }

    #[test]
    fn virtual_display_uses_device_name() {
        let d = display("Virtual Display", r"\\.\DISPLAY3");
        assert_eq!(capture_name_for(&d).as_deref(), Some(r"\\.\DISPLAY3"));
    }

    #[test]
    fn display_without_a_device_name_falls_back_to_the_index() {
        let d = display("synthetic", "");
        assert_eq!(capture_name_for(&d), None);
    }

    /// A virtual monitor attaching renumbers the enumeration, so the index the
    /// host reports must follow the device it is streaming, not the old number.
    #[test]
    fn reported_index_follows_the_captured_device_name() {
        let mut virtual_display = display("Virtual Display", r"\\.\DISPLAY1");
        virtual_display.index = 0;
        let mut real_display = display("Generic PnP Monitor", r"\\.\DISPLAY2");
        real_display.index = 1;
        let displays = vec![virtual_display, real_display];

        assert_eq!(
            display_index_by_name(&displays, Some(r"\\.\DISPLAY2"), 0),
            1
        );
        assert_eq!(
            display_index_by_name(&displays, Some(r"\\.\DISPLAY1"), 1),
            0
        );
    }

    #[test]
    fn reported_index_falls_back_when_the_name_is_unknown() {
        let displays = vec![display("Generic PnP Monitor", r"\\.\DISPLAY2")];
        assert_eq!(display_index_by_name(&displays, None, 3), 3);
        assert_eq!(
            display_index_by_name(&displays, Some(r"\\.\DISPLAY9"), 3),
            3
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_video(
    window_id: u32,
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    bitrate_bps: u32,
    codec: VideoCodec,
    out_tx: mpsc::Sender<bytes::BytesMut>,
    stop: Arc<AtomicBool>,
) -> Result<CaptureSession> {
    // Zero-copy first: DXGI duplication into the hardware encoder on the same
    // D3D11 device. This is the path that holds 144 fps and above.
    // It runs on its own stop flag: a failed attempt trips that flag (to tear
    // down its capture thread) and must not cancel the CPU fallback below.
    #[cfg(windows)]
    {
        let gpu_stop = Arc::new(AtomicBool::new(false));
        mirror_stop(stop.clone(), gpu_stop.clone());
        match start_video_gpu(
            window_id,
            display_index,
            device_name.clone(),
            fps,
            bitrate_bps,
            codec,
            out_tx.clone(),
            gpu_stop.clone(),
        )
        .await
        {
            Ok(session) => return Ok(session),
            Err(e) => {
                gpu_stop.store(true, Ordering::Relaxed);
                // The CPU path only knows whole displays.
                if window_id != 0 || stop.load(Ordering::Relaxed) {
                    return Err(e);
                }
                warn!(error = %format!("{e:#}"), "zero-copy capture unavailable, falling back to CPU capture")
            }
        }
    }
    start_video_cpu(
        display_index,
        device_name,
        fps,
        bitrate_bps,
        codec,
        out_tx,
        stop,
    )
    .await
}

const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(12);

/// Forwards a stop from `from` to `to` until `to` is stopped by itself.
fn mirror_stop(from: Arc<AtomicBool>, to: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("pd-stop-mirror".into())
        .spawn(move || loop {
            if to.load(Ordering::Relaxed) {
                return;
            }
            if from.load(Ordering::Relaxed) {
                to.store(true, Ordering::Relaxed);
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        });
}

fn wait_for_codec<T>(
    init_rx: &std::sync::mpsc::Receiver<T>,
    stop: &AtomicBool,
    timeout: Duration,
) -> Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(anyhow!("capture cancelled"));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(anyhow!(
                "encoder init did not report a codec: timed out after {}s",
                timeout.as_secs()
            ));
        }
        let wait = (deadline - now).min(Duration::from_millis(250));
        match init_rx.recv_timeout(wait) {
            Ok(codec) => return Ok(codec),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(anyhow!(
                    "encoder init did not report a codec: channel closed"
                ))
            }
        }
    }
}

/// Rolling per-stage latency samples for the zero-copy video loop. Logs the
/// median about every two seconds; capped so a long session stays bounded.
struct StageStats {
    name: &'static str,
    samples: VecDeque<u32>,
    last_log: Instant,
}

impl StageStats {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            samples: VecDeque::with_capacity(128),
            last_log: Instant::now(),
        }
    }

    fn record_us(&mut self, us: u64) {
        if self.samples.len() >= 128 {
            self.samples.pop_front();
        }
        self.samples.push_back(us.min(u32::MAX as u64) as u32);
    }

    fn log_if_due(&mut self) {
        if self.last_log.elapsed() < Duration::from_secs(2) || self.samples.is_empty() {
            return;
        }
        let mut sorted: Vec<u32> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let median = sorted[sorted.len() / 2];
        info!(
            stage = self.name,
            median_ms = median as f64 / 1000.0,
            samples = sorted.len(),
            "host video latency"
        );
        self.last_log = Instant::now();
    }
}

/// Fits the encoder bitrate to the link. Skipping frames alone keeps a slow link
/// alive but at a few big frames per second, each seconds old on arrival.
struct RateControl {
    target_bps: u32,
    current_bps: u32,
    window_start: Instant,
    sent: u32,
    skipped: u32,
    clean_windows: u32,
    /// Bitrate in use when the link last started to fall behind.
    failed_bps: u32,
    /// Between the first cut of a congestion episode and the next raise.
    cutting: bool,
    /// The previous window skipped frames too.
    stalled: bool,
}

impl RateControl {
    const FLOOR_BPS: u32 = 500_000;
    const WINDOW: Duration = Duration::from_millis(1000);

    fn new(target_bps: u32, now: Instant) -> Self {
        Self {
            target_bps,
            current_bps: target_bps,
            window_start: now,
            sent: 0,
            skipped: 0,
            clean_windows: 0,
            failed_bps: target_bps,
            cutting: false,
            stalled: false,
        }
    }

    /// Counts one frame and returns a new bitrate when the encoder should change.
    fn frame(&mut self, skipped: bool, now: Instant) -> Option<u32> {
        if skipped {
            self.skipped += 1;
        } else {
            self.sent += 1;
        }
        if now.duration_since(self.window_start) < Self::WINDOW {
            return None;
        }
        let (sent, skipped) = (self.sent, self.skipped);
        self.window_start = now;
        self.sent = 0;
        self.skipped = 0;
        let floor = Self::FLOOR_BPS.min(self.target_bps);
        let behind = skipped * 10 > sent + skipped;
        let stalled_before = std::mem::replace(&mut self.stalled, behind);
        let next = if behind {
            self.clean_windows = 0;
            // Wi-Fi pauses for 100-300 ms at any bitrate. One such window is
            // not congestion: cutting for it only blurs the picture. A link
            // that is too slow skips most frames or keeps skipping, and above
            // the rate that failed before the bitrate is the likely cause.
            if !stalled_before
                && self.current_bps <= self.failed_bps
                && skipped * 5 < (sent + skipped) * 2
            {
                return None;
            }
            // Later cuts of the same episode only drain the queue, they say
            // nothing about what the link can carry.
            if !self.cutting {
                self.cutting = true;
                self.failed_bps = self.current_bps;
            }
            // The share that got through says how far off the bitrate is.
            let share = (sent as f64 / (sent + skipped) as f64).clamp(0.4, 0.8);
            ((self.current_bps as f64 * share) as u32).max(floor)
        } else if skipped == 0 {
            self.clean_windows += 1;
            // Climb fast while well below the rate that failed, so a short
            // stall does not blur the picture for minutes. Near it climb
            // slowly: overshooting refills the queue with old picture.
            let safe = self.failed_bps / 5 * 4;
            let fast = self.current_bps < safe;
            // Clean well above the rate that failed: the link got better (new
            // Wi-Fi band, closer to the router), so that rate says nothing now.
            let better = self.current_bps > self.failed_bps / 10 * 11;
            if self.clean_windows < if fast || better { 2 } else { 5 } {
                return None;
            }
            self.clean_windows = 0;
            self.cutting = false;
            let next = if fast {
                (self.current_bps / 2 * 3).min(safe)
            } else if self.current_bps / 3 * 2 > self.failed_bps {
                self.current_bps / 2 * 3
            } else if better {
                self.current_bps / 4 * 5
            } else {
                self.current_bps / 100 * 115
            };
            next.min(self.target_bps)
        } else {
            self.clean_windows = 0;
            return None;
        };
        if next == self.current_bps {
            return None;
        }
        self.current_bps = next;
        Some(next)
    }
}

#[cfg(test)]
mod rate_control_tests {
    use super::*;

    /// Feeds `secs` one-second windows of 60 frames, `skip` of them skipped.
    fn run(rc: &mut RateControl, now: &mut Instant, secs: u32, skip: u32) {
        for _ in 0..secs {
            for i in 0..60 {
                *now += Duration::from_micros(16_800);
                rc.frame(i < skip, *now);
            }
        }
    }

    #[test]
    fn a_congested_link_lowers_the_bitrate_to_the_floor_only() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(8_100_000, now);
        run(&mut rc, &mut now, 4, 50);
        assert!(rc.current_bps < 1_000_000, "{}", rc.current_bps);
        run(&mut rc, &mut now, 20, 50);
        assert_eq!(rc.current_bps, RateControl::FLOOR_BPS);
    }

    #[test]
    fn a_good_link_keeps_and_recovers_the_target() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(8_100_000, now);
        run(&mut rc, &mut now, 30, 0);
        assert_eq!(rc.current_bps, 8_100_000);
        run(&mut rc, &mut now, 2, 50);
        assert!(rc.current_bps < 4_000_000);
        run(&mut rc, &mut now, 120, 0);
        assert_eq!(rc.current_bps, 8_100_000);
    }

    #[test]
    fn a_short_stall_recovers_within_half_a_minute() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(8_100_000, now);
        run(&mut rc, &mut now, 6, 50);
        assert_eq!(rc.current_bps, RateControl::FLOOR_BPS);
        run(&mut rc, &mut now, 30, 0);
        assert_eq!(rc.current_bps, 8_100_000);
    }

    /// A link that really carries only 2 Mbps must not be flooded again and
    /// again by the fast climb.
    #[test]
    fn a_slow_link_is_rarely_overshot() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(8_100_000, now);
        run(&mut rc, &mut now, 6, 50);
        let (mut over, mut worst) = (0, 0);
        for sec in 0..120 {
            let too_fast = rc.current_bps > 2_000_000;
            if sec >= 20 {
                over += u32::from(too_fast);
                worst = worst.max(rc.current_bps);
            }
            run(&mut rc, &mut now, 1, if too_fast { 20 } else { 0 });
        }
        assert!(over <= 15, "{over} s of 100 above the link rate");
        assert!(worst < 2_600_000, "{worst}");
    }

    /// A dip while the bitrate is still low must not hold it down once the
    /// link is good again.
    #[test]
    fn a_link_that_gets_better_is_used_again_soon() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(8_100_000, now);
        run(&mut rc, &mut now, 6, 50);
        while rc.current_bps < 2_000_000 {
            run(&mut rc, &mut now, 1, 0);
        }
        run(&mut rc, &mut now, 3, 50);
        let mut secs = 0;
        while rc.current_bps < 8_100_000 && secs < 300 {
            run(&mut rc, &mut now, 1, 0);
            secs += 1;
        }
        println!("back at the target after {secs} s");
        assert!(secs <= 40, "{secs} s");
    }

    /// Wi-Fi jitter: a 250 ms pause every third second, at any bitrate.
    #[test]
    fn isolated_wifi_pauses_do_not_lower_the_bitrate() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(8_100_000, now);
        for _ in 0..30 {
            run(&mut rc, &mut now, 1, 15);
            run(&mut rc, &mut now, 2, 0);
        }
        assert_eq!(rc.current_bps, 8_100_000);
    }

    /// 90 s of 60 fps video through the real bitrate and window rules over a
    /// simulated link, 1 ms at a time. `link` gives the kbps at a time in ms,
    /// `loss` the share of packets lost at random and sent again, `buffer_ms`
    /// the queue the link holds before it drops packets.
    /// Returns the kbps delivered and the median and 95th percentile age in ms
    /// of a frame once it and all before it arrived, and the share of packets
    /// lost, from second 30 on.
    fn stream(
        base_ms: u64,
        target_bps: u32,
        loss: f64,
        buffer_ms: f64,
        link: impl Fn(u64) -> f64,
    ) -> (f64, u64, u64, f64) {
        use std::collections::{BTreeSet, VecDeque};
        const PACKET: f64 = 1200.0;
        let start = Instant::now();
        let mut rc = RateControl::new(target_bps, start);
        let mut window = crate::link_window::SendWindow::new(base_ms as f64);
        let mut limit = window.update(base_ms as f64, 0) as f64;
        let at_ms = |t: u64| start + Duration::from_millis(t);
        let mut congestion = planetdesk_core::congestion::VideoCongestion::new(start, 1200);
        // Frames not yet handed to the link: bytes left and birth time.
        let mut frames: VecDeque<(f64, u64)> = VecDeque::new();
        // Lost packets to send again: bytes, number.
        let mut again: VecDeque<(f64, u64)> = VecDeque::new();
        // Packets on the link: bytes, sent at, number, dropped by a full buffer.
        let mut wire: VecDeque<(f64, u64, u64, bool)> = VecDeque::new();
        let (mut queued, mut arrived, mut gone) = (0.0, 0u64, 0u64);
        // Packets past the link: news due at, bytes, sent at, number, lost.
        let mut news: VecDeque<(u64, f64, u64, u64, bool)> = VecDeque::new();
        // Last packet and birth time of each frame not yet complete.
        let mut ends: VecDeque<(u64, u64)> = VecDeque::new();
        // Arrived out of order, and the first number still missing.
        let (mut early, mut missing, mut numbered) = (BTreeSet::new(), 0u64, 0u64);
        // Not yet acknowledged, and of those the ones not known to be lost.
        let (mut unacked, mut in_flight) = (0.0, 0.0);
        let (mut credit, mut sent_tick) = (0.0f64, 0.0);
        let mut srtt = base_ms as f64;
        let mut cwnd_limited = false;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let (mut bytes, mut ages) = (0.0, Vec::new());
        let (mut next_frame, mut count) = (0, 0u64);
        for t in 0..90_000u64 {
            if t >= next_frame {
                count += 1;
                next_frame = count * 1000 / 60;
                let skip = frames.len() > 1;
                rc.frame(skip, start + Duration::from_millis(t));
                if !skip {
                    frames.push_back((rc.current_bps as f64 / 8.0 / 60.0, t));
                }
            }
            while news.front().is_some_and(|n| n.0 <= t) {
                let (_, size, sent, number, lost) = news.pop_front().unwrap();
                in_flight -= size;
                if lost {
                    congestion.lost(at_ms(t), size as u64, false);
                    again.push_back((size, number));
                } else {
                    unacked -= size;
                    srtt += ((t - sent) as f64 - srtt) / 8.0;
                    congestion.acked(at_ms(t), at_ms(sent), size as u64, !cwnd_limited);
                }
            }
            loop {
                cwnd_limited = in_flight + PACKET > congestion.bytes() as f64;
                if cwnd_limited {
                    break;
                }
                let (size, number) = if let Some(packet) = again.pop_front() {
                    packet
                } else {
                    let Some((left, born)) = frames.front_mut() else {
                        break;
                    };
                    if unacked + PACKET > limit {
                        break;
                    }
                    let size = left.min(PACKET);
                    *left -= size;
                    let number = numbered;
                    numbered += 1;
                    unacked += size;
                    if *left <= 0.0 {
                        ends.push_back((number, *born));
                        frames.pop_front();
                    }
                    (size, number)
                };
                let full = buffer_ms.is_finite()
                    && queued + size > (link(t) / 8.0 * buffer_ms).max(4.0 * PACKET);
                if !full {
                    queued += size;
                }
                wire.push_back((size, t, number, full));
                in_flight += size;
                sent_tick += size;
            }
            credit += link(t) / 8.0;
            while wire.front().is_some_and(|p| p.3 || p.0 <= credit) {
                let (size, sent, number, full) = wire.pop_front().unwrap();
                if !full {
                    credit -= size;
                    queued -= size;
                }
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let lost = full || ((seed >> 11) as f64 / (1u64 << 53) as f64) < loss;
                if t >= 30_000 {
                    arrived += u64::from(!lost);
                    gone += u64::from(lost);
                }
                news.push_back((t + base_ms, size, sent, number, lost));
                if lost {
                    continue;
                }
                early.insert(number);
                while early.remove(&missing) {
                    missing += 1;
                }
                if t >= 30_000 {
                    bytes += size;
                }
                while ends.front().is_some_and(|e| e.0 < missing) {
                    let (_, born) = ends.pop_front().unwrap();
                    if t >= 30_000 {
                        ages.push(t + base_ms / 2 - born);
                    }
                }
            }
            if wire.is_empty() {
                credit = 0.0;
            }
            if t % 50 == 0 {
                limit = window.update(srtt, sent_tick as u64) as f64;
                sent_tick = 0.0;
            }
        }
        ages.sort_unstable();
        let at = |p: usize| ages[ages.len() * p / 100];
        let lost = gone as f64 / (gone + arrived).max(1) as f64;
        (bytes * 8.0 / 60_000.0, at(50), at(95), lost)
    }

    /// Random loss on a link with room to spare must not blur the picture.
    #[test]
    fn random_loss_does_not_lower_the_bitrate() {
        let mut bad = Vec::new();
        for (name, base, target, kbps) in [
            ("5 GHz Wi-Fi", 3, 30_000, 200_000.0),
            ("2.4 GHz Wi-Fi", 15, 8_100, 30_000.0),
            ("fiber", 20, 20_000, 100_000.0),
            ("4G", 50, 8_100, 20_000.0),
            ("other continent", 150, 20_000, 100_000.0),
        ] {
            for loss in [0.001, 0.005, 0.01, 0.02, 0.05] {
                let (got, mid, high, _) = stream(base, target * 1000, loss, 1000.0, |_| kbps);
                let line = format!(
                    "{name} {:.1}% loss: {got:.0} of {target} kbps, age {mid} ms, p95 {high} ms",
                    loss * 100.0
                );
                println!("{line}");
                if got < target as f64 * 0.8 || mid > base * 2 + 50 {
                    bad.push(line);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// Routers with little memory drop packets before any delay shows. Those
    /// losses are ours: the link must not be flooded.
    #[test]
    fn a_full_link_with_a_small_buffer_is_not_flooded() {
        let mut bad = Vec::new();
        for (name, base, target, kbps) in [
            ("2 Mbps", 40, 8_100, 2_000.0),
            ("5 Mbps", 20, 20_000, 5_000.0),
            ("10 Mbps", 50, 30_000, 10_000.0),
            ("5 Mbps far away", 150, 20_000, 5_000.0),
        ] {
            for buffer_ms in [15.0, 30.0, 60.0] {
                let (got, mid, high, lost) = stream(base, target * 1000, 0.0, buffer_ms, |_| kbps);
                let line = format!(
                    "{name}, {buffer_ms} ms buffer: {got:.0} kbps, age {mid} ms, p95 {high} ms, {:.1}% lost",
                    lost * 100.0
                );
                println!("{line}");
                if got < kbps * 0.7 || lost > 0.05 {
                    bad.push(line);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
    /// Both rules together on links unlike the one they were tuned on.
    #[test]
    fn video_suits_many_kinds_of_links() {
        type Link = Box<dyn Fn(u64) -> f64>;
        fn pausing(kbps: f64, every: u64, length: u64) -> Link {
            Box::new(move |t| if t % every < length { 0.0 } else { kbps })
        }
        // name, round trip ms, target kbps, lowest kbps wanted, link
        let links: Vec<(&str, u64, u32, f64, Link)> = vec![
            ("wired LAN", 1, 30_000, 29_000.0, pausing(900_000.0, 1, 0)),
            ("5 GHz Wi-Fi", 3, 30_000, 29_000.0, pausing(200_000.0, 1, 0)),
            (
                "jittery Wi-Fi",
                15,
                8_100,
                5_000.0,
                pausing(11_000.0, 3000, 250),
            ),
            (
                "very jittery Wi-Fi",
                15,
                8_100,
                4_000.0,
                pausing(11_000.0, 1000, 150),
            ),
            ("fiber", 20, 20_000, 19_000.0, pausing(100_000.0, 1, 0)),
            (
                "other continent",
                150,
                20_000,
                19_000.0,
                pausing(100_000.0, 1, 0),
            ),
            ("4G", 50, 8_100, 5_000.0, pausing(20_000.0, 3000, 200)),
            ("weak 4G", 80, 8_100, 1_500.0, pausing(3_000.0, 3000, 200)),
            ("ADSL upload", 35, 8_100, 500.0, pausing(1_000.0, 1, 0)),
            ("satellite", 600, 8_100, 7_500.0, pausing(20_000.0, 1, 0)),
            (
                "drop from 50 to 4 Mbps",
                20,
                20_000,
                2_500.0,
                Box::new(|t| if t < 40_000 { 50_000.0 } else { 4_000.0 }),
            ),
            (
                "recovery from 1 to 50 Mbps",
                20,
                8_100,
                6_000.0,
                Box::new(|t| if t < 30_000 { 1_000.0 } else { 50_000.0 }),
            ),
        ];
        let mut bad = Vec::new();
        for (name, base, target, want, link) in links {
            let (kbps, mid, high, _) = stream(base, target * 1000, 0.0, f64::INFINITY, link);
            let line = format!("{name}: {kbps:.0} kbps, frame age {mid} ms, p95 {high} ms");
            println!("{line}");
            if kbps < want || mid > base / 2 + 150 {
                bad.push(line);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn a_target_below_the_floor_is_never_raised() {
        let mut now = Instant::now();
        let mut rc = RateControl::new(300_000, now);
        run(&mut rc, &mut now, 5, 50);
        assert_eq!(rc.current_bps, 300_000);
    }
}

/// A built hardware encoder kept between sessions, with the device it is bound
/// to. On an AMD laptop building the vendor MFT took 5.3 s and its first
/// encodes ~700 ms each, so the first picture landed ~8 s after connect.
/// Reusing a warm one (parked by the last session, or built at host start by
/// [`prewarm_encoder`]) skips all of that.
#[cfg(windows)]
struct ParkedEncoder {
    key: ParkKey,
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    enc: crate::encode::VideoEncoder,
}

/// What a parked encoder must match to be reused. Bitrate is not part of it:
/// it is retargeted on the running encoder.
#[cfg(windows)]
#[derive(Clone, PartialEq, Debug)]
struct ParkKey {
    device_name: Option<String>,
    output_index: u32,
    width: u32,
    height: u32,
    codec: VideoCodec,
    fps: u32,
}

// SAFETY: the D3D11 device is multithread-protected and Media Foundation
// encoder transforms are free-threaded COM objects. A parked encoder is only
// used by one thread at a time: it moves in and out of the mutex whole.
#[cfg(windows)]
unsafe impl Send for ParkedEncoder {}

#[cfg(windows)]
static PARKED_ENCODER: std::sync::Mutex<Option<ParkedEncoder>> = std::sync::Mutex::new(None);

/// Takes the parked encoder when it was built for this output.
#[cfg(windows)]
fn take_parked(device_name: Option<&str>, output_index: u32) -> Option<ParkedEncoder> {
    let mut slot = PARKED_ENCODER.lock().ok()?;
    let fits = slot.as_ref().is_some_and(|p| match device_name {
        Some(name) if !name.is_empty() => p.key.device_name.as_deref() == Some(name),
        _ => p.key.device_name.is_none() && p.key.output_index == output_index,
    });
    fits.then(|| slot.take()).flatten()
}

#[cfg(windows)]
fn create_capture_device(
    device_name: Option<&str>,
    display_index: u32,
) -> Result<(windows::Win32::Graphics::Direct3D11::ID3D11Device, u32)> {
    Ok(match device_name {
        Some(name) if !name.is_empty() => {
            let target = crate::capture_dxgi::find_output_by_device_name(name)?
                .ok_or_else(|| anyhow!("DXGI output {name} is not available"))?;
            let (device, _) = crate::capture_dxgi::create_device_for_output(target)?;
            (device, target.output_index)
        }
        _ => (crate::capture_dxgi::create_device()?.0, display_index),
    })
}

/// Builds the encoder for the main display in the background at host start,
/// with the session defaults, so the first controller finds it warm.
#[cfg(windows)]
pub fn prewarm_encoder(fps: u32, bitrate_kbps: u32, codec: &str) {
    let codec = VideoCodec::parse(codec);
    let _ = std::thread::Builder::new()
        .name("pd-encoder-prewarm".into())
        .spawn(move || {
            let started = Instant::now();
            let result = (|| -> Result<ParkedEncoder> {
                let primary = crate::capture::list_displays()
                    .into_iter()
                    .find(|d| d.primary)
                    .ok_or_else(|| anyhow!("no primary display"))?;
                let device_name = capture_name_for(&primary);
                let fps = clamp_fps(fps, primary.index, device_name.as_deref());
                let (device, output_index) =
                    create_capture_device(device_name.as_deref(), primary.index)?;
                // Duplication must open on a thread attached to the input
                // desktop; a throwaway thread keeps this one clean.
                let (dev, name) = (device.clone(), device_name.clone());
                let (width, height) = std::thread::spawn(move || {
                    crate::desktop::attach_input_desktop();
                    crate::capture_dxgi::Duplicator::open(&dev, name.as_deref(), output_index)
                        .map(|d| d.size())
                })
                .join()
                .map_err(|_| anyhow!("duplication probe panicked"))??;
                let enc = crate::encode::VideoEncoder::new_shared_with_codec(
                    &device,
                    width,
                    height,
                    bitrate_kbps * 1000,
                    fps,
                    codec,
                )?;
                Ok(ParkedEncoder {
                    key: ParkKey {
                        device_name,
                        output_index,
                        width,
                        height,
                        codec: enc.codec(),
                        fps,
                    },
                    device,
                    enc,
                })
            })();
            match result {
                Ok(parked) => {
                    info!(
                        encoder = %parked.enc.describe(),
                        ms = started.elapsed().as_millis() as u64,
                        "encoder prewarmed"
                    );
                    if let Ok(mut slot) = PARKED_ENCODER.lock() {
                        // A session that parked its own meanwhile wins.
                        if slot.is_none() {
                            *slot = Some(parked);
                        }
                    }
                }
                Err(e) => info!(error = %e, "encoder prewarm skipped"),
            }
        });
}

/// DXGI duplication straight into the hardware encoder, no CPU round trip.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
async fn start_video_gpu(
    window_id: u32,
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    bitrate_bps: u32,
    codec: VideoCodec,
    out_tx: mpsc::Sender<bytes::BytesMut>,
    stop: Arc<AtomicBool>,
) -> Result<CaptureSession> {
    // Resolve the output by its Windows device name when we have one: adding a
    // virtual monitor renumbers every output, so index alone is not stable.
    // A parked encoder brings its device: the encoder is bound to it.
    // Windows come in any size, so their encoders are never parked.
    let mut parked = match window_id {
        0 => take_parked(device_name.as_deref(), display_index),
        _ => None,
    };
    let (device, output_index) = match parked.as_ref() {
        Some(p) => (p.device.clone(), p.key.output_index),
        None if window_id != 0 => create_capture_device(None, display_index)?,
        None => create_capture_device(device_name.as_deref(), display_index)?,
    };
    let (cap_tx, cap_rx) = sync_channel(3);
    let refresh = Arc::new(AtomicBool::new(false));
    let lost = Arc::new(AtomicBool::new(false));
    let mut stop_guard = StopOnDrop::new(stop.clone());
    // A capture being replaced (reconfigure, reconnect) releases its
    // duplication asynchronously, so give it a moment before giving up on the
    // zero-copy path.
    // Probe on a throwaway thread: attaching to the input desktop (needed on
    // the lock screen) fails on a thread that already used another desktop,
    // and the async worker threads are reused.
    let mut attempt = 0;
    let (width, height) = loop {
        if window_id != 0 {
            let (device, tx) = (device.clone(), cap_tx.clone());
            let (stop, lost) = (stop.clone(), lost.clone());
            break tokio::task::spawn_blocking(move || {
                crate::capture_window::start(device, window_id, fps, tx, stop, lost)
            })
            .await??;
        }
        if stop.load(Ordering::Relaxed) {
            return Err(anyhow!("capture cancelled"));
        }
        let (dev, name) = (device.clone(), device_name.clone());
        let probe = std::thread::spawn(move || {
            crate::capture_dxgi::Duplicator::open(&dev, name.as_deref(), output_index)
                .map(|p| p.size())
        })
        .join()
        .unwrap_or_else(|_| Err(anyhow!("duplication probe panicked")));
        match probe {
            Ok(size) => break size,
            Err(e) if attempt < 20 => {
                attempt += 1;
                debug!(error = %e, attempt, "DXGI duplication busy, retrying");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    };
    if width < 16 || height < 16 {
        return Err(anyhow!("captured surface too small: {width}x{height}"));
    }
    let key = ParkKey {
        device_name: device_name.clone(),
        output_index,
        width,
        height,
        codec,
        fps,
    };
    // Only an encoder built for these settings can be reused; any other
    // parked one is dropped here, released with its device.
    let mut reused = parked.take().filter(|p| p.key == key);
    if let Some(p) = reused.as_mut() {
        // Discard whatever the previous session left in the pipeline.
        let _ = p.enc.drain();
        if !p.enc.set_bitrate(bitrate_bps) {
            reused = None;
        }
    }

    if window_id == 0 {
        crate::capture_dxgi::start_display_duplication(
            device.clone(),
            device_name.clone(),
            output_index,
            fps,
            cap_tx,
            stop.clone(),
            refresh.clone(),
        )?;
    } else {
        // The encoder loop ends when the capture thread's sender is gone.
        drop(cap_tx);
    }

    let stop_enc = stop.clone();
    let refresh_enc = refresh.clone();
    let (init_tx, init_rx) = sync_channel::<(VideoCodec, (u32, u32))>(1);
    std::thread::Builder::new()
        .name("pd-encode-gpu".into())
        .spawn(move || {
            // Media Foundation objects are not Send, so a fresh encoder is
            // built here; a parked one is already warm.
            let enc_started = Instant::now();
            let warm = reused.is_some();
            let mut enc = match reused {
                Some(p) => p.enc,
                None => match crate::encode::VideoEncoder::new_shared_with_codec(
                    &device,
                    width,
                    height,
                    bitrate_bps,
                    fps,
                    codec,
                ) {
                    Ok(e) => e,
                    Err(e) => {
                        warn!(error = %e, "zero-copy encoder init failed");
                        stop_enc.store(true, Ordering::Relaxed);
                        return;
                    }
                },
            };
            let _ = init_tx.send((enc.codec(), enc.size()));
            // The new capture must open with an IDR: a controller switching
            // monitors keeps the codec string, so the first frame of the new
            // stream is its only cue that it has to rebuild its decoder.
            enc.request_keyframe();
            info!(
                encoder = %enc.describe(),
                width,
                height,
                warm,
                init_ms = enc_started.elapsed().as_millis() as u64,
                "zero-copy encoder ready"
            );
            crate::state::encoder_ready(enc.describe(), width, height);
            let capture_started = std::time::Instant::now();
            let mut worst_lag_us = 0u64;
            let mut frames = 0u64;
            let mut skipped = 0u64;
            let mut rate = RateControl::new(bitrate_bps, Instant::now());
            let mut capture_to_encode = StageStats::new("capture_to_encode_in");
            let mut encode_to_out = StageStats::new("encode_in_to_out");
            let mut out_to_send = StageStats::new("encoded_out_to_send");
            // Desktop Duplication reports nothing while the desktop is still,
            // so the last texture is kept to answer a keyframe request or to
            // seed the stream. Without it a controller that connects to an
            // idle desktop waits for a frame that never comes.
            let mut last: Option<crate::capture_dxgi::TextureFrame> = None;
            let mut sent_first = false;
            // Repeats of the last texture still owed after a change. Encoders
            // and phone decoders both hold a frame or two back, so on a still
            // desktop the final picture (or the only IDR) never came out and
            // the controller stayed black. A short tail flushes it; it costs a
            // few tiny P-frames per change, not a steady rate.
            let mut tail: u8 = 0;
            // Encode exactly what the desktop produces: Desktop Duplication only
            // reports a frame when something changed, so a still desktop streams
            // almost nothing. Re-encoding the
            // last texture on a timer to fake a steady rate was measured to be
            // worse on the phone: 13-20 fps at the decoder and 9.2 Mbps on a
            // static desktop, against 58-60 fps under motion without it.
            loop {
                if stop_enc.load(Ordering::Relaxed) {
                    break;
                }
                capture_to_encode.log_if_due();
                encode_to_out.log_if_due();
                out_to_send.log_if_due();
                let refresh = refresh_enc.swap(false, Ordering::Relaxed);
                if refresh {
                    enc.request_keyframe();
                }
                // Wait longer when the stream is already running: a still
                // desktop should stay cheap. Short waits only while something
                // is owed to the controller.
                let wait = if refresh || !sent_first || tail > 0 {
                    Duration::from_millis(40)
                } else {
                    Duration::from_millis(500)
                };
                let fresh = match cap_rx.recv_timeout(wait) {
                    Ok(f) => Some(f),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                let new_frame = fresh.is_some();
                if let Some(f) = fresh {
                    last = Some(f);
                }
                // Re-encode the cached texture only to satisfy a keyframe
                // request or to start the stream; a timer-driven steady rate
                // measured far worse on the phone.
                let flushing = !new_frame && !refresh && sent_first && tail > 0;
                if !new_frame && !(refresh || !sent_first) && !flushing {
                    continue;
                }
                tail = if flushing { tail - 1 } else { 3 };
                let Some(frame) = last.as_ref() else {
                    continue;
                };
                // When the link stalls (Wi-Fi hiccup) the send queue fills and
                // every frame would wait its turn, so latency snowballs by
                // seconds. Skip encoding instead: an un-encoded frame breaks
                // no reference chain, and the next one shows the live screen.
                let skip = sent_first && !refresh && queued(&out_tx) > 1;
                if let Some(bps) = rate.frame(skip, Instant::now()) {
                    let applied = enc.set_bitrate(bps);
                    info!(kbps = bps / 1000, applied, "bitrate fitted to the link");
                }
                if skip {
                    skipped += 1;
                    continue;
                }
                sent_first = true;
                if new_frame {
                    // frame.ts_us starts at capture start, same base as this
                    // monotonic clock, so the delta is the capture hand-off.
                    let encode_in_us = capture_started.elapsed().as_micros() as u64;
                    capture_to_encode.record_us(encode_in_us.saturating_sub(frame.ts_us));
                }
                let encode_start = Instant::now();
                match enc.encode_texture(&frame.texture) {
                    Ok(chunks) => {
                        let encoded_us = encode_start.elapsed().as_micros() as u64;
                        encode_to_out.record_us(encoded_us);
                        frames += 1;
                        // frame.ts_us counts from capture start, now_us() is the
                        // wall clock: comparing them would wrap and report a
                        // nonsense lag. Use the monotonic pair instead.
                        let lag = capture_started.elapsed().as_micros() as u64;
                        let lag = lag.saturating_sub(frame.ts_us);
                        worst_lag_us = worst_lag_us.max(lag);
                        for out in chunks {
                            if out.data.is_empty() {
                                continue;
                            }
                            let send_start = Instant::now();
                            let bytes = encode_video_ts(&out.data, out.keyframe, now_us());
                            if out_tx.blocking_send(bytes).is_err() {
                                stop_enc.store(true, Ordering::Relaxed);
                                return;
                            }
                            out_to_send.record_us(send_start.elapsed().as_micros() as u64);
                        }
                    }
                    Err(e) => warn!(error = %e, "encode failed"),
                }
            }
            info!(
                frames,
                skipped,
                worst_lag_ms = worst_lag_us / 1000,
                "zero-copy encoder stopped"
            );
            if window_id != 0 {
                return;
            }
            // Keep it warm for the next session instead of tearing it down.
            let key = ParkKey {
                codec: enc.codec(),
                ..key
            };
            if let Ok(mut slot) = PARKED_ENCODER.lock() {
                *slot = Some(ParkedEncoder { key, device, enc });
            }
        })?;

    let stop_wait = stop.clone();
    // The stream can be smaller than the screen when encoding in software.
    let (codec, (width, height)) = tokio::task::spawn_blocking(move || {
        wait_for_codec(&init_rx, &stop_wait, Duration::from_secs(10))
    })
    .await??;
    stop_guard.disarm();

    Ok(CaptureSession {
        stop,
        refresh,
        width,
        height,
        codec,
        window_id,
        lost,
    })
}

/// Windows.Graphics.Capture into system memory, encoded from the CPU buffer.
#[allow(dead_code)]
async fn start_video_cpu(
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    bitrate_bps: u32,
    codec: VideoCodec,
    out_tx: mpsc::Sender<bytes::BytesMut>,
    stop: Arc<AtomicBool>,
) -> Result<CaptureSession> {
    crate::inject::set_display_index(display_index);
    let (cap_tx, cap_rx) = sync_channel(2);
    let refresh = Arc::new(AtomicBool::new(false));

    // Probe the first frame so we know the real surface size before encoding.
    match device_name {
        Some(name) => crate::capture::start_display_by_name(&name, fps, cap_tx, stop.clone())?,
        None => crate::capture::start_display(display_index, fps, cap_tx, stop.clone())?,
    }
    let mut stop_guard = StopOnDrop::new(stop.clone());

    let first = tokio::task::spawn_blocking({
        let stop = stop.clone();
        move || -> Result<(
            std::sync::mpsc::Receiver<crate::capture::CapturedFrame>,
            crate::capture::CapturedFrame,
        )> {
            let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return Err(anyhow!("capture cancelled"));
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(anyhow!(
                        "no frame arrived within {}s (capture blocked?)",
                        FIRST_FRAME_TIMEOUT.as_secs()
                    ));
                }
                let wait = (deadline - now).min(Duration::from_millis(250));
                match cap_rx.recv_timeout(wait) {
                    Ok(f) => return Ok((cap_rx, f)),
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(e) => return Err(anyhow!("capture channel closed: {e}")),
                }
            }
        }
    })
    .await??;
    let (cap_rx, first) = first;

    let (w, h) = (first.width & !1, first.height & !1);
    if w < 16 || h < 16 {
        stop.store(true, Ordering::Relaxed);
        return Err(anyhow!("captured surface too small: {w}x{h}"));
    }

    info!(width = w, height = h, "encoder starting");

    // Encoder thread: owns the encoder and the capture receiver.
    let stop_enc = stop.clone();
    let refresh_enc = refresh.clone();
    let (init_tx, init_rx) = sync_channel::<VideoCodec>(1);
    std::thread::Builder::new()
        .name("pd-encode".into())
        .spawn(move || {
            let mut enc =
                match crate::encode::VideoEncoder::new_with_codec(w, h, bitrate_bps, fps, codec) {
                    Ok(e) => e,
                    Err(e) => {
                        warn!(error = %e, "encoder init failed");
                        stop_enc.store(true, Ordering::Relaxed);
                        return;
                    }
                };
            let _ = init_tx.send(enc.codec());
            // A fresh capture always starts with an IDR so a controller that is
            // following the previous monitor can rebuild its decoder.
            enc.request_keyframe();
            info!(encoder = %enc.describe(), "encoder ready");
            crate::state::encoder_ready(enc.describe(), w, h);
            let mut frame = Some(first);
            let mut worst_lag_us = 0u64;
            let mut sent_first = false;
            let mut rate = RateControl::new(bitrate_bps, Instant::now());
            'encode: loop {
                if stop_enc.load(Ordering::Relaxed) {
                    break;
                }
                if refresh_enc.swap(false, Ordering::Relaxed) {
                    enc.request_keyframe();
                }
                let mut f = match frame.take() {
                    Some(f) => f,
                    None => match cap_rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(f) => f,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    },
                };
                // While the link is behind, wait with the newest picture instead
                // of encoding every one into the queue.
                while sent_first && queued(&out_tx) > 1 {
                    if stop_enc.load(Ordering::Relaxed) || out_tx.is_closed() {
                        break 'encode;
                    }
                    match cap_rx.recv_timeout(Duration::from_millis(5)) {
                        Ok(newer) => {
                            f = newer;
                            if let Some(bps) = rate.frame(true, Instant::now()) {
                                enc.set_bitrate(bps);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break 'encode,
                    }
                }
                if let Some(bps) = rate.frame(false, Instant::now()) {
                    enc.set_bitrate(bps);
                }
                sent_first = true;
                match enc.encode_bgra(&f.bgra) {
                    Ok(chunks) => {
                        // How stale the picture already was when it reached the
                        // encoder: the number that decides perceived input lag.
                        let lag = now_us().saturating_sub(f.ts_us);
                        worst_lag_us = worst_lag_us.max(lag);
                        for out in chunks {
                            if out.data.is_empty() {
                                continue;
                            }
                            let bytes = encode_video(&out.data, out.keyframe);
                            if out_tx.blocking_send(bytes).is_err() {
                                break 'encode;
                            }
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "encode failed");
                    }
                }
            }
            let (frames, keys) = enc.stats();
            info!(
                frames,
                keyframes = keys,
                worst_lag_ms = worst_lag_us / 1000,
                "encoder stopped"
            );
        })?;

    let stop_wait = stop.clone();
    let codec = tokio::task::spawn_blocking(move || {
        wait_for_codec(&init_rx, &stop_wait, Duration::from_secs(10))
    })
    .await??;
    stop_guard.disarm();

    Ok(CaptureSession {
        stop,
        refresh,
        width: w,
        height: h,
        codec,
        window_id: 0,
        lost: Arc::new(AtomicBool::new(false)),
    })
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}
