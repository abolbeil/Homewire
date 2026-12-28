//! Applies client input on one thread, in order, and guarantees that nothing
//! stays pressed when the client goes away.

use std::collections::HashSet;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use homewire_proto::wire::{Button, InputEvent, InputMsg, Pointer, Scan};

use crate::platform::Injector;

/// With keys held, this much silence releases them.
const DEAD_MAN: Duration = Duration::from_millis(1500);

enum Cmd {
    Attach(u64),
    Detach(u64),
    Heartbeat(u64),
    Move(u64, u64, Pointer),
    Event(u64, InputMsg),
}

/// Drops stale pointer updates and turns running totals into deltas.
#[derive(Default)]
struct Tracker {
    seq: u64,
    rel: (i64, i64),
}

impl Tracker {
    fn apply(&mut self, seq: u64, p: Pointer, out: &mut dyn Injector) {
        if seq <= self.seq {
            return;
        }
        self.seq = seq;
        match p {
            Pointer::Abs { x, y } => out.move_abs(x, y),
            Pointer::Rel { x, y } => {
                let clamp = |v: i64| v.clamp(-20_000, 20_000) as i32;
                let d = (clamp(x.wrapping_sub(self.rel.0)), clamp(y.wrapping_sub(self.rel.1)));
                self.rel = (x, y);
                if d != (0, 0) {
                    out.move_rel(d.0, d.1);
                }
            }
        }
    }
}

struct Worker {
    out: Box<dyn Injector>,
    conn: u64,
    tracker: Tracker,
    buttons: HashSet<Button>,
    keys: HashSet<Scan>,
    last_heard: Instant,
}

impl Worker {
    fn release_all(&mut self) {
        for k in self.keys.drain().collect::<Vec<_>>() {
            self.out.key(k, false);
        }
        for b in self.buttons.drain().collect::<Vec<_>>() {
            self.out.button(b, false);
        }
    }

    fn handle(&mut self, c: Cmd) {
        let id = match &c {
            Cmd::Attach(i) | Cmd::Detach(i) | Cmd::Heartbeat(i) => *i,
            Cmd::Move(i, ..) | Cmd::Event(i, _) => *i,
        };
        if let Cmd::Attach(_) = c {
            self.release_all();
            self.conn = id;
            self.tracker = Tracker::default();
            self.last_heard = Instant::now();
            return;
        }
        if id != self.conn {
            return; // left over from a replaced connection
        }
        self.last_heard = Instant::now();
        match c {
            Cmd::Attach(_) | Cmd::Heartbeat(_) => {}
            Cmd::Detach(_) => {
                self.release_all();
                self.conn = 0;
            }
            Cmd::Move(_, seq, p) => self.tracker.apply(seq, p, self.out.as_mut()),
            Cmd::Event(_, m) => {
                // Laptops before 0.5.0 repeat the last place with every key.
                let placed = matches!(m.event, InputEvent::Button(..) | InputEvent::Wheel { .. });
                if let Some(p) = m.pointer.filter(|p| placed || matches!(p, Pointer::Rel { .. })) {
                    self.tracker.apply(m.seq, p, self.out.as_mut());
                }
                match m.event {
                    InputEvent::Button(b, down) => {
                        // A release without a press would click things the user
                        // is holding locally.
                        let known = if down { self.buttons.insert(b) } else { self.buttons.remove(&b) };
                        if known {
                            self.out.button(b, down);
                        }
                    }
                    InputEvent::Wheel { dx, dy } => self.out.wheel(dx, dy),
                    InputEvent::Key(k, down) => {
                        // Repeated presses pass: that is keyboard auto-repeat.
                        let known = if down {
                            self.keys.insert(k);
                            true
                        } else {
                            self.keys.remove(&k)
                        };
                        if known {
                            self.out.key(k, down);
                        }
                    }
                    InputEvent::Locks(l) => self.out.locks(l),
                    InputEvent::ReleaseAll => self.release_all(),
                }
            }
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Cmd>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(c) => self.handle(c),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let holding = !(self.keys.is_empty() && self.buttons.is_empty());
            if holding && self.last_heard.elapsed() > DEAD_MAN {
                self.release_all();
            }
        }
        self.release_all();
    }
}

pub struct InputSink {
    tx: Option<mpsc::Sender<Cmd>>,
    join: Option<JoinHandle<()>>,
}

impl InputSink {
    pub fn start(out: Box<dyn Injector>) -> Self {
        let (tx, rx) = mpsc::channel();
        let w = Worker {
            out,
            conn: 0,
            tracker: Tracker::default(),
            buttons: HashSet::new(),
            keys: HashSet::new(),
            last_heard: Instant::now(),
        };
        let join = std::thread::Builder::new()
            .name("input".into())
            .spawn(move || w.run(rx))
            .expect("cannot start the input thread");
        Self {
            tx: Some(tx),
            join: Some(join),
        }
    }
    fn send(&self, c: Cmd) {
        if let Some(t) = &self.tx {
            let _ = t.send(c);
        }
    }
    pub fn attach(&self, conn: u64) {
        self.send(Cmd::Attach(conn));
    }
    pub fn detach(&self, conn: u64) {
        self.send(Cmd::Detach(conn));
    }
    pub fn heartbeat(&self, conn: u64) {
        self.send(Cmd::Heartbeat(conn));
    }
    pub fn pointer(&self, conn: u64, seq: u64, p: Pointer) {
        self.send(Cmd::Move(conn, seq, p));
    }
    pub fn event(&self, conn: u64, m: InputMsg) {
        self.send(Cmd::Event(conn, m));
    }
}

impl Drop for InputSink {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soft::{Injected, RecordingInjector};

    const A: Scan = Scan { code: 0x1e, ext: false };
    fn ev(seq: u64, pointer: Option<Pointer>, event: InputEvent) -> InputMsg {
        InputMsg { seq, pointer, event }
    }

    #[test]
    fn lost_relative_motion_is_healed_and_old_datagrams_ignored() {
        let r = RecordingInjector::default();
        let s = InputSink::start(Box::new(r.clone()));
        s.attach(1);
        s.pointer(1, 1, Pointer::Rel { x: 5, y: 0 });
        s.pointer(1, 3, Pointer::Rel { x: 30, y: -2 }); // 2 was lost
        s.pointer(1, 2, Pointer::Rel { x: 10, y: 0 }); // arrives late
        drop(s);
        assert_eq!(r.take(), vec![Injected::Rel(5, 0), Injected::Rel(25, -2)]);
    }

    #[test]
    fn click_lands_at_its_own_position() {
        let r = RecordingInjector::default();
        let s = InputSink::start(Box::new(r.clone()));
        s.attach(1);
        s.event(1, ev(7, Some(Pointer::Abs { x: 9, y: 8 }), InputEvent::Button(Button::Left, true)));
        s.pointer(1, 6, Pointer::Abs { x: 1, y: 1 });
        s.event(1, ev(8, None, InputEvent::Button(Button::Left, false)));
        drop(s);
        assert_eq!(
            r.take(),
            vec![
                Injected::Abs(9, 8),
                Injected::Button(Button::Left, true),
                Injected::Button(Button::Left, false)
            ]
        );
    }

    #[test]
    fn keys_leave_the_pointer_alone() {
        let r = RecordingInjector::default();
        let s = InputSink::start(Box::new(r.clone()));
        s.attach(1);
        s.pointer(1, 1, Pointer::Abs { x: 9, y: 8 });
        s.event(1, ev(2, Some(Pointer::Abs { x: 9, y: 8 }), InputEvent::Key(A, true)));
        s.event(1, ev(3, Some(Pointer::Abs { x: 9, y: 8 }), InputEvent::Locks(Default::default())));
        drop(s);
        let moves = r.take().into_iter().filter(|i| matches!(i, Injected::Abs(..))).count();
        assert_eq!(moves, 1);
    }

    #[test]
    fn detach_releases_and_stale_connections_are_ignored() {
        let r = RecordingInjector::default();
        let s = InputSink::start(Box::new(r.clone()));
        s.attach(1);
        s.event(1, ev(1, None, InputEvent::Key(A, true)));
        s.attach(2);
        s.event(1, ev(2, None, InputEvent::Key(A, true)));
        s.event(2, ev(1, None, InputEvent::Key(A, false))); // never pressed on 2
        s.detach(1); // must not disturb 2
        s.event(2, ev(2, None, InputEvent::Button(Button::Right, true)));
        s.detach(2);
        drop(s);
        assert_eq!(
            r.take(),
            vec![
                Injected::Key(A, true),
                Injected::Key(A, false),
                Injected::Button(Button::Right, true),
                Injected::Button(Button::Right, false)
            ]
        );
    }

    #[test]
    fn silence_releases_held_keys() {
        let r = RecordingInjector::default();
        let s = InputSink::start(Box::new(r.clone()));
        s.attach(1);
        s.event(1, ev(1, None, InputEvent::Key(A, true)));
        std::thread::sleep(DEAD_MAN + Duration::from_millis(600));
        assert_eq!(r.take(), vec![Injected::Key(A, true), Injected::Key(A, false)]);
        drop(s);
    }
}
