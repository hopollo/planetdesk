//! Internet rendezvous for attended assistance.
//!
//! LAN discovery already lets a helper find this PC by device ID. Off the LAN
//! there is no broadcast, so while an assistance window is armed the host
//! claims its public device ID on the signaling relay. The relay tells a
//! helper where to send a WebRTC offer and forwards the answer; from then on
//! the session is peer-to-peer.
//!
//! The relay never receives the one-time code. It travels only inside the
//! DTLS data channel, and `server::handle` checks it before capabilities,
//! clipboard, pixels or input leave this machine. Wrong codes are rate limited
//! by `assist`, not by the relay, so a compromised relay gains nothing beyond
//! the ability to drop signaling.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use planetdesk_core::relay::{self, ClientMsg, ServerMsg};
use planetdesk_core::SessionConfig;
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

use crate::{assist, settings, webrtc_signaling};

/// How often the connection loop re-checks the arm state while idle.
const IDLE_TICK: Duration = Duration::from_secs(1);
/// Delay before reconnecting after the relay goes away.
const RETRY: Duration = Duration::from_secs(5);

/// Concurrent negotiations. Each offer allocates a peer connection, so an
/// unauthenticated flood must not be able to allocate without bound. The
/// helper that typed the right code is one of the first attempts.
const MAX_NEGOTIATIONS: usize = 8;

/// Runs forever on the server runtime. Does nothing unless `PD_RELAY` is set.
pub async fn run(cfg: SessionConfig) {
    let Some(addr) = relay_address() else {
        info!("no PD_RELAY set; internet assistance rendezvous is off");
        return;
    };

    loop {
        if !assist::snapshot().active || !settings::remote_control_enabled() {
            tokio::time::sleep(IDLE_TICK).await;
            continue;
        }
        match session(&addr, &cfg).await {
            Ok(()) => debug!("assistance window closed; leaving the relay"),
            Err(e) => {
                warn!(error = %e, "assistance rendezvous disconnected");
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

/// One relay connection for the lifetime of one armed assistance window.
async fn session(addr: &str, cfg: &SessionConfig) -> Result<()> {
    let mut conn = relay::connect(addr).await?;
    let device_id = assist::id();
    if !relay::valid_device_id(&device_id) {
        bail!("this PC has no usable assistance device id");
    }
    conn.sender().send(ClientMsg::Register {
        device_id: device_id.clone(),
    })?;
    // The relay answers immediately; wait for it so a rejected registration
    // (another live host claimed the ID) is retried instead of silently idle.
    match conn.recv().await {
        Some(ServerMsg::Registered) => {
            info!(device = %assist::format_id(&device_id), "assistance rendezvous registered")
        }
        Some(ServerMsg::Error { message }) => bail!("relay refused registration: {message}"),
        Some(other) => debug!(?other, "unexpected relay reply to registration"),
        None => bail!("relay closed during registration"),
    }

    let sender = conn.sender();
    let permits = Arc::new(Semaphore::new(MAX_NEGOTIATIONS));
    loop {
        if !assist::snapshot().active || !settings::remote_control_enabled() {
            sender.leave();
            return Ok(());
        }
        // Re-check the arm state once a second even when no message arrives.
        let next = tokio::time::timeout(IDLE_TICK, conn.recv()).await;
        let Some(msg) = (match next {
            Ok(msg) => msg,
            Err(_) => continue,
        }) else {
            bail!("relay closed the connection");
        };
        match msg {
            ServerMsg::Joined { peer } => {
                debug!(%peer, "a helper is looking for this PC");
            }
            ServerMsg::Signal { from, data } => {
                let Some(offer) = data.get("offer").and_then(|value| value.as_str()) else {
                    continue;
                };
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    warn!(%from, "too many concurrent assistance negotiations");
                    continue;
                };
                let offer = offer.to_string();
                let cfg = cfg.clone();
                let sender = sender.clone();
                tokio::spawn(async move {
                    let result = webrtc_signaling::answer_offer_sink(
                        &offer,
                        cfg,
                        format!("relay:{from}"),
                        webrtc_signaling::AnswerSink {
                            sender,
                            to: from.clone(),
                        },
                    )
                    .await;
                    if let Err(e) = result {
                        warn!(%from, error = %e, "assistance offer answer failed");
                    }
                    drop(permit);
                });
            }
            ServerMsg::Error { message } => {
                // A stale registration or a transient relay error: reconnect.
                bail!("relay error: {message}");
            }
            ServerMsg::Left => bail!("relay closed the rendezvous"),
            _ => {}
        }
    }
}

/// `PD_RELAY` is the deployment knob: `relay.example.com` or
/// `relay.example.com:47821`. Unset means internet assistance is unavailable
/// and the LAN path is unchanged.
pub fn relay_address() -> Option<String> {
    planetdesk_core::relay::configured_address()
}
