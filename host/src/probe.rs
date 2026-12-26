//! Tries capture and encoder for a few seconds, without any network.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use homewire_proto::now_us;

use crate::platform::{Acquire, EncodeParams, Platform};

#[derive(Clone, Debug)]
pub struct Probe {
    pub capture: String,
    pub encoder: String,
    pub size: (u32, u32),
    pub asked: u64,
    pub received: usize,
    pub keys: u32,
    pub changes: u32,
    pub mbps: f64,
    /// Median and 95 %.
    pub encode_ms: (f64, f64),
    pub total_ms: (f64, f64),
}

pub fn run(p: &dyn Platform, monitor: usize, time: Duration) -> Result<Probe> {
    let mut b = p.open(monitor, false)?;
    let (w, h) = b.native_size();
    let end = Instant::now() + time;
    let (mut changed, mut bytes, mut keys) = (0u32, 0usize, 0u32);
    let mut times = Vec::new();
    let mut late = Vec::new();
    let scale = (1080.0 / f64::from(h)).min(1.0);
    let even = |v: u32| (f64::from(v) * scale) as u32 & !1;
    let mut n = 0u64;
    while Instant::now() < end {
        let due = Instant::now() + Duration::from_micros(16_600);
        match b.acquire(Duration::from_millis(16))? {
            Acquire::Changed => changed += 1,
            Acquire::Unchanged => {}
            Acquire::Lost(s) => bail!("the desktop became unavailable ({s:?})"),
        }
        let t = Instant::now();
        let out = b.encode(&EncodeParams {
            width: even(w),
            height: even(h),
            fps: 60,
            kbps: 20_000,
            key: n.is_multiple_of(120),
            capture_us: now_us(),
        })?;
        n += 1;
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        for x in out {
            bytes += x.data.len();
            keys += u32::from(x.key);
            late.push((now_us() - x.capture_us) as f64 / 1000.0);
        }
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    if late.is_empty() {
        bail!("the encoder produced nothing");
    }
    let q = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        let at = |p: f64| v.get(((v.len().max(1) - 1) as f64 * p) as usize).copied().unwrap_or(0.0);
        (at(0.5), at(0.95))
    };
    Ok(Probe {
        capture: b.capture_name(),
        encoder: b.encoder_name(),
        size: (w, h),
        asked: n,
        received: late.len(),
        keys,
        changes: changed,
        mbps: bytes as f64 * 8.0 / 1e6 / time.as_secs_f64(),
        encode_ms: q(&mut times),
        total_ms: q(&mut late),
    })
}
