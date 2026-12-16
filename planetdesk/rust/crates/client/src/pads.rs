//! Gamepad states waiting to go out.
//!
//! A controller state is a full snapshot, so the newest one is all that
//! matters. Each new state gets a strictly increasing envelope `seq` and the
//! host drops anything older than what it already applied. Over the unordered
//! input channel a lost packet is not retransmitted; instead the latest state
//! is repeated every [`REPEAT_EVERY`] while the pad is held (and briefly after
//! release, so a lost "let go" cannot leave a button stuck).

use planetdesk_protocol::{v1, Envelope};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Gap between repeats of an unchanged state.
pub const REPEAT_EVERY: Duration = Duration::from_millis(50);
/// Repeats keep going this long after the last change, even when neutral.
pub const REPEAT_TAIL: Duration = Duration::from_millis(300);

struct Pad {
    state: v1::InputGamepad,
    seq: u64,
    changed: Instant,
    sent_seq: u64,
    last_sent: Option<Instant>,
}

#[derive(Default)]
pub struct PadBook {
    pads: BTreeMap<u32, Pad>,
    next_seq: u64,
}

fn neutral(s: &v1::InputGamepad) -> bool {
    s.buttons == 0
        && s.left_trigger == 0
        && s.right_trigger == 0
        && s.thumb_lx == 0
        && s.thumb_ly == 0
        && s.thumb_rx == 0
        && s.thumb_ry == 0
}

impl PadBook {
    /// Records the newest state of one pad. Identical states are ignored so
    /// a UI that re-sends every frame does not burn sequence numbers.
    pub fn set(&mut self, state: v1::InputGamepad, now: Instant) {
        if let Some(pad) = self.pads.get(&state.index) {
            if pad.state == state {
                return;
            }
        }
        self.next_seq += 1;
        let seq = self.next_seq;
        let pad = self.pads.entry(state.index).or_insert(Pad {
            state: state.clone(),
            seq,
            changed: now,
            sent_seq: 0,
            last_sent: None,
        });
        pad.state = state;
        pad.seq = seq;
        pad.changed = now;
    }

    /// Envelopes to send now, each flagged `true` when it is a new state and
    /// `false` when it is a repeat. Repeats are only produced when `repeat`
    /// is set, i.e. on the lossy unordered channel.
    pub fn due(&mut self, now: Instant, repeat: bool) -> Vec<(Envelope, bool)> {
        let mut out = Vec::new();
        for pad in self.pads.values_mut() {
            let fresh = pad.seq > pad.sent_seq;
            let held = !neutral(&pad.state) || now.duration_since(pad.changed) < REPEAT_TAIL;
            let gap_ok = pad
                .last_sent
                .map_or(true, |t| now.duration_since(t) >= REPEAT_EVERY);
            if fresh || (repeat && held && gap_ok) {
                pad.sent_seq = pad.seq;
                pad.last_sent = Some(now);
                out.push((
                    Envelope {
                        seq: pad.seq,
                        body: Some(v1::envelope::Body::InputGamepad(pad.state.clone())),
                    },
                    fresh,
                ));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(index: u32, buttons: u32) -> v1::InputGamepad {
        v1::InputGamepad {
            index,
            buttons,
            ..Default::default()
        }
    }

    #[test]
    fn new_states_go_out_once_with_rising_seq() {
        let t = Instant::now();
        let mut book = PadBook::default();
        book.set(pad(0, 1), t);
        let first = book.due(t, false);
        assert_eq!(first.len(), 1);
        assert!(first[0].1);
        book.set(pad(0, 3), t);
        let second = book.due(t, false);
        assert!(second[0].0.seq > first[0].0.seq);
        assert!(book.due(t + Duration::from_secs(1), false).is_empty());
    }

    #[test]
    fn identical_states_do_not_bump_seq() {
        let t = Instant::now();
        let mut book = PadBook::default();
        book.set(pad(0, 1), t);
        book.due(t, false);
        book.set(pad(0, 1), t);
        assert!(book.due(t, false).is_empty());
    }

    #[test]
    fn held_state_repeats_every_50ms_with_the_same_seq() {
        let t = Instant::now();
        let mut book = PadBook::default();
        book.set(pad(0, 1), t);
        let seq = book.due(t, true)[0].0.seq;
        assert!(book.due(t + Duration::from_millis(20), true).is_empty());
        let again = book.due(t + Duration::from_millis(60), true);
        assert_eq!(again.len(), 1);
        assert!(!again[0].1);
        assert_eq!(again[0].0.seq, seq);
        // Still held long after: keeps repeating.
        assert_eq!(book.due(t + Duration::from_secs(5), true).len(), 1);
    }

    #[test]
    fn release_repeats_briefly_then_stops() {
        let t = Instant::now();
        let mut book = PadBook::default();
        book.set(pad(0, 1), t);
        book.due(t, true);
        book.set(pad(0, 0), t);
        book.due(t, true);
        assert_eq!(book.due(t + Duration::from_millis(100), true).len(), 1);
        assert!(book.due(t + Duration::from_millis(500), true).is_empty());
    }

    #[test]
    fn no_repeats_on_the_reliable_channel() {
        let t = Instant::now();
        let mut book = PadBook::default();
        book.set(pad(0, 1), t);
        book.due(t, false);
        assert!(book.due(t + Duration::from_millis(60), false).is_empty());
    }

    #[test]
    fn pads_are_independent() {
        let t = Instant::now();
        let mut book = PadBook::default();
        book.set(pad(0, 1), t);
        book.set(pad(1, 2), t);
        assert_eq!(book.due(t, false).len(), 2);
    }
}
