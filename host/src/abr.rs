//! Quality control: which tier (size, frame rate) and bitrate to use.
//!
//! Two independent limits exist. The network limit shows up as queueing delay
//! and skipped frames; the laptop's CPU limit shows up as decode time and
//! decode queue. Either can push quality down; both must be clear to go up.
//!
//! They need different cures. Fewer pixels save bandwidth but not CPU: the
//! laptop has to enlarge the picture again, which measurably costs more than
//! decoding the full size (`hwnet decode-bench`). So a slow network walks down
//! the tiers, while a busy CPU only ever lowers the frame rate.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tier {
    pub name: &'static str,
    /// Size relative to the best size, percent.
    pub scale: u32,
    pub fps: u32,
    pub max_kbps: u32,
    pub min_kbps: u32,
}

pub const TIERS: [Tier; 6] = [
    Tier { name: "100% 60fps", scale: 100, fps: 60, max_kbps: 30_000, min_kbps: 9_000 },
    Tier { name: "100% 40fps", scale: 100, fps: 40, max_kbps: 20_000, min_kbps: 6_000 },
    Tier { name: "100% 24fps", scale: 100, fps: 24, max_kbps: 12_000, min_kbps: 4_000 },
    Tier { name: "75% 24fps", scale: 75, fps: 24, max_kbps: 8_000, min_kbps: 2_500 },
    Tier { name: "50% 24fps", scale: 50, fps: 24, max_kbps: 4_000, min_kbps: 1_200 },
    Tier { name: "50% 12fps", scale: 50, fps: 12, max_kbps: 2_000, min_kbps: 400 },
];

/// The first tiers differ only in frame rate.
const FULL_SIZE_TIERS: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_fps: u32,
    pub max_kbps: u32,
    pub max_height: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_fps: 60,
            max_kbps: 30_000,
            max_height: 1080,
        }
    }
}

/// How the output size follows from the desktop size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub max_height: u32,
    /// Percent.
    pub scale: u32,
}

impl Shape {
    /// The desktop fitted into the client's window and the height cap, never
    /// enlarged, then scaled by the tier. Always even.
    pub fn size(&self, native: (u32, u32), viewport: (u32, u32)) -> (u32, u32) {
        let (nw, nh) = (f64::from(native.0.max(2)), f64::from(native.1.max(2)));
        let mut s: f64 = 1.0;
        if viewport.0 >= 64 && viewport.1 >= 64 {
            s = s.min(f64::from(viewport.0) / nw).min(f64::from(viewport.1) / nh);
        }
        s = s.min(f64::from(self.max_height) / nh);
        // Hardware encoders reject anything wider than 4096.
        s = s.min(4096.0 / nw);
        s *= f64::from(self.scale) / 100.0;
        let even = |v: f64| ((v * s).round() as u32 & !1).max(64);
        (even(nw), even(nh))
    }
}

/// Measurements for one 250 ms step.
#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    /// Delay that all recent packets had on top of the best case.
    pub queue_ms: f32,
    /// Share of due frames that were skipped because of backlog, 0..1.
    pub skipped: f32,
    pub sent_kbps: f32,
    /// Pictures the encoder left out to stay within its bitrate.
    pub withheld: u32,
    /// Frames encoded in this step; 0 means the desktop is idle.
    pub frames: u32,
    pub decode_ms: f32,
    pub decode_queue: u8,
    /// Client CPU as a share of all its cores, 0..1.
    pub cpu: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shift {
    pub from: u8,
    pub to: u8,
    pub reason: &'static str,
}

#[derive(Clone, Debug)]
pub struct Abr {
    limits: Limits,
    tier: u8,
    kbps: u32,
    lock: Option<u8>,
    bad_net: u32,
    bad_cpu: u32,
    good: u32,
    hold: u32,
    since_up: u32,
    /// Frame rate halved for the laptop's sake.
    half_rate: bool,
    /// Steps left before trouble counts again: a queue built up by the old
    /// setting needs a moment to drain, and must not cost a second tier.
    settle: u32,
}

const STEPS_PER_SEC: u32 = 4;
const MIN_HOLD: u32 = 6 * STEPS_PER_SEC;
const MAX_HOLD: u32 = 60 * STEPS_PER_SEC;

impl Abr {
    pub fn new(limits: Limits) -> Self {
        let mut a = Self {
            limits,
            tier: 1,
            kbps: 0,
            lock: None,
            bad_net: 0,
            bad_cpu: 0,
            good: 0,
            hold: MIN_HOLD,
            since_up: u32::MAX,
            half_rate: false,
            settle: 0,
        };
        a.kbps = a.cap() * 2 / 3;
        a
    }

    fn cap(&self) -> u32 {
        TIERS[self.tier as usize].max_kbps.min(self.limits.max_kbps)
    }
    fn floor(&self) -> u32 {
        TIERS[self.tier as usize].min_kbps.min(self.cap())
    }
    pub fn tier(&self) -> u8 {
        self.tier
    }
    pub fn kbps(&self) -> u32 {
        self.kbps
    }
    pub fn fps(&self) -> u32 {
        let f = TIERS[self.tier as usize].fps.min(self.limits.max_fps);
        if self.half_rate { (f / 2).max(8) } else { f.max(1) }
    }
    pub fn label(&self) -> String {
        format!("{}% {}fps", TIERS[self.tier as usize].scale, self.fps())
    }

    pub fn shape(&self) -> Shape {
        Shape {
            max_height: self.limits.max_height,
            scale: TIERS[self.tier as usize].scale,
        }
    }

    pub fn set_lock(&mut self, lock: Option<u8>) -> Option<Shift> {
        self.lock = lock.map(|t| t.min(TIERS.len() as u8 - 1));
        let to = self.lock?;
        self.half_rate = false;
        (to != self.tier).then(|| self.shift(to, "locked by the user"))
    }

    fn shift(&mut self, to: u8, reason: &'static str) -> Shift {
        let from = self.tier;
        self.tier = to;
        self.kbps = self.kbps.clamp(self.floor(), self.cap());
        self.bad_net = 0;
        self.bad_cpu = 0;
        self.good = 0;
        self.settle = STEPS_PER_SEC;
        Shift { from, to, reason }
    }

    /// The client moved to another link: what failed on the old one says
    /// nothing about this one, so upgrades may be tried soon again.
    pub fn link_changed(&mut self) {
        self.hold = MIN_HOLD;
        self.good = 0;
        self.since_up = u32::MAX;
    }

    pub fn step(&mut self, i: &Input) -> Option<Shift> {
        self.since_up = self.since_up.saturating_add(1);
        if i.frames == 0 && i.skipped == 0.0 && i.withheld == 0 {
            // Idle desktop: nothing was learned.
            return None;
        }
        let queue_ms = i.queue_ms;
        let net_bad = i.skipped > 0.15 || queue_ms > 35.0;
        let interval = 1000.0 / self.fps() as f32;
        let cpu_bad = i.decode_ms > 0.7 * interval || i.decode_queue >= 3 || i.cpu > 0.85;

        let mut starved = false;
        if net_bad {
            // While the link is full, what got through is its capacity.
            let capacity = (i.sent_kbps * 0.9) as u32;
            starved = capacity < self.floor();
            self.kbps = (self.kbps * 4 / 5).min(capacity).max(self.floor());
        } else if queue_ms < 15.0 && (i.sent_kbps > self.kbps as f32 * 0.6 || i.withheld > 0) {
            // Low traffic normally means the content needs no more. Not when
            // the encoder is leaving pictures out: then it is starving.
            self.kbps = (self.kbps + self.kbps / 16 + 50).min(self.cap());
        }
        let at_floor = starved || self.kbps <= self.floor();
        // Trouble comes in bursts, so one good moment only takes back part.
        let count = |old: u32, bad: bool| if bad { (old + 2).min(12) } else { old.saturating_sub(1) };
        self.settle = self.settle.saturating_sub(1);
        if self.settle == 0 {
            self.bad_net = count(self.bad_net, net_bad && at_floor);
            self.bad_cpu = count(self.bad_cpu, cpu_bad);
        }
        self.good = if net_bad || cpu_bad { 0 } else { self.good + 1 };

        if self.lock.is_some() {
            return None;
        }
        let last = TIERS.len() as u8 - 1;
        let net = self.bad_net >= 6 && self.tier < last;
        let cpu = self.bad_cpu >= 8 && (self.tier < FULL_SIZE_TIERS - 1 || !self.half_rate);
        if net || cpu {
            // An upgrade that failed quickly makes the next try wait longer.
            self.hold = if self.since_up < MIN_HOLD * 2 {
                (self.hold * 2).min(MAX_HOLD)
            } else {
                MIN_HOLD
            };
            if net {
                return Some(self.shift(self.tier + 1, "network is slow"));
            }
            if self.tier < FULL_SIZE_TIERS - 1 {
                return Some(self.shift(self.tier + 1, "laptop CPU is busy"));
            }
            self.half_rate = true;
            return Some(self.shift(self.tier, "laptop CPU is busy, frame rate halved"));
        }
        if self.good >= self.hold && queue_ms < 15.0 {
            // Would the laptop keep up after the step?
            let fits = |fps: u32, pixels: f32| {
                let more = pixels * fps as f32 / self.fps() as f32;
                i.decode_ms * pixels * fps as f32 / 1000.0 < 0.5 && i.cpu * more < 0.65
            };
            let cur = TIERS[self.tier as usize];
            if self.half_rate {
                if fits(cur.fps.min(self.limits.max_fps), 1.0) {
                    self.since_up = 0;
                    self.half_rate = false;
                    return Some(self.shift(self.tier, "headroom available"));
                }
            } else if self.tier > 0 {
                let up = TIERS[self.tier as usize - 1];
                let pixels = (up.scale * up.scale) as f32 / (cur.scale * cur.scale) as f32;
                if fits(up.fps.min(self.limits.max_fps), pixels) {
                    self.since_up = 0;
                    return Some(self.shift(self.tier - 1, "headroom available"));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fine() -> Input {
        Input {
            queue_ms: 1.0,
            sent_kbps: 1e6,
            frames: 10,
            decode_ms: 3.0,
            cpu: 0.1,
            ..Default::default()
        }
    }
    fn run(a: &mut Abr, i: Input, n: u32) -> Vec<Shift> {
        (0..n).filter_map(|_| a.step(&i)).collect()
    }

    #[test]
    fn climbs_to_the_top_when_everything_is_fine() {
        let mut a = Abr::new(Limits::default());
        run(&mut a, fine(), 400);
        assert_eq!(a.tier(), 0);
        assert_eq!(a.kbps(), 30_000);
    }

    #[test]
    fn slow_network_reaches_the_bottom_and_recovers() {
        let mut a = Abr::new(Limits::default());
        let bad = Input { skipped: 0.8, sent_kbps: 100.0, ..fine() };
        run(&mut a, bad, 200);
        assert_eq!(a.tier(), 5);
        assert_eq!(a.kbps(), 400);
        run(&mut a, fine(), 2000);
        assert_eq!(a.tier(), 0);
    }

    #[test]
    fn a_busy_cpu_is_named_as_the_reason() {
        let mut a = Abr::new(Limits::default());
        let s = run(&mut a, Input { decode_ms: 30.0, ..fine() }, 5);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].reason, "laptop CPU is busy");
    }

    #[test]
    fn a_very_slow_laptop_keeps_full_size_at_half_rate_and_recovers() {
        let mut a = Abr::new(Limits::default());
        run(&mut a, Input { decode_ms: 45.0, cpu: 0.9, ..fine() }, 400);
        assert_eq!((a.tier(), a.fps()), (2, 12));
        assert_eq!(a.label(), "100% 12fps");
        run(&mut a, fine(), 4000);
        assert_eq!((a.tier(), a.fps()), (0, 60));
    }

    #[test]
    fn does_not_oscillate_when_the_next_tier_is_too_heavy() {
        // 11 ms per frame: fine at 24 fps, 44 % at 40, 66 % at 60.
        let mut a = Abr::new(Limits::default());
        let s = run(&mut a, Input { decode_ms: 11.0, ..fine() }, 4000);
        assert!(s.is_empty(), "{s:?}");
        assert_eq!(a.tier(), 1);
    }

    #[test]
    fn failed_upgrades_back_off() {
        let mut a = Abr::new(Limits::default());
        let mut shifts = 0;
        for _ in 0..4 * 600 {
            let i = if a.tier() == 0 { Input { skipped: 0.9, ..fine() } } else { fine() };
            shifts += usize::from(a.step(&i).is_some());
        }
        assert!(shifts < 40, "{shifts} shifts in ten minutes");
    }

    #[test]
    fn a_link_that_is_bad_every_other_moment_still_lowers_quality() {
        let mut a = Abr::new(Limits::default());
        for n in 0..80 {
            let skipped = if n % 2 == 0 { 0.4 } else { 0.0 };
            a.step(&Input { skipped, sent_kbps: 2_400.0, ..fine() });
        }
        assert!(a.kbps() < 3_500, "{}", a.kbps());
        assert!(a.tier() >= 3);
    }

    #[test]
    fn a_starving_encoder_gets_more_bitrate() {
        // Tier 3 at its floor; the encoder drops pictures, so little is sent.
        let mut a = Abr::new(Limits::default());
        a.set_lock(Some(3));
        run(&mut a, Input { skipped: 0.9, sent_kbps: 100.0, ..fine() }, 50);
        assert_eq!(a.kbps(), 2_500);
        run(&mut a, Input { sent_kbps: 1_100.0, withheld: 4, frames: 1, ..fine() }, 40);
        assert_eq!(a.kbps(), 8_000);
    }

    #[test]
    fn lock_wins() {
        let mut a = Abr::new(Limits::default());
        assert!(a.set_lock(Some(4)).is_some());
        assert!(run(&mut a, fine(), 1000).is_empty());
        assert_eq!(a.tier(), 4);
        a.set_lock(None);
        assert!(!run(&mut a, fine(), 1000).is_empty());
    }

    #[test]
    fn sizes_are_even_and_fit() {
        let mut a = Abr::new(Limits::default());
        a.set_lock(Some(0));
        assert_eq!(a.shape().size((1920, 1080), (1920, 1080)), (1920, 1080));
        assert_eq!(a.shape().size((3840, 2160), (0, 0)), (1920, 1080));
        assert_eq!(a.shape().size((1280, 720), (1920, 1080)), (1280, 720));
        let (w, h) = a.shape().size((3440, 1440), (1366, 768));
        assert!(w <= 1366 && h <= 768 && w % 2 == 0 && h % 2 == 0);
        a.set_lock(Some(3));
        assert_eq!(a.shape().size((1920, 1080), (0, 0)), (1440, 810));
    }

    #[test]
    fn idle_desktop_changes_nothing() {
        let mut a = Abr::new(Limits::default());
        let k = a.kbps();
        assert!(run(&mut a, Input::default(), 1000).is_empty());
        assert_eq!(a.kbps(), k);
    }
}
