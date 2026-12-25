//! The decoder thread: H.264 on the CPU, colour conversion, scaling.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use fast_image_resize as fir;
use homewire_proto::now_us;
use homewire_proto::wire::FrameHeader;
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix};

use crate::reorder::Frame;
use crate::shared::{Picture, Shared, Wake};

pub struct DecodeThread {
    tx: Option<mpsc::Sender<Frame>>,
    join: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

/// Reads the counter drawn by the host's test picture.
pub type StampReader = fn(u32, u32, &dyn Fn(u32, u32) -> u8) -> u32;

impl DecodeThread {
    pub fn start(shared: Arc<Shared>, stamp: Option<StampReader>) -> Self {
        let (tx, rx) = mpsc::channel();
        let s = shared.clone();
        let join = std::thread::Builder::new()
            .name("decode".into())
            .spawn(move || run(&s, &rx, stamp))
            .expect("cannot start the decoder thread");
        Self {
            tx: Some(tx),
            join: Some(join),
            shared,
        }
    }
    pub fn push(&self, f: Frame) {
        self.shared.n.queue.fetch_add(1, Relaxed);
        if let Some(t) = &self.tx {
            let _ = t.send(f);
        }
    }
}

impl Drop for DecodeThread {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct Codec {
    dec: Decoder,
    size: (u16, u16),
}

fn run(s: &Shared, rx: &mpsc::Receiver<Frame>, stamp: Option<StampReader>) {
    let mut codec: Option<Codec> = None;
    let mut scaler = fir::Resizer::new();
    let mut small: Vec<u32> = Vec::new();
    let mut last_stamp = 0u32;
    let mut avg = 0f32;
    while let Ok((h, data)) = rx.recv() {
        let behind = s.n.queue.fetch_sub(1, Relaxed) > 1;
        let start = now_us();
        let r = one(s, &mut codec, &mut scaler, &mut small, &h, &data, behind, stamp, &mut last_stamp);
        let us = (now_us() - start) as f32;
        avg = if avg == 0.0 { us } else { avg * 0.9 + us * 0.1 };
        s.n.decode_us_avg.store(avg as u32, Relaxed);
        match r {
            Ok(shown) => {
                s.n.decoded.fetch_add(1, Relaxed);
                if shown {
                    if let Some(o) = *s.clock_offset.lock() {
                        let l = (now_us() as i64 + o - h.capture_us as i64).clamp(0, 60_000_000);
                        s.n.latency_us.store(l as u32, Relaxed);
                    }
                    s.wake(Wake::Frame);
                }
            }
            Err(e) => {
                // Skip to the next keyframe rather than show damage.
                if s.n.decode_errors.fetch_add(1, Relaxed) % 100 == 0 {
                    s.events.push("decoder", format!("frame {}: {e:#}", h.id));
                }
                codec = None;
                s.want_key.notify_one();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn one(
    s: &Shared,
    codec: &mut Option<Codec>,
    scaler: &mut fir::Resizer,
    small: &mut Vec<u32>,
    h: &FrameHeader,
    data: &[u8],
    behind: bool,
    stamp: Option<StampReader>,
    last_stamp: &mut u32,
) -> Result<bool> {
    if h.key && codec.as_ref().is_none_or(|c| c.size != (h.width, h.height)) {
        *codec = Some(Codec {
            dec: Decoder::new().context("cannot start the decoder")?,
            size: (h.width, h.height),
        });
    }
    let c = codec.as_mut().context("waiting for a keyframe")?;
    let Some(yuv) = c.dec.decode(data)? else {
        return Ok(false);
    };
    // When late, decode (later frames need it) but do not spend time showing.
    if behind {
        return Ok(false);
    }
    let (w, hh) = yuv.dimensions();
    let (sy, su, sv) = yuv.strides();
    if let Some(read) = stamp {
        let y = yuv.y();
        let v = read(w as u32, hh as u32, &|x, yy| y[yy as usize * sy + x as usize]);
        if v < *last_stamp || v > *last_stamp + 3600 {
            s.n.stamp_errors.fetch_add(1, Relaxed);
        }
        *last_stamp = v;
        s.n.stamps.fetch_add(1, Relaxed);
    }

    let img = YuvPlanarImage {
        y_plane: yuv.y(),
        y_stride: sy as u32,
        u_plane: yuv.u(),
        u_stride: su as u32,
        v_plane: yuv.v(),
        v_stride: sv as u32,
        width: w as u32,
        height: hh as u32,
    };
    let mut out = s.spare.lock().pop().unwrap_or_default();
    let (tw, th) = fit((w as u32, hh as u32), s.get_viewport());
    let direct = (tw, th) == (w as u32, hh as u32);
    let first = if direct { &mut out } else { &mut *small };
    first.resize(w * hh, 0);
    yuv::yuv420_to_bgra(
        &img,
        bytes_mut(first),
        w as u32 * 4,
        YuvRange::Limited,
        YuvStandardMatrix::Bt709,
    )
    .map_err(|e| anyhow::anyhow!("colour conversion failed: {e:?}"))?;
    if !direct {
        out.resize(tw as usize * th as usize, 0);
        let from = fir::images::ImageRef::new(w as u32, hh as u32, bytes_mut(small), fir::PixelType::U8x4)?;
        let mut to = fir::images::Image::from_slice_u8(tw, th, bytes_mut(&mut out), fir::PixelType::U8x4)?;
        let opt = fir::ResizeOptions::new()
            .resize_alg(fir::ResizeAlg::Interpolation(fir::FilterType::Bilinear))
            .use_alpha(false);
        scaler.resize(&from, &mut to, &opt)?;
    }
    let old = s.picture.lock().replace(Picture {
        width: tw,
        height: th,
        pixels: out,
    });
    if let Some(o) = old {
        recycle(s, o.pixels);
    }
    Ok(true)
}

pub fn recycle(s: &Shared, v: Vec<u32>) {
    let mut sp = s.spare.lock();
    if sp.len() < 3 {
        sp.push(v);
    }
}

fn bytes_mut(v: &mut [u32]) -> &mut [u8] {
    // SAFETY: u32 has no padding, u8 has no alignment needs, and the length
    // covers exactly the same memory.
    unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast(), v.len() * 4) }
}

/// Largest size with the picture's shape that fits the window. A window that
/// has not reported a size yet takes the picture as it is.
pub fn fit(pic: (u32, u32), win: (u32, u32)) -> (u32, u32) {
    if win.0 < 16 || win.1 < 16 {
        return pic;
    }
    let (pw, ph) = (u64::from(pic.0), u64::from(pic.1));
    let (ww, wh) = (u64::from(win.0), u64::from(win.1));
    // Rounding on the host makes sizes differ by a pixel or two; showing those
    // 1:1 is sharper and cheaper than resampling.
    if pw <= ww && ph <= wh && (ww - pw <= 2 || wh - ph <= 2) {
        return pic;
    }
    if ww * ph <= wh * pw {
        (ww as u32, (ww * ph / pw).max(1) as u32)
    } else {
        ((wh * pw / ph).max(1) as u32, wh as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits() {
        assert_eq!(fit((1920, 1080), (0, 0)), (1920, 1080));
        assert_eq!(fit((1920, 1080), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((1366, 768), (1366, 769)), (1366, 768));
        assert_eq!(fit((960, 540), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((960, 540), (1000, 1000)), (1000, 562));
        assert_eq!(fit((1080, 1920), (1920, 1080)), (607, 1080));
    }
}
