#![windows_subsystem = "windows"]
//! The laptop app: pairs with desktops and controls the viewer, which runs as
//! a second process of this same program.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use homewire_app::settings::{load, save, Appearance, ClientSettings, SavedDesktop};
use homewire_app::{characters, computer_name, delay_words, duration_words, folder, link, loopback, model, quality_words, system, watch_own_link, when_words, ClientWindow, Desktop, Link, Nearby, Theme};
use homewire_client::router::SwitchKey;
use homewire_client::viewer::{self, Control, Report, Viewer};
use homewire_proto::discover::{ask, ask_about, search, VERSION};
use homewire_proto::identity::{Fingerprint, Identity, TrustStore};
use homewire_proto::net::{LinkKind, Mac};
use homewire_proto::telemetry::unix_ms;
use homewire_proto::wake::{self, format_mac, parse_mac};
use homewire_proto::{DEFAULT_FIND_PORT, DEFAULT_PAIR_PORT, DEFAULT_PORT};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, Timer, TimerMode, Weak};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// In the order of the choice on the settings page.
const SWITCHES: [SwitchKey; 3] = [SwitchKey::Chord, SwitchKey::RightCtrl, SwitchKey::ScrollLock];

/// What the viewer process is told on its command line.
#[derive(Serialize, Deserialize)]
struct Order {
    pin: String,
    hosts: Vec<SocketAddr>,
    fullscreen: bool,
    overlay: bool,
    speed: bool,
    auto_mouse: bool,
    clipboard: bool,
    shortcuts: bool,
    switch: SwitchKey,
    log_dir: Option<PathBuf>,
}

/// The running viewer process.
struct Running {
    child: Child,
    stdin: ChildStdin,
    name: String,
    fingerprint: Fingerprint,
    last: Arc<Mutex<Option<Report>>>,
    errors: Arc<Mutex<String>>,
    history: Vec<f32>,
    sampled: Instant,
    saved: bool,
}

struct App {
    rt: Runtime,
    dir: PathBuf,
    id: Identity,
    trust: TrustStore,
    settings: Mutex<ClientSettings>,
    running: Mutex<Option<Running>>,
    /// Searching, pairing or waking; only one at a time.
    adding: Mutex<Option<JoinHandle<()>>>,
    answer: Mutex<Option<oneshot::Sender<bool>>>,
    /// Which paired desktops run Homewire right now; `None` before the first look.
    online: Mutex<Option<Vec<Fingerprint>>>,
    /// Sends wake-up signals beside a connection that is trying to come back.
    waker: Mutex<Option<JoinHandle<()>>>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--viewer") {
        if let Err(e) = view(args.get(1)) {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    homewire_app::update::tidy();
    if let Err(e) = run() {
        homewire_app::fail(&e);
    }
}

fn view(order: Option<&String>) -> Result<()> {
    let o: Order = serde_json::from_str(order.context("no instructions")?)?;
    viewer::run(Viewer {
        id: Identity::load(&folder("client"))?,
        pin: o.pin.parse()?,
        hosts: o.hosts,
        name: computer_name(),
        fullscreen: o.fullscreen,
        overlay: o.overlay,
        speed: o.speed,
        auto_mouse: o.auto_mouse,
        clipboard: o.clipboard,
        shortcuts: o.shortcuts,
        switch: o.switch,
        tier: None,
        log_dir: o.log_dir,
        headless: false,
        seconds: None,
        learn_addrs: true,
        controlled: true,
    })
}

fn run() -> Result<()> {
    let dir = folder("client");
    let (id, _) = Identity::load_or_create(&dir, "homewire client")?;
    let app = Arc::new(App {
        rt: tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?,
        trust: TrustStore::new(&dir),
        settings: Mutex::new(load(&dir)),
        running: Mutex::new(None),
        adding: Mutex::new(None),
        answer: Mutex::new(None),
        online: Mutex::new(None),
        waker: Mutex::new(None),
        dir,
        id,
    });
    let ui = ClientWindow::new().context("cannot open a window")?;
    {
        let s = app.settings.lock();
        let t = ui.global::<Theme>();
        t.set_choice(s.appearance.theme);
        t.set_calm(s.appearance.calm);
        ui.set_start_fullscreen(s.fullscreen);
        ui.set_start_overlay(s.overlay);
        ui.set_show_speed(s.speed);
        ui.set_auto_mouse(s.auto_mouse);
        ui.set_start_clipboard(s.clipboard);
        ui.set_look_for_updates(s.updates);
        ui.set_keep_log(s.log);
        ui.set_syskeys(s.shortcuts);
        ui.set_switch_key(SWITCHES.iter().position(|k| *k == s.switch).unwrap_or(0) as i32);
    }
    connect(&ui, &app);
    list(&ui, &app);
    watch_desktops(&ui, &app);
    {
        let a = app.clone();
        homewire_app::updates!(ClientWindow, &ui, "HomewireClient.exe", move || a.settings.lock().updates);
    }
    watch_own_link(ui.as_weak(), ClientWindow::set_own_link);
    let timer = Timer::default();
    {
        let (w, app) = (ui.as_weak(), app.clone());
        timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(ui) = w.upgrade() {
                update(&ui, &app);
            }
        });
    }
    ui.run()?;
    drop(timer);
    disconnect(&app);
    Ok(())
}

fn link_named(s: &str) -> Link {
    [LinkKind::Ethernet, LinkKind::WiFi].into_iter().find(|k| k.label() == s).map_or(Link::Unknown, link)
}

fn list(ui: &ClientWindow, app: &App) {
    let online = app.online.lock().clone();
    let s = app.settings.lock();
    let v: Vec<Desktop> = app
        .trust
        .list()
        .into_iter()
        .map(|(f, n)| {
            let id = f.to_string();
            let d = s.desktops.iter().find(|d| d.fingerprint == id).cloned().unwrap_or_default();
            Desktop { name: n.into(), id: id.into(), address: d.address.into(), when: when_words(d.used_unix_ms).into(), wakes: !d.macs.is_empty(), online: online.as_ref().map_or(0, |o| 1 + i32::from(o.contains(&f))) }
        })
        .collect();
    // A new list forgets which button is being pressed.
    if !ui.get_desktops().iter().eq(v.iter().cloned()) {
        ui.set_desktops(model(v));
    }
}

fn remember(app: &App, f: &Fingerprint, address: &str, macs: Option<&[Mac]>) {
    let mut s = app.settings.lock();
    let id = f.to_string();
    let i = s.desktops.iter().position(|d| d.fingerprint == id).unwrap_or_else(|| {
        s.desktops.push(SavedDesktop { fingerprint: id, ..Default::default() });
        s.desktops.len() - 1
    });
    let d = &mut s.desktops[i];
    d.address = address.into();
    if let Some(m) = macs {
        d.used_unix_ms = unix_ms();
        add_macs(d, m);
    }
    save(&app.dir, &*s);
}

/// Newest first. Older ones stay: the desktop only reports cards that are in
/// use, and its cable may just be unplugged today.
fn add_macs(d: &mut SavedDesktop, m: &[Mac]) {
    let mut all: Vec<String> = m.iter().map(format_mac).collect();
    for old in std::mem::take(&mut d.macs) {
        if !all.contains(&old) {
            all.push(old);
        }
    }
    all.truncate(6);
    d.macs = all;
}

/// Notes where a paired desktop is and what wakes it, without counting this
/// as a visit.
fn learn(app: &App, f: &Fingerprint, ip: IpAddr, macs: Vec<Mac>) {
    let id = f.to_string();
    let mut s = app.settings.lock();
    let before = s.desktops.clone();
    if !s.desktops.iter().any(|d| d.fingerprint == id) {
        s.desktops.push(SavedDesktop { fingerprint: id.clone(), ..Default::default() });
    }
    if let Some(d) = s.desktops.iter_mut().find(|d| d.fingerprint == id) {
        d.address = ip.to_string();
        add_macs(d, &macs);
    }
    if s.desktops != before {
        save(&app.dir, &*s);
    }
}

fn open(ui: &ClientWindow, app: &Arc<App>, id: &str) {
    if app.running.lock().is_some() {
        return;
    }
    let Some((pin, name)) = app.trust.list().into_iter().find(|(f, _)| f.to_string() == id) else { return };
    ui.set_message("".into());
    ui.set_hint("".into());
    ui.set_current(name.as_str().into());
    ui.set_state("connecting".into());
    ui.set_wake_sent(false);
    ui.set_current_id(id.into());
    ui.set_tier(0);
    let saved = app.settings.lock().desktops.iter().find(|d| d.fingerprint == id).and_then(|d| d.address.parse::<IpAddr>().ok());
    let (a, w) = (app.clone(), ui.as_weak());
    app.rt.spawn(async move {
        // The remembered address is usually right; asking the network costs
        // little and finds a desktop that has a new one.
        let mut hosts: Vec<SocketAddr> = saved.map(|i| SocketAddr::new(i, DEFAULT_PORT)).into_iter().collect();
        for f in search(DEFAULT_FIND_PORT, &[pin], loopback(), Duration::from_millis(500)).await {
            let at = SocketAddr::new(f.ip, f.port);
            if f.known.is_some() && f.port != 0 && !hosts.contains(&at) {
                hosts.insert(0, at);
            }
        }
        let r = if hosts.is_empty() {
            Err(anyhow::anyhow!("{name} did not answer. If it sleeps, choose Wake. If it runs, Homewire there must be open and say it is ready."))
        } else {
            launch(&a, pin, &name, hosts)
        };
        if let Err(e) = r {
            let _ = w.upgrade_in_event_loop(move |ui| {
                ui.set_message(format!("{e:#}").into());
                ui.set_state("idle".into());
            });
        }
    });
}

/// Keeps the lights beside the desktops right, and learns their addresses and
/// network cards on the way.
fn watch_desktops(ui: &ClientWindow, app: &Arc<App>) {
    let (a, w) = (app.clone(), ui.as_weak());
    app.rt.spawn(async move {
        let mut missed: HashMap<Fingerprint, u32> = HashMap::new();
        let mut asked: HashMap<Fingerprint, Instant> = HashMap::new();
        loop {
            // Nothing extra on the network while a picture is running.
            let playing = a.running.lock().as_ref().map(|r| r.fingerprint);
            let pins: Vec<Fingerprint> = a.trust.list().into_iter().map(|(f, _)| f).collect();
            if playing.is_none() && !pins.is_empty() {
                for f in search(DEFAULT_FIND_PORT, &pins, loopback(), Duration::from_millis(800)).await {
                    let Some(pin) = f.known.map(|i| pins[i]).filter(|_| f.port != 0) else { continue };
                    missed.insert(pin, 0);
                    if asked.get(&pin).is_none_or(|t| t.elapsed() > Duration::from_secs(300)) {
                        asked.insert(pin, Instant::now());
                        let about = ask_about(f.ip, DEFAULT_FIND_PORT, Duration::from_millis(700)).await;
                        learn(&a, &pin, f.ip, about.map(|x| x.macs).unwrap_or_default());
                    }
                }
                let now: Vec<Fingerprint> = pins
                    .iter()
                    .copied()
                    // One lost answer is no reason to switch the light off.
                    .filter(|p| missed.get_mut(p).is_some_and(|m| { *m += 1; *m <= 2 }))
                    .collect();
                *a.online.lock() = Some(now);
                let a = a.clone();
                if w.upgrade_in_event_loop(move |ui| list(&ui, &a)).is_err() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}

/// Sends the wake-up signal while the picture window tries to reconnect.
fn wake_beside(app: &Arc<App>, macs: Vec<Mac>, ip: Option<IpAddr>) {
    let a = app.clone();
    let t = app.rt.spawn(async move {
        for _ in 0..40 {
            let gone = a.running.lock().as_ref().is_none_or(|r| {
                r.last.lock().as_ref().is_some_and(|x| matches!(x.sample.state.as_str(), "connected" | "silent"))
            });
            if gone {
                return;
            }
            wake::send(&macs, ip, loopback());
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    if let Some(old) = app.waker.lock().replace(t) {
        old.abort();
    }
}

/// Sends the wake-up signal until the desktop answers, then connects.
fn wake_up(ui: &ClientWindow, app: &Arc<App>, id: &str) {
    let Some((pin, name)) = app.trust.list().into_iter().find(|(f, _)| f.to_string() == id) else { return };
    let saved = app.settings.lock().desktops.iter().find(|d| d.fingerprint == id).cloned().unwrap_or_default();
    let macs: Vec<Mac> = saved.macs.iter().filter_map(|m| parse_mac(m)).collect();
    let ip = saved.address.parse::<IpAddr>().ok();
    if app.running.lock().is_some() {
        ui.set_wake_sent(true);
        wake_beside(app, macs, ip);
        return;
    }
    ui.set_message("".into());
    ui.set_current(name.as_str().into());
    ui.set_wake_stage(0);
    ui.set_wake_time("".into());
    ui.set_state("waking".into());
    let (a, w, id) = (app.clone(), ui.as_weak(), id.to_string());
    let task = app.rt.spawn(async move {
        let pins = [pin];
        let start = Instant::now();
        let mut sent = 0;
        let mut on = false;
        // Once the desktop is on, give somebody time to sign in there.
        while start.elapsed() < Duration::from_secs(if on { 600 } else { 120 }) {
            if !on {
                sent += wake::send(&macs, ip, loopback());
            }
            let (found, seen) = tokio::join!(
                search(DEFAULT_FIND_PORT, &pins, loopback(), Duration::from_millis(1500)),
                async { on || wake::is_on(ip).await },
            );
            if found.iter().any(|f| f.known.is_some() && f.port != 0) {
                let _ = w.upgrade_in_event_loop(move |ui| open(&ui, &a, &id));
                return;
            }
            on = seen;
            let stage = if on { 2 } else { i32::from(sent > 0) };
            let time = format!("Waiting for {}", duration_words(start.elapsed().as_secs()));
            let _ = w.upgrade_in_event_loop(move |ui| {
                ui.set_wake_stage(stage);
                ui.set_wake_time(time.into());
            });
        }
        let text = if sent == 0 {
            "This laptop is not on a network, so it could not send the wake-up signal.".to_string()
        } else if on {
            format!("{name} is on, but Homewire did not start there. Sign in at the desktop and open Homewire.")
        } else {
            format!("{name} gave no sign within two minutes. If it is on, sign in there and open Homewire. If it stayed off, open Check on the desktop once it runs, and set up waking.")
        };
        let _ = w.upgrade_in_event_loop(move |ui| {
            ui.set_message(text.into());
            ui.set_state("idle".into());
        });
    });
    swap(app, task);
}

fn launch(app: &App, pin: Fingerprint, name: &str, hosts: Vec<SocketAddr>) -> Result<()> {
    let s = app.settings.lock().clone();
    let order = Order {
        pin: pin.to_string(),
        hosts,
        fullscreen: s.fullscreen,
        overlay: s.overlay,
        speed: s.speed,
        auto_mouse: s.auto_mouse,
        clipboard: s.clipboard,
        shortcuts: s.shortcuts,
        switch: s.switch,
        log_dir: s.log.then(|| app.dir.join("logs")),
    };
    let mut g = app.running.lock();
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .arg("--viewer")
        .arg(serde_json::to_string(&order)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot open the picture window")?;
    let stdin = child.stdin.take().context("no input pipe")?;
    let stdout = child.stdout.take().context("no output pipe")?;
    let stderr = child.stderr.take().context("no error pipe")?;
    let last = Arc::new(Mutex::new(None));
    let errors = Arc::new(Mutex::new(String::new()));
    {
        let last = last.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines() {
                let Ok(l) = l else { return };
                if let Ok(r) = serde_json::from_str::<Report>(&l) {
                    *last.lock() = Some(r);
                }
            }
        });
    }
    {
        let errors = errors.clone();
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            let mut r = stderr;
            while let Ok(n) = r.read(&mut b) {
                if n == 0 {
                    return;
                }
                let mut e = errors.lock();
                if e.len() < 16_384 {
                    e.push_str(&String::from_utf8_lossy(&b[..n]));
                }
            }
        });
    }
    *g = Some(Running {
        child,
        stdin,
        name: name.into(),
        fingerprint: pin,
        last,
        errors,
        history: Vec::new(),
        sampled: Instant::now(),
        saved: false,
    });
    Ok(())
}

fn tell(app: &App, c: Control) {
    if let Some(r) = app.running.lock().as_mut() {
        system::may_come_forward(r.child.id());
        if let Ok(j) = serde_json::to_string(&c) {
            let _ = writeln!(r.stdin, "{j}").and_then(|()| r.stdin.flush());
        }
    }
}

fn disconnect(app: &App) {
    tell(app, Control::Quit);
    let Some(mut r) = app.running.lock().take() else { return };
    // It says goodbye to the desktop first; a second is plenty.
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1500) {
        if matches!(r.child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = r.child.kill();
    let _ = r.child.wait();
}

/// Turns the engine's reasons into advice. The flag says the desktop refused.
fn advice(reason: &str) -> (bool, &'static str) {
    let has = |t: &str| reason.contains(t);
    if has("does not trust") || has("allowlist") {
        (true, "It does not know this laptop, or removed it. Pair again under Desktops.")
    } else if has("kill switch") {
        (true, "Somebody blocked all connections there. Homewire connects as soon as they are allowed again.")
    } else if has("different version") {
        (true, "Homewire there has another version. Use the programs from the same download on both computers.")
    } else if has("busy") {
        (true, "Another laptop is connected, or this one was disconnected there.")
    } else if has("does not answer") || has("timed out") || has("no route") || has("network changed") {
        (false, "It does not answer yet. Is it on, and does Homewire there say it is ready?")
    } else {
        (false, "")
    }
}

fn update(ui: &ClientWindow, app: &Arc<App>) {
    let mut g = app.running.lock();
    let Some(r) = g.as_mut() else { return };
    if let Ok(Some(status)) = r.child.try_wait() {
        let why = r.errors.lock().lines().last().unwrap_or_default().to_string();
        ui.set_message(if status.success() || why.is_empty() {
            "".into()
        } else if why.contains("ended at the desktop") {
            format!("{} ended the connection.", r.name).into()
        } else { format!("The picture window closed: {why}").into() });
        ui.set_state("idle".into());
        *g = None;
        drop(g);
        list(ui, app);
        return;
    }
    let Some(rep) = r.last.lock().clone() else { return };
    let x = &rep.sample;
    let id = r.fingerprint.to_string();
    ui.set_current_wakes(app.settings.lock().desktops.iter().any(|d| d.fingerprint == id && !d.macs.is_empty()));
    ui.set_current(r.name.as_str().into());
    let up = matches!(x.state.as_str(), "connected" | "silent");
    let (refused, hint) = advice(&x.last_disconnect);
    let state = if up {
        "connected"
    } else if refused {
        "refused"
    } else if x.disconnects > 0 {
        "reconnecting"
    } else {
        "connecting"
    };
    if up {
        ui.set_wake_sent(false);
    }
    ui.set_state(state.into());
    ui.set_hint(hint.into());
    // Keep what was last known while the connection is down.
    for (kind, set) in [
        (link_named(&x.host_link_type), ClientWindow::set_desk_link as fn(&ClientWindow, Link)),
        (link_named(&x.link_type), ClientWindow::set_lap_link),
    ] {
        if up && kind != Link::Unknown {
            set(ui, kind);
        }
    }
    ui.set_link(match (link_named(&x.link_type), link_named(&x.host_link_type)) {
        (Link::Cable, Link::Cable) => "Both computers use a cable. ".into(),
        (Link::Wifi, Link::Wifi) => "Both computers use Wi-Fi. ".into(),
        (Link::Wifi, Link::Cable) => "This laptop uses Wi-Fi, the desktop a cable. ".into(),
        (Link::Cable, Link::Wifi) => "This laptop uses a cable, the desktop Wi-Fi. ".into(),
        _ => "".into(),
    });
    ui.set_fps(if up && x.decode_fps < 1.0 { "Still picture".into() } else { format!("{:.0}", x.decode_fps).into() });
    ui.set_delay(if up { delay_words(x.rtt_ms).into() } else { "No answer".into() });
    ui.set_traffic(format!("{:.1} Mbit/s", x.recv_mbps).into());
    ui.set_quality(quality_words(&x.tier_name).into());
    ui.set_cpu(format!("{:.0}%", x.client_cpu / homewire_proto::proc::cores() as f32).into());
    let mut d = Vec::new();
    let plural = |n: u64, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    if x.migrations > 0 {
        d.push(plural(x.migrations, "switch between networks without a break", "switches between networks without a break"));
    }
    if x.disconnects > 0 {
        let n = plural(x.disconnects, "interruption", "interruptions");
        // While one is going on, its length is not known.
        d.push(if up { format!("{n}, the last for {:.1} s", x.last_outage_ms / 1000.0) } else { n });
    }
    ui.set_drops(if d.is_empty() { "".into() } else { (d.join(". ") + ".").into() });
    ui.set_tier(rep.tier_lock.map_or(0, |t| i32::from(t) + 1));
    ui.set_fullscreen(rep.view.fullscreen);
    ui.set_overlay(rep.view.overlay);
    ui.set_mouse(rep.view.mouse_captured);
    ui.set_clip_on(rep.clipboard);
    ui.set_laptop_control(rep.view.laptop_control);
    if r.sampled.elapsed() >= Duration::from_secs(1) {
        r.sampled = Instant::now();
        r.history.push(if up { (x.rtt_ms / 80.0).clamp(0.0, 1.0) } else { 1.0 });
        if r.history.len() > 60 {
            r.history.remove(0);
        }
        // Filled from the right, so the newest is always in the same place.
        let mut h = vec![0.0; 60 - r.history.len()];
        h.extend_from_slice(&r.history);
        ui.set_history(model(h));
    }
    if up && !r.saved {
        r.saved = true;
        let ip = x.host_addr.parse::<SocketAddr>().map(|a| a.ip().to_string()).unwrap_or_default();
        if let Ok(ip) = ip.parse::<IpAddr>() {
            ui.set_versions("".into());
            ui.set_versions_differ(false);
            let w = ui.as_weak();
            app.rt.spawn(async move {
                let v = ask_about(ip, DEFAULT_FIND_PORT, Duration::from_secs(3)).await.map(|a| a.version);
                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_versions_differ(v.as_deref() != Some(VERSION));
                    ui.set_versions(both_versions(v.as_deref()).into());
                });
            });
        }
        remember(app, &r.fingerprint, &ip, Some(&rep.macs));
    }
}

fn connect(ui: &ClientWindow, app: &Arc<App>) {
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_connect(move |id| {
            if let Some(ui) = w.upgrade() {
                open(&ui, &a, &id);
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_wake(move |id| {
            if let Some(ui) = w.upgrade() {
                wake_up(&ui, &a, &id);
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_disconnect(move || {
            if let Some(t) = a.adding.lock().take() {
                t.abort(); // a wake-up that is being cancelled
            }
            let (w, a) = (w.clone(), a.clone());
            // Off the window's thread, so it does not freeze meanwhile.
            std::thread::spawn(move || {
                disconnect(&a);
                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_state("idle".into());
                    list(&ui, &a);
                });
            });
        });
    }
    {
        let a = app.clone();
        ui.on_control(move |c| {
            tell(&a, match c.as_str() {
                "fullscreen" => Control::ToggleFullscreen,
                "monitor" => Control::NextMonitor,
                "clipboard" => Control::ToggleClipboard,
                "mouse" => Control::ToggleMouse,
                "overlay" => Control::ToggleOverlay,
                "switch" => Control::SwitchControl,
                "taskmanager" => Control::TaskManager,
                _ => Control::Refresh,
            });
        });
    }
    {
        let a = app.clone();
        ui.on_pick_tier(move |i| tell(&a, Control::Tier(u8::try_from(i - 1).ok())));
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_forget(move |id| {
            if let Ok(f) = id.parse() {
                let _ = a.trust.remove(&f);
                let mut s = a.settings.lock();
                s.desktops.retain(|d| d.fingerprint != id.as_str());
                save(&a.dir, &*s);
            }
            if let Some(ui) = w.upgrade() {
                list(&ui, &a);
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_settings_changed(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut s = a.settings.lock();
            s.fullscreen = ui.get_start_fullscreen();
            s.overlay = ui.get_start_overlay();
            let (speed, auto) = (s.speed != ui.get_show_speed(), s.auto_mouse != ui.get_auto_mouse());
            s.speed = ui.get_show_speed();
            s.auto_mouse = ui.get_auto_mouse();
            s.clipboard = ui.get_start_clipboard();
            s.updates = ui.get_look_for_updates();
            s.log = ui.get_keep_log();
            let switch = SWITCHES[(ui.get_switch_key().max(0) as usize).min(2)];
            let (keys, key) = (s.shortcuts != ui.get_syskeys(), s.switch != switch);
            s.shortcuts = ui.get_syskeys();
            s.switch = switch;
            save(&a.dir, &*s);
            drop(s);
            // These also take effect in an open picture.
            if speed {
                tell(&a, Control::Speed(ui.get_show_speed()));
            }
            if auto {
                tell(&a, Control::AutoMouse(ui.get_auto_mouse()));
            }
            if keys {
                tell(&a, Control::ToggleSystemKeys);
            }
            if key {
                tell(&a, Control::SetSwitchKey(switch));
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_theme_changed(move || {
            let Some(ui) = w.upgrade() else { return };
            let t = ui.global::<Theme>();
            let mut s = a.settings.lock();
            s.appearance = Appearance { theme: t.get_choice(), calm: t.get_calm() };
            save(&a.dir, &*s);
        });
    }
    {
        let a = app.clone();
        ui.on_open_logs(move || {
            let d = a.dir.join("logs");
            let _ = std::fs::create_dir_all(&d);
            system::open_folder(&d);
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_add(move || {
            if let Some(ui) = w.upgrade() {
                ui.set_nearby(model(Vec::new()));
                ui.set_adding("search".into());
                look(&a, ui.as_weak());
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_add_cancel(move || {
            a.answer.lock().take();
            if let Some(t) = a.adding.lock().take() {
                t.abort();
            }
            if let Some(ui) = w.upgrade() {
                ui.set_adding("none".into());
                list(&ui, &a);
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_add_pick(move |address| {
            if let Some(ui) = w.upgrade() {
                ui.set_adding("busy".into());
                pair(&a, ui.as_weak(), address.trim().to_string());
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_add_answer(move |yes| {
            if let Some(t) = a.answer.lock().take() {
                let _ = t.send(yes);
            }
            if let (Some(ui), true) = (w.upgrade(), yes) {
                ui.set_adding("answered".into());
            }
        });
    }
}

fn swap(app: &App, t: JoinHandle<()>) {
    if let Some(old) = app.adding.lock().replace(t) {
        old.abort();
    }
}

/// Lists desktops that are waiting to be paired, until something is chosen.
fn look(app: &Arc<App>, w: Weak<ClientWindow>) {
    let t = app.rt.spawn(async move {
        let mut shown: Option<(Vec<(String, String)>, String)> = None;
        let mut versions: HashMap<IpAddr, Option<String>> = Default::default();
        loop {
            let mut now: Vec<(String, String)> = Vec::new();
            let mut busy = String::new();
            for f in search(DEFAULT_FIND_PORT, &[], loopback(), Duration::from_millis(900)).await {
                if f.pairing.is_none() {
                    busy = f.ip.to_string();
                }
                // A desktop with cable and Wi-Fi answers twice; once is enough.
                if let Some((_, n)) = f.pairing.filter(|(_, n)| !now.iter().any(|(m, _)| m == n)) {
                    now.push((homewire_proto::compare::clean_name(&n), f.ip.to_string()));
                    if let std::collections::hash_map::Entry::Vacant(e) = versions.entry(f.ip) {
                        e.insert(ask_about(f.ip, DEFAULT_FIND_PORT, Duration::from_millis(700)).await.map(|a| a.version));
                    }
                }
            }
            let new = Some((now.clone(), busy.clone()));
            if new != shown {
                shown = new;
                let versions = versions.clone();
                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_not_waiting(busy.into());
                    ui.set_nearby(model(now.into_iter().map(|(n, a)| {
                        let v = a.parse().ok().and_then(|ip: IpAddr| versions.get(&ip).cloned().flatten());
                        Nearby { name: n.into(), version: v.unwrap_or_default().into(), address: a.into() }
                    }).collect()));
                });
            }
        }
    });
    swap(app, t);
}

fn both_versions(desktop: Option<&str>) -> String {
    match desktop {
        Some(v) if v == VERSION => format!("Both computers run Homewire {v}."),
        Some(v) => format!("This laptop runs Homewire {VERSION}, the desktop {v}. Use the same version on both."),
        None => format!("This laptop runs Homewire {VERSION}, the desktop probably an older version."),
    }
}

/// What stands between this laptop and the desktop, as far as it can be told.
async fn why_not(ip: IpAddr, e: &anyhow::Error) -> String {
    eprintln!("pairing with {ip}: {e:#}");
    if !homewire_proto::net::is_lan(ip) {
        return format!("{ip} is not an address on a home network. The desktop shows its address under Check.");
    }
    match ask(ip, DEFAULT_FIND_PORT, Duration::from_secs(2)).await {
        Some(f) if f.pairing.is_none() => format!(
            "Homewire runs at {ip} and can be reached, but it is not waiting for a laptop. On the desktop, choose Pair a laptop, leave that window open, and try again."
        ),
        Some(_) => {
            let v = ask_about(ip, DEFAULT_FIND_PORT, Duration::from_secs(1)).await.map(|a| a.version);
            format!("The desktop can be reached, but pairing failed: {e:#}. {}", both_versions(v.as_deref()))
        }
        None => format!(
            "Nothing answers at {ip}. On the desktop: is Homewire open, is this address right, and does Check show the firewall as fine? Security software there, such as ESET, can block it too."
        ),
    }
}

fn pair(app: &Arc<App>, w: Weak<ClientWindow>, address: String) {
    let a = app.clone();
    let t = app.rt.spawn(async move {
        let fail = |text: String| {
            let _ = w.upgrade_in_event_loop(move |ui| {
                ui.set_pair_error(text.into());
                ui.set_adding("error".into());
            });
        };
        let Ok(ip) = address.parse::<IpAddr>() else {
            return fail(format!("{address} is not an address. It looks like 192.168.1.20 and is shown on the desktop."));
        };
        let (tx, rx) = oneshot::channel();
        *a.answer.lock() = Some(tx);
        let w2 = w.clone();
        let show = move |name: String, digits: String| {
            let _ = w2.upgrade_in_event_loop(move |ui| {
                ui.set_pair_name(name.into());
                ui.set_digits(characters(&digits));
                ui.set_adding("show".into());
            });
        };
        let at = SocketAddr::new(ip, DEFAULT_PAIR_PORT);
        match homewire_client::pair::compare(&a.id, &a.trust, at, &computer_name(), show, rx).await {
            Ok(Some((name, f))) => {
                remember(&a, &f, &ip.to_string(), None);
                // Wake is offered right away, not only after a first visit.
                if let Some(x) = ask_about(ip, DEFAULT_FIND_PORT, Duration::from_secs(2)).await {
                    learn(&a, &f, ip, x.macs);
                }
                let known = a.clone();
                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.set_pair_name(name.into());
                    ui.set_adding("done".into());
                    list(&ui, &known);
                });
            }
            Ok(None) => fail("The numbers were not confirmed on both computers. Nothing was changed.".into()),
            Err(e) => fail(if format!("{e:#}").contains("cancelled") {
                "The desktop cancelled. Nothing was changed.".into()
            } else {
                why_not(ip, &e).await
            }),
        }
    });
    swap(app, t);
}
