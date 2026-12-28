//! State shared by the network, decoder and window threads.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

use homewire_proto::net::Mac;
use homewire_proto::telemetry::{Events, HostTelemetry, Logger, Sample};
use homewire_proto::wire::{
    Button, CursorShape, DesktopStatus, InputEvent, InputMsg, Locks, Pointer, Scan,
};
use parking_lot::Mutex;
use tokio::sync::{mpsc, Notify};

use crate::router::{Action, Router, SwitchKey};

#[derive(Debug)]
pub enum Command {
    Viewport(u16, u16),
    LockTier(Option<u8>),
    NextMonitor,
    ShowDesktop,
    ToggleClipboard,
    Keyframe,
    Reconnect,
    /// Leave now. `true` for the panic hotkey.
    Quit(bool),
}

/// What the window has to be woken for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Frame,
    Cursor,
    Hud,
    Quit,
    Do(ViewCommand),
    /// A viewer shortcut noticed by the keyboard hook.
    Key(Action),
}

/// Changes that concern the window, not the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCommand {
    Fullscreen,
    Overlay,
    Mouse,
    SystemKeys,
    /// Give keyboard and mouse to the other computer.
    Switch,
    TaskManager,
    /// Show or hide the small line with frame rate and delay.
    Speed(bool),
    /// Capture the mouse whenever a game does.
    AutoMouse(bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ViewState {
    pub fullscreen: bool,
    pub overlay: bool,
    pub mouse_captured: bool,
    pub system_keys: bool,
    /// Keyboard and mouse stay on the laptop.
    pub laptop_control: bool,
    pub speed: bool,
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// 0x00RRGGBB, tightly packed.
    pub pixels: Vec<u32>,
}

#[derive(Default)]
struct InputState {
    connected: bool,
    /// The laptop keeps keyboard and mouse.
    paused: bool,
    seq: u64,
    pointer: Option<Pointer>,
    rel: (i64, i64),
    dirty: bool,
    /// The last pointer datagram is repeated, in case it was the lost one.
    repeat: u8,
}

/// Input from the window to the network. Events queue; pointer motion does
/// not: only the newest position is ever sent.
pub struct InputQueue {
    st: Mutex<InputState>,
    tx: mpsc::UnboundedSender<InputMsg>,
    pub notify: Notify,
}

impl InputQueue {
    fn with_pointer(&self, f: impl FnOnce(&mut InputState)) {
        let mut s = self.st.lock();
        if !s.connected || s.paused {
            return;
        }
        f(&mut s);
        s.dirty = true;
        s.repeat = 2;
        drop(s);
        self.notify.notify_one();
    }
    pub fn move_abs(&self, x: u16, y: u16) {
        self.with_pointer(|s| s.pointer = Some(Pointer::Abs { x, y }));
    }
    pub fn move_rel(&self, dx: i64, dy: i64) {
        self.with_pointer(|s| {
            s.rel = (s.rel.0 + dx, s.rel.1 + dy);
            s.pointer = Some(Pointer::Rel {
                x: s.rel.0,
                y: s.rel.1,
            });
        });
    }
    fn event(&self, event: InputEvent) {
        let mut s = self.st.lock();
        if !s.connected || s.paused {
            return;
        }
        s.seq += 1;
        // Clicks and scrolling belong to a place. Keys do not: repeating the
        // place with them would pull the pointer back, which ruins games.
        let placed = matches!(event, InputEvent::Button(..) | InputEvent::Wheel { .. });
        let _ = self.tx.send(InputMsg {
            seq: s.seq,
            pointer: s.pointer.filter(|_| placed),
            event,
        });
    }
    pub fn button(&self, b: Button, down: bool) {
        self.event(InputEvent::Button(b, down));
    }
    pub fn key(&self, k: Scan, down: bool) {
        self.event(InputEvent::Key(k, down));
    }
    pub fn wheel(&self, dx: i16, dy: i16) {
        self.event(InputEvent::Wheel { dx, dy });
    }
    pub fn locks(&self, l: Locks) {
        self.event(InputEvent::Locks(l));
    }
    pub fn release_all(&self) {
        self.event(InputEvent::ReleaseAll);
    }

    /// While paused nothing is sent. Whatever is held is let go of first.
    pub fn set_paused(&self, on: bool) {
        if on {
            self.release_all();
        }
        self.st.lock().paused = on;
    }

    /// Input made while disconnected is discarded, not replayed later.
    pub fn set_connected(&self, on: bool) {
        let mut s = self.st.lock();
        *s = InputState {
            connected: on,
            paused: s.paused,
            ..Default::default()
        };
    }
    /// The pointer datagram to send now, if any.
    pub fn take_pointer(&self, repeat: bool) -> Option<(u64, Pointer)> {
        let mut s = self.st.lock();
        if repeat && !s.dirty && s.repeat > 0 {
            s.repeat -= 1;
        } else if !s.dirty {
            return None;
        }
        s.dirty = false;
        let p = s.pointer?;
        s.seq += 1;
        Some((s.seq, p))
    }
}

#[derive(Default)]
pub struct Counters {
    pub frames: AtomicU64,
    pub dropped: AtomicU64,
    /// Highest frame id received in order on this connection.
    pub received: AtomicU64,
    pub decoded: AtomicU64,
    pub rendered: AtomicU64,
    pub decode_errors: AtomicU64,
    pub decode_us_avg: AtomicU32,
    pub latency_us: AtomicU32,
    pub queue: AtomicU32,
    /// Pictures whose test stamp ran backwards or was unreadable.
    pub stamp_errors: AtomicU64,
    pub stamps: AtomicU64,
}

pub struct CursorState {
    pub shape: Option<Arc<CursorShape>>,
    pub shape_version: u64,
    pub x: u16,
    pub y: u16,
    pub visible: bool,
}

pub type WakeFn = Box<dyn Fn(Wake) + Send + Sync>;

pub struct Shared {
    pub events: Events,
    pub log: Option<Arc<Mutex<Logger>>>,
    pub n: Counters,
    pub input: InputQueue,
    pub sample: Mutex<Sample>,
    pub host: Mutex<HostTelemetry>,
    pub status: Mutex<DesktopStatus>,
    /// Why the host's Windows discards our input, if it does.
    pub blocked: Mutex<Option<String>>,
    pub cursor: Mutex<CursorState>,
    pub picture: Mutex<Option<Picture>>,
    /// Returned picture buffers, so the decoder does not allocate per frame.
    pub spare: Mutex<Vec<Vec<u32>>>,
    pub frame_pending: AtomicBool,
    pub viewport: AtomicU32,
    /// Host clock minus client clock, microseconds.
    pub clock_offset: Mutex<Option<i64>>,
    pub want_key: Notify,
    pub clipboard_on: AtomicBool,
    pub connected: AtomicBool,
    /// Tier chosen by the user, or -1; survives reconnects.
    lock_tier: AtomicI32,
    pub view: Mutex<ViewState>,
    pub router: Mutex<Router>,
    /// What wakes the desktop, as it told us.
    pub macs: Mutex<Vec<Mac>>,
    wake: Mutex<Option<WakeFn>>,
}

impl Shared {
    pub fn new(
        events: Events,
        log: Option<Arc<Mutex<Logger>>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<InputMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let s = Self {
            events,
            log,
            n: Counters::default(),
            input: InputQueue {
                st: Mutex::default(),
                tx,
                notify: Notify::new(),
            },
            sample: Mutex::default(),
            host: Mutex::default(),
            status: Mutex::default(),
            blocked: Mutex::default(),
            cursor: Mutex::new(CursorState {
                shape: None,
                shape_version: 0,
                x: 0,
                y: 0,
                visible: true,
            }),
            picture: Mutex::new(None),
            spare: Mutex::default(),
            frame_pending: AtomicBool::new(false),
            viewport: AtomicU32::new(0),
            clock_offset: Mutex::new(None),
            want_key: Notify::new(),
            clipboard_on: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            lock_tier: AtomicI32::new(-1),
            view: Mutex::default(),
            macs: Mutex::default(),
            router: Mutex::new(Router::new(SwitchKey::default())),
            wake: Mutex::new(None),
        };
        (Arc::new(s), rx)
    }
    pub fn on_wake(&self, f: WakeFn) {
        *self.wake.lock() = Some(f);
    }
    pub fn wake(&self, w: Wake) {
        if w == Wake::Frame && self.frame_pending.swap(true, Relaxed) {
            return; // the window has not caught up with the last one
        }
        if let Some(f) = self.wake.lock().as_ref() {
            f(w);
        }
    }
    pub fn set_lock_tier(&self, t: Option<u8>) {
        self.lock_tier.store(t.map_or(-1, i32::from), Relaxed);
    }
    pub fn get_lock_tier(&self) -> Option<u8> {
        u8::try_from(self.lock_tier.load(Relaxed)).ok()
    }
    pub fn set_viewport(&self, w: u16, h: u16) {
        self.viewport
            .store(u32::from(w) << 16 | u32::from(h), Relaxed);
    }
    pub fn get_viewport(&self) -> (u32, u32) {
        let v = self.viewport.load(Relaxed);
        (v >> 16, v & 0xffff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_is_coalesced_ordered_and_never_replayed() {
        let (s, mut rx) = Shared::new(Events::new(None, false), None);
        s.input.move_abs(1, 1);
        s.input.button(Button::Left, true);
        assert!(rx.try_recv().is_err(), "not connected: discarded");
        s.input.set_connected(true);
        s.input.move_rel(3, 4);
        s.input.move_rel(2, -1);
        let (a, p) = s.input.take_pointer(false).unwrap();
        assert_eq!(p, Pointer::Rel { x: 5, y: 3 });
        assert!(s.input.take_pointer(false).is_none());
        assert!(s.input.take_pointer(true).is_some());
        assert!(s.input.take_pointer(true).is_some());
        assert!(s.input.take_pointer(true).is_none());
        s.input.button(Button::Left, true);
        let m = rx.try_recv().unwrap();
        assert!(m.seq > a);
        assert_eq!(m.pointer, Some(p));
        while rx.try_recv().is_ok() {}
        s.input.set_paused(true);
        assert_eq!(rx.try_recv().unwrap().event, InputEvent::ReleaseAll);
        s.input.button(Button::Left, false);
        s.input.move_rel(5, 5);
        s.input.set_connected(true);
        s.input.button(Button::Left, true);
        assert!(rx.try_recv().is_err(), "paused survives a reconnect");
        s.input.set_paused(false);
        s.input.set_connected(true);
        s.input.move_rel(1, 0);
        assert_eq!(s.input.take_pointer(false).unwrap().1, Pointer::Rel { x: 1, y: 0 });
    }
}
