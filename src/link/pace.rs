//! How much may be on its way at once.
//!
//! Congestion control takes a lost datagram for a full network, and slows
//! down. On Wi-Fi some are lost with nothing full, and a program that slowed
//! down would be late for good. The program has the rate its encoder was given,
//! so there is a floor under what [`Cubic`] allows; a network that does not
//! follow even so has pictures left out ([`super::sender`]).

use std::any::Any;
use std::sync::Arc;
use std::time::Instant;

use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics, Cubic, CubicConfig};
use quinn_proto::RttEstimator;

/// Enough for 200 Mb/s when an answer takes 10 ms.
const FLOOR: u64 = 256 * 1024;

#[derive(Debug, Default)]
pub struct Floor(Arc<CubicConfig>);

impl ControllerFactory for Floor {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Floored(Cubic::new(Arc::clone(&self.0), now, mtu)))
    }
}

#[derive(Debug, Clone)]
struct Floored(Cubic);

impl Controller for Floored {
    fn on_sent(&mut self, now: Instant, bytes: u64, last: u64) {
        self.0.on_sent(now, bytes, last);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.0.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, limited: bool, last: Option<u64>) {
        self.0.on_end_acks(now, in_flight, limited, last);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, for_long: bool, lost: u64) {
        self.0.on_congestion_event(now, sent, for_long, lost);
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.0.on_mtu_update(mtu);
    }

    fn window(&self) -> u64 {
        self.0.window().max(FLOOR)
    }

    fn metrics(&self) -> ControllerMetrics {
        self.0.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.0.initial_window().max(FLOOR)
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
