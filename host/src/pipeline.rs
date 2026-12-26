//! The capture/encode thread.
//!
//! Frames are dropped *before* encoding, never after: when the client has not
//! confirmed recent frames, the next picture is simply not taken. The video
//! stream therefore never contains a reference to a frame that was discarded.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use homewire_proto::now_us;
use homewire_proto::telemetry::Events;
use homewire_proto::wire::{DesktopStatus, FrameHeader};
use parking_lot::{Condvar, Mutex};
use tokio::sync::{mpsc, watch};

use crate::abr::Shape;
use crate::platform::{Acquire, Backend, EncodeParams, Platform};

pub struct OutFrame {
    pub header: FrameHeader,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub shape: Shape,
    /// The client's window.
    pub viewport: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
    pub tier: u8,
}

struct Ctl {
    sink: Option<(u64, mpsc::Sender<OutFrame>)>,
    target: Target,
    monitor: usize,
    key: bool,
    stop: bool,
    idle_since: Instant,
}

#[derive(Default)]
pub struct Counters {
    pub captured: AtomicU64,
    pub encoded: AtomicU64,
    pub skipped: AtomicU64,
    /// Encode calls that produced nothing.
    pub withheld: AtomicU64,
    pub encode_us: AtomicU64,
    pub restarts: AtomicU32,
    pub last_sent: AtomicU64,
    pub acked: AtomicU64,
    pub max_in_flight: AtomicU32,
    pub client_queue: AtomicU32,
}

struct Shared {
    ctl: Mutex<Ctl>,
    wake: Condvar,
    n: Counters,
    names: Mutex<(String, String)>,
    status: watch::Sender<DesktopStatus>,
    running: AtomicBool,
}

pub struct Pipeline {
    s: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

/// Extra encodes after the picture stops changing, so text sharpens up.
const SETTLE_FRAMES: u32 = 12;
const RELEASE_AFTER: Duration = Duration::from_secs(20);

impl Pipeline {
    pub fn start(platform: Arc<dyn Platform>, monitor: usize, events: Events) -> Self {
        let s = Arc::new(Shared {
            ctl: Mutex::new(Ctl {
                sink: None,
                target: Target {
                    shape: Shape { max_height: 1080, scale: 100 },
                    viewport: (0, 0),
                    fps: 30,
                    kbps: 5000,
                    tier: 1,
                },
                monitor,
                key: true,
                stop: false,
                idle_since: Instant::now(),
            }),
            wake: Condvar::new(),
            n: Counters {
                max_in_flight: AtomicU32::new(3),
                ..Default::default()
            },
            names: Mutex::default(),
            status: watch::Sender::new(DesktopStatus::Normal),
            running: AtomicBool::new(true),
        });
        let t = s.clone();
        let join = std::thread::Builder::new()
            .name("video".into())
            .spawn(move || {
                run(&t, platform.as_ref(), &events);
                t.running.store(false, Relaxed);
            })
            .expect("cannot start the video thread");
        Self {
            s,
            join: Some(join),
        }
    }

    /// Starts sending to a new connection, beginning with a keyframe.
    pub fn attach(&self, conn: u64) -> mpsc::Receiver<OutFrame> {
        let (tx, rx) = mpsc::channel(16);
        let mut c = self.s.ctl.lock();
        c.sink = Some((conn, tx));
        c.key = true;
        self.s.n.acked.store(self.s.n.last_sent.load(Relaxed), Relaxed);
        self.s.n.client_queue.store(0, Relaxed);
        self.s.wake.notify_all();
        rx
    }
    /// Ignored if a newer connection has taken over.
    pub fn detach(&self, conn: u64) {
        let mut c = self.s.ctl.lock();
        if c.sink.as_ref().is_some_and(|(id, _)| *id == conn) {
            c.sink = None;
            c.idle_since = Instant::now();
        }
    }
    pub fn set_target(&self, t: Target) {
        self.s.ctl.lock().target = t;
    }
    pub fn request_key(&self) {
        let mut c = self.s.ctl.lock();
        c.key = true;
        // The client cannot use what is on its way, so stop waiting for it.
        // Otherwise a client that is stuck on a gap would never get the
        // keyframe that frees it.
        self.s.n.acked.store(self.s.n.last_sent.load(Relaxed), Relaxed);
        drop(c);
        self.s.wake.notify_all();
    }
    pub fn next_monitor(&self, count: usize) -> usize {
        let mut c = self.s.ctl.lock();
        c.monitor = (c.monitor + 1) % count.max(1);
        c.key = true;
        c.monitor
    }
    pub fn monitor(&self) -> usize {
        self.s.ctl.lock().monitor
    }
    pub fn ack(&self, received: u64, queue: u8) {
        let sent = self.s.n.last_sent.load(Relaxed);
        self.s.n.acked.fetch_max(received.min(sent), Relaxed);
        self.s.n.client_queue.store(u32::from(queue), Relaxed);
        self.s.wake.notify_all();
    }
    pub fn in_flight(&self) -> u32 {
        in_flight(&self.s.n)
    }
    pub fn counters(&self) -> &Counters {
        &self.s.n
    }
    pub fn names(&self) -> (String, String) {
        self.s.names.lock().clone()
    }
    pub fn status(&self) -> watch::Receiver<DesktopStatus> {
        self.s.status.subscribe()
    }
    pub fn running(&self) -> bool {
        self.s.running.load(Relaxed)
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.s.ctl.lock().stop = true;
        self.s.wake.notify_all();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn in_flight(n: &Counters) -> u32 {
    n.last_sent
        .load(Relaxed)
        .saturating_sub(n.acked.load(Relaxed)) as u32
}

struct Open {
    be: Box<dyn Backend>,
    monitor: usize,
}

fn run(s: &Shared, platform: &dyn Platform, events: &Events) {
    let mut open: Option<Open> = None;
    let mut skip_gpu = false;
    let mut encode_errors = 0u32;
    let mut due = Instant::now();
    let mut settle = 0u32;
    let mut open_failures = 0u32;
    // Kept across failures so a keyframe request is not lost.
    let mut want_key = true;
    let mut awake = false;

    loop {
        // Wait for someone to send to.
        let (sink, target, monitor) = {
            let mut c = s.ctl.lock();
            loop {
                if c.stop {
                    return;
                }
                if c.sink.is_some() {
                    if !awake {
                        awake = true;
                        platform.keep_awake(true);
                    }
                    break;
                }
                if awake {
                    awake = false;
                    platform.keep_awake(false);
                }
                if open.is_some() && c.idle_since.elapsed() > RELEASE_AFTER {
                    open = None; // give the GPU back while nobody watches
                }
                s.wake.wait_for(&mut c, Duration::from_secs(1));
            }
            want_key |= std::mem::take(&mut c.key);
            let Some(sink) = c.sink.clone() else { continue };
            (sink, c.target, c.monitor)
        };

        let interval = Duration::from_secs(1) / target.fps.max(1);
        let now = Instant::now();
        if due > now {
            let mut c = s.ctl.lock();
            if !c.key && !c.stop {
                // Acks also wake this; the loop just comes back and waits on.
                s.wake.wait_for(&mut c, due - now);
            }
            if !c.key && due > Instant::now() {
                continue;
            }
        }

        let n = &s.n;
        if in_flight(n) >= n.max_in_flight.load(Relaxed) || n.client_queue.load(Relaxed) >= 4 {
            n.skipped.fetch_add(1, Relaxed);
            due = Instant::now() + interval / 2;
            continue;
        }
        due = (due + interval).max(Instant::now());

        // Open or reopen the capture.
        if open.as_ref().is_none_or(|o| o.monitor != monitor) {
            open = None;
            match platform.open(monitor, skip_gpu) {
                Ok(be) => {
                    let names = (be.capture_name(), be.encoder_name());
                    events.push("capture", format!("{} -> {}", names.0, names.1));
                    *s.names.lock() = names;
                    open = Some(Open { be, monitor });
                    open_failures = 0;
                    want_key = true;
                    set_status(s, DesktopStatus::Normal);
                }
                Err(e) => {
                    open_failures += 1;
                    if open_failures == 1 {
                        events.push("capture", format!("cannot read the desktop: {e:#}"));
                    }
                    if platform.hidden() {
                        set_status(s, DesktopStatus::SecureDesktop);
                    } else if open_failures >= 4 {
                        // Shorter gaps are ordinary mode switches.
                        set_status(s, DesktopStatus::CaptureLost);
                    }
                    if open_failures == 40 && monitor != 0 {
                        s.ctl.lock().monitor = 0; // that monitor was unplugged
                    }
                    due = Instant::now() + Duration::from_millis(250);
                    continue;
                }
            }
        }
        let Some(o) = open.as_mut() else { continue };

        // With a keyframe owed, do not wait for the desktop to change.
        let wait = if want_key { Duration::from_millis(5) } else { interval.min(Duration::from_millis(50)) };
        let capture_us;
        match o.be.acquire(wait) {
            Ok(Acquire::Changed) => {
                capture_us = now_us();
                n.captured.fetch_add(1, Relaxed);
                settle = SETTLE_FRAMES;
            }
            Ok(Acquire::Unchanged) => {
                if !want_key && settle == 0 {
                    continue;
                }
                settle = settle.saturating_sub(1);
                capture_us = now_us();
            }
            Ok(Acquire::Lost(why)) => {
                events.push("capture", format!("desktop unavailable: {why:?}"));
                n.restarts.fetch_add(1, Relaxed);
                if why != DesktopStatus::Normal {
                    set_status(s, why);
                }
                open = None;
                due = Instant::now() + Duration::from_millis(50);
                continue;
            }
            Err(e) => {
                events.push("capture", format!("capture failed: {e:#}"));
                n.restarts.fetch_add(1, Relaxed);
                open = None;
                due = Instant::now() + Duration::from_millis(250);
                continue;
            }
        }

        // From the real desktop size, known only now that capture is open.
        let (width, height) = target.shape.size(o.be.native_size(), target.viewport);
        let started = now_us();
        let params = EncodeParams {
            width,
            height,
            fps: target.fps,
            kbps: target.kbps,
            key: want_key,
            capture_us,
        };
        match o.be.encode(&params) {
            Ok(packets) => {
                encode_errors = 0;
                let us = now_us() - started;
                if packets.is_empty() {
                    n.withheld.fetch_add(1, Relaxed);
                }
                for p in packets {
                    want_key &= !p.key;
                    n.encoded.fetch_add(1, Relaxed);
                    n.encode_us.fetch_add(us, Relaxed);
                    let id = n.last_sent.load(Relaxed) + 1;
                    let f = OutFrame {
                        header: FrameHeader {
                            id,
                            key: p.key,
                            width: p.width as u16,
                            height: p.height as u16,
                            tier: target.tier,
                            capture_us: p.capture_us,
                            encode_us: us as u32,
                        },
                        data: p.data,
                    };
                    // Same lock as `attach`, so a new connection never sees
                    // the tail of the previous one counted as its own.
                    let c = s.ctl.lock();
                    if c.sink.as_ref().is_none_or(|(i, _)| *i != sink.0) {
                        want_key = true;
                        break;
                    }
                    n.last_sent.store(id, Relaxed);
                    if sink.1.try_send(f).is_err() {
                        // Cannot happen while in-flight is bounded, except
                        // during teardown; a gap needs a keyframe.
                        want_key = true;
                    }
                }
            }
            Err(e) => {
                encode_errors += 1;
                events.push("encoder", format!("failed: {e:#}"));
                open = None;
                n.restarts.fetch_add(1, Relaxed);
                if encode_errors >= 3 && !skip_gpu {
                    skip_gpu = true;
                    events.push("encoder", "switching to the CPU encoder");
                }
                due = Instant::now() + Duration::from_millis(100);
            }
        }
    }
}

fn set_status(s: &Shared, st: DesktopStatus) {
    s.status.send_if_modified(|v| std::mem::replace(v, st) != st);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soft::TestPlatform;

    fn recv(rx: &mut mpsc::Receiver<OutFrame>, ms: u64) -> Option<OutFrame> {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            match rx.try_recv() {
                Ok(f) => return Some(f),
                Err(_) if Instant::now() > end => return None,
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }
    fn small(p: &Pipeline) {
        p.set_target(Target { shape: Shape { max_height: 1080, scale: 100 }, viewport: (320, 180), fps: 60, kbps: 1000, tier: 0 });
    }

    #[test]
    fn stops_encoding_without_acks_and_resumes_with_them() {
        let p = Pipeline::start(Arc::new(TestPlatform::new(320, 180)), 0, Events::new(None, false));
        small(&p);
        let mut rx = p.attach(1);
        let first = recv(&mut rx, 3000).unwrap();
        assert!(first.header.key);
        let mut last = first.header.id;
        while let Some(f) = recv(&mut rx, 300) {
            assert_eq!(f.header.id, last + 1);
            last = f.header.id;
        }
        assert_eq!(last - first.header.id + 1, 3);
        assert!(p.counters().skipped.load(Relaxed) > 0);
        // A stuck client must still get a keyframe.
        p.request_key();
        let f = recv(&mut rx, 1000).expect("keyframe despite unconfirmed frames");
        assert!(f.header.key);
        last = f.header.id;
        while let Some(f) = recv(&mut rx, 300) {
            last = f.header.id;
        }
        p.ack(last, 0);
        let f = recv(&mut rx, 1000).unwrap();
        assert!(!f.header.key, "no keyframe is needed after a skip");
        assert_eq!(f.header.id, last + 1);
    }

    #[test]
    fn reattach_starts_with_a_keyframe_and_old_detach_is_harmless() {
        let p = Pipeline::start(Arc::new(TestPlatform::new(320, 180)), 0, Events::new(None, false));
        small(&p);
        let mut a = p.attach(1);
        recv(&mut a, 3000).unwrap();
        let mut b = p.attach(2);
        p.detach(1);
        assert!(recv(&mut b, 1000).unwrap().header.key);
    }

    #[test]
    fn survives_failed_opens_and_a_lost_desktop() {
        let t = TestPlatform::new(320, 180);
        t.fail_opens.store(2, Relaxed);
        let p = Pipeline::start(Arc::new(t.clone()), 0, Events::new(None, false));
        small(&p);
        let mut rx = p.attach(1);
        let f = recv(&mut rx, 3000).unwrap();
        p.ack(f.header.id, 0);
        t.lose_once.store(true, Relaxed);
        let mut keys = 0;
        for _ in 0..30 {
            let f = recv(&mut rx, 1000).unwrap();
            p.ack(f.header.id, 0);
            keys += u32::from(f.header.key);
        }
        assert_eq!(keys, 1);
        assert_eq!(p.counters().restarts.load(Relaxed), 1);
        assert_eq!(*p.status().borrow(), DesktopStatus::Normal);
    }
}
