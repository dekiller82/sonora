//! How fast to send. The usual way (Cubic) takes every lost packet as a sign that the line is full, and then lossless
//! music stutters on mobile networks, which lose packets all the time. A line that really is full also gets slower or
//! loses a lot, so here a few lost packets on a line that answers as fast as ever change nothing.

use quinn_proto::RttEstimator;
use quinn_proto::congestion::{Controller, ControllerFactory, Cubic, CubicConfig};
use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Newer packets count for more than those before this many bytes.
const RECENT: u64 = 1_000_000;

#[derive(Default)]
pub struct Pace(Arc<CubicConfig>);

impl ControllerFactory for Pace {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Paced { cubic: Cubic::new(self.0.clone(), now, mtu), arrived: 0, lost: 0, slower: false })
    }
}

#[derive(Clone)]
struct Paced {
    cubic: Cubic,
    arrived: u64,
    lost: u64,
    /// Answers take longer than they could, so packets wait in a router somewhere.
    slower: bool,
}

impl Paced {
    fn count(&mut self, arrived: u64, lost: u64) {
        self.arrived += arrived;
        self.lost += lost;
        if self.arrived + self.lost > RECENT {
            self.arrived /= 2;
            self.lost /= 2;
        }
    }

    /// Up to one packet in ten, and a few more so that the first ones do not decide alone.
    fn is_chance(&self) -> bool {
        !self.slower && self.lost <= (self.arrived + self.lost) / 10 + 10_000
    }
}

impl Controller for Paced {
    fn on_sent(&mut self, now: Instant, bytes: u64, last: u64) {
        self.cubic.on_sent(now, bytes, last);
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, app_limited: bool, rtt: &RttEstimator) {
        self.count(bytes, 0);
        self.slower = rtt.get() > rtt.min() + (rtt.min() / 2).max(Duration::from_millis(40));
        self.cubic.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, app_limited: bool, largest: Option<u64>) {
        self.cubic.on_end_acks(now, in_flight, app_limited, largest);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, nothing_arrives: bool, lost: u64) {
        self.count(0, lost);
        // Without lost packets, a router said by itself that it is full.
        if nothing_arrives || lost == 0 || !self.is_chance() {
            self.cubic.on_congestion_event(now, sent, nothing_arrives, lost);
        }
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.cubic.on_mtu_update(mtu);
    }

    fn window(&self) -> u64 {
        self.cubic.window()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.cubic.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
