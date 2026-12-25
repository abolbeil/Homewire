//! Text clipboard access, polled for changes.

use crate::wire::MAX_CLIPBOARD;

pub trait Clip: Send {
    /// New text since the last call, excluding text that `set` placed there.
    fn take_change(&mut self) -> Option<String>;
    fn set(&mut self, text: &str);
}

pub struct SystemClip {
    inner: arboard::Clipboard,
    last: String,
    #[cfg(windows)]
    seq: u32,
}

impl SystemClip {
    /// What is on the clipboard now is remembered but never sent: only things
    /// copied while sharing is on may leave the machine.
    pub fn open() -> Option<Self> {
        let mut inner = arboard::Clipboard::new().ok()?;
        let last = inner.get_text().unwrap_or_default();
        Some(Self {
            inner,
            last,
            #[cfg(windows)]
            seq: sequence(),
        })
    }
}

#[cfg(windows)]
fn sequence() -> u32 {
    // SAFETY: no arguments, no preconditions.
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

impl Clip for SystemClip {
    fn take_change(&mut self) -> Option<String> {
        #[cfg(windows)]
        {
            let s = sequence();
            if s == self.seq {
                return None;
            }
            self.seq = s;
        }
        let t = self.inner.get_text().ok()?;
        if t == self.last || t.is_empty() {
            return None;
        }
        self.last.clone_from(&t);
        (t.len() <= MAX_CLIPBOARD).then_some(t)
    }
    fn set(&mut self, text: &str) {
        if text != self.last && self.inner.set_text(text).is_ok() {
            self.last = text.to_string();
        }
    }
}
