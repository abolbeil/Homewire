//! Windows implementation of capture, encoding and input.

mod cursor;
mod dxgi;
mod gdi;
pub mod hotkey;
mod inject;
mod mf;

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use homewire_proto::clip::{Clip, SystemClip};
use parking_lot::Mutex;
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK,
};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

use crate::platform::{Acquire, Backend, CursorSource, EncodeParams, Injector, Platform};
use crate::soft::SoftBackend;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
    }
}

#[derive(Clone, Debug)]
pub struct Monitor {
    /// `\\.\DISPLAY1`, the name DXGI uses as well.
    pub device: String,
    pub rect: Rect,
    pub primary: bool,
}

/// Monitors with the primary first, then left to right.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut i = MONITORINFOEXW::default();
        i.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `out` is the Vec passed below and outlives the enumeration;
        // MONITORINFOEXW starts with the MONITORINFO the API expects.
        unsafe {
            let v = &mut *(out.0 as *mut Vec<Monitor>);
            if GetMonitorInfoW(m, std::ptr::from_mut(&mut i).cast::<MONITORINFO>()).as_bool() {
                v.push(Monitor {
                    device: wide(&i.szDevice),
                    rect: i.monitorInfo.rcMonitor.into(),
                    primary: i.monitorInfo.dwFlags & 1 != 0,
                });
            }
        }
        true.into()
    }
    let mut v: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only runs during this call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(std::ptr::from_mut(&mut v) as isize));
    }
    v.sort_by_key(|m| (!m.primary, m.rect.x, m.rect.y));
    v
}

fn wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

/// Physical pixels everywhere; without this, scaled displays are captured
/// cropped and clicks land in the wrong place.
pub fn become_dpi_aware() {
    // SAFETY: no preconditions. Fails harmlessly if already set.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// The desktop that currently receives input, or `None` when it is one this
/// process may not touch (UAC prompt, lock screen).
struct InputDesktop(HDESK);
impl InputDesktop {
    fn open() -> Option<Self> {
        const GENERIC_ALL: u32 = 0x1000_0000;
        // SAFETY: no pointers involved.
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL)) }
            .ok()
            .map(Self)
    }
}
impl Drop for InputDesktop {
    fn drop(&mut self) {
        // SAFETY: we own the handle. Fails harmlessly while a thread uses it.
        unsafe {
            let _ = CloseDesktop(self.0);
        }
    }
}

/// Binds the calling thread to the input desktop. Returns false when hidden.
/// This is what lets the host follow desktop switches if it runs as SYSTEM.
#[allow(clippy::missing_const_for_thread_local)] // it is const already
fn follow_input_desktop() -> bool {
    thread_local! {
        /// The desktop this thread is bound to; it must stay open meanwhile.
        static BOUND: RefCell<Option<InputDesktop>> = const { RefCell::new(None) };
    }
    let Some(d) = InputDesktop::open() else { return false };
    // SAFETY: the handle is valid. The thread owns no windows or hooks.
    if unsafe { SetThreadDesktop(d.0) }.is_ok() {
        // The previous one is closed only now that nothing uses it.
        BOUND.with(|b| b.replace(Some(d)));
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Duplication and GPU encoder, falling back step by step.
    Auto,
    /// Duplication with the CPU encoder.
    DxgiCpu,
    /// GDI with the CPU encoder.
    Gdi,
}

pub struct WindowsPlatform {
    source: Source,
    rect: Arc<Mutex<Rect>>,
    on_desktop: Mutex<Option<Instant>>,
}

impl WindowsPlatform {
    pub fn new(source: Source) -> Self {
        let rect = monitors().first().map(|m| m.rect).unwrap_or_default();
        Self {
            source,
            rect: Arc::new(Mutex::new(rect)),
            on_desktop: Mutex::new(None),
        }
    }
}

struct Gpu {
    dup: dxgi::Duplicator,
    conv: Option<dxgi::Converter>,
    enc: Option<mf::HwEncoder>,
    name: String,
}

impl Gpu {
    fn new(m: &Monitor) -> Result<Self> {
        let dup = dxgi::Duplicator::open(m)?;
        let name = mf::find(dup.vendor())?;
        // Prove that the encoder really starts before promising it.
        let p = EncodeParams { width: 1280, height: 720, fps: 30, kbps: 4000, key: true, capture_us: 0 };
        drop(mf::HwEncoder::new(&dup, &p)?);
        Ok(Self { dup, conv: None, enc: None, name })
    }
}

impl Backend for Gpu {
    fn capture_name(&self) -> String {
        format!("DXGI on {}", self.dup.adapter())
    }
    fn encoder_name(&self) -> String {
        self.name.clone()
    }
    fn native_size(&self) -> (u32, u32) {
        self.dup.size()
    }
    fn acquire(&mut self, timeout: Duration) -> Result<Acquire> {
        self.dup.acquire(timeout)
    }
    fn encode(&mut self, p: &EncodeParams) -> Result<Vec<crate::platform::Packet>> {
        if !self.dup.has_picture() {
            return Ok(Vec::new());
        }
        if self.enc.as_ref().is_none_or(|e| e.size() != (p.width, p.height)) {
            // The old encoder goes first: consumer cards limit how many run.
            self.enc = None;
            self.enc = Some(mf::HwEncoder::new(&self.dup, p)?);
        }
        if self.conv.as_ref().is_none_or(|c| c.size() != (p.width, p.height)) {
            self.conv = Some(dxgi::Converter::new(&self.dup, p.width, p.height)?);
        }
        let (Some(c), Some(e)) = (self.conv.as_mut(), self.enc.as_mut()) else { bail!("no encoder") };
        let t = c.convert(&self.dup)?;
        e.encode(&t, p)
    }
}

impl Platform for WindowsPlatform {
    fn open(&self, monitor: usize, skip_gpu: bool) -> Result<Box<dyn Backend>> {
        ensure!(follow_input_desktop(), "a protected screen is showing");
        let list = monitors();
        let m = list.get(monitor).with_context(|| format!("monitor {monitor} does not exist"))?;
        let mut why = Vec::new();
        let mut got: Option<Box<dyn Backend>> = None;
        if self.source == Source::Auto && !skip_gpu {
            match Gpu::new(m) {
                Ok(g) => got = Some(Box::new(g)),
                Err(e) => why.push(format!("GPU path: {e:#}")),
            }
        }
        if got.is_none() && self.source != Source::Gdi {
            match dxgi::Duplicator::open(m).and_then(dxgi::Readback::new) {
                Ok(r) => got = Some(Box::new(SoftBackend::new(r))),
                Err(e) => why.push(format!("duplication: {e:#}")),
            }
        }
        // During a mode or desktop switch duplication fails for a moment. GDI
        // would "work" and then be kept for good, so wait before settling.
        if got.is_none() {
            let since = *self.on_desktop.lock().get_or_insert_with(Instant::now);
            if self.source != Source::Gdi && since.elapsed() < Duration::from_secs(3) {
                bail!("{}", why.join("; "));
            }
            match gdi::Gdi::open(m) {
                Ok(g) => got = Some(Box::new(SoftBackend::new(g))),
                Err(e) => why.push(format!("GDI: {e:#}")),
            }
        }
        let Some(b) = got else { bail!("{}", why.join("; ")) };
        if !why.is_empty() {
            eprintln!("capture: using {} because {}", b.capture_name(), why.join("; "));
        }
        *self.on_desktop.lock() = None;
        *self.rect.lock() = m.rect;
        Ok(b)
    }
    fn hidden(&self) -> bool {
        InputDesktop::open().is_none()
    }
    fn keep_awake(&self, on: bool) {
        // Watching is not input, so Windows would sleep or blank the screen in
        // the middle of a session.
        let what = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
        // SAFETY: no preconditions; the state belongs to the calling thread.
        unsafe {
            SetThreadExecutionState(what);
        }
    }
    fn monitor_count(&self) -> usize {
        monitors().len()
    }
    fn injector(&self) -> Box<dyn Injector> {
        Box::new(inject::SendInputInjector::new(self.rect.clone()))
    }
    fn cursor(&self) -> Box<dyn CursorSource> {
        Box::new(cursor::SystemCursor::new(self.rect.clone()))
    }
    fn clipboard(&self) -> Option<Box<dyn Clip>> {
        SystemClip::open().map(|c| Box::new(c) as Box<dyn Clip>)
    }
}
