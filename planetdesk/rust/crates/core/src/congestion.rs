//! Congestion control for live video on a QUIC link.
//!
//! quinn's default (CUBIC) takes every lost packet for a full link. Wi-Fi and
//! mobile links lose packets with room to spare: simulated at 0.5% loss, a
//! 20 Mbps 4G link was left with 1.9 Mbps of video. This one backs off only when
//! a large share of a round trip is lost.
//!
//! It does not watch delay. Use it only where something else keeps the queue
//! short, as `link_window` in the host does.

use std::any::Any;
use std::sync::Arc;
use std::time::Instant;

use quinn::congestion::{Controller, ControllerFactory};

/// Share of the latest rounds lost before the link counts as full.
const HEAVY_LOSS: f64 = 0.1;
/// Fewer lost packets than this are chance.
const MIN_LOST_PACKETS: u64 = 3;
const START_PACKETS: u64 = 10;
/// More than the host's send window ever lets out.
const MAX_WINDOW: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct VideoCongestion {
    window: u64,
    /// Below it the window doubles per round, above it grows by 1/64.
    ssthresh: u64,
    mtu: u64,
    /// A round ends with the first ack of a packet sent after this.
    round_start: Instant,
    acked: u64,
    lost: u64,
    /// The same for the rounds before, fading by a quarter per round.
    past_acked: u64,
    past_lost: u64,
    /// The window held packets back in this round.
    limited: bool,
}

impl VideoCongestion {
    pub fn new(now: Instant, mtu: u16) -> Self {
        Self {
            window: START_PACKETS * mtu as u64,
            ssthresh: u64::MAX,
            mtu: mtu as u64,
            round_start: now,
            acked: 0,
            lost: 0,
            past_acked: 0,
            past_lost: 0,
            limited: false,
        }
    }

    pub fn bytes(&self) -> u64 {
        self.window
    }

    fn min_window(&self) -> u64 {
        2 * self.mtu
    }

    pub fn acked(&mut self, now: Instant, sent: Instant, bytes: u64, app_limited: bool) {
        self.acked += bytes;
        self.limited |= !app_limited;
        if sent < self.round_start {
            return;
        }
        // A small window sends too few packets per round to judge one alone.
        let lost = self.past_lost + self.lost;
        let share = lost as f64 / (lost + self.past_acked + self.acked).max(1) as f64;
        if share > HEAVY_LOSS && lost >= MIN_LOST_PACKETS * self.mtu {
            self.window = (self.window as f64 * (0.8 - share).max(0.5)) as u64;
            self.ssthresh = self.window;
            self.past_acked = 0;
            self.past_lost = 0;
            self.next_round(now);
            self.window = self.window.max(self.min_window());
            return;
        } else if self.limited {
            self.window += if self.window < self.ssthresh {
                self.acked.min(self.window)
            } else {
                (self.window / 64).max(self.mtu / 4)
            };
        }
        self.window = self.window.clamp(self.min_window(), MAX_WINDOW);
        self.past_acked = (self.past_acked + self.acked) / 4 * 3;
        self.past_lost = lost / 4 * 3;
        self.next_round(now);
    }

    pub fn lost(&mut self, now: Instant, bytes: u64, persistent: bool) {
        self.lost += bytes;
        if persistent {
            // Nothing got through for several round trips: start over.
            self.ssthresh = (self.window / 2).max(self.min_window());
            self.window = self.min_window();
            self.next_round(now);
        }
    }

    fn next_round(&mut self, now: Instant) {
        self.round_start = now;
        self.acked = 0;
        self.lost = 0;
        self.limited = false;
    }
}

impl Controller for VideoCongestion {
    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        _rtt: &quinn_proto::RttEstimator,
    ) {
        self.acked(now, sent, bytes, app_limited);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        persistent: bool,
        lost_bytes: u64,
    ) {
        if lost_bytes > 0 {
            self.lost(now, lost_bytes, persistent);
        } else if sent >= self.round_start {
            // A router marked the packet instead of dropping it: really full.
            self.window = (self.window / 10 * 7).max(self.min_window());
            self.ssthresh = self.window;
            self.next_round(now);
        }
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.mtu = mtu as u64;
        self.window = self.window.max(self.min_window());
    }

    fn window(&self) -> u64 {
        self.window
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        START_PACKETS * self.mtu
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

pub struct VideoCongestionConfig;

impl ControllerFactory for VideoCongestionConfig {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(VideoCongestion::new(now, mtu))
    }
}
