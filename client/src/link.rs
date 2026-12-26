//! Keeps the laptop connected: connects, notices trouble, moves the
//! connection to another interface, reconnects and resumes the session.
//!
//! Two mechanisms, fastest first:
//! 1. Migration. When the route to the host changes (cable in or out, other
//!    access point), the QUIC connection is moved to a new socket. Same
//!    connection, same keys, nothing restarts.
//! 2. Reconnect. When nothing has been heard for `SILENCE`, the connection is
//!    dropped and a new one presents the resume token.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use homewire_proto::clip::{Clip, SystemClip};
use homewire_proto::discover::search;
use homewire_proto::identity::{Fingerprint, Identity};
use homewire_proto::net::{is_lan, link_for, route_source, Link, LinkKind};
use homewire_proto::{now_us, DEFAULT_FIND_PORT};
use homewire_proto::proc::{cores, rss_bytes, CpuMeter};
use homewire_proto::telemetry::{unix_ms, Rate, Sample};
use homewire_proto::transport::{client_config, client_endpoint, close, move_to_new_socket, describe, ALPN_STREAM};
use homewire_proto::wire::{
    self, ClientMsg, Dgram, Feedback, HostMsg, InputMsg, Token, Welcome, MAX_FRAME, PROTOCOL_VERSION,
};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{interval, sleep, timeout, MissedTickBehavior};

use crate::decode::DecodeThread;
use crate::reorder::Reorder;
use crate::shared::{Command, Shared, Wake};

/// The host answers pings ten times a second, so this much silence means the
/// path is dead.
const SILENCE: Duration = Duration::from_millis(1200);
/// How long to wait for a missing frame before asking for a keyframe.
const FIRST_PATIENCE: Duration = Duration::from_secs(2);
const SUSPICIOUS: Duration = Duration::from_millis(400);

pub struct LinkConfig {
    pub id: Identity,
    pub pin: Fingerprint,
    pub hosts: Vec<SocketAddr>,
    pub name: String,
    /// Stop after this many seconds without ever reaching the host; 0 = never.
    pub give_up_after: Duration,
    /// Also try addresses the host reports about itself. Off when the path to
    /// the host must stay fixed, as in impairment tests.
    pub learn_addrs: bool,
    /// Bypasses the system clipboard in tests.
    pub clip: Option<Box<dyn Clip>>,
}

struct LinkSettings {
    learn_addrs: bool,
    hosts: Vec<SocketAddr>,
}

enum End {
    Quit(bool),
    Lost(String),
    /// Somebody at the desktop ended it.
    Ended,
    /// The host said no; retrying quickly is pointless.
    Refused(String),
}

/// Numbers that outlive a single connection.
#[derive(Default)]
struct Totals {
    disconnects: u64,
    resumed: u64,
    migrations: u64,
    last_reason: String,
    last_reconnect_ms: f32,
    last_outage_ms: f32,
    recv_bytes: u64,
    sent_bytes: u64,
}

struct Session {
    conn: quinn::Connection,
    ep: quinn::Endpoint,
    welcome: Welcome,
    tx: quinn::SendStream,
    rx: quinn::RecvStream,
}

pub async fn run(
    mut cfg: LinkConfig,
    s: Arc<Shared>,
    decoder: Arc<DecodeThread>,
    mut cmds: mpsc::UnboundedReceiver<Command>,
    mut input: mpsc::UnboundedReceiver<InputMsg>,
) -> Result<()> {
    if cfg.hosts.is_empty() {
        bail!("no host address given");
    }
    if let Some(h) = cfg.hosts.iter().find(|h| !is_lan(h.ip())) {
        bail!("{} is not a LAN address", h.ip());
    }
    let quic = client_config(&cfg.id, ALPN_STREAM, cfg.pin)?;
    let mut known = cfg.hosts.clone();
    let mut token: Option<Token> = None;
    let mut t = Totals::default();
    let mut ever = false;
    let started = Instant::now();
    // When the current outage began: the last packet from the host.
    let mut outage: Option<(Instant, Instant)> = None;
    let mut clip = cfg.clip.take();
    let settings = LinkSettings {
        learn_addrs: cfg.learn_addrs,
        hosts: cfg.hosts.clone(),
    };

    let result = 'outer: loop {
        s.sample.lock().state = if ever { "reconnecting" } else { "connecting" }.into();
        s.wake(Wake::Hud);
        let mut attempt = 0u32;
        let session = loop {
            if !ever && !cfg.give_up_after.is_zero() && started.elapsed() > cfg.give_up_after {
                break 'outer Err(anyhow::anyhow!("could not reach the host: {}", t.last_reason));
            }
            let limit = Duration::from_millis([700, 1000, 1500][attempt.min(2) as usize]);
            attempt += 1;
            let before = route_source(known[0]);
            let mut watch = interval(Duration::from_millis(100));
            watch.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let r = {
                let work = connect(&cfg.name, &quic, &known, token, &s, limit);
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        r = &mut work => break r,
                        // QUIC retries ever more slowly, so an attempt begun
                        // without a link would sleep through its return.
                        _ = watch.tick() => if route_source(known[0]) != before {
                            attempt = 0;
                            break Err(End::Lost("the network changed".into()));
                        },
                        c = cmds.recv() => match c {
                            Some(Command::Quit(_)) | None => break 'outer Ok(()),
                            Some(Command::LockTier(x)) => s.set_lock_tier(x),
                            Some(_) => {}
                        }
                    }
                }
            };
            let wait = match r {
                Ok(x) => break x,
                Err(End::Refused(why)) => {
                    if t.last_reason != why {
                        s.events.push("link", format!("refused: {why}"));
                    }
                    t.last_reason = why;
                    Duration::from_secs(2)
                }
                Err(End::Lost(why)) => {
                    if attempt == 1 && !ever {
                        s.events.push("link", format!("no connection yet: {why}"));
                    }
                    if !ever {
                        t.last_reason = why;
                    }
                    Duration::from_millis(50)
                }
                Err(End::Quit(_) | End::Ended) => break 'outer Ok(()),
            };
            // The desktop may have a new address by now; ask the network.
            if cfg.learn_addrs && attempt >= 2 {
                for f in search(DEFAULT_FIND_PORT, &[cfg.pin], false, Duration::from_millis(400)).await {
                    let a = SocketAddr::new(f.ip, f.port);
                    if f.known.is_some() && f.port != 0 && !known.contains(&a) && known.len() < 16 {
                        s.events.push("link", format!("found the desktop at {a}"));
                        known.push(a);
                        attempt = 0;
                    }
                }
            }
            publish_idle(&s, &t);
            // Commands given during the pause are handled by the next attempt.
            sleep(wait).await;
        };

        token = Some(session.welcome.token);
        s.macs.lock().clone_from(&session.welcome.macs);
        if cfg.learn_addrs {
            merge_addrs(&mut known, &cfg.hosts, &session.welcome.host_addrs, session.conn.remote_address());
        }
        if session.welcome.resumed {
            t.resumed += 1;
        }
        if let Some((last_heard, noticed)) = outage.take() {
            t.last_reconnect_ms = noticed.elapsed().as_secs_f32() * 1000.0;
            t.last_outage_ms = last_heard.elapsed().as_secs_f32() * 1000.0;
            s.events.push(
                "link",
                format!(
                    "back after {:.0} ms ({})",
                    t.last_outage_ms,
                    if session.welcome.resumed { "session resumed" } else { "new session" }
                ),
            );
        }
        ever = true;
        *s.blocked.lock() = None;
        s.input.set_connected(true);
        s.connected.store(true, Relaxed);
        while input.try_recv().is_ok() {}
        let ep = session.ep.clone();
        let (end, last_heard) =
            live(&s, &decoder, session, &mut cmds, &mut input, &mut t, &mut known, &mut token, &settings, &mut clip).await;
        s.connected.store(false, Relaxed);
        s.input.set_connected(false);
        // Free the socket in the background: waiting here would only delay the
        // reconnect, and the endpoint closes itself once idle.
        ep.close(close::LINK_LOST.into(), b"");
        tokio::spawn(async move {
            let _ = timeout(Duration::from_secs(1), ep.wait_idle()).await;
        });
        match end {
            End::Quit(panic) => {
                s.events.push("link", if panic { "panic disconnect" } else { "closed by the user" });
                break Ok(());
            }
            End::Ended => {
                s.events.push("link", "ended at the desktop");
                break Err(anyhow::anyhow!("ended at the desktop"));
            }
            End::Lost(why) | End::Refused(why) => {
                t.disconnects += 1;
                s.events.push("link", format!("disconnected: {why}"));
                t.last_reason = why;
                outage = Some((last_heard, Instant::now()));
                publish_idle(&s, &t);
            }
        }
    };
    s.sample.lock().state = "closed".into();
    s.wake(Wake::Quit);
    result
}

fn publish_idle(s: &Shared, t: &Totals) {
    let mut x = s.sample.lock();
    x.unix_ms = unix_ms();
    x.disconnects = t.disconnects;
    x.last_disconnect.clone_from(&t.last_reason);
    (x.recv_mbps, x.send_mbps, x.network_fps, x.render_fps, x.decode_fps) = (0.0, 0.0, 0.0, 0.0, 0.0);
    if t.disconnects > 0 {
        x.state = "reconnecting".into();
    }
    if let Some(l) = &s.log {
        l.lock().sample(&x);
    }
    drop(x);
    s.wake(Wake::Hud);
}

fn merge_addrs(known: &mut Vec<SocketAddr>, given: &[SocketAddr], told: &[SocketAddr], current: SocketAddr) {
    let mut v = vec![current];
    for a in told.iter().chain(given) {
        // Addresses come from the authenticated host, but the LAN rule still holds.
        if is_lan(a.ip()) && !v.contains(a) && v.len() < 16 && (!a.ip().is_loopback() || current.ip().is_loopback()) {
            v.push(*a);
        }
    }
    *known = v;
}

/// Tries every known address at once and says hello on the first that answers.
async fn connect(
    name: &str,
    quic: &quinn::ClientConfig,
    hosts: &[SocketAddr],
    token: Option<Token>,
    s: &Shared,
    limit: Duration,
) -> Result<Session, End> {
    let ep = client_endpoint(quic.clone()).map_err(|e| End::Lost(format!("{e:#}")))?;
    let mut tries = JoinSet::new();
    let mut why = String::from("no route to the host");
    for h in hosts {
        match ep.connect(*h, "homewire.local") {
            Ok(c) => {
                tries.spawn(c);
            }
            Err(e) => why = e.to_string(),
        }
    }
    let first = timeout(limit, async {
        while let Some(r) = tries.join_next().await {
            match r {
                Ok(Ok(c)) => return Some(c),
                Ok(Err(e)) => why = describe(&e),
                Err(_) => {}
            }
        }
        None
    })
    .await;
    tries.abort_all();
    let conn = match first {
        Ok(Some(c)) => c,
        Ok(None) => return Err(End::Lost(why)),
        Err(_) => return Err(End::Lost("the host does not answer".into())),
    };
    let vp = s.get_viewport();
    let hello = ClientMsg::Hello {
        version: PROTOCOL_VERSION,
        name: name.into(),
        resume: token,
        viewport: (vp.0 as u16, vp.1 as u16),
        clipboard: s.clipboard_on.load(Relaxed),
        lock_tier: s.get_lock_tier(),
    };
    let talk = async {
        let (mut tx, mut rx) = conn.open_bi().await?;
        wire::send(&mut tx, &hello).await?;
        match wire::recv::<HostMsg>(&mut rx).await? {
            Some(HostMsg::Welcome(w)) => anyhow::Ok((tx, rx, *w)),
            _ => bail!("unexpected answer from the host"),
        }
    };
    match timeout(limit.max(Duration::from_secs(1)), talk).await {
        Ok(Ok((tx, rx, welcome))) => Ok(Session { conn, ep, welcome, tx, rx }),
        Ok(Err(e)) => Err(match conn.close_reason() {
            // The TLS layer on the host turned our certificate down.
            Some(quinn::ConnectionError::ConnectionClosed(_)) => {
                End::Refused("the host does not trust this laptop (pair first)".into())
            }
            Some(quinn::ConnectionError::ApplicationClosed(c)) => {
                End::Refused(close::name(c.error_code.into_inner()).into())
            }
            Some(c) => End::Lost(describe(&c)),
            None => End::Lost(format!("{e:#}")),
        }),
        Err(_) => Err(End::Lost("the host stopped answering".into())),
    }
}

#[allow(clippy::too_many_arguments)]
async fn live(
    s: &Arc<Shared>,
    decoder: &Arc<DecodeThread>,
    x: Session,
    cmds: &mut mpsc::UnboundedReceiver<Command>,
    input: &mut mpsc::UnboundedReceiver<InputMsg>,
    t: &mut Totals,
    known: &mut Vec<SocketAddr>,
    token: &mut Option<Token>,
    cfg: &LinkSettings,
    clip: &mut Option<Box<dyn Clip>>,
) -> (End, Instant) {
    let Session { conn, ep, welcome, mut tx, mut rx } = x;
    let remote = conn.remote_address();
    let mut local = route_source(remote);
    let mut link = local.map(link_for).unwrap_or_default();
    s.events.push(
        "link",
        format!("connected to {} at {remote} over {} ({})", welcome.host_name, link.name, link.kind.label()),
    );
    let mut input_stream = match conn.open_uni().await {
        Ok(i) => i,
        Err(e) => return (End::Lost(describe(&e)), Instant::now()),
    };

    s.n.received.store(0, Relaxed);
    let mut tasks: JoinSet<Result<()>> = JoinSet::new();
    let (out, mut out_rx) = mpsc::channel::<ClientMsg>(32);
    tasks.spawn(async move {
        while let Some(m) = out_rx.recv().await {
            wire::send(&mut tx, &m).await?;
        }
        let _ = tx.finish();
        Ok(())
    });
    let (ctl_tx, mut ctl) = mpsc::channel::<HostMsg>(32);
    tasks.spawn(async move {
        while let Some(m) = wire::recv::<HostMsg>(&mut rx).await? {
            ctl_tx.send(m).await?;
        }
        bail!("host closed the control stream")
    });
    tasks.spawn(frames(s.clone(), conn.clone(), decoder.clone()));
    let jitter = Arc::new(parking_lot::Mutex::new((0f32, 0f32)));
    tasks.spawn(datagrams(s.clone(), conn.clone(), jitter.clone()));
    {
        let (s, c) = (s.clone(), conn.clone());
        tasks.spawn(async move {
            loop {
                s.input.notify.notified().await;
                if let Some((seq, pointer)) = s.input.take_pointer(false) {
                    let _ = c.send_datagram(wire::encode(&Dgram::Pointer { seq, pointer }).into());
                }
                // At most 500 updates a second, however fast the mouse is.
                sleep(Duration::from_millis(2)).await;
            }
        });
    }

    let mut tick = interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut rx_count = 0u64;
    let mut heard = Instant::now();
    let mut last_rebind: Option<Instant> = None;
    let mut ping = 0u32;
    let mut stats = StatsState::new(s, &conn);
    let base = (t.recv_bytes, t.sent_bytes);
    let mut no_route = false;
    let mut asked_key: Option<Instant> = None;

    let end = loop {
        tokio::select! {
            biased;
            c = cmds.recv() => match c {
                None | Some(Command::Quit(false)) => {
                    let _ = out.send(ClientMsg::Bye).await;
                    sleep(Duration::from_millis(50)).await;
                    conn.close(close::NORMAL.into(), b"");
                    break End::Quit(false);
                }
                Some(Command::Quit(true)) => {
                    conn.close(close::PANIC.into(), b"");
                    break End::Quit(true);
                }
                Some(Command::Reconnect) => {
                    conn.close(close::LINK_LOST.into(), b"");
                    break End::Lost("reconnect requested by the user".into());
                }
                Some(c) => {
                    let m = match c {
                        Command::Viewport(w, h) => ClientMsg::Viewport(w, h),
                        Command::LockTier(x) => {
                            s.set_lock_tier(x);
                            ClientMsg::LockTier(x)
                        }
                        Command::NextMonitor => ClientMsg::NextMonitor,
                        Command::ShowDesktop => ClientMsg::ShowDesktop,
                        Command::ToggleClipboard => {
                            let on = !s.clipboard_on.load(Relaxed) && welcome.clipboard_allowed;
                            s.clipboard_on.store(on, Relaxed);
                            s.events.push("clipboard", match (on, welcome.clipboard_allowed) {
                                (_, false) => "not allowed by the host",
                                (true, _) => "sharing on",
                                _ => "sharing off",
                            });
                            ClientMsg::ClipboardEnabled(on)
                        }
                        _ => ClientMsg::RequestKeyframe,
                    };
                    let _ = out.try_send(m);
                }
            },
            e = conn.closed() => break match &e {
                quinn::ConnectionError::ApplicationClosed(c) if c.error_code.into_inner() as u32 == close::ENDED => End::Ended,
                quinn::ConnectionError::ApplicationClosed(c)
                    if matches!(c.error_code.into_inner() as u32, close::LOCKED | close::REVOKED | close::SUPERSEDED) =>
                {
                    End::Refused(describe(&e))
                }
                _ => End::Lost(describe(&e)),
            },
            r = tasks.join_next() => break if ended(&conn) { End::Ended } else { End::Lost(match r {
                Some(Ok(Err(e))) => match conn.close_reason() {
                    Some(c) => describe(&c),
                    None => format!("{e:#}"),
                },
                Some(Err(e)) => format!("internal error: {e}"),
                _ => "stream ended".into(),
            }) },
            Some(m) = input.recv() => {
                // Several events in one write keep a fast typist's keys in one packet.
                let mut buf = Vec::new();
                let mut push = |m: &InputMsg| {
                    let b = wire::encode(m);
                    buf.extend_from_slice(&(b.len() as u32).to_le_bytes());
                    buf.extend_from_slice(&b);
                };
                push(&m);
                while let Ok(m) = input.try_recv() {
                    push(&m);
                }
                if let Err(e) = input_stream.write_all(&buf).await {
                    break End::Lost(format!("input stream: {e}"));
                }
            }
            Some(m) = ctl.recv() => match m {
                HostMsg::ResumeToken(x) => *token = Some(x),
                HostMsg::HostAddrs(a) if cfg.learn_addrs => merge_addrs(known, &cfg.hosts, &a, remote),
                HostMsg::CursorShape(c) if c.valid() => {
                    let mut g = s.cursor.lock();
                    g.shape = Some(Arc::new(c));
                    g.shape_version += 1;
                    drop(g);
                    s.wake(Wake::Cursor);
                }
                HostMsg::Status(x) => {
                    let old = std::mem::replace(&mut *s.status.lock(), x);
                    if old != x {
                        s.events.push("host", format!("desktop: {x:?}"));
                    }
                    s.wake(Wake::Hud);
                }
                HostMsg::InputBlocked(x) => {
                    s.events.push("input", x.as_deref().unwrap_or("the host accepts input again"));
                    *s.blocked.lock() = x;
                    s.wake(Wake::Hud);
                }
                HostMsg::Clipboard(x) => {
                    if s.clipboard_on.load(Relaxed) {
                        if let Some(c) = clip.as_mut() {
                            tokio::task::block_in_place(|| c.set(&x));
                        }
                    }
                }
                HostMsg::Telemetry(h) => *s.host.lock() = *h,
                HostMsg::TierChange { from, to, reason } => {
                    s.events.push("quality", format!("tier {from} -> {to}: {reason}"));
                }
                HostMsg::Bye(why) => break End::Lost(why),
                _ => {}
            },
            _ = s.want_key.notified() => {
                // Every undecodable frame asks; one answer serves them all.
                if asked_key.is_none_or(|t| t.elapsed() > Duration::from_millis(250)) {
                    asked_key = Some(Instant::now());
                    let _ = out.try_send(ClientMsg::RequestKeyframe);
                }
            }
            _ = tick.tick() => {
                ping += 1;
                send_feedback(s, &conn);
                if ping.is_multiple_of(2) {
                    let d = Dgram::Ping { id: ping, client_us: now_us() };
                    let _ = conn.send_datagram(wire::encode(&d).into());
                    if let Some((seq, pointer)) = s.input.take_pointer(true) {
                        let _ = conn.send_datagram(wire::encode(&Dgram::Pointer { seq, pointer }).into());
                    }
                }
                let st = conn.stats();
                if st.udp_rx.datagrams != rx_count {
                    rx_count = st.udp_rx.datagrams;
                    let gap = heard.elapsed();
                    if gap > Duration::from_millis(300) {
                        t.last_outage_ms = gap.as_secs_f32() * 1000.0;
                        s.events.push("link", format!("silence of {:.0} ms ended", t.last_outage_ms));
                    }
                    heard = Instant::now();
                }
                let quiet = heard.elapsed();
                let since_rebind = last_rebind.map_or(Duration::MAX, |x| x.elapsed());

                if ping.is_multiple_of(5) || quiet > SUSPICIOUS {
                    let now = route_source(remote);
                    match now {
                        None if !no_route => {
                            no_route = true;
                            s.events.push("link", "no route to the host");
                        }
                        Some(ip) => {
                            no_route = false;
                            let moved = Some(ip) != local;
                            // A dead socket on an unchanged address also exists:
                            // same lease on another adapter, or a driver reset.
                            if moved || (quiet > SUSPICIOUS && since_rebind > SILENCE) {
                                match move_to_new_socket(&ep) {
                                    Ok(()) => {
                                        last_rebind = Some(Instant::now());
                                        // Make the host see the new address now.
                                        let d = Dgram::Ping { id: ping, client_us: now_us() };
                                        let _ = conn.send_datagram(wire::encode(&d).into());
                                        if moved {
                                            t.migrations += 1;
                                            let new = link_for(ip);
                                            s.events.push("link", format!(
                                                "moving {} ({}) -> {} ({})", link.name, link.kind.label(), new.name, new.kind.label()));
                                            link = new;
                                            local = Some(ip);
                                        }
                                    }
                                    Err(e) => s.events.push("link", format!("cannot open a new socket: {e:#}")),
                                }
                            }
                        }
                        None => {}
                    }
                }
                let patience = if last_rebind.is_some_and(|x| x.elapsed() < Duration::from_millis(800)) {
                    SILENCE + Duration::from_millis(800)
                } else {
                    SILENCE
                };
                if quiet > patience {
                    conn.close(close::LINK_LOST.into(), b"");
                    break End::Lost(format!("link went silent on {} ({})", link.name, link.kind.label()));
                }
                if ping.is_multiple_of(5) {
                    t.recv_bytes = base.0 + st.udp_rx.bytes;
                    t.sent_bytes = base.1 + st.udp_tx.bytes;
                    stats.update(s, &conn, t, &link, local, &welcome, *jitter.lock(), quiet);
                }
                if ping.is_multiple_of(8) && welcome.clipboard_allowed {
                    share_clipboard(s, clip, &out);
                }
            }
        }
    };
    tasks.shutdown().await;
    (end, heard)
}

fn ended(c: &quinn::Connection) -> bool {
    matches!(c.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(c)) if c.error_code.into_inner() as u32 == close::ENDED)
}

fn share_clipboard(s: &Shared, clip: &mut Option<Box<dyn Clip>>, out: &mpsc::Sender<ClientMsg>) {
    if !s.clipboard_on.load(Relaxed) {
        // Closing it also forgets what was seen, so nothing copied while
        // sharing is off is sent when it is switched on.
        if let Some(c) = clip.as_mut() {
            let _ = c.take_change();
        }
        return;
    }
    if clip.is_none() {
        *clip = SystemClip::open().map(|c| Box::new(c) as Box<dyn Clip>);
        if clip.is_none() {
            s.clipboard_on.store(false, Relaxed);
            s.events.push("clipboard", "no system clipboard is available");
        }
    }
    if let Some(c) = clip.as_mut() {
        if let Some(x) = tokio::task::block_in_place(|| c.take_change()) {
            let _ = out.try_send(ClientMsg::Clipboard(x));
        }
    }
}

async fn frames(
    s: Arc<Shared>,
    conn: quinn::Connection,
    decoder: Arc<DecodeThread>,
) -> Result<()> {
    let mut reads: JoinSet<Result<Vec<u8>>> = JoinSet::new();
    let mut order = Reorder::default();
    let mut dropped = 0;
    let mut stalled: Option<Instant> = None;
    let mut patience = FIRST_PATIENCE;
    let mut check = interval(Duration::from_millis(200));
    loop {
        let raw = tokio::select! {
            r = conn.accept_uni() => {
                let mut r = r?;
                reads.spawn(async move { Ok(r.read_to_end(MAX_FRAME).await?) });
                continue;
            }
            Some(r) = reads.join_next() => match r? {
                Ok(b) => b,
                Err(e) => {
                    if conn.close_reason().is_some() {
                        return Err(e);
                    }
                    continue; // one broken frame; the gap handling asks for a keyframe
                }
            },
            _ = check.tick() => {
                stalled = if order.waiting() { stalled.or(Some(Instant::now())) } else { None };
                // Late frames do arrive; only a broken stream leaves a gap. A
                // keyframe is large, so asking early on a slow link delays the
                // very frames being waited for, and asking repeatedly would
                // keep the link clogged for good.
                if stalled.is_some_and(|x| x.elapsed() > patience) {
                    stalled = None;
                    patience = (patience * 2).min(Duration::from_secs(8));
                    s.want_key.notify_one();
                }
                continue;
            }
        };
        let f = wire::split_frame(raw)?;
        s.n.frames.fetch_add(1, Relaxed);
        let ready = order.push(f);
        s.n.dropped.fetch_add(order.dropped - dropped, Relaxed);
        dropped = order.dropped;
        let Some(last) = ready.last().map(|f| f.0.id) else { continue };
        // Progress: whatever is missing now is a new, separate wait.
        stalled = None;
        patience = FIRST_PATIENCE;
        for f in ready {
            decoder.push(f);
        }
        s.n.received.store(last, Relaxed);
        send_feedback(&s, &conn);
    }
}

/// Sent for every frame and repeated on a timer. The repetition matters: the
/// host pauses when too many frames are unconfirmed, so losing the last
/// confirmation would otherwise stop the picture for good.
fn send_feedback(s: &Shared, conn: &quinn::Connection) {
    let (cpu, wifi) = {
        let x = s.sample.lock();
        (x.client_cpu, x.link_type == LinkKind::WiFi.label())
    };
    let fb = Feedback {
        received: s.n.received.load(Relaxed),
        decode_queue: s.n.queue.load(Relaxed).min(255) as u8,
        decode_us: s.n.decode_us_avg.load(Relaxed),
        cpu,
        cores: cores().min(255) as u8,
        wifi,
    };
    let _ = conn.send_datagram(wire::encode(&Dgram::Feedback(fb)).into());
}

/// `jitter` receives (smoothed RTT in ms, RFC 3550-style jitter in ms).
async fn datagrams(s: Arc<Shared>, conn: quinn::Connection, jitter: Arc<parking_lot::Mutex<(f32, f32)>>) -> Result<()> {
    let mut best = u64::MAX;
    let mut age = 0u32;
    let mut last = 0f32;
    let mut cursor_seq = 0;
    loop {
        let d = conn.read_datagram().await?;
        match wire::decode::<Dgram>(&d) {
            Ok(Dgram::Pong { client_us, host_us, .. }) => {
                let now = now_us();
                let Some(rtt) = now.checked_sub(client_us) else { continue };
                age += 1;
                // The fastest exchange gives the best clock estimate; look for
                // a fresh one now and then because clocks drift.
                if rtt < best || age > 300 {
                    best = rtt;
                    age = 0;
                    *s.clock_offset.lock() = Some(host_us as i64 - (client_us + rtt / 2) as i64);
                }
                let ms = rtt as f32 / 1000.0;
                let mut j = jitter.lock();
                if last > 0.0 {
                    j.1 += ((ms - last).abs() - j.1) / 16.0;
                }
                j.0 = if j.0 == 0.0 { ms } else { j.0 * 0.8 + ms * 0.2 };
                last = ms;
            }
            Ok(Dgram::CursorPos { seq, x, y, visible }) if seq > cursor_seq => {
                cursor_seq = seq;
                let mut g = s.cursor.lock();
                (g.x, g.y, g.visible) = (x, y, visible);
                drop(g);
                s.wake(Wake::Cursor);
            }
            _ => {}
        }
    }
}

struct StatsState {
    cpu: CpuMeter,
    recv: Rate,
    send: Rate,
    net: Rate,
    dec: Rate,
    ren: Rate,
    n: u32,
}

impl StatsState {
    fn new(s: &Shared, c: &quinn::Connection) -> Self {
        let mut x = Self {
            cpu: CpuMeter::default(),
            recv: Rate::default(),
            send: Rate::default(),
            net: Rate::default(),
            dec: Rate::default(),
            ren: Rate::default(),
            n: 0,
        };
        let st = c.stats();
        x.recv.of_total(st.udp_rx.bytes);
        x.send.of_total(st.udp_tx.bytes);
        x.net.of_total(s.n.frames.load(Relaxed));
        x.dec.of_total(s.n.decoded.load(Relaxed));
        x.ren.of_total(s.n.rendered.load(Relaxed));
        x
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        s: &Shared,
        c: &quinn::Connection,
        t: &Totals,
        link: &Link,
        local: Option<IpAddr>,
        w: &Welcome,
        jitter: (f32, f32),
        quiet: Duration,
    ) {
        let st = c.stats();
        let h = s.host.lock().clone();
        let host_link = if h.link.name.is_empty() { &w.host_link } else { &h.link };
        let new = Sample {
            unix_ms: unix_ms(),
            state: if quiet > SUSPICIOUS { "silent" } else { "connected" }.into(),
            link_type: link.kind.label().into(),
            interface: link.name.clone(),
            local_ip: local.map(|i| i.to_string()).unwrap_or_default(),
            host_addr: c.remote_address().to_string(),
            host_link_type: host_link.kind.label().into(),
            rtt_ms: jitter.0,
            jitter_ms: jitter.1,
            recv_mbps: self.recv.of_total(st.udp_rx.bytes) * 8.0 / 1e6,
            send_mbps: self.send.of_total(st.udp_tx.bytes) * 8.0 / 1e6,
            capture_fps: h.capture_fps,
            encode_fps: h.encode_fps,
            network_fps: self.net.of_total(s.n.frames.load(Relaxed)),
            decode_fps: self.dec.of_total(s.n.decoded.load(Relaxed)),
            render_fps: self.ren.of_total(s.n.rendered.load(Relaxed)),
            encode_ms: h.encode_ms,
            decode_ms: s.n.decode_us_avg.load(Relaxed) as f32 / 1000.0,
            latency_ms: s.n.latency_us.load(Relaxed) as f32 / 1000.0,
            frames_received: s.n.frames.load(Relaxed),
            frames_dropped: s.n.dropped.load(Relaxed),
            host_skipped: h.skipped_backlog,
            encoder_queue: h.encoder_queue,
            decoder_queue: s.n.queue.load(Relaxed),
            tier: h.tier,
            tier_name: h.tier_name,
            target_kbps: h.target_kbps,
            client_cpu: self.cpu.sample(),
            client_rss_mb: rss_bytes() as f32 / 1e6,
            host_cpu: h.cpu,
            migrations: t.migrations,
            disconnects: t.disconnects,
            last_disconnect: t.last_reason.clone(),
            last_reconnect_ms: t.last_reconnect_ms,
            last_outage_ms: t.last_outage_ms,
            resumed: t.resumed,
            capture_backend: h.capture_backend,
            encoder: h.encoder,
        };
        self.n += 1;
        if self.n.is_multiple_of(4) {
            if let Some(l) = &s.log {
                l.lock().sample(&new);
            }
        }
        *s.sample.lock() = new;
        s.wake(Wake::Hud);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_addresses_are_filtered() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        let mut k = vec![];
        merge_addrs(
            &mut k,
            &[a("192.168.1.5:1")],
            &[a("8.8.8.8:1"), a("127.0.0.1:1"), a("192.168.1.6:1"), a("192.168.1.5:1")],
            a("192.168.1.5:1"),
        );
        assert_eq!(k, vec![a("192.168.1.5:1"), a("192.168.1.6:1")]);
    }
}
