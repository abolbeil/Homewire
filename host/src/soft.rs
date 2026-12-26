//! CPU paths: software H.264 encoder, picture scaling, and the synthetic
//! desktop used by tests and by `--source test`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use fast_image_resize as fir;
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile,
    RateControlMode, SpsPpsStrategy, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;
use openh264_sys2::{SBitrateInfo, ENCODER_OPTION_BITRATE, SPATIAL_LAYER_ALL};
use parking_lot::Mutex;
use yuv::{BufferStoreMut, YuvConversionMode, YuvPlanarImageMut, YuvRange, YuvStandardMatrix};

use homewire_proto::clip::Clip;
use homewire_proto::wire::{Button, CursorShape, Locks, Scan};

use crate::platform::{
    Acquire, Backend, CursorSource, CursorUpdate, EncodeParams, Injector, Packet, Platform,
    NOMINAL_FPS,
};

/// Tightly packed BGRA picture.
#[derive(Default, Clone)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Bgra {
    pub fn resize(&mut self, w: u32, h: u32) {
        if (self.width, self.height) != (w, h) {
            self.width = w;
            self.height = h;
            self.data = vec![0; w as usize * h as usize * 4];
        }
    }
}

/// Reads the desktop into CPU memory.
pub trait CpuCapture {
    fn name(&self) -> String;
    fn size(&self) -> (u32, u32);
    fn acquire(&mut self, timeout: Duration, into: &mut Bgra) -> Result<Acquire>;
}

struct SoftEncoder {
    enc: Encoder,
    width: u32,
    height: u32,
    kbps: u32,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl SoftEncoder {
    fn new(p: &EncodeParams) -> Result<Self> {
        ensure!(p.width.is_multiple_of(2) && p.height.is_multiple_of(2), "odd picture size");
        let threads = homewire_proto::proc::cores().clamp(1, 4) as u16;
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(p.nominal_kbps() * 1000))
            .max_frame_rate(FrameRate::from_hz(NOMINAL_FPS as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .complexity(Complexity::Low)
            .profile(Profile::Baseline)
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            .intra_frame_period(IntraFramePeriod::from_num_frames(0))
            .scene_change_detect(true)
            .adaptive_quantization(false)
            .background_detection(false)
            // Lets the encoder hold its bitrate; a skipped picture is simply
            // absent and later ones never refer to it.
            .skip_frames(true)
            .num_threads(threads)
            .vui(VuiConfig::bt709());
        let (w, h) = (p.width as usize, p.height as usize);
        Ok(Self {
            enc: Encoder::with_api_config(OpenH264API::from_source(), cfg)
                .context("cannot start the software encoder")?,
            width: p.width,
            height: p.height,
            kbps: p.nominal_kbps(),
            y: vec![0; w * h],
            u: vec![0; w * h / 4],
            v: vec![0; w * h / 4],
        })
    }

    fn set_bitrate(&mut self, kbps: u32) {
        if kbps == self.kbps {
            return;
        }
        let mut b = SBitrateInfo {
            iLayer: SPATIAL_LAYER_ALL,
            iBitrate: (kbps * 1000) as i32,
        };
        // SAFETY: the option expects a pointer to SBitrateInfo, which outlives
        // the call. Before the first frame it fails harmlessly.
        let rc = unsafe {
            self.enc
                .raw_api()
                .set_option(ENCODER_OPTION_BITRATE, std::ptr::from_mut(&mut b).cast())
        };
        if rc == 0 {
            self.kbps = kbps;
        }
    }

    fn encode(&mut self, src: &Bgra, p: &EncodeParams) -> Result<Option<Packet>> {
        let w = self.width;
        let mut img = YuvPlanarImageMut {
            y_plane: BufferStoreMut::Borrowed(&mut self.y),
            y_stride: w,
            u_plane: BufferStoreMut::Borrowed(&mut self.u),
            u_stride: w / 2,
            v_plane: BufferStoreMut::Borrowed(&mut self.v),
            v_stride: w / 2,
            width: w,
            height: self.height,
        };
        yuv::bgra_to_yuv420(
            &mut img,
            &src.data,
            w * 4,
            YuvRange::Limited,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )
        .map_err(|e| anyhow::anyhow!("colour conversion failed: {e:?}"))?;
        if p.key {
            self.enc.force_intra_frame();
        }
        let (w, h) = (w as usize, self.height as usize);
        let planes = YUVSlices::new((&self.y, &self.u, &self.v), (w, h), (w, w / 2, w / 2));
        let bits = self.enc.encode(&planes).context("software encoder failed")?;
        let key = matches!(bits.frame_type(), FrameType::IDR);
        let data = bits.to_vec();
        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(Packet {
            data,
            key,
            width: self.width,
            height: self.height,
            capture_us: p.capture_us,
        }))
    }
}

/// Any CPU capture plus the software encoder.
pub struct SoftBackend<C> {
    cap: C,
    picture: Bgra,
    scaled: Bgra,
    resizer: fir::Resizer,
    enc: Option<SoftEncoder>,
}

impl<C: CpuCapture> SoftBackend<C> {
    pub fn new(cap: C) -> Self {
        Self {
            cap,
            picture: Bgra::default(),
            scaled: Bgra::default(),
            resizer: fir::Resizer::new(),
            enc: None,
        }
    }
}

impl<C: CpuCapture> Backend for SoftBackend<C> {
    fn capture_name(&self) -> String {
        self.cap.name()
    }
    fn encoder_name(&self) -> String {
        "openh264 (CPU)".into()
    }
    fn native_size(&self) -> (u32, u32) {
        self.cap.size()
    }
    fn acquire(&mut self, timeout: Duration) -> Result<Acquire> {
        self.cap.acquire(timeout, &mut self.picture)
    }
    fn encode(&mut self, p: &EncodeParams) -> Result<Vec<Packet>> {
        if self.picture.data.is_empty() {
            return Ok(Vec::new());
        }
        let stale = self
            .enc
            .as_ref()
            .is_none_or(|e| (e.width, e.height) != (p.width, p.height));
        if stale {
            self.enc = Some(SoftEncoder::new(p)?);
        }
        let src = if (self.picture.width, self.picture.height) == (p.width, p.height) {
            &self.picture
        } else {
            self.scaled.resize(p.width, p.height);
            let from = fir::images::ImageRef::new(
                self.picture.width,
                self.picture.height,
                &self.picture.data,
                fir::PixelType::U8x4,
            )?;
            let mut to = fir::images::Image::from_slice_u8(
                p.width,
                p.height,
                &mut self.scaled.data,
                fir::PixelType::U8x4,
            )?;
            let opt = fir::ResizeOptions::new()
                .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear))
                .use_alpha(false);
            self.resizer.resize(&from, &mut to, &opt)?;
            &self.scaled
        };
        let enc = self.enc.as_mut().context("no encoder")?;
        enc.set_bitrate(p.nominal_kbps());
        Ok(enc.encode(src, p)?.into_iter().collect())
    }
}

/// Number of bits in the picture stamp; see `read_stamp`.
pub const STAMP_BITS: u32 = 20;

/// A picture that behaves like a desktop in use: a page of text that scrolls,
/// a window that moves, everything else still. The top edge carries a counter
/// as black and white cells so a test can prove which picture it decoded.
pub struct TestDesktop {
    width: u32,
    height: u32,
    page: Vec<u8>,
    frame: u32,
    /// Seconds of motion, then the same length of stillness; 0 = always move.
    pause_every: u32,
}

impl TestDesktop {
    pub fn new(width: u32, height: u32, pause_every: u32) -> Self {
        let (w, h) = (width as usize, height as usize);
        let mut page = vec![0xf4u8; w * h * 2 * 4];
        let mut x = 0x2545_f491u32;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        // Rows of 5x9 glyph-like blobs grouped into words.
        for line in 0..(h * 2 / 16) {
            let mut col = 24;
            while col + 8 < w {
                if rnd() % 6 == 0 {
                    col += 8;
                    continue;
                }
                let glyph = rnd();
                for gy in 0..9 {
                    for gx in 0..5 {
                        if glyph >> ((gy * 3 + gx) % 31) & 1 == 1 {
                            let o = ((line * 16 + 3 + gy) * w + col + gx) * 4;
                            page[o..o + 3].copy_from_slice(&[40, 30, 30]);
                        }
                    }
                }
                col += 7;
            }
        }
        Self {
            width,
            height,
            page,
            frame: 0,
            pause_every,
        }
    }

    fn draw(&self, out: &mut Bgra) {
        out.resize(self.width, self.height);
        let (w, h) = (self.width as usize, self.height as usize);
        let row = w * 4;
        let scroll = self.frame as usize * 3 % h;
        // The left half scrolls, the right half is a still page.
        for y in 0..h {
            let d = &mut out.data[y * row..(y + 1) * row];
            let a = (y + scroll) * row;
            d[..row / 2].copy_from_slice(&self.page[a..a + row / 2]);
            d[row / 2..].copy_from_slice(&self.page[y * row + row / 2..(y + 1) * row]);
        }
        let (bw, bh) = (w / 5, h / 5);
        let bx = w / 2 + (self.frame as usize * 5) % (w / 2 - bw).max(1);
        let by = h / 3;
        for y in by..by + bh {
            for p in out.data[(y * w + bx) * 4..(y * w + bx + bw) * 4].as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[200, 120, 40, 255]);
            }
        }
        let cell_h = h / 30;
        for y in 0..cell_h {
            for x in 0..w {
                let bit = x * STAMP_BITS as usize / w;
                let v = if self.frame >> bit & 1 == 1 { 235 } else { 16 };
                let o = (y * w + x) * 4;
                out.data[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
    }
}

/// Reads the counter back from a decoded luma-like plane.
pub fn read_stamp(width: u32, height: u32, luma: impl Fn(u32, u32) -> u8) -> u32 {
    let y = height / 60;
    (0..STAMP_BITS).fold(0, |acc, b| {
        let x = (b * 2 + 1) * width / (STAMP_BITS * 2);
        acc | u32::from(luma(x, y) > 125) << b
    })
}

impl CpuCapture for TestDesktop {
    fn name(&self) -> String {
        "test picture".into()
    }
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn acquire(&mut self, timeout: Duration, into: &mut Bgra) -> Result<Acquire> {
        let sec = homewire_proto::now_us() / 1_000_000;
        let still = self.pause_every > 0 && sec / u64::from(self.pause_every) % 2 == 1;
        if still && !into.data.is_empty() {
            std::thread::sleep(timeout);
            return Ok(Acquire::Unchanged);
        }
        self.frame = self.frame.wrapping_add(1);
        self.draw(into);
        Ok(Acquire::Changed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Injected {
    Locks(Locks),
    Abs(u16, u16),
    Rel(i32, i32),
    Button(Button, bool),
    Wheel(i16, i16),
    Key(Scan, bool),
}

/// Remembers what would have been injected.
#[derive(Clone, Default)]
pub struct RecordingInjector(pub Arc<Mutex<Vec<Injected>>>);

impl RecordingInjector {
    pub fn take(&self) -> Vec<Injected> {
        std::mem::take(&mut *self.0.lock())
    }
    fn add(&self, i: Injected) {
        let mut v = self.0.lock();
        if v.len() < 100_000 {
            v.push(i);
        }
    }
}
impl Injector for RecordingInjector {
    fn move_abs(&mut self, x: u16, y: u16) {
        self.add(Injected::Abs(x, y));
    }
    fn move_rel(&mut self, dx: i32, dy: i32) {
        self.add(Injected::Rel(dx, dy));
    }
    fn button(&mut self, b: Button, down: bool) {
        self.add(Injected::Button(b, down));
    }
    fn wheel(&mut self, dx: i16, dy: i16) {
        self.add(Injected::Wheel(dx, dy));
    }
    fn locks(&mut self, want: Locks) {
        self.add(Injected::Locks(want));
    }
    fn key(&mut self, k: Scan, down: bool) {
        self.add(Injected::Key(k, down));
    }
}

#[derive(Clone, Default)]
pub struct MemoryClip {
    pub shared: Arc<Mutex<Option<String>>>,
    pub received: Arc<Mutex<Vec<String>>>,
}
impl Clip for MemoryClip {
    fn take_change(&mut self) -> Option<String> {
        self.shared.lock().take()
    }
    fn set(&mut self, text: &str) {
        self.received.lock().push(text.to_string());
    }
}

struct TestCursor(u32);
impl CursorSource for TestCursor {
    fn poll(&mut self) -> CursorUpdate {
        self.0 += 1;
        CursorUpdate {
            shape: (self.0 == 1).then(|| CursorShape {
                width: 8,
                height: 8,
                hot_x: 0,
                hot_y: 0,
                rgba: [0, 0, 0, 255].repeat(64),
            }),
            pos: self.0.is_multiple_of(4).then_some(((self.0 * 16) as u16, 9000, true)),
        }
    }
}

/// Runs the complete host without touching a real desktop.
#[derive(Clone)]
pub struct TestPlatform {
    pub width: u32,
    pub height: u32,
    pub pause_every: u32,
    pub injected: RecordingInjector,
    pub clip: MemoryClip,
    /// Fails this many `open` calls, to exercise capture recovery.
    pub fail_opens: Arc<std::sync::atomic::AtomicU32>,
    /// What the platform says about ignored input.
    pub blocked: Arc<Mutex<Option<String>>>,
    /// Makes the running capture report a loss once.
    pub lose_once: Arc<std::sync::atomic::AtomicBool>,
}

impl TestPlatform {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pause_every: 0,
            injected: RecordingInjector::default(),
            clip: MemoryClip::default(),
            fail_opens: Arc::default(),
            blocked: Arc::default(),
            lose_once: Arc::default(),
        }
    }
}

struct Losable {
    inner: TestDesktop,
    lose: Arc<std::sync::atomic::AtomicBool>,
}
impl CpuCapture for Losable {
    fn name(&self) -> String {
        self.inner.name()
    }
    fn size(&self) -> (u32, u32) {
        self.inner.size()
    }
    fn acquire(&mut self, t: Duration, into: &mut Bgra) -> Result<Acquire> {
        if self.lose.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Ok(Acquire::Lost(
                homewire_proto::wire::DesktopStatus::SecureDesktop,
            ));
        }
        self.inner.acquire(t, into)
    }
}

impl Platform for TestPlatform {
    fn open(&self, _monitor: usize, _skip_gpu: bool) -> Result<Box<dyn Backend>> {
        use std::sync::atomic::Ordering::Relaxed;
        let fail = self
            .fail_opens
            .try_update(Relaxed, Relaxed, |n| n.checked_sub(1))
            .is_ok();
        ensure!(!fail, "simulated capture failure");
        Ok(Box::new(SoftBackend::new(Losable {
            inner: TestDesktop::new(self.width, self.height, self.pause_every),
            lose: self.lose_once.clone(),
        })))
    }
    fn input_blocked(&self) -> Option<String> {
        self.blocked.lock().clone()
    }
    fn monitor_count(&self) -> usize {
        1
    }
    fn injector(&self) -> Box<dyn Injector> {
        Box::new(self.injected.clone())
    }
    fn cursor(&self) -> Box<dyn CursorSource> {
        Box::new(TestCursor(0))
    }
    fn clipboard(&self) -> Option<Box<dyn Clip>> {
        Some(Box::new(self.clip.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::formats::YUVSource;

    #[test]
    fn a_new_frame_rate_or_bitrate_needs_no_keyframe() {
        let mut b = SoftBackend::new(TestDesktop::new(640, 360, 0));
        let mut keys = 0;
        for (i, (fps, kbps)) in [(60, 9000), (40, 6000), (24, 4000), (12, 1000), (60, 9000)].into_iter().enumerate() {
            for k in 0..10 {
                b.acquire(Duration::ZERO).unwrap();
                let p = EncodeParams { width: 640, height: 360, fps, kbps, key: i + k == 0, capture_us: 0 };
                keys += b.encode(&p).unwrap().iter().filter(|p| p.key).count();
            }
        }
        assert_eq!(keys, 1);
    }

    #[test]
    fn encode_decode_keeps_the_picture_at_every_size() {
        let mut b = SoftBackend::new(TestDesktop::new(640, 360, 0));
        let mut dec = openh264::decoder::Decoder::new().unwrap();
        let mut n = 0;
        for (i, (w, h)) in [(640, 360), (640, 360), (480, 270), (320, 180), (640, 360)]
            .into_iter()
            .enumerate()
        {
            for k in 0..5u32 {
                b.acquire(Duration::ZERO).unwrap();
                n += 1;
                let p = EncodeParams {
                    width: w,
                    height: h,
                    fps: 30,
                    kbps: 40_000 + 500 * k,
                    key: k == 0,
                    capture_us: 0,
                };
                let out = b.encode(&p).unwrap();
                assert_eq!(out.len(), 1);
                assert_eq!(out[0].key, k == 0, "step {i} frame {k}");
                let y = dec.decode(&out[0].data).unwrap().expect("no picture");
                assert_eq!(y.dimensions(), (w as usize, h as usize));
                let s = y.strides().0;
                assert_eq!(read_stamp(w, h, |px, py| y.y()[py as usize * s + px as usize]), n);
            }
        }
    }
}
