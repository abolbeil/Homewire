//! Pairing by comparing six digits on both screens.
//!
//! Neither side knows the other's certificate yet, so somebody in the middle
//! could answer both. The digits expose that: they are computed from both
//! certificates and two random numbers. The desktop commits to its number
//! before it sees the laptop's, so an attacker cannot search for numbers that
//! make both screens agree; the one blind try succeeds once in a million.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::identity::{ct_eq, random, Fingerprint};
use crate::wire::{recv, send};

pub const ALPN_COMPARE: &[u8] = b"homewire-pair/2";

#[derive(Serialize, Deserialize)]
enum Msg {
    Hello { name: String },
    Commit { name: String, commit: [u8; 32] },
    Laptop([u8; 32]),
    Desktop([u8; 32]),
    Verdict(bool),
}

fn commit(n: &[u8; 32], desktop: &Fingerprint, laptop: &Fingerprint) -> [u8; 32] {
    let mut b = b"homewire commit".to_vec();
    b.extend_from_slice(n);
    b.extend_from_slice(&desktop.0);
    b.extend_from_slice(&laptop.0);
    Fingerprint::of(&b).0
}

fn digits(desktop: &Fingerprint, laptop: &Fingerprint, nl: &[u8; 32], nd: &[u8; 32]) -> String {
    let mut b = b"homewire digits".to_vec();
    for p in [&desktop.0, &laptop.0, nl, nd] {
        b.extend_from_slice(p);
    }
    let h = Fingerprint::of(&b).0;
    let v = u64::from_le_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]]) % 1_000_000;
    format!("{:03} {:03}", v / 1000, v % 1000)
}

pub fn clean_name(n: &str) -> String {
    let s: String = n.chars().filter(|c| !c.is_control()).take(40).collect();
    if s.trim().is_empty() { "Unnamed".into() } else { s.trim().into() }
}

/// A half-finished pairing: show `name` and `digits`, then call `decide`.
pub struct Offered {
    pub name: String,
    pub digits: String,
    pub peer: Fingerprint,
    tx: quinn::SendStream,
    rx: quinn::RecvStream,
}

async fn next(rx: &mut quinn::RecvStream) -> Result<Msg> {
    recv(rx).await?.context("the other side stopped")
}

pub async fn laptop(c: &quinn::Connection, me: Fingerprint, peer: Fingerprint, name: &str) -> Result<Offered> {
    let (mut tx, mut rx) = c.open_bi().await?;
    send(&mut tx, &Msg::Hello { name: name.into() }).await?;
    let Msg::Commit { name, commit: promised } = next(&mut rx).await? else { bail!("unexpected message") };
    let nl = random();
    send(&mut tx, &Msg::Laptop(nl)).await?;
    let Msg::Desktop(nd) = next(&mut rx).await? else { bail!("unexpected message") };
    ensure!(ct_eq(&commit(&nd, &peer, &me), &promised), "the other side broke its commitment");
    Ok(Offered { name: clean_name(&name), digits: digits(&peer, &me, &nl, &nd), peer, tx, rx })
}

pub async fn desktop(c: &quinn::Connection, me: Fingerprint, peer: Fingerprint, name: &str) -> Result<Offered> {
    let (mut tx, mut rx) = c.accept_bi().await?;
    let Msg::Hello { name: theirs } = next(&mut rx).await? else { bail!("unexpected message") };
    let nd = random();
    send(&mut tx, &Msg::Commit { name: name.into(), commit: commit(&nd, &me, &peer) }).await?;
    let Msg::Laptop(nl) = next(&mut rx).await? else { bail!("unexpected message") };
    send(&mut tx, &Msg::Desktop(nd)).await?;
    Ok(Offered { name: clean_name(&theirs), digits: digits(&me, &peer, &nl, &nd), peer, tx, rx })
}

impl Offered {
    /// Exchanges verdicts. True only when both people said the digits match.
    pub async fn decide(&mut self, matches: bool) -> Result<bool> {
        send(&mut self.tx, &Msg::Verdict(matches)).await?;
        if !matches {
            let _ = self.tx.finish();
            return Ok(false);
        }
        match next(&mut self.rx).await {
            Ok(Msg::Verdict(v)) => {
                let _ = self.tx.finish();
                Ok(v)
            }
            _ => Ok(false),
        }
    }
    /// Resolves when the other side answers or leaves before we decided.
    pub async fn gone(c: &quinn::Connection) {
        c.closed().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn digits_depend_on_everything() {
        let (a, b) = (Fingerprint([1; 32]), Fingerprint([2; 32]));
        let d = digits(&a, &b, &[3; 32], &[4; 32]);
        assert_eq!(d.len(), 7);
        assert_eq!(d, digits(&a, &b, &[3; 32], &[4; 32]));
        assert_ne!(d, digits(&b, &a, &[3; 32], &[4; 32]));
        assert_ne!(d, digits(&a, &b, &[9; 32], &[4; 32]));
        assert_ne!(d, digits(&a, &b, &[3; 32], &[9; 32]));
        assert_ne!(commit(&[3; 32], &a, &b), commit(&[3; 32], &b, &a));
    }
    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name(" a\nb "), "ab");
        assert_eq!(clean_name("\t"), "Unnamed");
    }
}
