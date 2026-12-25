//! Off-LAN transport: a WebRTC data channel signaled through the account relay.
//!
//! The host has no public address and no Firestore document, so both sides meet
//! through the account relay: this side proves the account with its ID token,
//! dials the PC by its stable device id, and swaps one non-trickle offer and
//! answer over that socket. The relay only routes those blobs, and it refuses a
//! device that belongs to another account. The opened data channel then carries
//! exactly the same `[kind][len][payload]` bytes as QUIC, so nothing above the
//! transport changes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use bytes::BytesMut;
use planetdesk_core::relay::{self, ClientMsg, ServerMsg};
use serde_json::json;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState, RTCSessionDescription,
};

/// The host answers only channels with this label.
const CHANNEL_LABEL: &str = "planetdesk";

/// ICE gathering normally finishes in a few seconds; STUN is unreachable on
/// some networks, so do not hold the offer hostage to it.
const GATHER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the offer waits for ICE gathering. Host candidates are ready at
/// once and Google's STUN answers in a few hundred ms; what is left after this
/// is usually a dead interface (IPv6, a second SIM) that would otherwise stall
/// every connection for up to [`GATHER_TIMEOUT`]. Offers carry what was found.
const OFFER_GATHER_WAIT: Duration = Duration::from_millis(2000);

/// The host answers an offer as soon as it arrives; this is the allowance for a
/// slow network or a PC that just woke up.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// The relay verifies the account token offline, so this is TCP plus one
/// signature check.
const AUTH_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the data channel takes to open after the answer is applied.
const CHANNEL_TIMEOUT: Duration = Duration::from_secs(30);

/// The host registers only while its assistance window is armed, and the relay
/// may learn about it a moment after the click. Give a helper's lookup a short
/// grace period instead of failing on the first "not available".
const RELAY_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_LOOKUP_TICK: Duration = Duration::from_millis(500);

/// What the relay needs to reach this PC: the account token proves the uid, and
/// the device id names one of that account's PCs.
#[derive(Clone, Debug)]
pub struct Credentials {
    pub uid: String,
    pub device_id: String,
    pub id_token: String,
}

/// The opened transport plus the handle that keeps the peer connection alive.
pub struct Session {
    pub channel: Arc<dyn DataChannel>,
    /// Unordered, no-retransmit channel for gamepad states.
    pub input: Arc<dyn DataChannel>,
    pub peer: Arc<dyn PeerConnection>,
    pub session_id: String,
}

/// Attended assistance across the internet: the relay pairs this controller
/// with the host that registered `device_id`, and the usual WebRTC negotiation
/// runs over that socket. The one-time code is not sent to the relay; it is
/// carried only in the `Hello` inside the opened data channel, where the host
/// checks and burns it before anything leaves the machine.
pub async fn connect_relay(addr: &str, device_id: &str, stop: &AtomicBool) -> Result<Session> {
    let device_id = device_id.trim();
    if device_id.is_empty() {
        bail!("assistance needs a device id");
    }
    let mut conn = relay::connect(addr).await?;
    let sender = conn.sender();
    let host_peer = lookup(&mut conn, &sender, device_id, stop).await?;
    tracing::info!(device = %device_id, "assistance relay found the host");

    negotiate(
        &mut conn,
        &sender,
        host_peer,
        &format!("relay:{device_id}"),
        stop,
    )
    .await
}

/// One offer, one answer, one opened channel. Both doors (an attended code and a
/// signed-in account) need exactly this once the relay has named the host.
async fn negotiate(
    conn: &mut relay::Client,
    sender: &relay::Sender,
    host_peer: String,
    session_id: &str,
    stop: &AtomicBool,
) -> Result<Session> {
    let mut peer = Peer::new(ice_servers()).await?;
    let offer = peer.publish_offer(stop).await?;
    sender.send(ClientMsg::Signal {
        to: host_peer,
        data: json!({ "offer": offer }),
    })?;

    let answer = wait_answer(conn, stop, &peer.failed).await?;
    peer.accept_answer(answer).await?;
    peer.wait_open(stop).await?;
    info!(session = session_id, "WebRTC data channel open");
    // Signaling is done; the session bytes no longer need the relay.
    sender.leave();

    Ok(Session {
        channel: peer.channel.clone(),
        input: peer.input.clone(),
        peer: peer.connection.clone(),
        session_id: session_id.to_string(),
    })
}

async fn lookup(
    conn: &mut relay::Client,
    sender: &relay::Sender,
    device_id: &str,
    stop: &AtomicBool,
) -> Result<String> {
    let deadline = tokio::time::Instant::now() + RELAY_LOOKUP_TIMEOUT;
    loop {
        if stop.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        sender.send(ClientMsg::Lookup {
            device_id: device_id.to_string(),
        })?;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Some(reply) = recv_until(conn, remaining, stop).await else {
            bail!("cancelled");
        };
        match reply {
            Ok(Some(ServerMsg::Found { peer })) => return Ok(peer),
            Ok(Some(ServerMsg::Error { message })) if message.contains("not available") => {}
            Ok(Some(ServerMsg::Error { message })) => bail!("relay refused lookup: {message}"),
            Ok(Some(other)) => debug!(?other, "unexpected relay reply to lookup"),
            Ok(None) => bail!("relay closed during lookup"),
            Err(_) => bail!("the host is not registered for assistance"),
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("the host is not registered for assistance");
        }
        tokio::time::sleep(RELAY_LOOKUP_TICK).await;
    }
}

async fn wait_answer(
    conn: &mut relay::Client,
    stop: &AtomicBool,
    failed: &AtomicBool,
) -> Result<String> {
    let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    loop {
        if stop.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        if failed.load(Ordering::Relaxed) {
            bail!("WebRTC connection failed before the host answered");
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("the host did not answer the assistance offer");
        }
        let Some(reply) = recv_until(conn, remaining, stop).await else {
            bail!("cancelled");
        };
        match reply {
            Ok(Some(ServerMsg::Signal { data, .. })) => {
                if let Some(answer) = data.get("answer").and_then(|value| value.as_str()) {
                    return Ok(answer.to_string());
                }
            }
            Ok(Some(ServerMsg::Error { message })) => bail!("relay error: {message}"),
            Ok(Some(_)) => {}
            Ok(None) => bail!("relay closed before the host answered"),
            Err(_) => bail!("the host did not answer the assistance offer"),
        }
    }
}

/// Connects to one of this account's PCs, returning a channel that is already
/// open. No Firestore document is read or written: the relay knows where the PC
/// is because the PC itself keeps a socket open.
pub async fn connect(creds: &Credentials, stop: &AtomicBool) -> Result<Session> {
    validate(creds)?;
    let Some(addr) = relay::configured_address() else {
        bail!("remote access needs a relay address; set PD_RELAY");
    };
    connect_account(&addr, creds, stop).await
}

/// Same, against an explicit relay. Split out so the address can come from a
/// launcher instead of the environment.
pub async fn connect_account(
    addr: &str,
    creds: &Credentials,
    stop: &AtomicBool,
) -> Result<Session> {
    validate(creds)?;
    let mut conn = relay::connect(addr).await?;
    let sender = conn.sender();

    // The relay verifies the ID token against Google's keys and answers with the
    // uid it proved, so this side learns that the token is really this account's.
    sender.send(ClientMsg::Auth {
        id_token: creds.id_token.clone(),
    })?;
    let Some(auth_reply) = recv_until(&mut conn, AUTH_TIMEOUT, stop).await else {
        bail!("cancelled");
    };
    match auth_reply {
        Ok(Some(ServerMsg::Authed { uid })) => {
            if !creds.uid.is_empty() && uid != creds.uid {
                bail!("the relay signed this session in to a different account");
            }
        }
        Ok(Some(ServerMsg::Error { message })) => {
            bail!("the relay refused this account token: {message}")
        }
        Ok(Some(other)) => bail!("unexpected relay reply to sign-in: {other:?}"),
        Ok(None) => bail!("the relay closed the connection during sign-in"),
        Err(_) => bail!("the relay did not answer sign-in in time"),
    }

    // Account-scoped: the relay only pairs with a device of the same account.
    sender.send(ClientMsg::Dial {
        device_id: creds.device_id.clone(),
    })?;
    let host_peer = wait_found(&mut conn, stop).await?;
    info!(device = %creds.device_id, "relay paired with the host");

    negotiate(
        &mut conn,
        &sender,
        host_peer,
        &format!("relay:{}", creds.device_id),
        stop,
    )
    .await
}

/// Waits for the relay to name the host's routing handle. The relay answers a
/// dial only for an online device of the caller's own account.
async fn wait_found(conn: &mut relay::Client, stop: &AtomicBool) -> Result<String> {
    let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    loop {
        if stop.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("the host did not answer the dial");
        }
        let Some(reply) = recv_until(conn, remaining, stop).await else {
            bail!("cancelled");
        };
        match reply {
            Ok(Some(ServerMsg::Found { peer })) => return Ok(peer),
            Ok(Some(ServerMsg::Error { message })) => {
                bail!("the host is not reachable right now: {message}")
            }
            Ok(Some(other)) => debug!(?other, "unexpected relay reply to dial"),
            Ok(None) => bail!("relay closed before the host answered"),
            Err(_) => bail!("the host did not answer the dial"),
        }
    }
}

/// The client half of a WebRTC handshake, split from signalling so the
/// negotiation can be driven without Firestore.
struct Peer {
    connection: Arc<dyn PeerConnection>,
    channel: Arc<dyn DataChannel>,
    input: Arc<dyn DataChannel>,
    gathered: mpsc::Receiver<()>,
    failed: Arc<AtomicBool>,
}

impl Peer {
    async fn new(ice_servers: Vec<RTCIceServer>) -> Result<Self> {
        let (gather_tx, gather_rx) = mpsc::channel::<()>(1);
        let failed = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(SignalHandler {
            gather: gather_tx,
            failed: failed.clone(),
        });

        let connection = PeerConnectionBuilder::new()
            .with_configuration(
                RTCConfigurationBuilder::new()
                    .with_ice_servers(ice_servers)
                    .build(),
            )
            .with_handler(handler)
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
            .build()
            .await
            .context("build WebRTC peer connection")?;
        let connection: Arc<dyn PeerConnection> = Arc::new(connection);

        let channel = connection
            .create_data_channel(CHANNEL_LABEL, None)
            .await
            .context("create WebRTC data channel")?;
        // Negotiated out of band (same id on the host), so it needs no OPEN
        // handshake. A host that predates it never reads it, and says so by
        // not advertising `features::INPUT_CHANNEL`.
        let input = connection
            .create_data_channel(
                planetdesk_protocol::INPUT_CHANNEL_LABEL,
                Some(webrtc::data_channel::RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(0),
                    negotiated: Some(planetdesk_protocol::INPUT_CHANNEL_ID),
                    ..Default::default()
                }),
            )
            .await
            .context("create WebRTC input channel")?;

        Ok(Self {
            connection,
            channel,
            input,
            gathered: gather_rx,
            failed,
        })
    }

    /// Creates the offer and returns it once ICE candidates are gathered.
    ///
    /// No trickle ICE: the host only reads one field, so the offer must carry
    /// every candidate by the time it is written.
    async fn publish_offer(&mut self, stop: &AtomicBool) -> Result<String> {
        let offer = self
            .connection
            .create_offer(None)
            .await
            .context("create offer")?;
        self.connection
            .set_local_description(offer)
            .await
            .context("apply local description")?;

        let gather_started = tokio::time::Instant::now();
        tokio::select! {
            gathered = tokio::time::timeout(OFFER_GATHER_WAIT, self.gathered.recv()) => {
                if gathered.is_err() {
                    warn!("WebRTC ICE gathering still running; publishing gathered candidates");
                }
            }
            // The public address is the last candidate worth having (IPv4 only,
            // no TURN), so do not wait for dead interfaces after it.
            _ = public_candidate(&self.connection) => {}
            _ = wait_stop(stop) => bail!("cancelled"),
        }
        info!(ms = gather_started.elapsed().as_millis() as u64, "ICE gathering for the offer");
        if stop.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let local = self
            .connection
            .local_description()
            .await
            .context("WebRTC has no local description")?;
        Ok(local.sdp)
    }

    async fn accept_answer(&self, sdp: String) -> Result<()> {
        self.connection
            .set_remote_description(RTCSessionDescription::answer(sdp)?)
            .await
            .context("apply host answer")
    }

    async fn wait_open(&self, stop: &AtomicBool) -> Result<()> {
        let deadline = tokio::time::Instant::now() + CHANNEL_TIMEOUT;
        loop {
            if stop.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            if self.failed.load(Ordering::Relaxed) {
                bail!("WebRTC connection failed before the data channel opened");
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, self.channel.poll()).await {
                Ok(Some(DataChannelEvent::OnOpen)) => return Ok(()),
                Ok(Some(DataChannelEvent::OnClose | DataChannelEvent::OnClosing)) | Ok(None) => {
                    bail!("WebRTC data channel closed before opening")
                }
                Ok(Some(DataChannelEvent::OnError)) => {
                    bail!("WebRTC data channel reported an error before opening")
                }
                Ok(Some(_)) => continue,
                Err(_) => bail!("WebRTC data channel did not open in time"),
            }
        }
    }
}

/// `conn.recv()` bounded by `remaining`, abandoned as soon as the session is
/// stopped.
///
/// Without this, hitting cancel would only take effect when the pending recv
/// times out, which is up to `RELAY_LOOKUP_TIMEOUT` or `ANSWER_TIMEOUT` later.
/// A stop has to win over any relay wait, otherwise the phone shows a frozen
/// "connecting" screen long after the user gave up.
async fn recv_until(
    conn: &mut relay::Client,
    remaining: Duration,
    stop: &AtomicBool,
) -> Option<std::result::Result<Option<ServerMsg>, tokio::time::error::Elapsed>> {
    tokio::select! {
        reply = tokio::time::timeout(remaining, conn.recv()) => Some(reply),
        _ = wait_stop(stop) => None,
    }
}

/// Resolves once the local description carries a STUN (public) address.
async fn public_candidate(connection: &Arc<dyn PeerConnection>) {
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Some(local) = connection.local_description().await {
            if local.sdp.contains("typ srflx") {
                return;
            }
        }
    }
}

/// Resolves once the session has been stopped.
async fn wait_stop(stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn validate(creds: &Credentials) -> Result<()> {
    for (name, value) in [
        ("uid", creds.uid.as_str()),
        ("device", creds.device_id.as_str()),
        ("token", creds.id_token.as_str()),
    ] {
        if value.trim().is_empty() {
            bail!("remote access needs a {name} from the account relay");
        }
    }
    Ok(())
}

/// Mirrors the host: STUN always, TURN only when the build supplies it.
///
/// `PD_TURN_URL` is not readable from an Android app, so nothing is picked up
/// here by accident; the hook exists so the same configuration can be injected
/// later without touching the connection code.
fn ice_servers() -> Vec<RTCIceServer> {
    vec![RTCIceServer {
        urls: vec!["stun:stun.l.google.com:19302".to_string()],
        ..Default::default()
    }]
}

struct SignalHandler {
    gather: mpsc::Sender<()>,
    failed: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for SignalHandler {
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
            self.failed.store(true, Ordering::Relaxed);
        }
    }
}

/// Reads bytes from the data channel, keeping a partially drained message
/// until the framed reader asks for the rest.
pub struct ChannelReceiver {
    pub channel: Arc<dyn DataChannel>,
    pub pending: BytesMut,
}

impl ChannelReceiver {
    pub fn new(channel: Arc<dyn DataChannel>) -> Self {
        Self {
            channel,
            pending: BytesMut::new(),
        }
    }

    pub async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        if self.pending.is_empty() {
            loop {
                match self.channel.poll().await {
                    Some(DataChannelEvent::OnMessage(message)) => {
                        self.pending = message.data;
                        break;
                    }
                    Some(DataChannelEvent::OnClose | DataChannelEvent::OnClosing) | None => {
                        return Ok(None)
                    }
                    Some(DataChannelEvent::OnError) => {
                        return Err(anyhow!("WebRTC data channel error"))
                    }
                    Some(_) => {}
                }
            }
        }
        let n = self.pending.len().min(buf.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        let _ = self.pending.split_to(n);
        Ok(Some(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> Credentials {
        Credentials {
            uid: "abc123".into(),
            device_id: "123456789".into(),
            id_token: "token".into(),
        }
    }

    #[test]
    fn rejects_incomplete_credentials() {
        let mut missing_token = creds();
        missing_token.id_token.clear();
        assert!(validate(&missing_token).is_err());

        let mut blank_device = creds();
        blank_device.device_id = "  ".into();
        assert!(validate(&blank_device).is_err());

        assert!(validate(&creds()).is_ok());
    }

    // The relay matches these tags, so a rename here would break pairing in a
    // way no unit test on either side alone would notice.
    #[test]
    fn account_messages_match_the_relay_wire_tag() {
        assert_eq!(
            serde_json::to_value(ClientMsg::Auth {
                id_token: "t".into()
            })
            .unwrap()["t"],
            "auth"
        );
        assert_eq!(
            serde_json::to_value(ClientMsg::Dial {
                device_id: "123456789".into()
            })
            .unwrap()["t"],
            "dial"
        );
        let found: ServerMsg = serde_json::from_str(r#"{"t":"found","peer":"42"}"#).unwrap();
        assert!(matches!(found, ServerMsg::Found { peer } if peer == "42"));
    }
}

#[cfg(test)]
mod loopback {
    use super::*;

    struct Answerer {
        channels: mpsc::Sender<Arc<dyn DataChannel>>,
        gathered: mpsc::Sender<()>,
    }

    #[async_trait::async_trait]
    impl PeerConnectionEventHandler for Answerer {
        async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
            let _ = self.channels.try_send(channel);
        }

        async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
            if state == RTCIceGatheringState::Complete {
                let _ = self.gathered.try_send(());
            }
        }
    }

    /// Mimics the host: takes the offer, answers it without trickling.
    ///
    /// The host's data channel only appears once the client applies the answer
    /// and ICE connects, so the receiver comes back for the caller to await.
    async fn answer(offer: &str) -> (String, mpsc::Receiver<Arc<dyn DataChannel>>) {
        let (channel_tx, channel_rx) = mpsc::channel(1);
        let (gather_tx, mut gather_rx) = mpsc::channel(1);
        let handler = Arc::new(Answerer {
            channels: channel_tx,
            gathered: gather_tx,
        });

        let peer = PeerConnectionBuilder::new()
            .with_handler(handler)
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
            .build()
            .await
            .expect("answerer peer connection");

        peer.set_remote_description(
            RTCSessionDescription::offer(offer.to_string()).expect("parse offer"),
        )
        .await
        .expect("apply offer");
        let local = peer.create_answer(None).await.expect("create answer");
        peer.set_local_description(local)
            .await
            .expect("apply answer");

        tokio::time::timeout(GATHER_TIMEOUT, gather_rx.recv())
            .await
            .expect("answerer ICE gathering");
        let sdp = peer
            .local_description()
            .await
            .expect("answerer local description")
            .sdp;
        (sdp, channel_rx)
    }

    async fn read_exact(reader: &mut ChannelReceiver, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut buf = [0u8; 4096];
        while out.len() < len {
            let want = (len - out.len()).min(buf.len());
            let read = tokio::time::timeout(Duration::from_secs(10), reader.read(&mut buf[..want]))
                .await
                .expect("read timed out")
                .expect("read failed")
                .expect("data channel closed");
            out.extend_from_slice(&buf[..read]);
        }
        out
    }

    #[tokio::test]
    async fn negotiation_opens_the_channel_and_carries_split_frames() {
        let stop = AtomicBool::new(false);
        // No ICE servers: the loopback candidates are enough, and skipping STUN
        // keeps the test offline and fast.
        let mut peer = Peer::new(Vec::new()).await.expect("client peer connection");

        let offer = peer.publish_offer(&stop).await.expect("offer");
        assert!(
            offer.contains("a=ice-ufrag"),
            "offer must carry ICE credentials: {offer}"
        );
        assert!(
            offer.contains("m=application"),
            "offer must cover the data channel: {offer}"
        );

        let (sdp, mut host_channel_rx) = answer(&offer).await;
        peer.accept_answer(sdp).await.expect("apply answer");
        peer.wait_open(&stop).await.expect("channel opens");

        let host_channel = tokio::time::timeout(CHANNEL_TIMEOUT, host_channel_rx.recv())
            .await
            .expect("answerer saw the data channel")
            .expect("data channel");
        let mut host = ChannelReceiver::new(host_channel.clone());
        let mut client = ChannelReceiver::new(peer.channel.clone());

        // A frame larger than one 16 KiB data channel message, which is what the
        // screen stream sends, must survive the split and reassemble exactly.
        let frame = [0x5Au8; 40 * 1024];
        for chunk in frame.chunks(16 * 1024) {
            peer.channel
                .send(BytesMut::from(chunk))
                .await
                .expect("send frame chunk");
        }
        assert_eq!(read_exact(&mut host, frame.len()).await, frame);

        // The answer direction has to work too: the host's first frame is
        // smaller than one message, so it arrives whole.
        host_channel
            .send(BytesMut::from(&b"hello"[..]))
            .await
            .expect("host send");
        assert_eq!(read_exact(&mut client, 5).await, b"hello");
    }

    /// Cancelling a connect has to win over any pending relay wait. Otherwise
    /// the stop request sits behind the full answer timeout (up to 30 s) and the
    /// phone looks frozen after the user already gave up.
    #[tokio::test]
    async fn stopping_aborts_a_pending_relay_wait() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind relay stub");
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            // Accept and stay silent, like a relay that has not decided yet.
            let _held = listener.accept().await.expect("accept").0;
            std::future::pending::<()>().await;
        });
        let mut conn = relay::connect(&addr).await.expect("relay connect");
        let stop = Arc::new(AtomicBool::new(false));
        let flip = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            flip.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let err = wait_found(&mut conn, &stop).await.expect_err("stop cancels");
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stop took {:?}, it must not wait for the relay timeout",
            started.elapsed()
        );
    }
}
