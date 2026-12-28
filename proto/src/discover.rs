//! Finding the desktop on the LAN with a broadcast question.
//!
//! The desktop answers with a tag that only somebody who already knows its
//! fingerprint can recognise. Its name is told only while it is pairing.
//! Answers are hints: the TLS handshake decides who is trusted.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::{interval, timeout_at, Instant};

use crate::identity::{ct_eq, random, Fingerprint};
use crate::net::{is_lan, lan_interfaces, udp_socket, Mac};
use crate::wake::own_macs;
use crate::wire::{decode, encode};

const MAGIC: [u8; 8] = *b"HOMEWIR1";

#[derive(Serialize, Deserialize)]
struct Ask {
    magic: [u8; 8],
    nonce: [u8; 16],
    /// Keeps questions at least as long as answers, so the desktop cannot be
    /// used to amplify traffic.
    pad: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    magic: [u8; 8],
    tag: [u8; 16],
    /// 0 when not sharing.
    port: u16,
    /// Present while pairing: port and name.
    pairing: Option<(u16, String)>,
}

/// The version of Homewire this program belongs to.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const MAGIC_VERSION: [u8; 8] = *b"HOMEWIRV";

/// Tells one's version and asks for the other's. Only for showing it: anybody
/// could claim anything here. Versions before 0.3.2 do not answer.
#[derive(Serialize, Deserialize)]
struct VersionNote {
    magic: [u8; 8],
    nonce: [u8; 16],
    version: String,
    /// Filling in a question. In an answer, the network cards that wake the
    /// desktop, six bytes each; every computer near it can see them anyway.
    pad: Vec<u8>,
}

fn plausible_version(v: &str) -> bool {
    !v.is_empty() && v.len() <= 16 && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn tag(fp: &Fingerprint, nonce: &[u8; 16]) -> [u8; 16] {
    let mut b = fp.0.to_vec();
    b.extend_from_slice(nonce);
    let mut t = [0; 16];
    t.copy_from_slice(&Fingerprint::of(&b).0[..16]);
    t
}

/// What the desktop currently offers; the owner updates it at will.
pub struct Offer {
    pub fingerprint: Fingerprint,
    pub name: String,
    pub sharing: AtomicU16,
    pub pairing: AtomicU16,
    /// Versions that laptops told about themselves.
    pub laptops: Mutex<HashMap<IpAddr, String>>,
    /// Network cards that wake this computer, for laptops to remember.
    pub macs: Mutex<Vec<Mac>>,
}

impl Offer {
    pub fn new(fingerprint: Fingerprint, name: String) -> Self {
        Self { fingerprint, name, sharing: 0.into(), pairing: 0.into(), laptops: Mutex::default(), macs: Mutex::default() }
    }
}

/// Answers questions until dropped.
pub struct Responder {
    _task: JoinSet<()>,
}

impl Responder {
    pub fn start(port: u16, loopback: bool, offer: Arc<Offer>) -> Self {
        let mut t = JoinSet::new();
        t.spawn(async move {
            let mut open: JoinSet<IpAddr> = JoinSet::new();
            let mut have: Vec<IpAddr> = Vec::new();
            let mut tick = interval(Duration::from_secs(3));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut awake = std::time::SystemTime::now();
            let mut ticks = 0u32;
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        // After sleep, old sockets may be deaf.
                        let now = std::time::SystemTime::now();
                        if now.duration_since(awake).is_ok_and(|d| d > Duration::from_secs(20)) {
                            open.shutdown().await;
                            have.clear();
                        }
                        awake = now;
                        if ticks.is_multiple_of(10) {
                            *offer.macs.lock() = own_macs();
                        }
                        ticks = ticks.wrapping_add(1);
                    }
                    Some(r) = open.join_next() => {
                        if let Ok(ip) = r {
                            have.retain(|h| *h != ip);
                        }
                        continue;
                    }
                }
                // Windows delivers broadcasts to a socket bound to the
                // interface address. Unix only does so for the wildcard.
                let want: Vec<IpAddr> = if cfg!(windows) {
                    lan_interfaces(loopback).iter().map(|i| i.ip).collect()
                } else {
                    vec![Ipv4Addr::UNSPECIFIED.into()]
                };
                for ip in want {
                    if have.contains(&ip) {
                        continue;
                    }
                    if let Ok(s) = open_socket(SocketAddr::new(ip, port)) {
                        have.push(ip);
                        let offer = offer.clone();
                        open.spawn(async move {
                            serve(s, &offer).await;
                            ip
                        });
                    }
                }
            }
        });
        Self { _task: t }
    }
}

fn open_socket(a: SocketAddr) -> Result<UdpSocket> {
    let s = udp_socket(a)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(s)?)
}

async fn serve(s: UdpSocket, o: &Offer) {
    let mut b = [0u8; 512];
    let mut errors = 0;
    loop {
        let (n, from) = match s.recv_from(&mut b).await {
            Ok(x) => x,
            Err(_) => {
                // Windows reports other sockets' troubles here; a vanished
                // interface fails every time.
                errors += 1;
                if errors > 20 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        errors = 0;
        if !is_lan(from.ip()) {
            continue;
        }
        let pair = o.pairing.load(Relaxed);
        let port = o.sharing.load(Relaxed);
        if let Ok(q) = decode::<VersionNote>(&b[..n]) {
            if q.magic == MAGIC_VERSION && plausible_version(&q.version) && (pair != 0 || port != 0) {
                {
                    let mut l = o.laptops.lock();
                    if l.len() >= 32 {
                        l.clear();
                    }
                    l.insert(from.ip(), q.version);
                }
                let a = encode(&VersionNote { magic: MAGIC_VERSION, nonce: q.nonce, version: VERSION.into(), pad: o.macs.lock().concat() });
                if a.len() <= n {
                    let _ = s.send_to(&a, from).await;
                }
            }
            continue;
        }
        let Ok(q) = decode::<Ask>(&b[..n]) else { continue };
        if q.magic != MAGIC || (pair == 0 && port == 0) {
            continue;
        }
        let a = encode(&Answer {
            magic: MAGIC,
            tag: tag(&o.fingerprint, &q.nonce),
            port,
            pairing: (pair != 0).then(|| (pair, o.name.chars().take(40).collect())),
        });
        if a.len() <= n {
            let _ = s.send_to(&a, from).await;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub ip: IpAddr,
    /// Index into the fingerprints that were passed in.
    pub known: Option<usize>,
    pub port: u16,
    pub pairing: Option<(u16, String)>,
}

/// Asks one address whether Homewire runs there. `None` means silence: wrong
/// address, blocked, or Homewire is closed.
pub async fn ask(ip: IpAddr, port: u16, wait: Duration) -> Option<Found> {
    if !is_lan(ip) || !ip.is_ipv4() {
        return None;
    }
    let nonce: [u8; 16] = random();
    let q = encode(&Ask { magic: MAGIC, nonce, pad: vec![0; 200] });
    let s = open_socket(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)).ok()?;
    let end = Instant::now() + wait;
    let mut b = [0u8; 512];
    while Instant::now() < end {
        let _ = s.send_to(&q, SocketAddr::new(ip, port)).await;
        let next = end.min(Instant::now() + Duration::from_millis(250));
        if let Ok(Ok((n, from))) = timeout_at(next, s.recv_from(&mut b)).await {
            if let (true, Ok(a)) = (from.ip() == ip, decode::<Answer>(&b[..n])) {
                if a.magic == MAGIC {
                    return Some(Found { ip, known: None, port: a.port, pairing: a.pairing });
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    None
}

/// What a desktop tells about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct About {
    pub version: String,
    /// Empty for versions before 0.5.0.
    pub macs: Vec<Mac>,
}

/// Asks the desktop at `ip` about itself; `None` when it does not say.
pub async fn ask_about(ip: IpAddr, port: u16, wait: Duration) -> Option<About> {
    if !is_lan(ip) || !ip.is_ipv4() {
        return None;
    }
    let nonce: [u8; 16] = random();
    let q = encode(&VersionNote { magic: MAGIC_VERSION, nonce, version: VERSION.into(), pad: vec![0; 64] });
    let s = open_socket(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)).ok()?;
    let end = Instant::now() + wait;
    let mut b = [0u8; 512];
    while Instant::now() < end {
        let _ = s.send_to(&q, SocketAddr::new(ip, port)).await;
        let next = end.min(Instant::now() + Duration::from_millis(250));
        if let Ok(Ok((n, from))) = timeout_at(next, s.recv_from(&mut b)).await {
            if let (true, Ok(a)) = (from.ip() == ip, decode::<VersionNote>(&b[..n])) {
                if a.magic == MAGIC_VERSION && a.nonce == nonce && plausible_version(&a.version) {
                    let macs = a.pad.as_chunks::<6>().0.iter().take(6).copied().collect();
                    return Some(About { version: a.version, macs });
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    None
}

/// Asks on every LAN interface and collects answers for `wait`.
pub async fn search(port: u16, known: &[Fingerprint], loopback: bool, wait: Duration) -> Vec<Found> {
    let nonce: [u8; 16] = random();
    let q = encode(&Ask { magic: MAGIC, nonce, pad: vec![0; 200] });
    let mut tasks = JoinSet::new();
    let end = Instant::now() + wait;
    for i in lan_interfaces(loopback) {
        let q = q.clone();
        tasks.spawn(async move {
            let mut got = Vec::new();
            let Ok(s) = open_socket(SocketAddr::new(i.ip, 0)) else { return got };
            let to: IpAddr = if i.ip.is_loopback() { i.ip } else { Ipv4Addr::BROADCAST.into() };
            let mut b = [0u8; 512];
            let mut next = Instant::now();
            while Instant::now() < end {
                // Repeated, because Wi-Fi does not confirm broadcasts.
                if Instant::now() >= next {
                    let _ = s.send_to(&q, SocketAddr::new(to, port)).await;
                    next = Instant::now() + Duration::from_millis(250);
                }
                if let Ok(Ok((n, from))) = timeout_at(end.min(next), s.recv_from(&mut b)).await {
                    if let (true, Ok(a)) = (is_lan(from.ip()), decode::<Answer>(&b[..n])) {
                        if a.magic == MAGIC {
                            got.push((from.ip(), a));
                        }
                    }
                }
            }
            got
        });
    }
    let mut out: Vec<Found> = Vec::new();
    while let Some(r) = tasks.join_next().await {
        for (ip, a) in r.unwrap_or_default() {
            let f = Found {
                ip,
                known: known.iter().position(|k| ct_eq(&tag(k, &nonce), &a.tag)),
                port: a.port,
                pairing: a.pairing,
            };
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn finds_a_known_desktop_and_hides_its_name_unless_pairing() {
        let fp = Fingerprint([5; 32]);
        let offer = Arc::new(Offer::new(fp, "Desk".into()));
        let port = 40_000 + (std::process::id() % 9000) as u16;
        let _r = Responder::start(port, true, offer.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let look = |k: Vec<Fingerprint>| async move { search(port, &k, true, Duration::from_millis(400)).await };
        assert!(look(vec![fp]).await.is_empty(), "silent while it offers nothing");
        offer.sharing.store(47990, Relaxed);
        let f = look(vec![Fingerprint([1; 32]), fp]).await;
        assert!(f.iter().any(|f| f.known == Some(1) && f.port == 47990 && f.pairing.is_none()), "{f:?}");
        assert!(look(vec![]).await.iter().all(|f| f.known.is_none()));
        let v = || ask_about("127.0.0.1".parse().unwrap(), port, Duration::from_millis(400));
        *offer.macs.lock() = vec![[2, 0, 0, 0, 0, 7], [2, 0, 0, 0, 0, 8]];
        let about = v().await.unwrap();
        assert_eq!((about.version.as_str(), about.macs.len(), about.macs[1][5]), (VERSION, 2, 8));
        assert_eq!(offer.laptops.lock().values().next().map(String::as_str), Some(VERSION));
        offer.sharing.store(0, Relaxed);
        assert_eq!(v().await, None, "silent while it offers nothing");
        offer.sharing.store(47990, Relaxed);
        offer.pairing.store(47991, Relaxed);
        assert!(look(vec![]).await.iter().any(|f| f.pairing == Some((47991, "Desk".into()))));
        let one = |ip: &str| ask(ip.parse().unwrap(), port, Duration::from_millis(400));
        assert!(one("127.0.0.1").await.is_some_and(|f| f.pairing.is_some()));
        offer.pairing.store(0, Relaxed);
        assert!(one("127.0.0.1").await.is_some_and(|f| f.pairing.is_none() && f.port == 47990));
        assert!(one("8.8.8.8").await.is_none());
    }
}
