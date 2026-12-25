//! Desktop Duplication, GPU colour conversion and scaling, CPU read-back.

use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_MODE_ROTATION,
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

use super::{wide, Monitor};
use crate::platform::Acquire;
use crate::soft::{Bgra, CpuCapture};
use homewire_proto::wire::DesktopStatus;

pub struct Duplicator {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    /// Our copy of the newest picture, as the panel scans it out.
    tex: ID3D11Texture2D,
    tex_size: (u32, u32),
    rotation: DXGI_MODE_ROTATION,
    filled: bool,
    adapter: String,
    vendor: u32,
}

impl Duplicator {
    pub fn open(m: &Monitor) -> Result<Self> {
        // SAFETY: COM calls with live out-parameters throughout.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("DXGI is not available")?;
            let mut found: Option<(IDXGIAdapter1, IDXGIOutput1)> = None;
            let mut ai = 0;
            while let Ok(a) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0;
                while let Ok(o) = a.EnumOutputs(oi) {
                    oi += 1;
                    if wide(&o.GetDesc()?.DeviceName) == m.device {
                        found = Some((a.clone(), o.cast()?));
                    }
                }
            }
            let (adapter, output) = found.with_context(|| format!("{} is not attached to any GPU", m.device))?;
            let ad = adapter.GetDesc1()?;
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .context("cannot create a Direct3D 11 device")?;
            let (device, ctx) = (device.context("no device")?, ctx.context("no context")?);
            // The encoder uses this device from its own threads.
            let _ = device.cast::<ID3D10Multithread>()?.SetMultithreadProtected(true);
            let dup = output.DuplicateOutput(&device).context("cannot duplicate the desktop")?;
            let dd = dup.GetDesc();
            let tex_size = (dd.ModeDesc.Width, dd.ModeDesc.Height);
            let tex = texture(
                &device,
                tex_size,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                0,
            )?;
            Ok(Self {
                device,
                ctx,
                dup,
                tex,
                tex_size,
                rotation: dd.Rotation,
                filled: false,
                adapter: wide(&ad.Description),
                vendor: ad.VendorId,
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }
    pub fn adapter(&self) -> &str {
        &self.adapter
    }
    pub fn vendor(&self) -> u32 {
        self.vendor
    }
    pub fn has_picture(&self) -> bool {
        self.filled
    }
    fn sideways(&self) -> bool {
        self.rotation == DXGI_MODE_ROTATION_ROTATE90 || self.rotation == DXGI_MODE_ROTATION_ROTATE270
    }
    /// Size as the user sees it.
    pub fn size(&self) -> (u32, u32) {
        let (w, h) = self.tex_size;
        if self.sideways() { (h, w) } else { (w, h) }
    }

    pub fn acquire(&mut self, timeout: Duration) -> Result<Acquire> {
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            // SAFETY: live out-parameters; every acquired frame is released.
            unsafe {
                match self.dup.AcquireNextFrame(left.as_millis() as u32, &mut info, &mut res) {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquire::Unchanged),
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        // Mode change, full-screen switch or a protected desktop;
                        // reopening finds out which.
                        return Ok(Acquire::Lost(DesktopStatus::Normal));
                    }
                    Err(e) => return Err(e).context("desktop duplication failed"),
                }
                // Zero means only the mouse moved.
                let fresh = info.LastPresentTime != 0 || !self.filled;
                let copied = if fresh {
                    res.context("no frame")
                        .and_then(|r| Ok(r.cast::<ID3D11Texture2D>()?))
                        .map(|t| self.ctx.CopyResource(&self.tex, &t))
                } else {
                    Ok(())
                };
                match self.dup.ReleaseFrame() {
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Ok(Acquire::Lost(DesktopStatus::Normal)),
                    r => r?,
                }
                copied?;
                if fresh {
                    self.filled = true;
                    return Ok(Acquire::Changed);
                }
            }
            if Instant::now() >= end {
                return Ok(Acquire::Unchanged);
            }
        }
    }
}

unsafe fn texture(
    d: &ID3D11Device,
    (w, h): (u32, u32),
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: `desc` and `t` are live; the caller passes a valid device.
    unsafe { d.CreateTexture2D(&desc, None, Some(&mut t)) }.context("cannot create a texture")?;
    t.context("no texture")
}

/// Pictures the encoder may still be reading while new ones are made.
const POOL: usize = 8;

/// BGRA to NV12 (BT.709, video range) with scaling, on the GPU's video unit.
pub struct Converter {
    vctx: ID3D11VideoContext1,
    proc: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    out: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    size: (u32, u32),
}

impl Converter {
    pub fn new(d: &Duplicator, w: u32, h: u32) -> Result<Self> {
        ensure!(w.is_multiple_of(2) && h.is_multiple_of(2), "odd picture size");
        // SAFETY: COM calls with live parameters; views keep their textures alive.
        unsafe {
            let vdev: ID3D11VideoDevice = d.device.cast()?;
            let vctx: ID3D11VideoContext1 = d.ctx.cast()?;
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: d.tex_size.0,
                InputHeight: d.tex_size.1,
                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&content).context("no GPU video processor")?;
            let proc = vdev.CreateVideoProcessor(&en, 0)?;
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut input = None;
            vdev.CreateVideoProcessorInputView(&d.tex, &en, &ivd, Some(&mut input))?;
            let mut out = Vec::new();
            for _ in 0..POOL {
                let t = texture(
                    &d.device,
                    (w, h),
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    0,
                )?;
                let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let mut v = None;
                vdev.CreateVideoProcessorOutputView(&t, &en, &ovd, Some(&mut v))?;
                out.push((t, v.context("no output view")?));
            }
            vctx.VideoProcessorSetStreamFrameFormat(&proc, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // No vendor "enhancements": they blur text and cost time.
            vctx.VideoProcessorSetStreamAutoProcessingMode(&proc, 0, false);
            vctx.VideoProcessorSetStreamColorSpace1(&proc, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            vctx.VideoProcessorSetOutputColorSpace1(&proc, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let full = |s: (u32, u32)| RECT { left: 0, top: 0, right: s.0 as i32, bottom: s.1 as i32 };
            vctx.VideoProcessorSetStreamSourceRect(&proc, 0, true, Some(&full(d.tex_size)));
            vctx.VideoProcessorSetStreamDestRect(&proc, 0, true, Some(&full((w, h))));
            let rot = match d.rotation {
                DXGI_MODE_ROTATION_ROTATE90 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_90),
                DXGI_MODE_ROTATION_ROTATE180 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_180),
                DXGI_MODE_ROTATION_ROTATE270 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_270),
                _ => None,
            };
            if let Some(r) = rot {
                vctx.VideoProcessorSetStreamRotation(&proc, 0, true, r);
            }
            Ok(Self { vctx, proc, input: input.context("no input view")?, out, next: 0, size: (w, h) })
        }
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn convert(&mut self, d: &Duplicator) -> Result<ID3D11Texture2D> {
        let (tex, view) = &self.out[self.next];
        self.next = (self.next + 1) % POOL;
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let mut streams = [stream];
        // SAFETY: all objects are live; the reference placed in `stream` is
        // released right after the call.
        unsafe {
            let r = self.vctx.VideoProcessorBlt(&self.proc, view, 0, &streams);
            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            r.context("GPU colour conversion failed")?;
            d.ctx.Flush();
        }
        Ok(tex.clone())
    }
}

/// Duplication for the CPU encoder.
pub struct Readback {
    dup: Duplicator,
    staging: ID3D11Texture2D,
}

impl Readback {
    pub fn new(dup: Duplicator) -> Result<Self> {
        if dup.rotation != DXGI_MODE_ROTATION_IDENTITY && dup.rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
            bail!("rotated monitors need the GPU encoder or GDI");
        }
        // SAFETY: the device is valid.
        let staging = unsafe {
            texture(
                &dup.device,
                dup.tex_size,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?
        };
        Ok(Self { dup, staging })
    }
}

impl CpuCapture for Readback {
    fn name(&self) -> String {
        format!("DXGI on {} (read back)", self.dup.adapter)
    }
    fn size(&self) -> (u32, u32) {
        self.dup.size()
    }
    fn acquire(&mut self, timeout: Duration, into: &mut Bgra) -> Result<Acquire> {
        let a = self.dup.acquire(timeout)?;
        if !matches!(a, Acquire::Changed) {
            return Ok(a);
        }
        let (w, h) = self.dup.tex_size;
        into.resize(w, h);
        let row = w as usize * 4;
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the mapping covers RowPitch * h bytes until Unmap.
        unsafe {
            self.dup.ctx.CopyResource(&self.staging, &self.dup.tex);
            self.dup
                .ctx
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .context("cannot read the picture back")?;
            for (y, d) in into.data.chunks_exact_mut(row).enumerate() {
                let s = m.pData.cast::<u8>().add(y * m.RowPitch as usize);
                d.copy_from_slice(std::slice::from_raw_parts(s, row));
            }
            self.dup.ctx.Unmap(&self.staging, 0);
        }
        Ok(a)
    }
}
