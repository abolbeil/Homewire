//! Baseline LAN measurements: throughput both ways, loss, and how much the
//! round trip grows while the link is busy (bufferbloat).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use homewire_proto::net::{is_lan, link_for, route_source, udp_socket};
use homewire_proto::telemetry::unix_ms;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};

pub const PORT: u16 = 47992;

/// Answers measurements from LAN peers. It has no login, so run it only while
/// testing: it can waste bandwidth but gives access to nothing.
pub async fn serve(bind: SocketAddr) -> Result<()> {
    if !is_lan(bind.ip()) {
        bail!("{} is not a LAN address", bind.ip());
    }
    let tcp = TcpListener::bind(bind).await.with_context(|| format!("cannot listen on {bind}"))?;
    let u = udp_socket(bind)?;
    u.set_nonblocking(true)?;
    let udp = UdpSocket::from_std(u)?;
    let slots = Arc::new(Semaphore::new(4));
    tokio::join!(
        async {
            // Same size back to the sender, so it cannot amplify traffic.
            let mut b = vec![0u8; 2048];
            loop {
                if let Ok((n, from)) = udp.recv_from(&mut b).await {
                    if is_lan(from.ip()) {
                        let _ = udp.send_to(&b[..n], from).await;
                    }
                }
            }
        },
        async {
            loop {
                let Ok((s, from)) = tcp.accept().await else {
                    sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                if is_lan(from.ip()) {
                    tokio::spawn(async move {
                        let _ = timeout(Duration::from_secs(70), stream(s)).await;
                        drop(slot);
                    });
                }
            }
        }
    );
    Ok(())
}

async fn stream(mut s: TcpStream) -> Result<()> {
    let mut b = vec![0x5au8; 256 * 1024];
    match s.read_u8().await? {
        b'U' => while s.read(&mut b).await? > 0 {},
        b'D' => loop {
            s.write_all(&b).await?;
        },
        _ => {}
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Rtt {
    pub sent: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub jitter_ms: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub unix_ms: u64,
    pub label: String,
    pub interface: String,
    pub link_type: String,
    pub download_mbps: f64,
    pub upload_mbps: f64,
    pub idle: Rtt,
    pub during_download: Rtt,
    pub during_upload: Rtt,
    /// 1200-byte packets at a video-like rate.
    pub stream_mbps: f64,
    pub stream: Rtt,
    pub bufferbloat_ms: f64,
    pub grade: char,
}

async fn echo_test(host: SocketAddr, size: usize, gap: Duration, run: Duration) -> Result<Rtt> {
    let any = if host.ip().is_loopback() { "127.0.0.1:0" } else { "0.0.0.0:0" };
    let u = udp_socket(any.parse()?)?;
    u.set_nonblocking(true)?;
    let s = UdpSocket::from_std(u)?;
    s.connect(host).await?;
    let start = Instant::now();
    let (mut sent, mut times) = (0u32, Vec::<(u32, f64)>::new());
    let mut b = vec![0u8; 2048];
    let mut take = |b: &[u8]| {
        if b.len() >= 12 {
            let i = u32::from_le_bytes(b[..4].try_into().unwrap_or_default());
            let t = u64::from_le_bytes(b[4..12].try_into().unwrap_or_default());
            times.push((i, (start.elapsed().as_nanos() as u64).saturating_sub(t) as f64 / 1e6));
        }
    };
    while start.elapsed() < run {
        // Send whatever is due, so coarse timers do not lower the rate.
        while start.elapsed() >= gap * sent && start.elapsed() < run {
            let mut m = vec![0u8; size.max(12)];
            m[..4].copy_from_slice(&sent.to_le_bytes());
            m[4..12].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_le_bytes());
            let _ = s.send(&m).await;
            sent += 1;
        }
        let next = tokio::time::Instant::from_std(start + gap * sent);
        while let Ok(r) = tokio::time::timeout_at(next, s.recv(&mut b)).await {
            if let Ok(n) = r {
                take(&b[..n]);
            }
        }
    }
    while let Ok(Ok(n)) = timeout(Duration::from_millis(500), s.recv(&mut b)).await {
        take(&b[..n]);
    }
    times.sort_by_key(|t| t.0);
    let jitter = times.windows(2).map(|w| (w[1].1 - w[0].1).abs()).sum::<f64>() / times.len().max(2) as f64;
    let mut v: Vec<f64> = times.iter().map(|t| t.1).collect();
    v.sort_by(f64::total_cmp);
    let q = |p: f64| v.get(((v.len() as f64 - 1.0).max(0.0) * p) as usize).copied().unwrap_or(0.0);
    Ok(Rtt {
        sent,
        received: v.len() as u32,
        loss_pct: 100.0 * (1.0 - v.len() as f64 / f64::from(sent.max(1))),
        median_ms: q(0.5),
        p95_ms: q(0.95),
        max_ms: q(1.0),
        jitter_ms: jitter,
    })
}

/// Moves data for `run` over `n` TCP streams while measuring small echoes.
async fn load(host: SocketAddr, up: bool, run: Duration) -> Result<(f64, Rtt)> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut tasks = tokio::task::JoinSet::new();
    let start = Instant::now();
    for _ in 0..2 {
        let mut s = timeout(Duration::from_secs(3), TcpStream::connect(host))
            .await
            .context("the measurement server does not answer (is `hwnet serve` running there?)")??;
        let stop = stop.clone();
        tasks.spawn(async move {
            let mut b = vec![0x33u8; 256 * 1024];
            let mut total = 0u64;
            if s.write_u8(if up { b'U' } else { b'D' }).await.is_err() {
                return 0;
            }
            while !stop.load(Relaxed) {
                let r = if up { s.write(&b).await } else { s.read(&mut b).await };
                match r {
                    Ok(n) if n > 0 => total += n as u64,
                    _ => break,
                }
            }
            total
        });
    }
    let rtt = echo_test(host, 64, Duration::from_millis(20), run).await?;
    stop.store(true, Relaxed);
    let secs = start.elapsed().as_secs_f64();
    let mut total = 0;
    while let Ok(Some(r)) = timeout(Duration::from_secs(2), tasks.join_next()).await {
        total += r.unwrap_or(0);
    }
    Ok((total as f64 * 8.0 / 1e6 / secs, rtt))
}

pub async fn run(host: SocketAddr, label: &str, secs: u64, stream_mbps: f64) -> Result<Report> {
    if !is_lan(host.ip()) {
        bail!("{} is not a LAN address", host.ip());
    }
    let link = route_source(host).map(link_for).unwrap_or_default();
    let run = Duration::from_secs(secs.clamp(1, 60));
    let idle = echo_test(host, 64, Duration::from_millis(20), run).await?;
    if idle.received == 0 {
        bail!("no answer from {host}; check `hwnet serve` and the firewall rule for UDP and TCP {PORT}");
    }
    let (download_mbps, during_download) = load(host, false, run).await?;
    let (upload_mbps, during_upload) = load(host, true, run).await?;
    let gap = Duration::from_secs_f64(1228.0 * 8.0 / (stream_mbps.clamp(0.1, 900.0) * 1e6));
    let stream = echo_test(host, 1200, gap, run).await?;
    let bloat = (during_download.p95_ms.max(during_upload.p95_ms) - idle.median_ms).max(0.0);
    Ok(Report {
        unix_ms: unix_ms(),
        label: label.into(),
        interface: link.name,
        link_type: link.kind.label().into(),
        download_mbps,
        upload_mbps,
        idle,
        during_download,
        during_upload,
        stream_mbps,
        stream,
        bufferbloat_ms: bloat,
        grade: match bloat {
            b if b < 5.0 => 'A',
            b if b < 30.0 => 'B',
            b if b < 60.0 => 'C',
            b if b < 200.0 => 'D',
            _ => 'F',
        },
    })
}

pub fn print(r: &Report) {
    println!("{} over {} ({})", r.label, r.link_type, r.interface);
    println!("  download   {:8.1} Mbps", r.download_mbps);
    println!("  upload     {:8.1} Mbps", r.upload_mbps);
    let row = |n: &str, x: &Rtt| {
        println!(
            "  {n:<16} median {:6.2} ms  p95 {:7.2} ms  max {:7.2} ms  jitter {:5.2} ms  loss {:5.2} %",
            x.median_ms, x.p95_ms, x.max_ms, x.jitter_ms, x.loss_pct
        );
    };
    row("idle", &r.idle);
    row("during download", &r.during_download);
    row("during upload", &r.during_upload);
    row(&format!("{:.0} Mbps stream", r.stream_mbps), &r.stream);
    println!("  bufferbloat {:.1} ms, grade {}", r.bufferbloat_ms, r.grade);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn measures_loopback() {
        let a: SocketAddr = "127.0.0.1:47996".parse().unwrap();
        let srv = tokio::spawn(serve(a));
        sleep(Duration::from_millis(200)).await;
        let r = run(a, "test", 1, 10.0).await.unwrap();
        assert!(r.download_mbps > 50.0 && r.upload_mbps > 50.0, "{r:?}");
        assert!(r.idle.loss_pct < 5.0);
        assert!(r.stream.sent > 900, "{}", r.stream.sent);
        assert!(run("127.0.0.1:47997".parse().unwrap(), "x", 1, 1.0).await.is_err());
        srv.abort();
    }
}
