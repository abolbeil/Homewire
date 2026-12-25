//! Input injection with SendInput.

use std::sync::Arc;

use homewire_proto::wire::{Button, Scan};
use parking_lot::Mutex;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::Rect;
use crate::platform::Injector;

pub struct SendInputInjector {
    rect: Arc<Mutex<Rect>>,
}

impl SendInputInjector {
    pub fn new(rect: Arc<Mutex<Rect>>) -> Self {
        super::follow_input_desktop();
        Self { rect }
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

    fn mouse(&self, dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
        self.send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        });
    }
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
    }
    fn wheel(&mut self, dx: i16, dy: i16) {
        if dy != 0 {
            self.mouse(0, 0, dy.into(), MOUSEEVENTF_WHEEL);
        }
        if dx != 0 {
            self.mouse(0, 0, dx.into(), MOUSEEVENTF_HWHEEL);
        }
    }
    fn key(&mut self, k: Scan, down: bool) {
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
