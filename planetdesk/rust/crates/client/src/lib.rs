//! PlanetDesk controller core: connects to a host, decodes H.264 and exposes
//! the latest frame through a small C ABI that Flutter consumes via FFI.

// The FFI entry points follow the C ABI: their pointers are validated by the
// caller contract, not by Rust's type system, so they cannot be `unsafe fn`
// without breaking the generated Dart bindings.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

// The SPS reader only exists to recover from an Android decoder that cannot
// reconfigure itself, but its unit tests also run on the desktop.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod bitstream;
mod connect;
mod decode;
mod desktop_hook;
mod devices;
#[cfg(windows)]
mod mf_decode;
mod mic;
mod pads;
mod recording;
mod remote;
pub use devices::DeviceList;
pub use remote::Credentials as RemoteCredentials;

#[cfg(target_os = "android")]
pub mod android_log;
pub mod ffi;
#[cfg(target_os = "android")]
pub mod mediacodec;

pub use connect::{DisplayRow, SessionStats, WindowRow};

/// Win and Alt+Tab capture for the desktop controller.
///
/// Windows keeps those keys for itself while the controller window is in front,
/// so a low-level hook records them and the desktop UI forwards the pairs like
/// any other key. Everything else still reaches the window normally.
pub mod hotkeys {
    /// Installs the hook and starts its message loop. Returns false when the
    /// hook could not be installed, in which case Win and Alt+Tab stay local.
    pub fn start() -> bool {
        crate::desktop_hook::pd_hotkey_start() != 0
    }

    /// Removes the hook. Safe to call when it was never started.
    pub fn stop() {
        let _ = crate::desktop_hook::pd_hotkey_stop();
    }

    /// Drains queued transitions as `(scancode, down)`, oldest first.
    pub fn poll() -> Vec<(u32, bool)> {
        let mut packed = [0i32; 64];
        // SAFETY: the buffer is owned here and `packed.len()` is its capacity.
        let count = unsafe {
            crate::desktop_hook::pd_hotkey_poll(packed.as_mut_ptr(), packed.len() as i32)
        };
        let count = count.clamp(0, packed.len() as i32) as usize;
        packed[..count]
            .iter()
            .map(|value| (((*value as u32) >> 1) & 0x1ffff, value & 1 == 1))
            .collect()
    }
}

static LOCAL_CURSOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Desktop controllers show the local mouse pointer over the picture, so the
/// host leaves its (one round trip late) pointer out of the video. Touch
/// controllers keep the default and get the pointer drawn into the stream.
pub fn set_local_cursor(enabled: bool) {
    LOCAL_CURSOR.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub fn local_cursor() -> bool {
    LOCAL_CURSOR.load(std::sync::atomic::Ordering::Relaxed)
}

/// Receives every decoded host audio chunk (interleaved i16, rate, channels)
/// on the network thread, so playback never waits on a UI repaint.
pub type AudioSink = std::sync::Arc<dyn Fn(&[i16], u32, u16) + Send + Sync>;
static AUDIO_SINK: std::sync::RwLock<Option<AudioSink>> = std::sync::RwLock::new(None);

pub fn set_audio_sink(sink: Option<AudioSink>) {
    if let Ok(mut slot) = AUDIO_SINK.write() {
        *slot = sink;
    }
}

pub(crate) fn audio_sink() -> Option<AudioSink> {
    AUDIO_SINK.read().ok().and_then(|s| s.clone())
}

/// Name this controller sends in its Hello. The host window shows it as
/// "X is in control", so it must be the phone's own name, not an address.
static CLIENT_NAME: Mutex<Option<String>> = Mutex::new(None);

pub fn set_client_name(name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    if let Ok(mut guard) = CLIENT_NAME.lock() {
        *guard = Some(name.to_string());
    }
}

pub fn client_name() -> Option<String> {
    CLIENT_NAME.lock().ok().and_then(|guard| guard.clone())
}

/// Firebase ID token sent in the Hello. The host refuses a session that does
/// not prove it belongs to the account the PC is signed into.
static AUTH_TOKEN: Mutex<Option<String>> = Mutex::new(None);

pub fn set_auth_token(token: &str) {
    if let Ok(mut guard) = AUTH_TOKEN.lock() {
        let token = token.trim();
        *guard = (!token.is_empty()).then(|| token.to_string());
    }
}

pub fn auth_token() -> Option<String> {
    AUTH_TOKEN.lock().ok().and_then(|guard| guard.clone())
}

/// Optional connection password set at the host, sent in the Hello.
static ACCESS_PASSWORD: Mutex<Option<String>> = Mutex::new(None);

pub fn set_access_password(password: &str) {
    if let Ok(mut guard) = ACCESS_PASSWORD.lock() {
        let password = password.trim();
        *guard = (!password.is_empty()).then(|| password.to_string());
    }
}

pub fn access_password() -> Option<String> {
    ACCESS_PASSWORD.lock().ok().and_then(|guard| guard.clone())
}

/// Attended assistance credentials: device ID + one-time code shown on the
/// host. Both are sent in the Hello and cleared before every ordinary connect
/// so a stale code can never ride along into another session.
static ASSIST: Mutex<Option<(String, String)>> = Mutex::new(None);

pub fn set_assist(device_id: &str, code: &str) {
    if let Ok(mut guard) = ASSIST.lock() {
        let id: String = device_id.chars().filter(char::is_ascii_digit).collect();
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        *guard = (!id.is_empty() && !code.is_empty()).then_some((id, code));
    }
}

pub fn assist() -> Option<(String, String)> {
    ASSIST.lock().ok().and_then(|guard| guard.clone())
}

/// Signaling relay used for assistance across the internet. The build or the
/// launcher may set `PD_RELAY`; the app can also push it through
/// `pd_set_relay`. Empty keeps internet assistance off, exactly like before.
static RELAY: Mutex<Option<String>> = Mutex::new(None);

pub fn set_relay(addr: &str) {
    if let Ok(mut guard) = RELAY.lock() {
        *guard = relay_input(addr);
    }
}

/// A URL would silently connect somewhere unexpected; the relay client also
/// rejects it, but fail closed here too.
fn relay_input(addr: &str) -> Option<String> {
    let addr = addr.trim();
    let valid = !addr.is_empty() && !addr.contains("://") && !addr.contains('/');
    valid.then(|| addr.to_string())
}

pub fn relay_address() -> Option<String> {
    // An explicit app setting wins over the launcher environment, so a build
    // configured for one relay is not silently redirected by a stray variable.
    if let Some(addr) = RELAY.lock().ok().and_then(|guard| guard.clone()) {
        return Some(addr);
    }
    if let Ok(addr) = std::env::var("PD_RELAY") {
        let addr = addr.trim();
        if !addr.is_empty() {
            return Some(addr.to_string());
        }
    }
    planetdesk_core::relay::configured_address()
}

/// Bumped when the system moves to another network (Wi-Fi to 5G and back).
static NETWORK_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The current network is mobile data, where the PC's LAN address is useless.
static ON_CELLULAR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn network_generation() -> u64 {
    NETWORK_GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn on_cellular() -> bool {
    ON_CELLULAR.load(std::sync::atomic::Ordering::Relaxed)
}

/// JNI entry point: `net.planetdesk.planetdesk.VideoBridge.nativeSetNetwork`.
/// `changed` is 0 for the first report, which only tells the network type.
#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_net_planetdesk_planetdesk_VideoBridge_nativeSetNetwork(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    cellular: u8,
    changed: u8,
) {
    use std::sync::atomic::Ordering;
    ON_CELLULAR.store(cellular != 0, Ordering::Relaxed);
    if changed != 0 {
        NETWORK_GENERATION.fetch_add(1, Ordering::Relaxed);
        android_log::note("network changed, checking the session link");
    }
}

/// Resolves once the network is no longer the one `generation` was read on.
async fn network_change(generation: u64) {
    while network_generation() == generation {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// How long a session that was streaming keeps retrying after the link drops.
const RECONNECT_WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

/// A single attempt may spend at most this long opening a transport. Without
/// it, one black-holed network (the old Wi-Fi route right after switching to
/// mobile data) can stall inside a WebRTC/relay wait long enough to consume the
/// whole reconnect window before the next attempt is even tried.
const ATTEMPT_OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// SHA-256 of the host's self-signed LAN certificate, taken from the device
/// record the account relay published. A direct dial is only attempted with a
/// pin: without one there is nothing to authenticate the peer against, so the
/// session goes through the relay instead of trusting any certificate.
static LAN_PIN: Mutex<Option<String>> = Mutex::new(None);

/// Sets the certificate pin for the next direct dial.
pub fn set_lan_pin(hash: &str) {
    let parsed = planetdesk_core::quic::parse_hash(hash)
        .map(|digest| planetdesk_core::quic::hash_hex(&digest));
    if let Ok(mut guard) = LAN_PIN.lock() {
        *guard = parsed;
    }
}

/// The pin to use for a direct dial, if the account learned one.
pub fn lan_pin() -> Option<String> {
    LAN_PIN.lock().ok().and_then(|guard| guard.clone())
}

/// Clamps a normalized screen coordinate to 0..1, or rejects it.
///
/// Coordinates arrive from a touchscreen, but a NaN or infinite value cannot be
/// mapped to a pixel at all: the host would move the cursor to an arbitrary
/// place. Dropping the event is better than sending nonsense.
fn normalized(value: f32) -> Option<f32> {
    value.is_finite().then(|| value.clamp(0.0, 1.0))
}

/// Errors a new attempt cannot fix: credentials, ownership, a newer session.
fn is_retryable(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    ![
        "password required",
        "account",
        "replaced",
        "unauthorized",
        "forbidden",
        "refused this",
        // A stale sign-in token cannot be fixed by retrying with the same
        // credentials: stop and let the app fetch a fresh one.
        "token rejected",
        "expired",
        "firebase rejected",
    ]
    .iter()
    .any(|k| t.contains(k))
}

/// Delay before the next reconnect attempt after `attempt` consecutive retries
/// since the link was last up: 0.5s, 1s, 2s, then 4s.
fn retry_delay(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_millis((500u64 << attempt.min(3)).min(4_000))
}

/// What the reconnect loop should do after one attempt ended.
struct RetryPlan {
    lost_since: Option<std::time::Instant>,
    attempt: u32,
    give_up: bool,
}

/// Decides whether to retry and how to update the outage window.
///
/// `streamed` means this attempt actually carried video. A recovered link
/// that drops again later starts a fresh window, otherwise the two minutes
/// were counted from the first drop and a later outage would give up early.
fn plan_retry(
    streamed: bool,
    lost_since: Option<std::time::Instant>,
    attempt: u32,
    now: std::time::Instant,
    error: &str,
    replaced: bool,
    updating: bool,
) -> RetryPlan {
    let (lost_since, attempt) = if streamed {
        (Some(now), 0)
    } else {
        (lost_since, attempt)
    };
    let window_done = match lost_since {
        // Never streamed: the first failure is real (wrong PC, offline,
        // refused), report it. The exception is a link that opened and then
        // went silent: the PC was reachable, so it gets one more attempt.
        None => attempt > 0 || error != "link lost",
        Some(since) => now.saturating_duration_since(since) > RECONNECT_WINDOW,
    };
    let give_up = window_done || !is_retryable(error) || replaced || updating;
    RetryPlan {
        lost_since,
        attempt,
        give_up,
    }
}

/// True when the loop gave up only because the outage outlasted
/// [`RECONNECT_WINDOW`]: another network may still bring the session back.
fn outlasted_window(
    lost_since: Option<std::time::Instant>,
    error: &str,
    replaced: bool,
    updating: bool,
) -> bool {
    lost_since.is_some() && is_retryable(error) && !replaced && !updating
}

/// Reconnect attempts reuse the credentials captured at session start, except
/// for the sign-in token: Dart pushes a refreshed one with
/// `pd_set_auth_token`, so read it again before every attempt.
fn with_fresh_token(remote: Option<remote::Credentials>) -> Option<remote::Credentials> {
    remote.map(|mut creds| {
        if let Some(token) = crate::auth_token() {
            let token = token.trim();
            if !token.is_empty() {
                creds.id_token = token.to_string();
            }
        }
        creds
    })
}

/// Turns an internal error into text safe to show to the user. Internal
/// details (relay host names, IPs, ports, library messages) never leave the
/// process: they only go to the local log. The few marker phrases the app
/// reacts to ("password required", "account", "replaced") are kept.
pub fn public_error(text: &str) -> String {
    let t = text.to_ascii_lowercase();
    let msg = if t.contains("password required") {
        "password required"
    } else if t.contains("replaced") {
        "Another device took over this session (replaced)."
    } else if t.contains("token rejected")
        || t.contains("expired")
        || t.contains("firebase rejected")
        || t.contains("invalid_id_token")
    {
        // The app fetches a fresh sign-in token and reconnects on this marker.
        "session expired"
    } else if t.contains("account") {
        "This PC is linked to another account. Sign in with the same account as the PC."
    } else if t.contains("capture failed") || t.contains("no frame arrived") {
        "The PC answered but could not share its screen. Unlock or sign in on the PC, then try again."
    } else if t.contains("decode") {
        "The video could not be decoded on this device."
    } else {
        "Could not reach the PC. Check that it is on and connected to the internet, then try again."
    };
    msg.to_string()
}

/// A decoded frame, downscaled for cheap transfer into the Flutter engine.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub seq: u64,
}

#[derive(Default)]
pub struct Shared {
    /// Newest picture, published as an `Arc` so `pd_poll_frame` can take a
    /// handle from the lock and copy the pixels after releasing it. The copy
    /// is a few megabytes; holding the shared lock for it stalled the decode
    /// thread on every poll.
    pub frame: Option<Arc<Frame>>,
    pub stats: SessionStats,
    pub error: Option<String>,
    pub connected: bool,
    /// The host closed this session because another controller took over.
    pub replaced: bool,
    /// The host is installing an update and will close this session.
    pub updating: bool,
    /// Version the host reported in its Capabilities. Empty for old hosts.
    pub host_version: String,
    /// The host install carries `{app}\setup\PlanetDesk-Setup.exe`.
    pub can_self_update: bool,
    /// Stable id for this client across reconnects, so a viewer promoted to
    /// controller keeps the same session identity.
    pub session_id: String,
    /// The host admitted this connection as an additional view-only viewer.
    pub view_only: bool,
    /// Control was granted; the loop is reconnecting as the controller.
    pub handed_over: bool,
    /// A control request is waiting for the controller's answer.
    pub control_pending: bool,
    /// Pending inbound handover prompt from a viewer (0 = none).
    pub control_request_id: u64,
    /// Name of the viewer asking for control (empty = none).
    pub control_request: String,
    /// Result of the viewer's control request, shown once by the UI.
    pub control_message: String,
    /// Newest update offer from the host, if any.
    pub update_offer: Option<UpdateOffer>,
    /// Problem from the upload/download side of an update, shown in the view.
    pub update_error: Option<String>,
    /// Active video decoder ("openh264" or the MediaCodec component name).
    pub decoder: String,
    /// True when frames render straight into the platform Surface.
    pub hw_decode: bool,
    /// Decoded picture size on the hardware path.
    pub video_w: u32,
    pub video_h: u32,
    /// Queued host system audio not yet read by the app, interleaved i16.
    pub audio: Option<Vec<i16>>,
    pub audio_rate: u32,
    pub audio_channels: u16,
    pub audio_chunks: u64,
    pub audio_rms: f32,
    /// Newest directory listing from the host.
    pub file_list: Option<FileListing>,
    /// Newest downloaded chunk, consumed by the caller.
    pub file_chunk: Option<FileChunk>,
    /// Result of the newest upload chunk.
    pub file_written: Option<FileWritten>,
    /// Bytes received/sent and chunk counters for the file browser.
    pub file_rx: u64,
    pub file_tx: u64,
    pub file_lists: u64,
    pub file_chunks: u64,
    pub file_writes: u64,
    /// Remote terminal tabs keyed by the id the controller chose.
    pub terminals: BTreeMap<u32, TerminalTab>,
    /// Newest gamepad states, drained by the session's pad sender.
    pub(crate) pads: pads::PadBook,
    pub(crate) pad_wake: Arc<tokio::sync::Notify>,
}

/// A directory listing returned by the host.
#[derive(Clone, Default)]
pub struct FileListing {
    pub path: String,
    pub entries: Vec<FileEntry>,
    pub error: String,
}

/// One entry of a host directory.
#[derive(Clone, Default, Debug)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: u64,
}

/// A slice of a host file.
#[derive(Clone, Default)]
pub struct FileChunk {
    pub path: String,
    pub offset: u64,
    pub total: u64,
    pub data: Vec<u8>,
    pub eof: bool,
    pub error: String,
}

/// Host confirmation of an uploaded slice.
#[derive(Clone, Default)]
pub struct FileWritten {
    pub path: String,
    pub offset: u64,
    pub written: u64,
    pub error: String,
}

/// One remote terminal as seen by the controller. Output is drained by
/// `pd_terminal_poll`, so it is kept per tab until the UI has read it.
#[derive(Clone, Default)]
pub struct TerminalTab {
    pub open: bool,
    pub closed: bool,
    pub exit_code: i32,
    pub error: String,
    pub output: Vec<u8>,
}

pub type SharedHandle = Arc<Mutex<Shared>>;

fn new_session_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{:x}-{:x}-{:x}",
        nanos,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Locks the client's shared state, recovering from a poisoned mutex.
///
/// Every FFI entry point uses this. A panic on another thread that happened to
/// hold this lock must not turn the next `pd_poll_frame` or `pd_status` call
/// into a panic that unwinds out of an `extern "C"` function (which aborts the
/// whole app). The state is plain data, so a recovered guard is far better than
/// taking the process down.
pub(crate) fn lock_shared(shared: &SharedHandle) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("client state mutex was poisoned; recovering");
        poisoned.into_inner()
    })
}

/// What the host offers for updating this PC.
#[derive(Clone, Default, Debug)]
pub struct UpdateOffer {
    pub version: String,
    pub path: String,
    pub sha256: Vec<u8>,
    pub size: u64,
}

pub struct Client {
    pub shared: SharedHandle,
    stop: Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
    /// Outbound control/input frames, drained by the session writer task.
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    /// Opus encoder for the phone microphone, alive while it streams.
    mic: Mutex<Option<mic::MicEncoder>>,
    /// Client-side MP4 recording of the session's video and audio.
    recording: recording::RecorderHandle,
}

impl Client {
    pub fn start(addr: String) -> Self {
        Self::start_with_remote(addr, None)
    }

    /// Connects directly when the LAN address answers, otherwise through the
    /// relay-signaled WebRTC session described by `remote`.
    pub fn start_with_remote(addr: String, remote: Option<remote::Credentials>) -> Self {
        let shared: SharedHandle = Arc::new(Mutex::new(Shared::default()));
        {
            let mut s = crate::lock_shared(&shared);
            s.stats.req_fps = 60;
            s.stats.req_kbps = 8_100;
            s.stats.req_codec = "h264".into();
            s.session_id = new_session_id();
        }
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (out, out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let out_for_run = out.clone();
        let recording = Arc::new(recording::Recording::new());
        let join = {
            let shared = shared.clone();
            let stop = stop.clone();
            let recording = recording.clone();
            std::thread::Builder::new()
                .name("pd-client".into())
                .spawn(move || {
                    let rt = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(rt) => rt,
                        Err(e) => {
                            crate::lock_shared(&shared).error = Some(e.to_string());
                            return;
                        }
                    };
                    // Keep the session alive across network changes (Wi-Fi to
                    // mobile data, router swap...): a dropped link is retried
                    // with backoff instead of ending the session for good.
                    // Only errors a retry cannot fix stop the loop.
                    let out_rx: connect::SharedOutbox =
                        Arc::new(tokio::sync::Mutex::new(out_rx));
                    let mut lost_since: Option<std::time::Instant> = None;
                    let mut attempt = 0u32;
                    loop {
                        // stats.frames is reset per attempt so the loop can
                        // tell whether this attempt actually streamed video.
                        {
                            let mut s = crate::lock_shared(&shared);
                            s.stats.transport.clear();
                            s.stats.frames = 0;
                            s.stats.rtt_us = 0;
                            s.stats.last_pong = None;
                        }
                        let creds = with_fresh_token(remote.clone());
                        let network = network_generation();
                        let mut network_moved = false;
                        let result = rt.block_on(async {
                            let attempt = connect::run(
                                addr.clone(),
                                creds,
                                shared.clone(),
                                stop.clone(),
                                out_for_run.clone(),
                                out_rx.clone(),
                                recording.clone(),
                            );
                            tokio::pin!(attempt);
                            let deadline = tokio::time::Instant::now() + ATTEMPT_OPEN_TIMEOUT;
                            loop {
                                tokio::select! {
                                    result = &mut attempt => break result,
                                    // Sockets opened on the old network are
                                    // dead ends: dial again on the new one. An
                                    // open session checks its link by itself.
                                    _ = network_change(network), if !network_moved => {
                                        network_moved = true;
                                        if crate::lock_shared(&shared).stats.transport.is_empty() {
                                            break Err(anyhow::anyhow!("network changed"));
                                        }
                                    }
                                    _ = tokio::time::sleep_until(deadline) => {
                                        let opened = {
                                            let s = crate::lock_shared(&shared);
                                            !s.stats.transport.is_empty()
                                        };
                                        if opened {
                                            // The transport is up: the stream
                                            // itself may last hours, so it is
                                            // no longer under the open timeout.
                                            break attempt.await;
                                        }
                                        break Err(anyhow::anyhow!(
                                            "connection attempt timed out"
                                        ));
                                    }
                                }
                            }
                        });
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        let was_up = crate::lock_shared(&shared).stats.frames > 0;
                        let text = match result {
                            Ok(()) => break,
                            Err(e) => format!("{e:#}"),
                        };
                        // Full detail stays in the local log only.
                        tracing::warn!(error = %text, "session link ended");
                        let mut s = crate::lock_shared(&shared);
                        s.connected = false;
                        // QUIC carries the host's close reason (409 "replaced").
                        if text.contains("replaced") {
                            s.replaced = true;
                        }
                        if was_up {
                            lost_since.get_or_insert_with(std::time::Instant::now);
                        }
                        let now = std::time::Instant::now();
                        let handed_over = s.handed_over && !s.replaced && !s.updating;
                        let mut plan = plan_retry(
                            was_up, lost_since, attempt, now, &text, s.replaced, s.updating,
                        );
                        if handed_over {
                            // The link closes on purpose after control is
                            // granted; reconnect at once as the controller even
                            // when this viewer never decoded a frame yet.
                            plan.give_up = false;
                            plan.lost_since = Some(now);
                            plan.attempt = 0;
                        }
                        if text == "network changed" && !s.replaced && !s.updating {
                            // Says nothing about the PC, even on a first dial.
                            plan.give_up = false;
                            plan.attempt = 0;
                        }
                        lost_since = plan.lost_since;
                        attempt = plan.attempt;
                        if plan.give_up {
                            let wait_for_network =
                                outlasted_window(lost_since, &text, s.replaced, s.updating);
                            s.error = Some(text);
                            if !wait_for_network {
                                break;
                            }
                            drop(s);
                            // The PC was fine before the outage: show the
                            // failure, and dial again once the device moves to
                            // another network. `network` was read before the
                            // failed attempt, so a change during it counts.
                            while network_generation() == network
                                && !stop.load(std::sync::atomic::Ordering::Relaxed)
                            {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                                break;
                            }
                            crate::lock_shared(&shared).error = None;
                            lost_since = Some(std::time::Instant::now());
                            attempt = 0;
                            continue;
                        }
                        // Not an error yet: the UI keeps showing "connecting".
                        s.error = None;
                        drop(s);
                        let wait = if handed_over || was_up || text == "network changed" {
                            std::time::Duration::from_millis(150)
                        } else {
                            retry_delay(attempt)
                        };
                        attempt += 1;
                        // A new network ends the pause: that is what the retry
                        // was waiting for.
                        let network = network_generation();
                        let until = std::time::Instant::now() + wait;
                        while std::time::Instant::now() < until
                            && network_generation() == network
                            && !stop.load(std::sync::atomic::Ordering::Relaxed)
                        {
                            std::thread::sleep(std::time::Duration::from_millis(25));
                        }
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                    }
                })
                .ok()
        };
        Self {
            shared,
            stop,
            join,
            out,
            seq: Arc::new(std::sync::atomic::AtomicU64::new(1000)),
            mic: Mutex::new(None),
            recording,
        }
    }

    /// Switches the streamed monitor, keeping fps/bitrate.
    pub fn select_display(&self, index: u32) -> bool {
        let request = {
            let mut s = crate::lock_shared(&self.shared);
            s.stats.display_index = index;
            // Choosing a display leaves any window.
            s.stats.choose_window(0);
            Self::capture_request(&mut s.stats, index)
        };
        self.send(request)
    }

    /// Streams one host window, or with 0 the current display again.
    pub fn select_window(&self, id: u32) -> bool {
        let request = {
            let mut s = crate::lock_shared(&self.shared);
            if s.view_only || s.handed_over || !s.stats.choose_window(id) {
                return false;
            }
            let index = s.stats.display_index;
            Self::capture_request(&mut s.stats, index)
        };
        self.send(request)
    }

    /// Asks for the host's windows; the reply lands in `stats.windows`.
    pub fn list_windows(&self) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        // Older hosts do not know the message.
        if !crate::lock_shared(&self.shared).stats.window_supported {
            return false;
        }
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::WindowListRequest(
                v1::WindowListRequest {},
            )),
        })
    }

    fn capture_request(stats: &mut SessionStats, index: u32) -> planetdesk_protocol::Envelope {
        use planetdesk_protocol::{v1, Envelope};
        if stats.req_fps == 0 {
            stats.req_fps = 60;
        }
        if stats.req_kbps == 0 {
            stats.req_kbps = 8_100;
        }
        if stats.req_codec.is_empty() {
            stats.req_codec = "h264".into();
        }
        Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::CaptureSelect(
                stats.capture_select(index),
            )),
        }
    }

    /// Asks the host to create (or remove) a virtual monitor at the given mode.
    ///
    /// The host streams that monitor and removes it when the session ends, so
    /// the controller can match its own screen even when the host is headless.
    pub fn set_virtual_display(
        &self,
        enabled: bool,
        width: u32,
        height: u32,
        refresh_hz: u32,
    ) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        if enabled {
            // The virtual monitor is a display choice, so the window goes.
            crate::lock_shared(&self.shared).stats.choose_window(0);
        }
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::VirtualDisplay(
                v1::VirtualDisplay {
                    enabled,
                    width,
                    height,
                    refresh_hz,
                },
            )),
        })
    }

    /// Pushes local clipboard text to the host.
    pub fn set_clipboard(&self, text: String) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        {
            let mut s = crate::lock_shared(&self.shared);
            s.stats.clipboard = Some(text.clone());
            s.stats.clipboard_image = None;
            s.stats.clipboard_files.clear();
        }
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::ClipboardSet(
                v1::ClipboardSet { text, paste: false },
            )),
        })
    }

    /// Pushes a PNG image to the host clipboard.
    pub fn set_clipboard_image(&self, png: Vec<u8>) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        {
            let mut s = crate::lock_shared(&self.shared);
            s.stats.clipboard_image = Some(png.clone());
            s.stats.clipboard = None;
            s.stats.clipboard_files.clear();
        }
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::ClipboardImage(
                v1::ClipboardImage { png, revision: 0 },
            )),
        })
    }

    /// Puts already-uploaded host paths on the host clipboard as a file list.
    pub fn set_clipboard_files(&self, paths: Vec<String>) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        let files: Vec<v1::FileEntry> = paths
            .into_iter()
            .map(|path| {
                let name = path
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(path.as_str())
                    .to_string();
                v1::FileEntry {
                    name,
                    path,
                    is_dir: false,
                    size: 0,
                    mtime: 0,
                }
            })
            .collect();
        {
            let mut s = crate::lock_shared(&self.shared);
            s.stats.clipboard_files = files
                .iter()
                .map(|f| crate::FileEntry {
                    name: f.name.clone(),
                    path: f.path.clone(),
                    is_dir: f.is_dir,
                    size: f.size,
                    mtime: f.mtime,
                })
                .collect();
            s.stats.clipboard = None;
            s.stats.clipboard_image = None;
        }
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::ClipboardFiles(
                v1::ClipboardFiles { files, revision: 0 },
            )),
        })
    }

    /// Lists a host directory (empty path lists the drives).
    pub fn list_files(&self, path: String) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::FileList(
                v1::FileList {
                    path,
                    entries: Vec::new(),
                    error: String::new(),
                },
            )),
        })
    }

    /// Pulls one chunk of a host file; the reply lands in `Shared::file_chunk`.
    pub fn read_file(&self, path: String, offset: u64, length: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::FileRequest(
                v1::FileRequest {
                    path,
                    offset,
                    length,
                },
            )),
        })
    }

    /// Pushes one chunk of a local file to the host.
    pub fn write_file(&self, path: String, offset: u64, data: Vec<u8>, truncate: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        let sent = data.len() as u64;
        if !self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::FileUpload(
                v1::FileUpload {
                    path,
                    offset,
                    data,
                    truncate,
                    written: 0,
                    error: String::new(),
                },
            )),
        }) {
            return false;
        }
        crate::lock_shared(&self.shared).file_tx += sent;
        true
    }

    /// Blanks (or restores) the physical screen on the host.
    pub fn set_privacy_screen(&self, enabled: bool) -> bool {
        self.set_privacy_screen_with_input(enabled, false)
    }

    /// Blanks (or restores) the physical screen on the host, optionally
    /// blocking keyboard and mouse input at the PC while it is up. Remote
    /// input keeps working because the host injects it from the same thread
    /// that called `BlockInput`.
    pub fn set_privacy_screen_with_input(&self, enabled: bool, block_input: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::PrivacyScreenSet(
                v1::PrivacyScreenSet {
                    enabled,
                    message: String::new(),
                    block_input: enabled && block_input,
                },
            )),
        })
    }

    /// Stops (or resumes) drawing the PC pointer into the video. The phone's
    /// on-screen mouse draws its own arrow with no latency, so a second,
    /// lagging pointer in the picture only gets in the way.
    pub fn set_cursor_hidden(&self, hidden: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::CursorOverlay(v1::CursorOverlay { hidden })),
        })
    }

    /// Arms, changes or cancels the host's power timer. `minutes == 0` cancels;
    /// `action` is 0 shutdown, 1 restart, 2 sleep. The timer runs on the host,
    /// so it survives this controller disconnecting.
    pub fn set_shutdown_schedule(&self, minutes: u32, action: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::ShutdownSchedule(v1::ShutdownSchedule {
                minutes,
                action,
            })),
        })
    }

    /// Turns the host annotation overlay on or off.
    pub fn set_draw_enabled(&self, enabled: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::DrawToggle(
                planetdesk_protocol::draw::toggle(enabled),
            )),
        })
    }

    /// Sends one point of an annotation stroke. `phase` is 1 start, 2 move,
    /// 3 end; `x`/`y` are normalized 0..1 of the host monitor.
    pub fn draw_stroke(&self, id: u32, phase: u32, x: f32, y: f32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        let (Some(x), Some(y)) = (normalized(x), normalized(y)) else {
            return false;
        };
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::DrawStroke(
                planetdesk_protocol::draw::stroke(id, phase, x, y),
            )),
        })
    }

    /// Clears every annotation on the host.
    pub fn clear_draw(&self) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::DrawClear(
                planetdesk_protocol::draw::clear(),
            )),
        })
    }

    /// Sends one physical gamepad snapshot. `buttons` uses the XInput bitmask
    /// defined by the protocol; triggers are 0..255 and sticks -32768..32767.
    #[allow(clippy::too_many_arguments)]
    pub fn gamepad(
        &self,
        index: u32,
        buttons: u32,
        left_trigger: u32,
        right_trigger: u32,
        thumb_lx: i32,
        thumb_ly: i32,
        thumb_rx: i32,
        thumb_ry: i32,
    ) -> bool {
        use planetdesk_protocol::v1;
        // Not queued on the reliable stream: the session's pad sender picks
        // the newest state up and, over the internet, sends it on the
        // unordered input channel with repeats.
        let wake = {
            let mut s = crate::lock_shared(&self.shared);
            if s.view_only || s.handed_over {
                return false;
            }
            s.pads.set(
                v1::InputGamepad {
                    index,
                    buttons,
                    thumb_lx,
                    thumb_ly,
                    thumb_rx,
                    thumb_ry,
                    left_trigger,
                    right_trigger,
                    ..Default::default()
                },
                std::time::Instant::now(),
            );
            s.pad_wake.clone()
        };
        wake.notify_one();
        true
    }

    /// Moves the remote pointer. `x` and `y` are normalized to the streamed
    /// surface, and `buttons` uses the protocol bitmask: 1 left, 2 right, 4 middle.
    pub fn pointer(&self, x: f32, y: f32, buttons: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        let (Some(x), Some(y)) = (normalized(x), normalized(y)) else {
            return false;
        };
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::InputPointer(v1::InputPointer {
                x,
                y,
                buttons,
                absolute: true,
                modifiers: 0,
                relative: false,
                move_dx: 0,
                move_dy: 0,
            })),
        })
    }

    /// Moves the remote pointer by a raw mouse delta, for games that read
    /// relative motion (mouse look). Buttons use the same bitmask as `pointer`.
    pub fn pointer_relative(&self, dx: i32, dy: i32, buttons: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::InputPointer(v1::InputPointer {
                x: 0.0,
                y: 0.0,
                buttons,
                absolute: false,
                modifiers: 0,
                relative: true,
                move_dx: dx,
                move_dy: dy,
            })),
        })
    }

    /// Sends one keyboard transition by PC set-1 scancode.
    pub fn key(&self, scancode: u32, down: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::InputKey(v1::InputKey {
                scancode,
                down,
                modifiers: 0,
                text: String::new(),
            })),
        })
    }

    /// Sends a wheel delta. One notch is 120 units, positive scrolling up.
    pub fn scroll(&self, dx: i32, dy: i32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::InputScroll(v1::InputScroll { dx, dy })),
        })
    }

    /// Turns host system-audio streaming on or off.
    pub fn set_audio(&self, enabled: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::AudioControl(
                v1::AudioControl { enabled },
            )),
        })
    }

    /// Changes the host encoder's frame rate and bitrate without restarting
    /// the stream. The next `CaptureState` reports what the host accepted.
    pub fn set_quality(&self, fps: u32, bitrate_kbps: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        {
            let mut s = crate::lock_shared(&self.shared);
            s.stats.req_fps = fps;
            s.stats.req_kbps = bitrate_kbps;
        }
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::CaptureUpdate(
                v1::CaptureUpdate {
                    fps,
                    bitrate_kbps,
                    codec: String::new(),
                    request_keyframe: false,
                },
            )),
        })
    }

    /// Switches the host video codec and forces a fresh keyframe.
    pub fn set_codec(&self, codec: &str) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        let codec = codec.trim().to_ascii_lowercase();
        if codec != "h264" && codec != "hevc" {
            return false;
        }
        crate::lock_shared(&self.shared).stats.req_codec = codec.clone();
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::CaptureUpdate(
                v1::CaptureUpdate {
                    fps: 0,
                    bitrate_kbps: 0,
                    codec,
                    request_keyframe: true,
                },
            )),
        })
    }

    /// Asks the host to perform a system action such as lock, sleep or
    /// show-desktop. `kind` mirrors `planetdesk.v1.SystemAction.Kind`.
    pub fn system(&self, kind: i32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(planetdesk_protocol::v1::envelope::Body::SystemAction(
                v1::SystemAction { kind },
            )),
        })
    }

    /// Opens a remote shell on the host. `shell` is `cmd` or `powershell`.
    pub fn terminal_open(&self, id: u32, cols: u32, rows: u32, shell: String) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        crate::lock_shared(&self.shared).terminals.insert(
            id,
            TerminalTab {
                open: true,
                ..Default::default()
            },
        );
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::TerminalOpen(v1::TerminalOpen {
                id,
                cols,
                rows,
                shell,
            })),
        })
    }

    /// Types bytes into a remote shell. Newlines are ordinary input.
    pub fn terminal_input(&self, id: u32, data: Vec<u8>) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::TerminalInput(v1::TerminalInput {
                id,
                data,
            })),
        })
    }

    /// Resizes the pseudoconsole for one tab.
    pub fn terminal_resize(&self, id: u32, cols: u32, rows: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::TerminalResize(v1::TerminalResize {
                id,
                cols,
                rows,
            })),
        })
    }

    /// Closes one remote shell. The host reports the exit in `TerminalClose`.
    pub fn terminal_close(&self, id: u32) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::TerminalClose(v1::TerminalClose {
                id,
                exit_code: 0,
                error: String::new(),
            })),
        })
    }

    /// Sends 48 kHz mono microphone PCM. It is cut into 20 ms Opus packets;
    /// the host plays them into VB-CABLE so PC apps hear the phone.
    pub fn mic_pcm(&self, pcm: &[i16]) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        {
            let s = crate::lock_shared(&self.shared);
            if s.view_only || s.handed_over {
                return false;
            }
        }
        let packets = {
            let mut guard = self.mic.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = mic::MicEncoder::new();
            }
            match guard.as_mut() {
                Some(enc) => enc.push(pcm),
                None => return false,
            }
        };
        packets.into_iter().all(|opus| {
            self.send(Envelope {
                seq: 0,
                body: Some(v1::envelope::Body::MicAudio(v1::MicAudio { opus })),
            })
        })
    }

    /// Stops the microphone: the host closes VB-CABLE playback.
    pub fn mic_stop(&self) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        *self.mic.lock().unwrap_or_else(|e| e.into_inner()) = None;
        {
            let mut s = crate::lock_shared(&self.shared);
            s.stats.mic_ready = false;
            s.stats.mic_error.clear();
        }
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::MicAudio(v1::MicAudio::default())),
        })
    }

    /// Queues a control message. Returns false once the session is gone.
    pub fn send(&self, mut env: planetdesk_protocol::Envelope) -> bool {
        use std::sync::atomic::Ordering;
        if matches!(
            env.body,
            Some(
                planetdesk_protocol::v1::envelope::Body::InputPointer(_)
                    | planetdesk_protocol::v1::envelope::Body::InputTouch(_)
                    | planetdesk_protocol::v1::envelope::Body::InputKey(_)
                    | planetdesk_protocol::v1::envelope::Body::InputGamepad(_)
                    | planetdesk_protocol::v1::envelope::Body::InputScroll(_)
                    | planetdesk_protocol::v1::envelope::Body::MicAudio(_)
            )
        ) {
            let s = crate::lock_shared(&self.shared);
            if s.view_only || s.handed_over {
                return false;
            }
        }
        if env.seq == 0 {
            env.seq = self.seq.fetch_add(1, Ordering::Relaxed);
        }
        match planetdesk_core::encode_envelope(&env) {
            Ok(bytes) => self.out.send(bytes.to_vec()).is_ok(),
            Err(_) => false,
        }
    }

    pub fn shared(&self) -> SharedHandle {
        self.shared.clone()
    }

    /// Asks the host to pass control from the current controller to us.
    pub fn request_control(&self) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        {
            let mut s = crate::lock_shared(&self.shared);
            if !s.view_only || s.control_pending {
                return false;
            }
            s.control_pending = true;
            s.control_message.clear();
        }
        let ok = self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::ControlRequest(v1::ControlRequest {})),
        });
        if !ok {
            let mut s = crate::lock_shared(&self.shared);
            s.control_pending = false;
        }
        ok
    }

    /// Answers a viewer's handover prompt. `request_id` 0 uses the current one.
    pub fn respond_control(&self, request_id: u64, accepted: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        let id = {
            let mut s = crate::lock_shared(&self.shared);
            let id = if request_id == 0 {
                s.control_request_id
            } else {
                request_id
            };
            if s.control_request_id == id {
                s.control_request_id = 0;
                s.control_request.clear();
            }
            id
        };
        if id == 0 {
            return false;
        }
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::ControlResponse(v1::ControlResponse {
                request_id: id,
                accepted,
            })),
        })
    }

    pub fn clear_control_message(&self) {
        crate::lock_shared(&self.shared).control_message.clear();
    }

    pub fn recording(&self) -> recording::RecorderHandle {
        self.recording.clone()
    }

    /// A cloneable sender for the session thread: used by background update
    /// work that must not borrow the view.
    pub fn control(&self) -> ControlHandle {
        ControlHandle {
            shared: self.shared.clone(),
            out: self.out.clone(),
            seq: self.seq.clone(),
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = self.recording.stop();
    }
}

/// A cloneable handle onto an open session. Sending never blocks; the
/// session's writer task drains the queue.
#[derive(Clone)]
pub struct ControlHandle {
    shared: SharedHandle,
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
}

impl ControlHandle {
    pub fn shared(&self) -> SharedHandle {
        self.shared.clone()
    }

    /// Queues a control message. Returns false once the session is gone.
    pub fn send(&self, mut env: planetdesk_protocol::Envelope) -> bool {
        use std::sync::atomic::Ordering;
        if env.seq == 0 {
            env.seq = self.seq.fetch_add(1, Ordering::Relaxed);
        }
        match planetdesk_core::encode_envelope(&env) {
            Ok(bytes) => self.out.send(bytes.to_vec()).is_ok(),
            Err(_) => false,
        }
    }

    /// Pushes one chunk of a local file to the host.
    pub fn write_file(&self, path: String, offset: u64, data: Vec<u8>, truncate: bool) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::FileUpload(v1::FileUpload {
                path,
                offset,
                data,
                truncate,
                written: 0,
                error: String::new(),
            })),
        })
    }

    /// Asks the host to install the uploaded setup.
    pub fn apply_update(&self, path: String, version: String, sha256: Vec<u8>) -> bool {
        use planetdesk_protocol::{v1, Envelope};
        self.send(Envelope {
            seq: 0,
            body: Some(v1::envelope::Body::UpdateApply(v1::UpdateApply {
                path,
                version,
                sha256,
            })),
        })
    }

    pub fn downloader(&self) -> Downloader {
        Downloader {
            shared: self.shared.clone(),
            out: self.out.clone(),
            seq: self.seq.clone(),
        }
    }
}

/// Pulls a host file chunk by chunk through the existing FileRequest path.
///
/// It watches `Shared::file_chunk`, so the file browser must not run a second
/// download at the same time; the update flow is the only user of this.
#[derive(Clone)]
pub struct Downloader {
    shared: SharedHandle,
    out: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    seq: Arc<std::sync::atomic::AtomicU64>,
}

impl Downloader {
    /// Downloads `path` into `sink`, returning the number of bytes received.
    /// Chunks are requested one at a time, like the file browser does.
    pub fn fetch(
        &self,
        path: &str,
        max_bytes: u64,
        mut sink: impl FnMut(&[u8]) -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        use anyhow::{bail, Context};
        use std::sync::atomic::Ordering;
        let mut offset = 0u64;
        loop {
            {
                let s = crate::lock_shared(&self.shared);
                if s.updating || s.replaced || !s.connected {
                    bail!("session closed before the download finished");
                }
            }
            self.send(planetdesk_protocol::Envelope {
                seq: self.seq.fetch_add(1, Ordering::Relaxed),
                body: Some(planetdesk_protocol::v1::envelope::Body::FileRequest(
                    planetdesk_protocol::v1::FileRequest {
                        path: path.to_string(),
                        offset,
                        length: 256 * 1024,
                    },
                )),
            });
            let chunk = self.wait_chunk(path, offset)?;
            if !chunk.error.is_empty() {
                bail!("host refused the download: {}", chunk.error);
            }
            if chunk.data.is_empty() {
                bail!("host sent an empty chunk at offset {offset}");
            }
            sink(&chunk.data).context("cannot write the downloaded file")?;
            offset += chunk.data.len() as u64;
            if offset > max_bytes && max_bytes != 0 {
                bail!("download exceeded the size the host advertised");
            }
            if chunk.eof {
                return Ok(offset);
            }
        }
    }

    fn wait_chunk(
        &self,
        path: &str,
        offset: u64,
    ) -> anyhow::Result<crate::FileChunk> {
        let started = std::time::Instant::now();
        loop {
            {
                let mut s = crate::lock_shared(&self.shared);
                if let Some(chunk) = s.file_chunk.take() {
                    if chunk.path == path && chunk.offset == offset {
                        return Ok(chunk);
                    }
                    // A chunk for another request (file browser) is not ours;
                    // put it back so the UI still sees it.
                    s.file_chunk = Some(chunk);
                }
            }
            if started.elapsed() > std::time::Duration::from_secs(30) {
                anyhow::bail!("the host did not answer the download request");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn send(&self, mut env: planetdesk_protocol::Envelope) -> bool {
        use std::sync::atomic::Ordering;
        if env.seq == 0 {
            env.seq = self.seq.fetch_add(1, Ordering::Relaxed);
        }
        match planetdesk_core::encode_envelope(&env) {
            Ok(bytes) => self.out.send(bytes.to_vec()).is_ok(),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_input_rejects_urls_and_blank_values() {
        assert_eq!(
            relay_input(" relay.example.com:47821 "),
            Some("relay.example.com:47821".into())
        );
        assert_eq!(relay_input(""), None);
        assert_eq!(relay_input("https://relay.example.com"), None);
        assert_eq!(relay_input("relay.example.com/path"), None);
    }

    #[test]
    fn coordinates_must_be_finite_and_are_clamped() {
        assert_eq!(normalized(0.25), Some(0.25));
        assert_eq!(normalized(-3.0), Some(0.0));
        assert_eq!(normalized(4.0), Some(1.0));
        assert_eq!(normalized(f32::NAN), None);
        assert_eq!(normalized(f32::INFINITY), None);
        assert_eq!(normalized(f32::NEG_INFINITY), None);
    }

    #[test]
    fn a_poisoned_shared_mutex_is_recovered_instead_of_aborting() {
        let shared: SharedHandle = Arc::new(Mutex::new(Shared::default()));
        let on_thread = shared.clone();
        let _ = std::thread::spawn(move || {
            let _guard = on_thread.lock().unwrap();
            panic!("a decode worker panicked while holding the lock");
        })
        .join();
        // The mutex is now poisoned, which used to turn every FFI call into a
        // panic that unwinds out of `extern "C"` and aborts the app.
        assert!(shared.lock().is_err());
        let guard = lock_shared(&shared);
        assert!(!guard.connected);
    }
}

#[cfg(test)]
mod error_text_tests {
    use super::*;
    #[test]
    fn public_error_never_leaks_internals() {
        let raw = "relay error: connect ns3131722.ip-51-75-128.eu:47821 timed out";
        let shown = public_error(raw);
        assert!(!shown.contains("47821") && !shown.contains("ns3131722"));
        assert!(public_error("host: password required").contains("password required"));
        assert!(public_error("PC owned by another account").contains("account"));
        let expired = public_error(
            "the relay refused this account token: authentication failed: token rejected: ExpiredSignature",
        );
        assert_eq!(expired, "session expired");
        assert_eq!(
            public_error("Firebase rejected the controller token: HTTP 400 INVALID_ID_TOKEN"),
            "session expired"
        );
    }
    #[test]
    fn network_drops_are_retried_but_refusals_are_not() {
        assert!(is_retryable("link lost"));
        assert!(is_retryable("timed out"));
        assert!(is_retryable("connection attempt timed out"));
        assert!(!is_retryable("password required"));
        assert!(!is_retryable("closed: replaced"));
        assert!(!is_retryable(
            "the relay refused this account token: token rejected: ExpiredSignature"
        ));
        assert!(!is_retryable(
            "Firebase rejected the controller token: INVALID_ID_TOKEN"
        ));
    }

    #[test]
    fn a_recovered_link_starts_a_fresh_reconnect_window() {
        let first_drop = std::time::Instant::now();
        let later = first_drop + std::time::Duration::from_secs(1_000);
        // This attempt streamed video and then dropped: the outage begins now,
        // not at the old drop, so the previous window cannot end it early.
        let plan = plan_retry(true, Some(first_drop), 7, later, "link lost", false, false);
        assert!(!plan.give_up);
        assert_eq!(plan.lost_since, Some(later));
        assert_eq!(plan.attempt, 0);
    }

    #[test]
    fn the_window_expires_from_the_first_drop_and_resets_backoff() {
        let lost = std::time::Instant::now();
        let soon = lost + std::time::Duration::from_secs(10);
        // A failed attempt keeps the original outage start and retry count.
        let retry = plan_retry(false, Some(lost), 3, soon, "timed out", false, false);
        assert!(!retry.give_up);
        assert_eq!(retry.lost_since, Some(lost));
        assert_eq!(retry.attempt, 3);

        let late = lost + RECONNECT_WINDOW + std::time::Duration::from_secs(1);
        let done = plan_retry(false, Some(lost), 9, late, "timed out", false, false);
        assert!(done.give_up);
    }

    #[test]
    fn only_a_long_outage_waits_for_another_network() {
        let lost = Some(std::time::Instant::now());
        assert!(outlasted_window(lost, "timed out", false, false));
        // Never streamed, refused, taken over or updating: stop for good.
        assert!(!outlasted_window(None, "timed out", false, false));
        assert!(!outlasted_window(lost, "password required", false, false));
        assert!(!outlasted_window(lost, "timed out", true, false));
        assert!(!outlasted_window(lost, "timed out", false, true));
    }

    #[test]
    fn a_session_that_never_streamed_stops_on_the_first_error() {
        let now = std::time::Instant::now();
        let plan = plan_retry(false, None, 0, now, "timed out", false, false);
        assert!(plan.give_up);
        assert_eq!(plan.lost_since, None);
        // An opened link that went silent is retried once, then reported.
        assert!(!plan_retry(false, None, 0, now, "link lost", false, false).give_up);
        assert!(plan_retry(false, None, 1, now, "link lost", false, false).give_up);
        assert_eq!(retry_delay(0), std::time::Duration::from_millis(500));
        assert_eq!(retry_delay(1), std::time::Duration::from_millis(1_000));
        assert_eq!(retry_delay(2), std::time::Duration::from_millis(2_000));
        assert_eq!(retry_delay(9), std::time::Duration::from_millis(4_000));
    }

    #[test]
    fn reconnects_prefer_the_latest_pushed_token() {
        set_auth_token("refreshed-token");
        let creds = with_fresh_token(Some(remote::Credentials {
            uid: "uid".into(),
            device_id: "123456789".into(),
            id_token: "stale-token".into(),
        }))
        .expect("credentials");
        assert_eq!(creds.id_token, "refreshed-token");
        assert_eq!(creds.uid, "uid");
        assert!(with_fresh_token(None).is_none());
        set_auth_token("");
    }

    #[test]
    fn only_a_complete_fingerprint_becomes_a_lan_pin() {
        let digest = planetdesk_core::quic::hash_hex(&[0xab; 32]);
        set_lan_pin(&digest);
        assert_eq!(lan_pin().as_deref(), Some(digest.as_str()));
        // Loose punctuation is accepted, but a partial or bogus value clears
        // the pin instead of downgrading the direct path.
        let spaced = digest
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        set_lan_pin(&spaced);
        assert_eq!(lan_pin().as_deref(), Some(digest.as_str()));
        set_lan_pin(&digest[..digest.len() - 2]);
        assert!(lan_pin().is_none());
        set_lan_pin("not-a-hash");
        assert!(lan_pin().is_none());
        set_lan_pin("");
        assert!(lan_pin().is_none());
    }
}
