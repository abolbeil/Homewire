//! Homewire client: receives, decodes and shows the host's desktop on the CPU
//! and sends input back.

pub mod decode;
pub mod hud;
pub mod keys;
pub mod link;
pub mod pair;
pub mod reorder;
pub mod scale;
pub mod shared;
#[cfg(windows)]
pub mod syskeys;
pub mod view;
pub mod viewer;
