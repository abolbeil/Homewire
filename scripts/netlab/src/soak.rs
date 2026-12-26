//! Runs the whole system for a long time while the link misbehaves on a
//! schedule, and measures what a user would notice.

use std::time::{Duration, Instant};

use anyhow::Result;
use homewire_client::shared::Command;
use homewire_host::soft::TestPlatform;
use homewire_proto::proc::{cores, rss_bytes, CpuMeter};
use homewire_proto::wire::Button;
use serde::Serialize;
use tokio::time::sleep;

use crate::impair::Impairment;
use crate::rig::{wait, Rig};

#[derive(Clone, Copy)]
enum Fault {
    None,
    /// Address changes with no gap: both links were up.
    Switch,
    /// Nothing passes for this long, then the address changes too.
    Blackout(u64),
}

struct Phase {
    name: &'static str,
    imp: Impairment,
    fault: Fault,
    secs: u64,
}

fn phases() -> Vec<Phase> {
    let clean = Impairment { delay_ms: 0.5, jitter_ms: 0.5, ..Default::default() };
    let p = |name, imp, fault, secs| Phase { name, imp, fault, secs };
    vec![
        p("clean ethernet", clean, Fault::None, 20),
        p("good wi-fi", Impairment { loss: 0.5, delay_ms: 1.5, jitter_ms: 4.0, ..clean }, Fault::Switch, 20),
        p("weak wi-fi", Impairment { loss: 3.0, delay_ms: 4.0, jitter_ms: 15.0, kbps: 20_000, ..clean }, Fault::Switch, 20),
        p("back to ethernet", clean, Fault::Switch, 15),
        p("cable pulled 0.8 s", clean, Fault::Blackout(800), 15),
        p("cable pulled 3 s", clean, Fault::Blackout(3000), 15),
        p("bad wi-fi", Impairment { loss: 8.0, delay_ms: 8.0, jitter_ms: 25.0, kbps: 6_000, ..clean }, Fault::Switch, 25),
        p("router reboot 8 s", clean, Fault::Blackout(8000), 20),
        p("bloated uplink", Impairment { kbps: 3_000, queue_ms: 400, delay_ms: 2.0, ..clean }, Fault::None, 20),
    ]
}

#[derive(Default, Serialize)]
pub struct Totals {
    pub seconds: f64,
    pub cores: u32,
    pub frames_received: u64,
    pub pictures_checked: u64,
    pub pictures_wrong: u64,
    pub decode_errors: u64,
    pub frames_dropped: u64,
    pub drop_rate_pct: f64,
    pub host_skipped: u64,
    pub migrations_forced: u64,
    pub blackouts_forced: u64,
    pub disconnects: u64,
    pub resumed: u64,
    /// From the moment the link works again until pictures flow.
    pub recovery_ms: Vec<f64>,
    pub recovery_median_ms: f64,
    pub recovery_max_ms: f64,
    /// Longest wait for a picture after a switch without a gap.
    pub switch_max_ms: f64,
    /// Mean frames per second shown in each phase, worst round.
    pub fps_by_phase_worst: std::collections::BTreeMap<String, f64>,
    /// Longest time without a new picture while the link was up.
    pub longest_freeze_ms: f64,
    pub freezes_over_1s: u32,
    pub latency_median_ms: f64,
    pub latency_p95_ms: f64,
    pub both_ends_cpu_pct_of_one_core: f32,
    pub rss_start_mb: f64,
    pub rss_end_mb: f64,
    pub open_files_start: usize,
    pub open_files_end: usize,
    pub threads_start: usize,
    pub threads_end: usize,
}

pub fn count(dir: &str) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| d.count())
}

pub async fn run(minutes: f64, size: (u32, u32), mut say: impl FnMut(String)) -> Result<Totals> {
    let rig = Rig::new(TestPlatform::new(size.0, size.1), |c| {
        c.rotate_every = Duration::from_secs(60);
    })
    .await?;
    let c = rig.client();
    let frames = || c.s.n.stamps.load(std::sync::atomic::Ordering::Relaxed);
    wait("first pictures", Duration::from_secs(10), || frames() > 30).await?;
    sleep(Duration::from_secs(5)).await;

    let start = Instant::now();
    let limit = Duration::from_secs_f64(minutes * 60.0);
    let mut t = Totals {
        cores: cores(),
        rss_start_mb: rss_bytes() as f64 / 1e6,
        open_files_start: count("/proc/self/fd"),
        threads_start: count("/proc/self/task"),
        ..Default::default()
    };
    let mut cpu = CpuMeter::default();
    let mut lat = Vec::new();
    let mut n = 0i64;
    let list = phases();
    let mut round = 0;
    'all: loop {
        round += 1;
        for p in &list {
            if start.elapsed() >= limit {
                break 'all;
            }
            let before = frames();
            let mut note = String::new();
            match p.fault {
                Fault::None => rig.proxy.set(p.imp),
                Fault::Switch => {
                    rig.proxy.set(p.imp);
                    rig.proxy.change_address();
                    t.migrations_forced += 1;
                    let d = wait("pictures after a switch", Duration::from_secs(20), || frames() > before + 1).await?;
                    let ms = d.as_secs_f64() * 1000.0;
                    t.switch_max_ms = t.switch_max_ms.max(ms);
                    note = format!("switched, next picture after {ms:.0} ms");
                }
                Fault::Blackout(ms) => {
                    rig.proxy.set(Impairment { down: true, ..p.imp });
                    sleep(Duration::from_millis(ms)).await;
                    rig.proxy.change_address();
                    rig.proxy.set(p.imp);
                    t.blackouts_forced += 1;
                    let before = frames();
                    let d = wait("pictures after a blackout", Duration::from_secs(20), || frames() > before).await?;
                    t.recovery_ms.push(d.as_secs_f64() * 1000.0);
                    note = format!("recovered {:.0} ms after the link returned", d.as_secs_f64() * 1000.0);
                }
            }
            let (f0, t0) = (frames(), Instant::now());
            let end = t0 + Duration::from_secs(p.secs);
            let (mut seen, mut since, mut long) = (frames(), Instant::now(), false);
            while Instant::now() < end && start.elapsed() < limit {
                if frames() != seen {
                    (seen, since, long) = (frames(), Instant::now(), false);
                }
                let gap = since.elapsed().as_secs_f64() * 1000.0;
                t.longest_freeze_ms = t.longest_freeze_ms.max(gap);
                if gap > 1000.0 && !long {
                    long = true;
                    t.freezes_over_1s += 1;
                }
                // A user who keeps working.
                n += 1;
                c.s.input.move_rel(n % 7 - 3, n % 5 - 2);
                if n % 10 == 0 {
                    c.s.input.button(Button::Left, n % 20 == 0);
                }
                if n % 1500 == 0 {
                    let _ = c.cmd.send(Command::Keyframe);
                }
                if n % 10 == 0 {
                    lat.push(f64::from(c.sample().latency_ms));
                }
                sleep(Duration::from_millis(20)).await;
            }
            let fps = (frames() - f0) as f64 / t0.elapsed().as_secs_f64();
            if t0.elapsed().as_secs() >= p.secs {
                let w = t.fps_by_phase_worst.entry(p.name.into()).or_insert(f64::MAX);
                *w = w.min(fps);
            }
            let x = c.sample();
            say(format!(
                "[{:>5.0} s] {:<20} {:>4.1} fps {:>6.2} Mbps rtt {:>5.1} ms delay {:>4.0} ms {} disconnects {} mem {:.0} MB files {} | {note}",
                start.elapsed().as_secs_f64(), p.name, fps, x.recv_mbps, x.rtt_ms, x.latency_ms, x.tier_name, x.disconnects,
                rss_bytes() as f64 / 1e6, count("/proc/self/fd")
            ));
        }
        let _ = round;
    }
    rig.proxy.set(Impairment::default());
    sleep(Duration::from_secs(3)).await;
    let x = c.sample();
    t.seconds = start.elapsed().as_secs_f64();
    t.both_ends_cpu_pct_of_one_core = cpu.sample();
    t.rss_end_mb = rss_bytes() as f64 / 1e6;
    t.open_files_end = count("/proc/self/fd");
    t.threads_end = count("/proc/self/task");
    t.frames_received = x.frames_received;
    t.frames_dropped = x.frames_dropped;
    t.drop_rate_pct = 100.0 * x.frames_dropped as f64 / x.frames_received.max(1) as f64;
    t.host_skipped = x.host_skipped;
    t.disconnects = x.disconnects;
    t.resumed = x.resumed;
    (t.pictures_checked, t.pictures_wrong) = c.stamps();
    t.decode_errors = c.s.n.decode_errors.load(std::sync::atomic::Ordering::Relaxed);
    lat.sort_by(f64::total_cmp);
    let q = |v: &[f64], p: f64| v.get((v.len().saturating_sub(1) as f64 * p) as usize).copied().unwrap_or(0.0);
    t.latency_median_ms = q(&lat, 0.5);
    t.latency_p95_ms = q(&lat, 0.95);
    let mut r = t.recovery_ms.clone();
    r.sort_by(f64::total_cmp);
    t.recovery_median_ms = q(&r, 0.5);
    t.recovery_max_ms = q(&r, 1.0);
    c.quit().await?;
    Ok(t)
}
