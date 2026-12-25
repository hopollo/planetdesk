//! WebRTC remote access: answering one offer.
//!
//! The PC has no public address, so a signed-in controller's offer reaches this
//! machine over the relay socket that `cloud` keeps open for the account, and
//! the answer goes back the same way. No Firestore document is involved, so a
//! session costs zero account reads or writes.
//!
//! The data channel is ordered and reliable and carries exactly the same
//! `[kind][len BE][payload]` frames as the QUIC and WebTransport listeners, so
//! the session handler (including the account-token check on Hello) is shared.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use planetdesk_core::relay::{ClientMsg, Sender as RelaySender};
use planetdesk_core::SessionConfig;
use tokio::sync::mpsc;
use tracing::{info, warn};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState, RTCSessionDescription,
};

/// The label the controller passes to `createDataChannel`; anything else on
/// the connection is ignored.
const CHANNEL_LABEL: &str = "planetdesk";

/// Where the answer SDP goes: the relay socket the host already holds, plus
/// the controller's routing handle.
pub(crate) struct AnswerSink {
    pub sender: RelaySender,
    pub to: String,
}

/// Answers an offer and hands the opened data channel to the session handler.
///
/// One negotiation per call: the caller bounds how many run at once, because
/// each one allocates a peer connection.
pub(crate) async fn answer_offer_sink(
    offer_sdp: &str,
    cfg: SessionConfig,
    peer_label: String,
    sink: AnswerSink,
) -> Result<()> {
    let (gather_tx, mut gather_rx) = mpsc::channel::<()>(1);
    let (channel_tx, mut channel_rx) = mpsc::channel::<Arc<dyn DataChannel>>(4);
    let (state_tx, mut state_rx) = mpsc::channel::<()>(1);

    let pc = PeerConnectionBuilder::new()
        .with_configuration(
            RTCConfigurationBuilder::new()
                .with_ice_servers(ice_servers())
                .build(),
        )
        .with_handler(Arc::new(SignalHandler {
            gather: gather_tx,
            channels: channel_tx,
            states: state_tx,
        }))
        .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
        // Unbounded by default: `send` then never waits, so a slow link piles up
        // seconds of old picture and the encoder never learns to skip or slow
        // down. Same limit as the QUIC send window.
        .with_data_channel_send_buffer_limit(128 * 1024)
        .build()
        .await
        .context("build webrtc peer connection")?;
    let pc: Arc<dyn PeerConnection> = Arc::new(pc);

    let opened = open_channel(
        &pc,
        offer_sdp,
        sink,
        &mut gather_rx,
        &mut channel_rx,
        &mut state_rx,
    )
    .await;
    match opened {
        Ok((channel, input)) => {
            let gone = watch_link(pc.clone(), state_rx);
            let io = crate::server::SessionIo::webrtc(peer_label, channel, pc, Some(input), gone);
            crate::server::spawn_session(io, cfg);
            Ok(())
        }
        Err(e) => {
            // Dropping it would leave its driver running.
            let _ = pc.close().await;
            Err(e)
        }
    }
}

/// Ends the session when the link fails after it opened, for example when the
/// controller loses its network or its app is killed. Closing the peer also
/// frees a writer blocked on the dead link. Stops when the session drops the
/// returned receiver.
fn watch_link(pc: Arc<dyn PeerConnection>, mut state_rx: mpsc::Receiver<()>) -> mpsc::Receiver<()> {
    let (gone_tx, gone_rx) = mpsc::channel(1);
    tokio::spawn(async move {
        tokio::select! {
            _ = gone_tx.closed() => {}
            Some(()) = state_rx.recv() => {
                let _ = gone_tx.try_send(());
                let _ = pc.close().await;
            }
        }
    });
    gone_rx
}

/// Negotiates and waits for the reliable channel to be writable. Returns it with
/// the gamepad input channel. The caller closes `pc` on error.
async fn open_channel(
    pc: &Arc<dyn PeerConnection>,
    offer_sdp: &str,
    sink: AnswerSink,
    gather_rx: &mut mpsc::Receiver<()>,
    channel_rx: &mut mpsc::Receiver<Arc<dyn DataChannel>>,
    state_rx: &mut mpsc::Receiver<()>,
) -> Result<(Arc<dyn DataChannel>, Arc<dyn DataChannel>)> {
    // Controller gamepad states ride their own unordered, unreliable channel so
    // a lost packet never head-of-line blocks a newer state behind it. Both
    // sides create it out of band with the same id, so it is never announced
    // in-band and `on_data_channel` stays filtered to the reliable channel.
    let input = pc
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
        .context("create webrtc input channel")?;

    pc.set_remote_description(RTCSessionDescription::offer(offer_sdp.to_string())?)
        .await
        .context("set webrtc offer")?;
    let answer = pc
        .create_answer(None)
        .await
        .context("create webrtc answer")?;
    pc.set_local_description(answer)
        .await
        .context("set webrtc answer")?;

    // Non-trickle: the answer must already contain every candidate.
    if tokio::time::timeout(Duration::from_secs(10), gather_rx.recv())
        .await
        .is_err()
    {
        warn!("webrtc ICE gathering did not complete; answering with gathered candidates");
    }
    let local = pc
        .local_description()
        .await
        .context("webrtc has no local description")?;
    // The relay only routes this blob. The identity check happens later,
    // inside the data channel, on the controller's account token.
    sink.sender.send(ClientMsg::Signal {
        to: sink.to.clone(),
        data: serde_json::json!({ "answer": local.sdp }),
    })?;
    info!(to = %sink.to, "webrtc answer sent through the relay");

    // `on_data_channel` must not inspect the channel: reading its label takes
    // the peer-connection lock the driver is holding while it dispatches this
    // callback. Filter here, on our own task instead.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let channel = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let next = tokio::select! {
            channel = channel_rx.recv() => channel.context("webrtc data channel never arrived")?,
            _ = tokio::time::timeout(remaining, state_rx.recv()) => {
                return Err(anyhow!("webrtc connection failed before the data channel opened"));
            }
        };
        if next.label().await.unwrap_or_default() == CHANNEL_LABEL {
            break next;
        }
        let _ = next.close().await;
    };

    // The channel exists once SCTP is up but is not writable until OnOpen.
    loop {
        match tokio::time::timeout(Duration::from_secs(25), channel.poll()).await {
            Ok(Some(DataChannelEvent::OnOpen)) => break,
            Ok(Some(DataChannelEvent::OnClose))
            | Ok(Some(DataChannelEvent::OnClosing))
            | Ok(None) => {
                return Err(anyhow!("webrtc data channel closed before opening"));
            }
            Ok(Some(_)) => continue,
            Err(_) => {
                return Err(anyhow!("webrtc data channel did not open in time"));
            }
        }
    }

    Ok((channel, input))
}

struct SignalHandler {
    gather: mpsc::Sender<()>,
    channels: mpsc::Sender<Arc<dyn DataChannel>>,
    states: mpsc::Sender<()>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for SignalHandler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gather.try_send(());
        }
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        let _ = self.channels.try_send(channel);
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if matches!(
            state,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
        ) {
            let _ = self.states.try_send(());
        }
    }
}

/// STUN is always present. TURN is opt-in through the environment so a host
/// behind a symmetric NAT can be reached from outside the LAN:
/// `PD_TURN_URL` (`turn:host:3478` or a comma-separated list),
/// `PD_TURN_USERNAME`, `PD_TURN_CREDENTIAL`.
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
        let username = std::env::var("PD_TURN_USERNAME").unwrap_or_default();
        let credential = std::env::var("PD_TURN_CREDENTIAL").unwrap_or_default();
        info!(
            turn = %urls.join(","),
            username = %if username.is_empty() { "none" } else { "set" },
            "webrtc TURN relay configured"
        );
        servers.push(RTCIceServer {
            urls,
            username,
            credential,
        });
    }
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_link_ends_the_session_read() {
        let (gather, _g) = mpsc::channel(1);
        let (channels, _c) = mpsc::channel(4);
        let (states, state_rx) = mpsc::channel(1);
        let handler = Arc::new(SignalHandler {
            gather,
            channels,
            states,
        });
        let pc: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_configuration(RTCConfigurationBuilder::new().build())
                .with_handler(handler.clone())
                .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
                .build()
                .await
                .unwrap(),
        );
        let channel = pc.create_data_channel(CHANNEL_LABEL, None).await.unwrap();
        let gone = watch_link(pc.clone(), state_rx);
        let mut io =
            crate::server::SessionIo::webrtc("test".into(), channel, pc, None, gone);
        let mut buf = [0u8; 16];

        // A quiet but healthy link keeps the session.
        let quiet = tokio::time::timeout(Duration::from_millis(100), io.recv.read(&mut buf));
        assert!(quiet.await.is_err());

        handler
            .on_connection_state_change(RTCPeerConnectionState::Disconnected)
            .await;
        let paused = tokio::time::timeout(Duration::from_millis(100), io.recv.read(&mut buf));
        assert!(paused.await.is_err(), "a short dropout must not end it");

        handler
            .on_connection_state_change(RTCPeerConnectionState::Failed)
            .await;
        let read = tokio::time::timeout(Duration::from_secs(5), io.recv.read(&mut buf))
            .await
            .expect("the read must end");
        assert!(!matches!(read, Ok(Some(_))));
    }

    #[test]
    fn ice_servers_always_include_stun() {
        let servers = ice_servers();
        assert!(servers
            .iter()
            .any(|server| server.urls.iter().any(|url| url.starts_with("stun:"))));
    }
}
