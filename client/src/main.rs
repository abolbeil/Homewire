use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use homewire_client::viewer::{self, Viewer};
use homewire_proto::identity::{default_dir, Fingerprint, Identity, PairCode, TrustStore};
use homewire_proto::{DEFAULT_PAIR_PORT, DEFAULT_PORT};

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
    /// Show a small line with frame rate and delay
    #[arg(long)]
    speed: bool,
    /// Never capture the mouse unless asked, even when a game does
    #[arg(long)]
    no_auto_mouse: bool,
    /// Share the clipboard (the host must allow it too)
    #[arg(long)]
    clipboard: bool,
    /// Alt+Tab, the Windows key and similar stay on this laptop
    #[arg(long)]
    keep_shortcuts: bool,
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

    viewer::run(Viewer {
        id,
        pin,
        hosts,
        name: computer_name(),
        fullscreen: c.fullscreen,
        overlay: !c.no_hud,
        speed: c.speed,
        auto_mouse: !c.no_auto_mouse,
        clipboard: c.clipboard,
        shortcuts: !c.keep_shortcuts,
        switch: Default::default(),
        tier: c.tier.map(|t| t - 1),
        log_dir: c.log_dir,
        headless: c.headless,
        seconds: c.seconds,
        learn_addrs: !c.fixed_address,
        controlled: false,
    })
}
