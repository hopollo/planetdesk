//! Keeps this PC linked to the account: sign-in, token refresh, relay presence.
//!
//! One worker thread owns the session so the window never waits on a network
//! call. Presence is the relay connection itself: while the socket lives the PC
//! reads online, and the relay keeps the last known entry so an offline PC
//! still lists. Nothing here touches Firestore, so a PC costs no daily reads or
//! writes no matter how long it stays up.
//!
//! The controller signs in and out from another process, so the worker follows
//! the session file and treats a change as a reason to re-link at once.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use planetdesk_core::relay::{self, ClientMsg, DeviceInfo, Sender, ServerMsg};
use planetdesk_core::SessionConfig;
use tokio::sync::{Notify, Semaphore};
use tracing::{debug, info, warn};

use crate::account::{self, Session};
use crate::i18n::{self, Key};
use crate::net;
use crate::state;
use crate::webrtc_signaling::{self, AnswerSink};

static SESSION: OnceLock<Mutex<Option<Session>>> = OnceLock::new();
static WAKE: OnceLock<Arc<Notify>> = OnceLock::new();
/// SHA-256 of the WebTransport certificate, published with this device so a
/// controller can pin it without a manual copy/paste.
static WEBTRANSPORT_CERT_HASH: OnceLock<String> = OnceLock::new();
/// SHA-256 of the self-signed LAN (QUIC) certificate. A controller may only
/// dial this PC directly after pinning this value, and it arrives through the
/// account link, so a man in the middle cannot substitute its own certificate.
static LAN_CERT_HASH: OnceLock<String> = OnceLock::new();

/// First retry after a failed connect, doubling up to the cap.
const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// No account, or no relay configured: nothing to do until something changes.
const IDLE_WAIT: Duration = Duration::from_secs(60);
/// While connected, re-publish this often. This is a name refresh and a NAT
/// keepalive, not a heartbeat: the open socket is the presence.
const REPUBLISH: Duration = Duration::from_secs(300);
const AUTH_TIMEOUT: Duration = Duration::from_secs(20);
/// Answers allowed at once. Each allocates a peer connection, so a flood from a
/// compromised account must not allocate without bound.
const MAX_NEGOTIATIONS: usize = 8;

fn session_cell() -> &'static Mutex<Option<Session>> {
    SESSION.get_or_init(|| Mutex::new(None))
}

/// The live session, if any. Cloned so callers never hold the lock.
pub fn current() -> Option<Session> {
    session_cell().lock().ok().and_then(|guard| guard.clone())
}

fn set_session(session: Option<Session>) {
    if let Ok(mut guard) = session_cell().lock() {
        *guard = Some(session).flatten();
    }
}

fn notifier() -> &'static Arc<Notify> {
    WAKE.get_or_init(|| Arc::new(Notify::new()))
}

/// Nudges the worker so a sign-in, sign-out or rename shows up immediately
/// instead of on the next reconnect.
fn wake() {
    notifier().notify_one();
}

/// Publishes again right away, e.g. after the user renamed this PC.
pub fn republish() {
    wake();
}

/// Starts the worker. Called once at startup, after the window exists.
pub fn start(address: String, webtransport_cert_hash: String, lan_cert_hash: String) {
    let _ = WEBTRANSPORT_CERT_HASH.set(webtransport_cert_hash);
    let _ = LAN_CERT_HASH.set(lan_cert_hash);

    // Pick up a previous sign-in without touching the network on the UI thread.
    match account::load_session() {
        Some(stored) => {
            state::account_signed_in(&stored.email);
            state::set_avatar_ready(account::avatar_path().exists());
            set_session(Some(stored));
        }
        None => state::account_signed_out(),
    }

    if relay::configured_address().is_none() {
        info!("PD_RELAY is not set: the account link stays on the LAN only");
    }

    std::thread::Builder::new()
        .name("pd-account".into())
        .spawn(move || worker(address))
        .ok();
}

fn worker(address: String) {
    // The avatar download is network work too: do it here, not on the caller.
    if let Some(session) = current() {
        refresh_avatar(&session);
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            warn!(error = %e, "account worker cannot start a runtime");
            return;
        }
    };
    rt.block_on(presence(address));
}

/// One link at a time, forever. A lost link reconnects with backoff; a missing
/// account idles until the controller signs in.
async fn presence(address: String) {
    let mut backoff = RETRY_MIN;
    loop {
        let wait = match link(&address).await {
            Ok(Outcome::Idle) => {
                backoff = RETRY_MIN;
                IDLE_WAIT
            }
            Ok(Outcome::Closed) => {
                backoff = RETRY_MIN;
                RETRY_MIN
            }
            Err(e) => {
                warn!(error = %format!("{e:#}"), "account link lost");
                let wait = backoff;
                backoff = (backoff * 2).min(RETRY_MAX);
                wait
            }
        };
        // Wake early on a sign-in, a sign-out or a rename typed in the window.
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = notifier().notified() => {}
        }
    }
}

enum Outcome {
    /// Nothing to do until the session file or the configuration changes.
    Idle,
    /// The relay closed a healthy link; reconnect promptly.
    Closed,
}

/// Auths one relay connection and keeps it alive until it fails.
async fn link(address: &str) -> Result<Outcome> {
    adopt_disk_session();
    let Some(session) = current() else {
        return Ok(Outcome::Idle);
    };
    let Some(relay_addr) = relay::configured_address() else {
        return Ok(Outcome::Idle);
    };

    let session = ensure_token(&session).await?;
    let mut conn = relay::connect(&relay_addr)
        .await
        .with_context(|| format!("connect to the relay at {relay_addr}"))?;
    let sender = conn.sender();
    sender.send(ClientMsg::Auth {
        id_token: session.id_token.clone(),
    })?;

    // The relay verifies the Firebase ID token before anything else works.
    match tokio::time::timeout(AUTH_TIMEOUT, conn.recv()).await {
        Ok(Some(ServerMsg::Authed { uid })) if uid == session.uid => {}
        Ok(Some(ServerMsg::Authed { uid })) => {
            bail!(
                "the relay reports uid {uid} for the uid {} session",
                session.uid
            )
        }
        Ok(Some(ServerMsg::Error { message })) => {
            bail!("the relay refused this PC's account token: {message}")
        }
        Ok(Some(other)) => bail!("unexpected relay reply to auth: {other:?}"),
        Ok(None) => bail!("the relay closed the connection during auth"),
        Err(_) => bail!("the relay did not answer auth in time"),
    }

    publish(&sender, address)?;
    info!(address = %address, uid = %session.uid, "device published to the account");
    state::account_synced();

    let permits = Arc::new(Semaphore::new(MAX_NEGOTIATIONS));
    let mut clock = tokio::time::interval(REPUBLISH);
    clock.tick().await; // the first tick fires immediately
    loop {
        tokio::select! {
            incoming = conn.recv() => {
                let Some(msg) = incoming else {
                    return Ok(Outcome::Closed);
                };
                match msg {
                    ServerMsg::Signal { from, data } => {
                        let Some(offer) = data["offer"].as_str().filter(|sdp| !sdp.is_empty()) else {
                            debug!(%from, "ignoring relay signal without an offer");
                            continue;
                        };
                        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                            warn!(%from, "too many web sessions at once; offer dropped");
                            continue;
                        };
                        let sink = AnswerSink {
                            sender: sender.clone(),
                            to: from.clone(),
                        };
                        let offer = offer.to_string();
                        tokio::spawn(async move {
                            match webrtc_signaling::answer_offer_sink(
                                &offer,
                                SessionConfig::default(),
                                format!("relay:{from}"),
                                sink,
                            )
                            .await
                            {
                                Ok(()) => info!(%from, "web session handed to the session handler"),
                                Err(e) => warn!(%from, error = %e, "web session failed"),
                            }
                            drop(permit);
                        });
                    }
                    ServerMsg::Renamed { id, name } => {
                        if id != crate::assist::id() {
                            continue;
                        }
                        // The name was picked elsewhere (a phone); store it here
                        // so the window and the next publish agree.
                        info!(%name, "renamed from the account");
                        crate::settings::update(|settings| settings.device_name = name.clone());
                        state::rename(name);
                    }
                    ServerMsg::Wake {
                        device_id,
                        mac,
                        broadcast,
                    } => {
                        if !crate::settings::allow_remote_boot_enabled() {
                            debug!(%device_id, "ignoring relay wake: remote boot is off");
                            continue;
                        }
                        if crate::wol::send_magic_packet(&mac, &broadcast) {
                            info!(%device_id, "relay wake magic packet sent on the LAN");
                        } else {
                            warn!(%device_id, "relay wake packet could not be sent");
                        }
                    }
                    ServerMsg::Joined { peer } => debug!(%peer, "controller joined"),
                    ServerMsg::Error { message } => {
                        bail!("relay error: {message}");
                    }
                    ServerMsg::Left => return Ok(Outcome::Closed),
                    other => debug!(?other, "unexpected relay message"),
                }
            }
            // A rename in the window, or a token refreshed by another process.
            _ = notifier().notified() => {
                adopt_disk_session();
                if current().is_none() {
                    sender.leave();
                    return Ok(Outcome::Idle);
                }
                publish(&sender, address)?;
            }
            _ = clock.tick() => {
                let Some(live) = current() else {
                    sender.leave();
                    return Ok(Outcome::Idle);
                };
                if live.uid != session.uid {
                    // A different account replaced this one: link from scratch.
                    return Ok(Outcome::Closed);
                }
                if live.id_token != session.id_token {
                    // Refreshed elsewhere (or by us): re-auth so the relay's
                    // record matches, then republish the current name.
                    let live = ensure_token(&live).await?;
                    sender.send(ClientMsg::Auth {
                        id_token: live.id_token.clone(),
                    })?;
                }
                publish(&sender, address)?;
            }
        }
    }
}

/// Announces this PC. The device ID is the local assistance identity, which is
/// stable across restarts and address changes, so a remembered PC still dials.
fn publish(sender: &Sender, address: &str) -> Result<()> {
    let wake = crate::settings::allow_remote_boot_enabled()
        .then(crate::wol::wake_info)
        .flatten()
        .unwrap_or_default();
    let device = DeviceInfo {
        id: crate::assist::id(),
        name: crate::hostname(),
        os: std::env::consts::OS.to_string(),
        address: address.to_string(),
        webtransport_cert_hash: WEBTRANSPORT_CERT_HASH.get().cloned().unwrap_or_default(),
        lan_cert_hash: LAN_CERT_HASH.get().cloned().unwrap_or_default(),
        mac: wake.mac,
        broadcast: wake.broadcast,
        version: env!("CARGO_PKG_VERSION").to_string(),
    };
    sender.send(ClientMsg::Publish { device })
}

/// Refreshes the token when it is about to expire and persists it, so the
/// controller's copy of the session file stays usable too.
async fn ensure_token(session: &Session) -> Result<Session> {
    if !session.expired() {
        return Ok(session.clone());
    }
    let stale = session.clone();
    let fresh = tokio::task::spawn_blocking(move || account::refresh_session(&stale))
        .await
        .context("token refresh task failed")?;
    let fresh = match fresh {
        Ok(fresh) => fresh,
        Err(e) => {
            state::account_error(&i18n::fill(i18n::tr(Key::SessionExpired), &e.to_string()));
            return Err(e);
        }
    };
    info!("account token refreshed");
    let _ = account::save_session(&fresh);
    state::account_signed_in(&fresh.email);
    set_session(Some(fresh.clone()));
    Ok(fresh)
}

/// The controller signs in and out by writing the shared session file, so
/// the worker follows that file instead of only reading it at startup.
fn adopt_disk_session() {
    match (account::load_session(), current()) {
        (Some(disk), Some(live)) if disk.uid == live.uid => {
            // A refresh written by the controller keeps the token current.
            if disk.id_token != live.id_token {
                set_session(Some(disk));
            }
        }
        (Some(disk), _) => {
            info!(email = %disk.email, "account picked up from the controller");
            state::account_signed_in(&disk.email);
            set_session(Some(disk));
        }
        (None, Some(_)) => {
            info!("controller signed out");
            set_session(None);
            state::account_signed_out();
        }
        (None, None) => {}
    }
}

/// Accepts a controller only when its Firebase ID token belongs to the account
/// this PC is signed into. Firebase checks the signature and expiry for us.
/// Blocking: one HTTPS round trip, on the session's own thread.
pub fn verify_controller(token: &str) -> Result<()> {
    let session = current().context("this PC is not signed in to an account")?;
    if token.trim().is_empty() {
        bail!("the controller sent no account token");
    }
    let creds = account::Credentials::load()?;
    let url = format!(
        "https://identitytoolkit.googleapis.com/v1/accounts:lookup?key={}",
        creds.api_key
    );
    let body = serde_json::json!({ "idToken": token }).to_string();
    let answer = net::post_json(&url, &body).context("Firebase rejected the controller token")?;
    let uid = answer["users"][0]["localId"].as_str().unwrap_or("");
    if uid.is_empty() || uid != session.uid {
        bail!("the controller is signed in to a different account (controller uid '{uid}')");
    }
    Ok(())
}

/// Downloads the profile picture once and tells the window it can draw it.
fn refresh_avatar(session: &Session) {
    let path = account::avatar_path();
    if !path.exists() && !session.picture.is_empty() {
        if let Err(e) = net::download(&session.picture, &path) {
            warn!(error = %e, "avatar download failed");
        }
    }
    state::set_avatar_ready(path.exists());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cell_round_trips() {
        let session = Session {
            uid: "u1".into(),
            email: "a@b.c".into(),
            id_token: "t".into(),
            refresh_token: "r".into(),
            expires_at: 0,
            picture: String::new(),
            name: String::new(),
        };
        set_session(Some(session.clone()));
        assert_eq!(current().map(|s| s.uid), Some("u1".to_string()));
        set_session(None);
        assert!(current().is_none());
    }
}
