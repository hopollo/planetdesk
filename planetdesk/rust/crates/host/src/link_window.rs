//! Keeps unsent and unacknowledged video on a QUIC link short in *time*.
//!
//! A fixed byte window is wrong on every link but one: 128 KiB is 10 ms at
//! 100 Mbps and 2 s at 500 kbps. Measured on a weak tablet Wi-Fi, a router ping
//! went from 14 ms to 1.6 s while streaming. This follows the round trip
//! instead: when it grows past the link's own delay the window shrinks, so the
//! encoder skips frames and lowers its bitrate instead of queueing old picture.

use std::collections::VecDeque;
use std::time::Duration;

const TICK: Duration = Duration::from_millis(50);
const MIN_WINDOW: f64 = 16.0 * 1024.0;
const START_WINDOW: f64 = 64.0 * 1024.0;
/// Queueing the link may add before the window shrinks, and what it aims for.
const HIGH_QUEUE_MS: f64 = 50.0;
const GOAL_QUEUE_MS: f64 = 25.0;
/// Ticks a delay must last to count as our queue. A Wi-Fi pause is over sooner.
const STANDING_TICKS: usize = 10;

pub(crate) struct SendWindow {
    base_ms: f64,
    bytes: f64,
    /// Latest round trips. Emptied by a cut, so one queue is not punished
    /// twice before the round trip can show the effect.
    recent: VecDeque<f64>,
    /// Bytes sent per tick, averaged over about half a second.
    rate: f64,
    /// Best recent `rate`. Fades by half in about 7 s.
    peak: f64,
}

impl SendWindow {
    pub(crate) fn new(rtt_ms: f64) -> Self {
        Self {
            base_ms: rtt_ms.max(1.0),
            bytes: START_WINDOW,
            recent: VecDeque::with_capacity(STANDING_TICKS),
            rate: 0.0,
            peak: 0.0,
        }
    }

    /// Room for 100 Mbps at this link's own round trip.
    fn max_bytes(&self) -> f64 {
        (12_500.0 * (self.base_ms + 10.0)).clamp(128.0 * 1024.0, 2.0 * 1024.0 * 1024.0)
    }

    /// One tick: the smoothed round trip and the bytes sent since the last one.
    pub(crate) fn update(&mut self, rtt_ms: f64, sent: u64) -> u64 {
        // Drift up slowly so a changed route is learned eventually.
        self.base_ms = (self.base_ms * 1.0005).min(rtt_ms).max(1.0);
        let queue = rtt_ms - self.base_ms;
        let tick_ms = TICK.as_millis() as f64;
        self.rate += (sent as f64 - self.rate) * 0.1;
        self.peak = (self.peak * 0.995).max(self.rate);
        // Wi-Fi delays packets by 100 ms and more even when nearly idle. Only a
        // window we fill ourselves can be the cause of the delay.
        let filled = self.rate * rtt_ms / tick_ms > self.bytes / 2.0;
        if self.recent.len() == STANDING_TICKS {
            self.recent.pop_front();
        }
        self.recent.push_back(rtt_ms);
        // The lowest recent round trip: a queue keeps it up, a spike does not.
        let standing_ms = self.recent.iter().copied().fold(f64::INFINITY, f64::min);
        let standing = self.recent.len() == STANDING_TICKS
            && standing_ms - self.base_ms > HIGH_QUEUE_MS;
        if standing && filled {
            let share = ((self.base_ms + GOAL_QUEUE_MS) / standing_ms).clamp(0.4, 0.9);
            self.bytes *= share;
            self.recent.clear();
        } else if queue < GOAL_QUEUE_MS || !filled {
            // Beyond the start size grow only when the window is really in use:
            // an idle desktop says nothing about what the link can carry. Below
            // it always recover. Video is bursty, so on a short round trip the
            // average in flight never fills even a tiny window, and one Wi-Fi
            // hiccup used to leave it at the minimum for the whole session.
            let in_flight = sent as f64 * rtt_ms / TICK.as_millis() as f64;
            if queue < GOAL_QUEUE_MS && in_flight > self.bytes / 2.0 {
                self.bytes *= 1.25;
            } else if self.bytes < START_WINDOW {
                self.bytes = (self.bytes * 1.1).min(START_WINDOW);
            }
        }
        // Never below what the link just proved it can carry.
        let proven = self.peak / tick_ms * (self.base_ms + HIGH_QUEUE_MS);
        self.bytes = self
            .bytes
            .max(proven)
            .clamp(MIN_WINDOW, self.max_bytes());
        self.bytes as u64
    }
}

/// Adjusts `conn` until it closes.
pub fn spawn(conn: quinn::Connection) {
    tokio::spawn(async move {
        let mut window = SendWindow::new(conn.rtt().as_secs_f64() * 1000.0);
        let mut applied = window.bytes as u64;
        conn.set_send_window(applied);
        let mut sent_total = conn.stats().udp_tx.bytes;
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks = 0u32;
        loop {
            tokio::select! {
                _ = conn.closed() => return,
                _ = tick.tick() => {}
            }
            let rtt_ms = conn.rtt().as_secs_f64() * 1000.0;
            let total = conn.stats().udp_tx.bytes;
            let next = window.update(rtt_ms, total - sent_total);
            sent_total = total;
            if next != applied {
                conn.set_send_window(next);
                applied = next;
            }
            ticks += 1;
            if ticks % 100 == 0 {
                let path = conn.stats().path;
                tracing::info!(
                    rtt_ms = rtt_ms.round(),
                    base_ms = window.base_ms.round(),
                    window_kib = applied / 1024,
                    cwnd_kib = path.cwnd / 1024,
                    lost = path.lost_packets,
                    sent = path.sent_packets,
                    congestion_events = path.congestion_events,
                    "link window"
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link of `kbps` whose queue is whatever the window lets in.
    fn settle(kbps: f64, base_ms: f64) -> (SendWindow, f64) {
        let mut w = SendWindow::new(base_ms);
        let bytes_per_ms = kbps / 8.0;
        let mut rtt = base_ms;
        for _ in 0..600 {
            let target = (w.bytes / bytes_per_ms).max(base_ms);
            // The smoothed round trip trails the real one.
            rtt += (target - rtt) * 0.5;
            w.update(rtt, (w.bytes / rtt * 50.0) as u64);
        }
        (w, rtt)
    }

    #[test]
    fn a_slow_link_keeps_a_short_queue() {
        let (w, rtt) = settle(4_000.0, 15.0);
        assert!(rtt < 90.0, "{rtt} ms with {} bytes", w.bytes);
    }

    #[test]
    fn a_fast_link_opens_the_window() {
        let (w, _) = settle(200_000.0, 30.0);
        assert!(w.bytes > 300_000.0, "{}", w.bytes);
    }

    /// After a hiccup the encoder is at a low bitrate, so little is in flight.
    #[test]
    fn a_hiccup_does_not_leave_the_window_small() {
        let mut w = SendWindow::new(10.0);
        for _ in 0..40 {
            w.update(300.0, 20_000);
        }
        assert!(w.bytes < 32.0 * 1024.0, "{}", w.bytes);
        // 2 s of 500 kbps at 10 ms.
        for _ in 0..40 {
            w.update(10.0, 3_125);
        }
        assert_eq!(w.bytes, START_WINDOW);
    }

    /// Measured on the phone's Wi-Fi: 17 ms at best, often 60 to 300 ms, with
    /// or without traffic. A low bitrate must be able to climb again.
    #[test]
    fn wifi_jitter_does_not_shrink_the_window() {
        let mut w = SendWindow::new(17.0);
        w.bytes = MIN_WINDOW;
        for i in 0..400 {
            let rtt = [20.0, 60.0, 120.0, 200.0, 90.0, 40.0][i / 4 % 6];
            w.update(rtt, 3_125); // 500 kbps
        }
        assert!(w.bytes >= 48.0 * 1024.0, "{}", w.bytes);
    }

    /// The same link at 3 Mbps, where the window is in use during a spike.
    #[test]
    fn a_short_spike_at_a_high_bitrate_does_not_shrink_the_window() {
        let mut w = SendWindow::new(15.0);
        for i in 0..400 {
            let rtt = if i % 20 < 6 { 160.0 } else { 30.0 };
            w.update(rtt, 18_750);
            assert!(w.bytes >= START_WINDOW, "{} at tick {i}", w.bytes);
        }
    }

    /// Runs 60 s of `offer` kbps over a simulated link and returns the kbps
    /// delivered and the median and 95th percentile queue in ms, both after
    /// 10 s. `pause` is (every, length) in ticks: the link carries nothing.
    fn simulate(kbps: f64, base_ms: f64, offer: f64, pause: (usize, usize)) -> (f64, f64, f64) {
        let tick_ms = TICK.as_millis() as f64;
        let mut w = SendWindow::new(base_ms);
        let (mut queue, mut rtt, mut last) = (0.0f64, base_ms, 0.0f64);
        let (mut delivered, mut delays) = (0.0, Vec::new());
        for i in 0..1200 {
            let paused = pause.0 > 0 && i % pause.0 < pause.1;
            let room = if paused { 0.0 } else { kbps / 8.0 * tick_ms };
            // Bytes on the wire count against the window too.
            let wire = last * base_ms / tick_ms;
            let free = (w.bytes - queue - wire).max(0.0);
            // Acks free the window all through the tick, at most once per trip.
            let turns = (tick_ms / base_ms).max(1.0);
            let sent = (offer / 8.0 * tick_ms).min(if paused { free } else { free * turns });
            let sent = sent.min((w.bytes - queue).max(0.0) + room);
            let out = (queue + sent).min(room);
            queue += sent - out;
            last = out;
            let stuck = if paused { (i % pause.0 + 1) as f64 * tick_ms } else { 0.0 };
            let delay = queue / (kbps / 8.0) + stuck;
            rtt += (base_ms + delay - rtt) * 0.5;
            w.update(rtt, sent as u64);
            if i >= 200 {
                delivered += out;
                delays.push(delay);
            }
        }
        delays.sort_by(f64::total_cmp);
        let at = |p: usize| delays[delays.len() * p / 100];
        (delivered * 8.0 / (1000.0 * tick_ms), at(50), at(95))
    }

    /// The rules must suit every user's link, not the one they were tuned on.
    #[test]
    fn many_kinds_of_links_get_their_bitrate_and_a_short_queue() {
        // name, link kbps, round trip ms, video kbps, pauses
        let links = [
            ("wired LAN", 900_000.0, 1.0, 30_000.0, (0, 0)),
            ("5 GHz Wi-Fi", 200_000.0, 3.0, 30_000.0, (0, 0)),
            ("jittery 2.4 GHz Wi-Fi", 11_000.0, 15.0, 8_100.0, (20, 3)),
            ("fiber, same country", 100_000.0, 20.0, 20_000.0, (0, 0)),
            ("other continent", 100_000.0, 150.0, 20_000.0, (0, 0)),
            ("4G", 20_000.0, 50.0, 8_100.0, (60, 4)),
            ("weak 4G", 3_000.0, 80.0, 8_100.0, (60, 4)),
            ("ADSL upload", 1_000.0, 35.0, 8_100.0, (0, 0)),
            ("satellite", 20_000.0, 600.0, 8_100.0, (0, 0)),
        ];
        let mut bad = Vec::new();
        for (name, kbps, base, offer, pause) in links {
            let (got, mid, high) = simulate(kbps, base, offer, pause);
            let up = if pause.0 > 0 {
                1.0 - pause.1 as f64 / pause.0 as f64
            } else {
                1.0
            };
            let want = offer.min(kbps * up);
            let line = format!(
                "{name}: {got:.0} of {want:.0} kbps, queue {mid:.0} ms, p95 {high:.0} ms"
            );
            println!("{line}");
            // 16 KiB, the smallest window, is 131 ms at 1 Mbps.
            let limit = 100f64.max(MIN_WINDOW * 1.25 / (kbps / 8.0));
            if got < want * 0.7 || mid > limit {
                bad.push(line);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn a_very_slow_link_still_gets_the_smallest_window() {
        let (w, _) = settle(400.0, 15.0);
        assert!(w.bytes <= MIN_WINDOW * 1.25, "{}", w.bytes);
    }

    #[test]
    fn an_idle_link_does_not_grow() {
        let mut w = SendWindow::new(10.0);
        for _ in 0..200 {
            w.update(10.0, 500);
        }
        assert_eq!(w.bytes, START_WINDOW);
    }
}
