//! Son d'une seule application (WASAPI "process loopback", Windows 10 2004+), encode en Opus.
//! On n'ecoute que l'arbre de processus choisi : Discord et le reste du PC n'y entrent jamais.
use crate::i18n::tr;
use crate::net::{Media, Sound};
use crate::share::Shared;
use crate::sync::{wait_any, Event, Timer};
use opusic_sys as opus;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{implement, Error, Interface, Ref, Result, HRESULT};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HWND, LPARAM};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetWindowThreadProcessId};

pub const KBPS: u32 = 96;
const RATE: u32 = 48_000;
const FRAME: usize = 960; // 20 ms

// ---------- Choix de l'application ----------

/// Photo des processus : pid -> (parent, nom de l'exe).
pub struct Processes(HashMap<u32, (u32, String)>);

impl Processes {
    pub fn snapshot() -> Self {
        let mut m = HashMap::new();
        unsafe {
            if let Ok(h) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
                let mut ok = Process32FirstW(h, &mut e).is_ok();
                while ok {
                    let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
                    m.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                    ok = Process32NextW(h, &mut e).is_ok();
                }
                let _ = CloseHandle(h);
            }
        }
        Self(m)
    }

    /// Processus principal de l'application : le son sort souvent d'un processus enfant.
    pub fn root(&self, mut pid: u32) -> u32 {
        for _ in 0..16 {
            let Some((parent, name)) = self.0.get(&pid) else { break };
            match self.0.get(parent) {
                Some((_, n)) if n.eq_ignore_ascii_case(name) && *parent != pid => pid = *parent,
                _ => break,
            }
        }
        pid
    }

    pub fn name(&self, pid: u32) -> String {
        let exe = self.0.get(&pid).map_or("", |x| x.1.as_str());
        pretty(exe)
    }
}

/// "chrome.exe" -> "Chrome (tous ses onglets)"
fn pretty(exe: &str) -> String {
    let stem = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    let low = stem.to_lowercase();
    let name = match low.as_str() {
        "msedge" => "Edge".to_string(),
        _ => stem.chars().take(1).flat_map(char::to_uppercase).chain(stem.chars().skip(1)).collect(),
    };
    // Windows ne sait pas separer les onglets : ils partagent le meme processus audio.
    match low.as_str() {
        "chrome" | "msedge" | "firefox" | "brave" | "opera" | "vivaldi" => format!("{name} {}", tr("(tous ses onglets)", "(all its tabs)")),
        _ => name,
    }
}

/// Processus d'une fenetre, y compris les applis du Store hebergees par ApplicationFrameHost.
pub fn window_pid(h: isize, procs: &Processes) -> u32 {
    unsafe extern "system" fn other(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let p = &mut *(l.0 as *mut (u32, u32));
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != p.0 {
            p.1 = pid;
        }
        (p.1 == 0).into()
    }
    let mut p = (0, 0);
    unsafe {
        GetWindowThreadProcessId(HWND(h as _), Some(&mut p.0));
        let host = procs.0.get(&p.0).is_some_and(|x| x.1.eq_ignore_ascii_case("ApplicationFrameHost.exe"));
        if host {
            let _ = EnumChildWindows(Some(HWND(h as _)), Some(other), LPARAM(&mut p as *mut _ as isize));
        }
    }
    procs.root(if p.1 != 0 { p.1 } else { p.0 })
}

/// Applications qui ont une session sonore ouverte, sur n'importe quelle sortie.
pub fn sessions(procs: &Processes) -> Vec<u32> {
    let mut v = Vec::new();
    let mut scan = || -> Result<()> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devs = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..devs.GetCount()? {
                let Ok(m) = devs.Item(i)?.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                let list = m.GetSessionEnumerator()?;
                for j in 0..list.GetCount()? {
                    let Ok(s) = list.GetSession(j).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                    let pid = procs.root(s.GetProcessId().unwrap_or(0));
                    if pid != 0 && pid != std::process::id() && procs.0.contains_key(&pid) && !v.contains(&pid) {
                        v.push(pid);
                    }
                }
            }
        }
        Ok(())
    };
    let _ = scan();
    v
}

// ---------- Capture ----------

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(Arc<Event>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        self.0.set();
        Ok(())
    }
}

fn open(pid: u32, ready: &Event) -> Result<(IAudioClient, IAudioCaptureClient)> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        // ManuallyDrop : le bloc pointe sur la pile, Windows ne doit pas le liberer.
        let mut prop = ManuallyDrop::new(PROPVARIANT::default());
        let inner = &mut *prop.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: std::mem::size_of_val(&params) as u32,
            pBlobData: &mut params as *mut _ as *mut u8,
        };
        let done = Arc::new(Event::new()?);
        let handler: IActivateAudioInterfaceCompletionHandler = Done(done.clone()).into();
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop as *const _),
            &handler,
        )?;
        wait_any(&[done.0]);
        let (mut hr, mut unk) = (HRESULT(0), None);
        op.GetActivateResult(&mut hr, &mut unk)?;
        hr.ok()?;
        let client: IAudioClient = unk.ok_or_else(|| Error::from(E_FAIL))?.cast()?;
        let format = WAVEFORMATEX {
            wFormatTag: 3, // flottant
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            200_000,
            0,
            &format,
            None,
        )?;
        client.SetEventHandle(ready.0)?;
        let cap = client.GetService()?;
        client.Start()?;
        Ok((client, cap))
    }
}

struct Opus(*mut opus::OpusEncoder);
impl Opus {
    fn new() -> Option<Self> {
        unsafe {
            let mut err = 0;
            let e = opus::opus_encoder_create(RATE as i32, 2, opus::OPUS_APPLICATION_AUDIO, &mut err);
            if e.is_null() || err != 0 {
                return None;
            }
            opus::opus_encoder_ctl(e, opus::OPUS_SET_BITRATE_REQUEST, (KBPS * 1000) as i32);
            // 5 sur 10 : inaudible a ce debit, deux fois moins de CPU.
            opus::opus_encoder_ctl(e, opus::OPUS_SET_COMPLEXITY_REQUEST, 5i32);
            Some(Self(e))
        }
    }
    fn encode(&mut self, pcm: &[f32]) -> Option<Vec<u8>> {
        assert_eq!(pcm.len(), FRAME * 2);
        let mut out = vec![0u8; 1275];
        let n = unsafe { opus::opus_encode_float(self.0, pcm.as_ptr(), FRAME as i32, out.as_mut_ptr(), out.len() as i32) };
        (n > 0).then(|| {
            out.truncate(n as usize);
            out
        })
    }
}
impl Drop for Opus {
    fn drop(&mut self) {
        unsafe { opus::opus_encoder_destroy(self.0) }
    }
}

/// Volume automatique : remonte les applications trop discretes, sans jamais saturer.
/// Beaucoup de lecteurs sortent bien en dessous du niveau d'un appel vocal.
struct Leveler {
    /// Puissance moyenne recente.
    power: f32,
    gain: f32,
}
impl Leveler {
    const TARGET: f32 = 0.126; // -18 dBFS efficaces
    const MAX: f32 = 8.0; // +18 dB
    const GATE: f32 = 0.001; // -60 dBFS : on n'amplifie pas un silence
    const PEAK: f32 = 0.9;

    fn new() -> Self {
        Self { power: 0.0, gain: 1.0 }
    }

    fn process(&mut self, pcm: &mut [f32]) {
        let power = pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len() as f32;
        let peak = pcm.iter().fold(0f32, |m, x| m.max(x.abs()));
        let from = self.gain;
        if power.sqrt() > Self::GATE {
            // ~2 s de memoire ; la premiere mesure compte tout de suite.
            self.power = if self.power == 0.0 { power } else { self.power + (power - self.power) * 0.01 };
            let want = (Self::TARGET / self.power.sqrt()).clamp(1.0, Self::MAX);
            // Monte de 6 dB/s au plus, descend aussitot.
            self.gain = want.min(self.gain * 1.014);
        }
        if peak * self.gain > Self::PEAK {
            self.gain = (Self::PEAK / peak).max(1.0);
        }
        // Rejoint le nouveau gain en 2 ms, pour ne pas claquer.
        let n = pcm.len() / 2;
        for (i, s) in pcm.chunks_exact_mut(2).enumerate() {
            let k = (i as f32 / (n as f32 / 10.0)).min(1.0);
            let g = from + (self.gain - from) * k;
            for x in s {
                *x = if g > 1.0 { (*x * g).clamp(-0.98, 0.98) } else { *x };
            }
        }
    }
}

/// Decoupe le flux en images de 20 ms horodatees et tait les silences prolonges.
struct Framer {
    pcm: Vec<f32>,
    /// Position (en echantillons) de la prochaine image.
    pos: u64,
    silent: u32,
}
impl Framer {
    fn push(&mut self, data: Option<&[f32]>, frames: usize, now: u64) {
        // L'application s'est tue puis a repris : on recale l'horloge sur le temps reel.
        let expected = self.pos + (self.pcm.len() / 2 + frames) as u64;
        if now.abs_diff(expected) > RATE as u64 / 8 {
            self.pcm.clear();
            self.pos = self.pos.max(now.saturating_sub(frames as u64));
        }
        match data {
            Some(d) => self.pcm.extend_from_slice(d),
            None => self.pcm.resize(self.pcm.len() + frames * 2, 0.0),
        }
    }
    /// Prochaine image a envoyer.
    fn next(&mut self) -> Option<(u64, Vec<f32>)> {
        while self.pcm.len() >= FRAME * 2 {
            let f: Vec<f32> = self.pcm.drain(..FRAME * 2).collect();
            let at = self.pos;
            self.pos += FRAME as u64;
            self.silent = if f.iter().all(|x| x.abs() < 1e-5) { self.silent + 1 } else { 0 };
            // Silence : un paquet toutes les 400 ms suffit au navigateur.
            if self.silent <= 10 || self.silent % 20 == 0 {
                return Some((at, f));
            }
        }
        None
    }
}

pub fn run(sh: Arc<Shared>, tx: Sender<Media>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    crate::sync::boost();
    let base = Instant::now();
    let mut failed = None;
    while !sh.stop.load(Relaxed) {
        let epoch = sh.epoch.load(Relaxed);
        let pid = sh.sound_pid.load(Relaxed);
        if sh.viewers.load(Relaxed) == 0 || pid == 0 || failed == Some(epoch) {
            wait_any(&[sh.audio_wake.0]);
            continue;
        }
        // Le son est un plus : s'il echoue, l'image continue.
        if let Err(e) = stream(base, pid, epoch, &sh, &tx) {
            log!("son : {e}");
            *sh.sound_error.lock().unwrap() = tr(
                "Son indisponible (il faut Windows 10 version 2004 ou plus récent).",
                "Sound unavailable (Windows 10 version 2004 or later required).",
            )
            .into();
            failed = Some(epoch);
        }
    }
    unsafe { CoUninitialize() };
}

fn stream(base: Instant, pid: u32, epoch: u32, sh: &Shared, tx: &Sender<Media>) -> Result<()> {
    let ready = Event::new()?;
    let timer = Timer::new()?;
    let (client, cap) = open(pid, &ready)?;
    let mut enc = Opus::new().ok_or_else(|| Error::from(E_FAIL))?;
    let mut level = Leveler::new();
    let mut fr = Framer { pcm: Vec::with_capacity(FRAME * 4), pos: 0, silent: 0 };
    while !sh.stop.load(Relaxed) && sh.viewers.load(Relaxed) > 0 && sh.epoch.load(Relaxed) == epoch {
        let quiet = sh.muted.load(Relaxed) || sh.paused.load(Relaxed);
        unsafe {
            while cap.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                cap.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                let now = base.elapsed().as_micros() as u64 * RATE as u64 / 1_000_000;
                let mute = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() || quiet;
                let data = (!mute).then(|| std::slice::from_raw_parts(p as *const f32, n as usize * 2));
                fr.push(data, n as usize, now);
                cap.ReleaseBuffer(n)?;
            }
        }
        let mut sent = false;
        while let Some((pos, mut pcm)) = fr.next() {
            if sh.boost.load(Relaxed) {
                level.process(&mut pcm);
            }
            if let Some(data) = enc.encode(&pcm) {
                let at = base + Duration::from_micros(pos * 1_000_000 / RATE as u64);
                let _ = tx.send(Media::Sound(Sound { at, t48: pos, data: data.into() }));
                sent = true;
            }
        }
        if sent {
            sh.net_wake.set();
        }
        timer.arm(Duration::from_secs(1));
        wait_any(&[ready.0, sh.audio_wake.0, timer.0]);
    }
    unsafe {
        let _ = client.Stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remonte_au_processus_principal() {
        let p = |v: &[(u32, u32, &str)]| Processes(v.iter().map(|x| (x.0, (x.1, x.2.to_string()))).collect());
        let t = p(&[(1, 0, "explorer.exe"), (10, 1, "chrome.exe"), (11, 10, "chrome.exe"), (12, 11, "chrome.exe")]);
        assert_eq!(t.root(12), 10);
        assert_eq!(t.root(1), 1);
        assert_eq!(t.root(999), 999);
        assert_eq!(t.name(12), "Chrome (tous ses onglets)");
    }

    #[test]
    fn le_silence_est_presque_gratuit_et_l_horloge_se_recale() {
        let mut f = Framer { pcm: vec![], pos: 0, silent: 0 };
        f.push(None, FRAME * 100, (FRAME * 100) as u64);
        let mut n = 0;
        while f.next().is_some() {
            n += 1;
        }
        assert_eq!(n, 10 + 5);
        assert_eq!(f.pos, (FRAME * 100) as u64);
        // Trou de 10 s sans aucun paquet.
        let later = f.pos + 10 * RATE as u64;
        f.push(Some(&vec![0.5; FRAME * 2]), FRAME, later);
        assert_eq!(f.next().unwrap().0, later - FRAME as u64);
    }

    #[test]
    fn remonte_un_son_faible_sans_saturer_un_son_fort() {
        let tone = |a: f32| -> Vec<f32> { (0..FRAME * 2).map(|i| ((i / 2) as f32 * 0.0576).sin() * a).collect() };
        let peak = |v: &[f32]| v.iter().fold(0f32, |m, x| m.max(x.abs()));
        let mut l = Leveler::new();
        let mut last = 0.0;
        for _ in 0..500 {
            let mut f = tone(0.03);
            l.process(&mut f);
            last = peak(&f);
        }
        assert!(last > 0.16 && last < 0.25, "{last}");
        // Explosion soudaine juste apres un passage calme : jamais au-dela du maximum.
        for _ in 0..5 {
            let mut f = tone(0.95);
            l.process(&mut f);
            assert!(peak(&f) <= 0.981);
        }
        // Un son deja fort n'est pas touche.
        let mut l = Leveler::new();
        let mut f = tone(0.7);
        l.process(&mut f);
        assert_eq!(f, tone(0.7));
        // Un silence n'est pas amplifie.
        let mut f = tone(0.0005);
        l.process(&mut f);
        assert_eq!(f, tone(0.0005));
    }

    #[test]
    fn opus_encode_bien_plus_petit_que_le_pcm() {
        let pcm: Vec<f32> = (0..FRAME * 2).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let n = Opus::new().unwrap().encode(&pcm).unwrap().len();
        assert!(n > 10 && n < 600, "{n}");
    }
}
