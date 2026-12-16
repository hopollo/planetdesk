//! Push-only account device list over the signaling relay.
//!
//! The relay re-sends the list on every change, so the phone never polls a
//! cloud database: one authenticated socket and one `Subscribe` are enough.
//! Rename and forget ride the same socket, which keeps them ordered with the
//! list updates they cause.
//!
//! The FFI layer in `ffi.rs` owns the pointer to [`DeviceList`]; this module
//! only knows how to keep it current.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{bail, Result};
use planetdesk_core::relay::{self, ClientMsg, DeviceEntry, ServerMsg};
use serde::Serialize;
use tokio::sync::mpsc;

const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// Signed out or no relay configured: nothing to do until something changes.
const IDLE_WAIT: Duration = Duration::from_secs(60);
const AUTH_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_POLL: Duration = Duration::from_millis(100);

/// Locks the device-list state, recovering from a poisoned mutex.
///
/// The list is polled from Dart on one thread while the worker owns the socket
/// on another. If either ever panics while holding the lock, every later FFI
/// call would otherwise panic inside `extern "C"` and abort the whole app.
fn lock_state(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("device list mutex was poisoned; recovering");
        poisoned.into_inner()
    })
}

/// The JSON shape the Dart side parses. `seq` advances on every change so the
/// phone can skip unchanged polls without diffing the whole list.
#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub seq: u64,
    pub live: bool,
    pub error: Option<String>,
    pub list: Vec<DeviceEntry>,
}

struct State {
    relay: String,
    uid: String,
    id_token: String,
    live: bool,
    error: Option<String>,
    list: Vec<DeviceEntry>,
    seq: u64,
}

enum Command {
    /// Rename, forget, or an explicit re-subscribe.
    Relay(ClientMsg),
    /// The token or relay changed; drop the socket and authenticate again.
    Reconnect,
}

enum Outcome {
    /// The socket ended cleanly (server close, stop, or a wake).
    Closed,
}

pub struct DeviceList {
    state: Arc<Mutex<State>>,
    commands: mpsc::UnboundedSender<Command>,
    stop: Arc<AtomicBool>,
    /// Advances only after a snapshot was copied into the caller's buffer.
    seen: u64,
    join: Option<JoinHandle<()>>,
}

impl DeviceList {
    /// Starts the subscription thread. An empty relay or token leaves the list
    /// idle until [`Self::set_token`] supplies one.
    pub fn start(relay: String, uid: String, id_token: String) -> Self {
        let state = Arc::new(Mutex::new(State {
            relay: relay.trim().to_string(),
            uid: uid.trim().to_string(),
            id_token: id_token.trim().to_string(),
            live: false,
            error: None,
            list: Vec::new(),
            seq: 1,
        }));
        let (commands, command_rx) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let join = {
            let state = state.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("pd-device-list".into())
                .spawn(move || {
                    let rt = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(rt) => rt,
                        Err(e) => {
                            set_error(&state, format!("device list runtime: {e}"));
                            return;
                        }
                    };
                    rt.block_on(run(state, command_rx, stop));
                })
                .ok()
        };
        Self {
            state,
            commands,
            stop,
            seen: 0,
            join,
        }
    }

    /// Returns the newest snapshot and its sequence, or `None` when nothing
    /// changed since [`Self::mark_seen`].
    pub fn changed_json(&self) -> Result<Option<(u64, String)>> {
        let (seq, snapshot) = {
            let state = lock_state(&self.state);
            if state.seq == self.seen {
                return Ok(None);
            }
            (
                state.seq,
                Snapshot {
                    seq: state.seq,
                    live: state.live,
                    error: state.error.clone(),
                    list: state.list.clone(),
                },
            )
        };
        Ok(Some((seq, serde_json::to_string(&snapshot)?)))
    }

    /// Marks a snapshot as delivered. Kept separate so a buffer that was too
    /// small does not lose the update.
    pub fn mark_seen(&mut self, seq: u64) {
        self.seen = seq;
    }

    /// Replaces the token, reconnecting only when it actually changed.
    pub fn set_token(&self, token: &str) {
        let token = token.trim();
        let changed = {
            let mut state = lock_state(&self.state);
            if state.id_token == token {
                false
            } else {
                state.id_token = token.to_string();
                true
            }
        };
        if changed {
            let _ = self.commands.send(Command::Reconnect);
        }
    }

    /// Asks the relay for the current list again. Also wakes an idle thread,
    /// which is what makes "refresh" work right after signing in.
    pub fn refresh(&self) {
        let _ = self.commands.send(Command::Relay(ClientMsg::Subscribe));
    }

    pub fn rename(&self, id: &str, name: &str) -> bool {
        let id = id.trim();
        let name = relay::clean_device_name(name);
        if id.is_empty() {
            return false;
        }
        self.commands
            .send(Command::Relay(ClientMsg::Rename {
                id: id.to_string(),
                name,
            }))
            .is_ok()
    }

    pub fn forget(&self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        self.commands
            .send(Command::Relay(ClientMsg::Forget { id: id.to_string() }))
            .is_ok()
    }

    /// Asks the relay to wake a sleeping device through another online host of
    /// this account on the same subnet.
    pub fn wake(&self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        self.commands
            .send(Command::Relay(ClientMsg::Wake {
                device_id: id.to_string(),
            }))
            .is_ok()
    }

    /// The credentials a session needs, when the list is signed in.
    pub fn credentials(&self, device_id: &str) -> Option<crate::RemoteCredentials> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return None;
        }
        let state = lock_state(&self.state);
        if state.id_token.is_empty() {
            return None;
        }
        Some(crate::RemoteCredentials {
            uid: state.uid.clone(),
            device_id: device_id.to_string(),
            id_token: state.id_token.clone(),
        })
    }
}

impl Drop for DeviceList {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.commands.send(Command::Reconnect);
        // The thread may be inside a 20 s auth timeout. It owns only the Arc'd
        // state, so letting it finish in the background is safe.
        let _ = self.join.take();
    }
}

async fn run(
    state: Arc<Mutex<State>>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    stop: Arc<AtomicBool>,
) {
    let mut backoff = RETRY_MIN;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let (addr, token) = {
            let state = lock_state(&state);
            (state.relay.clone(), state.id_token.clone())
        };
        if addr.is_empty() || token.is_empty() {
            mark_idle(&state);
            wait_or_command(&mut commands, IDLE_WAIT, &stop).await;
            continue;
        }
        match subscribe(&state, &addr, &token, &mut commands, &stop).await {
            Ok(Outcome::Closed) => backoff = RETRY_MIN,
            Err(e) => {
                set_error(&state, format!("{e:#}"));
                let wait = backoff;
                backoff = (backoff * 2).min(RETRY_MAX);
                wait_or_command(&mut commands, wait, &stop).await;
            }
        }
        // A healthy close still needs a moment; a wake (token change) should
        // reconnect immediately, so the wait returns early.
        wait_or_command(&mut commands, RETRY_MIN, &stop).await;
    }
}

async fn subscribe(
    state: &Arc<Mutex<State>>,
    addr: &str,
    token: &str,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    stop: &Arc<AtomicBool>,
) -> Result<Outcome> {
    let mut conn = relay::connect(addr).await?;
    let sender = conn.sender();
    sender.send(ClientMsg::Auth {
        id_token: token.to_string(),
    })?;
    match tokio::time::timeout(AUTH_TIMEOUT, conn.recv()).await {
        Ok(Some(ServerMsg::Authed { uid })) => {
            let mut state = lock_state(state);
            state.uid = uid;
        }
        Ok(Some(ServerMsg::Error { message })) => {
            bail!("the relay refused this account: {message}")
        }
        Ok(Some(other)) => bail!("unexpected relay reply to sign-in: {other:?}"),
        Ok(None) => bail!("the relay closed the connection during sign-in"),
        Err(_) => bail!("the relay did not answer sign-in in time"),
    }
    sender.send(ClientMsg::Subscribe)?;
    set_live(state, true, None);

    loop {
        tokio::select! {
            _ = wait_stop(stop) => return Ok(Outcome::Closed),
            command = commands.recv() => {
                match command {
                    Some(Command::Relay(msg)) => {
                        if sender.send(msg).is_err() {
                            return Ok(Outcome::Closed);
                        }
                    }
                    Some(Command::Reconnect) | None => return Ok(Outcome::Closed),
                }
            }
            message = conn.recv() => {
                match message {
                    Some(ServerMsg::Devices { list }) => apply_list(state, list),
                    Some(ServerMsg::Renamed { id, name }) => {
                        let mut state = lock_state(state);
                        if let Some(entry) = state.list.iter_mut().find(|entry| entry.info.id == id) {
                            entry.info.name = name;
                            state.seq = state.seq.wrapping_add(1);
                        }
                    }
                    Some(ServerMsg::Error { message }) => bail!("relay error: {message}"),
                    Some(_) => {}
                    None => return Ok(Outcome::Closed),
                }
            }
        }
    }
}

fn apply_list(state: &Arc<Mutex<State>>, list: Vec<DeviceEntry>) {
    let mut state = lock_state(state);
    // The relay re-sends on every change, but an unchanged list (for example a
    // reconnect) must not wake the UI.
    if state.list == list {
        return;
    }
    state.list = list;
    state.error = None;
    state.seq = state.seq.wrapping_add(1);
}

fn set_live(state: &Arc<Mutex<State>>, live: bool, error: Option<String>) {
    let mut state = lock_state(state);
    if state.live == live && state.error == error {
        return;
    }
    state.live = live;
    state.error = error;
    state.seq = state.seq.wrapping_add(1);
}

fn set_error(state: &Arc<Mutex<State>>, message: String) {
    // Details (relay address, library errors) go to the log, never the UI.
    tracing::warn!(error = %message, "device list unavailable");
    let message = "Online devices are unavailable right now.".to_string();
    set_live(state, false, Some(message));
}

fn mark_idle(state: &Arc<Mutex<State>>) {
    set_live(state, false, None);
}

async fn wait_or_command(
    commands: &mut mpsc::UnboundedReceiver<Command>,
    wait: Duration,
    stop: &Arc<AtomicBool>,
) {
    tokio::select! {
        _ = tokio::time::sleep(wait) => {}
        _ = commands.recv() => {}
        _ = wait_stop(stop) => {}
    }
}

async fn wait_stop(stop: &Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(STOP_POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetdesk_core::relay::DeviceInfo;

    fn entry(id: &str, name: &str) -> DeviceEntry {
        DeviceEntry {
            info: DeviceInfo {
                id: id.into(),
                name: name.into(),
                os: "windows".into(),
                address: "10.0.0.5:47820".into(),
                webtransport_cert_hash: String::new(),
                lan_cert_hash: String::new(),
                mac: String::new(),
                broadcast: String::new(),
                version: String::new(),
            },
            online: true,
            last_seen: 42,
        }
    }

    fn list() -> DeviceList {
        DeviceList::start(String::new(), String::new(), String::new())
    }

    #[test]
    fn snapshots_carry_the_fields_dart_maps() {
        let list = list();
        apply_list(&list.state, vec![entry("123456789", "Studio")]);
        let (seq, json) = list.changed_json().unwrap().expect("first snapshot");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["seq"], seq);
        assert_eq!(value["live"], false);
        assert_eq!(value["list"][0]["info"]["id"], "123456789");
        assert_eq!(value["list"][0]["info"]["name"], "Studio");
        assert_eq!(value["list"][0]["info"]["address"], "10.0.0.5:47820");
        assert_eq!(value["list"][0]["online"], true);
    }

    #[test]
    fn unchanged_state_is_not_reported_twice() {
        let mut list = list();
        apply_list(&list.state, vec![entry("1", "A")]);
        let (seq, _) = list.changed_json().unwrap().expect("first snapshot");
        list.mark_seen(seq);
        assert!(list.changed_json().unwrap().is_none());
        // An identical re-send must not bump the sequence either.
        apply_list(&list.state, vec![entry("1", "A")]);
        assert!(list.changed_json().unwrap().is_none());
        apply_list(&list.state, vec![entry("2", "B")]);
        assert!(list.changed_json().unwrap().is_some());
    }

    #[test]
    fn credentials_need_a_token_and_device() {
        let list = list();
        assert!(list.credentials("123").is_none());
        list.set_token("token");
        assert!(list.credentials("  ").is_none());
        let creds = list.credentials("123").expect("credentials");
        assert_eq!(creds.device_id, "123");
        assert_eq!(creds.id_token, "token");
    }

    #[test]
    fn wake_requires_a_device_id_and_queues_the_message() {
        let list = list();
        assert!(!list.wake("  "));
        assert!(list.wake("123456789"));
    }

    #[test]
    fn a_poisoned_state_mutex_does_not_abort_the_next_poll() {
        let list = list();
        apply_list(&list.state, vec![entry("1", "A")]);
        let on_thread = list.state.clone();
        let _ = std::thread::spawn(move || {
            let _guard = on_thread.lock().unwrap();
            panic!("the device worker panicked while holding the lock");
        })
        .join();
        // Polling from Dart used to panic here, across the FFI boundary.
        assert!(list.changed_json().unwrap().is_some());
    }
}
