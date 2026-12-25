//! Client half of one-time pairing.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use homewire_proto::identity::{Identity, PairCode, TrustStore};
use homewire_proto::net::is_lan;
use homewire_proto::transport::{client_config, client_endpoint, ALPN_PAIR};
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
