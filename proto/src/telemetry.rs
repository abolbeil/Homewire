//! Telemetry records, the event ring buffer and the CSV/JSONL log writer.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::net::Link;

/// Host-side numbers, sent to the client four times a second.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostTelemetry {
    pub capture_backend: String,
    pub encoder: String,
    pub link: Link,
    pub capture_fps: f32,
    pub encode_fps: f32,
    pub encode_ms: f32,
    /// Frames captured or due but not encoded because the network was behind.
    pub skipped_backlog: u64,
    /// Frames sent but not yet confirmed by the client.
    pub encoder_queue: u32,
    pub tier: u8,
    pub tier_name: String,
    pub target_kbps: u32,
    pub cpu: f32,
    pub capture_restarts: u32,
}

/// One row of the log and the source of everything the HUD shows.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sample {
    pub unix_ms: u64,
    pub state: String,
    pub link_type: String,
    pub interface: String,
    pub local_ip: String,
    pub host_addr: String,
    pub host_link_type: String,
    pub rtt_ms: f32,
    pub jitter_ms: f32,
    pub recv_mbps: f32,
    pub send_mbps: f32,
    pub capture_fps: f32,
    pub encode_fps: f32,
    pub network_fps: f32,
    pub decode_fps: f32,
    pub render_fps: f32,
    pub encode_ms: f32,
    pub decode_ms: f32,
    /// Capture on the host to picture ready on the client.
    pub latency_ms: f32,
    pub frames_received: u64,
    pub frames_dropped: u64,
    pub host_skipped: u64,
    pub encoder_queue: u32,
    pub decoder_queue: u32,
    pub tier: u8,
    pub tier_name: String,
    pub target_kbps: u32,
    pub client_cpu: f32,
    pub client_rss_mb: f32,
    pub host_cpu: f32,
    pub migrations: u64,
    pub disconnects: u64,
    pub last_disconnect: String,
    /// Loss of the old connection noticed until the new one was accepted.
    pub last_reconnect_ms: f32,
    /// Last silence longer than 300 ms, from last to next packet, whether it
    /// ended by migration or by reconnecting. This is what the user feels.
    pub last_outage_ms: f32,
    /// Reconnects that continued the same session.
    pub resumed: u64,
    pub capture_backend: String,
    pub encoder: String,
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub unix_ms: u64,
    pub kind: String,
    pub text: String,
}

/// Fixed-size event history; also mirrors each event to the log files.
#[derive(Clone)]
pub struct Events {
    ring: Arc<Mutex<VecDeque<Event>>>,
    total: Arc<std::sync::atomic::AtomicU64>,
    log: Option<Arc<Mutex<Logger>>>,
    echo: bool,
}

impl Events {
    pub const CAPACITY: usize = 256;

    pub fn new(log: Option<Arc<Mutex<Logger>>>, echo: bool) -> Self {
        Self {
            ring: Arc::default(),
            total: Arc::default(),
            log,
            echo,
        }
    }

    pub fn push(&self, kind: &str, text: impl Into<String>) {
        let e = Event {
            unix_ms: unix_ms(),
            kind: kind.to_string(),
            text: text.into(),
        };
        if self.echo {
            eprintln!("[{}] {}: {}", clock(e.unix_ms), e.kind, e.text);
        }
        if let Some(l) = &self.log {
            l.lock().event(&e);
        }
        let mut r = self.ring.lock();
        if r.len() == Self::CAPACITY {
            r.pop_front();
        }
        r.push_back(e);
        self.total.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// How many events there ever were.
    pub fn total(&self) -> u64 {
        self.total.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn last(&self, n: usize) -> Vec<Event> {
        let r = self.ring.lock();
        r.iter().skip(r.len().saturating_sub(n)).cloned().collect()
    }

    pub fn count(&self, kind: &str) -> usize {
        self.ring.lock().iter().filter(|e| e.kind == kind).count()
    }
}

/// HH:MM:SS (UTC) without pulling in a date library.
pub fn clock(ms: u64) -> String {
    let s = ms / 1000 % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Writes `NAME.jsonl` (samples and events) and `NAME.csv` (samples).
/// Files are rolled to `.old` at 64 MiB so a forgotten session cannot fill a disk.
pub struct Logger {
    json: Rolling,
    csv: Rolling,
}

struct Rolling {
    path: PathBuf,
    file: BufWriter<File>,
    written: u64,
    header: Option<String>,
}

const ROLL_AT: u64 = 64 << 20;

impl Rolling {
    fn open(path: PathBuf) -> Result<Self> {
        let f = File::create(&path).with_context(|| format!("cannot write {}", path.display()))?;
        Ok(Self {
            path,
            file: BufWriter::new(f),
            written: 0,
            header: None,
        })
    }
    fn line(&mut self, s: &str) {
        if self.written > ROLL_AT {
            let _ = self.file.flush();
            let _ = fs::rename(&self.path, self.path.with_extension("old"));
            if let Ok(f) = File::create(&self.path) {
                self.file = BufWriter::new(f);
                self.written = 0;
                if let Some(h) = self.header.clone() {
                    let _ = writeln!(self.file, "{h}");
                }
            }
        }
        // A full disk must not take the stream down.
        let _ = writeln!(self.file, "{s}");
        let _ = self.file.flush();
        self.written += s.len() as u64 + 1;
    }
}

impl Logger {
    pub fn create(dir: &Path, name: &str) -> Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let mut l = Self {
            json: Rolling::open(dir.join(format!("{name}.jsonl")))?,
            csv: Rolling::open(dir.join(format!("{name}.csv")))?,
        };
        let head = csv_row(&Sample::default(), true);
        l.csv.line(&head);
        l.csv.header = Some(head);
        Ok(l)
    }
    pub fn sample(&mut self, s: &Sample) {
        if let Ok(j) = serde_json::to_string(s) {
            self.json.line(&j);
        }
        self.csv.line(&csv_row(s, false));
    }
    fn event(&mut self, e: &Event) {
        if let Ok(j) = serde_json::to_string(&serde_json::json!({ "event": e })) {
            self.json.line(&j);
        }
    }
}

fn csv_row(s: &Sample, header: bool) -> String {
    // Column order comes from the struct, so CSV and JSON can never disagree.
    let Ok(serde_json::Value::Object(m)) = serde_json::to_value(s) else {
        return String::new();
    };
    m.iter()
        .map(|(k, v)| {
            if header {
                k.clone()
            } else {
                match v {
                    serde_json::Value::String(t) => format!("\"{}\"", t.replace('"', "\"\"")),
                    o => o.to_string(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Counts events and reports a per-second rate each time it is sampled.
pub struct Rate {
    count: u64,
    since: u64,
}
impl Default for Rate {
    fn default() -> Self {
        Self {
            count: 0,
            since: crate::now_us(),
        }
    }
}
impl Rate {
    /// Rate of a monotonically increasing counter since the last call.
    pub fn of_total(&mut self, total: u64) -> f32 {
        let now = crate::now_us();
        let dt = now.saturating_sub(self.since).max(1);
        let r = total.saturating_sub(self.count) as f32 * 1e6 / dt as f32;
        self.count = total;
        self.since = now;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_is_bounded() {
        let e = Events::new(None, false);
        for i in 0..1000 {
            e.push("x", i.to_string());
        }
        let l = e.last(usize::MAX);
        assert_eq!(l.len(), Events::CAPACITY);
        assert_eq!(l.last().unwrap().text, "999");
        assert_eq!(e.last(2).len(), 2);
    }

    #[test]
    fn logs_have_matching_columns() {
        let d = std::env::temp_dir().join(format!("hw-log-{}", std::process::id()));
        let l = Arc::new(Mutex::new(Logger::create(&d, "t").unwrap()));
        let e = Events::new(Some(l.clone()), false);
        e.push("link", "a \"quoted\", text");
        l.lock().sample(&Sample {
            tier_name: "a,\"b\"".into(),
            ..Default::default()
        });
        let csv = fs::read_to_string(d.join("t.csv")).unwrap();
        let mut lines = csv.lines();
        let n = lines.next().unwrap().split(',').count();
        assert!(lines.next().unwrap().contains("\"a,\"\"b\"\"\""));
        assert!(n > 30);
        let j = fs::read_to_string(d.join("t.jsonl")).unwrap();
        for l in j.lines() {
            serde_json::from_str::<serde_json::Value>(l).unwrap();
        }
        assert_eq!(j.lines().count(), 2);
        fs::remove_dir_all(d).unwrap();
    }
}
