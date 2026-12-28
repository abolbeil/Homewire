//! Decides for every key whether it goes to the desktop, stays on the laptop
//! or controls the viewer. The window and the Windows keyboard hook both ask
//! here, so they can never disagree.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use homewire_proto::wire::Scan;
use serde::{Deserialize, Serialize};

/// How to switch between controlling the desktop and the laptop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwitchKey {
    /// Ctrl+Alt+Enter: on every keyboard, hardly used by programs, and nobody
    /// presses it by accident.
    #[default]
    Chord,
    RightCtrl,
    ScrollLock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Control moves to the other computer.
    Switch,
    Quit,
    Fullscreen,
    Overlay,
    Mouse,
    Clipboard,
    NextMonitor,
    Refresh,
    Reconnect,
    SystemKeys,
    /// 0 to 5, or automatic.
    Tier(Option<u8>),
    TaskManager,
    ShowDesktop,
    /// The small line with frame rate and delay.
    Speed,
    /// The user pressed Ctrl+Alt+Del, which only this laptop can answer.
    CtrlAltDel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Send this key to the desktop.
    pub forward: bool,
    pub action: Option<Action>,
}

const fn k(code: u8) -> Scan {
    Scan { code, ext: false }
}
const fn e(code: u8) -> Scan {
    Scan { code, ext: true }
}
const L_CTRL: Scan = k(0x1d);
const R_CTRL: Scan = e(0x1d);
pub const SCROLL: Scan = k(0x46);
pub const CAPS: Scan = k(0x3a);
pub const NUM: Scan = e(0x45);

pub fn lock_key(s: Scan) -> bool {
    [CAPS, NUM, SCROLL].contains(&s)
}

const ENTER: Scan = k(0x1c);
const END: Scan = e(0x4f);
const HOME: Scan = e(0x47);

/// Keys Ctrl+Shift+Esc, which opens Task Manager.
pub const TASK_MANAGER: [Scan; 3] = [L_CTRL, k(0x2a), k(0x01)];

/// A press this short, with nothing else pressed, is a tap.
const TAP: Duration = Duration::from_millis(350);

pub struct Router {
    pub switch: SwitchKey,
    /// False while the laptop keeps keyboard and mouse.
    desktop: bool,
    down: HashSet<Scan>,
    /// Pressed as part of a viewer shortcut; the release stays here too.
    eaten: HashSet<Scan>,
    /// The switch key that is down with nothing else so far.
    lone: Option<(Scan, Instant)>,
}

impl Router {
    pub fn new(switch: SwitchKey) -> Self {
        Self {
            switch,
            desktop: true,
            down: HashSet::new(),
            eaten: HashSet::new(),
            lone: None,
        }
    }

    pub fn desktop(&self) -> bool {
        self.desktop
    }
    pub fn set_desktop(&mut self, on: bool) {
        self.desktop = on;
    }

    /// The window lost or gained the focus: releases may have been missed.
    pub fn forget(&mut self) {
        self.down.clear();
        self.eaten.clear();
        self.lone = None;
    }

    pub fn ctrl_alt(&self) -> bool {
        let held = |a: Scan, b: Scan| self.down.contains(&a) || self.down.contains(&b);
        held(L_CTRL, R_CTRL) && held(k(0x38), e(0x38))
    }

    pub fn key(&mut self, s: Scan, pressed: bool, now: Instant) -> Verdict {
        let mut v = Verdict { forward: self.desktop, action: None };
        if pressed {
            let repeat = !self.down.insert(s);
            if self.eaten.contains(&s) {
                v.forward = false;
                return v;
            }
            if repeat {
                return v;
            }
            let lone = self.switch == SwitchKey::RightCtrl && s == R_CTRL && self.down.len() == 1;
            self.lone = lone.then_some((s, now));
            v.action = if s == SCROLL && self.switch == SwitchKey::ScrollLock {
                Some(Action::Switch)
            } else {
                self.shortcut(s)
            };
            if v.action.is_some() {
                self.eaten.insert(s);
                v.forward = false;
            }
            return v;
        }
        self.down.remove(&s);
        if self.eaten.remove(&s) {
            v.forward = false;
            return v;
        }
        if self.lone.take().is_some_and(|(l, since)| l == s && now.saturating_duration_since(since) <= TAP) {
            v.action = Some(Action::Switch);
        }
        v
    }

    fn shortcut(&self, s: Scan) -> Option<Action> {
        let held = |a: Scan, b: Scan| self.down.contains(&a) || self.down.contains(&b);
        if !self.ctrl_alt() {
            return None;
        }
        if s == ENTER && self.switch == SwitchKey::Chord {
            return Some(Action::Switch);
        }
        if s == END {
            // Ctrl+Alt+Del itself always belongs to the laptop's Windows.
            return self.desktop.then_some(Action::TaskManager);
        }
        if s == HOME {
            return self.desktop.then_some(Action::ShowDesktop);
        }
        if !held(k(0x2a), k(0x36)) || s.ext {
            return None;
        }
        Some(match s.code {
            0x10 => Action::Quit,
            0x21 => Action::Fullscreen,
            0x23 => Action::Overlay,
            0x1f => Action::Speed,
            0x32 => Action::Mouse,
            0x2e => Action::Clipboard,
            0x31 => Action::NextMonitor,
            0x25 => Action::Refresh,
            0x13 => Action::Reconnect,
            0x22 => Action::SystemKeys,
            0x0b => Action::Tier(None),
            c @ 0x02..=0x07 => Action::Tier(Some(c - 0x02)),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Scan = k(0x1e);

    struct T(Router, Instant);
    impl T {
        fn new(s: SwitchKey) -> Self {
            Self(Router::new(s), Instant::now())
        }
        fn at(&mut self, ms: u64, s: Scan, down: bool) -> Verdict {
            self.1 += Duration::from_millis(ms);
            self.0.key(s, down, self.1)
        }
        fn tap(&mut self, gap: u64, s: Scan) -> Option<Action> {
            let a = self.at(gap, s, true).action;
            a.or(self.at(60, s, false).action)
        }
    }

    /// Ctrl+Alt+Enter, pressed and let go.
    fn chord(t: &mut T) -> Verdict {
        t.at(300, L_CTRL, true);
        t.at(20, k(0x38), true);
        let v = t.at(20, ENTER, true);
        assert!(!t.at(20, ENTER, true).forward, "nor its repeat");
        assert!(!t.at(20, ENTER, false).forward);
        t.at(20, k(0x38), false);
        t.at(20, L_CTRL, false);
        v
    }

    #[test]
    fn the_chord_switches_and_ordinary_use_does_not() {
        let mut t = T::new(SwitchKey::Chord);
        assert_eq!(chord(&mut t), Verdict { forward: false, action: Some(Action::Switch) });
        for s in [L_CTRL, L_CTRL, R_CTRL, ENTER] {
            assert_eq!(t.tap(50, s), None);
        }
        t.at(50, L_CTRL, true);
        assert_eq!(t.tap(20, ENTER), None, "Ctrl+Enter belongs to the desktop");
        t.at(20, L_CTRL, false);
        t.at(50, k(0x38), true);
        assert_eq!(t.tap(20, ENTER), None, "so does Alt+Enter");
    }

    #[test]
    fn other_switch_keys() {
        let mut t = T::new(SwitchKey::RightCtrl);
        assert_eq!(t.tap(0, R_CTRL), Some(Action::Switch));
        assert_eq!(t.tap(50, L_CTRL), None);
        t.at(50, R_CTRL, true);
        t.at(50, A, true);
        t.at(50, A, false);
        assert_eq!(t.at(20, R_CTRL, false).action, None);
        let mut t = T::new(SwitchKey::ScrollLock);
        let v = t.at(0, SCROLL, true);
        assert_eq!((v.forward, v.action), (false, Some(Action::Switch)));
        assert!(!t.at(20, SCROLL, false).forward);
    }

    #[test]
    fn nothing_is_forwarded_while_the_laptop_has_control() {
        let mut t = T::new(SwitchKey::Chord);
        assert!(t.at(0, A, true).forward);
        t.0.set_desktop(false);
        assert!(!t.at(10, A, false).forward);
        assert!(!t.at(10, A, true).forward);
        t.at(10, A, false);
        assert_eq!(chord(&mut t).action, Some(Action::Switch), "the way back works");
    }

    #[test]
    fn viewer_shortcuts_never_reach_the_desktop() {
        let mut t = T::new(SwitchKey::Chord);
        t.at(0, L_CTRL, true);
        t.at(5, k(0x38), true);
        let v = t.at(5, END, true);
        assert_eq!((v.forward, v.action), (false, Some(Action::TaskManager)));
        assert!(!t.at(5, END, false).forward);
        assert_eq!(t.tap(5, HOME), Some(Action::ShowDesktop));
        t.at(5, k(0x2a), true);
        let v = t.at(5, k(0x10), true);
        assert_eq!((v.forward, v.action), (false, Some(Action::Quit)));
        assert!(!t.at(5, k(0x10), true).forward, "nor its repeat");
        assert!(!t.at(5, k(0x10), false).forward);
        assert_eq!(t.at(5, k(0x04), true).action, Some(Action::Tier(Some(2))));
        assert!(t.at(5, A, true).forward);
    }
}
