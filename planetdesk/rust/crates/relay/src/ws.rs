//! Browser transport: a TLS WebSocket that behaves like the PC app's relay
//! socket.
//!
//! The website cannot open a raw TCP socket and cannot reach a PC on a private
//! LAN, so this module is both things at once:
//!
//! * The WebSocket carries the same newline-delimited JSON control messages as
//!   `main::serve`, so `auth`, `subscribe`, `rename` and `forget` are literally
//!   the same code path and the same account scoping.
//! * `dial` runs the WebRTC negotiation here, in the relay process, and the
//!   opened data channel is bridged to binary WebSocket messages. The browser
//!   sends whole `[kind][len BE][payload]` frames, the PC reassembles them with
//!   the stream reader it already uses, and nothing above the transport knows
//!   the difference.
//!
//! The relay never sees a decrypted session frame: WebRTC is end-to-end DTLS
//! between the browser and the PC and the frames inside are opaque here.

use std::sync::Arc;
use std::time::Duration;

use bytes::BytesMut;
use futures_util::{SinkExt, StreamExt};
use planetdesk_core::relay::{ClientMsg, ServerMsg, MAX_LINE_LEN};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState, RTCSessionDescription,
};

use crate::{handle, push_devices, rl_blocked, Ctx, Peer, PeerSender, PEER_QUEUE_CAPACITY};

/// The label the host accepts; it ignores anything else on the connection.
const CHANNEL_LABEL: &str = "planetdesk";
const GATHER_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const CHANNEL_TIMEOUT: Duration = Duration::from_secs(30);
/// A peer that opens a websocket and stalls the upgrade must not pin a task.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest browser -> relay binary message. The browser sends one relay frame
/// per message and its encoder never approaches this; the bound stops one tab
/// from making the relay allocate arbitrary memory per frame.
const MAX_WS_MESSAGE: usize = 2 * 1024 * 1024;
/// Bounded browser -> PC queue: a runaway tab must not grow memory without
/// bound while the data channel's send queue is backed up.
const TO_HOST_CAPACITY: usize = 8;
/// Bounded queue of inbound browser messages awaiting the main loop.
const INBOUND_CAPACITY: usize = 16;
/// Bounded queue of messages on their way to the browser socket.
const OUTBOUND_CAPACITY: usize = 64;

enum Inbound {
    Text(String),
    Binary(Vec<u8>),
}

/// Serves one already-upgraded stream (TLS or plain) as a browser controller.
pub async fn serve_ws<S>(stream: S, ctx: Ctx)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let config = WebSocketConfig {
        max_message_size: Some(MAX_WS_MESSAGE),
        max_frame_size: Some(MAX_WS_MESSAGE),
        ..Default::default()
    };
    let ws = match tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::accept_async_with_config(stream, Some(config)),
    )
    .await
    {
        Ok(Ok(ws)) => ws,
        Ok(Err(error)) => {
            debug!(%error, "websocket handshake failed");
            return;
        }
        Err(_) => {
            debug!("websocket handshake timed out");
            return;
        }
    };
    info!("browser websocket connected");

    let peer_id = rand::random::<u64>().to_string();
    let (tx, mut rx) = mpsc::channel::<ServerMsg>(PEER_QUEUE_CAPACITY);
    let tx = PeerSender(tx);
    ctx.peers
        .lock()
        .await
        .insert(peer_id.clone(), Peer::new(tx.clone()));

    let (mut sink, mut source) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(OUTBOUND_CAPACITY);
    let writer = tokio::spawn(async move {
        while let Some(message) = out_rx.recv().await {
            if sink.send(message).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    // A separate reader keeps pings answered and lets the browser's frames queue
    // while this task is busy negotiating a session.
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<Inbound>(INBOUND_CAPACITY);
    let reader = tokio::spawn(async move {
        while let Some(item) = source.next().await {
            let inbound = match item {
                Ok(Message::Text(text)) => Inbound::Text(text),
                Ok(Message::Binary(data)) => Inbound::Binary(data),
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            };
            if cmd_tx.send(inbound).await.is_err() {
                break;
            }
        }
    });

    // `Some` once a PC is bridged. Binary frames are forwarded here and the
    // pump task owns the data channel, so this loop never borrows it.
    let mut to_host: Option<mpsc::Sender<Vec<u8>>> = None;
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<()>();

    loop {
        tokio::select! {
            msg = rx.recv() => {
                let Some(msg) = msg else {
                    break;
                };
                // An answer is consumed inside `negotiate`; anything that shows
                // up here is a stray signal from a finished session.
                if matches!(msg, ServerMsg::Signal { .. }) {
                    continue;
                }
                if send_json(&out_tx, &msg).await.is_err() {
                    break;
                }
            }
            inbound = cmd_rx.recv() => {
                // A closed command channel means the reader stopped, which is
                // how a refused or malformed frame ends the session.
                let Some(inbound) = inbound else {
                    break;
                };
                match inbound {
                    Inbound::Binary(bytes) => {
                        let Some(queue) = to_host.as_ref() else {
                            let _ = send_json(
                                &out_tx,
                                &ServerMsg::Error { message: "not connected to a device".into() },
                            )
                            .await;
                            continue;
                        };
                        if queue.send(bytes).await.is_err() {
                            break;
                        }
                    }
                    Inbound::Text(text) => {
                        if rl_blocked(&ctx, &peer_id).await {
                            let _ = send_json(
                                &out_tx,
                                &ServerMsg::Error { message: "rate limited".into() },
                            )
                            .await;
                            break;
                        }
                        if text.len() > MAX_LINE_LEN {
                            let _ = send_json(
                                &out_tx,
                                &ServerMsg::Error { message: "line too long".into() },
                            )
                            .await;
                            break;
                        }
                        let msg: ClientMsg = match serde_json::from_str(&text) {
                            Ok(msg) => msg,
                            Err(error) => {
                                let _ = send_json(
                                    &out_tx,
                                    &ServerMsg::Error { message: format!("bad message: {error}") },
                                )
                                .await;
                                continue;
                            }
                        };
                        match msg {
                            // Publishing a device is a PC action. A browser must
                            // not be able to shadow a PC in its own account.
                            ClientMsg::Publish { .. } => {
                                let _ = send_json(
                                    &out_tx,
                                    &ServerMsg::Error {
                                        message: "this transport cannot publish a device".into(),
                                    },
                                )
                                .await;
                            }
                            ClientMsg::Dial { device_id } => {
                                if to_host.is_some() {
                                    let _ = send_json(
                                        &out_tx,
                                        &ServerMsg::Error {
                                            message: "a session is already open".into(),
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                                match negotiate(&ctx, &peer_id, &device_id, &mut rx, &out_tx).await {
                                    Ok((channel, connection)) => {
                                        let (host_tx, host_rx) = mpsc::channel(TO_HOST_CAPACITY);
                                        to_host = Some(host_tx);
                                        tokio::spawn(pump(
                                            channel,
                                            connection,
                                            host_rx,
                                            out_tx.clone(),
                                            done_tx.clone(),
                                        ));
                                    }
                                    Err(message) => {
                                        let _ = send_json(
                                            &out_tx,
                                            &ServerMsg::Error { message },
                                        )
                                        .await;
                                    }
                                }
                            }
                            ClientMsg::Leave => break,
                            other => {
                                if !handle(other, &ctx, &peer_id, &tx).await {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            Some(()) = done_rx.recv() => break,
            else => break,
        }
    }

    // Dropping the queue makes the pump close the data channel and the peer
    // connection, so the browser cannot leave a PC session half-open.
    drop(to_host);
    reader.abort();
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;

    let removed = crate::take_peer(&ctx, &peer_id).await;
    if let Some(peer) = removed {
        if let Some(room) = peer.room {
            crate::leave_room(&mut *ctx.rooms.lock().await, &peer_id, &room);
        }
        if let Some(device) = peer.device {
            let mut legacy = ctx.legacy.lock().await;
            if legacy.get(&device).is_some_and(|owner| owner == &peer_id) {
                legacy.remove(&device);
            }
        }
        if let (Some(uid), Some(device_id)) = (peer.uid, peer.publish) {
            ctx.registry
                .lock()
                .await
                .unpublish(&uid, &peer_id, &device_id);
            push_devices(&ctx, &uid).await;
        }
    }
    info!(%peer_id, "browser websocket disconnected");
}

async fn send_json(out: &mpsc::Sender<Message>, msg: &ServerMsg) -> Result<(), ()> {
    if let ServerMsg::Error { message } = msg {
        warn!(reason = crate::refusal_reason(message), "refused a browser request");
    }
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    out.send(Message::Text(text)).await.map_err(|_| ())
}

/// Runs one offer/answer exchange with the dialed PC and returns the open
/// channel. `Found` goes out as soon as the device is paired, `Joined` once the
/// channel is ready, which is what the website waits for before it sends Hello.
async fn negotiate(
    ctx: &Ctx,
    peer_id: &str,
    device_id: &str,
    rx: &mut mpsc::Receiver<ServerMsg>,
    out: &mpsc::Sender<Message>,
) -> Result<(Arc<dyn DataChannel>, Arc<dyn PeerConnection>), String> {
    let Some(uid) = crate::peer_uid(ctx, peer_id).await else {
        return Err("auth required before dial".into());
    };
    let pair = ctx.registry.lock().await.dial(&uid, device_id);
    let Some((device, host_peer)) = pair else {
        return Err("device is not online".into());
    };
    if host_peer == peer_id {
        return Err("cannot dial this connection".into());
    }
    send_json(
        out,
        &ServerMsg::Found {
            peer: host_peer.clone(),
        },
    )
    .await
    .map_err(|_| "connection closed".to_string())?;

    // The browser relay peer and the host may now signal each other, and only
    // them, while this session lasts.
    crate::link_peers(ctx, peer_id, &host_peer).await;

    let mut peer = BrowserPeer::new()
        .await
        .map_err(|error| error.to_string())?;
    let offer = match peer.offer().await {
        Ok(offer) => offer,
        Err(error) => {
            let _ = peer.close().await;
            return Err(error.to_string());
        }
    };
    {
        let peers = ctx.peers.lock().await;
        let Some(host) = peers.get(&host_peer) else {
            drop(peers);
            let _ = peer.close().await;
            return Err("device is not online".into());
        };
        if !host.tx.send(ServerMsg::Signal {
            from: peer_id.to_string(),
            data: json!({ "offer": offer }),
        }) {
            drop(peers);
            let _ = peer.close().await;
            return Err("device is not online".into());
        }
    }
    debug!(device = %device.id, "browser offer forwarded");

    let answer = match wait_answer(rx, out, &host_peer).await {
        Ok(answer) => answer,
        Err(error) => {
            let _ = peer.close().await;
            return Err(error);
        }
    };
    if let Err(error) = peer.accept_answer(answer).await {
        let _ = peer.close().await;
        return Err(format!("WebRTC answer rejected: {error}"));
    }
    if let Err(error) = peer.wait_open().await {
        let _ = peer.close().await;
        return Err(error);
    }
    send_json(out, &ServerMsg::Joined { peer: host_peer })
        .await
        .map_err(|_| "connection closed".to_string())?;
    info!(device = %device.id, "browser session bridged to the PC");
    Ok((peer.channel.clone(), peer.connection.clone()))
}

async fn wait_answer(
    rx: &mut mpsc::Receiver<ServerMsg>,
    out: &mpsc::Sender<Message>,
    host_peer: &str,
) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    loop {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err("the PC did not answer in time".into());
        };
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(ServerMsg::Signal { from, data })) => {
                // Only the PC we dialed may answer. Another peer that happens to
                // reach this connection's queue must not hijack the handshake.
                if from != host_peer {
                    continue;
                }
                if let Some(answer) = data.get("answer").and_then(|value| value.as_str()) {
                    return Ok(answer.to_string());
                }
            }
            Ok(Some(ServerMsg::Devices { list })) => {
                // A device came online or went away while negotiating; the
                // browser still wants that push.
                let _ = send_json(out, &ServerMsg::Devices { list }).await;
            }
            Ok(Some(ServerMsg::Error { message })) => return Err(message),
            Ok(Some(_)) => {}
            Ok(None) => return Err("the PC disconnected before answering".into()),
            Err(_) => return Err("the PC did not answer in time".into()),
        }
    }
}

/// Forwards data channel messages to the browser and browser frames to the PC,
/// until either side goes away.
async fn pump(
    channel: Arc<dyn DataChannel>,
    connection: Arc<dyn PeerConnection>,
    mut to_host: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Message>,
    done: mpsc::UnboundedSender<()>,
) {
    loop {
        tokio::select! {
            Some(bytes) = to_host.recv() => {
                if channel.send(BytesMut::from(&bytes[..])).await.is_err() {
                    break;
                }
            }
            event = channel.poll() => match event {
                Some(DataChannelEvent::OnMessage(message)) => {
                    if out.send(Message::Binary(message.data.into())).await.is_err() {
                        break;
                    }
                }
                Some(DataChannelEvent::OnClose) | Some(DataChannelEvent::OnClosing) | None => break,
                Some(DataChannelEvent::OnError) => break,
                Some(_) => {}
            },
        }
    }
    let _ = channel.close().await;
    let _ = connection.close().await;
    let _ = done.send(());
}

/// The relay's half of one WebRTC handshake: it creates the offer towards the
/// PC and answers are applied here. Same non-trickle rules as the native client.
struct BrowserPeer {
    connection: Arc<dyn PeerConnection>,
    channel: Arc<dyn DataChannel>,
    gathered: mpsc::Receiver<()>,
    failed: Arc<std::sync::atomic::AtomicBool>,
}

impl BrowserPeer {
    async fn new() -> anyhow::Result<Self> {
        let (gather_tx, gather_rx) = mpsc::channel::<()>(1);
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let connection = PeerConnectionBuilder::new()
            .with_configuration(
                RTCConfigurationBuilder::new()
                    .with_ice_servers(ice_servers())
                    .build(),
            )
            .with_handler(Arc::new(Handler {
                gather: gather_tx,
                failed: failed.clone(),
            }))
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
            .build()
            .await?;
        let connection: Arc<dyn PeerConnection> = Arc::new(connection);
        let channel = connection.create_data_channel(CHANNEL_LABEL, None).await?;
        Ok(Self {
            connection,
            channel,
            gathered: gather_rx,
            failed,
        })
    }

    async fn offer(&mut self) -> anyhow::Result<String> {
        let offer = self.connection.create_offer(None).await?;
        self.connection.set_local_description(offer).await?;
        if tokio::time::timeout(GATHER_TIMEOUT, self.gathered.recv())
            .await
            .is_err()
        {
            warn!("browser session ICE gathering did not finish; sending gathered candidates");
        }
        let local = self
            .connection
            .local_description()
            .await
            .ok_or_else(|| anyhow::anyhow!("WebRTC produced no local description"))?;
        Ok(local.sdp)
    }

    async fn accept_answer(&self, sdp: String) -> anyhow::Result<()> {
        self.connection
            .set_remote_description(RTCSessionDescription::answer(sdp)?)
            .await?;
        Ok(())
    }

    async fn wait_open(&self) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + CHANNEL_TIMEOUT;
        loop {
            if self.failed.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("WebRTC connection failed before the data channel opened".into());
            }
            let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now())
            else {
                return Err("the PC did not open a data channel in time".into());
            };
            match tokio::time::timeout(remaining, self.channel.poll()).await {
                Ok(Some(DataChannelEvent::OnOpen)) => return Ok(()),
                Ok(Some(DataChannelEvent::OnClose | DataChannelEvent::OnClosing)) | Ok(None) => {
                    return Err("the PC closed the data channel before it opened".into())
                }
                Ok(Some(DataChannelEvent::OnError)) => {
                    return Err("the data channel reported an error before opening".into())
                }
                Ok(Some(_)) => continue,
                Err(_) => return Err("the PC did not open a data channel in time".into()),
            }
        }
    }

    async fn close(&self) -> anyhow::Result<()> {
        self.connection.close().await?;
        Ok(())
    }
}

struct Handler {
    gather: mpsc::Sender<()>,
    failed: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gather.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if matches!(
            state,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
        ) {
            self.failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Same defaults as the PC app: STUN always, TURN when the deployment supplies
/// it through the environment.
fn ice_servers() -> Vec<RTCIceServer> {
    let mut servers = vec![RTCIceServer {
        urls: vec!["stun:stun.l.google.com:19302".to_string()],
        ..Default::default()
    }];
    let urls: Vec<String> = std::env::var("PD_TURN_URL")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .collect();
    if !urls.is_empty() {
        servers.push(RTCIceServer {
            urls,
            username: std::env::var("PD_TURN_USERNAME").unwrap_or_default(),
            credential: std::env::var("PD_TURN_CREDENTIAL").unwrap_or_default(),
        });
    }
    servers
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Registry;
    use crate::Verifier;
    use futures_util::{SinkExt, StreamExt};
    use planetdesk_core::relay::{ClientMsg, DeviceInfo, ServerMsg};
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::time::Duration;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Mutex;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::WebSocketStream;

    type Socket = WebSocketStream<TcpStream>;

    const WAIT: Duration = Duration::from_secs(5);

    /// Same stub as the TCP tests: `tok:<uid>` is accepted as `<uid>`.
    fn stub_verifier() -> Verifier {
        Arc::new(|token: &str| {
            token
                .strip_prefix("tok:")
                .filter(|uid| !uid.is_empty())
                .map(str::to_string)
                .ok_or_else(|| "bad token".to_string())
        })
    }

    fn test_ctx() -> Ctx {
        Ctx {
            peers: Arc::new(Mutex::new(HashMap::new())),
            rooms: Default::default(),
            legacy: Default::default(),
            registry: Arc::new(Mutex::new(Registry::open(None))),
            verifier: stub_verifier(),
            connections: Arc::new(tokio::sync::Semaphore::new(crate::MAX_CONNECTIONS)),
            per_ip: Default::default(),
            auth_limit: Arc::new(tokio::sync::Semaphore::new(crate::MAX_CONCURRENT_AUTH)),
        }
    }

    /// A plain-TCP browser listener; the TLS wrapper is only a different stream.
    async fn relay() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let ctx = test_ctx();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(serve_ws(socket, ctx.clone()));
            }
        });
        addr
    }

    async fn browser(addr: SocketAddr) -> Socket {
        let stream = TcpStream::connect(addr).await.expect("tcp");
        let (socket, _) = tokio_tungstenite::client_async(format!("ws://{addr}/"), stream)
            .await
            .expect("websocket handshake");
        socket
    }

    /// Both ports share one `Ctx`, exactly like a deployment that serves the
    /// PC protocol and the browser websocket side by side. The PC port is the
    /// only way to publish a device, so a mixed test needs both.
    async fn relay_with_pc_port() -> (SocketAddr, SocketAddr) {
        let ctx = test_ctx();
        let browser_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let browser_addr = browser_listener.local_addr().expect("addr");
        let pc_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let pc_addr = pc_listener.local_addr().expect("addr");

        let ws_ctx = ctx.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = browser_listener.accept().await {
                tokio::spawn(serve_ws(socket, ws_ctx.clone()));
            }
        });
        tokio::spawn(async move {
            let _ = crate::serve_all(pc_listener, ctx, None).await;
        });
        (browser_addr, pc_addr)
    }

    async fn send(socket: &mut Socket, msg: ClientMsg) {
        socket
            .send(Message::Text(serde_json::to_string(&msg).unwrap()))
            .await
            .expect("send");
    }

    async fn recv(socket: &mut Socket) -> ServerMsg {
        loop {
            let message = tokio::time::timeout(WAIT, socket.next())
                .await
                .expect("relay went quiet")
                .expect("relay closed the socket")
                .expect("websocket error");
            match message {
                Message::Text(text) => return serde_json::from_str(&text).expect("server message"),
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected websocket message: {other:?}"),
            }
        }
    }

    async fn signed_in(addr: SocketAddr, uid: &str) -> Socket {
        let mut socket = browser(addr).await;
        send(
            &mut socket,
            ClientMsg::Auth {
                id_token: format!("tok:{uid}"),
            },
        )
        .await;
        match recv(&mut socket).await {
            ServerMsg::Authed { uid: got } => assert_eq!(got, uid),
            other => panic!("unexpected {other:?}"),
        }
        socket
    }

    fn device(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            os: "windows".into(),
            address: "10.0.0.5:47820".into(),
            webtransport_cert_hash: String::new(),
            lan_cert_hash: String::new(),
            mac: String::new(),
            broadcast: String::new(),
            version: String::new(),
        }
    }

    #[tokio::test]
    async fn a_browser_must_sign_in_before_it_can_see_devices() {
        let addr = relay().await;
        let mut socket = browser(addr).await;
        send(&mut socket, ClientMsg::Subscribe).await;
        match recv(&mut socket).await {
            ServerMsg::Error { message } => assert!(message.contains("auth required")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_browser_cannot_publish_a_device() {
        let addr = relay().await;
        let mut socket = signed_in(addr, "alice").await;
        send(
            &mut socket,
            ClientMsg::Publish {
                device: device("d1", "Desk"),
            },
        )
        .await;
        match recv(&mut socket).await {
            ServerMsg::Error { message } => assert!(message.contains("cannot publish")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_bad_token_is_refused_and_the_socket_stays_usable_for_a_retry() {
        let addr = relay().await;
        let mut socket = browser(addr).await;
        send(
            &mut socket,
            ClientMsg::Auth {
                id_token: "nope".into(),
            },
        )
        .await;
        match recv(&mut socket).await {
            ServerMsg::Error { message } => assert!(message.contains("authentication failed")),
            other => panic!("unexpected {other:?}"),
        }
        send(
            &mut socket,
            ClientMsg::Auth {
                id_token: "tok:alice".into(),
            },
        )
        .await;
        assert!(matches!(recv(&mut socket).await, ServerMsg::Authed { .. }));
    }

    #[tokio::test]
    async fn subscribing_pushes_only_the_signed_in_accounts_devices() {
        let (addr, pc_addr) = relay_with_pc_port().await;
        // Register and publish a device for `alice` through the PC path.
        let mut pc = planetdesk_core::relay::connect(&pc_addr.to_string())
            .await
            .expect("connect");
        pc.sender()
            .send(ClientMsg::Auth {
                id_token: "tok:alice".into(),
            })
            .unwrap();
        loop {
            match pc.recv().await {
                Some(ServerMsg::Authed { .. }) => break,
                Some(ServerMsg::Devices { .. }) => continue,
                other => panic!("unexpected {other:?}"),
            }
        }
        // Only a subscriber receives pushes, and this connection stands in for
        // the PC app, which subscribes so it can adopt a renamed device.
        pc.sender().send(ClientMsg::Subscribe).unwrap();
        assert!(matches!(pc.recv().await, Some(ServerMsg::Devices { .. })));
        pc.sender()
            .send(ClientMsg::Publish {
                device: device("d1", "Desk"),
            })
            .unwrap();
        match pc.recv().await {
            Some(ServerMsg::Devices { list }) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].info.id, "d1");
            }
            other => panic!("unexpected {other:?}"),
        }

        let mut browser_socket = signed_in(addr, "alice").await;
        send(&mut browser_socket, ClientMsg::Subscribe).await;
        match recv(&mut browser_socket).await {
            ServerMsg::Devices { list } => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].info.id, "d1");
                assert!(list[0].online);
            }
            other => panic!("unexpected {other:?}"),
        }

        // Another account must not see it.
        let mut mallory = signed_in(addr, "mallory").await;
        send(&mut mallory, ClientMsg::Subscribe).await;
        match recv(&mut mallory).await {
            ServerMsg::Devices { list } => assert!(list.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn dialing_an_offline_device_is_refused_before_any_negotiation() {
        let addr = relay().await;
        let mut socket = signed_in(addr, "alice").await;
        send(
            &mut socket,
            ClientMsg::Dial {
                device_id: "d1".into(),
            },
        )
        .await;
        match recv(&mut socket).await {
            ServerMsg::Error { message } => assert_eq!(message, "device is not online"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_overlong_line_closes_the_browser_socket() {
        let addr = relay().await;
        let mut socket = signed_in(addr, "alice").await;
        let huge = "x".repeat(MAX_LINE_LEN + 1);
        socket
            .send(Message::Text(format!(
                "{{\"t\":\"rename\",\"id\":\"d1\",\"name\":\"{huge}\"}}"
            )))
            .await
            .expect("send");
        match recv(&mut socket).await {
            ServerMsg::Error { message } => assert_eq!(message, "line too long"),
            other => panic!("unexpected {other:?}"),
        }
        let closed = match tokio::time::timeout(WAIT, socket.next())
            .await
            .expect("relay kept the socket open")
        {
            None | Some(Ok(Message::Close(_))) => true,
            Some(Ok(Message::Text(_))) => false,
            Some(other) => panic!("unexpected {other:?}"),
        };
        assert!(
            closed,
            "the relay must drop a socket that sent an overlong line"
        );
    }

    #[tokio::test]
    async fn binary_before_a_session_is_refused_instead_of_buffered() {
        let addr = relay().await;
        let mut socket = signed_in(addr, "alice").await;
        socket
            .send(Message::Binary(vec![0u8, 0, 0, 0, 1]))
            .await
            .expect("send");
        match recv(&mut socket).await {
            ServerMsg::Error { message } => assert!(message.contains("not connected")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn only_the_dialed_host_can_answer_the_offer() {
        let (tx, mut rx) = mpsc::channel::<ServerMsg>(4);
        let (out, mut out_rx) = mpsc::channel::<Message>(4);
        tx.send(ServerMsg::Signal {
            from: "intruder".into(),
            data: json!({ "answer": "evil" }),
        })
        .await
        .expect("queue intruder answer");
        tx.send(ServerMsg::Signal {
            from: "host".into(),
            data: json!({ "answer": "good" }),
        })
        .await
        .expect("queue host answer");

        let answer = wait_answer(&mut rx, &out, "host").await.expect("answer");
        assert_eq!(answer, "good");
        assert!(out_rx.try_recv().is_err(), "nothing should be relayed back");
    }

    #[tokio::test]
    async fn a_message_past_the_websocket_limit_is_refused() {
        let addr = relay().await;
        let mut socket = browser(addr).await;
        let huge = "x".repeat(MAX_WS_MESSAGE + 1);
        match socket.send(Message::Text(huge)).await {
            Ok(()) => {}
            Err(error) => panic!("client could not send: {error}"),
        }
        match tokio::time::timeout(WAIT, socket.next()).await {
            Ok(None) | Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) => {}
            Ok(Some(Ok(Message::Text(text)))) => {
                panic!("relay accepted an oversized message ({} bytes)", text.len())
            }
            Ok(Some(Ok(other))) => panic!("unexpected {other:?}"),
            Err(_) => panic!("the relay neither refused nor closed the socket"),
        }
    }
}
