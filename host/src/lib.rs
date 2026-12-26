//! Homewire host: captures a desktop, encodes it and lets one paired client
//! watch and control it.

pub mod abr;
pub mod input;
pub mod pair;
pub mod pipeline;
pub mod platform;
pub mod probe;
pub mod server;
pub mod soft;
#[cfg(windows)]
pub mod win;
