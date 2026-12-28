//! Follows the system cursor: where it is and what it looks like. Desktop
//! capture leaves it out, so the laptop draws it itself, without video delay.

use std::sync::Arc;

use homewire_proto::wire::{CursorShape, MAX_CURSOR_SIDE};
use parking_lot::Mutex;
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, HICON, ICONINFO,
};

use super::Rect;
use crate::platform::{CursorSource, CursorUpdate};

pub struct SystemCursor {
    rect: Arc<Mutex<Rect>>,
    shape: isize,
    pos: Option<(u16, u16, bool)>,
}

impl SystemCursor {
    pub fn new(rect: Arc<Mutex<Rect>>) -> Self {
        Self { rect, shape: 0, pos: None }
    }
}

impl CursorSource for SystemCursor {
    fn poll(&mut self) -> CursorUpdate {
        let mut out = CursorUpdate::default();
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        // SAFETY: `ci` is live and carries its size.
        if unsafe { GetCursorInfo(&mut ci) }.is_err() {
            return out; // another desktop is showing
        }
        let r = *self.rect.lock();
        if r.w < 2 || r.h < 2 {
            return out;
        }
        let (x, y) = (ci.ptScreenPos.x - r.x, ci.ptScreenPos.y - r.y);
        let inside = x >= 0 && y >= 0 && x < r.w && y < r.h;
        let n = |v: i32, len: i32| (i64::from(v.clamp(0, len - 1)) * 65535 / i64::from(len - 1)) as u16;
        let pos = (n(x, r.w), n(y, r.h), inside && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid());
        if self.pos != Some(pos) {
            self.pos = Some(pos);
            out.pos = Some(pos);
        }
        let h = ci.hCursor.0 as isize;
        if h != 0 && h != self.shape {
            self.shape = h;
            // SAFETY: the copy is ours, so the owner may destroy the original.
            out.shape = unsafe {
                CopyIcon(HICON(ci.hCursor.0)).ok().and_then(|i| {
                    let s = image(i);
                    let _ = DestroyIcon(i);
                    s
                })
            };
        }
        out
    }
}

unsafe fn pixels(b: HBITMAP) -> Option<(usize, usize, Vec<u32>)> {
    let mut bm = BITMAP::default();
    // SAFETY: `bm` is live and its size is passed; `buf` holds w*h pixels.
    unsafe {
        let n = std::mem::size_of::<BITMAP>() as i32;
        if GetObjectW(b.into(), n, Some(std::ptr::from_mut(&mut bm).cast())) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        if w <= 0 || h <= 0 || w > MAX_CURSOR_SIDE.into() || h > i32::from(MAX_CURSOR_SIDE) * 2 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u32; (w * h) as usize];
        let dc = GetDC(None);
        let got = GetDIBits(dc, b, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (got == h).then_some((w as usize, h as usize, buf))
    }
}

unsafe fn image(icon: HICON) -> Option<CursorShape> {
    // SAFETY: GetIconInfo hands us two bitmaps that we free.
    let (mask, color, hot) = unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii).ok()?;
        let mask = pixels(ii.hbmMask);
        let color = if ii.hbmColor.is_invalid() { None } else { pixels(ii.hbmColor) };
        let _ = DeleteObject(ii.hbmMask.into());
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        (mask, color, (ii.xHotspot, ii.yHotspot))
    };
    let (w, h, rgba) = compose(mask?, color)?;
    Some(CursorShape {
        width: w as u16,
        height: h as u16,
        hot_x: (hot.0 as u16).min(w as u16 - 1),
        hot_y: (hot.1 as u16).min(h as u16 - 1),
        rgba,
    })
}

type Bitmap = (usize, usize, Vec<u32>);

/// Turns Windows' three cursor formats into RGBA.
fn compose(mask: Bitmap, color: Option<Bitmap>) -> Option<(usize, usize, Vec<u8>)> {
    let set = |v: u32| v & 0xff_ffff != 0;
    let bgr = |v: u32, a: u8| [(v >> 16) as u8, (v >> 8) as u8, v as u8, a];
    if let Some((w, h, c)) = color {
        let has_alpha = c.iter().any(|p| p >> 24 != 0);
        let out = c
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                if has_alpha {
                    bgr(*p, (p >> 24) as u8)
                } else {
                    let hidden = mask.2.get(i).copied().is_some_and(set);
                    bgr(*p, if hidden { 0 } else { 255 })
                }
            })
            .collect();
        return Some((w, h, out));
    }
    // Monochrome: AND mask on top, XOR mask below.
    let (w, h) = (mask.0, mask.1 / 2);
    if h == 0 {
        return None;
    }
    let (and, xor) = mask.2.split_at(w * h);
    let invert = |x: i64, y: i64| {
        x >= 0 && y >= 0 && x < w as i64 && y < h as i64 && {
            let i = y as usize * w + x as usize;
            set(and[i]) && set(xor[i])
        }
    };
    let mut out = Vec::with_capacity(w * h * 4);
    for i in 0..w * h {
        let (x, y) = ((i % w) as i64, (i / w) as i64);
        let px = match (set(and[i]), set(xor[i])) {
            (false, false) => [0, 0, 0, 255],
            (false, true) => [255; 4],
            // "Invert the screen" (the text caret) has no RGBA equivalent:
            // black with a white edge is visible everywhere.
            (true, true) => [0, 0, 0, 255],
            (true, false) => {
                let near = (-1..=1).any(|dy| (-1..=1).any(|dx| invert(x + dx, y + dy)));
                if near { [255; 4] } else { [0; 4] }
            }
        };
        out.extend_from_slice(&px);
    }
    Some((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    const W: u32 = 0xff_ffff;

    #[test]
    fn color_with_and_without_alpha() {
        let m = (2, 1, vec![0, W]);
        let (_, _, a) = compose(m.clone(), Some((2, 1, vec![0x80_102030, 0]))).unwrap();
        assert_eq!(a, [0x10, 0x20, 0x30, 0x80, 0, 0, 0, 0]);
        let (_, _, b) = compose(m, Some((2, 1, vec![0x102030, 0]))).unwrap();
        assert_eq!(b, [0x10, 0x20, 0x30, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn inverting_cursor_gets_an_outline() {
        // 5x1: only the middle pixel inverts.
        let m = (5, 2, vec![W, W, W, W, W, 0, 0, W, 0, 0]);
        let (w, h, p) = compose(m, None).unwrap();
        assert_eq!((w, h), (5, 1));
        let px: Vec<_> = p.chunks(4).map(|c| (c[0], c[3])).collect();
        assert_eq!(px, [(0, 0), (255, 255), (0, 255), (255, 255), (0, 0)]);
    }
}
