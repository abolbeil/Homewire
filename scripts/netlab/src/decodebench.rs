//! How much CPU showing the stream costs on this machine.

use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use anyhow::Result;
use homewire_client::decode::DecodeThread;
use homewire_client::shared::Shared;
use homewire_host::abr::{Shape, TIERS};
use homewire_host::platform::{Backend, EncodeParams};
use homewire_host::soft::{SoftBackend, TestDesktop};
use homewire_proto::proc::cpu_time_us;
use homewire_proto::telemetry::Events;
use homewire_proto::wire::FrameHeader;

pub struct Row {
    pub tier: &'static str,
    pub size: (u32, u32),
    pub mbps: f64,
    pub ms_per_frame: f64,
    /// Percent of one core at the tier's frame rate.
    pub core_pct: f64,
}

/// Decodes and converts a busy test desktop at every tier, scaled up to the
/// window size like the viewer does.
pub fn run(width: u32, height: u32) -> Result<Vec<Row>> {
    const FRAMES: u32 = 90;
    let mut rows = Vec::new();
    for t in TIERS {
        let (w, h) = Shape { max_height: height, scale: t.scale }.size((width, height), (width, height));
        let mut b = SoftBackend::new(TestDesktop::new(width, height, 0));
        let mut frames = Vec::new();
        for i in 0..FRAMES {
            b.acquire(Duration::ZERO)?;
            let p = EncodeParams { width: w, height: h, fps: t.fps, kbps: t.max_kbps, key: i == 0, capture_us: 0 };
            frames.extend(b.encode(&p)?);
        }
        let bytes: usize = frames.iter().map(|f| f.data.len()).sum();
        let (s, _rx) = Shared::new(Events::new(None, false), None);
        s.set_viewport(width as u16, height as u16);
        let d = DecodeThread::start(s.clone(), None);
        let n = frames.len();
        let start = cpu_time_us();
        for (i, f) in frames.into_iter().enumerate() {
            let hd = FrameHeader { id: i as u64 + 1, key: f.key, width: w as u16, height: h as u16, tier: 0, capture_us: 0, encode_us: 0 };
            d.push((hd, f.data));
            // One at a time, or the decoder would skip the conversion.
            while s.n.queue.load(Relaxed) > 0 || s.n.decoded.load(Relaxed) <= i as u64 {
                std::thread::sleep(Duration::from_micros(200));
                if s.n.decode_errors.load(Relaxed) > 0 {
                    anyhow::bail!("decoder error");
                }
            }
        }
        let ms = (cpu_time_us() - start) as f64 / 1000.0 / n as f64;
        rows.push(Row {
            tier: t.name,
            size: (w, h),
            mbps: bytes as f64 * 8.0 * f64::from(t.fps) / n as f64 / 1e6,
            ms_per_frame: ms,
            core_pct: ms * f64::from(t.fps) / 10.0,
        });
    }
    Ok(rows)
}
