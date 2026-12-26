//! Client half of one-time pairing.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use homewire_proto::identity::{Fingerprint, Identity, PairCode, TrustStore};
use homewire_proto::net::is_lan;
use homewire_proto::transport::{
    client_config, client_config_unpinned, client_endpoint, peer_fingerprint, ALPN_PAIR,
};
use homewire_proto::wire::{self, PairReply, PairRequest};

pub async fn pair(
    id: &Identity,
    trust: &TrustStore,
    code: &PairCode,
    host: SocketAddr,
    name: &str,
) -> Result<String> {
    if !is_lan(host.ip()) {
        bail!("{} is not a LAN address", host.ip());
    }
    let ep = client_endpoint(client_config(id, ALPN_PAIR, code.host)?)?;
    let work = async {
        let c = ep.connect(host, "homewire.local")?.await.context(
            "could not reach the host's pairing listener, or it is not the host this code belongs to",
        )?;
        let (mut s, mut r) = c.open_bi().await?;
        wire::send(
            &mut s,
            &PairRequest {
                secret: code.secret,
                name: name.into(),
            },
        )
        .await?;
        let a: PairReply = wire::recv(&mut r).await?.context("host closed without answering")?;
        if !a.accepted {
            bail!("the host did not accept this code");
        }
        trust.add(code.host, &a.host_name)?;
        c.close(0u32.into(), b"");
        Ok(a.host_name)
    };
    let r = tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .context("the host did not answer")
        .and_then(|r| r);
    let _ = tokio::time::timeout(Duration::from_secs(1), ep.wait_idle()).await;
    r
}

/// Pairing by comparing digits, for the laptop app. `show` receives the
/// desktop's name and the digits; `decision` answers whether they match.
/// Returns the name and fingerprint, or `None` when either side said no.
pub async fn compare(
    id: &Identity,
    trust: &TrustStore,
    host: SocketAddr,
    name: &str,
    show: impl FnOnce(String, String),
    decision: tokio::sync::oneshot::Receiver<bool>,
) -> Result<Option<(String, Fingerprint)>> {
    if !is_lan(host.ip()) {
        bail!("{} is not a LAN address", host.ip());
    }
    let ep = client_endpoint(client_config_unpinned(id)?)?;
    let work = async {
        let (c, mut o) = tokio::time::timeout(Duration::from_secs(8), async {
            let c = ep.connect(host, "homewire.local")?.await?;
            let peer = peer_fingerprint(&c).context("the desktop sent no certificate")?;
            let o = homewire_proto::compare::laptop(&c, id.fingerprint(), peer, name).await?;
            anyhow::Ok((c, o))
        })
        .await
        .context("the desktop did not answer")??;
        show(o.name.clone(), o.digits.clone());
        let yes = tokio::select! {
            d = decision => d.unwrap_or(false),
            () = homewire_proto::compare::Offered::gone(&c) => bail!("the desktop cancelled"),
        };
        let ok = tokio::time::timeout(Duration::from_secs(90), o.decide(yes)).await;
        let paired = matches!(ok, Ok(Ok(true)));
        if paired {
            trust.add(o.peer, &o.name)?;
        }
        // Let the verdict arrive before the connection goes.
        tokio::time::sleep(Duration::from_millis(200)).await;
        c.close(0u32.into(), b"");
        Ok(paired.then_some((o.name, o.peer)))
    };
    let r = work.await;
    let _ = tokio::time::timeout(Duration::from_secs(1), ep.wait_idle()).await;
    r
}
