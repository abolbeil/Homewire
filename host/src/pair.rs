//! One-time pairing: a separate, short-lived listener that accepts unknown
//! certificates but lets them do exactly one thing, present the secret.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{bail, Result};
use homewire_proto::compare;
use homewire_proto::identity::{ct_eq, random, Fingerprint, Identity, PairCode, TrustStore};
use homewire_proto::net::is_lan;
use homewire_proto::transport::{peer_fingerprint, server_config, server_endpoint, ALPN_PAIR};
use homewire_proto::wire::{self, PairReply, PairRequest};

const MAX_ATTEMPTS: u32 = 5;

pub struct Pairing {
    pub code: PairCode,
    endpoints: Vec<quinn::Endpoint>,
    id: Identity,
}

impl Pairing {
    pub fn open(id: &Identity, addrs: &[SocketAddr]) -> Result<Self> {
        let code = PairCode {
            host: id.fingerprint(),
            secret: random(),
        };
        let endpoints = addrs
            .iter()
            .map(|a| server_endpoint(*a, server_config(id, ALPN_PAIR, |_| true)?))
            .collect::<Result<Vec<_>>>()?;
        if endpoints.is_empty() {
            bail!("no LAN address to listen on");
        }
        Ok(Self {
            code,
            endpoints,
            id: id.clone(),
        })
    }

    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.endpoints.iter().filter_map(|e| e.local_addr().ok()).collect()
    }

    /// Waits for one correct secret, stores that client's fingerprint, stops.
    pub async fn run(self, trust: &TrustStore, name: &str, valid: Duration) -> Result<(Fingerprint, String)> {
        debug_assert_eq!(self.id.fingerprint(), self.code.host);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut tasks = tokio::task::JoinSet::new();
        for e in &self.endpoints {
            let (e, tx) = (e.clone(), tx.clone());
            tasks.spawn(async move {
                while let Some(i) = e.accept().await {
                    if !is_lan(i.remote_address().ip()) {
                        i.ignore();
                        continue;
                    }
                    let tx = tx.clone();
                    // One at a time per address: guesses cannot be parallel.
                    let r = tokio::time::timeout(Duration::from_secs(5), async {
                        let c = i.await?;
                        let (s, mut r) = c.accept_bi().await?;
                        let req: Option<PairRequest> = wire::recv(&mut r).await?;
                        anyhow::Ok((c, s, req))
                    })
                    .await;
                    if let Ok(Ok((c, s, Some(req)))) = r {
                        let _ = tx.send((c, s, req)).await;
                    }
                }
            });
        }
        drop(tx);
        let work = async {
            let mut attempts = 0;
            while let Some((conn, mut s, req)) = rx.recv().await {
                let ok = ct_eq(&req.secret, &self.code.secret);
                let fp = peer_fingerprint(&conn);
                if let (true, Some(fp)) = (ok, fp) {
                    trust.add(fp, &req.name)?;
                }
                let reply = PairReply {
                    accepted: ok,
                    host_name: name.to_string(),
                };
                let _ = wire::send(&mut s, &reply).await;
                let _ = s.finish();
                // Let the answer arrive before the endpoint closes.
                let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
                if let (true, Some(fp)) = (ok, fp) {
                    return Ok((fp, req.name));
                }
                attempts += 1;
                if attempts >= MAX_ATTEMPTS {
                    bail!("too many wrong pairing codes; run `pair` again for a new one");
                }
            }
            bail!("pairing listener stopped")
        };
        let r = match tokio::time::timeout(valid, work).await {
            Ok(r) => r,
            Err(_) => Err(anyhow::anyhow!("the pairing code expired")),
        };
        tasks.shutdown().await;
        for e in &self.endpoints {
            e.close(0u32.into(), b"");
            let _ = tokio::time::timeout(Duration::from_secs(1), e.wait_idle()).await;
        }
        r
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompareEvent {
    /// Show these; answer through the decisions channel.
    Show { name: String, digits: String },
    /// The laptop left or said no; still waiting for another try.
    Withdrawn,
    Paired { name: String },
}

/// Pairing by comparing digits, for the desktop app. Listens until it paired
/// one laptop, `valid` passed or the future is dropped.
pub async fn compare(
    id: &Identity,
    addrs: &[SocketAddr],
    trust: &TrustStore,
    name: &str,
    valid: Duration,
    events: tokio::sync::mpsc::Sender<CompareEvent>,
    mut decisions: tokio::sync::mpsc::Receiver<bool>,
) -> Result<()> {
    let me = id.fingerprint();
    let endpoints = addrs
        .iter()
        .map(|a| server_endpoint(*a, server_config(id, compare::ALPN_COMPARE, |_| true)?))
        .collect::<Result<Vec<_>>>()?;
    if endpoints.is_empty() {
        bail!("no network address to listen on");
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut tasks = tokio::task::JoinSet::new();
    for e in endpoints.clone() {
        let tx = tx.clone();
        tasks.spawn(async move {
            while let Some(i) = e.accept().await {
                // One at a time: whoever comes while digits are showing is
                // turned away, so requests cannot pile up behind a dialog.
                match tx.try_reserve() {
                    Ok(slot) if is_lan(i.remote_address().ip()) => slot.send(i),
                    _ => i.refuse(),
                }
            }
        });
    }
    let work = async {
        for _ in 0..MAX_ATTEMPTS * 4 {
            let Some(i) = rx.recv().await else { bail!("pairing listener stopped") };
            let r = tokio::time::timeout(Duration::from_secs(8), async {
                let c = i.await?;
                let peer = peer_fingerprint(&c).ok_or_else(|| anyhow::anyhow!("no certificate"))?;
                let o = compare::desktop(&c, me, peer, name).await?;
                anyhow::Ok((c, o))
            })
            .await;
            let Ok(Ok((c, mut o))) = r else { continue };
            while decisions.try_recv().is_ok() {} // clicks meant for an earlier try
            events.send(CompareEvent::Show { name: o.name.clone(), digits: o.digits.clone() }).await?;
            let yes = tokio::select! {
                d = decisions.recv() => d == Some(true),
                () = compare::Offered::gone(&c) => false,
            };
            let ok = tokio::time::timeout(Duration::from_secs(90), o.decide(yes)).await;
            if matches!(ok, Ok(Ok(true))) {
                trust.add(o.peer, &o.name)?;
                let _ = tokio::time::timeout(Duration::from_secs(2), c.closed()).await;
                events.send(CompareEvent::Paired { name: o.name }).await?;
                return Ok(());
            }
            c.close(0u32.into(), b"");
            events.send(CompareEvent::Withdrawn).await?;
        }
        bail!("too many attempts; start pairing again")
    };
    let r = match tokio::time::timeout(valid, work).await {
        Ok(r) => r,
        Err(_) => Err(anyhow::anyhow!("pairing timed out")),
    };
    tasks.shutdown().await;
    for e in &endpoints {
        e.close(0u32.into(), b"");
        let _ = tokio::time::timeout(Duration::from_secs(1), e.wait_idle()).await;
    }
    r
}
