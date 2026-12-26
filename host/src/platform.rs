//! What the portable server needs from an operating system.

use std::time::Duration;

use anyhow::Result;
use homewire_proto::wire::{Button, CursorShape, DesktopStatus, Locks, Scan};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub key: bool,
    pub capture_us: u64,
}

/// Frame rate every encoder is told, whatever is really sent.
pub const NOMINAL_FPS: u32 = 60;

impl EncodeParams {
    /// Encoders share out their bitrate per frame. At fewer frames per second
    /// than they were told, each frame may be that much larger. Adjusting this
    /// avoids restarting the encoder for a new frame rate, which would force a
    /// keyframe just when the link is struggling.
    pub fn nominal_kbps(&self) -> u32 {
        self.kbps * NOMINAL_FPS / self.fps.clamp(1, NOMINAL_FPS)
    }
}

/// One encoded picture (Annex B H.264).
pub struct Packet {
    pub data: Vec<u8>,
    pub key: bool,
    pub width: u32,
    pub height: u32,
    pub capture_us: u64,
}

pub enum Acquire {
    Changed,
    Unchanged,
    /// The desktop cannot be read now; the backend must be reopened.
    Lost(DesktopStatus),
}

/// Capture plus encoder. Lives and dies on the pipeline thread, because the
/// Windows objects behind it are bound to a thread.
pub trait Backend {
    fn capture_name(&self) -> String;
    fn encoder_name(&self) -> String;
    fn native_size(&self) -> (u32, u32);
    /// Waits up to `timeout` for a new picture and keeps it.
    fn acquire(&mut self, timeout: Duration) -> Result<Acquire>;
    /// Encodes the most recently kept picture. May return nothing while a
    /// hardware encoder fills its pipeline, or several packets afterwards.
    fn encode(&mut self, p: &EncodeParams) -> Result<Vec<Packet>>;
}

pub trait Injector: Send {
    fn move_abs(&mut self, x: u16, y: u16);
    fn move_rel(&mut self, dx: i32, dy: i32);
    fn button(&mut self, b: Button, down: bool);
    fn wheel(&mut self, dx: i16, dy: i16);
    fn key(&mut self, k: Scan, down: bool);
    /// Brings Caps Lock, Num Lock and Scroll Lock into this state.
    fn locks(&mut self, _want: Locks) {}
}

#[derive(Default)]
pub struct CursorUpdate {
    pub shape: Option<CursorShape>,
    /// Position on the captured monitor (0..=65535) and visibility.
    pub pos: Option<(u16, u16, bool)>,
}

pub trait CursorSource: Send {
    fn poll(&mut self) -> CursorUpdate;
}

pub trait Platform: Send + Sync + 'static {
    /// `skip_gpu` is set after the GPU path failed repeatedly.
    fn open(&self, monitor: usize, skip_gpu: bool) -> Result<Box<dyn Backend>>;
    /// True while the system shows a screen this process may not see.
    fn hidden(&self) -> bool {
        false
    }
    /// Called on the video thread when a laptop starts or stops watching.
    fn keep_awake(&self, _on: bool) {}
    /// Why input from this process is being ignored right now, if it is.
    fn input_blocked(&self) -> Option<String> {
        None
    }
    /// Minimises all windows.
    fn show_desktop(&self) {}
    fn monitor_count(&self) -> usize;
    fn injector(&self) -> Box<dyn Injector>;
    fn cursor(&self) -> Box<dyn CursorSource>;
    fn clipboard(&self) -> Option<Box<dyn homewire_proto::clip::Clip>>;
}
