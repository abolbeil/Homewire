//! Windows only: while the viewer has the focus and controls the desktop,
//! takes every key before the laptop's Windows can act on it: Win, Alt+Tab,
//! Alt+F4, Ctrl+Shift+Esc and all others. Ctrl+Alt+Del is handled by Windows
//! itself and cannot be taken by any program.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use homewire_proto::wire::Scan;
use parking_lot::Mutex;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
};
use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC_EX};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, KillTimer, SetTimer, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_UP, MSG, WH_KEYBOARD_LL,
    WM_QUIT, WM_TIMER,
};

use crate::router::{lock_key, Action, SwitchKey, SCROLL};
use crate::shared::{Shared, Wake};

/// True while keys belong to the desktop whenever the viewer is in front.
pub static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The viewer window. Asked at every key whether it is in front, because
/// messages about gaining and losing the focus can be missed.
pub static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The state and the keys whose press was taken.
static TARGET: Mutex<Option<(Arc<Shared>, HashSet<Scan>)>> = Mutex::new(None);

pub struct SystemKeys {
    thread: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl SystemKeys {
    pub fn start(shared: Arc<Shared>) -> Self {
        let events = shared.events.clone();
        *TARGET.lock() = Some((shared, HashSet::new()));
        let thread = Arc::new(AtomicU32::new(0));
        let id = thread.clone();
        let join = std::thread::Builder::new()
            .name("system-keys".into())
            .spawn(move || {
                // SAFETY: plain Win32 message loop; the hook is removed on the
                // thread that installed it before the thread ends.
                unsafe {
                    // Windows waits for the answer to every key, and gives up
                    // on programs that are late.
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                    let module = GetModuleHandleW(None).unwrap_or_default();
                    let mut hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module.into()), 0) {
                        Ok(h) => h,
                        Err(e) => {
                            events.push("input", format!("Windows shortcuts stay on this laptop: {e}"));
                            return;
                        }
                    };
                    id.store(GetCurrentThreadId(), Relaxed);
                    // Ctrl+Alt+Del, Win+L and UAC questions switch to a screen
                    // of Windows' own. Keys let go of there are never reported.
                    let timer = SetTimer(None, 0, 150, None);
                    let mut away = false;
                    let mut asked = false;
                    let mut fresh = Instant::now();
                    let mut m = MSG::default();
                    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                        if m.message == WM_TIMER {
                            let now = elsewhere();
                            if now && !away {
                                asked = let_go();
                            } else if !now && away && asked {
                                tell(Action::CtrlAltDel);
                            }
                            away = now;
                            // Windows removes a hook that was late once too
                            // often, without a word. A new one also comes
                            // before those of programs started since.
                            if fresh.elapsed() > Duration::from_secs(2) && nothing_held() {
                                fresh = Instant::now();
                                if let Ok(h) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module.into()), 0) {
                                    let _ = UnhookWindowsHookEx(hook);
                                    hook = h;
                                }
                            }
                        }
                        DispatchMessageW(&m);
                    }
                    let _ = KillTimer(None, timer);
                    let _ = UnhookWindowsHookEx(hook);
                }
            })
            .expect("cannot start the keyboard thread");
        Self {
            thread,
            join: Some(join),
        }
    }
}

impl Drop for SystemKeys {
    fn drop(&mut self) {
        let mut id = self.thread.load(Relaxed);
        for _ in 0..100 {
            if id != 0 || self.join.as_ref().is_none_or(JoinHandle::is_finished) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            id = self.thread.load(Relaxed);
        }
        if id != 0 {
            // SAFETY: posting to a thread id has no memory preconditions.
            let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        *TARGET.lock() = None;
    }
}

/// Whether this laptop shows a screen no program can see.
fn elsewhere() -> bool {
    // SAFETY: no pointers involved; the handle is closed at once.
    unsafe {
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(d) => {
                let _ = CloseDesktop(d);
                false
            }
            Err(_) => true,
        }
    }
}

fn nothing_held() -> bool {
    TARGET.lock().as_ref().is_none_or(|(_, held)| held.is_empty())
}

fn tell(a: Action) {
    if let Some((shared, _)) = TARGET.lock().as_ref() {
        shared.wake(Wake::Key(a));
    }
}

/// Forgets all keys. Answers whether Ctrl and Alt were among them.
fn let_go() -> bool {
    let mut asked = false;
    if let Some((shared, held)) = TARGET.lock().as_mut() {
        held.clear();
        let mut r = shared.router.lock();
        asked = r.ctrl_alt();
        r.forget();
        drop(r);
        shared.input.release_all();
        shared.events.push("input", "Windows took the keyboard for a moment; all keys released");
    }
    asked
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points at this structure.
        let k = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if take(k) {
            return LRESULT(1);
        }
    }
    // SAFETY: forwards the arguments unchanged.
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// The hook's way of naming keys, turned into ours.
fn scan_of(code: u32, extended: bool) -> Scan {
    let code = code as u8;
    Scan {
        code,
        // Windows marks the right Shift as extended here; keyboards do not.
        ext: extended && code != 0x36,
    }
}

/// Returns true when Windows must not see the key.
fn take(k: &KBDLLHOOKSTRUCT) -> bool {
    let mut g = TARGET.lock();
    let Some((shared, held)) = g.as_mut() else {
        return false;
    };
    let up = k.flags.contains(LLKHF_UP);
    // SAFETY: no preconditions.
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    let active = ACTIVE.load(Relaxed) && front == WINDOW.load(Relaxed);
    // AltGr arrives with an invented left Ctrl, which the desktop's own
    // keyboard layout will invent again.
    if k.scanCode >= 0x200 {
        return active;
    }
    let s = if k.scanCode == 0 {
        // Remapping tools and touch keyboards may leave the scancode out.
        // SAFETY: no preconditions.
        let m = unsafe { MapVirtualKeyW(k.vkCode, MAPVK_VK_TO_VSC_EX) };
        if m == 0 {
            return false;
        }
        scan_of(m & 0xff, m & 0xe000 == 0xe000)
    } else {
        scan_of(k.scanCode, k.flags.contains(LLKHF_EXTENDED))
    };
    // The laptop keeps its own lock keys, so that the lights on the keyboard
    // are right; the window tells the desktop to follow.
    if lock_key(s) && !(s == SCROLL && shared.router.lock().switch == SwitchKey::ScrollLock) {
        return false;
    }
    if up {
        // Pressed before we took over: Windows must see the release.
        if !held.remove(&s) {
            return false;
        }
    } else if active {
        held.insert(s);
    } else {
        return false;
    }
    let v = shared.router.lock().key(s, !up, Instant::now());
    if v.forward {
        shared.input.key(s, !up);
    }
    if let Some(a) = v.action {
        shared.wake(Wake::Key(a));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn right_shift_is_not_extended() {
        assert_eq!(scan_of(0x36, true), Scan { code: 0x36, ext: false });
        assert_eq!(scan_of(0x1d, true), Scan { code: 0x1d, ext: true });
        assert_eq!(scan_of(0x45, true), Scan { code: 0x45, ext: true });
    }
}
