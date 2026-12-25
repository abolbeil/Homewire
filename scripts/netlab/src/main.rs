use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use homewire_netlab::bench;
use homewire_netlab::impair::{Impairment, Proxy};
use homewire_netlab::soak;
use homewire_proto::net::lan_interfaces;
use homewire_proto::DEFAULT_PORT;

/// Measurements and controlled trouble for a home network.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Answer measurements (run on the desktop while testing, then stop it).
    Serve {
        /// LAN address to listen on (default: the first one found)
        #[arg(long)]
        bind: Option<IpAddr>,
        #[arg(long, default_value_t = bench::PORT)]
        port: u16,
    },
    /// Measure throughput, loss and bufferbloat against `hwnet serve`.
    Bench {
        host: IpAddr,
        #[arg(long, default_value_t = bench::PORT)]
        port: u16,
        /// Name for this run, for example "wifi-kitchen"
        #[arg(long, default_value = "run")]
        label: String,
        /// Seconds for each of the four parts
        #[arg(long, default_value_t = 8)]
        seconds: u64,
        #[arg(long, default_value_t = 25.0)]
        stream_mbps: f64,
        /// Append the result as one JSON line
        #[arg(long)]
        out: Option<PathBuf>,
        /// Measure again every this many seconds until stopped
        #[arg(long)]
        repeat: Option<u64>,
    },
    /// Put a bad link between the viewer and the host.
    Impair(Impair),
    /// Summarise a viewer log (homewire-client.jsonl) after a live test.
    Report { file: PathBuf },
    /// Measure how much CPU the picture costs here (run it on the laptop).
    DecodeBench {
        #[arg(long, default_value_t = 1920)]
        width: u32,
        #[arg(long, default_value_t = 1080)]
        height: u32,
    },
    /// Run host and viewer against each other over a link that misbehaves.
    Soak {
        #[arg(long, default_value_t = 10.0)]
        minutes: f64,
        #[arg(long, default_value_t = 1280)]
        width: u32,
        #[arg(long, default_value_t = 720)]
        height: u32,
        /// Write the summary as JSON
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Args)]
struct Impair {
    /// The real host
    host: IpAddr,
    #[arg(long, default_value_t = DEFAULT_PORT)]
    host_port: u16,
    /// Where the viewer connects instead
    #[arg(long, default_value = "127.0.0.1:48990")]
    listen: SocketAddr,
    /// Percent lost, each way
    #[arg(long, default_value_t = 0.0)]
    loss: f64,
    /// One-way delay in ms
    #[arg(long, default_value_t = 0.0)]
    delay: f64,
    /// Random extra delay in ms
    #[arg(long, default_value_t = 0.0)]
    jitter: f64,
    /// Bandwidth cap in Mbit/s, each way (0 = none)
    #[arg(long, default_value_t = 0.0)]
    rate: f64,
    /// Queue in front of the cap, in ms
    #[arg(long, default_value_t = 200)]
    queue: u32,
    /// Every N seconds, block everything for --blackout-ms
    #[arg(long, default_value_t = 0)]
    blackout_every: u64,
    #[arg(long, default_value_t = 3000)]
    blackout_ms: u64,
    /// Every N seconds, change the address the host sees
    #[arg(long, default_value_t = 0)]
    switch_every: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Serve { bind, port } => {
            let ip = match bind {
                Some(i) => i,
                None => lan_interfaces(false).first().map(|i| i.ip).context("no LAN address found; use --bind")?,
            };
            println!("Answering measurements on {ip}:{port} (UDP and TCP). Press Ctrl+C when done.");
            bench::serve(SocketAddr::new(ip, port)).await
        }
        Cmd::Bench { host, port, label, seconds, stream_mbps, out, repeat } => loop {
            let r = bench::run(SocketAddr::new(host, port), &label, seconds, stream_mbps).await?;
            bench::print(&r);
            if let Some(p) = &out {
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p)?;
                writeln!(f, "{}", serde_json::to_string(&r)?)?;
            }
            match repeat {
                Some(s) => tokio::time::sleep(Duration::from_secs(s)).await,
                None => return Ok(()),
            }
        },
        Cmd::Report { file } => {
            print!("{}", homewire_netlab::report::run(&file)?);
            Ok(())
        }
        Cmd::DecodeBench { width, height } => {
            println!("{:<12} {:>10} {:>9} {:>10} {:>12}", "tier", "size", "Mbps", "ms/frame", "% of a core");
            for r in homewire_netlab::decodebench::run(width & !1, height & !1)? {
                println!(
                    "{:<12} {:>10} {:>9.1} {:>10.2} {:>12.0}",
                    r.tier, format!("{}x{}", r.size.0, r.size.1), r.mbps, r.ms_per_frame, r.core_pct
                );
            }
            println!("Drawing the window adds a little. The host picks a tier by itself.");
            Ok(())
        }
        Cmd::Impair(a) => impair(a).await,
        Cmd::Soak { minutes, width, height, out } => {
            println!("Soak: {minutes} min at {width}x{height}. Host and viewer both run here.");
            let t = soak::run(minutes, (width, height), |l| println!("{l}")).await?;
            let j = serde_json::to_string_pretty(&t)?;
            println!("{j}");
            if let Some(p) = out {
                std::fs::write(p, &j)?;
            }
            if t.pictures_wrong > 0 || t.decode_errors > 0 {
                bail!("the soak found damaged pictures");
            }
            Ok(())
        }
    }
}

async fn impair(a: Impair) -> Result<()> {
    let imp = Impairment {
        loss: a.loss.clamp(0.0, 100.0),
        delay_ms: a.delay.max(0.0),
        jitter_ms: a.jitter.max(0.0),
        kbps: (a.rate.max(0.0) * 1000.0) as u32,
        queue_ms: a.queue,
        down: false,
    };
    let p = Proxy::start(a.listen, SocketAddr::new(a.host, a.host_port), imp).await?;
    println!("Connect the viewer to {}. {imp:?}", p.addr());
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut n = 0u64;
    loop {
        tick.tick().await;
        n += 1;
        if a.switch_every > 0 && n.is_multiple_of(a.switch_every) {
            p.change_address();
            println!("[{n:>5} s] address changed");
        }
        if a.blackout_every > 0 && n.is_multiple_of(a.blackout_every) {
            println!("[{n:>5} s] blackout for {} ms", a.blackout_ms);
            p.set(Impairment { down: true, ..imp });
            tokio::time::sleep(Duration::from_millis(a.blackout_ms)).await;
            p.set(imp);
            println!("[{n:>5} s] link is back");
        }
        if n.is_multiple_of(10) {
            let (ok, lost, over) = p.stats();
            println!("[{n:>5} s] passed {ok}, dropped {lost}, queue overflow {over}");
        }
    }
}
