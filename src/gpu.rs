//! Capture (Windows Graphics Capture) et conversion BGRA -> NV12 par le processeur video du GPU.
//! Aucun pixel ne passe par la memoire centrale.
use crate::sync::Event;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows::core::{factory, Interface, Result};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Monitor(isize),
    Window(isize),
}

pub fn create_device(adapter: &IDXGIAdapter1) -> Result<ID3D11Device> {
    let mut dev = None;
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            None,
        )?;
        let dev: ID3D11Device = dev.unwrap();
        // Le peripherique est partage avec l'encodeur, qui a ses propres threads.
        let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let _ = dev.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7);
        Ok(dev)
    }
}

pub fn capture_item(src: Source) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe {
        match src {
            Source::Monitor(h) => interop.CreateForMonitor(HMONITOR(h as _)),
            Source::Window(h) => interop.CreateForWindow(HWND(h as _)),
        }
    }
}

pub struct Capture {
    winrt_dev: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    pub closed: Arc<AtomicBool>,
}

const POOL: i32 = 3;
const BGRA: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

impl Capture {
    pub fn new(dev: &ID3D11Device, item: &GraphicsCaptureItem, arrived: Arc<Event>, fps: u32, cursor: bool) -> Result<Self> {
        let winrt_dev: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dev.cast::<IDXGIDevice>()?)? }.cast()?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt_dev, BGRA, POOL, size)?;
        let ev = arrived.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            ev.set();
            Ok(())
        }))?;
        let closed = Arc::new(AtomicBool::new(false));
        let c = closed.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            c.store(true, Ordering::Relaxed);
            arrived.set();
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(item)?;
        // Confort, absent des Windows 10 anciens : on ignore l'echec.
        let _ = session.SetIsBorderRequired(false);
        if !cursor {
            let _ = session.SetIsCursorCaptureEnabled(false);
        }
        let me = Self { winrt_dev, pool, session, size, closed };
        me.set_fps(fps);
        me.session.StartCapture()?;
        Ok(me)
    }

    /// Demande au compositeur de ne pas livrer plus d'images que necessaire (Windows 11 24H2+).
    pub fn set_fps(&self, fps: u32) {
        // Un peu sous la periode, sinon un ecran 60 Hz tombe a 30 images/s par battement.
        let _ = self.session.SetMinUpdateInterval(Duration::from_micros(900_000 / fps as u64).into());
    }

    /// Image la plus recente ; les intermediaires sont rendues tout de suite.
    pub fn latest(&mut self) -> Option<Direct3D11CaptureFrame> {
        let mut last = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            last = Some(f);
        }
        let f = last?;
        if let Ok(s) = f.ContentSize() {
            if s != self.size && s.Width > 0 && s.Height > 0 {
                // Fenetre redimensionnee : l'image suivante arrivera a la bonne taille.
                self.size = s;
                drop(f);
                let _ = self.pool.Recreate(&self.winrt_dev, BGRA, POOL, s);
                return None;
            }
        }
        Some(f)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Processor {
    src: (u32, u32),
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    outs: Vec<ID3D11VideoProcessorOutputView>,
    /// Vues des textures de capture, qui tournent en boucle : inutile d'en recreer a chaque image.
    views: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
}

pub struct Converter {
    vdev: ID3D11VideoDevice,
    ctx: ID3D11VideoContext,
    out: (u32, u32),
    ring: Vec<ID3D11Texture2D>,
    next: usize,
    proc: Option<Processor>,
}

impl Converter {
    pub fn new(dev: &ID3D11Device, w: u32, h: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            ..Default::default()
        };
        let mut ring = Vec::new();
        for _ in 0..4 {
            let mut t = None;
            unsafe { dev.CreateTexture2D(&desc, None, Some(&mut t))? };
            ring.push(t.unwrap());
        }
        let ctx = unsafe { dev.GetImmediateContext()? }.cast()?;
        Ok(Self { vdev: dev.cast()?, ctx, out: (w, h), ring, next: 0, proc: None })
    }

    fn processor(&self, src: (u32, u32)) -> Result<Processor> {
        let (w, h) = self.out;
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: src.0,
            InputHeight: src.1,
            OutputFrameRate: rate,
            OutputWidth: w,
            OutputHeight: h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        unsafe {
            let en = self.vdev.CreateVideoProcessorEnumerator(&desc)?;
            let vp = self.vdev.CreateVideoProcessor(&en, 0)?;
            let ctx = &self.ctx;
            ctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // Pas de "retouches" automatiques du pilote : inutile et couteux.
            ctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            if let Ok(c1) = ctx.cast::<ID3D11VideoContext1>() {
                c1.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                c1.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            }
            // Proportions conservees, bandes noires si la fenetre change de forme.
            let (fw, fh) = fit(src, self.out);
            let (x, y) = (((w - fw) / 2) as i32, ((h - fh) / 2) as i32);
            let dst = RECT { left: x, top: y, right: x + fw as i32, bottom: y + fh as i32 };
            ctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dst));
            let mut outs = Vec::new();
            for t in &self.ring {
                let d = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut v = None;
                self.vdev.CreateVideoProcessorOutputView(t, &en, &d, Some(&mut v))?;
                outs.push(v.unwrap());
            }
            Ok(Processor { src, en, vp, outs, views: Vec::new() })
        }
    }

    pub fn convert(&mut self, frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D> {
        let tex: ID3D11Texture2D =
            unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut d) };
        if self.proc.as_ref().map(|p| p.src) != Some((d.Width, d.Height)) {
            self.proc = Some(self.processor((d.Width, d.Height))?);
        }
        let p = self.proc.as_mut().unwrap();
        let i = self.next;
        self.next = (i + 1) % self.ring.len();
        unsafe {
            let mut view = p.views.iter().find(|v| v.0 == tex).map(|v| v.1.clone());
            if view.is_none() {
                let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                self.vdev.CreateVideoProcessorInputView(&tex, &p.en, &vd, Some(&mut view))?;
                if p.views.len() >= 2 * POOL as usize {
                    p.views.clear();
                }
                p.views.extend(view.clone().map(|v| (tex.clone(), v)));
            }
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(view),
                ..Default::default()
            };
            let r = self.ctx.VideoProcessorBlt(&p.vp, &p.outs[i], 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r?;
        }
        Ok(self.ring[i].clone())
    }
}

/// Plus grande taille paire tenant dans `max` avec les proportions de `src`, sans agrandir.
pub fn fit(src: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (src.0.max(1) as f64, src.1.max(1) as f64);
    let k = (max.0 as f64 / w).min(max.1 as f64 / h).min(1.0);
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    (even(w * k), even(h * k))
}

#[cfg(test)]
mod tests {
    use super::fit;
    #[test]
    fn fit_conserve_les_proportions() {
        assert_eq!(fit((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((1600, 900), (1920, 1080)), (1600, 900));
        assert_eq!(fit((3440, 1440), (1920, 1080)), (1920, 804));
        assert_eq!(fit((1, 1), (1920, 1080)), (2, 2));
    }
}
