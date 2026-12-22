//! PlanetDesk signaling and presence hub.
//!
//! Newline-delimited JSON over TCP. Three flows share the socket:
//!
//! * Rooms: a controller creates a room and receives a token; a host joins
//!   with that token.
//! * Assistance: a host claims its public device ID while a one-time code is
//!   armed, and a helper looks that ID up. The relay only routes; the code is
//!   never sent here.
//! * Account presence: a signed-in host proves its Firebase ID token offline,
//!   publishes its device, and a signed-in controller subscribes to the pushed
//!   list and dials one of its own online PCs. This replaces Firestore device
//!   documents and signaling for the PC app, so steady state costs zero
//!   Firestore reads and writes.
//!
//! Wire messages:
//!   {"t":"create"}                            -> {"t":"created","room":"ABC123","host_token":"..."}
//!   {"t":"join","room":"ABC123","token":""}   -> {"t":"joined","peer":"..."}
//!   {"t":"register","device_id":"123456789"}  -> {"t":"registered"}
//!   {"t":"lookup","device_id":"123456789"}    -> {"t":"found","peer":"..."} and the host gets {"t":"joined","peer":"..."}
//!   {"t":"signal","to":"peer-id","data":{...}}-> {"t":"signal","from":"peer-id","data":{...}}
//!   {"t":"auth","id_token":"..."}             -> {"t":"authed","uid":"..."} or an error
//!   {"t":"publish","device":{...}}            -> pushed to that uid's subscribers
//!   {"t":"subscribe"}                         -> {"t":"devices","list":[...]} now and on every change
//!   {"t":"rename","id":"...","name":"..."}    -> {"t":"renamed",...} to subscribers and the host
//!   {"t":"forget","id":"..."}                  -> pushed to that uid's subscribers
//!   {"t":"dial","device_id":"..."}            -> {"t":"found","peer":"..."} here, {"t":"joined","peer":"..."} at the host
//!   {"t":"wake","device_id":"..."}            -> {"t":"wake",...} at a same-subnet host, {"t":"wakeresult",...} here
//!   {"t":"leave"}                             -> {"t":"left"}

mod auth;
mod registry;
mod ws;

use anyhow::Result;
use planetdesk_core::relay::{valid_device_id, ClientMsg, ServerMsg, MAX_LINE_LEN};
use registry::Registry;
use std::collections::HashMap;
use std::io::BufReader as StdBufReader;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

/// TCP signaling. LAN discovery uses the same number on UDP, so both can run
/// on one machine without a conflict.
pub const DEFAULT_PORT: u16 = 47821;

/// Messages one connection may send per second. A publish, a rename and a few
/// signals are all a well-behaved client needs; the cap keeps one socket from
/// monopolizing the registry.
const MAX_MESSAGES_PER_SEC: u32 = 60;

/// Wake requests one connection may make per minute. A magic packet is cheap
/// but flooding the same-subnet helper should be refused well before the
/// general per-second message cap.
const MAX_WAKE_REQUESTS_PER_MIN: u32 = 4;

/// Peers one connection may exchange signalling with. Pairing happens on dial
/// or lookup, so a bounded list is plenty; the cap stops a peer that dials in a
/// loop from growing another peer's list.
const MAX_LINKED_PEERS: usize = 32;

/// How often the debounced state file is flushed, when it is dirty.
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

/// How long a client may take to send the first byte before the accept task
/// stops waiting to tell a TLS handshake from a plain JSON line.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound on a TLS handshake and on the websocket upgrade, so a peer that
/// opens a socket and stalls cannot pin a task (and a connection slot) forever.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Concurrent connections the relay accepts. The relay keeps a small amount of
/// state per peer, so this is what stops a flood from exhausting memory or the
/// process's file descriptors.
const MAX_CONNECTIONS: usize = 1024;

/// Connections one source address may hold on a directly exposed port. A single
/// host opening sockets it never uses must not be able to take every global
/// slot. Loopback is exempt: behind a reverse proxy every browser shares it.
const MAX_CONNECTIONS_PER_IP: usize = 24;

/// Concurrent Firebase token verifications. Each one is a blocking RSA check
/// that may also fetch Google's keys, so an auth flood must not be able to
/// occupy every blocking thread at once.
const MAX_CONCURRENT_AUTH: usize = 16;

/// How many messages may be queued for one peer. A client that stops reading
/// loses pushes past this point instead of growing the relay's memory without
/// bound (`try_send` below).
const PEER_QUEUE_CAPACITY: usize = 64;

/// Peers one legacy room may hold. The room is a rendezvous point, not a
/// broadcast group; the cap keeps a token holder from growing it forever.
const MAX_ROOM_PEERS: usize = 16;

/// Returns the uid for a valid Firebase ID token. Blocking; the connection
/// task calls it on the blocking pool. A stub replaces it in tests.
type Verifier = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// Clonable send half with a bounded queue. `send` reports whether the message
/// was queued so callers that need delivery (negotiation) can react, while
/// fire-and-forget pushes simply drop on a stuck client.
#[derive(Clone)]
struct PeerSender(mpsc::Sender<ServerMsg>);

/// The fixed part of a refusal. Details after the colon may quote client input,
/// so they go back to the client but never into the log.
fn refusal_reason(message: &str) -> &str {
    message.split(':').next().unwrap_or_default()
}

#[cfg(test)]
#[test]
fn refusal_reason_drops_client_input() {
    assert_eq!(refusal_reason("bad message: invalid type: string secret"), "bad message");
    assert_eq!(refusal_reason("device is not online"), "device is not online");
}

impl PeerSender {
    fn send(&self, msg: ServerMsg) -> bool {
        if let ServerMsg::Error { message } = &msg {
            warn!(reason = refusal_reason(message), "refused a client request");
        }
        self.0.try_send(msg).is_ok()
    }
}

struct Peer {
    tx: PeerSender,
    room: Option<String>,
    /// Peers this connection has been paired with. Only a paired peer may send
    /// it signalling, so an unrelated connection cannot inject an offer into a
    /// session in progress.
    linked: Vec<String>,
    /// Public assistance device ID this connection claimed, if any.
    device: Option<String>,
    uid: Option<String>,
    /// Account device id this connection publishes, if any.
    publish: Option<String>,
    /// Receives every pushed device list for `uid`.
    subscribed: bool,
    limit: RateLimit,
    wake_limit: RateLimit,
}

impl Peer {
    fn new(tx: PeerSender) -> Self {
        Self {
            tx,
            room: None,
            linked: Vec::new(),
            device: None,
            uid: None,
            publish: None,
            subscribed: false,
            limit: RateLimit::default(),
            wake_limit: RateLimit::new(
                MAX_WAKE_REQUESTS_PER_MIN,
                Duration::from_secs(60),
            ),
        }
    }
}

#[derive(Debug)]
struct RateLimit {
    window: Instant,
    count: u32,
    max: u32,
    span: Duration,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self::new(MAX_MESSAGES_PER_SEC, Duration::from_secs(1))
    }
}

impl RateLimit {
    fn new(max: u32, span: Duration) -> Self {
        Self {
            window: Instant::now(),
            count: 0,
            max,
            span,
        }
    }

    fn allow(&mut self) -> bool {
        let now = Instant::now();
        if now.duration_since(self.window) >= self.span {
            self.window = now;
            self.count = 0;
        }
        self.count += 1;
        self.count <= self.max
    }
}

type Peers = Arc<Mutex<HashMap<String, Peer>>>;
type Rooms = Arc<Mutex<HashMap<String, Room>>>;
/// Assistance device ID -> host peer. Unchanged from before accounts existed.
type LegacyDevices = Arc<Mutex<HashMap<String, String>>>;
type RegistryCell = Arc<Mutex<Registry>>;

#[derive(Default)]
struct Room {
    host_token: String,
    peers: Vec<String>,
}

#[derive(Clone)]
struct Ctx {
    peers: Peers,
    rooms: Rooms,
    legacy: LegacyDevices,
    registry: RegistryCell,
    verifier: Verifier,
    /// One permit per live connection; the accept loops refuse new sockets
    /// while it is exhausted.
    connections: Arc<tokio::sync::Semaphore>,
    /// Live connections per source address, for the ports that face the
    /// internet directly rather than a local reverse proxy.
    per_ip: Arc<std::sync::Mutex<HashMap<IpAddr, usize>>>,
    /// One permit per in-flight token verification.
    auth_limit: Arc<tokio::sync::Semaphore>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let addr = std::env::var("PD_RELAY_BIND").unwrap_or_else(|_| "0.0.0.0".to_string());
    let port = std::env::var("PD_RELAY_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let listener = TcpListener::bind((addr.as_str(), port)).await?;
    info!(port, "planetdesk-relay listening");

    let project = std::env::var("PD_FIREBASE_PROJECT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let verifier: Verifier = match project {
        Some(project) => {
            info!(%project, "verifying Firebase ID tokens offline");
            let verifier = Arc::new(auth::Verifier::new(project));
            Arc::new(move |token: &str| verifier.verify(token))
        }
        None => {
            warn!("PD_FIREBASE_PROJECT is not set; account Auth will be refused");
            Arc::new(|_: &str| Err("the relay has no PD_FIREBASE_PROJECT configured".to_string()))
        }
    };

    let state_path = std::env::var("PD_RELAY_STATE")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("relay-state.json"));
    info!(path = %state_path.display(), "device registry state file");

    let ctx = Ctx {
        peers: Default::default(),
        rooms: Default::default(),
        legacy: Default::default(),
        registry: Arc::new(Mutex::new(Registry::open(Some(state_path)))),
        verifier,
        connections: Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS)),
        per_ip: Default::default(),
        auth_limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_AUTH)),
    };

    // Debounced persistence: a publish/rename/forget only marks the registry
    // dirty, and this slow task writes it at most every couple of seconds.
    spawn_saver(ctx.registry.clone());

    // The website needs a TLS WebSocket. Two deployments are supported:
    // * a certificate on this process (`PD_RELAY_TLS_CERT`/`_KEY`), either
    //   multiplexed onto the main port by sniffing the TLS record byte, or on
    //   its own port (`PD_RELAY_WS_TLS_PORT`);
    // * a reverse proxy that terminates TLS, which reaches the plain listener
    //   on `PD_RELAY_WS_PORT` (loopback by default).
    let acceptor = match tls_config_from_env() {
        Ok(acceptor) => acceptor,
        Err(error) => {
            warn!(%error, "TLS is not available for the browser transport");
            None
        }
    };

    if let Ok(port) = std::env::var("PD_RELAY_WS_PORT") {
        let port: u16 = port
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("PD_RELAY_WS_PORT must be a port number"))?;
        let bind = std::env::var("PD_RELAY_WS_BIND").unwrap_or_else(|_| "127.0.0.1".to_string());
        let listener = TcpListener::bind((bind.as_str(), port)).await?;
        info!(port, %bind, "browser websocket listening (plain, for a reverse proxy)");
        let ctx = ctx.clone();
        tokio::spawn(async move {
            if let Err(error) = serve_ws_all(listener, ctx).await {
                warn!(%error, "browser websocket listener stopped");
            }
        });
    }

    if let Some(acceptor) = acceptor.clone() {
        if let Ok(port) = std::env::var("PD_RELAY_WS_TLS_PORT") {
            let port: u16 = port
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("PD_RELAY_WS_TLS_PORT must be a port number"))?;
            let bind = std::env::var("PD_RELAY_WS_BIND").unwrap_or_else(|_| "0.0.0.0".to_string());
            let listener = TcpListener::bind((bind.as_str(), port)).await?;
            info!(port, %bind, "browser websocket listening (TLS)");
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if let Err(error) = serve_tls_all(listener, ctx, acceptor).await {
                    warn!(%error, "browser TLS listener stopped");
                }
            });
        }
    }

    let mux = acceptor.is_some()
        && std::env::var("PD_RELAY_TLS_MUX").map_or(true, |value| value.trim() != "0");
    if mux {
        info!("main port accepts both plain relay clients and TLS websockets");
    }
    serve_all(listener, ctx, if mux { acceptor } else { None }).await
}

/// Reads `PD_RELAY_TLS_CERT`/`PD_RELAY_TLS_KEY` when both are set.
fn tls_config_from_env() -> Result<Option<TlsAcceptor>> {
    let cert = std::env::var("PD_RELAY_TLS_CERT").unwrap_or_default();
    let key = std::env::var("PD_RELAY_TLS_KEY").unwrap_or_default();
    if cert.trim().is_empty() || key.trim().is_empty() {
        return Ok(None);
    }
    let certs: Vec<_> =
        rustls_pemfile::certs(&mut StdBufReader::new(std::fs::File::open(cert.trim())?))
            .collect::<std::result::Result<_, _>>()?;
    if certs.is_empty() {
        anyhow::bail!("the TLS certificate chain is empty");
    }
    let key =
        rustls_pemfile::private_key(&mut StdBufReader::new(std::fs::File::open(key.trim())?))?
            .ok_or_else(|| anyhow::anyhow!("the TLS key file has no private key"))?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(certs, key)?;
    Ok(Some(TlsAcceptor::from(Arc::new(config))))
}

fn spawn_saver(registry: RegistryCell) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SAVE_INTERVAL).await;
            let result = registry.lock().await.save_if_dirty();
            if let Err(e) = result {
                warn!(error = %e, "could not write relay state");
            }
        }
    });
}

async fn serve_all(listener: TcpListener, ctx: Ctx, tls: Option<TlsAcceptor>) -> Result<()> {
    loop {
        let (sock, addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                // A transient accept error (EMFILE, ECONNABORTED) must not end
                // the listener and take the whole relay offline.
                warn!(%error, "accept failed; retrying");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Some(slot) = admit(&ctx, addr, Some(MAX_CONNECTIONS_PER_IP)).await else {
            continue;
        };
        let ctx = ctx.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            let _slot = slot;
            // The two protocols share one public port: a TLS ClientHello starts
            // with the handshake record type 0x16, while a relay client starts
            // with a JSON `{`. `peek` leaves the bytes for whichever parser runs
            // next.
            if let Some(acceptor) = tls {
                let mut first = [0u8; 1];
                let looks_like_tls = matches!(
                    tokio::time::timeout(FIRST_BYTE_TIMEOUT, sock.peek(&mut first)).await,
                    Ok(Ok(1)) if first[0] == 0x16
                );
                if looks_like_tls {
                    match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(sock)).await {
                        Ok(Ok(stream)) => {
                            info!(%addr, "peer connected over TLS websocket");
                            ws::serve_ws(stream, ctx).await;
                        }
                        Ok(Err(error)) => debug!(%addr, %error, "TLS handshake failed"),
                        Err(_) => debug!(%addr, "TLS handshake timed out"),
                    }
                    return;
                }
            }
            info!(%addr, "peer connected");
            serve(sock, ctx).await;
        });
    }
}

async fn serve_ws_all(listener: TcpListener, ctx: Ctx) -> Result<()> {
    loop {
        let (sock, addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                warn!(%error, "websocket accept failed; retrying");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Some(slot) = admit(&ctx, addr, None).await else {
            continue;
        };
        debug!(%addr, "browser websocket accepted");
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let _slot = slot;
            ws::serve_ws(sock, ctx).await;
        });
    }
}

async fn serve_tls_all(listener: TcpListener, ctx: Ctx, acceptor: TlsAcceptor) -> Result<()> {
    loop {
        let (sock, addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                warn!(%error, "TLS accept failed; retrying");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Some(slot) = admit(&ctx, addr, Some(MAX_CONNECTIONS_PER_IP)).await else {
            continue;
        };
        let ctx = ctx.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            let _slot = slot;
            match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(sock)).await {
                Ok(Ok(stream)) => ws::serve_ws(stream, ctx).await,
                Ok(Err(error)) => debug!(%addr, %error, "TLS handshake failed"),
                Err(_) => debug!(%addr, "TLS handshake timed out"),
            }
        });
    }
}

/// Holds a connection slot until the connection task ends. Dropping it frees
/// both the global permit and the per-address count, even when the task panics.
struct ConnectionGuard {
    _permit: tokio::sync::OwnedSemaphorePermit,
    counted: Option<IpAddr>,
    per_ip: Arc<std::sync::Mutex<HashMap<IpAddr, usize>>>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        let Some(ip) = self.counted else {
            return;
        };
        let mut per_ip = self
            .per_ip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = per_ip.get_mut(&ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                per_ip.remove(&ip);
            }
        }
    }
}

/// Takes a connection slot, or refuses the socket when the relay is already at
/// its global or per-address limit. Dropping `sock` closes it immediately.
///
/// `per_ip_limit` is `None` for the loopback listener a reverse proxy uses: the
/// proxy's address would otherwise be counted once for every browser.
async fn admit(
    ctx: &Ctx,
    addr: std::net::SocketAddr,
    per_ip_limit: Option<usize>,
) -> Option<ConnectionGuard> {
    let permit = match ctx.connections.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            debug!(%addr, "refusing connection: at capacity");
            return None;
        }
    };
    let mut counted = None;
    if let Some(limit) = per_ip_limit {
        if !addr.ip().is_loopback() {
            let ip = addr.ip();
            let mut per_ip = ctx
                .per_ip
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let count = per_ip.entry(ip).or_insert(0);
            if *count >= limit {
                debug!(%addr, "refusing connection: too many from this address");
                return None;
            }
            *count += 1;
            counted = Some(ip);
        }
    }
    Some(ConnectionGuard {
        _permit: permit,
        counted,
        per_ip: ctx.per_ip.clone(),
    })
}

async fn serve(sock: TcpStream, ctx: Ctx) {
    let peer_id = rand::random::<u64>().to_string();
    let (tx, mut rx) = mpsc::channel::<ServerMsg>(PEER_QUEUE_CAPACITY);
    let tx = PeerSender(tx);
    ctx.peers
        .lock()
        .await
        .insert(peer_id.clone(), Peer::new(tx.clone()));

    let (read, mut write) = sock.into_split();
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let mut line = serde_json::to_vec(&msg).unwrap_or_default();
            line.push(b'\n');
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
    });

    let mut reader = BufReader::new(read);
    loop {
        let line = match read_line_bounded(&mut reader, MAX_LINE_LEN).await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(reason) => {
                let _ = send_error(&ctx, &peer_id, reason).await;
                break;
            }
        };
        if rl_blocked(&ctx, &peer_id).await {
            let _ = send_error(&ctx, &peer_id, "rate limited").await;
            break;
        }
        let msg: ClientMsg = match serde_json::from_slice(&line) {
            Ok(msg) => msg,
            Err(e) => {
                let _ = send_error(&ctx, &peer_id, &format!("bad message: {e}")).await;
                continue;
            }
        };
        if !handle(msg, &ctx, &peer_id, &tx).await {
            break;
        }
    }

    let removed = take_peer(&ctx, &peer_id).await;
    if let Some(peer) = removed {
        if let Some(room) = peer.room {
            leave_room(&mut *ctx.rooms.lock().await, &peer_id, &room);
        }
        if let Some(device) = peer.device {
            let mut legacy = ctx.legacy.lock().await;
            if legacy.get(&device).is_some_and(|owner| owner == &peer_id) {
                legacy.remove(&device);
            }
            warn!(%peer_id, "peer disconnected, assistance registration released");
        }
        if let (Some(uid), Some(device_id)) = (peer.uid, peer.publish) {
            ctx.registry
                .lock()
                .await
                .unpublish(&uid, &peer_id, &device_id);
            push_devices(&ctx, &uid).await;
        }
    }
    info!(%peer_id, "peer disconnected");
}

/// Handles one message. Returns false when the connection should close.
async fn handle(msg: ClientMsg, ctx: &Ctx, peer_id: &str, tx: &PeerSender) -> bool {
    match msg {
        ClientMsg::Create => {
            let token = format!("{:016x}", rand::random::<u64>());
            // A connection owns at most one room. Releasing the previous one
            // here stops repeated `create` calls from leaking rooms forever.
            let previous = ctx
                .peers
                .lock()
                .await
                .get(peer_id)
                .and_then(|peer| peer.room.clone());
            let code = {
                let mut rooms = ctx.rooms.lock().await;
                if let Some(previous) = &previous {
                    leave_room(&mut rooms, peer_id, previous);
                }
                // A collision would silently displace another host's room, so
                // keep drawing until the code is free.
                let code = loop {
                    let code = random_room_code();
                    if !rooms.contains_key(&code) {
                        break code;
                    }
                };
                rooms.insert(
                    code.clone(),
                    Room {
                        host_token: token.clone(),
                        peers: vec![peer_id.to_string()],
                    },
                );
                code
            };
            if let Some(peer) = ctx.peers.lock().await.get_mut(peer_id) {
                peer.room = Some(code.clone());
            }
            let _ = tx.send(ServerMsg::Created {
                room: code,
                host_token: token,
            });
        }
        ClientMsg::Join { room, token } => {
            let previous = ctx
                .peers
                .lock()
                .await
                .get(peer_id)
                .and_then(|peer| peer.room.clone());
            let others = {
                let mut rooms = ctx.rooms.lock().await;
                if !rooms.get(&room).is_some_and(|r| r.host_token == token) {
                    None
                } else {
                    let already = rooms
                        .get(&room)
                        .is_some_and(|r| r.peers.iter().any(|p| p == peer_id));
                    if !already
                        && rooms
                            .get(&room)
                            .is_some_and(|r| r.peers.len() >= MAX_ROOM_PEERS)
                    {
                        let _ = tx.send(ServerMsg::Error {
                            message: "room is full".into(),
                        });
                        return true;
                    }
                    if let Some(previous) = &previous {
                        if previous != &room {
                            leave_room(&mut rooms, peer_id, previous);
                        }
                    }
                    let r = rooms.get_mut(&room).expect("room verified above");
                    if !r.peers.iter().any(|p| p == peer_id) {
                        r.peers.push(peer_id.to_string());
                    }
                    Some(r.peers.clone())
                }
            };
            match others {
                Some(others) => {
                    if let Some(peer) = ctx.peers.lock().await.get_mut(peer_id) {
                        peer.room = Some(room.clone());
                    }
                    for other in others.iter().filter(|o| **o != peer_id) {
                        if let Some(peer) = ctx.peers.lock().await.get(other) {
                            let _ = peer.tx.send(ServerMsg::Joined {
                                peer: peer_id.to_string(),
                            });
                        }
                    }
                    let _ = tx.send(ServerMsg::Joined { peer: room });
                }
                None => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "invalid room or token".into(),
                    });
                }
            }
        }
        ClientMsg::Register { device_id } => {
            if !valid_device_id(&device_id) {
                let _ = tx.send(ServerMsg::Error {
                    message: "invalid device id".into(),
                });
                return true;
            }
            // One connection claims one assistance id. Dropping the previous
            // claim here keeps `legacy` from growing with every `register`.
            let previous = ctx
                .peers
                .lock()
                .await
                .get(peer_id)
                .and_then(|peer| peer.device.clone());
            let mut legacy = ctx.legacy.lock().await;
            let taken = legacy.get(&device_id).is_some_and(|owner| owner != peer_id);
            if taken {
                // Never displace a live host.
                let _ = tx.send(ServerMsg::Error {
                    message: "device id already registered".into(),
                });
                return true;
            }
            if let Some(previous) = previous {
                if previous != device_id
                    && legacy.get(&previous).is_some_and(|owner| owner == peer_id)
                {
                    legacy.remove(&previous);
                }
            }
            legacy.insert(device_id.clone(), peer_id.to_string());
            drop(legacy);
            if let Some(peer) = ctx.peers.lock().await.get_mut(peer_id) {
                peer.device = Some(device_id);
            }
            let _ = tx.send(ServerMsg::Registered);
        }
        ClientMsg::Lookup { device_id } => {
            if !valid_device_id(&device_id) {
                let _ = tx.send(ServerMsg::Error {
                    message: "invalid device id".into(),
                });
                return true;
            }
            let host = ctx.legacy.lock().await.get(&device_id).cloned();
            match host {
                Some(host) if host != peer_id => {
                    link_peers(ctx, peer_id, &host).await;
                    if let Some(peer) = ctx.peers.lock().await.get(&host) {
                        let _ = peer.tx.send(ServerMsg::Joined {
                            peer: peer_id.to_string(),
                        });
                    }
                    let _ = tx.send(ServerMsg::Found { peer: host });
                }
                _ => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "device not available".into(),
                    });
                }
            }
        }
        ClientMsg::Auth { id_token } => {
            if id_token.trim().is_empty() {
                let _ = tx.send(ServerMsg::Error {
                    message: "no account token".into(),
                });
                return true;
            }
            let verifier = ctx.verifier.clone();
            // Bound concurrent verifications: each is a blocking RSA check that
            // may fetch Google's keys, so an auth flood cannot occupy every
            // blocking thread. A refused attempt leaves the socket usable.
            let permit = match ctx.auth_limit.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "authentication is busy, retry shortly".into(),
                    });
                    return true;
                }
            };
            let verified = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                verifier(&id_token)
            })
            .await;
            let uid = match verified {
                Ok(Ok(uid)) => uid,
                Ok(Err(e)) => {
                    let _ = tx.send(ServerMsg::Error {
                        message: format!("authentication failed: {e}"),
                    });
                    return true;
                }
                Err(e) => {
                    warn!(error = %e, "token verification task failed");
                    let _ = tx.send(ServerMsg::Error {
                        message: "authentication unavailable".into(),
                    });
                    return true;
                }
            };
            let mut peers = ctx.peers.lock().await;
            if let Some(peer) = peers.get_mut(peer_id) {
                if peer.uid.as_deref().is_some_and(|current| current != uid)
                    && peer.publish.is_some()
                {
                    let _ = peer.tx.send(ServerMsg::Error {
                        message: "this connection already publishes for another account".into(),
                    });
                } else {
                    peer.uid = Some(uid.clone());
                    let _ = peer.tx.send(ServerMsg::Authed { uid });
                }
            }
        }
        ClientMsg::Publish { device } => {
            let Some(uid) = peer_uid(ctx, peer_id).await else {
                let _ = tx.send(ServerMsg::Error {
                    message: "auth required before publish".into(),
                });
                return true;
            };
            if let Some(existing) = peer_publish(ctx, peer_id).await {
                if existing != device.id {
                    let _ = tx.send(ServerMsg::Error {
                        message: "this connection already publishes another device".into(),
                    });
                    return true;
                }
            }
            // Bound to a variable so the guard is released before the push,
            // which locks the registry again.
            let published = ctx.registry.lock().await.publish(&uid, peer_id, device);
            match published {
                Ok(info) => {
                    if let Some(peer) = ctx.peers.lock().await.get_mut(peer_id) {
                        peer.publish = Some(info.id.clone());
                    }
                    debug!(device = %info.id, %uid, "device published");
                    push_devices(ctx, &uid).await;
                }
                Err(e) => {
                    let _ = tx.send(ServerMsg::Error { message: e });
                }
            }
        }
        ClientMsg::Subscribe => {
            let Some(uid) = peer_uid(ctx, peer_id).await else {
                let _ = tx.send(ServerMsg::Error {
                    message: "auth required before subscribe".into(),
                });
                return true;
            };
            if let Some(peer) = ctx.peers.lock().await.get_mut(peer_id) {
                peer.subscribed = true;
            }
            let list = ctx.registry.lock().await.list(&uid);
            let _ = tx.send(ServerMsg::Devices { list });
        }
        ClientMsg::Rename { id, name } => {
            let Some(uid) = peer_uid(ctx, peer_id).await else {
                let _ = tx.send(ServerMsg::Error {
                    message: "auth required before rename".into(),
                });
                return true;
            };
            let renamed = ctx.registry.lock().await.rename(&uid, &id, &name);
            match renamed {
                Ok(name) => {
                    // Subscribers see the new list; the publishing host (which
                    // may be this same connection) adopts the stored name.
                    push_devices(ctx, &uid).await;
                    let peers = ctx.peers.lock().await;
                    for peer in peers.values() {
                        if peer.uid.as_deref() == Some(uid.as_str())
                            && (peer.publish.as_deref() == Some(id.as_str()) || peer.subscribed)
                        {
                            let _ = peer.tx.send(ServerMsg::Renamed {
                                id: id.clone(),
                                name: name.clone(),
                            });
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(ServerMsg::Error { message: e });
                }
            }
        }
        ClientMsg::Forget { id } => {
            let Some(uid) = peer_uid(ctx, peer_id).await else {
                let _ = tx.send(ServerMsg::Error {
                    message: "auth required before forget".into(),
                });
                return true;
            };
            let forgotten = ctx.registry.lock().await.forget(&uid, &id);
            match forgotten {
                Ok(true) => push_devices(ctx, &uid).await,
                Ok(false) => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "no such device".into(),
                    });
                }
                Err(e) => {
                    let _ = tx.send(ServerMsg::Error { message: e });
                }
            }
        }
        ClientMsg::Dial { device_id } => {
            let Some(uid) = peer_uid(ctx, peer_id).await else {
                let _ = tx.send(ServerMsg::Error {
                    message: "auth required before dial".into(),
                });
                return true;
            };
            // The registry lookup is account-scoped: a uid can never resolve
            // another account's device, so this also enforces isolation.
            let target = ctx.registry.lock().await.dial(&uid, &device_id);
            match target {
                Some((_device, host)) if host == peer_id => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "cannot dial this connection".into(),
                    });
                }
                Some((device, host)) => {
                    link_peers(ctx, peer_id, &host).await;
                    if let Some(host_peer) = ctx.peers.lock().await.get(&host) {
                        let _ = host_peer.tx.send(ServerMsg::Joined {
                            peer: peer_id.to_string(),
                        });
                    }
                    let _ = tx.send(ServerMsg::Found { peer: host });
                    debug!(device = %device.id, "controller dialed a device");
                }
                None => {
                    let _ = tx.send(ServerMsg::Error {
                        message: "device is not online".into(),
                    });
                }
            }
        }
        ClientMsg::Wake { device_id } => {
            let Some(uid) = peer_uid(ctx, peer_id).await else {
                let _ = tx.send(ServerMsg::Error {
                    message: "auth required before wake".into(),
                });
                return true;
            };
            let allowed = ctx
                .peers
                .lock()
                .await
                .get_mut(peer_id)
                .is_some_and(|peer| peer.wake_limit.allow());
            if !allowed {
                let _ = tx.send(ServerMsg::WakeResult {
                    device_id,
                    sent: false,
                    message: "wake requests are rate limited".into(),
                });
                return true;
            }
            let route = ctx.registry.lock().await.wake_route(&uid, &device_id);
            match route {
                Ok(route) => {
                    let delivered = ctx.peers.lock().await.get(&route.helper_peer).is_some_and(
                        |helper| {
                            helper.tx.send(ServerMsg::Wake {
                                device_id: route.device_id.clone(),
                                mac: route.mac.clone(),
                                broadcast: route.broadcast.clone(),
                            })
                        },
                    );
                    if delivered {
                        debug!(device = %device_id, helper = %route.helper_peer, "wake request forwarded");
                        let _ = tx.send(ServerMsg::WakeResult {
                            device_id,
                            sent: true,
                            message: String::new(),
                        });
                    } else {
                        let _ = tx.send(ServerMsg::WakeResult {
                            device_id,
                            sent: false,
                            message: "no online device is on the same network".into(),
                        });
                    }
                }
                Err(message) => {
                    let _ = tx.send(ServerMsg::WakeResult {
                        device_id,
                        sent: false,
                        message,
                    });
                }
            }
        }
        ClientMsg::Signal { to, data } => {
            let peers = ctx.peers.lock().await;
            // Only a peer this connection was paired with, or a connection in
            // the same room, may exchange signalling with it. Without this any
            // connection that learns a peer id could push a fake offer into
            // another session (the relay would answer it as that peer).
            let allowed = match (peers.get(peer_id), peers.get(&to)) {
                (Some(from), Some(target)) => {
                    let paired = from.linked.iter().any(|id| id == &to);
                    let same_room = from.room.is_some() && from.room == target.room;
                    paired || same_room
                }
                _ => false,
            };
            if !allowed {
                debug!(%to, "signal refused: not paired with that peer");
                return true;
            }
            if let Some(peer) = peers.get(&to) {
                let _ = peer.tx.send(ServerMsg::Signal {
                    from: peer_id.to_string(),
                    data,
                });
            } else {
                debug!(%to, "signal target missing");
            }
            return true;
        }
        ClientMsg::Leave => return false,
    }
    true
}

async fn peer_uid(ctx: &Ctx, peer_id: &str) -> Option<String> {
    ctx.peers
        .lock()
        .await
        .get(peer_id)
        .and_then(|peer| peer.uid.clone())
}

async fn peer_publish(ctx: &Ctx, peer_id: &str) -> Option<String> {
    ctx.peers
        .lock()
        .await
        .get(peer_id)
        .and_then(|peer| peer.publish.clone())
}

async fn rl_blocked(ctx: &Ctx, peer_id: &str) -> bool {
    ctx.peers
        .lock()
        .await
        .get_mut(peer_id)
        .is_some_and(|peer| !peer.limit.allow())
}

async fn send_error(ctx: &Ctx, peer_id: &str, message: &str) {
    if let Some(peer) = ctx.peers.lock().await.get(peer_id) {
        let _ = peer.tx.send(ServerMsg::Error {
            message: message.to_string(),
        });
    }
}

/// Sends the current device list to every subscriber of `uid`. Called after
/// any change, so controllers never poll.
async fn push_devices(ctx: &Ctx, uid: &str) {
    let list = ctx.registry.lock().await.list(uid);
    let peers = ctx.peers.lock().await;
    for peer in peers.values() {
        if peer.subscribed && peer.uid.as_deref() == Some(uid) {
            let _ = peer.tx.send(ServerMsg::Devices { list: list.clone() });
        }
    }
}

/// Reads one newline-terminated line without letting a peer allocate past the
/// advertised bound. Returns `None` on a clean EOF.
async fn read_line_bounded(
    reader: &mut BufReader<OwnedReadHalf>,
    max: usize,
) -> std::result::Result<Option<Vec<u8>>, &'static str> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf().await.map_err(|_| "read failed")?;
        if buf.is_empty() {
            return Ok((!line.is_empty()).then_some(line));
        }
        if let Some(i) = buf.iter().position(|&b| b == b'\n') {
            if line.len() + i > max {
                return Err("line too long");
            }
            line.extend_from_slice(&buf[..i]);
            let consumed = i + 1;
            reader.consume(consumed);
            return Ok(Some(line));
        }
        let n = buf.len();
        if line.len() + n > max {
            return Err("line too long");
        }
        line.extend_from_slice(buf);
        reader.consume(n);
    }
}

/// Records that two peers may exchange signalling in both directions. Called
/// when a controller is paired with a host, so `Signal` can tell an injected
/// offer from a real one.
pub(crate) async fn link_peers(ctx: &Ctx, a: &str, b: &str) {
    link_pair(&mut *ctx.peers.lock().await, a, b);
}

fn link_pair(peers: &mut HashMap<String, Peer>, a: &str, b: &str) {
    for (from, to) in [(a, b), (b, a)] {
        let Some(peer) = peers.get_mut(from) else {
            continue;
        };
        if peer.linked.iter().any(|id| id == to) {
            continue;
        }
        if peer.linked.len() >= MAX_LINKED_PEERS {
            peer.linked.remove(0);
        }
        peer.linked.push(to.to_string());
    }
}

/// Removes a peer from the table and drops it from every linked list, so a
/// disconnected id cannot leave stale pairing entries behind.
async fn take_peer(ctx: &Ctx, peer_id: &str) -> Option<Peer> {
    let mut peers = ctx.peers.lock().await;
    let removed = peers.remove(peer_id);
    if removed.is_some() {
        for peer in peers.values_mut() {
            peer.linked.retain(|id| id != peer_id);
        }
    }
    removed
}

fn random_room_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    (0..6)
        .map(|_| ALPHABET[rand::random::<usize>() % ALPHABET.len()] as char)
        .collect()
}

/// Removes `peer_id` from one legacy room, deleting the room once it is empty.
/// Leaving a room must not drop other members' sessions, and an empty room must
/// not linger, or repeated create/join would leak rooms.
fn leave_room(rooms: &mut HashMap<String, Room>, peer_id: &str, room: &str) {
    if let Some(entry) = rooms.get_mut(room) {
        entry.peers.retain(|member| member != peer_id);
        if entry.peers.is_empty() {
            rooms.remove(room);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetdesk_core::relay::{Client, DeviceInfo};
    use std::net::SocketAddr;

    /// Test verifier: `tok:<uid>` is accepted as `<uid>`. No network, no JWT.
    fn stub_verifier() -> Verifier {
        Arc::new(|token: &str| {
            token
                .strip_prefix("tok:")
                .filter(|uid| !uid.is_empty())
                .map(|uid| uid.to_string())
                .ok_or_else(|| "bad token".to_string())
        })
    }

    fn test_ctx() -> Ctx {
        Ctx {
            peers: Default::default(),
            rooms: Default::default(),
            legacy: Default::default(),
            registry: Arc::new(Mutex::new(Registry::open(None))),
            verifier: stub_verifier(),
            connections: Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS)),
            per_ip: Default::default(),
            auth_limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_AUTH)),
        }
    }

    async fn relay() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let ctx = test_ctx();
        tokio::spawn(async move {
            let _ = serve_all(listener, ctx, None).await;
        });
        addr
    }

    async fn connect(addr: SocketAddr) -> Client {
        planetdesk_core::relay::connect(&addr.to_string())
            .await
            .expect("connect")
    }

    async fn authed(addr: SocketAddr, uid: &str) -> Client {
        let mut client = connect(addr).await;
        client
            .sender()
            .send(ClientMsg::Auth {
                id_token: format!("tok:{uid}"),
            })
            .expect("auth");
        match client.recv().await {
            Some(ServerMsg::Authed { uid: got }) => assert_eq!(got, uid),
            other => panic!("unexpected {other:?}"),
        }
        client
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

    fn wake_device(id: &str, name: &str, mac: &str, broadcast: &str) -> DeviceInfo {
        let mut info = device(id, name);
        info.mac = mac.into();
        info.broadcast = broadcast.into();
        info
    }

    async fn register(addr: SocketAddr, device_id: &str) -> Client {
        let mut client = connect(addr).await;
        client
            .sender()
            .send(ClientMsg::Register {
                device_id: device_id.into(),
            })
            .expect("register");
        assert!(matches!(client.recv().await, Some(ServerMsg::Registered)));
        client
    }

    async fn next_devices(client: &mut Client) -> Vec<planetdesk_core::relay::DeviceEntry> {
        loop {
            match client.recv().await {
                Some(ServerMsg::Devices { list }) => return list,
                Some(ServerMsg::Renamed { .. }) => continue,
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    async fn wait_devices(
        client: &mut Client,
        ready: impl Fn(&[planetdesk_core::relay::DeviceEntry]) -> bool,
    ) -> Vec<planetdesk_core::relay::DeviceEntry> {
        loop {
            let list = next_devices(client).await;
            if ready(&list) {
                return list;
            }
        }
    }

    // ---- legacy assistance flows -------------------------------------------

    #[tokio::test]
    async fn lookup_pairs_a_helper_with_the_registered_host() {
        let addr = relay().await;
        let mut host = register(addr, "123456789").await;

        let mut helper = connect(addr).await;
        helper
            .sender()
            .send(ClientMsg::Lookup {
                device_id: "123456789".into(),
            })
            .expect("lookup");
        let host_peer = match helper.recv().await {
            Some(ServerMsg::Found { peer }) => peer,
            other => panic!("unexpected {other:?}"),
        };
        assert!(matches!(host.recv().await, Some(ServerMsg::Joined { .. })));

        helper
            .sender()
            .send(ClientMsg::Signal {
                to: host_peer.clone(),
                data: serde_json::json!({ "offer": "v=0" }),
            })
            .expect("offer");
        let from = match host.recv().await {
            Some(ServerMsg::Signal { from, data }) => {
                assert_eq!(data["offer"], "v=0");
                from
            }
            other => panic!("unexpected {other:?}"),
        };
        host.sender()
            .send(ClientMsg::Signal {
                to: from,
                data: serde_json::json!({ "answer": "v=0" }),
            })
            .expect("answer");
        assert!(matches!(
            helper.recv().await,
            Some(ServerMsg::Signal { .. })
        ));
    }

    #[tokio::test]
    async fn an_unknown_device_id_is_refused_not_guessed() {
        let addr = relay().await;
        let mut helper = connect(addr).await;
        helper
            .sender()
            .send(ClientMsg::Lookup {
                device_id: "999999999".into(),
            })
            .expect("lookup");
        match helper.recv().await {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("not available"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_second_registration_cannot_displace_a_live_host() {
        let addr = relay().await;
        let _host = register(addr, "123456789").await;

        let mut squatter = connect(addr).await;
        squatter
            .sender()
            .send(ClientMsg::Register {
                device_id: "123456789".into(),
            })
            .expect("register");
        match squatter.recv().await {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("already registered"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_registration_is_released_when_the_host_disconnects() {
        let addr = relay().await;
        let host = register(addr, "123456789").await;
        drop(host);

        let mut released = false;
        for _ in 0..50 {
            let mut helper = connect(addr).await;
            helper
                .sender()
                .send(ClientMsg::Lookup {
                    device_id: "123456789".into(),
                })
                .expect("lookup");
            match helper.recv().await {
                Some(ServerMsg::Error { .. }) => {
                    released = true;
                    break;
                }
                Some(ServerMsg::Found { .. }) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(released, "stale registration survived the host disconnect");
    }

    // ---- account presence --------------------------------------------------

    #[tokio::test]
    async fn a_subscriber_sees_publish_and_the_offline_transition() {
        let addr = relay().await;
        let host = authed(addr, "uid-a").await;
        let mut controller = authed(addr, "uid-a").await;
        controller
            .sender()
            .send(ClientMsg::Subscribe)
            .expect("subscribe");
        assert!(next_devices(&mut controller).await.is_empty());

        host.sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "Studio"),
            })
            .expect("publish");
        let list = next_devices(&mut controller).await;
        assert_eq!(list.len(), 1);
        assert!(list[0].online);
        assert_eq!(list[0].info.name, "Studio");

        drop(host);
        let list = next_devices(&mut controller).await;
        assert_eq!(list.len(), 1);
        assert!(!list[0].online);
    }

    #[tokio::test]
    async fn a_uid_never_sees_or_dials_another_uids_device() {
        let addr = relay().await;
        let host = authed(addr, "uid-a").await;
        host.sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "A"),
            })
            .expect("publish");

        let mut other = authed(addr, "uid-b").await;
        other
            .sender()
            .send(ClientMsg::Subscribe)
            .expect("subscribe");
        assert!(next_devices(&mut other).await.is_empty());

        other
            .sender()
            .send(ClientMsg::Dial {
                device_id: "111111111".into(),
            })
            .expect("dial");
        match other.recv().await {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("not online"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn dial_routes_the_controller_to_the_host_and_signals_both_ways() {
        let addr = relay().await;
        let mut host = authed(addr, "uid-a").await;
        host.sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "Studio"),
            })
            .expect("publish");

        let mut controller = authed(addr, "uid-a").await;
        controller
            .sender()
            .send(ClientMsg::Dial {
                device_id: "111111111".into(),
            })
            .expect("dial");
        let host_peer = match controller.recv().await {
            Some(ServerMsg::Found { peer }) => peer,
            other => panic!("unexpected {other:?}"),
        };
        let controller_peer = match host.recv().await {
            Some(ServerMsg::Joined { peer }) => peer,
            other => panic!("unexpected {other:?}"),
        };

        controller
            .sender()
            .send(ClientMsg::Signal {
                to: host_peer.clone(),
                data: serde_json::json!({ "offer": "v=0" }),
            })
            .expect("offer");
        match host.recv().await {
            Some(ServerMsg::Signal { from, data }) => {
                assert_eq!(from, controller_peer);
                assert_eq!(data["offer"], "v=0");
            }
            other => panic!("unexpected {other:?}"),
        }
        host.sender()
            .send(ClientMsg::Signal {
                to: controller_peer,
                data: serde_json::json!({ "answer": "v=0" }),
            })
            .expect("answer");
        assert!(matches!(
            controller.recv().await,
            Some(ServerMsg::Signal { .. })
        ));
    }

    #[tokio::test]
    async fn wake_routes_to_an_online_same_subnet_host_of_the_same_account() {
        let addr = relay().await;
        let mut controller = authed(addr, "uid-a").await;
        controller
            .sender()
            .send(ClientMsg::Subscribe)
            .expect("subscribe");
        assert!(next_devices(&mut controller).await.is_empty());

        let sleeping = authed(addr, "uid-a").await;
        sleeping
            .sender()
            .send(ClientMsg::Publish {
                device: wake_device(
                    "111111111",
                    "Sleeping",
                    "AA:BB:CC:DD:EE:FF",
                    "10.0.0.255",
                ),
            })
            .expect("publish target");
        wait_devices(&mut controller, |list| {
            list.iter()
                .any(|entry| entry.info.id == "111111111" && entry.online)
        })
        .await;
        drop(sleeping);
        wait_devices(&mut controller, |list| {
            list.iter()
                .any(|entry| entry.info.id == "111111111" && !entry.online)
        })
        .await;

        let mut helper = authed(addr, "uid-a").await;
        helper
            .sender()
            .send(ClientMsg::Publish {
                device: wake_device(
                    "222222222",
                    "Helper",
                    "11:22:33:44:55:66",
                    "10.0.0.255",
                ),
            })
            .expect("publish helper");
        wait_devices(&mut controller, |list| {
            list.iter()
                .any(|entry| entry.info.id == "222222222" && entry.online)
        })
        .await;

        controller
            .sender()
            .send(ClientMsg::Wake {
                device_id: "111111111".into(),
            })
            .expect("wake");
        match controller.recv().await {
            Some(ServerMsg::WakeResult {
                device_id,
                sent,
                message,
            }) => {
                assert_eq!(device_id, "111111111");
                assert!(sent, "{message}");
            }
            other => panic!("unexpected {other:?}"),
        }
        match helper.recv().await {
            Some(ServerMsg::Wake {
                device_id,
                mac,
                broadcast,
            }) => {
                assert_eq!(device_id, "111111111");
                assert_eq!(mac, "AA:BB:CC:DD:EE:FF");
                assert_eq!(broadcast, "10.0.0.255");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn wake_never_crosses_accounts_and_requires_auth() {
        let addr = relay().await;
        let mut target = authed(addr, "uid-a").await;
        target
            .sender()
            .send(ClientMsg::Publish {
                device: wake_device(
                    "111111111",
                    "Sleeping",
                    "AA:BB:CC:DD:EE:FF",
                    "10.0.0.255",
                ),
            })
            .expect("publish target");
        let mut helper = authed(addr, "uid-a").await;
        helper
            .sender()
            .send(ClientMsg::Publish {
                device: wake_device(
                    "222222222",
                    "Helper",
                    "11:22:33:44:55:66",
                    "10.0.0.255",
                ),
            })
            .expect("publish helper");
        target
            .sender()
            .send(ClientMsg::Subscribe)
            .expect("subscribe target");
        wait_devices(&mut target, |list| {
            list.iter()
                .any(|entry| entry.info.id == "222222222" && entry.online)
        })
        .await;

        let mut other = authed(addr, "uid-b").await;
        other
            .sender()
            .send(ClientMsg::Wake {
                device_id: "111111111".into(),
            })
            .expect("wake");
        match other.recv().await {
            Some(ServerMsg::WakeResult {
                sent,
                message,
                ..
            }) => {
                assert!(!sent);
                assert!(message.contains("not available"), "{message}");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(tokio::time::timeout(Duration::from_millis(200), helper.recv())
            .await
            .is_err());

        let mut anonymous = connect(addr).await;
        anonymous
            .sender()
            .send(ClientMsg::Wake {
                device_id: "111111111".into(),
            })
            .expect("wake");
        match anonymous.recv().await {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("auth required"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn wake_requests_are_rate_limited() {
        let addr = relay().await;
        let target = authed(addr, "uid-a").await;
        target
            .sender()
            .send(ClientMsg::Publish {
                device: wake_device(
                    "111111111",
                    "Sleeping",
                    "AA:BB:CC:DD:EE:FF",
                    "10.0.0.255",
                ),
            })
            .expect("publish target");
        let mut helper = authed(addr, "uid-a").await;
        helper
            .sender()
            .send(ClientMsg::Publish {
                device: wake_device(
                    "222222222",
                    "Helper",
                    "11:22:33:44:55:66",
                    "10.0.0.255",
                ),
            })
            .expect("publish helper");
        let mut controller = authed(addr, "uid-a").await;
        controller
            .sender()
            .send(ClientMsg::Subscribe)
            .expect("subscribe");
        wait_devices(&mut controller, |list| {
            list.iter()
                .any(|entry| entry.info.id == "222222222" && entry.online)
        })
        .await;

        for _ in 0..MAX_WAKE_REQUESTS_PER_MIN {
            controller
                .sender()
                .send(ClientMsg::Wake {
                    device_id: "111111111".into(),
                })
                .expect("wake");
            match controller.recv().await {
                Some(ServerMsg::WakeResult { sent, message, .. }) => {
                    assert!(sent, "{message}");
                }
                other => panic!("unexpected {other:?}"),
            }
            assert!(matches!(helper.recv().await, Some(ServerMsg::Wake { .. })));
        }
        controller
            .sender()
            .send(ClientMsg::Wake {
                device_id: "111111111".into(),
            })
            .expect("wake over limit");
        match controller.recv().await {
            Some(ServerMsg::WakeResult {
                sent,
                message,
                ..
            }) => {
                assert!(!sent);
                assert!(message.contains("rate limited"), "{message}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn the_generic_rate_limit_honors_its_configured_span() {
        let mut limit = RateLimit::new(2, Duration::from_secs(60));
        assert!(limit.allow());
        assert!(limit.allow());
        assert!(!limit.allow());
    }

    #[tokio::test]
    async fn a_connection_cannot_signal_into_a_session_it_was_not_paired_with() {
        let addr = relay().await;
        let mut host = authed(addr, "uid-a").await;
        host.sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "Studio"),
            })
            .expect("publish");

        let mut controller = authed(addr, "uid-a").await;
        controller
            .sender()
            .send(ClientMsg::Dial {
                device_id: "111111111".into(),
            })
            .expect("dial");
        let host_peer = match controller.recv().await {
            Some(ServerMsg::Found { peer }) => peer,
            other => panic!("unexpected {other:?}"),
        };
        assert!(matches!(host.recv().await, Some(ServerMsg::Joined { .. })));

        // Another connection in the same account learns the host peer id but has
        // no session with it; a fake offer must not reach the host.
        let eavesdropper = authed(addr, "uid-a").await;
        eavesdropper
            .sender()
            .send(ClientMsg::Signal {
                to: host_peer,
                data: serde_json::json!({ "offer": "v=0" }),
            })
            .expect("signal");
        let forwarded = tokio::time::timeout(Duration::from_millis(300), host.recv()).await;
        assert!(
            forwarded.is_err(),
            "signalling was forwarded to an unpaired peer"
        );
    }

    #[tokio::test]
    async fn rename_reaches_subscribers_and_the_publishing_host() {
        let addr = relay().await;
        let mut host = authed(addr, "uid-a").await;
        host.sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "Studio"),
            })
            .expect("publish");

        let mut controller = authed(addr, "uid-a").await;
        controller
            .sender()
            .send(ClientMsg::Subscribe)
            .expect("subscribe");
        assert_eq!(next_devices(&mut controller).await.len(), 1);

        controller
            .sender()
            .send(ClientMsg::Rename {
                id: "111111111".into(),
                name: " Living room ".into(),
            })
            .expect("rename");

        // The host adopts the stored name.
        match host.recv().await {
            Some(ServerMsg::Renamed { id, name }) => {
                assert_eq!(id, "111111111");
                assert_eq!(name, "Living room");
            }
            other => panic!("unexpected {other:?}"),
        }
        let list = next_devices(&mut controller).await;
        assert_eq!(list[0].info.name, "Living room");
    }

    #[tokio::test]
    async fn auth_is_required_and_bad_tokens_are_refused() {
        let addr = relay().await;
        let mut client = connect(addr).await;
        client
            .sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "X"),
            })
            .expect("publish");
        match client.recv().await {
            Some(ServerMsg::Error { message }) => assert!(message.contains("auth required")),
            other => panic!("unexpected {other:?}"),
        }

        let mut client = connect(addr).await;
        client
            .sender()
            .send(ClientMsg::Auth {
                id_token: "not-a-token".into(),
            })
            .expect("auth");
        match client.recv().await {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("authentication failed"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_overlong_line_closes_the_connection() {
        let addr = relay().await;
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let line = vec![b'x'; MAX_LINE_LEN + 1];
        let _ = stream.write_all(&line).await;
        let _ = stream.write_all(b"\n").await;
        // The relay replies with an error and drops the peer.
        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        let _ = reader.read_line(&mut response).await;
        assert!(response.contains("line too long"), "{response}");
    }

    // ---- browser transport over TLS ----------------------------------------

    /// Builds the same acceptor `tls_config_from_env` would, from a certificate
    /// made in memory, so the TLS path runs without touching the filesystem.
    fn test_acceptor() -> (TlsAcceptor, rustls::pki_types::CertificateDer<'static>) {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

        let generated =
            rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("certificate");
        let cert = generated.cert.der().clone();
        let key =
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .expect("server config");
        (TlsAcceptor::from(Arc::new(config)), cert)
    }

    #[tokio::test]
    async fn one_port_serves_browsers_over_tls_and_pc_clients_over_plain_tcp() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let ctx = Ctx {
            peers: Default::default(),
            rooms: Default::default(),
            legacy: Default::default(),
            registry: Arc::new(Mutex::new(Registry::open(None))),
            verifier: stub_verifier(),
            connections: Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS)),
            per_ip: Default::default(),
            auth_limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_AUTH)),
        };
        let (acceptor, cert) = test_acceptor();
        tokio::spawn(async move {
            let _ = serve_all(listener, ctx, Some(acceptor)).await;
        });

        // A PC client speaks the plain line protocol on the very same port.
        let mut pc = authed(addr, "uid-a").await;

        // A browser arrives with a TLS ClientHello and gets a websocket.
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).expect("trust the test certificate");
        let client_config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
        let tcp = TcpStream::connect(addr).await.expect("tcp");
        let tls = connector
            .connect(
                rustls::pki_types::ServerName::try_from("localhost").expect("name"),
                tcp,
            )
            .await
            .expect("tls handshake");
        let (mut socket, _) = tokio_tungstenite::client_async("wss://localhost/", tls)
            .await
            .expect("websocket handshake");

        socket
            .send(Message::Text(
                serde_json::to_string(&ClientMsg::Auth {
                    id_token: "tok:uid-a".into(),
                })
                .unwrap(),
            ))
            .await
            .expect("send auth");
        let reply = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("relay replied")
            .expect("socket open")
            .expect("websocket message");
        let text = match reply {
            Message::Text(text) => text.to_string(),
            other => panic!("unexpected {other:?}"),
        };
        assert!(text.contains("\"authed\""), "{text}");

        // The device stays visible over the PC connection, proving both
        // protocols share one relay state and one account scope.
        pc.sender().send(ClientMsg::Subscribe).expect("subscribe");
        assert!(matches!(pc.recv().await, Some(ServerMsg::Devices { .. })));
        pc.sender()
            .send(ClientMsg::Publish {
                device: device("111111111", "Studio"),
            })
            .expect("publish");
        match pc.recv().await {
            Some(ServerMsg::Devices { list }) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].info.id, "111111111");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // ---- room lifecycle and capacity ---------------------------------------

    async fn room(addr: SocketAddr) -> (Client, String, String) {
        let mut host = connect(addr).await;
        host.sender().send(ClientMsg::Create).expect("create");
        match host.recv().await {
            Some(ServerMsg::Created { room, host_token }) => (host, room, host_token),
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn join(addr: SocketAddr, room: &str, token: &str) -> (Client, Option<ServerMsg>) {
        let mut client = connect(addr).await;
        client
            .sender()
            .send(ClientMsg::Join {
                room: room.into(),
                token: token.into(),
            })
            .expect("join");
        let reply = client.recv().await;
        (client, reply)
    }

    #[tokio::test]
    async fn creating_twice_releases_the_previous_room() {
        let addr = relay().await;
        let (mut host, first, first_token) = room(addr).await;

        host.sender().send(ClientMsg::Create).expect("create again");
        let second = match host.recv().await {
            Some(ServerMsg::Created { room, .. }) => room,
            other => panic!("unexpected {other:?}"),
        };
        assert_ne!(first, second);

        // The abandoned room is gone, not left behind for someone to join.
        let (_client, reply) = join(addr, &first, &first_token).await;
        match reply {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("invalid room"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_member_leaving_does_not_destroy_the_room() {
        let addr = relay().await;
        let (_host, code, token) = room(addr).await;
        let (first, reply) = join(addr, &code, &token).await;
        assert!(matches!(reply, Some(ServerMsg::Joined { .. })), "{reply:?}");
        drop(first);

        // The host created the room and is still connected; the room must
        // survive another member's disconnect so a new peer can still pair.
        let mut paired = false;
        for _ in 0..50 {
            let (client, reply) = join(addr, &code, &token).await;
            if matches!(reply, Some(ServerMsg::Joined { .. })) {
                drop(client);
                paired = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(paired, "the room disappeared with a leaving member");
    }

    #[tokio::test]
    async fn a_room_is_capped_instead_of_growing_without_bound() {
        let addr = relay().await;
        let (_host, code, token) = room(addr).await;
        let mut members = Vec::new();
        // The creator already occupies one of the slots.
        for _ in 1..MAX_ROOM_PEERS {
            let (client, reply) = join(addr, &code, &token).await;
            assert!(matches!(reply, Some(ServerMsg::Joined { .. })), "{reply:?}");
            members.push(client);
        }
        let (_extra, reply) = join(addr, &code, &token).await;
        match reply {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("room is full"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn registering_again_releases_the_previous_claim() {
        let addr = relay().await;
        let mut host = register(addr, "111111111").await;
        host.sender()
            .send(ClientMsg::Register {
                device_id: "222222222".into(),
            })
            .expect("re-register");
        assert!(matches!(host.recv().await, Some(ServerMsg::Registered)));

        let mut stale = connect(addr).await;
        stale
            .sender()
            .send(ClientMsg::Lookup {
                device_id: "111111111".into(),
            })
            .expect("lookup stale");
        match stale.recv().await {
            Some(ServerMsg::Error { message }) => {
                assert!(message.contains("not available"), "{message}")
            }
            other => panic!("unexpected {other:?}"),
        }

        let mut current = connect(addr).await;
        current
            .sender()
            .send(ClientMsg::Lookup {
                device_id: "222222222".into(),
            })
            .expect("lookup current");
        assert!(matches!(
            current.recv().await,
            Some(ServerMsg::Found { .. })
        ));
    }

    #[tokio::test]
    async fn one_address_cannot_take_every_connection_slot() {
        let ctx = test_ctx();
        let remote: SocketAddr = "203.0.113.7:4000".parse().expect("addr");

        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS_PER_IP {
            held.push(
                admit(&ctx, remote, Some(MAX_CONNECTIONS_PER_IP))
                    .await
                    .expect("slot"),
            );
        }
        assert!(
            admit(&ctx, remote, Some(MAX_CONNECTIONS_PER_IP))
                .await
                .is_none(),
            "one address was allowed past its limit"
        );

        // Loopback is exempt, because a reverse proxy connects from there on
        // behalf of every browser.
        let loopback: SocketAddr = "127.0.0.1:4000".parse().expect("addr");
        for _ in 0..(MAX_CONNECTIONS_PER_IP * 2) {
            held.push(
                admit(&ctx, loopback, Some(MAX_CONNECTIONS_PER_IP))
                    .await
                    .expect("loopback slot"),
            );
        }

        held.remove(0);
        assert!(admit(&ctx, remote, Some(MAX_CONNECTIONS_PER_IP))
            .await
            .is_some());
    }
}
