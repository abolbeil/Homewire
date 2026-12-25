//! Summarises a viewer log after a live test.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use homewire_proto::telemetry::{clock, Event, Sample};

#[derive(Default)]
struct Group {
    n: usize,
    rtt: Vec<f32>,
    delay: Vec<f32>,
    fps: f64,
    mbps: f64,
    cpu: f64,
}

pub fn run(file: &Path) -> Result<String> {
    let text = std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?;
    let (mut samples, mut events) = (Vec::<Sample>::new(), Vec::<Event>::new());
    for l in text.lines() {
        // A line cut off by a crash is skipped.
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        if let Some(e) = v.get("event") {
            events.extend(serde_json::from_value(e.clone()));
        } else {
            samples.extend(serde_json::from_value(v));
        }
    }
    ensure!(!samples.is_empty(), "the log holds no measurements");
    let mut links: BTreeMap<String, Group> = BTreeMap::new();
    for s in samples.iter().filter(|s| s.state == "connected") {
        let g = links.entry(format!("{} ({})", s.link_type, s.interface)).or_default();
        g.n += 1;
        g.rtt.push(s.rtt_ms);
        g.delay.push(s.latency_ms);
        g.fps += f64::from(s.decode_fps);
        g.mbps += f64::from(s.recv_mbps);
        g.cpu += f64::from(s.client_cpu);
    }
    let mut out = String::from("Per link (one sample a second while connected)\n");
    for (name, mut g) in links {
        let n = g.n as f64;
        g.rtt.sort_by(f32::total_cmp);
        g.delay.sort_by(f32::total_cmp);
        let q = |v: &[f32], p: f64| v[((v.len() - 1) as f64 * p) as usize];
        out += &format!(
            "  {name}: {} s, RTT median {:.1} ms / 95% {:.1} ms, picture delay median {:.0} ms / 95% {:.0} ms, {:.0} fps, {:.1} Mbps, laptop CPU {:.0}% of a core\n",
            g.n, q(&g.rtt, 0.5), q(&g.rtt, 0.95), q(&g.delay, 0.5), q(&g.delay, 0.95), g.fps / n, g.mbps / n, g.cpu / n
        );
    }
    out += "\nWhat happened\n";
    for e in events.iter().filter(|e| matches!(e.kind.as_str(), "link" | "quality" | "decoder" | "host")) {
        out += &format!("  {} {}: {}\n", clock(e.unix_ms), e.kind, e.text);
    }
    let l = &samples[samples.len() - 1];
    let ms = |e: &&Event, p: &str| e.text.strip_prefix(p).and_then(|t| t.split(' ').next()?.parse::<f64>().ok());
    let worst = |p: &str| events.iter().filter_map(|e| ms(&e, p)).fold(0.0, f64::max);
    out += &format!(
        "\nTotals\n  {} link moves, {} disconnects, {} of them resumed\n  longest silence without a disconnect {:.0} ms (0 = none over 300 ms), longest outage {:.0} ms\n  {} frames received, {} dropped ({:.3}%)\n",
        l.migrations, l.disconnects, l.resumed, worst("silence of "), worst("back after "),
        l.frames_received, l.frames_dropped, 100.0 * l.frames_dropped as f64 / l.frames_received.max(1) as f64
    );
    Ok(out)
}
