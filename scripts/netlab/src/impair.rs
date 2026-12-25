//! A UDP proxy that behaves like a bad link: loss, delay, jitter, a bandwidth
//! cap with a finite queue, blackouts, and address changes.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use homewire_proto::net::udp_socket;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep_until, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Impairment {
    /// Percent of packets dropped, each direction.
    pub loss: f64,
    /// One-way delay in milliseconds, each direction.
    pub delay_ms: f64,
    /// Extra random one-way delay, 0..jitter. Reorders packets.
    pub jitter_ms: f64,
    /// Bandwidth cap in kbit/s, each direction; 0 = none.
    pub kbps: u32,
    /// Queue in front of the cap, in milliseconds of traffic.
    pub queue_ms: u32,
    /// Nothing passes.
    pub down: bool,
}
impl Default for Impairment {
    fn default() -> Self {
        Self {
            loss: 0.0,
            delay_ms: 0.0,
            jitter_ms: 0.0,
            kbps: 0,
            queue_ms: 200,
            down: false,
        }
    }
}

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[derive(Default)]
pub struct Stats {
    pub passed: AtomicU64,
    pub lost: AtomicU64,
    pub overflowed: AtomicU64,
}

struct Common {
    imp: Mutex<Impairment>,
    stats: Stats,
    generation: AtomicU64,
}

/// Due time, order, contents, outgoing socket, destination.
type Held = (Instant, u64, Vec<u8>, Arc<UdpSocket>, SocketAddr);

/// One direction of the link.
struct Lane {
    tx: mpsc::UnboundedSender<Held>,
    c: Arc<Common>,
    st: Mutex<(Instant, u64, Rng)>,
}

type Item = Reverse<(Instant, u64)>;

impl Lane {
    fn start(c: Arc<Common>, seed: u64, tasks: &mut JoinSet<()>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Held>();
        tasks.spawn(async move {
            let mut order: BinaryHeap<Item> = BinaryHeap::new();
            let mut body = HashMap::new();
            loop {
                let due = order.peek().map(|Reverse((t, _))| *t);
                tokio::select! {
                    m = rx.recv() => {
                        let Some((at, n, b, s, to)) = m else { return };
                        order.push(Reverse((at, n)));
                        body.insert(n, (b, s, to));
                    }
                    () = async { match due { Some(t) => sleep_until(t).await, None => std::future::pending().await } } => {
                        while order.peek().is_some_and(|Reverse((t, _))| *t <= Instant::now()) {
                            let Some(Reverse((_, n))) = order.pop() else { break };
                            if let Some((b, s, to)) = body.remove(&n) {
                                let _ = s.send_to(&b, to).await;
                            }
                        }
                    }
                }
            }
        });
        Self {
            tx,
            c,
            st: Mutex::new((Instant::now(), 0, Rng(seed | 1))),
        }
    }

    fn send(&self, b: &[u8], s: &Arc<UdpSocket>, to: SocketAddr) {
        let p = *self.c.imp.lock();
        let mut g = self.st.lock();
        let now = Instant::now();
        if p.down || g.2.unit() * 100.0 < p.loss {
            self.c.stats.lost.fetch_add(1, Relaxed);
            return;
        }
        let mut leave = now;
        if p.kbps > 0 {
            let start = g.0.max(now);
            if start - now > Duration::from_millis(p.queue_ms.into()) {
                self.c.stats.overflowed.fetch_add(1, Relaxed);
                return;
            }
            // 28 bytes of IP and UDP header also use the link.
            leave = start + Duration::from_secs_f64((b.len() + 28) as f64 * 8.0 / (f64::from(p.kbps) * 1000.0));
            g.0 = leave;
        }
        let extra = p.delay_ms + p.jitter_ms * g.2.unit();
        g.1 += 1;
        let n = g.1;
        self.c.stats.passed.fetch_add(1, Relaxed);
        let _ = self.tx.send((leave + Duration::from_secs_f64(extra / 1000.0), n, b.to_vec(), s.clone(), to));
    }
}

pub struct Proxy {
    c: Arc<Common>,
    addr: SocketAddr,
    _tasks: JoinSet<()>,
}

impl Proxy {
    pub async fn start(listen: SocketAddr, target: SocketAddr, imp: Impairment) -> Result<Self> {
        let std_sock = udp_socket(listen)?;
        std_sock.set_nonblocking(true)?;
        let front = Arc::new(UdpSocket::from_std(std_sock)?);
        let addr = front.local_addr()?;
        let c = Arc::new(Common {
            imp: Mutex::new(imp),
            stats: Stats::default(),
            generation: AtomicU64::new(0),
        });
        let mut tasks = JoinSet::new();
        let up = Arc::new(Lane::start(c.clone(), 0x9e37_79b9_7f4a_7c15, &mut tasks));
        let down = Arc::new(Lane::start(c.clone(), 0xc2b2_ae3d_27d4_eb4f, &mut tasks));
        let common = c.clone();
        tasks.spawn(async move {
            // One outgoing socket per client, as a router would have.
            let mut flows: HashMap<SocketAddr, (Arc<UdpSocket>, u64, Instant)> = HashMap::new();
            let mut readers: JoinSet<()> = JoinSet::new();
            let mut buf = vec![0u8; 65536];
            loop {
                let (n, from) = match front.recv_from(&mut buf).await {
                    Ok(x) => x,
                    Err(_) => continue, // Windows reports ICMP errors here
                };
                let gen = common.generation.load(Relaxed);
                flows.retain(|_, f| f.2.elapsed() < Duration::from_secs(60));
                while readers.try_join_next().is_some() {}
                let stale = flows.get(&from).is_none_or(|f| f.1 != gen);
                if stale {
                    let any = if target.ip().is_loopback() { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
                    let Ok(s) = udp_socket((any, 0).into()) else { continue };
                    if s.set_nonblocking(true).is_err() {
                        continue;
                    }
                    let Ok(s) = UdpSocket::from_std(s) else { continue };
                    let s = Arc::new(s);
                    flows.insert(from, (s.clone(), gen, Instant::now()));
                    let (front, down) = (front.clone(), down.clone());
                    readers.spawn(async move {
                        let mut b = vec![0u8; 65536];
                        loop {
                            match tokio::time::timeout(Duration::from_secs(60), s.recv_from(&mut b)).await {
                                Ok(Ok((n, a))) if a == target => down.send(&b[..n], &front, from),
                                Ok(_) => {}
                                Err(_) => return,
                            }
                        }
                    });
                }
                if let Some(f) = flows.get_mut(&from) {
                    f.2 = Instant::now();
                    up.send(&buf[..n], &f.0, target);
                }
            }
        });
        Ok(Self { c, addr, _tasks: tasks })
    }
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
    pub fn set(&self, i: Impairment) {
        *self.c.imp.lock() = i;
    }
    /// From now on the host sees the client at a different address, exactly as
    /// after an Ethernet/Wi-Fi switch; packets to the old address are lost to
    /// the client only when `down` was used around it.
    pub fn change_address(&self) {
        self.c.generation.fetch_add(1, Relaxed);
    }
    /// (passed, lost on purpose, dropped by the full queue)
    pub fn stats(&self) -> (u64, u64, u64) {
        let s = &self.c.stats;
        (s.passed.load(Relaxed), s.lost.load(Relaxed), s.overflowed.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn echo() -> SocketAddr {
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let a = s.local_addr().unwrap();
        tokio::spawn(async move {
            let mut b = [0u8; 2000];
            while let Ok((n, f)) = s.recv_from(&mut b).await {
                let _ = s.send_to(&b[..n], f).await;
            }
        });
        a
    }

    /// Sends `n` packets of 1000 bytes; returns how many came back and the mean RTT.
    async fn probe(p: &Proxy, n: u32, gap: Duration) -> (u32, f64) {
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        s.connect(p.addr()).await.unwrap();
        let mut sent = Vec::new();
        let (mut got, mut sum) = (0, 0.0);
        let mut b = [0u8; 2000];
        for i in 0..n {
            sent.push(Instant::now());
            let mut m = vec![0u8; 1000];
            m[..4].copy_from_slice(&i.to_le_bytes());
            s.send(&m).await.unwrap();
            let next = Instant::now() + gap;
            while let Ok(Ok(_)) = tokio::time::timeout_at(next, s.recv(&mut b)).await {
                let i = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
                got += 1;
                sum += sent[i].elapsed().as_secs_f64() * 1000.0;
            }
        }
        while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(600), s.recv(&mut b)).await {
            let i = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
            got += 1;
            sum += sent[i].elapsed().as_secs_f64() * 1000.0;
        }
        (got, sum / f64::from(got.max(1)))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delay_loss_and_blackout_are_real() {
        let imp = Impairment { delay_ms: 20.0, ..Default::default() };
        let p = Proxy::start("127.0.0.1:0".parse().unwrap(), echo().await, imp).await.unwrap();
        let (got, rtt) = probe(&p, 50, Duration::from_millis(2)).await;
        assert_eq!(got, 50);
        assert!((38.0..60.0).contains(&rtt), "{rtt}");
        p.set(Impairment { loss: 20.0, ..Default::default() });
        let (got, _) = probe(&p, 1000, Duration::from_micros(300)).await;
        // Both directions: 0.8 * 0.8 = 64 %.
        assert!((560..720).contains(&got), "{got}");
        p.set(Impairment { down: true, ..Default::default() });
        assert_eq!(probe(&p, 20, Duration::from_millis(1)).await.0, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_cap_builds_a_queue_and_overflows() {
        let imp = Impairment { kbps: 1000, queue_ms: 100, ..Default::default() };
        let p = Proxy::start("127.0.0.1:0".parse().unwrap(), echo().await, imp).await.unwrap();
        // Sending 100 packets takes up to 150 ms here; the link carries about
        // 122 a second and the queue holds 100 ms, so most must overflow.
        let (got, rtt) = probe(&p, 100, Duration::ZERO).await;
        assert!((10..=35).contains(&got), "{got}");
        assert!(rtt > 40.0, "{rtt}");
        assert!(p.stats().2 > 60, "{:?}", p.stats());
    }
}
