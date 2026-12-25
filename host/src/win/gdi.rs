//! Slow but universal capture with BitBlt.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};

use super::{InputDesktop, Monitor, Rect};
use crate::platform::Acquire;
use crate::soft::{Bgra, CpuCapture};
use homewire_proto::wire::DesktopStatus;

pub struct Gdi {
    rect: Rect,
    device: String,
    screen: HDC,
    mem: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *const u8,
    len: usize,
}

impl Gdi {
    pub fn open(m: &Monitor) -> Result<Self> {
        let r = m.rect;
        ensure!(r.w > 1 && r.h > 1, "monitor has no size");
        let len = r.w as usize * r.h as usize * 4;
        // SAFETY: standard GDI set-up; every handle is released in `drop`.
        unsafe {
            let screen = GetDC(None);
            ensure!(!screen.is_invalid(), "no screen device context");
            let mem = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: r.w,
                    biHeight: -r.h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                r => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    return Err(r.err().map_or_else(|| anyhow::anyhow!("no bitmap memory"), Into::into));
                }
            };
            let old = SelectObject(mem, bmp.into());
            Ok(Self { rect: r, device: m.device.clone(), screen, mem, bmp, old, bits: bits.cast(), len })
        }
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: handles were created in `open` and are released once.
        unsafe {
            SelectObject(self.mem, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.mem);
            ReleaseDC(None, self.screen);
        }
    }
}

impl CpuCapture for Gdi {
    fn name(&self) -> String {
        "GDI".into()
    }
    fn size(&self) -> (u32, u32) {
        (self.rect.w as u32, self.rect.h as u32)
    }
    fn acquire(&mut self, timeout: Duration, into: &mut Bgra) -> Result<Acquire> {
        // GDI does not announce mode changes.
        let same = super::monitors().iter().any(|m| m.device == self.device && m.rect == self.rect);
        if !same {
            return Ok(Acquire::Lost(DesktopStatus::Normal));
        }
        let r = self.rect;
        // SAFETY: both device contexts are valid and the DIB covers w*h*4 bytes.
        let shot = unsafe {
            BitBlt(self.mem, 0, 0, r.w, r.h, Some(self.screen), r.x, r.y, SRCCOPY | CAPTUREBLT)
                .context("BitBlt failed")
                .map(|()| std::slice::from_raw_parts(self.bits, self.len))
        };
        let shot = match shot {
            Ok(s) => s,
            Err(_) if InputDesktop::open().is_none() => return Ok(Acquire::Lost(DesktopStatus::SecureDesktop)),
            Err(e) => return Err(e),
        };
        into.resize(r.w as u32, r.h as u32);
        if into.data == shot {
            std::thread::sleep(timeout.min(Duration::from_millis(10)));
            return Ok(Acquire::Unchanged);
        }
        into.data.copy_from_slice(shot);
        Ok(Acquire::Changed)
    }
}
