//! Pictures laid over the stream to show who has keyboard and mouse.

use crate::router::SwitchKey;

/// What a sign says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// Remote control, with the way out of full screen.
    FullScreen,
    Remote,
    Laptop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Caps,
    Num,
    Scroll,
}

pub struct Sign {
    pub width: usize,
    pub height: usize,
    rgba: Vec<u8>,
}

impl Sign {
    fn load(png: &[u8]) -> Self {
        // The files are part of the program, so they are known to be good.
        let mut r = png::Decoder::new(std::io::Cursor::new(png)).read_info().expect("built-in picture");
        let mut rgba = vec![0; r.output_buffer_size().expect("built-in picture")];
        let i = r.next_frame(&mut rgba).expect("built-in picture");
        assert_eq!((i.color_type, i.bit_depth), (png::ColorType::Rgba, png::BitDepth::Eight));
        Self { width: i.width as usize, height: i.height as usize, rgba }
    }

    pub fn new(what: Shown, k: SwitchKey) -> Self {
        use Shown as W;
        use SwitchKey as S;
        Self::load(match (what, k) {
            (W::FullScreen, S::Chord) => include_bytes!("../assets/full-chord.png"),
            (W::FullScreen, S::RightCtrl) => include_bytes!("../assets/full-right.png"),
            (W::FullScreen, S::ScrollLock) => include_bytes!("../assets/full-scroll.png"),
            (W::Remote, S::Chord) => include_bytes!("../assets/desktop-chord.png"),
            (W::Remote, S::RightCtrl) => include_bytes!("../assets/desktop-right.png"),
            (W::Remote, S::ScrollLock) => include_bytes!("../assets/desktop-scroll.png"),
            (W::Laptop, S::Chord) => include_bytes!("../assets/laptop-chord.png"),
            (W::Laptop, S::RightCtrl) => include_bytes!("../assets/laptop-right.png"),
            (W::Laptop, S::ScrollLock) => include_bytes!("../assets/laptop-scroll.png"),
        })
    }

    /// What to press instead of Ctrl+Alt+Del.
    pub fn ctrl_alt_del() -> Self {
        Self::load(include_bytes!("../assets/ctrl-alt-del.png"))
    }

    pub fn lock(which: Lock, on: bool) -> Self {
        Self::load(match (which, on) {
            (Lock::Caps, true) => include_bytes!("../assets/caps-on.png"),
            (Lock::Caps, false) => include_bytes!("../assets/caps-off.png"),
            (Lock::Num, true) => include_bytes!("../assets/num-on.png"),
            (Lock::Num, false) => include_bytes!("../assets/num-off.png"),
            (Lock::Scroll, true) => include_bytes!("../assets/lock-on.png"),
            (Lock::Scroll, false) => include_bytes!("../assets/lock-off.png"),
        })
    }

    pub fn draw(&self, dst: &mut [u32], dw: usize, dh: usize, x: usize, y: usize) {
        let w = self.width.min(dw.saturating_sub(x));
        for row in 0..self.height.min(dh.saturating_sub(y)) {
            let s = &self.rgba[row * self.width * 4..][..w * 4];
            let o = (y + row) * dw + x;
            for (d, p) in dst[o..o + w].iter_mut().zip(s.as_chunks::<4>().0) {
                let a = u32::from(p[3]);
                let mix = |new: u8, shift: u32| ((u32::from(new) * a + ((*d >> shift) & 0xff) * (255 - a)) / 255) << shift;
                *d = mix(p[0], 16) | mix(p[1], 8) | mix(p[2], 0);
            }
        }
    }
}

/// A frame around the whole window: easy to notice, covers nothing.
pub fn frame(dst: &mut [u32], w: usize, h: usize, color: u32) {
    const T: usize = 4;
    if w <= T * 2 || h <= T * 2 {
        return;
    }
    for (y, row) in dst.chunks_exact_mut(w).enumerate().take(h) {
        if y < T || y >= h - T {
            row.fill(color);
        } else {
            row[..T].fill(color);
            row[w - T..].fill(color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signs_load_and_stay_inside() {
        for k in [SwitchKey::Chord, SwitchKey::RightCtrl, SwitchKey::ScrollLock] {
            for d in [Shown::FullScreen, Shown::Remote, Shown::Laptop] {
                let s = Sign::new(d, k);
                for (w, h) in [(10, 10), (500, 60), (1920, 1080)] {
                    let mut b = vec![0u32; w * h];
                    s.draw(&mut b, w, h, w.saturating_sub(s.width) / 2, 40);
                    frame(&mut b, w, h, 0xf2c230);
                }
            }
        }
        assert!(Sign::ctrl_alt_del().width > 100);
        for l in [Lock::Caps, Lock::Num, Lock::Scroll] {
            assert_ne!(Sign::lock(l, true).rgba, Sign::lock(l, false).rgba);
        }
        let b = Sign::new(Shown::Laptop, SwitchKey::Chord);
        let mut px = vec![0xffffff; 470 * 104];
        b.draw(&mut px, 470, 104, 0, 0);
        assert_eq!(px[0], 0xffffff, "corners stay clear");
        assert_ne!(px[50 * 470 + 8], 0xffffff);
    }
}
