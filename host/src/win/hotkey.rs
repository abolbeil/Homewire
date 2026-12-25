//! The host's own kill switch: Ctrl+Alt+Shift+F12, also when no window of this
//! program has the focus.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_F12,
};
use windows::core::w;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetMessageW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY,
};

/// Runs `f` each time the hotkey is pressed, until the process ends.
/// Returns false when another program owns the combination.
pub fn on_kill_switch(f: impl Fn() + Send + 'static) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // SAFETY: a hidden message-only window and a plain message loop, both on
        // this thread.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("homewire kill switch"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .ok();
            let m = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
            let ok = RegisterHotKey(window, 1, m, u32::from(VK_F12.0)).is_ok();
            let _ = tx.send(ok);
            if !ok {
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_HOTKEY {
                    f();
                }
            }
        }
    });
    rx.recv().unwrap_or(false)
}
