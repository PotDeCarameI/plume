//! Boucle capture -> encodage. Dort completement quand personne ne regarde.
use crate::encoder::Encoder;
use crate::gpu::{self, fit, Capture, Converter, Source};
use crate::i18n::tr;
use crate::net::{Frame, Media};
use crate::share::Shared;
use crate::sync::{wait_any, Event, Timer};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, GraphicsCaptureItem};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[derive(Clone, Copy)]
pub struct Quality {
    fr: &'static str,
    en: &'static str,
    pub max: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
}

impl Quality {
    pub fn label(&self) -> &'static str {
        tr(self.fr, self.en)
    }
}

pub const QUALITIES: [Quality; 4] = [
    Quality { fr: "Économe : 720p, 30 images/s", en: "Light: 720p, 30 fps", max: (1280, 720), fps: 30, kbps: 3000 },
    Quality { fr: "Équilibré : 1080p, 30 images/s", en: "Balanced: 1080p, 30 fps", max: (1920, 1080), fps: 30, kbps: 5000 },
    Quality { fr: "Fluide : 1080p, 60 images/s", en: "Smooth: 1080p, 60 fps", max: (1920, 1080), fps: 60, kbps: 8000 },
    Quality { fr: "Maximum : 1440p, 60 images/s", en: "Maximum: 1440p, 60 fps", max: (2560, 1440), fps: 60, kbps: 14000 },
];

/// Reseau faible : mieux vaut moins d'images nettes que beaucoup d'images baveuses.
/// L'hysteresis evite d'osciller autour d'un seuil.
/// `calm` : le debit suffit deja depuis un moment, inutile d'exiger une marge.
fn adapt_fps(current: u32, q: &Quality, kbps: u32, calm: bool) -> u32 {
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
        level(if calm { pct } else { pct * 100 / 125 }).max(current)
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

pub fn run(q: Quality, sh: Arc<Shared>, tx: Sender<Media>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
    }
    crate::sync::boost();
    // Une seule horloge pour tout le partage : changer de source ne fait pas reculer le temps.
    let base = Instant::now();
    let mut next = None;
    while !sh.stop.load(Relaxed) {
        if sh.viewers.load(Relaxed) == 0 {
            wait_any(&[sh.engine_wake.0]); // aucun spectateur : 0 % CPU, 0 % GPU
            continue;
        }
        match stream(base, next.take(), &q, &sh, &tx) {
            Ok(n) => next = n,
            Err(e) => {
                sh.fail(format!("{}{}", tr("Capture ou encodage interrompu : ", "Capture or encoding stopped: "), e.message()));
                break;
            }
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

/// Demonte une session a part : le pilote peut y passer plusieurs secondes, et ni la source
/// suivante ni le bouton "Arreter" n'ont a l'attendre.
fn retire<T: 'static>(old: T) {
    struct Old<T>(T);
    // Objets COM et D3D11 utilisables depuis tout thread (MTA), et que plus personne d'autre n'utilise.
    unsafe impl<T> Send for Old<T> {}
    let old = Old(old);
    std::thread::spawn(move || unsafe {
        let old = old;
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
        drop(old);
        let _ = MFShutdown();
        CoUninitialize();
    });
}

/// Source ouverte, et le numero du changement auquel elle repond.
type Opened = (u32, GraphicsCaptureItem);

/// Ouvre la source voulue a part : Windows y passe parfois plusieurs secondes,
/// pendant lesquelles l'ancienne image doit continuer.
fn prepare(sh: &Arc<Shared>) -> Receiver<Result<GraphicsCaptureItem>> {
    let (tx, rx) = channel();
    let (src, sh): (Source, _) = (*sh.source.lock().unwrap(), sh.clone());
    std::thread::spawn(move || {
        let _ = tx.send(gpu::capture_item(src));
        sh.engine_wake.set();
    });
    rx
}

/// Une session de diffusion : du premier spectateur arrive au dernier parti,
/// ou jusqu'a ce qu'une nouvelle source soit prete ; elle est alors rendue.
fn stream(base: Instant, opened: Option<Opened>, q: &Quality, sh: &Arc<Shared>, tx: &Sender<Media>) -> Result<Option<Opened>> {
    let t0 = Instant::now();
    log!("debut {:?}", base.elapsed());
    let (epoch, item) = match opened.filter(|o| o.0 == sh.epoch.load(Relaxed)) {
        Some(o) => o,
        None => {
            let epoch = sh.epoch.load(Relaxed);
            let src: Source = *sh.source.lock().unwrap();
            (epoch, gpu::capture_item(src)?)
        }
    };
    let mut pending: Option<(u32, Receiver<Result<GraphicsCaptureItem>>)> = None;
    let s = item.Size()?;
    let size = fit((s.Width.max(2) as u32, s.Height.max(2) as u32), q.max);
    let signal = Arc::new(Event::new()?);
    let timer = Timer::new()?;

    let mut kbps = sh.target_kbps.load(Relaxed).min(q.kbps);
    let mut fps = adapt_fps(q.fps, q, kbps, false);
    log!("source prete {:?}", t0.elapsed());
    let (dev, mut enc) = open(size, q, kbps, &signal)?;
    log!("encodeur pret {:?}", t0.elapsed());
    let mut conv = Converter::new(&dev, size.0, size.1)?;
    let mut cap = Capture::new(&dev, &item, signal.clone(), fps, sh.cursor.load(Relaxed))?;
    log!("capture prete {:?}", t0.elapsed());
    *sh.info.lock().unwrap() = format!("{}×{}, {}", size.0, size.1, enc.name);

    let begin = Instant::now();
    let mut held: Option<Direct3D11CaptureFrame> = None;
    let mut last: Option<ID3D11Texture2D> = None;
    let mut last_at = begin - Duration::from_secs(1);
    let mut last_key = last_at;
    let mut next_due = begin;
    let mut idle = 0u32;
    // Le budget par image de l'encodeur suppose q.fps : a cadence reduite, on le compense.
    let enc_rate = |kbps: u32, fps: u32| kbps * q.fps / fps;
    let mut applied = kbps;
    let mut backlog = Backlog { bits: 0.0, at: begin };

    let mut opened = None;
    let (mut tight, mut patience) = (begin, Duration::from_secs(3));
    while !sh.stop.load(Relaxed) && sh.viewers.load(Relaxed) > 0 {
        let want = sh.epoch.load(Relaxed);
        if want != pending.as_ref().map_or(epoch, |p| p.0) {
            pending = Some((want, prepare(sh)));
        }
        if let Some(item) = pending.as_ref().and_then(|p| p.1.try_recv().ok()) {
            opened = Some((want, item?));
            break;
        }
        if pending.is_none() && cap.closed.load(Relaxed) {
            sh.fail(tr("La fenêtre partagée a été fermée.", "The shared window was closed.").into());
            break;
        }
        backlog.drain(Instant::now(), kbps);
        enc.drain(|data, t, _key| {
            backlog.bits += data.len() as f64 * 8.0;
            sh.frames.fetch_add(1, Relaxed);
            sh.bytes.fetch_add(data.len() as u64, Relaxed);
            let _ = tx.send(Media::Image(Frame {
                at: base + Duration::from_nanos(t.max(0) as u64 * 100),
                t90: t.max(0) as u64 * 9 / 1000,
                data,
            }));
            sh.net_wake.set();
        })?;

        kbps = sh.target_kbps.load(Relaxed).min(q.kbps);
        // L'estimation du debit plafonne quand on envoie peu : a cadence reduite, elle peut ne jamais
        // atteindre la marge. Si le debit suffit pendant 3 s, on remonte quand meme ;
        // apres un echec, on attend bien plus avant de reessayer.
        if adapt_fps(fps, q, kbps, true) <= fps {
            tight = Instant::now();
        }
        let f = adapt_fps(fps, q, kbps, tight.elapsed() > patience);
        let rate = enc_rate(kbps, f);
        if f < fps {
            patience = (patience * 5).min(Duration::from_secs(120));
        }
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
        // En pause, l'image reste figee ; la plus recente attend la reprise.
        let fresh = held.is_some() && !sh.paused.load(Relaxed);
        let due_new = fresh && now + period / 8 >= next_due;
        let due_old = last.is_some() && (key || now >= last_at + refine);

        let clear = backlog.wait(kbps);
        if enc.ready() && clear.is_zero() && (due_new || (!fresh && due_old)) {
            let tex = if let Some(f) = held.take_if(|_| fresh) {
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
            if fresh {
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
    log!("sortie {:?}", base.elapsed());
    retire((held, last, cap, conv, enc));
    Ok(opened)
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
        assert_eq!(adapt_fps(60, q, 8000, false), 60);
        assert_eq!(adapt_fps(60, q, 3000, false), 30);
        assert_eq!(adapt_fps(30, q, 3700, false), 30); // juste au-dessus du seuil : on patiente
        assert_eq!(adapt_fps(30, q, 3700, true), 60); // debit suffisant depuis un moment
        assert_eq!(adapt_fps(30, q, 3000, true), 30);
        assert_eq!(adapt_fps(30, q, 5000, false), 60);
        assert_eq!(adapt_fps(60, q, 500, false), 15);
    }
}
