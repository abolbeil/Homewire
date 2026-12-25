use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use homewire_host::abr::Limits;
use homewire_host::pair::Pairing;
use homewire_host::platform::{Acquire, EncodeParams, Platform};
use homewire_host::server::{Host, HostConfig};
use homewire_host::soft::TestPlatform;
use homewire_proto::identity::{default_dir, Fingerprint, Identity, TrustStore};
use homewire_proto::net::lan_interfaces;
use homewire_proto::{now_us, DEFAULT_PAIR_PORT, DEFAULT_PORT};

/// Homewire host: lets your paired laptop see and control this computer.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Folder with this computer's key and allowlist.
    #[arg(long, global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create this computer's key and certificate.
    Init {
        /// Replace an existing key. Every laptop must pair again.
        #[arg(long)]
        rotate: bool,
    },
    /// Show this computer's fingerprint.
    Fingerprint,
    /// Show a one-time code and wait for a laptop to use it.
    Pair {
        #[arg(long, default_value_t = DEFAULT_PAIR_PORT)]
        port: u16,
        /// Seconds the code stays valid
        #[arg(long, default_value_t = 300)]
        valid: u64,
        #[arg(long)]
        bind: Vec<IpAddr>,
    },
    /// List, add or remove trusted laptops.
    #[command(subcommand)]
    Trust(Trust),
    /// Serve the desktop.
    Run(Run),
    /// List monitors.
    Monitors,
    /// Capture and encode for a few seconds and report speed. No network.
    Probe {
        #[arg(long, value_enum, default_value_t = Src::Auto)]
        source: Src,
        #[arg(long, default_value_t = 0)]
        monitor: usize,
        #[arg(long, default_value_t = 5)]
        seconds: u64,
    },
}

#[derive(Subcommand)]
enum Trust {
    List,
    Add { fingerprint: Fingerprint, name: String },
    Remove { fingerprint: Fingerprint },
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Src {
    /// GPU capture and encoder, falling back when unavailable
    Auto,
    /// GPU capture, CPU encoder
    DxgiCpu,
    /// GDI capture, CPU encoder
    Gdi,
    /// A generated picture; nothing real is captured or controlled
    Test,
}

#[derive(Args)]
struct Run {
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,
    /// Listen only on these LAN addresses (default: all LAN addresses)
    #[arg(long)]
    bind: Vec<IpAddr>,
    #[arg(long, value_enum, default_value_t = Src::Auto)]
    source: Src,
    /// 0 is the primary monitor
    #[arg(long, default_value_t = 0)]
    monitor: usize,
    #[arg(long, default_value_t = 60)]
    max_fps: u32,
    #[arg(long, default_value_t = 30)]
    max_mbps: u32,
    #[arg(long, default_value_t = 1080)]
    max_height: u32,
    /// Allow clipboard sharing (the laptop still has to switch it on)
    #[arg(long)]
    clipboard: bool,
    /// Let the laptop watch but not control
    #[arg(long)]
    view_only: bool,
    /// Minutes between new traffic keys and resume tokens
    #[arg(long, default_value_t = 10)]
    rotate_minutes: u64,
    /// Also listen on 127.0.0.1, for testing on one machine
    #[arg(long)]
    allow_loopback: bool,
}

fn platform(s: Src) -> Result<Arc<dyn Platform>> {
    if s == Src::Test {
        return Ok(Arc::new(TestPlatform::new(1920, 1080)));
    }
    #[cfg(windows)]
    {
        use homewire_host::win::{Source, WindowsPlatform};
        Ok(Arc::new(WindowsPlatform::new(match s {
            Src::DxgiCpu => Source::DxgiCpu,
            Src::Gdi => Source::Gdi,
            _ => Source::Auto,
        })))
    }
    #[cfg(not(windows))]
    bail!("only `--source test` is available on this system; the host is for Windows")
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "host".into())
}

fn main() -> Result<()> {
    #[cfg(windows)]
    {
        homewire_host::win::become_dpi_aware();
        // SAFETY: asks for 1 ms timers; frame pacing needs them.
        unsafe {
            windows::Win32::Media::timeBeginPeriod(1);
        }
    }
    let cli = Cli::parse();
    let dir = cli.dir.unwrap_or_else(|| default_dir("host"));
    let trust = TrustStore::new(&dir);
    match cli.cmd {
        Cmd::Init { rotate } => {
            let fp = if rotate {
                let id = Identity::generate("homewire host")?;
                id.save(&dir)?;
                println!("New key saved in {}. Pair every laptop again.", dir.display());
                id.fingerprint()
            } else {
                let (id, new) = Identity::load_or_create(&dir, "homewire host")?;
                println!("{} {}", if new { "Created a key in" } else { "Key already exists in" }, dir.display());
                id.fingerprint()
            };
            println!("Fingerprint: {fp}");
        }
        Cmd::Fingerprint => println!("{}", Identity::load(&dir)?.fingerprint()),
        Cmd::Pair { port, valid, bind } => pair(&dir, &trust, port, valid, &bind)?,
        Cmd::Trust(Trust::List) => {
            for (f, n) in trust.list() {
                println!("{f} {n}");
            }
        }
        Cmd::Trust(Trust::Add { fingerprint, name }) => trust.add(fingerprint, &name)?,
        Cmd::Trust(Trust::Remove { fingerprint }) => {
            if !trust.remove(&fingerprint)? {
                bail!("that fingerprint is not in the list");
            }
            println!("Removed. A running session ends within two seconds.");
        }
        Cmd::Run(r) => run(dir, &trust, r)?,
        Cmd::Monitors => {
            #[cfg(windows)]
            for (i, m) in homewire_host::win::monitors().iter().enumerate() {
                println!(
                    "{i}: {} {}x{} at {},{}{}",
                    m.device, m.rect.w, m.rect.h, m.rect.x, m.rect.y,
                    if m.primary { " (primary)" } else { "" }
                );
            }
            #[cfg(not(windows))]
            println!("only available on Windows");
        }
        Cmd::Probe { source, monitor, seconds } => probe(platform(source)?.as_ref(), monitor, seconds)?,
    }
    Ok(())
}

fn pair(dir: &Path, trust: &TrustStore, port: u16, valid: u64, bind: &[IpAddr]) -> Result<()> {
    let (id, _) = Identity::load_or_create(dir, "homewire host")?;
    let mut addrs: Vec<SocketAddr> = lan_interfaces(false).iter().map(|i| SocketAddr::new(i.ip, port)).collect();
    if !bind.is_empty() {
        addrs = bind.iter().map(|i| SocketAddr::new(*i, port)).collect();
    }
    let rt = tokio::runtime::Runtime::new()?;
    let (fp, name) = rt.block_on(async {
        let p = Pairing::open(&id, &addrs)?;
        println!("On the laptop, run this within {valid} seconds (any of these addresses):\n");
        for a in p.addrs() {
            println!("  homewire-client pair {} {}", a.ip(), p.code);
        }
        println!("\nThe code works once. Treat it like a password.");
        p.run(trust, &computer_name(), Duration::from_secs(valid)).await
    })?;
    println!("Paired with {name} ({fp}).");
    Ok(())
}

fn run(dir: PathBuf, trust: &TrustStore, r: Run) -> Result<()> {
    if trust.list().is_empty() {
        eprintln!("No laptop is paired yet. Run `homewire-host pair` in another window.");
    }
    let mut cfg = HostConfig::new(dir);
    cfg.name = computer_name();
    cfg.port = r.port;
    cfg.bind = r.bind;
    cfg.allow_loopback = r.allow_loopback;
    cfg.limits = Limits {
        max_fps: r.max_fps.clamp(5, 60),
        max_kbps: r.max_mbps.clamp(1, 200) * 1000,
        max_height: r.max_height.clamp(240, 2160),
    };
    cfg.clipboard = r.clipboard;
    cfg.input = !r.view_only;
    cfg.monitor = r.monitor;
    cfg.rotate_every = Duration::from_secs(r.rotate_minutes.clamp(1, 1440) * 60);
    cfg.echo = true;
    let platform = platform(r.source)?;
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    rt.block_on(async {
        let host = Arc::new(Host::start(cfg, platform).await?);
        #[cfg(windows)]
        {
            let h = host.clone();
            if homewire_host::win::hotkey::on_kill_switch(move || {
                h.toggle_lock();
            }) {
                println!("Kill switch: Ctrl+Alt+Shift+F12 (press again to allow connections).");
            } else {
                println!("Another program uses Ctrl+Alt+Shift+F12, so the kill switch hotkey is off. Ctrl+C here still stops the host.");
            }
        }
        println!("Ready. Press Ctrl+C to stop.");
        let mut check = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = check.tick() => if !host.healthy() {
                    bail!("a worker stopped unexpectedly");
                }
            }
        }
        println!("Stopping.");
        host.shutdown().await;
        anyhow::Ok(())
    })?;
    rt.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}

fn probe(p: &dyn Platform, monitor: usize, seconds: u64) -> Result<()> {
    let mut b = p.open(monitor, false)?;
    let (w, h) = b.native_size();
    println!("Capture: {} {w}x{h}\nEncoder: {}", b.capture_name(), b.encoder_name());
    let end = Instant::now() + Duration::from_secs(seconds.clamp(1, 60));
    let (mut changed, mut bytes, mut keys) = (0u32, 0usize, 0u32);
    let mut times = Vec::new();
    let mut late = Vec::new();
    let scale = (1080.0 / f64::from(h)).min(1.0);
    let even = |v: u32| (f64::from(v) * scale) as u32 & !1;
    let mut n = 0u64;
    while Instant::now() < end {
        let due = Instant::now() + Duration::from_micros(16_600);
        match b.acquire(Duration::from_millis(16))? {
            Acquire::Changed => changed += 1,
            Acquire::Unchanged => {}
            Acquire::Lost(s) => bail!("the desktop became unavailable ({s:?})"),
        }
        let t = Instant::now();
        let out = b.encode(&EncodeParams {
            width: even(w),
            height: even(h),
            fps: 60,
            kbps: 20_000,
            key: n.is_multiple_of(120),
            capture_us: now_us(),
        })?;
        n += 1;
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        for x in out {
            bytes += x.data.len();
            keys += u32::from(x.key);
            late.push((now_us() - x.capture_us) as f64 / 1000.0);
        }
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    let q = |v: &mut Vec<f64>, p: f64| {
        v.sort_by(f64::total_cmp);
        v.get(((v.len().max(1) - 1) as f64 * p) as usize).copied().unwrap_or(0.0)
    };
    println!("Pictures: {n} encoded, {} received, {keys} keyframes, {changed} screen changes", late.len());
    println!("Encode call: median {:.2} ms, 95% {:.2} ms", q(&mut times, 0.5), q(&mut times, 0.95));
    println!("Capture to bitstream: median {:.2} ms, 95% {:.2} ms", q(&mut late, 0.5), q(&mut late, 0.95));
    println!("Average bitrate: {:.2} Mbps", bytes as f64 * 8.0 / 1e6 / seconds as f64);
    if late.is_empty() {
        bail!("the encoder produced nothing");
    }
    Ok(())
}
