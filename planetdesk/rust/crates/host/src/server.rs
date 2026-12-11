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
            Self::WebRtc { channel, pending } => {
                if pending.is_empty() {
                    loop {
                        match channel.poll().await {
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
}

impl SessionIo {
    pub async fn quic(conn: quinn::Connection) -> Result<Self> {
        let peer = conn.remote_address().to_string();
        let (send, recv) = conn.accept_bi().await?;
        Ok(Self {
            peer,
            send: SessionSend::Quic(send),
            recv: SessionRecv::Quic(recv),
            conn: SessionConnection::Quic(conn),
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
        })
    }

    pub fn webrtc(
        peer: String,
        channel: Arc<dyn DataChannel>,
        pc: Arc<dyn PeerConnection>,
    ) -> Self {
        Self {
            peer,
            send: SessionSend::WebRtc {
                channel: channel.clone(),
            },
            recv: SessionRecv::WebRtc {
                channel,
                pending: bytes::BytesMut::new(),
            },
            conn: SessionConnection::WebRtc(pc),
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
    let generation = crate::state::peer_connected(peer.clone());
    tokio::spawn(async move {
        if let Err(e) = handle(io, cfg).await {
            warn!(%peer, error = %e, "session ended");
            crate::state::peer_gone(generation, &e.to_string());
        } else {
            crate::state::peer_gone(generation, "closed");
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
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // Any exit path, including `?` errors, must release the capture threads.
        self.stop.store(true, Ordering::Relaxed);
    }
}

static ACTIVE_SESSION: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>> =
    std::sync::Mutex::new(None);

async fn handle(io: SessionIo, cfg: SessionConfig) -> Result<()> {
    let SessionIo {
        mut send,
        mut recv,
        conn,
        peer,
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
        crate::state::peer_named(name.to_string());
    }
    // Controller name from Hello, kept for the recent-connections list.
    let client_name = if name.is_empty() {
        "Unknown device".to_string()
    } else {
        name.to_string()
    };

    // One controller at a time: a new connection takes over and
    // the previous session exits (its link may only time out much later, and
    // until then it would keep the DXGI duplication busy).
    let kick = Arc::new(tokio::sync::Notify::new());
    if let Some(old) = ACTIVE_SESSION.lock().unwrap().replace(kick.clone()) {
        old.notify_one();
    }

    let mut seq = 0u64;
    let mut caps = SessionConfig::host_capabilities();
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
    // A new controller starts with the pointer drawn; it hides it if it wants.
    crate::cursor_blend::HIDDEN.store(false, Ordering::Relaxed);
    // Settings currently applied, so CaptureUpdate only restarts when they differ.
    let mut cur_fps = cfg.fps;
    let mut cur_kbps = cfg.bitrate_kbps;
    let mut cur_display = 0u32;
    let mut cur_codec = VideoCodec::parse(&cfg.codec);
    // Windows device name of the display being captured (`\\.\DISPLAYn`).
    // Indexes are not stable once a virtual monitor is attached or removed.
    let mut cur_display_name: Option<String> = None;
    // Monitor created for this session, removed when the session ends.
    let mut virtual_monitor: Option<crate::virtual_display::VirtualMonitor> = None;
    let mut virtual_active = false;
    let mut virtual_supported = crate::virtual_display::supported();
    let mut virtual_error = String::new();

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
                    let _ = out_tx.send(bytes).await;
                }
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                conn.close(409, b"replaced").await;
                break;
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
                    let state = reply(
                        seq,
                        capture_state(
                            &cfg,
                            capture.as_ref(),
                            false,
                            cur_fps,
                            cur_codec,
                            cur_display,
                            cur_display_name.as_deref(),
                            virtual_active,
                            virtual_supported,
                            &virtual_error,
                        ),
                    );
                    out_tx.send(encode_envelope(&state)?).await.ok();
                }
                Some(v1::envelope::Body::CaptureSelect(sel)) => {
                    crate::cursor_blend::LOCAL_CURSOR.store(sel.local_cursor, Ordering::Relaxed);
                    if capture.is_some() {
                        if let Some(c) = capture.take() {
                            c.stop.store(true, Ordering::Relaxed);
                        }
                    }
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
                    match start_video(
                        sel.display_index,
                        device_name.clone(),
                        fps,
                        bitrate * 1000,
                        cur_codec,
                        out_tx.clone(),
                    )
                    .await
                    {
                        Ok(c) => {
                            info!(
                                display = sel.display_index,
                                fps,
                                bitrate_kbps = bitrate,
                                width = c.width,
                                height = c.height,
                                "capture started"
                            );
                            cur_codec = c.codec;
                            crate::state::capturing(fps, bitrate);
                            cur_fps = fps;
                            cur_kbps = bitrate;
                            cur_display = sel.display_index;
                            cur_display_name = device_name.clone();
                            virtual_active = virtual_monitor
                                .as_ref()
                                .zip(device_name.as_deref())
                                .map(|(vm, name)| vm.device_name.eq_ignore_ascii_case(name))
                                .unwrap_or(false);
                            let state = reply(
                                seq,
                                capture_state(
                                    &cfg,
                                    Some(&c),
                                    true,
                                    fps,
                                    cur_codec,
                                    cur_display,
                                    cur_display_name.as_deref(),
                                    virtual_active,
                                    virtual_supported,
                                    &virtual_error,
                                ),
                            );
                            out_tx.send(encode_envelope(&state)?).await.ok();
                            capture = Some(c);
                        }
                        Err(e) => {
                            warn!(error = %e, "capture start failed");
                            let err = reply(
                                seq,
                                v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                    code: 1,
                                    message: format!("capture failed: {e}"),
                                }),
                            );
                            out_tx.send(encode_envelope(&err)?).await.ok();
                        }
                    }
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
                    let fps = if u.fps == 0 { cur_fps } else { u.fps };
                    let kbps = if u.bitrate_kbps == 0 {
                        cur_kbps
                    } else {
                        u.bitrate_kbps
                    };
                    let codec = if u.codec.is_empty() {
                        cur_codec
                    } else {
                        VideoCodec::parse(&u.codec)
                    };
                    let fps = clamp_fps(fps, cur_display, cur_display_name.as_deref());
                    if fps != cur_fps || kbps != cur_kbps || codec != cur_codec {
                        if let Some(c) = capture.take() {
                            c.stop.store(true, Ordering::Relaxed);
                        }
                        match start_video(
                            cur_display,
                            cur_display_name.clone(),
                            fps,
                            kbps * 1000,
                            codec,
                            out_tx.clone(),
                        )
                        .await
                        {
                            Ok(c) => {
                                info!(fps, bitrate_kbps = kbps, "capture reconfigured");
                                crate::state::capturing(fps, kbps);
                                cur_fps = fps;
                                cur_kbps = kbps;
                                cur_codec = c.codec;
                                let state = reply(
                                    seq,
                                    capture_state(
                                        &cfg,
                                        Some(&c),
                                        true,
                                        fps,
                                        cur_codec,
                                        cur_display,
                                        cur_display_name.as_deref(),
                                        virtual_active,
                                        virtual_supported,
                                        &virtual_error,
                                    ),
                                );
                                out_tx.send(encode_envelope(&state)?).await.ok();
                                capture = Some(c);
                            }
                            Err(e) => {
                                warn!(error = %e, "capture reconfigure failed");
                                let err = reply(
                                    seq,
                                    v1::envelope::Body::ErrorReport(v1::ErrorReport {
                                        code: 1,
                                        message: format!("capture reconfigure failed: {e}"),
                                    }),
                                );
                                out_tx.send(encode_envelope(&err)?).await.ok();
                            }
                        }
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
                                match start_video(
                                    d.index,
                                    // Physical displays keep the historical
                                    // index mapping; only virtual monitors are
                                    // resolved by device name.
                                    None,
                                    fps,
                                    cur_kbps * 1000,
                                    cur_codec,
                                    out_tx.clone(),
                                )
                                .await
                                {
                                    Ok(c) => {
                                        cur_display = d.index;
                                        cur_display_name = None;
                                        cur_fps = fps;
                                        capture = Some(c);
                                    }
                                    Err(e) => {
                                        warn!(error = %e, "capture restart after virtual display removal failed");
                                        virtual_error = e.to_string();
                                    }
                                }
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
                    let state = reply(
                        seq,
                        capture_state(
                            &cfg,
                            capture.as_ref(),
                            capture.is_some(),
                            cur_fps,
                            cur_codec,
                            cur_display,
                            cur_display_name.as_deref(),
                            virtual_active,
                            virtual_supported,
                            &virtual_error,
                        ),
                    );
                    out_tx.send(encode_envelope(&state)?).await.ok();
                }
                Some(v1::envelope::Body::InputPointer(p)) => {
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
                Some(v1::envelope::Body::InputTouch(t)) => crate::inject::touch(&t),
                Some(v1::envelope::Body::InputKey(k)) => crate::inject::key(&k),
                Some(v1::envelope::Body::InputGamepad(g)) => crate::inject::gamepad(&g),
                Some(v1::envelope::Body::InputScroll(s)) => crate::inject::scroll(s.dx, s.dy),
                Some(v1::envelope::Body::Capabilities(caps)) => {
                    audio_opus = caps.feature_bits & features::AUDIO_OPUS != 0;
                }
                Some(v1::envelope::Body::AudioControl(a)) => {
                    if a.enabled && audio.is_none() {
                        match start_audio(out_tx.clone(), audio_opus) {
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
                    match crate::privacy::set_enabled(ps.enabled) {
                        Ok(state) => info!(enabled = state, "privacy screen"),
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
    drop(out_tx);
    let _ = writer.await;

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
                // Session is gone or congested; audio is disposable.
                let _ = out.try_send(frame);
            };

            while let Ok(pcm) = pcm_rx.recv() {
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

async fn start_video(
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    bitrate_bps: u32,
    codec: VideoCodec,
    out_tx: mpsc::Sender<bytes::BytesMut>,
) -> Result<CaptureSession> {
    // Zero-copy first: DXGI duplication into the hardware encoder on the same
    // D3D11 device. This is the path that holds 144 fps and above.
    #[cfg(windows)]
    match start_video_gpu(
        display_index,
        device_name.clone(),
        fps,
        bitrate_bps,
        codec,
        out_tx.clone(),
    )
    .await
    {
        Ok(session) => return Ok(session),
        Err(e) => warn!(error = %e, "zero-copy capture unavailable, falling back to CPU capture"),
    }
    start_video_cpu(display_index, device_name, fps, bitrate_bps, codec, out_tx).await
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

/// DXGI duplication straight into the hardware encoder, no CPU round trip.
#[cfg(windows)]
async fn start_video_gpu(
    display_index: u32,
    device_name: Option<String>,
    fps: u32,
    bitrate_bps: u32,
    codec: VideoCodec,
    out_tx: mpsc::Sender<bytes::BytesMut>,
) -> Result<CaptureSession> {
    // Resolve the output by its Windows device name when we have one: adding a
    // virtual monitor renumbers every output, so index alone is not stable.
    let (device, _context, output_index) = match device_name.as_deref() {
        Some(name) if !name.is_empty() => {
            let target = crate::capture_dxgi::find_output_by_device_name(name)?
                .ok_or_else(|| anyhow!("DXGI output {name} is not available"))?;
            let (device, context) = crate::capture_dxgi::create_device_for_output(target)?;
            (device, context, target.output_index)
        }
        _ => {
            let (device, context) = crate::capture_dxgi::create_device()?;
            (device, context, display_index)
        }
    };
    // A capture being replaced (reconfigure, reconnect) releases its
    // duplication asynchronously, so give it a moment before giving up on the
    // zero-copy path.
    // Probe on a throwaway thread: attaching to the input desktop (needed on
    // the lock screen) fails on a thread that already used another desktop,
    // and the async worker threads are reused.
    let mut attempt = 0;
    let (width, height) = loop {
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

    let (cap_tx, cap_rx) = sync_channel(3);
    let stop = Arc::new(AtomicBool::new(false));
    let refresh = Arc::new(AtomicBool::new(false));
    crate::capture_dxgi::start_display_duplication(
        device.clone(),
        device_name.clone(),
        output_index,
        fps,
        cap_tx,
        stop.clone(),
        refresh.clone(),
    )?;

    let stop_enc = stop.clone();
    let refresh_enc = refresh.clone();
    let (init_tx, init_rx) = sync_channel::<VideoCodec>(1);
    std::thread::Builder::new()
        .name("pd-encode-gpu".into())
        .spawn(move || {
            // Media Foundation objects are not Send, so the encoder is built here.
            let mut enc = match crate::encode::VideoEncoder::new_shared_with_codec(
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
            };
            let _ = init_tx.send(enc.codec());
            // The new capture must open with an IDR: a controller switching
            // monitors keeps the codec string, so the first frame of the new
            // stream is its only cue that it has to rebuild its decoder.
            enc.request_keyframe();
            info!(encoder = %enc.describe(), width, height, "zero-copy encoder ready");
            crate::state::encoder_ready(enc.describe(), width, height);
            let capture_started = std::time::Instant::now();
            let mut worst_lag_us = 0u64;
            let mut frames = 0u64;
            let mut skipped = 0u64;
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
                if sent_first && !refresh && out_tx.max_capacity() - out_tx.capacity() > 3 {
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
        })?;

    let codec = tokio::task::spawn_blocking(move || init_rx.recv_timeout(Duration::from_secs(10)))
        .await?
        .map_err(|e| anyhow!("encoder init did not report a codec: {e}"))?;

    Ok(CaptureSession {
        stop,
        refresh,
        width,
        height,
        codec,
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
) -> Result<CaptureSession> {
    crate::inject::set_display_index(display_index);
    let (cap_tx, cap_rx) = sync_channel(2);
    let stop = Arc::new(AtomicBool::new(false));
    let refresh = Arc::new(AtomicBool::new(false));

    // Probe the first frame so we know the real surface size before encoding.
    match device_name {
        Some(name) => crate::capture::start_display_by_name(&name, fps, cap_tx, stop.clone())?,
        None => crate::capture::start_display(display_index, fps, cap_tx, stop.clone())?,
    }

    let first = tokio::task::spawn_blocking({
        let stop = stop.clone();
        move || -> Result<(std::sync::mpsc::Receiver<crate::capture::CapturedFrame>, crate::capture::CapturedFrame)> {
            match cap_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(f) => Ok((cap_rx, f)),
                Err(RecvTimeoutError::Timeout) => {
                    stop.store(true, Ordering::Relaxed);
                    Err(anyhow!("no frame arrived within 5s (capture blocked?)"))
                }
                Err(e) => Err(anyhow!("capture channel closed: {e}")),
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
            'encode: loop {
                if stop_enc.load(Ordering::Relaxed) {
                    break;
                }
                if refresh_enc.swap(false, Ordering::Relaxed) {
                    enc.request_keyframe();
                }
                let f = match frame.take() {
                    Some(f) => f,
                    None => match cap_rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(f) => f,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    },
                };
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

    let codec = tokio::task::spawn_blocking(move || init_rx.recv_timeout(Duration::from_secs(10)))
        .await?
        .map_err(|e| anyhow!("encoder init did not report a codec: {e}"))?;

    Ok(CaptureSession {
        stop,
        refresh,
        width: w,
        height: h,
        codec,
    })
}

fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}
