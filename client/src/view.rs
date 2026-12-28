//! The viewer window. Draws only when something changed.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use homewire_proto::wire::{Button, CursorShape};
use tokio::sync::mpsc::UnboundedSender;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{CursorGrabMode, CustomCursor, Fullscreen, Window, WindowId};

use crate::capture::AutoMouse;
use crate::hud::{self, Panel};
use crate::keys::scancode;
use crate::router::{Action, TASK_MANAGER};
use crate::shared::{Command, Shared, ViewCommand, ViewState, Wake};
#[cfg(windows)]
use crate::router::{lock_key, SwitchKey, SCROLL};
#[cfg(windows)]
use crate::sign::Lock;
use crate::sign::{self, Shown, Sign};
#[cfg(windows)]
use homewire_proto::wire::Locks;

pub struct ViewOptions {
    pub fullscreen: bool,
    pub hud: bool,
    pub speed: bool,
    pub auto_mouse: bool,
    pub title: String,
    /// Windows shortcuts such as Alt+Tab go to the desktop.
    pub shortcuts: bool,
}

/// The note about a window that ignores the laptop stays this long.
const NOTE_TIME: Duration = Duration::from_secs(6);
const SIGN_TIME: Duration = Duration::from_millis(2200);
/// Longer, because there is more to read.
const CTRL_ALT_DEL_TIME: Duration = Duration::from_millis(5000);

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

struct View {
    s: Arc<Shared>,
    cmd: UnboundedSender<Command>,
    opt: ViewOptions,
    window: Option<Rc<Window>>,
    surface: Option<Surface>,
    size: (u32, u32),
    resized: Option<Instant>,
    hud: bool,
    hud_panel: Panel,
    hud_drawn: Option<Instant>,
    speed: bool,
    speed_panel: Panel,
    auto: AutoMouse,
    auto_mouse: bool,
    banner: Option<Panel>,
    blocked: Option<String>,
    note: Instant,
    relative: bool,
    focused: bool,
    grab_keys: bool,
    /// Keyboard and mouse stay on the laptop.
    laptop: bool,
    /// The sign on show and since when.
    sign: Option<(Sign, Instant)>,
    full: bool,
    /// Full screen was left by switching to the laptop, so switching back
    /// restores it.
    return_full: bool,
    /// The pointer in the window.
    mouse: (f64, f64),
    cursor_version: u64,
    cursor_shape: Option<Arc<CursorShape>>,
    wheel: (f64, f64),
    finger: Option<u64>,
    /// What the desktop was last told about the lock keys, and when.
    #[cfg(windows)]
    locks: (Locks, Instant),
    pic: (u32, u32),
    error: Option<anyhow::Error>,
}

/// Runs the window until it is closed. Must be called on the main thread.
pub fn run(s: Arc<Shared>, cmd: UnboundedSender<Command>, opt: ViewOptions) -> Result<()> {
    let el = EventLoop::<Wake>::with_user_event().build()?;
    let proxy = el.create_proxy();
    s.on_wake(Box::new(move |w| {
        let _ = proxy.send_event(w);
    }));
    let full = opt.fullscreen;
    let mut v = View {
        hud: opt.hud,
        speed: opt.speed,
        speed_panel: Panel::default(),
        auto: AutoMouse::default(),
        auto_mouse: opt.auto_mouse,
        grab_keys: opt.shortcuts,
        s,
        cmd,
        opt,
        window: None,
        surface: None,
        size: (0, 0),
        resized: None,
        hud_panel: Panel::default(),
        hud_drawn: None,
        banner: None,
        blocked: None,
        note: Instant::now(),
        relative: false,
        focused: false,
        laptop: false,
        sign: None,
        full,
        return_full: false,
        mouse: (0.0, 0.0),
        cursor_version: 0,
        cursor_shape: None,
        wheel: (0.0, 0.0),
        finger: None,
        #[cfg(windows)]
        locks: (Locks::default(), Instant::now()),
        pic: (0, 0),
        error: None,
    };
    #[cfg(windows)]
    let _keys = crate::syskeys::SystemKeys::start(v.s.clone());
    el.run_app(&mut v)?;
    match v.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl View {
    fn create(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let mut a = Window::default_attributes()
            .with_title(&self.opt.title)
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        #[cfg(windows)]
        {
            use winit::platform::windows::IconExtWindows;
            // Present in the apps, absent in the command-line program.
            a = a.with_window_icon(winit::window::Icon::from_resource(1, None).ok());
        }
        if self.opt.fullscreen {
            a = a.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let w = Rc::new(el.create_window(a)?);
        let ctx = softbuffer::Context::new(w.clone()).map_err(|e| anyhow!("{e}"))?;
        self.surface = Some(Surface::new(&ctx, w.clone()).map_err(|e| anyhow!("{e}"))?);
        let sz = w.inner_size();
        #[cfg(windows)]
        {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) {
                crate::syskeys::WINDOW.store(h.hwnd.get(), Relaxed);
            }
        }
        self.window = Some(w);
        self.title();
        // Tell once how to get out again.
        self.show_sign();
        self.publish();
        self.resize(sz.width, sz.height);
        Ok(())
    }

    fn resize(&mut self, w: u32, h: u32) {
        self.size = (w, h);
        self.s.set_viewport(w.min(16384) as u16, h.min(16384) as u16);
        // The host is told once the user stops dragging the edge.
        self.resized = Some(Instant::now());
        self.redraw();
    }

    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    /// Where the picture sits in the window: x, y, width, height.
    fn area(&self) -> (u32, u32, u32, u32) {
        let (w, h) = (self.pic.0.min(self.size.0), self.pic.1.min(self.size.1));
        ((self.size.0 - w) / 2, (self.size.1 - h) / 2, w, h)
    }

    fn draw(&mut self) -> Result<()> {
        let (w, h) = self.size;
        let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
            return Ok(()); // minimised
        };
        let new = self.s.frame_pending.swap(false, Relaxed);
        let g = self.s.picture.lock();
        if let Some(p) = g.as_ref() {
            self.pic = (p.width, p.height);
        }
        let (ax, ay, aw, ah) = self.area();
        let (sx, sy) = self.sign.as_ref().map_or((0, 0), |(s, _)| self.sign_at(s));
        let Some(surface) = self.surface.as_mut() else { return Ok(()) };
        surface.resize(nw, nh).map_err(|e| anyhow!("{e}"))?;
        let mut buf = surface.buffer_mut().map_err(|e| anyhow!("{e}"))?;
        let (wu, hu) = (w as usize, h as usize);
        match g.as_ref() {
            Some(p) => {
                let row = p.width as usize;
                let (ax, ay, aw, ah) = (ax as usize, ay as usize, aw as usize, ah as usize);
                buf[..ay * wu].fill(0);
                buf[(ay + ah) * wu..].fill(0);
                for y in 0..ah {
                    let d = &mut buf[(ay + y) * wu..(ay + y + 1) * wu];
                    d[..ax].fill(0);
                    d[ax..ax + aw].copy_from_slice(&p.pixels[y * row..y * row + aw]);
                    d[ax + aw..].fill(0);
                }
            }
            None => buf.fill(0x101418),
        }
        drop(g);
        if self.relative {
            let c = self.s.cursor.lock();
            if let (true, Some(sh)) = (c.visible, &c.shape) {
                let x = i64::from(ax) + i64::from(c.x) * i64::from(aw) / 65535 - i64::from(sh.hot_x);
                let y = i64::from(ay) + i64::from(c.y) * i64::from(ah) / 65535 - i64::from(sh.hot_y);
                draw_cursor(&mut buf, wu, hu, sh, x, y);
            }
        }
        if let Some(b) = &self.banner {
            b.blend(&mut buf, wu, hu, wu.saturating_sub(b.width) / 2, hu.saturating_sub(b.height) / 2);
        }
        if self.hud {
            self.hud_panel.blend(&mut buf, wu, hu, 8, 8);
        }
        if self.speed {
            let p = &self.speed_panel;
            p.blend(&mut buf, wu, hu, wu.saturating_sub(p.width + 8), 8);
        }
        if let Some((s, _)) = &self.sign {
            if self.laptop {
                sign::frame(&mut buf, wu, hu, 0xf2c230);
            }
            s.draw(&mut buf, wu, hu, sx, sy);
        }
        if let Some(win) = &self.window {
            win.pre_present_notify();
        }
        buf.present().map_err(|e| anyhow!("{e}"))?;
        if new {
            self.s.n.rendered.fetch_add(1, Relaxed);
        }
        Ok(())
    }

    fn update_text(&mut self) {
        // A missed focus message must not leave the keyboard half captured.
        let focus = self.window.as_ref().is_some_and(|w| w.has_focus());
        if focus != self.focused {
            self.focused = focus;
            self.sync_syskeys();
            if !focus {
                self.s.input.release_all();
            }
        }
        #[cfg(windows)]
        self.sync_locks(false);
        let due = self.hud_drawn.is_none_or(|t| t.elapsed() > Duration::from_millis(240));
        let sample = self.s.sample.lock().clone();
        let blocked = self.s.blocked.lock().clone();
        if blocked != self.blocked {
            self.blocked = blocked;
            self.note = Instant::now();
        }
        let b = hud::banner(&sample.state, &sample.last_disconnect, *self.s.status.lock())
            .or_else(|| self.blocked.as_deref().filter(|_| self.note.elapsed() < NOTE_TIME).map(hud::blocked));
        let had = self.banner.is_some();
        self.banner = b.map(|l| Panel::render(&l));
        let mut dirty = had || self.banner.is_some();
        if (self.hud || self.speed) && due {
            self.hud_drawn = Some(Instant::now());
            if self.hud {
                self.hud_panel = Panel::render(&hud::lines(&sample, &self.s.events));
            }
            if self.speed {
                self.speed_panel = Panel::render(&[hud::speed(&sample)]);
            }
            dirty = true;
        }
        if dirty {
            self.redraw();
        }
    }

    /// Sends movement instead of places while a game has the mouse.
    fn follow_game(&mut self) {
        let (visible, x, y) = {
            let c = self.s.cursor.lock();
            (c.visible, c.x, c.y)
        };
        let edge = |v: u16| v == 0 || v == u16::MAX;
        let may = self.auto_mouse && self.focused && !self.laptop && self.finger.is_none();
        match self.auto.see(visible, edge(x) || edge(y), self.relative, may, Instant::now()) {
            Some(true) => {
                self.set_relative(true);
                if !self.relative {
                    self.auto.by_hand(false); // not possible; do not insist
                }
            }
            Some(false) if self.relative => {
                self.set_relative(false);
                // Continue where the desktop's pointer is.
                let (ax, ay, aw, ah) = self.area();
                let at = |v: u16, o: u32, len: u32| f64::from(o) + f64::from(v) * f64::from(len) / 65535.0;
                if let Some(w) = &self.window {
                    let _ = w.set_cursor_position(PhysicalPosition::new(at(x, ax, aw), at(y, ay, ah)));
                }
            }
            _ => {}
        }
    }

    fn update_cursor(&mut self, el: &ActiveEventLoop) {
        self.follow_game();
        let (version, shape, visible) = {
            let c = self.s.cursor.lock();
            (c.shape_version, c.shape.clone(), c.visible)
        };
        let Some(w) = &self.window else { return };
        if self.relative {
            w.request_redraw(); // drawn into the picture instead
            return;
        }
        w.set_cursor_visible(visible);
        if version != self.cursor_version {
            self.cursor_version = version;
            self.cursor_shape = shape;
            if let Some(c) = &self.cursor_shape {
                if let Ok(src) = CustomCursor::from_rgba(c.rgba.clone(), c.width, c.height, c.hot_x, c.hot_y) {
                    w.set_cursor(el.create_custom_cursor(src));
                }
            }
        }
    }

    fn set_relative(&mut self, on: bool) {
        let Some(w) = &self.window else { return };
        if on {
            let ok = w
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined));
            if let Err(e) = ok {
                self.s.events.push("input", format!("cannot capture the mouse: {e}"));
                return;
            }
        } else {
            let _ = w.set_cursor_grab(CursorGrabMode::None);
        }
        w.set_cursor_visible(!on);
        self.relative = on;
        if on {
            // From now on movement counts, even for a click before the first one.
            self.s.input.move_rel(0, 0);
        }
        self.publish();
        self.s.events.push("input", if on { "mouse captured" } else { "mouse released" });
        self.redraw();
    }

    /// Makes the desktop follow the lock keys of this keyboard.
    #[cfg(windows)]
    fn sync_locks(&mut self, changed: bool) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK, VK_SCROLL};
        if self.laptop || !self.focused {
            return;
        }
        // SAFETY: no preconditions.
        let on = |vk: u16| unsafe { GetKeyState(vk.into()) } & 1 != 0;
        let now = Locks { caps: on(VK_CAPITAL.0), num: on(VK_NUMLOCK.0), scroll: on(VK_SCROLL.0) };
        if now == self.locks.0 && self.locks.1.elapsed() < Duration::from_secs(1) {
            return;
        }
        let old = std::mem::replace(&mut self.locks, (now, Instant::now())).0;
        self.s.input.locks(now);
        if changed && old != now {
            let (which, on) = if old.caps != now.caps {
                (Lock::Caps, now.caps)
            } else if old.num != now.num {
                (Lock::Num, now.num)
            } else {
                (Lock::Scroll, now.scroll)
            };
            self.sign = Some((Sign::lock(which, on), Instant::now()));
            self.redraw();
        }
    }

    /// Moves the desktop's pointer to a place in the window.
    fn point(&self, x: f64, y: f64) {
        let (ax, ay, aw, ah) = self.area();
        if aw < 2 || ah < 2 {
            return;
        }
        let n = |v: f64, o: u32, len: u32| ((v - f64::from(o)) / f64::from(len - 1) * 65535.0).round().clamp(0.0, 65535.0) as u16;
        self.s.input.move_abs(n(x, ax, aw), n(y, ay, ah));
    }

    fn send(&self, c: Command) {
        let _ = self.cmd.send(c);
    }

    /// Carries out a viewer shortcut.
    fn act(&mut self, a: Action) {
        // The modifiers were already forwarded; let go of them on the host.
        self.s.input.release_all();
        match a {
            Action::Switch => self.command(ViewCommand::Switch),
            Action::Overlay => self.command(ViewCommand::Overlay),
            Action::Speed => self.command(ViewCommand::Speed(!self.speed)),
            Action::CtrlAltDel => {
                self.sign = Some((Sign::ctrl_alt_del(), Instant::now() + CTRL_ALT_DEL_TIME - SIGN_TIME));
                self.redraw();
            }
            Action::Fullscreen => self.command(ViewCommand::Fullscreen),
            Action::Mouse => self.command(ViewCommand::Mouse),
            Action::SystemKeys => self.command(ViewCommand::SystemKeys),
            Action::TaskManager => self.command(ViewCommand::TaskManager),
            Action::Quit => self.send(Command::Quit(true)),
            Action::Clipboard => self.send(Command::ToggleClipboard),
            Action::NextMonitor => self.send(Command::NextMonitor),
            Action::ShowDesktop => self.send(Command::ShowDesktop),
            Action::Refresh => self.send(Command::Keyframe),
            Action::Reconnect => self.send(Command::Reconnect),
            Action::Tier(t) => self.send(Command::LockTier(t)),
        }
    }

    fn set_control(&mut self, desktop: bool) {
        self.s.router.lock().set_desktop(desktop);
        if !desktop && self.relative {
            self.set_relative(false);
            self.auto.lost_focus();
        }
        self.s.input.set_paused(!desktop);
        self.laptop = !desktop;
        self.s.events.push("input", if desktop { "controlling remote Windows" } else { "controlling this laptop" });
        self.title();
        self.sync_syskeys();
        self.show_sign();
        self.publish();
    }

    /// Full screen always means full control of the remote computer.
    fn set_full(&mut self, on: bool) {
        self.full = on;
        self.return_full = false;
        if let Some(w) = &self.window {
            w.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
        }
        if on && self.laptop {
            self.set_control(true);
        }
        self.sync_syskeys();
        self.show_sign();
        self.publish();
    }

    fn switch(&mut self) {
        if self.full {
            // Out of the way, so the laptop can be used.
            self.set_full(false);
            self.set_control(false);
            self.return_full = true;
        } else if self.laptop {
            let full = self.return_full;
            self.set_control(true);
            if full {
                self.set_full(true);
            }
        } else {
            self.set_control(false);
        }
    }

    fn title(&self) {
        if let Some(w) = &self.window {
            w.set_title(if self.laptop { "Homewire: controlling this laptop" } else { "Homewire: controlling remote Windows" });
        }
    }

    fn sign_at(&self, s: &Sign) -> (usize, usize) {
        ((self.size.0 as usize).saturating_sub(s.width) / 2, 36)
    }

    fn on_sign(&self) -> bool {
        self.sign.as_ref().is_some_and(|(s, _)| {
            let (x, y) = self.sign_at(s);
            let inside = |v: f64, from: usize, len: usize| v >= from as f64 && v < (from + len) as f64;
            inside(self.mouse.0, x, s.width) && inside(self.mouse.1, y, s.height)
        })
    }

    /// Says for a moment who has keyboard and mouse, then gets out of the way.
    fn show_sign(&mut self) {
        let what = if self.laptop {
            Shown::Laptop
        } else if self.full {
            Shown::FullScreen
        } else {
            Shown::Remote
        };
        let key = self.s.router.lock().switch;
        self.sign = Some((Sign::new(what, key), Instant::now()));
        self.redraw();
    }

    fn command(&mut self, c: ViewCommand) {
        match c {
            ViewCommand::Overlay => {
                self.hud = !self.hud;
                self.hud_drawn = None;
                self.update_text();
                self.redraw();
            }
            ViewCommand::Speed(on) => {
                self.speed = on;
                self.hud_drawn = None;
                self.update_text();
                self.redraw();
            }
            ViewCommand::AutoMouse(on) => {
                self.auto_mouse = on;
                if !on && self.auto.on {
                    self.set_relative(false);
                    self.auto.lost_focus();
                }
            }
            ViewCommand::Fullscreen => {
                if let (false, false, Some(w)) = (self.focused, self.full, &self.window) {
                    w.focus_window();
                }
                self.set_full(!self.full);
            }
            ViewCommand::Switch => {
                // Asked for from the app's window: come to the front first.
                if let (false, true, Some(w)) = (self.focused, self.laptop, &self.window) {
                    w.focus_window();
                }
                self.switch();
            }
            ViewCommand::TaskManager => {
                for (k, down) in TASK_MANAGER.iter().map(|k| (k, true)).chain(TASK_MANAGER.iter().rev().map(|k| (k, false))) {
                    self.s.input.key(*k, down);
                }
            }
            ViewCommand::Mouse => {
                if self.laptop {
                    self.set_control(true);
                }
                // Asked for from the app's window: come to the front first.
                if let (false, Some(w)) = (self.focused, &self.window) {
                    w.focus_window();
                }
                self.set_relative(!self.relative);
                self.auto.by_hand(self.relative);
            }
            ViewCommand::SystemKeys => {
                self.grab_keys = !self.grab_keys;
                self.s.events.push(
                    "input",
                    if self.grab_keys { "system keys go to the host" } else { "system keys stay here" },
                );
                self.sync_syskeys();
            }
        }
        self.publish();
    }

    fn publish(&self) {
        *self.s.view.lock() = ViewState {
            fullscreen: self.full,
            overlay: self.hud,
            mouse_captured: self.relative,
            system_keys: self.grab_keys,
            laptop_control: self.laptop,
            speed: self.speed,
        };
    }

    fn sync_syskeys(&self) {
        #[cfg(windows)]
        crate::syskeys::ACTIVE.store(!self.laptop && (self.grab_keys || self.full), Relaxed);
    }
}

fn draw_cursor(dst: &mut [u32], dw: usize, dh: usize, c: &CursorShape, x: i64, y: i64) {
    let cw = usize::from(c.width);
    for (i, p) in c.rgba.as_chunks::<4>().0.iter().enumerate() {
        let (px, py) = (x + (i % cw) as i64, y + (i / cw) as i64);
        if p[3] == 0 || px < 0 || py < 0 || px >= dw as i64 || py >= dh as i64 {
            continue;
        }
        let d = &mut dst[py as usize * dw + px as usize];
        let a = u32::from(p[3]);
        let mix = |src: u8, shift: u32| {
            let old = *d >> shift & 0xff;
            ((u32::from(src) * a + old * (255 - a)) / 255) << shift
        };
        *d = mix(p[0], 16) | mix(p[1], 8) | mix(p[2], 0);
    }
}

impl ApplicationHandler<Wake> for View {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(e) = self.create(el) {
                self.error = Some(e);
                el.exit();
            }
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, w: Wake) {
        match w {
            Wake::Frame => self.redraw(),
            Wake::Cursor => self.update_cursor(el),
            Wake::Hud => self.update_text(),
            Wake::Quit => el.exit(),
            Wake::Do(c) => self.command(c),
            Wake::Key(a) => self.act(a),
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let mut next = None;
        if let Some((_, t)) = &self.sign {
            let due = *t + SIGN_TIME;
            if Instant::now() >= due {
                self.sign = None;
                self.redraw();
            } else {
                next = Some(due);
            }
        }
        if let Some(due) = self.auto.due().filter(|_| self.auto_mouse && self.focused && !self.laptop) {
            if Instant::now() >= due {
                self.follow_game();
            } else {
                next = Some(next.map_or(due, |n: Instant| n.min(due)));
            }
        }
        if let Some(t) = self.resized {
            let due = t + Duration::from_millis(200);
            if Instant::now() >= due {
                self.resized = None;
                self.send(Command::Viewport(self.size.0.min(16384) as u16, self.size.1.min(16384) as u16));
            } else {
                next = Some(next.map_or(due, |n: Instant| n.min(due)));
            }
        }
        el.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, e: DeviceEvent) {
        if let (DeviceEvent::MouseMotion { delta }, true, true) = (e, self.relative, self.focused) {
            self.s.input.move_rel(delta.0.round() as i64, delta.1.round() as i64);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, e: WindowEvent) {
        match e {
            WindowEvent::CloseRequested => {
                self.send(Command::Quit(false));
                // The network side confirms with Wake::Quit; do not hang if it
                // already ended.
                if self.cmd.is_closed() {
                    el.exit();
                }
            }
            WindowEvent::Resized(s) => self.resize(s.width, s.height),
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.draw() {
                    self.error = Some(e.context("cannot draw into the window"));
                    self.send(Command::Quit(false));
                    el.exit();
                }
            }
            WindowEvent::Focused(on) => {
                self.focused = on;
                self.s.router.lock().forget();
                self.sync_syskeys();
                if !on {
                    self.s.input.release_all();
                    if self.relative {
                        self.set_relative(false);
                    }
                    self.auto.lost_focus();
                }
            }
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                let PhysicalKey::Code(k) = event.physical_key else { return };
                if is_synthetic {
                    return;
                }
                let Some(k) = scancode(k) else { return };
                let down = event.state == ElementState::Pressed;
                #[cfg(windows)]
                if lock_key(k) && !(k == SCROLL && self.s.router.lock().switch == SwitchKey::ScrollLock) {
                    self.sync_locks(true);
                    return;
                }
                let v = self.s.router.lock().key(k, down, Instant::now());
                if v.forward {
                    self.s.input.key(k, down);
                }
                if let Some(a) = v.action {
                    self.act(a);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x, position.y);
                if self.relative {
                    return;
                }
                self.point(position.x, position.y);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.laptop {
                    if state == ElementState::Pressed {
                        if self.on_sign() {
                            self.switch();
                        } else {
                            self.show_sign();
                        }
                    }
                    return;
                }
                if state == ElementState::Pressed && self.blocked.is_some() {
                    self.note = Instant::now(); // say again why nothing happens
                    self.update_text();
                }
                let b = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                    MouseButton::Back => Button::X1,
                    MouseButton::Forward => Button::X2,
                    MouseButton::Other(_) => return,
                };
                self.s.input.button(b, state == ElementState::Pressed);
            }
            WindowEvent::Touch(t) if !self.laptop && (!self.relative || self.auto.on) => {
                if self.relative {
                    // A finger points at places, even in a game.
                    self.set_relative(false);
                    self.auto.by_hand(false);
                }
                // One finger is the mouse.
                if self.finger.is_some_and(|f| f != t.id) {
                    return;
                }
                self.point(t.location.x, t.location.y);
                match t.phase {
                    TouchPhase::Started => {
                        self.finger = Some(t.id);
                        self.s.input.button(Button::Left, true);
                    }
                    TouchPhase::Moved => {}
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        self.finger = None;
                        self.s.input.button(Button::Left, false);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (f64::from(x) * 120.0, f64::from(y) * 120.0),
                    MouseScrollDelta::PixelDelta(p) => (p.x * 2.0, p.y * 2.0),
                };
                // Keep fractions, so slow touchpad scrolling is not lost.
                self.wheel.0 += x;
                self.wheel.1 += y;
                let take = |v: &mut f64| {
                    let t = v.trunc().clamp(-12000.0, 12000.0);
                    *v -= t;
                    t as i16
                };
                let (dx, dy) = (take(&mut self.wheel.0), take(&mut self.wheel.1));
                if (dx, dy) != (0, 0) {
                    self.s.input.wheel(dx, dy);
                }
            }
            _ => {}
        }
    }
}
