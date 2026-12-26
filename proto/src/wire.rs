//! Messages and framing.
//!
//! * one bidirectional control stream: `ClientMsg` / `HostMsg`
//! * one client->host stream for input: `InputMsg` (never behind clipboard data)
//! * one host->client stream per video frame: `FrameHeader` + H.264 bytes
//! * datagrams for state where only the latest value matters: `Dgram`

use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::net::Link;
use crate::telemetry::HostTelemetry;

pub const PROTOCOL_VERSION: u16 = 3;
pub const MAX_CONTROL: usize = 2 << 20;
pub const MAX_CLIPBOARD: usize = 1 << 20;
pub const MAX_FRAME: usize = 16 << 20;
pub const MAX_CURSOR_SIDE: u16 = 256;

pub type Token = [u8; 32];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello {
        version: u16,
        name: String,
        resume: Option<Token>,
        viewport: (u16, u16),
        clipboard: bool,
        lock_tier: Option<u8>,
    },
    Viewport(u16, u16),
    RequestKeyframe,
    /// `None` returns to automatic quality.
    LockTier(Option<u8>),
    NextMonitor,
    Clipboard(String),
    ClipboardEnabled(bool),
    Bye,
    /// Minimise everything: the way out of a window that ignores the laptop.
    ShowDesktop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum HostMsg {
    Welcome(Box<Welcome>),
    /// Replaces the resume token; each token works once.
    ResumeToken(Token),
    /// Every address the host listens on, for reconnects after the host roams.
    HostAddrs(Vec<std::net::SocketAddr>),
    CursorShape(CursorShape),
    Status(DesktopStatus),
    Clipboard(String),
    Telemetry(Box<HostTelemetry>),
    TierChange {
        from: u8,
        to: u8,
        reason: String,
    },
    Bye(String),
    /// Why the desktop's Windows discards the laptop's input, or that it does
    /// not any more.
    InputBlocked(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub session_id: u64,
    pub resumed: bool,
    pub token: Token,
    pub host_name: String,
    pub host_link: Link,
    pub host_addrs: Vec<std::net::SocketAddr>,
    pub clipboard_allowed: bool,
    pub input_allowed: bool,
    /// Hardware addresses that can wake this desktop, cable first.
    pub macs: Vec<crate::net::Mac>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DesktopStatus {
    #[default]
    Normal,
    /// UAC prompt, lock screen or Ctrl+Alt+Del screen: Windows hides it.
    SecureDesktop,
    CaptureLost,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CursorShape {
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    /// Straight-alpha RGBA.
    pub rgba: Vec<u8>,
}

impl CursorShape {
    pub fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= MAX_CURSOR_SIDE
            && self.height <= MAX_CURSOR_SIDE
            && self.hot_x < self.width
            && self.hot_y < self.height
            && self.rgba.len() == usize::from(self.width) * usize::from(self.height) * 4
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pointer {
    /// Position on the captured monitor, 0..=65535 in both axes.
    Abs { x: u16, y: u16 },
    /// Running totals since the connection began, so a lost datagram is
    /// healed by the next one.
    Rel { x: i64, y: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

/// PC/AT set 1 scancode; `ext` marks the E0-prefixed keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Scan {
    pub code: u8,
    pub ext: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    Button(Button, bool),
    /// Units of 1/120 notch.
    Wheel { dx: i16, dy: i16 },
    Key(Scan, bool),
    ReleaseAll,
    /// The state of the laptop's lock keys, which the desktop follows.
    Locks(Locks),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Locks {
    pub caps: bool,
    pub num: bool,
    pub scroll: bool,
}

/// Carries the pointer as well, so a click lands where the user saw it even
/// if the preceding move datagram was lost or is still in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputMsg {
    pub seq: u64,
    pub pointer: Option<Pointer>,
    pub event: InputEvent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Dgram {
    Pointer { seq: u64, pointer: Pointer },
    Feedback(Feedback),
    Ping { id: u32, client_us: u64 },
    Pong { id: u32, client_us: u64, host_us: u64 },
    CursorPos { seq: u64, x: u16, y: u16, visible: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Feedback {
    /// Highest frame id received in order.
    pub received: u64,
    /// Frames completely received but not decoded yet.
    pub decode_queue: u8,
    pub decode_us: u32,
    /// Client process CPU, percent of one core.
    pub cpu: f32,
    pub cores: u8,
    /// The laptop is on Wi-Fi; only for display.
    pub wifi: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameHeader {
    pub id: u64,
    pub key: bool,
    pub width: u16,
    pub height: u16,
    pub tier: u8,
    pub capture_us: u64,
    pub encode_us: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairRequest {
    pub secret: [u8; crate::identity::PAIR_SECRET_LEN],
    pub name: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairReply {
    pub accepted: bool,
    pub host_name: String,
}

pub fn encode<T: Serialize>(m: &T) -> Vec<u8> {
    postcard::to_stdvec(m).expect("wire types always serialize")
}

/// Decodes a whole buffer; trailing bytes are an error.
pub fn decode<T: DeserializeOwned>(b: &[u8]) -> Result<T> {
    let (v, rest) = postcard::take_from_bytes(b).context("malformed message")?;
    ensure!(rest.is_empty(), "trailing bytes after message");
    Ok(v)
}

pub async fn send<T: Serialize>(s: &mut quinn::SendStream, m: &T) -> Result<()> {
    let body = encode(m);
    ensure!(body.len() <= MAX_CONTROL, "message too large");
    let mut b = Vec::with_capacity(body.len() + 4);
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend_from_slice(&body);
    s.write_all(&b).await?;
    Ok(())
}

/// `Ok(None)` when the peer finished the stream between messages.
/// Not cancel-safe: call it from a task that owns the stream.
pub async fn recv<T: DeserializeOwned>(s: &mut quinn::RecvStream) -> Result<Option<T>> {
    let mut len = [0u8; 4];
    match s.read_exact(&mut len).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_CONTROL {
        bail!("peer announced an oversized message ({n} bytes)");
    }
    let mut b = vec![0u8; n];
    s.read_exact(&mut b).await?;
    decode(&b).map(Some)
}

/// Header length byte, header, payload.
pub fn frame_prefix(h: &FrameHeader) -> Vec<u8> {
    let body = encode(h);
    let mut b = vec![body.len() as u8];
    b.extend_from_slice(&body);
    b
}

pub fn split_frame(mut b: Vec<u8>) -> Result<(FrameHeader, Vec<u8>)> {
    let n = usize::from(*b.first().context("empty frame stream")?);
    ensure!(b.len() > n, "truncated frame header");
    let h = decode(&b[1..=n])?;
    b.drain(..=n);
    Ok((h, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let m = ClientMsg::Hello {
            version: 1,
            name: "l".into(),
            resume: Some([3; 32]),
            viewport: (1920, 1080),
            clipboard: false,
            lock_tier: None,
        };
        assert_eq!(decode::<ClientMsg>(&encode(&m)).unwrap(), m);
        let d = Dgram::Pointer {
            seq: 9,
            pointer: Pointer::Rel { x: -5, y: i64::MAX },
        };
        assert_eq!(decode::<Dgram>(&encode(&d)).unwrap(), d);
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        for seed in 0..4000u32 {
            let mut x = seed.wrapping_mul(2654435761) | 1;
            let b: Vec<u8> = (0..(seed % 60))
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect();
            let _ = decode::<ClientMsg>(&b);
            let _ = decode::<HostMsg>(&b);
            let _ = decode::<Dgram>(&b);
            let _ = decode::<InputMsg>(&b);
            let _ = split_frame(b);
        }
        let mut t = encode(&ClientMsg::Bye);
        t.push(0);
        assert!(decode::<ClientMsg>(&t).is_err());
    }

    #[test]
    fn frame_split() {
        let h = FrameHeader {
            id: 77,
            key: true,
            width: 1920,
            height: 1080,
            tier: 1,
            capture_us: 1 << 40,
            encode_us: 900,
        };
        let mut b = frame_prefix(&h);
        b.extend_from_slice(b"payload");
        let (g, p) = split_frame(b).unwrap();
        assert_eq!(g, h);
        assert_eq!(p, b"payload");
        assert!(split_frame(vec![40, 1, 2]).is_err());
        assert!(split_frame(vec![]).is_err());
    }

    #[test]
    fn cursor_validation() {
        let mut c = CursorShape {
            width: 2,
            height: 2,
            hot_x: 1,
            hot_y: 1,
            rgba: vec![0; 16],
        };
        assert!(c.valid());
        c.hot_x = 2;
        assert!(!c.valid());
        c.hot_x = 0;
        c.rgba.pop();
        assert!(!c.valid());
    }
}
