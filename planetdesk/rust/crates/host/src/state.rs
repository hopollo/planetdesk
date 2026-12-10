//! Live host state shared by the server threads and the desktop window.
//!
//! The window repaints on a timer instead of subscribing to events: a session
//! produces a burst of them and the UI only needs a few refreshes per second.

// The controller reads status over the pipe, so several fields of this model no
// longer have a reader. They stay until the session history has its own view.
#![allow(dead_code)]

use std::sync::{Mutex, OnceLock};

use crate::i18n::{self, Key};

/// One PC in the account's device list, as the window shows it.
#[derive(Debug, Clone, Default)]
pub struct DeviceRow {
    pub name: String,
    /// Reported platform, e.g. "windows".
    pub os: String,
    pub online: bool,
    /// True for this PC.
    pub here: bool,
}

/// One ended controller session shown in the window's recent list.
#[derive(Debug, Clone, Default)]
pub struct RecentRow {
    pub name: String,
    pub peer: String,
    /// Unix time the session started.
    pub started_unix: u64,
    pub duration_secs: u64,
}

/// What the window shows. Everything here is plain data so the UI thread can
/// copy it out under the lock and paint without holding it.
#[derive(Debug, Clone)]
pub struct HostState {
    pub name: String,
    /// `ip:port` a controller should dial.
    pub address: String,
    pub listening: bool,
    pub encoder: String,
    pub resolution: String,
    pub peer: Option<String>,
    /// Name the controller announced for itself, empty until it does.
    pub peer_name: String,
    /// When the current session started, for the duration readout.
    pub session_started: Option<std::time::Instant>,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub sessions: u64,
    /// Email of the signed-in account, empty when signed out.
    pub account_email: String,
    /// Short account status line for the window.
    pub account_status: String,
    pub account_busy: bool,
    /// Mirrors the Run key so the window can draw the switch.
    pub autostart: bool,
    /// True once the profile picture exists on disk.
    pub avatar_ready: bool,
    /// Stable remote-assistance identity, grouped for reading aloud.
    pub device_id: String,
    /// True while a one-time assistance code is live.
    pub assist_active: bool,
    /// The live code, grouped; empty when inactive.
    pub assist_code: String,
    /// Seconds left on the code, 0 when inactive.
    pub assist_remaining_secs: u64,
    /// Every PC the account knows about, online first.
    pub devices: Vec<DeviceRow>,
    /// Last line of interest, shown under the status so the window is never
    /// mute about why nothing is happening.
    pub detail: String,
    /// Mirrors the security switches so the window can draw them.
    pub allow_remote_control: bool,
    pub allow_file_transfer: bool,
    pub auto_lock: bool,
    pub has_password: bool,
    /// Ended sessions, newest first.
    pub recent: Vec<RecentRow>,
}

impl HostState {
    fn empty() -> Self {
        Self {
            name: String::new(),
            address: String::new(),
            listening: false,
            encoder: String::new(),
            resolution: String::new(),
            peer: None,
            peer_name: String::new(),
            session_started: None,
            fps: 0,
            bitrate_kbps: 0,
            sessions: 0,
            account_email: String::new(),
            account_status: i18n::tr(Key::NotSignedIn).into(),
            account_busy: false,
            autostart: false,
            avatar_ready: false,
            device_id: String::new(),
            assist_active: false,
            assist_code: String::new(),
            assist_remaining_secs: 0,
            devices: Vec::new(),
            detail: i18n::tr(Key::StartingUp).into(),
            allow_remote_control: true,
            allow_file_transfer: true,
            auto_lock: false,
            has_password: false,
            recent: Vec::new(),
        }
    }
}

static STATE: OnceLock<Mutex<HostState>> = OnceLock::new();

fn cell() -> &'static Mutex<HostState> {
    STATE.get_or_init(|| Mutex::new(HostState::empty()))
}

/// Reads a copy of the current state.
pub fn snapshot() -> HostState {
    cell()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| HostState::empty())
}

/// Mutates the state under the lock.
pub fn update(f: impl FnOnce(&mut HostState)) {
    if let Ok(mut guard) = cell().lock() {
        f(&mut guard);
    }
}

/// Identity of this machine, set once at startup.
pub fn identify(name: String, address: String) {
    update(|s| {
        s.name = name;
        s.address = address;
        s.detail = i18n::tr(Key::Listening).into();
    });
}

/// The user renamed this PC from the window.
pub fn rename(name: String) {
    update(|s| s.name = name);
}

pub fn listening() {
    update(|s| {
        s.listening = true;
        s.detail = i18n::tr(Key::Listening).into();
    });
}

/// Bumped per connection so a finished older session can't clear a newer one.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CURRENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Returns a token to pass to `peer_gone` when this session ends.
pub fn peer_connected(peer: String) -> u64 {
    let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    update(|s| {
        CURRENT.store(generation, std::sync::atomic::Ordering::SeqCst);
        s.sessions += 1;
        s.peer = Some(peer);
        s.peer_name.clear();
        s.session_started = Some(std::time::Instant::now());
        s.detail = i18n::tr(Key::SessionStarting).into();
    });
    generation
}

/// The controller's own name, from its Hello. Shown as "X is in control".
pub fn peer_named(name: String) {
    update(|s| {
        if s.peer.is_some() {
            s.peer_name = name;
        }
    });
}

pub fn peer_gone(generation: u64, reason: &str) {
    update(|s| {
        // An older session ending while a newer controller is live: keep the live one.
        if CURRENT.load(std::sync::atomic::Ordering::SeqCst) != generation {
            return;
        }
        s.peer = None;
        s.peer_name.clear();
        s.session_started = None;
        let reason = if reason == "closed" {
            i18n::tr(Key::ReasonClosed)
        } else {
            reason
        };
        s.detail = i18n::fill(i18n::tr(Key::SessionEnded), reason);
    });
}

pub fn encoder_ready(encoder: String, width: u32, height: u32) {
    update(|s| {
        s.encoder = encoder;
        s.resolution = format!("{width}x{height}");
        s.detail = i18n::tr(Key::Streaming).into();
    });
}

pub fn set_devices(rows: Vec<DeviceRow>) {
    update(|s| s.devices = rows);
}

pub fn set_avatar_ready(ready: bool) {
    update(|s| s.avatar_ready = ready);
}

pub fn set_autostart(enabled: bool) {
    update(|s| s.autostart = enabled);
}

/// Copies the assistance card's values into the state the window paints.
pub fn set_assist(device_id: String, active: bool, code: String, remaining_secs: u64) {
    update(|s| {
        s.device_id = device_id;
        s.assist_active = active;
        s.assist_code = code;
        s.assist_remaining_secs = remaining_secs;
    });
}

/// Copies the persisted security settings into the state the window paints.
pub fn set_security(
    allow_remote_control: bool,
    allow_file_transfer: bool,
    auto_lock: bool,
    has_password: bool,
    recent: Vec<RecentRow>,
) {
    update(|s| {
        s.allow_remote_control = allow_remote_control;
        s.allow_file_transfer = allow_file_transfer;
        s.auto_lock = auto_lock;
        s.has_password = has_password;
        s.recent = recent;
    });
}

pub fn account_signed_in(email: &str) {
    update(|s| {
        s.account_email = email.to_string();
        s.account_status = i18n::tr(Key::LinkedAccount).into();
        s.account_busy = false;
    });
}

pub fn account_signed_out() {
    update(|s| {
        s.account_email.clear();
        s.account_status = i18n::tr(Key::NotSignedIn).into();
        s.account_busy = false;
        s.devices.clear();
    });
}

pub fn account_busy(message: &str) {
    update(|s| {
        s.account_status = message.to_string();
        s.account_busy = true;
    });
}

pub fn account_error(message: &str) {
    update(|s| {
        // Keep it to one window line: the full text is in the log.
        let short: String = message.chars().take(90).collect();
        s.account_status = short;
        s.account_busy = false;
    });
}

pub fn account_synced() {
    update(|s| {
        if s.account_busy || s.account_email.is_empty() {
            return;
        }
        s.account_status = i18n::tr(Key::ListedAccount).into();
    });
}

pub fn capturing(fps: u32, bitrate_kbps: u32) {
    update(|s| {
        s.fps = fps;
        s.bitrate_kbps = bitrate_kbps;
    });
}
