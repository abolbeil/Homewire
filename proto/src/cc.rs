//! Congestion control for one interactive video flow on a home LAN.
//!
//! Loss on Wi-Fi is mostly radio noise, so a loss-halving controller (Cubic,
//! NewReno) starves the stream at 1-2 % loss. This one steers on queueing
//! delay instead and only reacts to loss when it is heavy or persistent.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use quinn::congestion::{Controller, ControllerFactory};

const MIN_PACKETS: u64 = 16;
const MAX_WINDOW: u64 = 8 * 1024 * 1024;
const TARGET_QUEUE: Duration = Duration::from_millis(12);
const HIGH_QUEUE: Duration = Duration::from_millis(30);
const MIN_RTT_WINDOW: Duration = Duration::from_secs(10);
const NOW_WINDOW: Duration = Duration::from_millis(80);
const LOSS_LIMIT: f64 = 0.10;

#[derive(Debug, Clone, Default)]
pub struct LanCcConfig;

impl ControllerFactory for LanCcConfig {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(LanCc::new(now, mtu))
    }
}

#[derive(Debug, Clone)]
pub struct LanCc {
    mtu: u64,
    window: u64,
    slow_start: bool,
    /// Two-bucket sliding minimum so a new, slower path is learned.
    min_cur: Duration,
    min_prev: Duration,
    bucket_start: Instant,
    /// The same over a very short span. Radio jitter delays some packets, a
    /// queue delays all of them, so only the fastest recent one tells.
    now_cur: Duration,
    now_prev: Duration,
    now_start: Instant,
    last_cut: Option<Instant>,
    acked: u64,
    lost: u64,
    epoch_start: Instant,
}

impl LanCc {
    pub fn new(now: Instant, mtu: u16) -> Self {
        let mtu = u64::from(mtu);
        Self {
            mtu,
            window: 64 * mtu,
            slow_start: true,
            min_cur: Duration::MAX,
            min_prev: Duration::MAX,
            bucket_start: now,
            now_cur: Duration::MAX,
            now_prev: Duration::MAX,
            now_start: now,
            last_cut: None,
            acked: 0,
            lost: 0,
            epoch_start: now,
        }
    }

    /// Delay that every recent packet suffered on top of the best case.
    pub fn standing_queue(&self) -> Duration {
        let best = self.min_cur.min(self.min_prev);
        let recent = self.now_cur.min(self.now_prev);
        if recent == Duration::MAX { Duration::ZERO } else { recent.saturating_sub(best) }
    }

    fn floor(&self) -> u64 {
        MIN_PACKETS * self.mtu
    }

    fn cut(&mut self, now: Instant, rtt: Duration, factor: f64) {
        if self
            .last_cut
            .is_some_and(|t| now.saturating_duration_since(t) < rtt.max(Duration::from_millis(5)))
        {
            return;
        }
        self.last_cut = Some(now);
        self.slow_start = false;
        self.window = ((self.window as f64 * factor) as u64).max(self.floor());
    }

    /// Core reaction to an acknowledgement, separate from quinn's types.
    pub fn acked(&mut self, now: Instant, rtt: Duration, bytes: u64, app_limited: bool) {
        if now.saturating_duration_since(self.bucket_start) > MIN_RTT_WINDOW {
            self.min_prev = self.min_cur;
            self.min_cur = rtt;
            self.bucket_start = now;
        }
        self.min_cur = self.min_cur.min(rtt);
        if now.saturating_duration_since(self.now_start) > NOW_WINDOW.max(rtt) {
            self.now_prev = self.now_cur;
            self.now_cur = rtt;
            self.now_start = now;
        }
        self.now_cur = self.now_cur.min(rtt);
        let queue = self.standing_queue();
        self.roll(now, rtt);
        self.acked += bytes;
        if queue > HIGH_QUEUE {
            self.cut(now, rtt, 0.85);
        } else if queue < TARGET_QUEUE && !app_limited {
            if self.slow_start {
                self.window += bytes;
            } else {
                // About 4 packets per round trip.
                self.window += (4 * self.mtu * bytes / self.window).max(1);
            }
            self.window = self.window.min(MAX_WINDOW);
        }
    }

    fn roll(&mut self, now: Instant, rtt: Duration) {
        let len = (rtt * 4).max(Duration::from_millis(100));
        if now.saturating_duration_since(self.epoch_start) > len {
            self.epoch_start = now;
            self.acked = 0;
            self.lost = 0;
        }
    }

    pub fn lost(&mut self, now: Instant, lost: u64, persistent: bool) {
        if persistent {
            self.window = self.floor();
            self.slow_start = true;
            self.min_cur = Duration::MAX;
            self.min_prev = Duration::MAX;
            self.now_cur = Duration::MAX;
            self.now_prev = Duration::MAX;
            return;
        }
        self.lost += lost;
        let total = self.acked + self.lost;
        if total > 40 * self.mtu && self.lost as f64 / total as f64 > LOSS_LIMIT {
            let rtt = self.min_cur.min(self.min_prev).min(Duration::from_millis(100));
            self.cut(now, rtt, 0.7);
        }
    }
}

impl Controller for LanCc {
    fn on_ack(
        &mut self,
        now: Instant,
        _sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.acked(now, rtt.get(), bytes, app_limited);
    }
    fn on_congestion_event(&mut self, now: Instant, _sent: Instant, persistent: bool, lost: u64) {
        self.lost(now, lost, persistent);
    }
    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = u64::from(new_mtu);
        self.window = self.window.max(self.floor());
    }
    fn window(&self) -> u64 {
        self.window
    }
    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }
    fn initial_window(&self) -> u64 {
        64 * self.mtu
    }
    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn grows_when_clear_and_survives_random_loss() {
        let t = Instant::now();
        let mut c = LanCc::new(t, 1400);
        let start = c.window();
        for i in 0..2000u32 {
            let now = t + MS * i;
            c.acked(now, 3 * MS, 14_000, false);
            if i % 5 == 0 {
                c.lost(now, 1400, false); // 2 % loss
            }
        }
        assert!(c.window() > start * 4, "{}", c.window());
    }

    #[test]
    fn shrinks_on_bufferbloat_and_heavy_loss_but_keeps_a_floor() {
        let t = Instant::now();
        let mut c = LanCc::new(t, 1400);
        c.window = 1_000_000;
        c.acked(t, 3 * MS, 1400, false);
        for i in 1..3000u32 {
            c.acked(t + MS * i, 80 * MS, 1400, false);
        }
        assert!(c.window() < 100_000);
        let mut d = LanCc::new(t, 1400);
        d.window = 1_000_000;
        for i in 0..200u32 {
            d.acked(t + MS * i, 3 * MS, 1400, true);
            d.lost(t + MS * i, 1400, false);
        }
        assert!(d.window() < 300_000);
        assert!(d.window() >= d.floor());
    }

    #[test]
    fn jitter_is_not_mistaken_for_a_queue() {
        let t = Instant::now();
        let mut c = LanCc::new(t, 1400);
        for i in 0..3000u32 {
            c.acked(t + MS * i, MS * (10 + i * 7919 % 50), 5600, false);
        }
        assert!(c.standing_queue() < 12 * MS);
        assert!(c.window() > 100 * 1400, "{}", c.window());
    }

    #[test]
    fn app_limited_does_not_inflate() {
        let t = Instant::now();
        let mut c = LanCc::new(t, 1400);
        let w = c.window();
        c.acked(t, MS, 100_000, true);
        assert_eq!(c.window(), w);
    }
}
