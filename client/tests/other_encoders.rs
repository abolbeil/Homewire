//! The GPU encoders make streams that differ from the bundled CPU encoder's.
//! These fixtures come from x264 (Baseline, Main, High; no B-frames) and must
//! decode with one picture out for every frame in, without delay.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

use homewire_client::decode::DecodeThread;
use homewire_client::shared::Shared;
use homewire_proto::telemetry::Events;
use homewire_proto::wire::FrameHeader;

/// Splits at access unit delimiters.
fn units(d: &[u8]) -> Vec<Vec<u8>> {
    let at: Vec<usize> = d.windows(5).enumerate().filter(|(_, w)| w[..4] == [0, 0, 0, 1] && w[4] & 0x1f == 9).map(|(i, _)| i).collect();
    at.iter().enumerate().map(|(i, s)| d[*s..*at.get(i + 1).unwrap_or(&d.len())].to_vec()).collect()
}

fn check(name: &str, stream: &[u8]) {
    let (s, _rx) = Shared::new(Events::new(None, false), None);
    let d = DecodeThread::start(Arc::clone(&s), None);
    let u = units(stream);
    assert_eq!(u.len(), 24, "{name}");
    for (i, data) in u.into_iter().enumerate() {
        let h = FrameHeader { id: i as u64 + 1, key: i == 0, width: 320, height: 180, tier: 0, capture_us: 0, encode_us: 0 };
        s.picture.lock().take();
        d.push((h, data));
        let end = Instant::now() + Duration::from_secs(2);
        while s.picture.lock().is_none() {
            assert!(Instant::now() < end, "{name}: frame {i} gave no picture; errors {}", s.n.decode_errors.load(Relaxed));
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let p = s.picture.lock().take().unwrap();
    assert_eq!((p.width, p.height), (320, 180));
    let colours: std::collections::HashSet<u32> = p.pixels.iter().map(|v| v & 0xe0e0e0).collect();
    assert!(colours.len() > 20, "{name}: the picture is not a test pattern");
}

#[test]
fn baseline_main_and_high_decode_without_delay() {
    check("baseline", include_bytes!("data/x264-baseline.h264"));
    check("main", include_bytes!("data/x264-main.h264"));
    check("high", include_bytes!("data/x264-high.h264"));
}

#[test]
fn damaged_data_asks_for_a_keyframe_and_recovers() {
    let (s, _rx) = Shared::new(Events::new(None, false), None);
    let d = DecodeThread::start(Arc::clone(&s), None);
    let u = units(include_bytes!("data/x264-main.h264"));
    let h = |id, key| FrameHeader { id, key, width: 320, height: 180, tier: 0, capture_us: 0, encode_us: 0 };
    d.push((h(1, false), u[1].clone())); // no keyframe yet
    let mut x = 12345u32;
    let mut junk = u[0].clone();
    for b in junk.iter_mut().skip(60) {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        *b ^= (x >> 24) as u8;
    }
    d.push((h(2, true), junk));
    d.push((h(3, true), u[0].clone()));
    d.push((h(4, false), u[1].clone()));
    let end = Instant::now() + Duration::from_secs(3);
    while s.n.queue.load(Relaxed) > 0 || s.picture.lock().is_none() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(s.n.decode_errors.load(Relaxed) >= 1);
    assert!(s.n.decoded.load(Relaxed) >= 2);
}
