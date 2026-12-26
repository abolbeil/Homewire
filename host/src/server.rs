//! Listens on LAN addresses, authenticates the client and runs its session.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use homewire_proto::cc::LanCc;
use homewire_proto::discover::{Offer, Responder};
use homewire_proto::identity::{ct_eq, random, Fingerprint, Identity, TrustStore};
use homewire_proto::net::{is_lan, lan_interfaces, link_for};
use homewire_proto::proc::CpuMeter;
use homewire_proto::telemetry::{Events, HostTelemetry, Rate};
use homewire_proto::transport::{
    self, close, describe, peer_fingerprint, server_config, server_endpoint, ALPN_STREAM,
};
use homewire_proto::wire::{
    self, ClientMsg, Dgram, Feedback, HostMsg, InputMsg, Token, Welcome, MAX_CLIPBOARD,
    PROTOCOL_VERSION,
};
use homewire_proto::{now_us, DEFAULT_FIND_PORT};
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{interval, timeout, MissedTickBehavior};

use crate::abr::{Abr, Input as AbrInput, Limits, TIERS};
use crate::input::InputSink;
use crate::pipeline::{Pipeline, Target};
use crate::platform::Platform;

#[derive(Clone)]
pub struct HostConfig {
    pub dir: PathBuf,
    pub name: String,
    pub port: u16,
    /// Empty means every LAN address of this machine.
    pub bind: Vec<IpAddr>,
    pub allow_loopback: bool,
    pub limits: Limits,
    pub clipboard: bool,
    pub input: bool,
    pub monitor: usize,
    /// How often traffic keys and the resume token are replaced.
    pub rotate_every: Duration,
    /// How long a session waits for its client to come back.
    pub resume_for: Duration,
    /// Print events to the console.
    pub echo: bool,
    /// Given when the caller answers searches itself.
    pub offer: Option<Arc<Offer>>,
}

impl HostConfig {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            name: "host".into(),
            port: homewire_proto::DEFAULT_PORT,
            bind: Vec::new(),
            allow_loopback: false,
            limits: Limits::default(),
            clipboard: false,
            input: true,
            monitor: 0,
            rotate_every: Duration::from_secs(600),
            resume_for: Duration::from_secs(120),
            echo: false,
            offer: None,
        }
    }
}

/// Who is connected and how it goes, for the desktop app.
#[derive(Clone, Debug, Default)]
pub struct Peer {
    pub name: String,
    pub address: String,
    pub since_unix_ms: u64,
    pub rtt_ms: f32,
    pub sent_mbps: f32,
    pub wifi: bool,
    pub telemetry: HostTelemetry,
}

struct Session {
    id: u64,
    name: String,
    client: Fingerprint,
    token: Token,
    /// The token before a periodic rotation, valid until the new one is used:
    /// the link may drop before the client hears about the rotation.
    previous: Option<Token>,
    expires: Option<Instant>,
    conn: Option<(u64, quinn::Connection)>,
    abr: Abr,
}

struct Shared {
    cfg: HostConfig,
    trust: TrustStore,
    pipeline: Pipeline,
    input: InputSink,
    platform: Arc<dyn Platform>,
    session: Mutex<Option<Session>>,
    addrs: watch::Sender<Vec<SocketAddr>>,
    locked: AtomicBool,
    next_id: AtomicU64,
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    events: Events,
    sessions_resumed: AtomicU64,
    peer: Mutex<Option<(u64, Peer)>>,
    offer: Arc<Offer>,
}

pub struct Host {
    s: Arc<Shared>,
    stop: watch::Sender<bool>,
    main: Mutex<Option<tokio::task::JoinHandle<()>>>,
    _responder: Option<Responder>,
}

/// A frame unconfirmed for this long is stuck, not merely on its way.
const STUCK: Duration = Duration::from_millis(250);
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

impl Host {
    pub async fn start(cfg: HostConfig, platform: Arc<dyn Platform>) -> Result<Self> {
        for ip in &cfg.bind {
            if !is_lan(*ip) {
                bail!("{ip} is not a LAN address; refusing to listen there");
            }
        }
        let id = Identity::load(&cfg.dir)?;
        let trust = TrustStore::new(&cfg.dir);
        let events = Events::new(None, cfg.echo);
        let offer = cfg.offer.clone().unwrap_or_else(|| {
            Arc::new(Offer {
                fingerprint: id.fingerprint(),
                name: cfg.name.clone(),
                sharing: 0.into(),
                pairing: 0.into(),
            })
        });
        // An offer from outside comes with its own responder.
        let responder = (cfg.offer.is_none() && !cfg.allow_loopback)
            .then(|| Responder::start(DEFAULT_FIND_PORT, false, offer.clone()));
        let s = Arc::new(Shared {
            trust: trust.clone(),
            pipeline: Pipeline::start(platform.clone(), cfg.monitor, events.clone()),
            input: InputSink::start(platform.injector()),
            platform,
            session: Mutex::new(None),
            addrs: watch::Sender::new(Vec::new()),
            locked: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            failures: Mutex::default(),
            events,
            sessions_resumed: AtomicU64::new(0),
            peer: Mutex::new(None),
            offer: offer.clone(),
            cfg,
        });
        // The verifier only sees "allowed or not"; the list is read each time.
        let quic = server_config(&id, ALPN_STREAM, move |f| trust.contains(f))?;
        let (stop, stopped) = watch::channel(false);
        let main = tokio::spawn(listen(s.clone(), quic, stopped));
        let mut a = s.addrs.subscribe();
        let ready = timeout(Duration::from_secs(5), a.wait_for(|v| !v.is_empty())).await;
        if !matches!(ready, Ok(Ok(_))) {
            stop.send_replace(true);
            bail!(
                "no LAN address could be opened on UDP port {} (is another host running, or is the network down?)",
                s.cfg.port
            );
        }
        s.offer.sharing.store(s.cfg.port, Relaxed);
        Ok(Self { s, stop, main: Mutex::new(Some(main)), _responder: responder })
    }

    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.s.addrs.borrow().clone()
    }
    pub fn events(&self) -> &Events {
        &self.s.events
    }
    pub fn resumed(&self) -> u64 {
        self.s.sessions_resumed.load(Relaxed)
    }
    pub fn healthy(&self) -> bool {
        self.s.pipeline.running() && self.main.lock().as_ref().is_some_and(|m| !m.is_finished())
    }

    /// Kill switch: drops the client at once and refuses new ones.
    pub fn set_locked(&self, on: bool) {
        set_locked(&self.s, on);
    }
    pub fn toggle_lock(&self) -> bool {
        let on = !self.s.locked.load(Relaxed);
        self.set_locked(on);
        on
    }

    pub async fn stop(self) {
        self.shutdown().await;
    }
    pub fn locked(&self) -> bool {
        self.s.locked.load(Relaxed)
    }
    pub fn peer(&self) -> Option<Peer> {
        self.s.peer.lock().as_ref().map(|p| p.1.clone())
    }
    /// The laptop whose connection broke and that may still resume.
    pub fn waiting_for(&self) -> Option<String> {
        let g = self.s.session.lock();
        let x = g.as_ref()?;
        let open = x.conn.is_none() && x.expires.is_some_and(|e| e > Instant::now());
        open.then(|| x.name.clone())
    }
    /// Ends the current session. The laptop may connect again, but does not
    /// do so by itself.
    pub fn disconnect(&self) {
        if let Some((_, c)) = self.s.session.lock().take().and_then(|x| x.conn) {
            c.close(close::ENDED.into(), b"");
        }
    }
    pub async fn shutdown(&self) {
        self.s.offer.sharing.store(0, Relaxed);
        self.stop.send_replace(true);
        let main = self.main.lock().take();
        if let Some(m) = main {
            let _ = m.await;
        }
    }
}

fn set_locked(s: &Shared, on: bool) {
    s.locked.store(on, Relaxed);
    s.events.push("kill-switch", if on { "engaged" } else { "released" });
    if on {
        // Dropping the session also voids its resume token.
        if let Some(x) = s.session.lock().take() {
            if let Some((id, c)) = x.conn {
                s.input.detach(id);
                c.close(close::LOCKED.into(), b"");
            }
        }
    }
}

/// Keeps one endpoint per LAN address as addresses come and go.
async fn listen(s: Arc<Shared>, quic: quinn::ServerConfig, mut stop: watch::Receiver<bool>) {
    let mut open: HashMap<IpAddr, (quinn::Endpoint, u32)> = HashMap::new();
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut complained = false;
    let mut awake = SystemTime::now();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.wait_for(|v| *v) => break,
        }
        while tasks.try_join_next().is_some() {}
        // A jump of the clock means the computer slept. Windows may keep the
        // addresses and still leave the old sockets deaf.
        let now = SystemTime::now();
        if now.duration_since(awake).is_ok_and(|d| d > Duration::from_secs(15)) && !open.is_empty() {
            s.events.push("listen", "back from sleep, opening the network again");
            for (_, (e, _)) in open.drain() {
                e.close(close::LINK_LOST.into(), b"");
                let _ = timeout(Duration::from_millis(300), e.wait_idle()).await;
            }
        }
        awake = now;
        let mut want: Vec<IpAddr> = lan_interfaces(s.cfg.allow_loopback).iter().map(|i| i.ip).collect();
        if !s.cfg.bind.is_empty() {
            want.retain(|i| s.cfg.bind.contains(i));
        }
        let mut changed = false;
        // A pulled cable often returns within seconds; keep the socket for a
        // moment so the connection can survive.
        open.retain(|ip, (e, missing)| {
            *missing = if want.contains(ip) { 0 } else { *missing + 1 };
            if *missing >= 4 {
                e.close(close::LINK_LOST.into(), b"");
                s.events.push("listen", format!("{ip} is gone"));
                changed = true;
                return false;
            }
            true
        });
        for ip in want {
            if open.contains_key(&ip) {
                continue;
            }
            match server_endpoint(SocketAddr::new(ip, s.cfg.port), quic.clone()) {
                Ok(e) => {
                    let l = link_for(ip);
                    s.events.push("listen", format!("{ip}:{} on {} ({})", s.cfg.port, l.name, l.kind.label()));
                    tasks.spawn(accept(s.clone(), e.clone()));
                    open.insert(ip, (e, 0));
                    changed = true;
                    complained = false;
                }
                Err(e) if !complained => {
                    complained = true;
                    s.events.push("listen", format!("{e:#}"));
                }
                Err(_) => {}
            }
        }
        if changed {
            let v: Vec<SocketAddr> = open.values().filter_map(|(e, _)| e.local_addr().ok()).collect();
            s.addrs.send_replace(v);
        }
    }
    for (e, _) in open.values() {
        e.close(close::SHUTDOWN.into(), b"");
        let _ = timeout(Duration::from_millis(500), e.wait_idle()).await;
    }
    tasks.shutdown().await;
}

async fn accept(s: Arc<Shared>, e: quinn::Endpoint) {
    let mut conns = JoinSet::new();
    loop {
        let incoming = tokio::select! {
            i = e.accept() => match i { Some(i) => i, None => break },
            Some(_) = conns.join_next() => continue,
        };
        let ip = incoming.remote_address().ip();
        if !is_lan(ip) || blocked(&s, ip) {
            incoming.ignore();
            continue;
        }
        let s = s.clone();
        conns.spawn(async move {
            match timeout(Duration::from_secs(5), incoming).await {
                Ok(Ok(c)) => {
                    s.failures.lock().remove(&ip);
                    if let Err(e) = serve(&s, &c).await {
                        s.events.push("session", format!("ended: {e:#}"));
                    }
                }
                Ok(Err(e)) => {
                    // Only a rejected certificate counts as an attack signal;
                    // half-open handshakes are normal while a laptop roams.
                    if matches!(e, quinn::ConnectionError::TransportError(_)) {
                        fail(&s, ip);
                        s.events.push("auth", format!("rejected {ip}: {e}"));
                    }
                }
                Err(_) => {}
            }
        });
    }
    conns.shutdown().await;
}

fn blocked(s: &Shared, ip: IpAddr) -> bool {
    let mut f = s.failures.lock();
    f.retain(|_, (_, t)| t.elapsed() < FAILURE_WINDOW);
    f.get(&ip).is_some_and(|(n, _)| *n >= MAX_FAILURES)
}
fn fail(s: &Shared, ip: IpAddr) {
    let mut f = s.failures.lock();
    if f.len() < 1024 || f.contains_key(&ip) {
        let e = f.entry(ip).or_insert((0, Instant::now()));
        *e = (e.0 + 1, Instant::now());
    }
}

/// Undoes everything a connection attached, however its task ends.
struct Attached<'a> {
    s: &'a Shared,
    conn: u64,
}
impl Drop for Attached<'_> {
    fn drop(&mut self) {
        self.s.pipeline.detach(self.conn);
        self.s.input.detach(self.conn);
        let mut p = self.s.peer.lock();
        if p.as_ref().is_some_and(|p| p.0 == self.conn) {
            *p = None;
        }
        drop(p);
        let mut g = self.s.session.lock();
        if let Some(x) = g.as_mut() {
            if x.conn.as_ref().is_some_and(|(i, _)| *i == self.conn) {
                x.conn = None;
                x.expires = Some(Instant::now() + self.s.cfg.resume_for);
            }
        }
    }
}

struct Live {
    viewport: Mutex<(u32, u32)>,
    feedback: Mutex<(Feedback, Instant)>,
    clip_on: AtomicBool,
}

async fn serve(s: &Arc<Shared>, conn: &quinn::Connection) -> Result<()> {
    let reject = |code: u32| {
        conn.close(code.into(), b"");
        bail!("rejected: {}", close::name(code.into()))
    };
    let fp = peer_fingerprint(conn).context("client sent no certificate")?;
    let (mut tx, mut rx, hello) = timeout(Duration::from_secs(3), async {
        let (tx, mut rx) = conn.accept_bi().await?;
        let h: Option<ClientMsg> = wire::recv(&mut rx).await?;
        anyhow::Ok((tx, rx, h))
    })
    .await
    .context("client did not say hello")??;
    let Some(ClientMsg::Hello { version, name, resume, viewport, clipboard, lock_tier }) = hello else {
        return reject(close::PROTOCOL);
    };
    if version != PROTOCOL_VERSION {
        return reject(close::VERSION);
    }
    if s.locked.load(Relaxed) {
        return reject(close::LOCKED);
    }

    // Take over, resume or refuse, in one critical section.
    let conn_id = s.next_id.fetch_add(1, Relaxed);
    let token: Token = random();
    let taken = {
        let mut g = s.session.lock();
        let old = g.take();
        let live = old.as_ref().is_some_and(|x| {
            x.conn.as_ref().is_some_and(|(_, c)| c.close_reason().is_none())
        });
        match old {
            Some(x) if live && x.client != fp => {
                *g = Some(x);
                None
            }
            old => {
                let (id, resumed, mut abr) = match old {
                    Some(mut x) => {
                        if let Some((old_id, c)) = x.conn.take() {
                            s.input.detach(old_id);
                            c.close(close::SUPERSEDED.into(), b"");
                        }
                        let known = |t: &Token| {
                            ct_eq(t, &x.token) || x.previous.as_ref().is_some_and(|p| ct_eq(t, p))
                        };
                        let fresh = x.expires.is_none_or(|e| e > Instant::now());
                        if x.client == fp && fresh && resume.as_ref().is_some_and(known) {
                            (x.id, true, x.abr)
                        } else {
                            (conn_id, false, Abr::new(s.cfg.limits))
                        }
                    }
                    None => (conn_id, false, Abr::new(s.cfg.limits)),
                };
                abr.link_changed();
                abr.set_lock(lock_tier);
                *g = Some(Session {
                    id,
                    name: homewire_proto::compare::clean_name(&name),
                    client: fp,
                    token,
                    previous: None,
                    expires: None,
                    conn: Some((conn_id, conn.clone())),
                    abr,
                });
                Some((id, resumed))
            }
        }
    };
    let Some((session_id, resumed)) = taken else {
        return reject(close::BUSY);
    };
    let _guard = Attached { s, conn: conn_id };
    // The lock may have been engaged while the session was being set up.
    if s.locked.load(Relaxed) {
        *s.session.lock() = None;
        return reject(close::LOCKED);
    }
    if resumed {
        s.sessions_resumed.fetch_add(1, Relaxed);
    }
    let who = format!("{} ({})", name.chars().filter(|c| !c.is_control()).take(40).collect::<String>(), fp.short());
    s.events.push(
        "session",
        format!("{} {who} from {}", if resumed { "resumed" } else { "started" }, conn.remote_address()),
    );
    s.input.attach(conn_id);
    *s.peer.lock() = Some((
        conn_id,
        Peer {
            name: homewire_proto::compare::clean_name(&name),
            address: conn.remote_address().ip().to_string(),
            since_unix_ms: homewire_proto::telemetry::unix_ms(),
            ..Default::default()
        },
    ));

    let live = Arc::new(Live {
        viewport: Mutex::new((viewport.0.into(), viewport.1.into())),
        feedback: Mutex::new((Feedback::default(), Instant::now())),
        clip_on: AtomicBool::new(clipboard && s.cfg.clipboard),
    });
    let welcome = HostMsg::Welcome(Box::new(Welcome {
        session_id,
        resumed,
        token,
        host_name: s.cfg.name.clone(),
        host_link: conn.local_ip().map(link_for).unwrap_or_default(),
        host_addrs: s.addrs.borrow().clone(),
        clipboard_allowed: s.cfg.clipboard,
        input_allowed: s.cfg.input,
        macs: homewire_proto::wake::own_macs(),
    }));
    wire::send(&mut tx, &welcome).await?;

    apply_target(s, &live, conn_id);
    // Under the session lock, so a connection that was replaced while saying
    // hello cannot take the video away from its successor.
    let frames = with_abr(s, conn_id, |_| s.pipeline.attach(conn_id));
    let Some(mut frames) = frames else {
        return reject(close::SUPERSEDED);
    };
    let (out, mut out_rx) = mpsc::channel::<HostMsg>(64);
    let mut tasks: JoinSet<Result<()>> = JoinSet::new();

    tasks.spawn(async move {
        while let Some(m) = out_rx.recv().await {
            wire::send(&mut tx, &m).await?;
        }
        Ok(())
    });
    {
        let (s, c) = (s.clone(), conn.clone());
        tasks.spawn(async move {
            // Frames sent and not confirmed, so they can still be called off.
            let mut open: VecDeque<(u64, Instant, quinn::SendStream)> = VecDeque::new();
            while let Some(f) = frames.recv().await {
                let acked = s.pipeline.counters().acked.load(Relaxed);
                while open.front().is_some_and(|(id, ..)| *id <= acked && !f.header.key) {
                    open.pop_front();
                }
                if f.header.key {
                    // This picture replaces everything before it. Frames that
                    // are stuck would only compete with it for a slow link.
                    for (_, sent, mut st) in open.drain(..) {
                        if sent.elapsed() > STUCK {
                            let _ = st.reset(0u32.into());
                        }
                    }
                }
                let mut st = c.open_uni().await?;
                // Control and input replies go first.
                let _ = st.set_priority(-1);
                st.write_all(&wire::frame_prefix(&f.header)).await?;
                st.write_all(&f.data).await?;
                let _ = st.finish();
                open.push_back((f.header.id, Instant::now(), st));
            }
            bail!("video pipeline stopped")
        });
    }
    let (clip_tx, clip_rx) = mpsc::channel::<String>(4);
    {
        let (s, live, out) = (s.clone(), live.clone(), out.clone());
        tasks.spawn(async move {
            while let Some(m) = wire::recv::<ClientMsg>(&mut rx).await? {
                match m {
                    ClientMsg::Viewport(w, h) => {
                        *live.viewport.lock() = (w.into(), h.into());
                        apply_target(&s, &live, conn_id);
                    }
                    ClientMsg::RequestKeyframe => s.pipeline.request_key(),
                    ClientMsg::LockTier(t) => {
                        let shift = with_abr(&s, conn_id, |a| a.set_lock(t)).flatten();
                        if let Some(x) = shift {
                            announce(&s, &out, x.from, x.to, x.reason).await;
                        }
                        apply_target(&s, &live, conn_id);
                    }
                    ClientMsg::NextMonitor => {
                        let m = s.pipeline.next_monitor(s.platform.monitor_count());
                        s.events.push("capture", format!("monitor {m} selected"));
                    }
                    ClientMsg::Clipboard(t) => {
                        if live.clip_on.load(Relaxed) && t.len() <= MAX_CLIPBOARD {
                            let _ = clip_tx.try_send(t);
                        }
                    }
                    ClientMsg::ClipboardEnabled(on) => live.clip_on.store(on && s.cfg.clipboard, Relaxed),
                    ClientMsg::ShowDesktop => {
                        if s.cfg.input {
                            s.platform.show_desktop();
                            s.events.push("input", "all windows minimised");
                        }
                    }
                    ClientMsg::Bye => return Ok(()),
                    ClientMsg::Hello { .. } => bail!("second hello"),
                }
            }
            Ok(())
        });
    }
    {
        let (s, c) = (s.clone(), conn.clone());
        tasks.spawn(async move {
            let mut r = c.accept_uni().await?;
            while let Some(m) = wire::recv::<InputMsg>(&mut r).await? {
                if s.cfg.input {
                    s.input.event(conn_id, m);
                }
            }
            Ok(())
        });
    }
    {
        let (s, c, live) = (s.clone(), conn.clone(), live.clone());
        tasks.spawn(async move {
            loop {
                let d = c.read_datagram().await?;
                match wire::decode::<Dgram>(&d) {
                    Ok(Dgram::Pointer { seq, pointer }) => {
                        if s.cfg.input {
                            s.input.pointer(conn_id, seq, pointer);
                        }
                    }
                    Ok(Dgram::Ping { id, client_us }) => {
                        s.input.heartbeat(conn_id);
                        let p = Dgram::Pong { id, client_us, host_us: now_us() };
                        let _ = c.send_datagram(wire::encode(&p).into());
                    }
                    Ok(Dgram::Feedback(f)) => {
                        s.pipeline.ack(f.received, f.decode_queue);
                        *live.feedback.lock() = (f, Instant::now());
                    }
                    _ => {}
                }
            }
        });
    }
    {
        let (s, c, out) = (s.clone(), conn.clone(), out.clone());
        tasks.spawn(async move {
            let mut cur = s.platform.cursor();
            let mut t = interval(Duration::from_millis(8));
            t.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut seq = 0;
            loop {
                t.tick().await;
                let u = cur.poll();
                if let Some(shape) = u.shape.filter(|x| x.valid()) {
                    out.send(HostMsg::CursorShape(shape)).await?;
                }
                if let Some((x, y, visible)) = u.pos {
                    seq += 1;
                    let _ = c.send_datagram(wire::encode(&Dgram::CursorPos { seq, x, y, visible }).into());
                }
            }
        });
    }
    if s.cfg.clipboard {
        if let Some(clip) = s.platform.clipboard() {
            tasks.spawn(share_clipboard(clip, live.clone(), out.clone(), clip_rx));
        }
    }
    {
        let (out, mut st) = (out.clone(), s.pipeline.status());
        tasks.spawn(async move {
            loop {
                let v = *st.borrow_and_update();
                out.send(HostMsg::Status(v)).await?;
                if st.changed().await.is_err() {
                    bail!("video pipeline stopped");
                }
            }
        });
    }
    if s.cfg.input {
        let (out, s) = (out.clone(), s.clone());
        tasks.spawn(async move {
            let mut last = None;
            let mut every = tokio::time::interval(Duration::from_millis(300));
            loop {
                every.tick().await;
                let now = s.platform.input_blocked();
                if now != last {
                    s.events.push("input", now.as_deref().unwrap_or("the laptop's input is accepted again"));
                    last.clone_from(&now);
                    out.send(HostMsg::InputBlocked(now)).await?;
                }
            }
        });
    }
    {
        let (out, mut a) = (out.clone(), s.addrs.subscribe());
        a.mark_unchanged();
        tasks.spawn(async move {
            while a.changed().await.is_ok() {
                let v = a.borrow_and_update().clone();
                out.send(HostMsg::HostAddrs(v)).await?;
            }
            Ok(())
        });
    }
    tasks.spawn(tick(s.clone(), conn.clone(), live, out, conn_id, fp));

    // The first task to end, or the connection closing, ends the session.
    let why = tokio::select! {
        e = conn.closed() => describe(&e),
        r = tasks.join_next() => match r {
            Some(Ok(Err(e))) => match conn.close_reason() {
                Some(c) => describe(&c),
                None => format!("{e:#}"),
            },
            Some(Err(e)) => format!("internal error: {e}"),
            _ => "client said goodbye".into(),
        },
    };
    // Leaving on purpose ends the session; only an interruption keeps it.
    let on_purpose = match conn.close_reason() {
        None => true, // the goodbye message came first
        Some(quinn::ConnectionError::ApplicationClosed(c)) => {
            matches!(c.error_code.into_inner() as u32, close::NORMAL | close::PANIC)
        }
        Some(_) => false,
    };
    conn.close(close::NORMAL.into(), b"");
    tasks.shutdown().await;
    if on_purpose {
        let mut g = s.session.lock();
        if g.as_ref().is_some_and(|x| x.conn.as_ref().is_some_and(|(i, _)| *i == conn_id)) {
            *g = None;
        }
    }
    s.events.push("session", format!("{who} left: {why}"));
    Ok(())
}

fn with_abr<T>(s: &Shared, conn: u64, f: impl FnOnce(&mut Abr) -> T) -> Option<T> {
    let mut g = s.session.lock();
    let x = g.as_mut()?;
    if x.conn.as_ref()?.0 != conn {
        return None;
    }
    Some(f(&mut x.abr))
}

fn apply_target(s: &Shared, live: &Live, conn: u64) {
    let viewport = *live.viewport.lock();
    let t = with_abr(s, conn, |a| {
        Target { shape: a.shape(), viewport, fps: a.fps(), kbps: a.kbps(), tier: a.tier() }
    });
    if let Some(t) = t {
        s.pipeline.set_target(t);
    }
}

async fn announce(s: &Shared, out: &mpsc::Sender<HostMsg>, from: u8, to: u8, reason: &str) {
    s.events.push(
        "quality",
        format!("{} -> {}: {reason}", TIERS[from as usize].name, TIERS[to as usize].name),
    );
    let _ = out.send(HostMsg::TierChange { from, to, reason: reason.into() }).await;
}

async fn share_clipboard(
    mut clip: Box<dyn homewire_proto::clip::Clip>,
    live: Arc<Live>,
    out: mpsc::Sender<HostMsg>,
    mut incoming: mpsc::Receiver<String>,
) -> Result<()> {
    let mut t = interval(Duration::from_millis(400));
    t.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = t.tick() => {
                // Read even while off, so old content is not sent when it is
                // switched on later.
                let change = tokio::task::block_in_place(|| clip.take_change());
                if let (Some(x), true) = (change, live.clip_on.load(Relaxed)) {
                    out.send(HostMsg::Clipboard(x)).await?;
                }
            }
            m = incoming.recv() => match m {
                Some(x) => tokio::task::block_in_place(|| clip.set(&x)),
                None => {
                    // The session is ending; it will drop this task.
                    std::future::pending::<()>().await;
                }
            },
        }
    }
}

/// Four times a second: quality control, telemetry, revocation, key rotation.
async fn tick(
    s: Arc<Shared>,
    conn: quinn::Connection,
    live: Arc<Live>,
    out: mpsc::Sender<HostMsg>,
    conn_id: u64,
    fp: Fingerprint,
) -> Result<()> {
    let mut t = interval(Duration::from_millis(250));
    t.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut cpu = CpuMeter::default();
    let (mut cap_rate, mut enc_rate) = (Rate::default(), Rate::default());
    let n = s.pipeline.counters();
    cap_rate.of_total(n.captured.load(Relaxed));
    enc_rate.of_total(n.encoded.load(Relaxed));
    let mut last = (n.encoded.load(Relaxed), n.skipped.load(Relaxed), n.encode_us.load(Relaxed), 0u64, n.withheld.load(Relaxed));
    let mut rotated = Instant::now();
    let mut address = conn.remote_address();
    let mut encode_ms = 0.0;
    for step in 0u64.. {
        t.tick().await;
        let st = conn.stats();
        let rtt = conn.rtt().as_secs_f32() * 1000.0;
        let queue_ms = conn
            .congestion_state()
            .into_any()
            .downcast::<LanCc>()
            .map_or(0.0, |c| c.standing_queue().as_secs_f32() * 1000.0);

        let now = (n.encoded.load(Relaxed), n.skipped.load(Relaxed), n.encode_us.load(Relaxed), st.udp_tx.bytes, n.withheld.load(Relaxed));
        let encoded = now.0 - last.0;
        // Skips are re-tried every half interval, so two skips are one frame.
        let skipped = (now.1 - last.1) as f32 / 2.0;
        if encoded > 0 {
            encode_ms = (now.2 - last.2) as f32 / encoded as f32 / 1000.0;
        }
        let sent_kbps = (now.3 - last.3) as f32 * 8.0 / 250.0;
        let withheld = (now.4 - last.4) as u32;
        last = now;
        if conn.remote_address() != address {
            address = conn.remote_address();
            s.events.push("link", format!("laptop moved to {address}"));
            with_abr(&s, conn_id, Abr::link_changed);
        }

        let (f, heard) = *live.feedback.lock();
        let shift = with_abr(&s, conn_id, |a| {
            // A silent link says nothing about quality; judging it would make
            // every outage end in a blurry picture.
            let input = (heard.elapsed() < Duration::from_millis(400)).then_some(AbrInput {
                queue_ms,
                skipped: skipped / (skipped + encoded as f32).max(1.0),
                sent_kbps,
                withheld,
                frames: encoded as u32,
                decode_ms: f.decode_us as f32 / 1000.0,
                decode_queue: f.decode_queue,
                cpu: f.cpu / 100.0 / f32::from(f.cores.max(1)),
            });
            let r = input.and_then(|i| a.step(&i));
            // Enough frames to cover the round trip, never a long queue.
            let frame_ms = 1000.0 / a.fps() as f32;
            let want = 2.0 + ((rtt + 5.0) / frame_ms).ceil();
            n.max_in_flight.store((want as u32).clamp(3, 10), Relaxed);
            r
        });
        let Some(shift) = shift else { continue };
        if let Some(x) = shift {
            announce(&s, &out, x.from, x.to, x.reason).await;
        }
        apply_target(&s, &live, conn_id);

        let (capture_backend, encoder) = s.pipeline.names();
        let (tier, kbps, tier_name) =
            with_abr(&s, conn_id, |a| (a.tier(), a.kbps(), a.label())).unwrap_or_default();
        let tel = HostTelemetry {
            capture_backend,
            encoder,
            link: conn.local_ip().map(link_for).unwrap_or_default(),
            capture_fps: cap_rate.of_total(n.captured.load(Relaxed)),
            encode_fps: enc_rate.of_total(n.encoded.load(Relaxed)),
            encode_ms,
            skipped_backlog: n.skipped.load(Relaxed) / 2,
            encoder_queue: s.pipeline.in_flight(),
            tier,
            tier_name,
            target_kbps: kbps,
            cpu: cpu.sample(),
            capture_restarts: n.restarts.load(Relaxed),
        };
        if let Some((_, p)) = s.peer.lock().as_mut().filter(|p| p.0 == conn_id) {
            p.address = conn.remote_address().ip().to_string();
            p.rtt_ms = rtt;
            p.sent_mbps = sent_kbps / 1000.0;
            p.wifi = f.wifi;
            p.telemetry = tel.clone();
        }
        out.send(HostMsg::Telemetry(Box::new(tel))).await?;

        if step % 4 == 0 && !s.trust.contains(&fp) {
            *s.session.lock() = None;
            conn.close(close::REVOKED.into(), b"");
            bail!("client was removed from the allowlist");
        }
        // Only while the client is listening: rotating during an outage would
        // leave it with a token that is no longer accepted.
        if rotated.elapsed() >= s.cfg.rotate_every && heard.elapsed() < Duration::from_millis(300) {
            rotated = Instant::now();
            conn.force_key_update();
            let token: Token = random();
            let ours = {
                let mut g = s.session.lock();
                match g.as_mut() {
                    Some(x) if x.conn.as_ref().is_some_and(|(i, _)| *i == conn_id) => {
                        x.previous = Some(std::mem::replace(&mut x.token, token));
                        true
                    }
                    _ => false,
                }
            };
            if ours {
                out.send(HostMsg::ResumeToken(token)).await?;
                s.events.push("security", "traffic keys and resume token rotated");
            }
        }
    }
    Ok(())
}

pub use transport::close as close_codes;
