//! Host-owned scheduled power action (shutdown, restart or sleep).
//!
//! The timer lives in the host process, not in the controller session: once a
//! controller arms it, disconnecting the phone must not cancel the shutdown.
//! The timer task publishes every state change on a broadcast channel, and the
//! server forwards those states to whichever controller is connected.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{broadcast, Notify};
use tracing::{info, warn};

use planetdesk_protocol::v1::system_action::Kind;

/// Actions understood by `ShutdownSchedule.action`.
pub const ACTION_SHUTDOWN: u32 = 0;
pub const ACTION_RESTART: u32 = 1;
pub const ACTION_SLEEP: u32 = 2;

/// Snapshot of the timer, in the shape the protocol reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub deadline_unix_s: u64,
    pub action: u32,
    pub active: bool,
}

struct Cell {
    deadline: Option<Instant>,
    deadline_unix_s: u64,
    action: u32,
}

static CELL: OnceLock<Mutex<Cell>> = OnceLock::new();
static CHANGED: OnceLock<Notify> = OnceLock::new();
static EVENTS: OnceLock<broadcast::Sender<State>> = OnceLock::new();
static STARTED: OnceLock<()> = OnceLock::new();

fn cell() -> &'static Mutex<Cell> {
    CELL.get_or_init(|| {
        Mutex::new(Cell {
            deadline: None,
            deadline_unix_s: 0,
            action: ACTION_SHUTDOWN,
        })
    })
}

fn changed() -> &'static Notify {
    CHANGED.get_or_init(Notify::new)
}

fn events() -> &'static broadcast::Sender<State> {
    EVENTS.get_or_init(|| broadcast::channel(32).0)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Starts the timer task. Safe to call more than once; only the first call
/// spawns the task. Must run inside a Tokio runtime.
pub fn init() {
    // Touch the cells so a controller that subscribes immediately sees them.
    let _ = cell();
    let _ = events();
    if STARTED.set(()).is_ok() {
        tokio::spawn(timer_loop());
    }
}

/// Subscribes to future state changes. The caller should also send [`current`]
/// once at session start, because the broadcast only carries later updates.
pub fn subscribe() -> broadcast::Receiver<State> {
    events().subscribe()
}

/// The live timer state.
pub fn current() -> State {
    let cell = cell().lock().unwrap();
    State {
        deadline_unix_s: if cell.deadline.is_some() {
            cell.deadline_unix_s
        } else {
            0
        },
        action: cell.action,
        active: cell.deadline.is_some(),
    }
}

/// Arms, changes or cancels the timer. `minutes == 0` cancels it; any other
/// value replaces a pending timer. Power actions need `--allow-power`, exactly
/// like the immediate `SystemAction` path.
pub fn set(minutes: u32, action: u32) -> Result<State, String> {
    // A zero-minute request is always a cancel, whatever the action says, so a
    // controller can stop a timer without having to remember its action.
    if minutes == 0 {
        cancel();
        return Ok(current());
    }
    if action > ACTION_SLEEP {
        return Err(format!("unknown power action {action}"));
    }
    if !crate::system::allow_power() {
        return Err(
            "power actions are disabled on this host (start it with --allow-power)".to_string(),
        );
    }
    let secs = u64::from(minutes) * 60;
    let deadline_unix_s = unix_now().saturating_add(secs);
    {
        let mut cell = cell().lock().unwrap();
        cell.deadline = Some(Instant::now() + Duration::from_secs(secs));
        cell.deadline_unix_s = deadline_unix_s;
        cell.action = action;
    }
    let state = current();
    info!(
        minutes,
        action = describe_action(action),
        deadline_unix_s,
        "power timer armed"
    );
    publish(state);
    changed().notify_one();
    Ok(state)
}

/// Cancels a pending timer. Cancelling when nothing is scheduled is a no-op.
pub fn cancel() {
    let had_timer = {
        let mut cell = cell().lock().unwrap();
        let had = cell.deadline.take().is_some();
        cell.deadline_unix_s = 0;
        if had {
            info!("power timer cancelled");
        }
        had
    };
    if had_timer {
        publish(current());
    }
    changed().notify_one();
}

/// Human-readable action name used in logs and the controller UI.
pub fn describe_action(action: u32) -> &'static str {
    match action {
        ACTION_RESTART => "restart",
        ACTION_SLEEP => "sleep",
        _ => "shutdown",
    }
}

fn publish(state: State) {
    // No receivers is normal: the host keeps the timer across disconnects.
    let _ = events().send(state);
}

/// Maps a protocol action code to the system action it runs.
fn kind_for(action: u32) -> Option<Kind> {
    match action {
        ACTION_SHUTDOWN => Some(Kind::Shutdown),
        ACTION_RESTART => Some(Kind::Reboot),
        ACTION_SLEEP => Some(Kind::Sleep),
        _ => None,
    }
}

async fn timer_loop() {
    loop {
        let deadline = cell().lock().unwrap().deadline;
        let Some(deadline) = deadline else {
            changed().notified().await;
            continue;
        };

        tokio::select! {
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
            _ = changed().notified() => continue,
        }

        // The timer may have been changed or cancelled while we slept. Only
        // fire when the deadline that woke us is still the armed one.
        let due = {
            let mut cell = cell().lock().unwrap();
            match cell.deadline {
                Some(current) if current <= Instant::now() => {
                    let action = cell.action;
                    cell.deadline = None;
                    cell.deadline_unix_s = 0;
                    Some(action)
                }
                _ => None,
            }
        };
        let Some(action) = due else {
            continue;
        };

        publish(current());
        info!(action = describe_action(action), "power timer fired");
        let Some(kind) = kind_for(action) else {
            warn!(action, "power timer has an unknown action");
            continue;
        };
        let what = describe_action(action);
        match tokio::task::spawn_blocking(move || crate::system::dispatch(kind)).await {
            Ok(Ok(_)) => info!(action = what, "scheduled power action started"),
            Ok(Err(message)) => warn!(action = what, %message, "scheduled power action refused"),
            Err(e) => warn!(action = what, error = %e, "scheduled power action task failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_codes_map_to_power_actions() {
        assert_eq!(kind_for(ACTION_SHUTDOWN), Some(Kind::Shutdown));
        assert_eq!(kind_for(ACTION_RESTART), Some(Kind::Reboot));
        assert_eq!(kind_for(ACTION_SLEEP), Some(Kind::Sleep));
        assert_eq!(kind_for(9), None);
        assert_eq!(describe_action(ACTION_RESTART), "restart");
    }

    #[test]
    fn cancel_clears_the_timer() {
        set(0, ACTION_SHUTDOWN).unwrap();
        let state = current();
        assert!(!state.active);
        assert_eq!(state.deadline_unix_s, 0);
    }

    #[test]
    fn zero_minutes_always_means_cancel() {
        // Even an unknown action with zero minutes is a cancel, not an error.
        set(0, 99).unwrap();
        assert!(!current().active);
    }
}
