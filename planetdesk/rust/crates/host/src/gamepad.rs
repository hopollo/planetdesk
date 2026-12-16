//! Physical gamepad passthrough.
//!
//! Controllers captured on the phone arrive as `InputGamepad` snapshots. Each
//! pad index owns one virtual Xbox 360 controller, created lazily on first use
//! and dropped when the session ends. A dedicated thread owns the ViGEm client
//! so the async session loop never blocks on driver I/O and the target type
//! does not need to be `Send`.
//!
//! Driver trouble is logged once and never fails the session: a missing
//! ViGEmBus install just leaves the pad inert, like a hub without a device.

use planetdesk_protocol::InputGamepad;

pub fn update(ev: &InputGamepad) {
    #[cfg(windows)]
    platform::update(ev);
    #[cfg(not(windows))]
    {
        let _ = ev;
    }
}

pub fn reset() {
    #[cfg(windows)]
    platform::reset();
}

#[cfg(windows)]
mod platform {
    use planetdesk_protocol::InputGamepad;
    use std::collections::HashMap;
    use std::sync::mpsc::{self, Sender};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use tracing::{debug, warn};

    /// Consecutive update failures that mean the virtual pad is gone and must
    /// be replugged instead of silently dropping every later report.
    const MAX_UPDATE_FAILURES: u32 = 10;
    /// Driver setup can fail while ViGEmBus is still coming up; never hammer it
    /// more than once per second for the same pad index.
    const CONNECT_RETRY_DELAY: Duration = Duration::from_secs(1);

    struct Command {
        index: u32,
        report: Option<vigem_client::XGamepad>,
    }

    static TX: OnceLock<Sender<Command>> = OnceLock::new();

    /// Converts the protocol snapshot to XInput ranges. Buttons are already an
    /// XInput bitmask; sticks are clamped to `i16`, triggers to `u8`.
    fn report(ev: &InputGamepad) -> vigem_client::XGamepad {
        let axis = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        vigem_client::XGamepad {
            buttons: vigem_client::XButtons((ev.buttons as u16) & 0xFFFF),
            left_trigger: ev.left_trigger.min(255) as u8,
            right_trigger: ev.right_trigger.min(255) as u8,
            thumb_lx: axis(ev.thumb_lx),
            thumb_ly: axis(ev.thumb_ly),
            thumb_rx: axis(ev.thumb_rx),
            thumb_ry: axis(ev.thumb_ry),
        }
    }

    fn sender() -> &'static Sender<Command> {
        TX.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Command>();
            let spawned = std::thread::Builder::new()
                .name("planetdesk-gamepad".into())
                .spawn(move || run(rx));
            if let Err(e) = spawned {
                warn!(error = %e, "gamepad thread failed to start");
            }
            tx
        })
    }

    pub fn update(ev: &InputGamepad) {
        let cmd = Command {
            index: ev.index,
            report: Some(report(ev)),
        };
        let _ = sender().send(cmd);
    }

    pub fn reset() {
        let _ = sender().send(Command {
            index: 0,
            report: None,
        });
    }

    fn run(rx: mpsc::Receiver<Command>) {
        let mut pads: HashMap<u32, vigem_client::XTarget> = HashMap::new();
        let mut failures: HashMap<u32, u32> = HashMap::new();
        let mut last_connect: HashMap<u32, Instant> = HashMap::new();
        while let Ok(cmd) = rx.recv() {
            let Some(report) = cmd.report else {
                // Dropping the targets unplugs them and removes the devices.
                pads.clear();
                failures.clear();
                last_connect.clear();
                continue;
            };

            if !pads.contains_key(&cmd.index) {
                let now = Instant::now();
                if last_connect
                    .get(&cmd.index)
                    .is_some_and(|last| now.duration_since(*last) < CONNECT_RETRY_DELAY)
                {
                    continue;
                }
                match connect_pad() {
                    Ok(pad) => {
                        debug!(index = cmd.index, "virtual gamepad plugged in");
                        failures.remove(&cmd.index);
                        last_connect.remove(&cmd.index);
                        pads.insert(cmd.index, pad);
                    }
                    Err(e) => {
                        warn!(index = cmd.index, error = %e, "virtual gamepad unavailable");
                        last_connect.insert(cmd.index, now);
                        continue;
                    }
                }
            }

            let outcome = pads.get_mut(&cmd.index).map(|pad| pad.update(&report));
            match outcome {
                Some(Ok(())) => {
                    failures.remove(&cmd.index);
                }
                Some(Err(e)) => {
                    // The driver is not ready right after plug-in; the next
                    // snapshot in a few milliseconds will land. A run of
                    // failures means the pad was lost, so drop it and let the
                    // next report plug in a fresh one.
                    debug!(index = cmd.index, error = %e, "gamepad update skipped");
                    let count = failures.entry(cmd.index).or_insert(0);
                    *count += 1;
                    if *count >= MAX_UPDATE_FAILURES {
                        warn!(
                            index = cmd.index,
                            failures = *count,
                            "virtual gamepad lost; replugging on the next report"
                        );
                        pads.remove(&cmd.index);
                        failures.remove(&cmd.index);
                        last_connect.insert(cmd.index, Instant::now());
                    }
                }
                None => {}
            }
        }
    }

    fn connect_pad() -> Result<vigem_client::XTarget, vigem_client::Error> {
        let client = vigem_client::Client::connect()?;
        let mut pad = vigem_client::XTarget::new(client, vigem_client::TargetId::XBOX360_WIRED);
        pad.plugin()?;
        // Ready is best effort: even if this times out, later reports retry.
        let _ = pad.wait_ready();
        Ok(pad)
    }
}
