//! Boucle capture -> encodage. Dort completement quand personne ne regarde.
use crate::encoder::Encoder;
use crate::gpu::{self, fit, Capture, Converter, Source};
use crate::net::{Frame, Media};
use crate::share::Shared;
use crate::sync::{wait_any, Event, Timer};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Clone, Copy)]
pub struct Quality {
    pub label: &'static str,
    pub max: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
}

pub const QUALITIES: [Quality; 4] = [
    Quality { label: "Économe : 720p, 30 images/s", max: (1280, 720), fps: 30, kbps: 3000 },
    Quality { label: "Équilibré : 1080p, 30 images/s", max: (1920, 1080), fps: 30, kbps: 5000 },
    Quality { label: "Fluide : 1080p, 60 images/s", max: (1920, 1080), fps: 60, kbps: 8000 },
    Quality { label: "Maximum : 1440p, 60 images/s", max: (2560, 1440), fps: 60, kbps: 14000 },
];

/// Reseau faible : mieux vaut moins d'images nettes que beaucoup d'images baveuses.
/// L'hysteresis evite d'osciller autour d'un seuil.
fn adapt_fps(current: u32, q: &Quality, kbps: u32) -> u32 {
    let pct = kbps * 100 / q.kbps;
    let level = |p: u32| {
        if p >= 45 {
            q.fps
        } else if p >= 18 {
            q.fps / 2
        } else {
            (q.fps / 4).max(10)
        }
    };
    let wanted = level(pct);
    if wanted > current {
        level(pct * 100 / 125).max(current)
    } else {
        wanted
    }
}

/// Une image cle est lourde : ecart minimal entre deux, meme si les spectateurs insistent.
const KEY_GAP: Duration = Duration::from_millis(400);

/// File d'envoi estimee. L'encodeur depasse parfois sa consigne : plutot que d'empiler
/// du retard, on saute des images jusqu'a ce que le reseau ait absorbe la dette.
struct Backlog {
    bits: f64,
    at: Instant,
}
impl Backlog {
    const MAX: f64 = 0.06; // secondes

    fn drain(&mut self, now: Instant, kbps: u32) {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.bits = (self.bits - dt * kbps as f64 * 1000.0).max(0.0);
        self.at = now;
    }
    /// Temps a attendre avant de pouvoir encoder l'image suivante.
    fn wait(&self, kbps: u32) -> Duration {
        Duration::from_secs_f64((self.bits / (kbps as f64 * 1000.0) - Self::MAX).max(0.0))
    }
}

pub fn run(src: Source, q: Quality, sh: Arc<Shared>, tx: Sender<Media>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
    }
    crate::sync::boost();
    while !sh.stop.load(Relaxed) {
        if sh.viewers.load(Relaxed) == 0 {
            wait_any(&[sh.engine_wake.0]); // aucun spectateur : 0 % CPU, 0 % GPU
            continue;
        }
        if let Err(e) = stream(src, &q, &sh, &tx) {
            sh.fail(format!("Capture ou encodage interrompu : {}", e.message()));
            break;
        }
    }
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}

fn open(size: (u32, u32), q: &Quality, kbps: u32, signal: &Arc<Event>) -> Result<(ID3D11Device, Encoder)> {
    let mut err = windows::core::Error::from(DXGI_ERROR_NOT_FOUND);
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(a) = factory.EnumAdapters1(i) {
            i += 1;
            let t = Instant::now();
            let r = gpu::create_device(&a)
                .and_then(|d| Ok((d.clone(), Encoder::new(&a, &d, size, q.fps, kbps, signal.clone())?)));
            log!("carte {} : {:?} en {:?}", i - 1, r.as_ref().map(|x| &x.1.name), t.elapsed());
            match r {
                Ok(ok) => return Ok(ok),
                Err(e) => err = e,
            }
        }
    }
    Err(err)
}

/// Une session de diffusion : du premier spectateur arrive au dernier parti.
fn stream(src: Source, q: &Quality, sh: &Shared, tx: &Sender<Media>) -> Result<()> {
    let t0 = Instant::now();
    let item = gpu::capture_item(src)?;
    let s = item.Size()?;
    let size = fit((s.Width.max(2) as u32, s.Height.max(2) as u32), q.max);
    let signal = Arc::new(Event::new()?);
    let timer = Timer::new()?;

    let mut kbps = sh.target_kbps.load(Relaxed).min(q.kbps);
    let mut fps = adapt_fps(q.fps, q, kbps);
    log!("source prete {:?}", t0.elapsed());
    let (dev, mut enc) = open(size, q, kbps, &signal)?;
    log!("encodeur pret {:?}", t0.elapsed());
    let mut conv = Converter::new(&dev, size.0, size.1)?;
    let mut cap = Capture::new(&dev, &item, signal.clone(), fps)?;
    log!("capture prete {:?}", t0.elapsed());
    *sh.info.lock().unwrap() = format!("{}×{}, {}", size.0, size.1, enc.name);

    let base = Instant::now();
    let mut held: Option<Direct3D11CaptureFrame> = None;
    let mut last: Option<ID3D11Texture2D> = None;
    let mut last_at = base - Duration::from_secs(1);
    let mut last_key = last_at;
    let mut next_due = base;
    let mut idle = 0u32;
    // Le budget par image de l'encodeur suppose q.fps : a cadence reduite, on le compense.
    let enc_rate = |kbps: u32, fps: u32| kbps * q.fps / fps;
    let mut applied = kbps;
    let mut backlog = Backlog { bits: 0.0, at: base };

    while !sh.stop.load(Relaxed) && sh.viewers.load(Relaxed) > 0 {
        if cap.closed.load(Relaxed) {
            sh.fail("La fenêtre partagée a été fermée.".into());
            return Ok(());
        }
        backlog.drain(Instant::now(), kbps);
        enc.drain(|data, t, _key| {
            backlog.bits += data.len() as f64 * 8.0;
            sh.frames.fetch_add(1, Relaxed);
            sh.bytes.fetch_add(data.len() as u64, Relaxed);
            let _ = tx.send(Media::Image(Frame {
                at: base + Duration::from_nanos(t.max(0) as u64 * 100),
                t90: t.max(0) as u64 * 9 / 1000,
                data: data.into(),
            }));
            sh.net_wake.set();
        })?;

        kbps = sh.target_kbps.load(Relaxed).min(q.kbps);
        let f = adapt_fps(fps, q, kbps);
        let rate = enc_rate(kbps, f);
        if f != fps {
            fps = f;
            cap.set_fps(fps);
        }
        if rate.abs_diff(applied) * 100 > applied * 7 {
            enc.set_bitrate(rate);
            applied = rate;
        }

        if let Some(f) = cap.latest() {
            held = Some(f);
        }
        let period = Duration::from_micros(1_000_000 / fps as u64);
        let now = Instant::now();
        let key = sh.keyframe.load(Relaxed) && now >= last_key + KEY_GAP;
        // Ecran fige : quelques passes pour affiner la nettete, puis un battement par seconde
        // (permet aussi de rattraper un paquet perdu).
        let refine = if idle < 6 { Duration::from_millis(80) } else { Duration::from_secs(1) };
        let due_new = held.is_some() && now + period / 8 >= next_due;
        let due_old = last.is_some() && (key || now >= last_at + refine);

        let clear = backlog.wait(kbps);
        if enc.ready() && clear.is_zero() && (due_new || (held.is_none() && due_old)) {
            let tex = if let Some(f) = held.take() {
                idle = 0;
                let t = conv.convert(&f)?;
                let _ = f.Close();
                next_due = (next_due + period).max(now);
                t
            } else {
                idle += 1;
                last.clone().unwrap()
            };
            let force = key || last.is_none();
            if force {
                sh.keyframe.store(false, Relaxed);
                last_key = now;
            }
            let t = (now - base).as_nanos() as i64 / 100;
            enc.submit(&tex, t, 10_000_000 / fps as i64, force)?;
            last = Some(tex);
            last_at = now;
            continue;
        }

        let mut until = now + Duration::from_secs(1);
        if enc.ready() {
            if held.is_some() {
                until = until.min(next_due);
            } else if last.is_some() {
                until = until.min(last_at + refine);
                if sh.keyframe.load(Relaxed) {
                    until = until.min(last_key + KEY_GAP);
                }
            }
        }
        until = until.max(now + clear);
        timer.arm(until.saturating_duration_since(now));
        wait_any(&[signal.0, sh.engine_wake.0, timer.0]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn la_dette_retarde_puis_s_efface() {
        let t = Instant::now();
        let mut b = Backlog { bits: 200_000.0, at: t }; // 200 ms a 1 Mbit/s
        assert!((b.wait(1000).as_millis() as i64 - 140).abs() <= 1);
        b.drain(t + Duration::from_millis(150), 1000);
        assert!(b.wait(1000).is_zero());
    }
    #[test]
    fn la_cadence_suit_le_debit_sans_osciller() {
        let q = &QUALITIES[2];
        assert_eq!(adapt_fps(60, q, 8000), 60);
        assert_eq!(adapt_fps(60, q, 3000), 30);
        assert_eq!(adapt_fps(30, q, 3700), 30); // juste au-dessus du seuil : on patiente
        assert_eq!(adapt_fps(30, q, 5000), 60);
        assert_eq!(adapt_fps(60, q, 500), 15);
    }
}
