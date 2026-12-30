//! Encodeur H.264 materiel via Media Foundation : le meme code pilote NVENC, AMF et Quick Sync.
use crate::sync::Event;
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex};
use windows::core::{implement, IUnknownImpl, IUnknown, Interface, Result, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

#[implement(IMFAsyncCallback)]
struct Pump {
    gen: IMFMediaEventGenerator,
    queue: Arc<Mutex<VecDeque<i32>>>,
    signal: Arc<Event>,
}
impl IMFAsyncCallback_Impl for Pump_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn Invoke(&self, res: windows::core::Ref<IMFAsyncResult>) -> Result<()> {
        unsafe {
            // Une erreur ici = encodeur arrete : on ne se rearme pas.
            let Ok(ev) = self.gen.EndGetEvent(res.as_ref()) else { return Ok(()) };
            self.queue.lock().unwrap().push_back(ev.GetType()? as i32);
            self.signal.set();
            let cb: IMFAsyncCallback = self.to_object().to_interface();
            let _ = self.gen.BeginGetEvent(&cb, None::<&IUnknown>);
        }
        Ok(())
    }
}

pub struct Encoder {
    pub name: String,
    mft: IMFTransform,
    api: ICodecAPI,
    activate: IMFActivate,
    _manager: IMFDXGIDeviceManager,
    queue: Arc<Mutex<VecDeque<i32>>>,
    credits: u32,
    provides_samples: bool,
    out_size: u32,
    header: Vec<u8>,
}

fn pack(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

/// Encodeurs H.264 materiels presents sur cette carte graphique.
fn candidates(adapter: &IDXGIAdapter1) -> Result<Vec<IMFActivate>> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        let luid = adapter.GetDesc1()?.AdapterLuid;
        let mut raw = [0u8; 8];
        raw[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        raw[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &raw)?;
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attrs,
            &mut list,
            &mut n,
        )?;
        let v = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as _));
        Ok(v)
    }
}

impl Encoder {
    pub fn new(
        adapter: &IDXGIAdapter1,
        dev: &ID3D11Device,
        (w, h): (u32, u32),
        fps: u32,
        kbps: u32,
        signal: Arc<Event>,
    ) -> Result<Self> {
        let mut err = windows::core::Error::from(MF_E_TOPO_CODEC_NOT_FOUND);
        for a in candidates(adapter)? {
            match Self::open(a, dev, (w, h), fps, kbps, signal.clone()) {
                Ok(e) => return Ok(e),
                Err(e) => err = e,
            }
        }
        Err(err)
    }

    fn open(
        activate: IMFActivate,
        dev: &ID3D11Device,
        (w, h): (u32, u32),
        fps: u32,
        kbps: u32,
        signal: Arc<Event>,
    ) -> Result<Self> {
        unsafe {
            let mut p = PWSTR::null();
            let mut len = 0;
            let name = match activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len) {
                Ok(()) => {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as _));
                    s
                }
                Err(_) => "Encodeur materiel".into(),
            };
            let t0 = std::time::Instant::now();
            let mft: IMFTransform = activate.ActivateObject()?;
            log!("{name} active {:?}", t0.elapsed());
            let attrs = mft.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.unwrap();
            manager.ResetDevice(dev, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let api: ICodecAPI = mft.cast()?;
            let set = |k: &GUID, v: VARIANT| {
                let _ = api.SetValue(k, &v);
            };
            set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(kbps * 1000));
            set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            // Pas d'image cle periodique (tres lourdes) : seulement a la demande d'un spectateur.
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps * 600));

            let mk = |sub: &GUID| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, sub)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                Ok(t)
            };
            let out = mk(&MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
            mft.SetOutputType(0, &out, 0)?;
            mft.SetInputType(0, &mk(&MFVideoFormat_NV12)?, 0)?;

            log!("types regles {:?}", t0.elapsed());
            let info = mft.GetOutputStreamInfo(0)?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;

            let queue = Arc::new(Mutex::new(VecDeque::new()));
            let gen: IMFMediaEventGenerator = mft.cast()?;
            let cb: IMFAsyncCallback = Pump { gen: gen.clone(), queue: queue.clone(), signal }.into();
            gen.BeginGetEvent(&cb, None::<&IUnknown>)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let mut me = Self {
                name,
                mft,
                api,
                activate,
                _manager: manager,
                queue,
                credits: 0,
                provides_samples: info.dwFlags & provides != 0,
                out_size: info.cbSize.max(w * h * 3 / 2),
                header: Vec::new(),
            };
            me.read_header();
            Ok(me)
        }
    }

    fn read_header(&mut self) {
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

    pub fn set_bitrate(&self, kbps: u32) {
        unsafe {
            let _ = self.api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(kbps * 1000));
        }
    }

    /// L'encodeur accepte-t-il une image maintenant ?
    pub fn ready(&self) -> bool {
        self.credits > 0
    }

    pub fn submit(&mut self, tex: &ID3D11Texture2D, time_100ns: i64, dur_100ns: i64, key: bool) -> Result<()> {
        unsafe {
            if key {
                self.api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32))?;
            }
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            buf.SetCurrentLength(buf.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(time_100ns)?;
            s.SetSampleDuration(dur_100ns)?;
            self.mft.ProcessInput(0, &s, 0)?;
            self.credits -= 1;
        }
        Ok(())
    }

    /// Traite les evenements en attente et rend les images encodees (Annex B, horodatage).
    pub fn drain(&mut self, mut sink: impl FnMut(Arc<[u8]>, i64, bool)) -> Result<()> {
        loop {
            let Some(ev) = self.queue.lock().unwrap().pop_front() else { return Ok(()) };
            if ev == METransformNeedInput.0 {
                self.credits += 1;
            } else if ev == METransformHaveOutput.0 {
                if let Some((data, t)) = self.output()? {
                    let key = has_nal(&data, 5);
                    if key && !has_nal(&data, 7) {
                        let mut d = self.header.clone();
                        d.extend_from_slice(&data);
                        sink(d.into(), t, key);
                    } else {
                        sink(data, t, key);
                    }
                }
            }
        }
    }

    fn output(&mut self) -> Result<Option<(Arc<[u8]>, i64)>> {
        unsafe {
            let sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut b = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(sample), ..Default::default() }];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut b, &mut status);
            let sample = ManuallyDrop::take(&mut b[0].pSample);
            ManuallyDrop::drop(&mut b[0].pEvents);
            if let Err(e) = r {
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    let t = self.mft.GetOutputAvailableType(0, 0)?;
                    self.mft.SetOutputType(0, &t, 0)?;
                    self.read_header();
                    return Ok(None);
                }
                return Err(e);
            }
            let Some(sample) = sample else { return Ok(None) };
            let buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut n) = (std::ptr::null_mut(), 0);
            buf.Lock(&mut p, None, Some(&mut n))?;
            let v: Arc<[u8]> = std::slice::from_raw_parts(p, n as usize).into(); // seule copie en memoire centrale
            buf.Unlock()?;
            Ok(Some((v, sample.GetSampleTime().unwrap_or(0))))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // Oublie les images en cours, sinon l'arret les attend (jusqu'a 5 s chez NVIDIA).
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}

/// L'image contient-elle une unite NAL de ce type ? Les entetes precedent les pixels :
/// on s'arrete a la premiere tranche (types 1 et 5), sans parcourir toute l'image.
pub fn has_nal(d: &[u8], kind: u8) -> bool {
    for w in d.windows(4) {
        if w[..3] == [0, 0, 1] {
            let k = w[3] & 0x1f;
            if k == kind || k == 1 || k == 5 {
                return k == kind;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::has_nal;
    #[test]
    fn detecte_les_nal() {
        let d = [0, 0, 0, 1, 0x67, 9, 9, 0, 0, 1, 0x65, 1];
        assert!(has_nal(&d, 7) && has_nal(&d, 5) && !has_nal(&d, 1));
        assert!(!has_nal(&[0, 0, 1, 0x41, 9, 0, 0, 1, 0x65], 5)); // apres la premiere tranche
    }
}
