#![windows_subsystem = "windows"]
//! The desktop app: shares this screen with paired laptops.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use homewire_app::settings::{load, save, Appearance, HostSettings, HEIGHTS, MBITS};
use homewire_app::{characters, computer_name, delay_words, duration_words, encoder_words, folder, link, loopback, model, quality_words, system, watch_own_link, Check, HostWindow, Known, Link, Theme};
use homewire_host::abr::Limits;
use homewire_host::pair::{compare, CompareEvent};
use homewire_host::platform::Platform;
use homewire_host::server::{Host, HostConfig};
use homewire_proto::discover::{VERSION, Offer, Responder};
use homewire_proto::identity::{Identity, TrustStore};
use homewire_proto::net::{lan_interfaces, LinkKind};
use homewire_proto::telemetry::unix_ms;
use homewire_proto::{DEFAULT_FIND_PORT, DEFAULT_PAIR_PORT};
use parking_lot::Mutex;
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode, Weak};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

enum Sharing {
    Off,
    Starting,
    On(Arc<Host>),
    Failed(String),
}

struct App {
    rt: Runtime,
    dir: PathBuf,
    id: Identity,
    trust: TrustStore,
    offer: Arc<Offer>,
    settings: Mutex<HostSettings>,
    /// The settings the running host was started with.
    running: Mutex<Option<HostSettings>>,
    sharing: Mutex<Sharing>,
    pairing: Mutex<Option<(JoinHandle<()>, mpsc::Sender<bool>)>>,
    checks: Mutex<Vec<Check>>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = system::helper(&args) {
        std::process::exit(code);
    }
    let dir = folder("host");
    let has = |a: &str| args.iter().any(|x| x == a);
    let mut background = has("--background");
    // The previous version may still be closing.
    let mut replace = has("--updated");
    homewire_app::update::tidy();
    system::note_version();
    if has("--full") {
        // Started by the task, which cannot pass anything on.
        let note = std::fs::read_to_string(dir.join(START_NOTE)).unwrap_or_default();
        let _ = std::fs::remove_file(dir.join(START_NOTE));
        background |= note.contains("background");
        replace = note.contains("replace");
        system::move_autostart_here();
    } else if !system::has_full_control() && system::full_control() {
        let newer = system::newer_than_installed()
            && system::run_elevated(&format!("--full-control \"{}\"", system::user())).unwrap_or(false);
        if hand_over(&dir, background, newer) {
            return;
        }
    }
    if !system::only_copy(TITLE, replace) {
        return;
    }
    if let Err(e) = run(background) {
        homewire_app::fail(&e);
    }
}

/// The title of the window, by which copies find each other.
const TITLE: &str = "Homewire on this desktop";
const START_NOTE: &str = "start.txt";

/// Lets the copy with administrator rights take over.
fn hand_over(dir: &std::path::Path, background: bool, replace: bool) -> bool {
    let mut note = String::new();
    if background {
        note += "background ";
    }
    if replace {
        note += "replace";
    }
    let _ = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(START_NOTE), note));
    let ok = system::start_with_full_control();
    if !ok {
        let _ = std::fs::remove_file(dir.join(START_NOTE));
    }
    ok
}

fn platform() -> Arc<dyn Platform> {
    #[cfg(windows)]
    if std::env::var_os("HOMEWIRE_TEST_PICTURE").is_none() {
        use homewire_host::win::{Source, WindowsPlatform};
        let s = if std::env::var_os("HOMEWIRE_GDI").is_some() { Source::Gdi } else { Source::Auto };
        return Arc::new(WindowsPlatform::new(s));
    }
    Arc::new(homewire_host::soft::TestPlatform::new(1920, 1080))
}

fn run(background: bool) -> Result<()> {
    #[cfg(windows)]
    {
        homewire_host::win::become_dpi_aware();
        // SAFETY: asks for 1 ms timers; frame pacing needs them.
        unsafe {
            windows::Win32::Media::timeBeginPeriod(1);
        }
    }
    let dir = folder("host");
    let (id, _) = Identity::load_or_create(&dir, "homewire host")?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    let offer = Arc::new(Offer::new(id.fingerprint(), computer_name()));
    let _responder = {
        let _in = rt.enter();
        Responder::start(DEFAULT_FIND_PORT, loopback(), offer.clone())
    };
    let app = Arc::new(App {
        trust: TrustStore::new(&dir),
        settings: Mutex::new(load(&dir)),
        running: Mutex::new(None),
        sharing: Mutex::new(Sharing::Off),
        pairing: Mutex::new(None),
        checks: Mutex::new(Vec::new()),
        rt,
        dir,
        id,
        offer,
    });

    let ui = HostWindow::new().context("cannot open a window")?;
    fill(&ui, &app);
    connect(&ui, &app);
    refresh_laptops(&ui, &app);
    start(&app);
    quick_checks(&app, ui.as_weak());

    #[cfg(windows)]
    {
        let a = app.clone();
        homewire_host::win::hotkey::on_kill_switch(move || {
            if let Sharing::On(h) = &*a.sharing.lock() {
                h.toggle_lock();
            }
        });
    }

    {
        let a = app.clone();
        homewire_app::updates!(HostWindow, &ui, "HomewireHost.exe", move || a.settings.lock().updates);
    }
    watch_own_link(ui.as_weak(), HostWindow::set_own_link);
    let timer = Timer::default();
    {
        let (w, app) = (ui.as_weak(), app.clone());
        timer.start(TimerMode::Repeated, Duration::from_millis(400), move || {
            if let Some(ui) = w.upgrade() {
                update(&ui, &app);
            }
        });
    }
    update(&ui, &app);
    ui.show()?;
    if background {
        ui.window().set_minimized(true);
    }
    slint::run_event_loop()?;
    drop(timer);
    if let Some((t, _)) = app.pairing.lock().take() {
        t.abort();
    }
    stop(&app);
    Ok(())
}

fn fill(ui: &HostWindow, app: &App) {
    let s = app.settings.lock().clone();
    let t = ui.global::<Theme>();
    t.set_choice(s.appearance.theme);
    t.set_calm(s.appearance.calm);
    ui.set_monitor(s.monitor as i32);
    ui.set_resolution(s.resolution as i32);
    ui.set_bandwidth(s.bandwidth as i32);
    ui.set_control(s.control);
    ui.set_clipboard(s.clipboard);
    ui.set_look_for_updates(s.updates);
    ui.set_autostart(system::autostart());
    ui.set_full_control(system::full_control());
    ui.set_unsupported(!system::SUPPORTED);
    let n = platform().monitor_count();
    ui.set_monitors(model((1..=n).map(|i| if i == 1 { "Main".into() } else { format!("Screen {i}").into() }).collect()));
    ui.set_address(address().into());
}

fn address() -> String {
    lan_interfaces(loopback()).first().map(|i| i.ip.to_string()).unwrap_or_default()
}

fn start(app: &Arc<App>) {
    let settings = app.settings.lock().clone();
    *app.sharing.lock() = Sharing::Starting;
    *app.running.lock() = Some(settings.clone());
    let app2 = app.clone();
    app.rt.spawn(async move {
        let mut cfg = HostConfig::new(app2.dir.clone());
        cfg.name = computer_name();
        cfg.allow_loopback = loopback();
        cfg.limits = Limits {
            max_fps: 60,
            max_kbps: MBITS[settings.bandwidth.min(MBITS.len() - 1)] * 1000,
            max_height: HEIGHTS[settings.resolution.min(HEIGHTS.len() - 1)],
        };
        cfg.clipboard = settings.clipboard;
        cfg.input = settings.control;
        cfg.monitor = settings.monitor;
        cfg.offer = Some(app2.offer.clone());
        let r = Host::start(cfg, platform()).await;
        *app2.sharing.lock() = match r {
            Ok(h) => Sharing::On(Arc::new(h)),
            Err(_) if lan_interfaces(loopback()).is_empty() => {
                Sharing::Failed("This desktop is not connected to a home network. Plug in the cable or join your Wi-Fi, then start again.".into())
            }
            Err(e) => {
                let e = format!("{e:#}");
                Sharing::Failed(if e.contains("no LAN address could be opened") {
                    "Another copy of Homewire is probably open. Close it, then start again.".into()
                } else {
                    e
                })
            }
        };
    });
}

fn stop(app: &App) {
    let old = std::mem::replace(&mut *app.sharing.lock(), Sharing::Off);
    *app.running.lock() = None;
    if let Sharing::On(h) = old {
        app.rt.block_on(h.shutdown());
    }
}

fn refresh_laptops(ui: &HostWindow, app: &App) {
    let v = app
        .trust
        .list()
        .into_iter()
        .map(|(f, n)| Known { name: n.into(), id: f.to_string().into(), short: f.short().into() })
        .collect();
    ui.set_laptops(model(v));
}

fn connect(ui: &HostWindow, app: &Arc<App>) {
    let with = |f: fn(&HostWindow, &Arc<App>)| {
        let (w, a) = (ui.as_weak(), app.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                f(&ui, &a);
                update(&ui, &a);
            }
        }
    };
    fn host(a: &App, f: impl FnOnce(&Host)) {
        if let Sharing::On(h) = &*a.sharing.lock() {
            f(h);
        }
    }
    ui.on_share_start(with(|_, a| start(a)));
    ui.on_share_stop(with(|_, a| stop(a)));
    ui.on_lock(with(|_, a| host(a, |h| h.set_locked(true))));
    ui.on_unlock(with(|_, a| host(a, |h| h.set_locked(false))));
    ui.on_disconnect(with(|_, a| host(a, Host::disconnect)));
    ui.on_pair(with(pair));
    ui.on_pair_cancel(with(|ui, a| {
        if let Some((t, _)) = a.pairing.lock().take() {
            t.abort();
        }
        a.offer.pairing.store(0, Relaxed);
        ui.set_pairing("none".into());
        refresh_laptops(ui, a);
    }));
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_pair_answer(move |yes| {
            if let Some((_, d)) = a.pairing.lock().as_ref() {
                let _ = d.try_send(yes);
            }
            if let (Some(ui), true) = (w.upgrade(), yes) {
                ui.set_pairing("answered".into());
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_forget(move |id| {
            if let Ok(f) = id.parse() {
                // A running session of that laptop ends within a second.
                let _ = a.trust.remove(&f);
            }
            if let Some(ui) = w.upgrade() {
                refresh_laptops(&ui, &a);
            }
        });
    }
    ui.on_settings_changed(with(|ui, a| {
        let mut s = a.settings.lock();
        s.monitor = ui.get_monitor().max(0) as usize;
        s.resolution = ui.get_resolution().max(0) as usize;
        s.bandwidth = ui.get_bandwidth().max(0) as usize;
        s.control = ui.get_control();
        s.clipboard = ui.get_clipboard();
        s.updates = ui.get_look_for_updates();
        save(&a.dir, &*s);
    }));
    ui.on_theme_changed(with(|ui, a| {
        let t = ui.global::<Theme>();
        let mut s = a.settings.lock();
        s.appearance = Appearance { theme: t.get_choice(), calm: t.get_calm() };
        save(&a.dir, &*s);
    }));
    ui.on_autostart_changed(with(|ui, _| {
        let _ = system::set_autostart(ui.get_autostart());
        ui.set_autostart(system::autostart());
    }));
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_full_control_changed(move |on| {
            let (w, a) = (w.clone(), a.clone());
            // Waits for the user's answer to Windows' question.
            std::thread::spawn(move || {
                let r = if on {
                    system::run_elevated(&format!("--full-control \"{}\"", system::user()))
                } else {
                    system::run_elevated("--no-full-control")
                };
                let _ = w.upgrade_in_event_loop(move |ui| {
                    let mut problem = r.as_ref().err().map(|e| format!("That did not work: {e:#}."));
                    if on && r.is_ok_and(|yes| yes) && !system::has_full_control() {
                        // The new copy closes this one once it is there.
                        if hand_over(&a.dir, false, true) {
                            return;
                        }
                        problem = Some("Windows did not start Homewire again. Close it and open it once more.".into());
                    }
                    ui.set_full_control(system::full_control());
                    if let Some(p) = problem {
                        ui.set_check_note(p.into());
                        ui.set_page(2);
                    }
                    quick_checks(&a, ui.as_weak());
                });
            });
        });
    }
    ui.on_run_checks(with(full_checks));
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.on_fix(move |i| {
            let action = a.checks.lock().get(i as usize).map(|c| c.action.to_string());
            let chore: fn() -> anyhow::Result<bool> = match action.as_deref() {
                Some("Allow") => || system::run_elevated("--setup-firewall"),
                Some("Make private") => || system::run_elevated("--trust-networks"),
                Some("Set up") => || system::run_elevated("--setup-wake"),
                Some(STOP_ASKING) => || system::ask_sign_in(false),
                Some(ASK_AGAIN) => || system::ask_sign_in(true),
                Some("Turn on") => {
                    if let Some(ui) = w.upgrade() {
                        ui.set_check_note("".into());
                        ui.invoke_full_control_changed(true);
                    }
                    return;
                }
                _ => return,
            };
            if let Some(ui) = w.upgrade() {
                ui.set_check_note("".into());
            }
            let (w, a) = (w.clone(), a.clone());
            std::thread::spawn(move || {
                let done = chore();
                quick_checks(&a, w.clone());
                if let Err(e) = done {
                    let _ = w.upgrade_in_event_loop(move |ui| ui.set_check_note(format!("That did not work: {e:#}.").into()));
                }
            });
        });
    }
    ui.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    {
        let w = ui.as_weak();
        ui.on_minimize(move || {
            if let Some(ui) = w.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let (w, a) = (ui.as_weak(), app.clone());
        ui.window().on_close_requested(move || {
            let busy = matches!(&*a.sharing.lock(), Sharing::On(_));
            match w.upgrade() {
                Some(ui) if busy && !ui.get_ask_close() && !a.trust.list().is_empty() => {
                    ui.set_ask_close(true);
                    CloseRequestResponse::KeepWindowShown
                }
                _ => {
                    let _ = slint::quit_event_loop();
                    CloseRequestResponse::HideWindow
                }
            }
        });
    }
}

fn update(ui: &HostWindow, app: &App) {
    let g = app.sharing.lock();
    let mut state = "off";
    match &*g {
        Sharing::Off => {}
        Sharing::Starting => state = "starting",
        Sharing::Failed(e) => {
            state = "error";
            ui.set_message(e.as_str().into());
        }
        Sharing::On(h) => {
            state = "ready";
            if h.locked() {
                state = "locked";
            } else if let Some(p) = h.peer() {
                state = "connected";
                let t = &p.telemetry;
                let ip = p.address.parse::<SocketAddr>().map(|a| a.ip()).or_else(|_| p.address.parse::<std::net::IpAddr>());
                let version = ip.ok().and_then(|ip| app.offer.laptops.lock().get(&ip).cloned());
                ui.set_versions_differ(version.as_deref().is_some_and(|v| v != VERSION));
                ui.set_versions(match version {
                    Some(v) if v == VERSION => format!("Both computers run Homewire {v}."),
                    Some(v) => format!("This desktop runs Homewire {VERSION}, the laptop {v}. Use the same version on both."),
                    None => format!("This desktop runs Homewire {VERSION}."),
                }.into());
                ui.set_laptop(p.name.into());
                ui.set_desk_link(link(t.link.kind));
                ui.set_lap_link(if p.wifi { Link::Wifi } else { Link::Cable });
                ui.set_since(duration_words(unix_ms().saturating_sub(p.since_unix_ms) / 1000).into());
                // A still screen sends nothing; "0" would look like a fault.
                ui.set_fps(if t.encode_fps < 1.0 { "Still picture".into() } else { format!("{:.0}", t.encode_fps).into() });
                ui.set_delay(delay_words(p.rtt_ms).into());
                ui.set_traffic(format!("{:.1} Mbit/s", p.sent_mbps).into());
                ui.set_quality(quality_words(&t.tier_name).into());
                ui.set_encoder(encoder_words(&t.encoder).into());
            } else if let Some(n) = h.waiting_for() {
                state = "away";
                ui.set_laptop(n.into());
            }
        }
    }
    ui.set_state(state.into());
    let differs = app.running.lock().as_ref().is_some_and(|r| {
        let mut now = app.settings.lock().clone();
        now.appearance = r.appearance;
        now.updates = r.updates;
        now != *r
    });
    ui.set_restart_needed(differs);
    ui.set_address(address().into());
}

fn pair(ui: &HostWindow, app: &Arc<App>) {
    if let Some((t, _)) = app.pairing.lock().take() {
        t.abort();
    }
    ui.set_pairing("waiting".into());
    let addrs: Vec<SocketAddr> = lan_interfaces(loopback()).iter().map(|i| SocketAddr::new(i.ip, DEFAULT_PAIR_PORT)).collect();
    let (etx, mut erx) = mpsc::channel(8);
    let (dtx, drx) = mpsc::channel(8);
    let (a, w) = (app.clone(), ui.as_weak());
    let task = app.rt.spawn(async move {
        a.offer.pairing.store(DEFAULT_PAIR_PORT, Relaxed);
        let name = computer_name();
        let work = compare(&a.id, &addrs, &a.trust, &name, Duration::from_secs(300), etx, drx);
        tokio::pin!(work);
        let end = loop {
            tokio::select! {
                r = &mut work => break r,
                Some(e) = erx.recv() => show(&w, e),
            }
        };
        while let Ok(e) = erx.try_recv() {
            show(&w, e);
        }
        a.offer.pairing.store(0, Relaxed);
        if let Err(e) = end {
            let e = format!("{e:#}");
            let text = if e.contains("cannot bind") { "Another program is using the pairing port. Close other copies of Homewire.".to_string() } else { capital(&e) + "." };
            let _ = w.upgrade_in_event_loop(move |ui| {
                ui.set_pair_error(text.into());
                ui.set_pairing("error".into());
            });
        }
    });
    *app.pairing.lock() = Some((task, dtx));
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn show(w: &Weak<HostWindow>, e: CompareEvent) {
    let _ = w.upgrade_in_event_loop(move |ui| match e {
        CompareEvent::Show { name, digits } => {
            ui.set_pair_name(name.into());
            ui.set_digits(characters(&digits));
            ui.set_pairing("show".into());
            // The person may be at the laptop with this window minimised.
            ui.window().set_minimized(false);
        }
        CompareEvent::Withdrawn => ui.set_pairing("waiting".into()),
        CompareEvent::Paired { name } => {
            ui.set_pair_name(name.into());
            ui.set_pairing("done".into());
        }
    });
}

fn check(title: &str, detail: impl Into<slint::SharedString>, state: i32, action: &str) -> Check {
    Check { title: title.into(), detail: detail.into(), state, action: action.into() }
}

const STOP_ASKING: &str = "Stop asking";
const ASK_AGAIN: &str = "Ask again";

fn network_checks() -> Vec<Check> {
    let mut v = Vec::new();
    let list = lan_interfaces(loopback());
    match list.first() {
        Some(i) => {
            let how = match i.link.kind {
                LinkKind::Ethernet => "by cable",
                LinkKind::WiFi => "by Wi-Fi. A cable makes the picture steadier",
                _ => "through a virtual or other adapter",
            };
            v.push(check("On your home network", format!("Connected {how}. Address {}.", i.ip), 1, ""));
        }
        None => v.push(check("No home network", "Plug in the cable or join your Wi-Fi.", 3, "")),
    }
    if system::SUPPORTED {
        if system::firewall_ok() {
            v.push(check("Firewall lets your laptop in", "Only this program, only from your own network.", 1, ""));
        } else {
            v.push(check("Firewall blocks your laptop", "Windows has to let Homewire answer computers on your own network. Nothing is opened to the internet.", 2, "Allow"));
        }
        if let Some(w) = system::wake_status() {
            v.push(if !w.cable {
                check("Waking needs a network cable", "Your laptop can switch this desktop on over the network, as long as the desktop is on a cable.", 0, "")
            } else if w.card && !w.fast_startup {
                check("Your laptop can wake this desktop", "Windows is set up. If the desktop does not react, look for Wake-on-LAN in its BIOS and switch it on there.", 1, "")
            } else {
                check(
                    "Your laptop cannot wake this desktop yet",
                    "Set up switches on Wake-on-LAN in the network card and switches off Fast Startup, which would block it after shutting down. The network may drop for a few seconds.",
                    0,
                    "Set up",
                )
            });
        }
        match system::sign_in_after_sleep() {
            Some(true) => v.push(check(
                "Windows asks you to sign in after sleep",
                "The laptop cannot show that page, so after waking somebody has to go to the desktop. Stop asking opens the desktop directly. Anyone in the room can then use it after it wakes.",
                0,
                STOP_ASKING,
            )),
            Some(false) => v.push(check(
                "No sign-in page after sleep",
                "After waking, your laptop is back by itself. Windows still asks when you locked the desktop yourself or shut it down, so choose Sleep.",
                1,
                ASK_AGAIN,
            )),
            None => {}
        }
        v.push(if system::elevated() && !system::full_control() {
            check(
                "Your laptop can control every window for now",
                "Also Task Manager and others that run as administrator, until you close Homewire. Turn on keeps it that way.",
                1,
                "Turn on",
            )
        } else if system::elevated() {
            check("Your laptop can control every window", "Also Task Manager, installers and others that run as administrator.", 1, "")
        } else if system::full_control() {
            check("Some windows ignore your laptop", "Your Windows account is not an administrator, so Task Manager and similar windows stay out of reach.", 0, "")
        } else {
            check(
                "Some windows ignore your laptop",
                "While Task Manager, an installer or another administrator window is in front, clicks and keys from the laptop do nothing.",
                2,
                "Turn on",
            )
        });
        let public: Vec<String> = system::networks().into_iter().filter(|n| n.public).map(|n| n.name).collect();
        if !public.is_empty() {
            v.push(check(
                "Windows treats this network as public",
                format!("On public networks Windows keeps everyone out. If {} is your home network, make it private.", public.join(" and ")),
                2,
                "Make private",
            ));
        }
    }
    v
}

fn publish(app: &App, w: &Weak<HostWindow>, v: Vec<Check>, done: bool) {
    *app.checks.lock() = v.clone();
    let _ = w.upgrade_in_event_loop(move |ui| {
        ui.set_needs_attention(v.iter().any(|c| c.state >= 2 && !c.action.is_empty()));
        ui.set_checks(model(v));
        if done {
            ui.set_checking(false);
        }
    });
}

/// Network and firewall only; harmless to run at any time.
fn first_checks() -> Vec<Check> {
    let a = address();
    let mut v = vec![if a.is_empty() {
        check("Not on a home network", format!("Connect this computer by cable or Wi-Fi. It runs Homewire {VERSION}."), 3, "")
    } else {
        check(&format!("This desktop's address is {a}"), format!("Type it on the laptop if the laptop finds nothing. This computer runs Homewire {VERSION}; the laptop should run the same."), 1, "")
    }];
    v.extend(network_checks());
    v
}

fn quick_checks(app: &Arc<App>, w: Weak<HostWindow>) {
    let app = app.clone();
    std::thread::spawn(move || {
        let mut v = first_checks();
        // Keep what is known about the graphics card.
        let old = app.checks.lock().iter().find(|c| c.title.contains("video")).cloned();
        v.push(old.unwrap_or_else(|| check("Making the video", "Not tested yet. Choose Check now.", 0, "")));
        publish(&app, &w, v, true);
    });
}

fn full_checks(ui: &HostWindow, app: &Arc<App>) {
    ui.set_checking(true);
    let (app, w) = (app.clone(), ui.as_weak());
    std::thread::spawn(move || {
        let mut v = first_checks();
        let live = match &*app.sharing.lock() {
            Sharing::On(h) => h.peer().map(|p| p.telemetry.encoder),
            _ => None,
        };
        let monitor = app.settings.lock().monitor;
        let r = match live {
            // The screen can only be captured once at a time.
            Some(e) => Ok((e, None)),
            None => homewire_host::probe::run(platform().as_ref(), monitor, Duration::from_secs(3)).map(|p| (p.encoder, Some(p.total_ms.0))),
        };
        v.push(match r {
            Ok((e, ms)) => {
                let speed = ms.map(|m| format!(" One picture takes {m:.0} ms.")).unwrap_or_default();
                if e.contains("CPU") {
                    check("The processor makes the video", format!("No graphics card encoder was usable, so the processor does it. That works but keeps it busy.{speed}"), 2, "")
                } else {
                    check("Your graphics card makes the video", format!("{e}.{speed}"), 1, "")
                }
            }
            Err(e) => check("No video from this screen", format!("{e:#}"), 3, ""),
        });
        publish(&app, &w, v, true);
    });
}

