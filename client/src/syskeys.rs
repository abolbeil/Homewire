//! Windows only: forwards the key combinations Windows would otherwise act on
//! itself (Win, Alt+Tab, Alt+Esc, Ctrl+Esc, Alt+F4, Print Screen) while the
//! viewer has the focus. Ctrl+Alt+Del cannot be taken by any program.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;

use homewire_proto::wire::Scan;
use parking_lot::Mutex;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_F4, VK_LWIN, VK_MENU, VK_RWIN, VK_SNAPSHOT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG,
    WH_KEYBOARD_LL, WM_QUIT,
};

use crate::shared::Shared;

/// True while the viewer window is focused and key capture is on.
pub static ACTIVE: AtomicBool = AtomicBool::new(false);
static TARGET: Mutex<Option<(Arc<Shared>, HashSet<u32>)>> = Mutex::new(None);

pub struct SystemKeys {
    thread: Arc<AtomicU32>,
    join: Option<JoinHandle<()>>,
}

impl SystemKeys {
    pub fn start(shared: Arc<Shared>) -> Self {
        *TARGET.lock() = Some((shared, HashSet::new()));
        let thread = Arc::new(AtomicU32::new(0));
        let id = thread.clone();
        let join = std::thread::Builder::new()
            .name("system-keys".into())
            .spawn(move || {
                // SAFETY: plain Win32 message loop; the hook is removed on the
                // thread that installed it before the thread ends.
                unsafe {
                    let module = GetModuleHandleW(None).unwrap_or_default();
                    let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module.into()), 0) else {
                        return;
                    };
                    id.store(GetCurrentThreadId(), Relaxed);
                    let mut m = MSG::default();
                    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                        DispatchMessageW(&m);
                    }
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

fn pressed(vk: u16) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points at this structure.
        let k = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if !k.flags.contains(LLKHF_INJECTED) && take(k) {
            return LRESULT(1);
        }
    }
    // SAFETY: forwards the arguments unchanged.
    unsafe { CallNextHookEx(None, code, w, l) }
}

fn take(k: &KBDLLHOOKSTRUCT) -> bool {
    let mut g = TARGET.lock();
    let Some((shared, held)) = g.as_mut() else {
        return false;
    };
    let up = k.flags.contains(LLKHF_UP);
    let vk = k.vkCode as u16;
    let scan = Scan {
        code: k.scanCode as u8,
        ext: k.flags.contains(LLKHF_EXTENDED),
    };
    if up {
        // Swallow a release only if the press was swallowed.
        if held.remove(&k.vkCode) {
            shared.input.key(scan, false);
            return true;
        }
        return false;
    }
    let alt = pressed(VK_MENU.0);
    let system = vk == VK_LWIN.0
        || vk == VK_RWIN.0
        || vk == VK_SNAPSHOT.0
        || (alt && (vk == VK_TAB.0 || vk == VK_ESCAPE.0 || vk == VK_F4.0))
        || (vk == VK_ESCAPE.0 && pressed(VK_CONTROL.0));
    if !system || !ACTIVE.load(Relaxed) {
        return false;
    }
    held.insert(k.vkCode);
    shared.input.key(scan, true);
    true
}
