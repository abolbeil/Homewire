use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use homewire_client::decode::DecodeThread;
use homewire_client::link::{self, LinkConfig};
use homewire_client::shared::{Command, Shared};
use homewire_client::view::{self, ViewOptions};
use homewire_proto::identity::{default_dir, Fingerprint, Identity, PairCode, TrustStore};
use homewire_proto::telemetry::{clock, Events, Logger};
use homewire_proto::{DEFAULT_PAIR_PORT, DEFAULT_PORT};
use parking_lot::Mutex;

/// Homewire laptop viewer.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Folder with this laptop's key and allowlist.
    #[arg(long, global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create this laptop's key and certificate.
    Init,
    /// Show this laptop's fingerprint.
    Fingerprint,
    /// Pair with a host that is running `homewire-host pair`.
    Pair {
        /// Host address, for example 192.168.1.20
        host: String,
        /// The code shown by the host (HW1-...)
        code: String,
    },
    /// List, add or remove trusted hosts.
    #[command(subcommand)]
    Trust(Trust),
    /// View and control the host.
    Connect(Connect),
}

#[derive(Subcommand)]
enum Trust {
    List,
    Add { fingerprint: Fingerprint, name: String },
    Remove { fingerprint: Fingerprint },
}

#[derive(Args)]
struct Connect {
    /// One or more host addresses (all are tried at once)
    #[arg(required = true)]
    hosts: Vec<String>,
    /// Use only the given addresses, not others the host reports. Needed when
    /// testing through `hwnet impair`
    #[arg(long)]
    fixed_address: bool,
    /// Which trusted host to expect, if there is more than one
    #[arg(long)]
    fingerprint: Option<Fingerprint>,
    #[arg(long)]
    fullscreen: bool,
    /// Start with the diagnostics overlay hidden
    #[arg(long)]
    no_hud: bool,
    /// Share the clipboard (the host must allow it too)
    #[arg(long)]
    clipboard: bool,
    /// Fix the quality tier, 1 (best) to 6
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=6))]
    tier: Option<u8>,
    /// Folder for the CSV and JSON logs
    #[arg(long)]
    log_dir: Option<PathBuf>,
    /// Run without a window and print one status line per second
    #[arg(long)]
    headless: bool,
    /// Stop after this many seconds
    #[arg(long)]
    seconds: Option<u64>,
}

fn addr(s: &str, port: u16) -> Result<SocketAddr> {
    if let Ok(a) = s.parse::<SocketAddr>() {
        return Ok(a);
    }
    let with_port = if s.contains(':') { s.to_string() } else { format!("{s}:{port}") };
    with_port
        .to_socket_addrs()
        .with_context(|| format!("cannot resolve {s}"))?
        .find(SocketAddr::is_ipv4)
        .with_context(|| format!("{s} has no IPv4 address"))
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "laptop".into())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let dir = cli.dir.unwrap_or_else(|| default_dir("client"));
    let trust = TrustStore::new(&dir);
    match cli.cmd {
        Cmd::Init => {
            let (id, new) = Identity::load_or_create(&dir, "homewire client")?;
            println!("{} {}", if new { "Created a key in" } else { "Key already exists in" }, dir.display());
            println!("Fingerprint: {}", id.fingerprint());
        }
        Cmd::Fingerprint => println!("{}", Identity::load(&dir)?.fingerprint()),
        Cmd::Pair { host, code } => {
            let (id, _) = Identity::load_or_create(&dir, "homewire client")?;
            let code: PairCode = code.parse()?;
            let host = addr(&host, DEFAULT_PAIR_PORT)?;
            let rt = tokio::runtime::Runtime::new()?;
            let name = rt.block_on(homewire_client::pair::pair(&id, &trust, &code, host, &computer_name()))?;
            println!("Paired with {name}. Now run: homewire-client connect {}", host.ip());
        }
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
        }
        Cmd::Connect(c) => connect(&dir, &trust, c)?,
    }
    Ok(())
}

fn connect(dir: &std::path::Path, trust: &TrustStore, c: Connect) -> Result<()> {
    let id = Identity::load(dir)?;
    let known = trust.list();
    let pin = match (c.fingerprint, known.as_slice()) {
        (Some(f), _) if trust.contains(&f) => f,
        (Some(_), _) => bail!("that fingerprint is not trusted; pair or `trust add` it first"),
        (None, [(f, _)]) => *f,
        (None, []) => bail!("no trusted host yet; pair first"),
        (None, _) => bail!("several hosts are trusted; choose one with --fingerprint"),
    };
    let hosts = c.hosts.iter().map(|h| addr(h, DEFAULT_PORT)).collect::<Result<Vec<_>>>()?;

    #[cfg(windows)]
    // SAFETY: asks for 1 ms timers so input is not delayed by the 15.6 ms default.
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
    }

    let log = match &c.log_dir {
        Some(d) => Some(Arc::new(Mutex::new(Logger::create(d, "homewire-client")?))),
        None => None,
    };
    let events = Events::new(log.clone(), true);
    let (s, input) = Shared::new(events, log);
    s.clipboard_on.store(c.clipboard, Relaxed);
    s.set_lock_tier(c.tier.map(|t| t - 1));
    let decoder = Arc::new(DecodeThread::start(s.clone(), None));
    let (cmd, cmds) = tokio::sync::mpsc::unbounded_channel();
    let cfg = LinkConfig {
        id,
        pin,
        hosts,
        name: computer_name(),
        give_up_after: Duration::ZERO,
        learn_addrs: !c.fixed_address,
        clip: None,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if let Some(n) = c.seconds {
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
    let net = rt.spawn(link::run(cfg, s.clone(), decoder, cmds, input));
    if c.headless {
        let s2 = s.clone();
        rt.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let x = s2.sample.lock().clone();
                println!(
                    "{} {:<12} {:<9} rtt {:5.1} ms  {:6.2} Mbps  {:4.1} fps  delay {:4.0} ms  decode {:4.1} ms  cpu {:4.0}%  {}  disconnects {}  moves {}",
                    clock(x.unix_ms), x.state, x.link_type, x.rtt_ms, x.recv_mbps, x.decode_fps, x.latency_ms,
                    x.decode_ms, x.client_cpu, x.tier_name, x.disconnects, x.migrations
                );
            }
        });
        rt.block_on(net)??;
    } else {
        let title = "Homewire".to_string();
        let shown = view::run(s.clone(), cmd.clone(), ViewOptions { fullscreen: c.fullscreen, hud: !c.no_hud, title });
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
