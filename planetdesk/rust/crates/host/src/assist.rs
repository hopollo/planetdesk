//! Attended remote assistance: a stable device ID plus a one-time code.
//!
//! The account path stays exactly as strict as before: a controller without an
//! armed assistance session must still prove it is signed into this PC's
//! account. Assistance is a *separate* door that only exists while the person
//! in front of the PC explicitly opens it. It expires, works once, and every
//! wrong code costs the caller an attempt.
//!
//! The ID is not a secret: it is advertised on the LAN so a helper can find
//! this machine without typing an IP. The code is the secret. Six digits are
//! enough because the host, not a cloud service, enforces a strict attempt
//! budget for the whole ten-minute window.
//!
//! Discovery is LAN-only, matching the transport: there is no NAT traversal in
//! this build, so a helper on another network still uses the account path.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};

/// How long a freshly generated code stays valid.
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// Wrong codes allowed per helper address before that address waits.
const PEER_ATTEMPTS: u32 = 5;
/// First wait after a parked address has spent its budget. Every further round
/// of wrong codes doubles it, so a persistent guesser is pushed out of the
/// ten-minute window while a helper who fat-fingered the code waits seconds.
const BACKOFF_BASE: Duration = Duration::from_secs(15);
const BACKOFF_MAX: Duration = Duration::from_secs(10 * 60);
/// Machine-wide ceiling on wrong codes. Reaching it never parks a caller who
/// has no failures of their own: it only makes addresses that already failed
/// wait, so one hostile source cannot lock out the person who was invited.
const GLOBAL_ATTEMPTS: u32 = 200;
const GLOBAL_COOLDOWN: Duration = Duration::from_secs(30);
/// How long a peer with no lock and no failures is remembered. Only needed so
/// a slow guesser cannot reset its own budget by staying quiet.
const PEER_MEMORY: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Default)]
struct Attempts {
    failures: u32,
    /// How many times this address has spent its budget and waited.
    rounds: u32,
    locked_until: Option<Instant>,
    last: Option<Instant>,
}

#[derive(Debug)]
struct Armed {
    code: String,
    expires: Instant,
}

#[derive(Debug)]
struct Assist {
    /// Nine decimal digits, no separators.
    id: String,
    armed: Option<Armed>,
    peers: HashMap<String, Attempts>,
    global_failures: u32,
    global_locked_until: Option<Instant>,
}

impl Assist {
    fn load() -> Self {
        Self {
            id: load_or_create_id(),
            armed: None,
            peers: HashMap::new(),
            global_failures: 0,
            global_locked_until: None,
        }
    }

    /// Drops an expired arm and every stale lock. Cheap enough to call from
    /// the window timer and from the connection handler.
    fn prune(&mut self, now: Instant) {
        if let Some(armed) = &self.armed {
            if now >= armed.expires {
                self.armed = None;
            }
        }
        if self.global_locked_until.is_some_and(|until| now >= until) {
            self.global_locked_until = None;
            self.global_failures = 0;
        }
        self.peers.retain(|_, attempts| {
            // A waiting address has failures == 0, so the lock itself has to
            // keep the entry alive until it expires.
            attempts.locked_until.is_some_and(|until| now < until)
                || attempts.failures > 0
                || attempts
                    .last
                    .is_some_and(|last| now.duration_since(last) < PEER_MEMORY)
        });
    }

    fn arm(&mut self, now: Instant) -> String {
        let code = generate_code();
        self.armed = Some(Armed {
            code: code.clone(),
            expires: now + CODE_TTL,
        });
        self.peers.clear();
        self.global_failures = 0;
        self.global_locked_until = None;
        code
    }

    fn disarm(&mut self) {
        self.armed = None;
        self.peers.clear();
        self.global_failures = 0;
        self.global_locked_until = None;
    }

    fn authorize(&mut self, device_id: &str, code: &str, peer: &str) -> Result<()> {
        let now = Instant::now();
        self.prune(now);

        // A code from another PC is not a credential for this one, even if the
        // digits happen to match. The ID is public, so a typo costs no attempt:
        // rate limiting belongs to the secret, not to a value discovery hands
        // out to every helper on the network.
        if normalize_id(device_id) != self.id {
            bail!("assistance code is for a different device");
        }
        let Some(armed) = &self.armed else {
            bail!("assistance is not active on this PC");
        };
        let key = peer_key(peer);
        let previous = self.peers.get(&key);
        if previous.is_some_and(|attempts| attempts.locked_until.is_some_and(|until| now < until)) {
            bail!("too many assistance attempts; try again later");
        }
        // Under global pressure only addresses that already got something wrong
        // wait. A helper who has not failed yet keeps their chance, which is
        // what stops one attacker from locking the machine out.
        if self.global_locked_until.is_some_and(|until| now < until)
            && previous.is_some_and(|attempts| attempts.failures > 0 || attempts.rounds > 0)
        {
            bail!("too many assistance attempts; try again later");
        }

        let expected = armed.code.as_bytes();
        let given = normalize_code(code);
        let matches = constant_time_eq(expected, given.as_bytes());
        if !matches {
            self.note_failure(&key, now);
            bail!("wrong assistance code");
        }

        // Success burns the code: a helper who reconnects needs a fresh one.
        self.disarm();
        Ok(())
    }

    fn note_failure(&mut self, peer: &str, now: Instant) {
        let key = peer_key(peer);
        let attempts = self.peers.entry(key).or_default();
        attempts.last = Some(now);
        attempts.failures = attempts.failures.saturating_add(1);
        if attempts.failures >= PEER_ATTEMPTS {
            attempts.rounds = attempts.rounds.saturating_add(1);
            attempts.locked_until = Some(now + backoff(attempts.rounds));
            attempts.failures = 0;
        }
        self.global_failures = self.global_failures.saturating_add(1);
        if self.global_failures >= GLOBAL_ATTEMPTS {
            self.global_locked_until = Some(now + GLOBAL_COOLDOWN);
            self.global_failures = 0;
            // Do not clear the peer map: each address keeps its own wait.
        }
    }
}

/// The wait after `rounds` spent budgets: 15 s, 30 s, 60 s, ... capped.
fn backoff(rounds: u32) -> Duration {
    let doublings = rounds.saturating_sub(1).min(16);
    BACKOFF_BASE
        .saturating_mul(1u32 << doublings)
        .min(BACKOFF_MAX)
}

static ASSIST: OnceLock<Mutex<Assist>> = OnceLock::new();

fn cell() -> &'static Mutex<Assist> {
    ASSIST.get_or_init(|| Mutex::new(Assist::load()))
}

/// Ensures the ID exists and logs it once at startup.
pub fn init() -> String {
    let id = id();
    tracing::info!(device_id = %format_id(&id), "remote assistance identity ready");
    id
}

/// This PC's stable assistance ID, nine digits without separators.
pub fn id() -> String {
    cell()
        .lock()
        .map(|guard| guard.id.clone())
        .unwrap_or_default()
}

pub fn format_id(id: &str) -> String {
    let id = normalize_id(id);
    if id.len() != 9 {
        return id;
    }
    format!("{} {} {}", &id[0..3], &id[3..6], &id[6..9])
}

/// Opens a ten-minute window and returns the code the helper must type.
pub fn start() -> String {
    let code = cell()
        .lock()
        .map(|mut guard| guard.arm(Instant::now()))
        .unwrap_or_default();
    sync_state();
    code
}

pub fn stop() {
    if let Ok(mut guard) = cell().lock() {
        guard.disarm();
    }
    sync_state();
}

/// What the window paints: whether a code is live, the code, and seconds left.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    pub active: bool,
    pub code: String,
    pub remaining_secs: u64,
}

pub fn snapshot() -> Snapshot {
    let now = Instant::now();
    let mut guard = match cell().lock() {
        Ok(g) => g,
        Err(_) => return Snapshot::default(),
    };
    guard.prune(now);
    match &guard.armed {
        Some(armed) => Snapshot {
            active: true,
            code: armed.code.clone(),
            remaining_secs: armed
                .expires
                .checked_duration_since(now)
                .unwrap_or_default()
                .as_secs(),
        },
        None => Snapshot::default(),
    }
}

/// Pushes the current assist state into the window snapshot. Called from the
/// window timer and after a click so the card never shows a stale code.
pub fn sync_state() {
    let snapshot = snapshot();
    crate::state::set_assist(
        format_id(&id()),
        snapshot.active,
        format_code(&snapshot.code),
        snapshot.remaining_secs,
    );
}

/// Checks a helper's credentials. Blocking lock only; no network.
pub fn authorize(device_id: &str, code: &str, peer: &str) -> Result<()> {
    let mut guard = cell()
        .lock()
        .map_err(|_| anyhow::anyhow!("assistance state is poisoned"))?;
    let result = guard.authorize(device_id, code, peer);
    drop(guard);
    sync_state();
    result
}

/// Codes are shown in groups of three for reading aloud.
pub fn format_code(code: &str) -> String {
    let code = normalize_code(code);
    if code.len() != 6 {
        return code;
    }
    format!("{} {}", &code[0..3], &code[3..6])
}

/// Digits only. Helpers paste codes with spaces or dashes.
pub fn normalize_code(code: &str) -> String {
    code.chars().filter(char::is_ascii_digit).collect()
}

pub fn normalize_id(id: &str) -> String {
    id.chars().filter(char::is_ascii_digit).collect()
}

/// Rate limiting is per source address, not per TCP port: a retry gets a new
/// port, which must not reset the budget. WebRTC has no address, so its opaque
/// peer string is used as-is.
fn peer_key(peer: &str) -> String {
    peer.rsplit_once(':')
        .and_then(|(host, _)| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| peer.to_string())
}

/// Compares without an early exit, so a wrong code leaks no prefix length.
/// Values here are tiny and fixed-size; the point is not to reveal how many
/// leading digits matched through timing.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn generate_code() -> String {
    use rand::Rng;
    let mut rng = rand::rngs::OsRng;
    format!("{:06}", rng.gen_range(0..1_000_000u32))
}

fn generate_id() -> String {
    use rand::Rng;
    let mut rng = rand::rngs::OsRng;
    format!("{:09}", rng.gen_range(100_000_000..1_000_000_000u32))
}

/// Where the ID lives. Same profile as the account so the SYSTEM service and
/// the window agree on one identity.
fn id_path() -> std::path::PathBuf {
    if let Some(profile) = crate::desktop::active_profile() {
        return profile
            .join("AppData")
            .join("Roaming")
            .join("PlanetDesk")
            .join("device_id");
    }
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("LOCALAPPDATA"))
        .unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(base)
        .join("PlanetDesk")
        .join("device_id")
}

fn load_or_create_id() -> String {
    let path = id_path();
    if let Ok(text) = std::fs::read_to_string(&path) {
        let id = normalize_id(text.trim());
        if id.len() == 9 {
            return id;
        }
    }
    let id = generate_id();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, &id) {
        tracing::warn!(error = %e, "cannot persist the assistance device id");
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Assist {
        Assist {
            id: "123456789".into(),
            armed: None,
            peers: HashMap::new(),
            global_failures: 0,
            global_locked_until: None,
        }
    }

    fn armed() -> Assist {
        let mut a = fresh();
        a.arm(Instant::now());
        a
    }

    /// A six-digit code that is definitely not `code`.
    fn wrong(code: &str) -> String {
        let n: u32 = code.parse().unwrap_or(0);
        format!("{:06}", (n + 1) % 1_000_000)
    }

    #[test]
    fn ids_and_codes_ignore_separators() {
        assert_eq!(normalize_id("123 456 789"), "123456789");
        assert_eq!(normalize_id("123-456-789"), "123456789");
        assert_eq!(format_id("123456789"), "123 456 789");
        assert_eq!(format_code("12 34 56"), "123 456");
        assert_eq!(normalize_code("12-34-56"), "123456");
    }

    #[test]
    fn a_fresh_host_has_nothing_armed() {
        let mut a = fresh();
        assert!(a.authorize("123456789", "000000", "1.2.3.4:5").is_err());
        assert!(a.armed.is_none());
    }

    #[test]
    fn the_right_code_works_once() {
        let mut a = armed();
        let code = a.armed.as_ref().unwrap().code.clone();
        assert!(a.authorize("123456789", &code, "1.2.3.4:5").is_ok());
        // Burned: the same helper must get a new code.
        assert!(a.authorize("123456789", &code, "1.2.3.4:5").is_err());
        assert!(a.armed.is_none());
    }

    #[test]
    fn a_code_is_tied_to_one_device_id() {
        let mut a = armed();
        let code = a.armed.as_ref().unwrap().code.clone();
        // A wrong public ID is refused before any attempt is charged, so this
        // loop never turns into a lockout for the address.
        for _ in 0..(PEER_ATTEMPTS * 4) {
            assert!(a.authorize("999999999", &code, "1.2.3.4:5").is_err());
        }
        assert!(a.peers.get("1.2.3.4").is_none());
        assert!(a.armed.is_some());
        // A mistyped public ID must not park the real helper.
        assert!(a.authorize("123456789", &code, "1.2.3.4:5").is_ok());
    }

    #[test]
    fn the_wait_doubles_and_is_capped() {
        assert_eq!(backoff(1), BACKOFF_BASE);
        assert_eq!(backoff(2), BACKOFF_BASE * 2);
        assert_eq!(backoff(3), BACKOFF_BASE * 4);
        assert_eq!(backoff(64), BACKOFF_MAX);
        assert_eq!(backoff(u32::MAX), BACKOFF_MAX);
    }

    #[test]
    fn a_parked_address_waits_then_gets_another_chance() {
        let mut a = armed();
        for _ in 0..PEER_ATTEMPTS {
            let _ = a.authorize("123456789", "999999", "10.0.0.7:1");
        }
        let first = a.peers.get("10.0.0.7").unwrap();
        assert_eq!(first.rounds, 1);
        // Let the wait lapse the way the clock would.
        a.peers.get_mut("10.0.0.7").unwrap().locked_until =
            Some(Instant::now() - Duration::from_secs(1));
        let code = a.armed.as_ref().unwrap().code.clone();
        assert!(a
            .authorize("123456789", &wrong(&code), "10.0.0.7:2")
            .is_err());
        for _ in 0..PEER_ATTEMPTS {
            let _ = a.authorize("123456789", &wrong(&code), "10.0.0.7:3");
        }
        let second = a.peers.get("10.0.0.7").unwrap();
        assert_eq!(second.rounds, 2);
        let waited = second.locked_until.unwrap().duration_since(Instant::now());
        assert!(
            waited > BACKOFF_BASE + Duration::from_secs(5),
            "waited {waited:?}"
        );
        // The code itself is still armed: a correct guess is only refused while
        // the address is waiting, never burned.
        assert!(a.authorize("123456789", &code, "10.0.0.7:4").is_err());
        assert!(a.armed.is_some());
    }

    #[test]
    fn one_address_cannot_lock_out_a_fresh_one() {
        let mut a = armed();
        let code = a.armed.as_ref().unwrap().code.clone();
        // Whoever this is guesses as fast as the waiting allows from a single
        // address. The lock stops them after five, so the machine-wide budget
        // barely moves and nobody else is affected.
        for _ in 0..(PEER_ATTEMPTS * 40) {
            let _ = a.authorize("123456789", &wrong(&code), "10.0.0.7:1");
        }
        assert_eq!(a.global_failures, PEER_ATTEMPTS);
        assert!(a.global_locked_until.is_none());
        // The invited helper, arriving from an address with no failures, still
        // gets in with the right code.
        assert!(a.authorize("123456789", &code, "10.0.0.8:9").is_ok());
        // The address that caused it stays out.
        assert!(a.authorize("123456789", &code, "10.0.0.7:2").is_err());
        assert!(a.armed.is_none(), "a successful attempt ends the arm");
    }

    #[test]
    fn a_quiet_address_cannot_reset_its_rounds() {
        let mut a = armed();
        let now = Instant::now();
        for _ in 0..PEER_ATTEMPTS {
            a.note_failure("10.0.0.7:1", now);
        }
        // Long after the wait lapsed, but well inside the memory window, the
        // next round still doubles instead of starting over.
        let later = now + BACKOFF_BASE + Duration::from_secs(1);
        a.prune(later);
        a.peers.get_mut("10.0.0.7").unwrap().locked_until = None;
        for _ in 0..PEER_ATTEMPTS {
            a.note_failure("10.0.0.7:1", later);
        }
        assert_eq!(a.peers.get("10.0.0.7").unwrap().rounds, 2);
        // Past the memory window the entry is gone, so the counter is fresh.
        a.prune(later + PEER_MEMORY + Duration::from_secs(1));
        assert!(a.peers.get("10.0.0.7").is_none());
    }

    #[test]
    fn a_code_is_case_and_separator_insensitive_but_not_loose() {
        let mut a = armed();
        let code = a.armed.as_ref().unwrap().code.clone();
        assert!(a
            .authorize("123456789", &wrong(&code), "1.2.3.4:5")
            .is_err());
        assert!(a.armed.is_some());
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        assert!(a.authorize("123456789", &spaced, "1.2.3.4:5").is_ok());
    }

    #[test]
    fn five_wrong_codes_park_the_address() {
        let mut a = armed();
        let wrong = wrong(&a.armed.as_ref().unwrap().code.clone());
        for _ in 0..PEER_ATTEMPTS {
            let _ = a.authorize("123456789", &wrong, "10.0.0.7:1111");
        }
        // Even the correct code is refused while the address is waiting.
        let code = a.armed.as_ref().unwrap().code.clone();
        assert!(a.authorize("123456789", &code, "10.0.0.7:2222").is_err());
        // A different address is unaffected.
        assert!(a.authorize("123456789", &code, "10.0.0.8:3333").is_ok());
    }

    #[test]
    fn a_new_code_resets_attempts() {
        let mut a = armed();
        let wrong = wrong(&a.armed.as_ref().unwrap().code.clone());
        for _ in 0..PEER_ATTEMPTS {
            let _ = a.authorize("123456789", &wrong, "10.0.0.7:1");
        }
        let code = a.arm(Instant::now());
        assert!(a.authorize("123456789", &code, "10.0.0.7:2").is_ok());
    }

    #[test]
    fn the_global_budget_never_parks_a_clean_address() {
        let mut a = armed();
        let code = a.armed.as_ref().unwrap().code.clone();
        for i in 0..GLOBAL_ATTEMPTS {
            let _ = a.authorize("123456789", &wrong(&code), &format!("10.0.0.{}:1", i % 200));
        }
        assert!(a.global_locked_until.is_some());
        // Clean address: allowed, so the budget cannot be used to lock out the
        // peer the user is waiting for.
        assert!(a.authorize("123456789", &code, "10.9.9.9:1").is_ok());
    }

    #[test]
    fn a_code_expires() {
        let mut a = fresh();
        a.armed = Some(Armed {
            code: "123456".into(),
            expires: Instant::now() - Duration::from_secs(1),
        });
        assert!(a.authorize("123456789", "123456", "1.2.3.4:5").is_err());
        assert!(a.armed.is_none());
    }

    #[test]
    fn peer_key_drops_the_port() {
        assert_eq!(peer_key("192.168.1.20:47820"), "192.168.1.20");
        assert_eq!(peer_key("[::1]:47820"), "::1");
        assert_eq!(peer_key("webrtc:abc"), "webrtc:abc");
    }
}
