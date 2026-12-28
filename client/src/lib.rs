//! Homewire client: receives, decodes and shows the host's desktop on the CPU
//! and sends input back.

pub mod capture;
pub mod decode;
pub mod hud;
pub mod keys;
pub mod link;
pub mod pair;
pub mod reorder;
pub mod router;
pub mod scale;
pub mod shared;
pub mod sign;
#[cfg(windows)]
pub mod syskeys;
pub mod view;
pub mod viewer;
