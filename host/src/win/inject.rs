//! Input injection with SendInput.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use homewire_proto::wire::{Button, Locks, Scan};
use parking_lot::Mutex;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::Rect;
use crate::platform::Injector;

pub struct SendInputInjector {
    rect: Arc<Mutex<Rect>>,
    refused: Arc<AtomicBool>,
    /// Clicks in a row that Windows did not register.
    lost: u32,
    keys: HashSet<Scan>,
    /// The state the last change should have led to, when Windows did not
    /// confirm it. Then only changes are passed on, as a keyboard would.
    assumed: Option<Locks>,
}

impl SendInputInjector {
    pub fn new(rect: Arc<Mutex<Rect>>, refused: Arc<AtomicBool>) -> Self {
        super::follow_input_desktop();
        Self { rect, refused, lost: 0, keys: HashSet::new(), assumed: None }
    }

    fn send(&self, i: INPUT) {
        let size = std::mem::size_of::<INPUT>() as i32;
        // SAFETY: one live, initialised INPUT of the stated size.
        unsafe {
            if SendInput(&[i], size) == 0 && super::follow_input_desktop() {
                // The desktop may have changed since the last event.
                SendInput(&[i], size);
            }
        }
    }

    /// Ctrl, Alt, Shift or Windows held here although the laptop does not hold
    /// it turns every click into something else. Lets go of them.
    fn free_modifiers(&self) {
        for (vk, scan, ext) in [
            (VK_LCONTROL, 0x1d, false),
            (VK_RCONTROL, 0x1d, true),
            (VK_LMENU, 0x38, false),
            (VK_RMENU, 0x38, true),
            (VK_LSHIFT, 0x2a, false),
            (VK_RSHIFT, 0x36, false),
            (VK_LWIN, 0x5b, true),
            (VK_RWIN, 0x5c, true),
        ] {
            // AltGr holds an invented left Ctrl as well.
            let ours = self.keys.contains(&Scan { code: scan, ext })
                || (vk == VK_LCONTROL && self.keys.contains(&Scan { code: 0x38, ext: true }));
            if down(vk) && !ours {
                let e = if ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
                self.send(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT { wVk: vk, wScan: scan.into(), dwFlags: KEYEVENTF_KEYUP | e, time: 0, dwExtraInfo: 0 },
                    },
                });
            }
        }
    }

    /// Windows reports success even when it throws input away, so look
    /// whether the button really went down.
    fn verify(&mut self, b: Button) {
        // With swapped buttons, left arrives as right.
        let arrived = || match b {
            Button::Left | Button::Right => down(VK_LBUTTON) || down(VK_RBUTTON),
            Button::Middle => down(VK_MBUTTON),
            Button::X1 => down(VK_XBUTTON1),
            Button::X2 => down(VK_XBUTTON2),
        };
        let since = Instant::now();
        while !arrived() {
            if since.elapsed() > Duration::from_millis(25) {
                self.lost += 1;
                // Once can be chance.
                if self.lost >= 2 {
                    self.refused.store(true, Relaxed);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.lost = 0;
        self.refused.store(false, Relaxed);
    }

    fn mouse(&self, dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
        self.send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        });
    }
}

/// Whether Windows considers the key or button held right now.
fn down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetAsyncKeyState(vk.0.into()) < 0 }
}

/// Windows shows a thread the key state as of its last message. A new thread
/// starts with the present one.
fn lock_state() -> Option<Locks> {
    std::thread::spawn(|| {
        // SAFETY: no preconditions.
        let on = |vk: VIRTUAL_KEY| unsafe { GetKeyState(vk.0.into()) } & 1 != 0;
        Locks { caps: on(VK_CAPITAL), num: on(VK_NUMLOCK), scroll: on(VK_SCROLL) }
    })
    .join()
    .ok()
}

/// Pixel to the 0..=65535 scale SendInput wants, over the virtual desktop.
fn normal(p: i32, origin: i32, len: i32) -> i32 {
    let n = i64::from((len - 1).max(1));
    (((i64::from(p - origin)) * 65535 + n / 2) / n) as i32
}

/// Windows ignores the virtual key when a scancode is given; Wine needs it.
fn vk_for(scan: u32) -> VIRTUAL_KEY {
    // SAFETY: no preconditions.
    VIRTUAL_KEY(unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) } as u16)
}

impl Injector for SendInputInjector {
    fn move_abs(&mut self, x: u16, y: u16) {
        let r = *self.rect.lock();
        let at = |v: u16, o: i32, len: i32| {
            o + ((i64::from(v) * i64::from((len - 1).max(0)) + 32767) / 65535) as i32
        };
        let (px, py) = (at(x, r.x, r.w), at(y, r.y, r.h));
        // SAFETY: no preconditions.
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        self.mouse(
            normal(px, vx, vw),
            normal(py, vy, vh),
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        );
    }
    fn move_rel(&mut self, dx: i32, dy: i32) {
        self.mouse(dx, dy, 0, MOUSEEVENTF_MOVE);
    }
    fn button(&mut self, b: Button, down: bool) {
        if down {
            self.free_modifiers();
        }
        let (flags, data) = match (b, down) {
            (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (Button::X1, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 1),
            (Button::X2, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 2),
        };
        self.mouse(0, 0, data, flags);
        if down {
            self.verify(b);
        }
    }
    fn wheel(&mut self, dx: i16, dy: i16) {
        if dy != 0 {
            self.mouse(0, 0, dy.into(), MOUSEEVENTF_WHEEL);
        }
        if dx != 0 {
            self.mouse(0, 0, dx.into(), MOUSEEVENTF_HWHEEL);
        }
    }
    fn locks(&mut self, want: Locks) {
        if self.refused.load(Relaxed) || super::front_window().is_some_and(|w| w.1) {
            return; // it would be thrown away; the laptop asks again soon
        }
        let Some(seen) = lock_state() else { return };
        let have = self.assumed.unwrap_or(seen);
        if have == want {
            if seen == want {
                self.assumed = None;
            }
            return;
        }
        for (differs, vk, scan, flags) in [
            (have.caps != want.caps, VK_CAPITAL, 0x3a, KEYBD_EVENT_FLAGS(0)),
            (have.num != want.num, VK_NUMLOCK, 0x45, KEYEVENTF_EXTENDEDKEY),
            (have.scroll != want.scroll, VK_SCROLL, 0x46, KEYBD_EVENT_FLAGS(0)),
        ] {
            for up in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
                if differs {
                    self.send(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags | up, time: 0, dwExtraInfo: 0 },
                        },
                    });
                }
            }
        }
        std::thread::sleep(Duration::from_millis(15));
        // Without this, a wrong answer would make the lights blink for ever.
        self.assumed = (lock_state() != Some(want)).then_some(want);
    }
    fn key(&mut self, k: Scan, down: bool) {
        if down {
            self.keys.insert(k);
        } else {
            self.keys.remove(&k);
        }
        let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
        // Pause is an E1 sequence on the wire, which SendInput cannot express
        // as a scancode; Num Lock shares its code without a prefix.
        let (vk, scan, flags) = match (k.code, k.ext) {
            (0x45, false) => (VK_PAUSE, 0, up),
            (0x45, true) => (VK_NUMLOCK, 0x45, up | KEYEVENTF_SCANCODE),
            (c, false) => (vk_for(c.into()), c.into(), up | KEYEVENTF_SCANCODE),
            (c, true) => (vk_for(0xe000 | u32::from(c)), c.into(), up | KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY),
        };
        self.send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::normal;
    #[test]
    fn corners_map_to_corners() {
        assert_eq!(normal(0, 0, 1920), 0);
        assert_eq!(normal(1919, 0, 1920), 65535);
        assert_eq!(normal(-1920, -1920, 3840), 0);
        assert_eq!(normal(1919, -1920, 3840), 65535);
    }
}
