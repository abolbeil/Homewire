//! A complete host and client in one process, joined by the impairment proxy.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use homewire_client::decode::DecodeThread;
use homewire_client::link::{self, LinkConfig};
use homewire_client::shared::{Command, Shared};
use homewire_host::server::{Host, HostConfig};
use homewire_host::soft::{read_stamp, MemoryClip, TestPlatform};
use homewire_proto::identity::{random, Fingerprint, Identity, TrustStore};
use homewire_proto::telemetry::{Events, Logger, Sample};
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::impair::{Impairment, Proxy};

static PORT: AtomicU16 = AtomicU16::new(0);

pub fn temp_dir(name: &str) -> PathBuf {
    let r: [u8; 6] = random();
    let n = r.iter().fold(0u64, |a, b| a << 8 | u64::from(*b));
    std::env::temp_dir().join(format!("homewire-{name}-{n:x}"))
}

pub struct Client {
    pub s: Arc<Shared>,
    pub cmd: mpsc::UnboundedSender<Command>,
    pub clip: MemoryClip,
    pub task: JoinHandle<Result<()>>,
}

impl Client {
    pub fn sample(&self) -> Sample {
        self.s.sample.lock().clone()
    }
    pub fn stamps(&self) -> (u64, u64) {
        (self.s.n.stamps.load(Relaxed), self.s.n.stamp_errors.load(Relaxed))
    }
    pub async fn quit(self) -> Result<()> {
        let _ = self.cmd.send(Command::Quit(false));
        self.task.await?
    }
}

pub struct Rig {
    pub host: Option<Host>,
    pub platform: TestPlatform,
    pub proxy: Proxy,
    pub cfg: HostConfig,
    pub host_fp: Fingerprint,
    pub client_id: Identity,
    pub log: Option<Arc<Mutex<Logger>>>,
}

impl Rig {
    pub async fn new(platform: TestPlatform, tune: impl FnOnce(&mut HostConfig)) -> Result<Self> {
        let dir = temp_dir("host");
        let (id, _) = Identity::load_or_create(&dir, "test host")?;
        let client_id = Identity::generate("test client")?;
        TrustStore::new(&dir).add(client_id.fingerprint(), "test client")?;
        let mut cfg = HostConfig::new(dir);
        cfg.allow_loopback = true;
        cfg.bind = vec!["127.0.0.1".parse()?];
        let base = 20_000 + (std::process::id() % 20_000) as u16;
        cfg.port = base + PORT.fetch_add(1, Relaxed);
        cfg.clipboard = true;
        tune(&mut cfg);
        let host = Host::start(cfg.clone(), Arc::new(platform.clone())).await?;
        let proxy = Proxy::start("127.0.0.1:0".parse()?, host.addrs()[0], Impairment::default()).await?;
        Ok(Self {
            host_fp: id.fingerprint(),
            host: Some(host),
            platform,
            proxy,
            cfg,
            client_id,
            log: None,
        })
    }

    pub async fn restart_host(&mut self) -> Result<()> {
        if let Some(h) = self.host.take() {
            h.stop().await;
        }
        self.host = Some(Host::start(self.cfg.clone(), Arc::new(self.platform.clone())).await?);
        Ok(())
    }

    pub fn client(&self) -> Client {
        self.client_as(self.client_id.clone(), self.host_fp)
    }

    /// Without the proxy in between.
    pub fn direct_client(&self) -> Client {
        let at = self.host.as_ref().map(|h| h.addrs()).unwrap_or_default();
        self.client_at(self.client_id.clone(), self.host_fp, at)
    }

    pub fn client_as(&self, id: Identity, pin: Fingerprint) -> Client {
        self.client_at(id, pin, vec![self.proxy.addr()])
    }

    fn client_at(&self, id: Identity, pin: Fingerprint, hosts: Vec<std::net::SocketAddr>) -> Client {
        let (s, input) = Shared::new(Events::new(self.log.clone(), false), self.log.clone());
        let dec = Arc::new(DecodeThread::start(s.clone(), Some(|w, h, f| read_stamp(w, h, f))));
        let (cmd, cmds) = mpsc::unbounded_channel();
        let clip = MemoryClip::default();
        let cfg = LinkConfig {
            id,
            pin,
            hosts,
            name: "test client".into(),
            give_up_after: Duration::from_secs(5),
            learn_addrs: false,
            clip: Some(Box::new(clip.clone())),
        };
        let task = tokio::spawn(link::run(cfg, s.clone(), dec, cmds, input));
        Client { s, cmd, clip, task }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.cfg.dir);
    }
}

pub async fn wait(what: &str, limit: Duration, mut f: impl FnMut() -> bool) -> Result<Duration> {
    let t = Instant::now();
    while !f() {
        if t.elapsed() > limit {
            bail!("timed out waiting for: {what}");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(t.elapsed())
}
