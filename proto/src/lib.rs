//! Shared pieces of the Homewire desktop-streaming system: identities and
//! pinning, QUIC transport settings, wire messages, telemetry records.

pub mod cc;
pub mod clip;
pub mod compare;
pub mod discover;
pub mod identity;
pub mod net;
mod plain_udp;
pub mod proc;
pub mod telemetry;
pub mod transport;
pub mod wake;
pub mod wire;

use std::sync::OnceLock;
use std::time::Instant;

/// Microseconds on this process's monotonic clock.
pub fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

pub const DEFAULT_PORT: u16 = 47990;
pub const DEFAULT_PAIR_PORT: u16 = 47991;
pub const DEFAULT_FIND_PORT: u16 = 47993;
