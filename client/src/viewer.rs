//! Runs one viewer window from start to finish, for the command line and for
//! the laptop app, which starts it as a separate process and talks to it with
//! one JSON object per line on stdin and stdout.

use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use homewire_proto::identity::{Fingerprint, Identity};
use homewire_proto::net::Mac;
use homewire_proto::telemetry::{clock, Event, Events, Logger, Sample};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::decode::DecodeThread;
use crate::link::{self, LinkConfig};
use crate::router::SwitchKey;
use crate::shared::{Command, Shared, ViewCommand, ViewState, Wake};
use crate::view::{self, ViewOptions};

/// From the app to the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Control {
    /// 0 to 5, or automatic.
    Tier(Option<u8>),
    ToggleClipboard,
    NextMonitor,
    Refresh,
    Reconnect,
    ToggleFullscreen,
    ToggleOverlay,
    ToggleMouse,
    ToggleSystemKeys,
    SwitchControl,
    SetSwitchKey(SwitchKey),
    Speed(bool),
    AutoMouse(bool),
    TaskManager,
    Quit,
}

/// From the viewer to the app.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub sample: Sample,
    pub view: ViewState,
    pub clipboard: bool,
    pub tier_lock: Option<u8>,
    pub macs: Vec<Mac>,
    /// Since the previous report.
    pub events: Vec<Event>,
}

pub struct Viewer {
    pub id: Identity,
    pub pin: Fingerprint,
    pub hosts: Vec<SocketAddr>,
    pub name: String,
    pub fullscreen: bool,
    pub overlay: bool,
    /// The small line with frame rate and delay.
    pub speed: bool,
    /// Capture the mouse whenever a game does.
    pub auto_mouse: bool,
    pub clipboard: bool,
    /// Windows shortcuts go to the desktop.
    pub shortcuts: bool,
    pub switch: SwitchKey,
    /// 0 to 5.
    pub tier: Option<u8>,
    pub log_dir: Option<PathBuf>,
    pub headless: bool,
    pub seconds: Option<u64>,
    pub learn_addrs: bool,
    /// Speak the app's protocol on stdin and stdout.
    pub controlled: bool,
}

pub fn run(v: Viewer) -> Result<()> {
    #[cfg(windows)]
    // SAFETY: asks for 1 ms timers so input is not delayed by the 15.6 ms default.
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
    }
    let log = match &v.log_dir {
        Some(d) => Some(Arc::new(Mutex::new(Logger::create(d, "homewire-client")?))),
        None => None,
    };
    let events = Events::new(log.clone(), !v.controlled);
    let (s, input) = Shared::new(events, log);
    s.clipboard_on.store(v.clipboard, Relaxed);
    s.set_lock_tier(v.tier);
    s.router.lock().switch = v.switch;
    let decoder = Arc::new(DecodeThread::start(s.clone(), None));
    let (cmd, cmds) = tokio::sync::mpsc::unbounded_channel();
    let cfg = LinkConfig {
        id: v.id,
        pin: v.pin,
        hosts: v.hosts,
        name: v.name,
        give_up_after: Duration::ZERO,
        learn_addrs: v.learn_addrs,
        clip: None,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if let Some(n) = v.seconds {
        let cmd = cmd.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(n)).await;
            let _ = cmd.send(Command::Quit(false));
        });
    }
    {
        let cmd = cmd.clone();
        rt.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = cmd.send(Command::Quit(false));
            }
        });
    }
    if v.controlled {
        listen(s.clone(), cmd.clone());
        rt.spawn(report(s.clone()));
    }
    let net = rt.spawn(link::run(cfg, s.clone(), decoder, cmds, input));
    if v.headless {
        if !v.controlled {
            rt.spawn(print(s.clone()));
        }
        rt.block_on(net)??;
    } else {
        let o = ViewOptions { fullscreen: v.fullscreen, hud: v.overlay, speed: v.speed, auto_mouse: v.auto_mouse, title: "Homewire".into(), shortcuts: v.shortcuts };
        let shown = view::run(s.clone(), cmd.clone(), o);
        let _ = cmd.send(Command::Quit(false));
        let r = rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), net).await });
        shown?;
        if let Ok(r) = r {
            r??;
        }
    }
    rt.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}

/// Obeys the app. When the app ends, so does the viewer: nothing would be left
/// to control it.
fn listen(s: Arc<Shared>, cmd: tokio::sync::mpsc::UnboundedSender<Command>) {
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines() {
            let Ok(l) = l else { break };
            let Ok(c) = serde_json::from_str::<Control>(&l) else { continue };
            let c = match c {
                Control::Tier(t) => Command::LockTier(t),
                Control::ToggleClipboard => Command::ToggleClipboard,
                Control::NextMonitor => Command::NextMonitor,
                Control::Refresh => Command::Keyframe,
                Control::Reconnect => Command::Reconnect,
                Control::Quit => break,
                Control::ToggleFullscreen => {
                    s.wake(Wake::Do(ViewCommand::Fullscreen));
                    continue;
                }
                Control::ToggleOverlay => {
                    s.wake(Wake::Do(ViewCommand::Overlay));
                    continue;
                }
                Control::Speed(on) => {
                    s.wake(Wake::Do(ViewCommand::Speed(on)));
                    continue;
                }
                Control::AutoMouse(on) => {
                    s.wake(Wake::Do(ViewCommand::AutoMouse(on)));
                    continue;
                }
                Control::ToggleMouse => {
                    s.wake(Wake::Do(ViewCommand::Mouse));
                    continue;
                }
                Control::SwitchControl => {
                    s.wake(Wake::Do(ViewCommand::Switch));
                    continue;
                }
                Control::SetSwitchKey(k) => {
                    s.router.lock().switch = k;
                    continue;
                }
                Control::TaskManager => {
                    s.wake(Wake::Do(ViewCommand::TaskManager));
                    continue;
                }
                Control::ToggleSystemKeys => {
                    s.wake(Wake::Do(ViewCommand::SystemKeys));
                    continue;
                }
            };
            if cmd.send(c).is_err() {
                break;
            }
        }
        let _ = cmd.send(Command::Quit(false));
    });
}

async fn report(s: Arc<Shared>) {
    let mut seen = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let total = s.events.total();
        let r = Report {
            sample: s.sample.lock().clone(),
            view: *s.view.lock(),
            clipboard: s.clipboard_on.load(Relaxed),
            tier_lock: s.get_lock_tier(),
            macs: s.macs.lock().clone(),
            events: s.events.last((total - seen) as usize),
        };
        seen = total;
        if let Ok(j) = serde_json::to_string(&r) {
            let mut o = std::io::stdout().lock();
            if writeln!(o, "{j}").and_then(|()| o.flush()).is_err() {
                return;
            }
        }
    }
}

async fn print(s: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let x = s.sample.lock().clone();
        println!(
            "{} {:<12} {:<9} rtt {:5.1} ms  {:6.2} Mbps  {:4.1} fps  delay {:4.0} ms  decode {:4.1} ms  cpu {:4.0}%  {}  disconnects {}  moves {}",
            clock(x.unix_ms), x.state, x.link_type, x.rtt_ms, x.recv_mbps, x.decode_fps, x.latency_ms,
            x.decode_ms, x.client_cpu, x.tier_name, x.disconnects, x.migrations
        );
    }
}
