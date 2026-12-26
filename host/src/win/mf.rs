//! Hardware H.264 through Media Foundation. The GPU vendors ship their encoder
//! (NVENC, AMF, Quick Sync) as a Media Foundation transform, so one code path
//! covers all three without vendor SDKs.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

use super::dxgi::Duplicator;
use crate::platform::{EncodeParams, Packet, NOMINAL_FPS};

fn startup() -> Result<()> {
    static MF: OnceLock<Result<(), String>> = OnceLock::new();
    // SAFETY: process-wide initialisation; the calling thread joins the MTA.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MF.get_or_init(|| MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| e.to_string()))
            .clone()
            .map_err(|e| anyhow::anyhow!("Media Foundation is not available: {e}"))
    }
}

struct Found {
    activate: IMFActivate,
    name: String,
}

fn text(a: &IMFActivate, key: &GUID) -> String {
    let (mut p, mut n) = (PWSTR::null(), 0);
    // SAFETY: on success the API returns a string we must free.
    unsafe {
        if a.GetAllocatedString(key, &mut p, &mut n).is_err() || p.is_null() {
            return String::new();
        }
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0.cast()));
        s
    }
}

/// Hardware encoders that belong to the GPU showing the desktop. Another GPU's
/// encoder could not read this GPU's textures.
fn enumerate(vendor: u32) -> Result<Vec<Found>> {
    startup()?;
    let nv12 = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let h264 = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    // SAFETY: the API returns an array of `n` interface pointers; each is moved
    // out exactly once and the array itself freed.
    let all: Vec<IMFActivate> = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&nv12),
            Some(&h264),
            &mut list,
            &mut n,
        )?;
        let v = (0..n as usize).filter_map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list.cast()));
        v
    };
    let want = format!("VEN_{vendor:04X}");
    Ok(all
        .into_iter()
        .map(|a| {
            let name = text(&a, &MFT_FRIENDLY_NAME_Attribute);
            let ven = text(&a, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute).to_uppercase();
            (ven, Found { activate: a, name })
        })
        .filter(|(ven, _)| ven.is_empty() || *ven == want)
        .map(|(_, f)| f)
        .collect())
}

/// Name of the encoder that would be used, with its common brand.
pub fn find(vendor: u32) -> Result<String> {
    let l = enumerate(vendor)?;
    let f = l.first().context("this GPU offers no hardware H.264 encoder")?;
    let brand = match vendor {
        0x10de => "NVENC",
        0x1002 | 0x1022 => "AMF",
        0x8086 => "Quick Sync",
        _ => "hardware",
    };
    Ok(format!("{brand} ({})", f.name))
}

pub struct HwEncoder {
    activate: IMFActivate,
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    // Keeps the device shared with the encoder alive.
    _manager: IMFDXGIDeviceManager,
    width: u32,
    height: u32,
    kbps: u32,
    /// Inputs the encoder has asked for and not received.
    credits: u32,
    own_samples: Option<u32>,
    header: Vec<u8>,
    last_time: i64,
}

fn pack(a: u32, b: u32) -> u64 {
    u64::from(a) << 32 | u64::from(b)
}

impl HwEncoder {
    pub fn new(d: &Duplicator, p: &EncodeParams) -> Result<Self> {
        let mut last = anyhow::anyhow!("this GPU offers no hardware H.264 encoder");
        for f in enumerate(d.vendor())? {
            match Self::open(&f, d, p) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    last = e.context(f.name);
                    // SAFETY: releases the half-made transform.
                    unsafe {
                        let _ = f.activate.ShutdownObject();
                    }
                }
            }
        }
        Err(last)
    }

    fn open(f: &Found, d: &Duplicator, p: &EncodeParams) -> Result<Self> {
        // SAFETY: COM calls with live parameters. The D3D manager pointer
        // passed as an integer is kept alive in `_manager`.
        unsafe {
            let mft: IMFTransform = f.activate.ActivateObject()?;
            let attrs = mft.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("no device manager")?;
            manager.ResetDevice(d.device(), token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("the encoder rejected the GPU device")?;

            let codec: ICodecAPI = mft.cast()?;
            let set = |k: &GUID, v: VARIANT| {
                // Every vendor lacks something here; the stream still works.
                let _ = codec.SetValue(k, &v);
            };
            set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(p.nominal_kbps() * 1000));
            // A quarter second of buffer: keyframes may be larger, not huge.
            set(&CODECAPI_AVEncCommonBufferSize, VARIANT::from(p.kbps * 1000 / 4));
            set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            // Keyframes are made on request only.
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(u32::MAX >> 1));

            // Baseline first: it costs the laptop the least to decode.
            let mut accepted = None;
            for profile in [
                eAVEncH264VProfile_ConstrainedBase,
                eAVEncH264VProfile_Base,
                eAVEncH264VProfile_Main,
                eAVEncH264VProfile_High,
            ] {
                let t = MFCreateMediaType()?;
                common(&t, &MFVideoFormat_H264, p)?;
                t.SetUINT32(&MF_MT_AVG_BITRATE, p.nominal_kbps() * 1000)?;
                t.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)?;
                match mft.SetOutputType(0, &t, 0) {
                    Ok(()) => {
                        accepted = Some(());
                        break;
                    }
                    Err(e) if profile == eAVEncH264VProfile_High => {
                        return Err(e).context("the encoder rejected the output format");
                    }
                    Err(_) => {}
                }
            }
            ensure!(accepted.is_some(), "the encoder rejected the output format");
            let t = MFCreateMediaType()?;
            common(&t, &MFVideoFormat_NV12, p)?;
            mft.SetInputType(0, &t, 0).context("the encoder rejected the input format")?;

            let info = mft.GetOutputStreamInfo(0)?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let own_samples = (info.dwFlags & provides == 0).then_some(info.cbSize.max(p.width * p.height * 2));
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let mut e = Self {
                activate: f.activate.clone(),
                events: mft.cast()?,
                mft,
                codec,
                _manager: manager,
                width: p.width,
                height: p.height,
                kbps: p.nominal_kbps(),
                credits: 0,
                own_samples,
                header: Vec::new(),
                last_time: 0,
            };
            e.read_header();
            Ok(e)
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// SPS and PPS, for encoders that do not repeat them in keyframes.
    fn read_header(&mut self) {
        // SAFETY: the blob is sized by the API before it is read.
        unsafe {
            if let Ok(t) = self.mft.GetOutputCurrentType(0) {
                if let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut b = vec![0; n as usize];
                    if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None).is_ok() {
                        self.header = b;
                    }
                }
            }
        }
    }

    /// Handles one queued event. `Ok(None)` when there is none.
    fn event(&mut self) -> Result<Option<MF_EVENT_TYPE>> {
        // SAFETY: COM calls on a live generator.
        unsafe {
            match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(e) => {
                    e.GetStatus()?.ok().context("the encoder reported an error")?;
                    let t = MF_EVENT_TYPE(e.GetType()? as i32);
                    if t == METransformNeedInput {
                        self.credits += 1;
                    }
                    Ok(Some(t))
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => Ok(None),
                Err(e) => Err(e).context("encoder event queue"),
            }
        }
    }

    pub fn encode(&mut self, tex: &ID3D11Texture2D, p: &EncodeParams) -> Result<Vec<Packet>> {
        let mut out = Vec::new();
        if p.nominal_kbps() != self.kbps {
            self.kbps = p.nominal_kbps();
            // SAFETY: documented value types.
            unsafe {
                let _ = self.codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(p.nominal_kbps() * 1000));
                let _ = self.codec.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(p.kbps * 1000 / 4));
            }
        }
        // Wait for permission to submit.
        let start = Instant::now();
        while self.credits == 0 {
            match self.event()? {
                Some(e) if e == METransformHaveOutput => self.collect(&mut out)?,
                Some(_) => {}
                None if start.elapsed() > Duration::from_millis(1000) => bail!("the encoder stopped accepting frames"),
                None => std::thread::sleep(Duration::from_micros(500)),
            }
        }
        // The timestamp doubles as the capture time and must increase.
        let time = (p.capture_us as i64 * 10).max(self.last_time + 1);
        self.last_time = time;
        // SAFETY: the sample holds references to the texture until consumed.
        unsafe {
            if p.key {
                let _ = self.codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            buf.SetCurrentLength(buf.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(time)?;
            s.SetSampleDuration(10_000_000 / i64::from(p.fps.max(1)))?;
            self.mft.ProcessInput(0, &s, 0).context("the encoder rejected a frame")?;
        }
        self.credits -= 1;
        // Normally the result is ready in a few milliseconds. Encoders that
        // hold one frame back deliver it with the next call instead.
        let start = Instant::now();
        let limit = Duration::from_millis(u64::from(1000 / p.fps.max(1)).clamp(8, 30));
        while out.is_empty() && start.elapsed() < limit {
            match self.event()? {
                Some(e) if e == METransformHaveOutput => self.collect(&mut out)?,
                Some(_) => {}
                None => std::thread::sleep(Duration::from_micros(500)),
            }
        }
        Ok(out)
    }

    fn collect(&mut self, out: &mut Vec<Packet>) -> Result<()> {
        // SAFETY: standard ProcessOutput protocol; the sample and event
        // references in the buffer are taken back exactly once.
        unsafe {
            let sample = match self.own_samples {
                Some(n) => {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(n)?)?;
                    Some(s)
                }
                None => None,
            };
            let mut b = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut b, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut b[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut b[0].pEvents));
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.read_header();
                    return Ok(());
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e).context("the encoder failed"),
            }
            let s = sample.context("the encoder returned no data")?;
            let buf = s.ConvertToContiguousBuffer()?;
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
            buf.Lock(&mut ptr, None, Some(&mut len))?;
            let mut data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buf.Unlock()?;
            let key = has_nal(&data, 5);
            if key && !has_nal(&data, 7) && !self.header.is_empty() {
                data.splice(0..0, self.header.iter().copied());
            }
            let time = s.GetSampleTime().unwrap_or(self.last_time);
            out.push(Packet {
                data,
                key,
                width: self.width,
                height: self.height,
                capture_us: (time / 10).max(0) as u64,
            });
        }
        Ok(())
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        // SAFETY: orderly shutdown; errors do not matter any more.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

fn common(t: &IMFMediaType, subtype: &GUID, p: &EncodeParams) -> Result<()> {
    // SAFETY: plain attribute writes.
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(p.width, p.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(NOMINAL_FPS, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
    }
    Ok(())
}

/// Looks for a NAL unit of this type in an Annex B stream.
fn has_nal(d: &[u8], kind: u8) -> bool {
    d.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == kind)
}

#[cfg(test)]
mod tests {
    use super::has_nal;
    #[test]
    fn finds_nals() {
        let d = [0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 0, 0, 1, 0x65, 1];
        assert!(has_nal(&d, 7) && has_nal(&d, 8) && has_nal(&d, 5));
        assert!(!has_nal(&d, 1));
        assert!(!has_nal(&[0, 0, 1], 1));
    }
}
