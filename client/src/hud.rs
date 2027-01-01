//! The diagnostics overlay, drawn straight into the window's pixels.

use font8x8::legacy::BASIC_LEGACY;
use homewire_proto::telemetry::{clock, Events, Sample};
use homewire_proto::wire::DesktopStatus;

const CW: usize = 8;
const CH: usize = 16;
const PAD: usize = 8;

/// A pre-drawn block of text; blending it costs little per frame.
#[derive(Default)]
pub struct Panel {
    pub width: usize,
    pub height: usize,
    /// 0 = background, otherwise a colour.
    px: Vec<u32>,
}

pub type Line = (u32, String);

const WHITE: u32 = 0xf0f0f0;
const GOOD: u32 = 0x7ee787;
const WARN: u32 = 0xffd166;
const BAD: u32 = 0xff7b72;
const DIM: u32 = 0xa0a8b0;

impl Panel {
    pub fn render(lines: &[Line]) -> Self {
        let cols = lines.iter().map(|l| l.1.chars().count()).max().unwrap_or(0);
        let width = cols * CW + PAD * 2;
        let height = lines.len() * CH + PAD * 2;
        let mut px = vec![0u32; width * height];
        for (row, (color, text)) in lines.iter().enumerate() {
            for (col, ch) in text.chars().enumerate() {
                let g = BASIC_LEGACY[if (ch as usize) < 128 { ch as usize } else { b'?' as usize }];
                for (gy, bits) in g.iter().enumerate() {
                    for gx in 0..8 {
                        if bits >> gx & 1 == 1 {
                            let x = PAD + col * CW + gx;
                            let y = PAD + row * CH + gy * 2;
                            px[y * width + x] = *color;
                            px[(y + 1) * width + x] = *color;
                        }
                    }
                }
            }
        }
        Self { width, height, px }
    }

    /// Draws at (x, y), darkening what is behind.
    pub fn blend(&self, dst: &mut [u32], dw: usize, dh: usize, x: usize, y: usize) {
        let w = self.width.min(dw.saturating_sub(x));
        for row in 0..self.height.min(dh.saturating_sub(y)) {
            let s = &self.px[row * self.width..row * self.width + w];
            let o = (y + row) * dw + x;
            for (d, s) in dst[o..o + w].iter_mut().zip(s) {
                *d = if *s != 0 { *s } else { (*d >> 2) & 0x3f3f3f };
            }
        }
    }
}

fn grade(v: f32, warn: f32, bad: f32) -> u32 {
    if v >= bad {
        BAD
    } else if v >= warn {
        WARN
    } else {
        GOOD
    }
}

pub fn lines(s: &Sample, events: &Events) -> Vec<Line> {
    let mut v = vec![
        (
            if s.state == "connected" { GOOD } else { BAD },
            format!("{}  {} -> {}", s.state.to_uppercase(), s.local_ip, s.host_addr),
        ),
        (
            WHITE,
            format!("Link      {} ({})   host on {}", s.link_type, s.interface, s.host_link_type),
        ),
        (
            grade(s.rtt_ms, 20.0, 60.0),
            format!("RTT       {:.1} ms   jitter {:.1} ms   picture delay {:.0} ms", s.rtt_ms, s.jitter_ms, s.latency_ms),
        ),
        (WHITE, format!("Traffic   recv {:.2} Mbps   send {:.2} Mbps", s.recv_mbps, s.send_mbps)),
        (
            WHITE,
            format!(
                "FPS       capture {:.0}  encode {:.0}  network {:.0}  decode {:.0}  render {:.0}",
                s.capture_fps, s.encode_fps, s.network_fps, s.decode_fps, s.render_fps
            ),
        ),
        (
            grade(s.decode_ms, 12.0, 25.0),
            format!("Time      encode {:.1} ms   decode {:.1} ms", s.encode_ms, s.decode_ms),
        ),
        (
            grade(s.decoder_queue as f32, 2.0, 4.0),
            format!(
                "Queues    encoder {}   decoder {}   dropped {}   not sent {}",
                s.encoder_queue, s.decoder_queue, s.frames_dropped, s.host_skipped
            ),
        ),
        (
            WHITE,
            format!("Quality   tier {} ({})   target {:.1} Mbps", s.tier, s.tier_name, s.target_kbps as f32 / 1000.0),
        ),
        (
            WHITE,
            format!("Load      laptop {:.0}% of one core, {:.0} MB   host {:.0}%", s.client_cpu, s.client_rss_mb, s.host_cpu),
        ),
        (DIM, format!("Source    {} -> {}", s.capture_backend, s.encoder)),
        (
            if s.disconnects > 0 { WARN } else { GOOD },
            format!(
                "Drops     {} disconnects   {} link moves   reconnect {:.0} ms   outage {:.0} ms",
                s.disconnects, s.migrations, s.last_reconnect_ms, s.last_outage_ms
            ),
        ),
    ];
    if !s.last_disconnect.is_empty() {
        v.push((DIM, format!("Last      {}", s.last_disconnect)));
    }
    for e in events.last(6) {
        let mut t = format!("{} {}: {}", clock(e.unix_ms), e.kind, e.text);
        if t.chars().count() > 84 {
            t = t.chars().take(83).collect::<String>() + "~";
        }
        v.push((DIM, t));
    }
    v
}

/// Frame rate, delay and kind of connection, small enough to keep on show.
pub fn speed(s: &Sample) -> Line {
    if !matches!(s.state.as_str(), "connected" | "silent") {
        return (BAD, "no connection".into());
    }
    let fps = if s.decode_fps < 1.0 { "still".to_string() } else { format!("{:.0} fps", s.decode_fps) };
    let link = if s.link_type == "Ethernet" { "cable" } else { &s.link_type };
    (grade(s.rtt_ms, 20.0, 60.0), format!("{fps}  {:.0} ms  {link}", s.rtt_ms.max(1.0)))
}

/// A message for the middle of the window, when something needs saying.
pub fn banner(state: &str, last: &str, status: DesktopStatus) -> Option<Vec<Line>> {
    match (state, status) {
        ("connected" | "silent", DesktopStatus::Normal) => None,
        ("connected" | "silent", DesktopStatus::SecureDesktop) => Some(vec![
            (WARN, "Windows shows a sign-in or administrator page.".into()),
            (WHITE, "Please answer it at the desktop itself.".into()),
            (WHITE, "To skip signing in after sleep: on the desktop".into()),
            (WHITE, "open Homewire, Check, and choose Stop asking.".into()),
        ]),
        ("connected" | "silent", DesktopStatus::CaptureLost) => {
            Some(vec![(WARN, "The host cannot read its screen; retrying".into())])
        }
        _ => {
            let mut v = vec![(WARN, if state == "reconnecting" { "Reconnecting..." } else { "Connecting..." }.into())];
            if !last.is_empty() {
                v.push((DIM, last.to_string()));
            }
            v.push((DIM, "Ctrl+Alt+Shift+Q quits".into()));
            Some(v)
        }
    }
}

/// Why nothing happens when the user clicks.
pub fn blocked(why: &str) -> Vec<Line> {
    vec![
        (WARN, "The host ignores your clicks and keys".into()),
        (WHITE, why.into()),
        (WHITE, "Ctrl+Alt+Home minimises all windows there.".into()),
        (DIM, "Lasting cure, in Homewire on the host:".into()),
        (DIM, "Settings, turn on Control administrator windows.".into()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_short_and_clear() {
        let mut s = Sample { state: "connected".into(), decode_fps: 59.7, rtt_ms: 8.2, link_type: "Wi-Fi".into(), ..Default::default() };
        assert_eq!(speed(&s), (GOOD, "60 fps  8 ms  Wi-Fi".into()));
        s.decode_fps = 0.0;
        s.link_type = "Ethernet".into();
        s.rtt_ms = 0.3;
        assert_eq!(speed(&s).1, "still  1 ms  cable");
        s.state = "reconnecting".into();
        assert_eq!(speed(&s).0, BAD);
    }

    #[test]
    fn draws_inside_any_window() {
        let e = Events::new(None, false);
        e.push("link", "x".repeat(300));
        let p = Panel::render(&lines(&Sample::default(), &e));
        assert!(p.width > 100 && p.height > 100);
        for (w, h) in [(1, 1), (50, 20), (1920, 1080)] {
            let mut d = vec![0xffffffu32; w * h];
            p.blend(&mut d, w, h, 8, 8);
        }
        let mut d = vec![0u32; 400 * 300];
        p.blend(&mut d, 400, 300, 0, 0);
        assert!(d.contains(&BAD));
    }
}
