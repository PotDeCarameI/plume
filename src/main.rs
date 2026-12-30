#![windows_subsystem = "windows"]
/// Diagnostic : definir PLUME_LOG=1 et utiliser --console.
macro_rules! log {
    ($($a:tt)*) => { if crate::verbose() { println!("log {}", format_args!($($a)*)); } };
}
mod audio;
mod draw;
mod encoder;
mod engine;
mod gpu;
mod http;
mod i18n;
mod net;
mod settings;
mod share;
mod sync;
mod ui;
mod update;

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

pub fn verbose() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PLUME_LOG").is_some())
}

fn main() {
    str0m::crypto::from_feature_flags().install_process_default();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--console") {
        console(&args);
    } else {
        ui::run();
    }
}

/// Mode sans fenetre : plume --console [--source N | --titre TEXTE] [--qualite 0-3] [--internet] [--duree S] [--son]
///         [--volume-brut] [--puis TITRE [--rafale]] [--pause]
/// --son : partage aussi le son de l'application a qui appartient la fenetre.
fn console(args: &[String]) {
    let opt = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)?.parse::<usize>().ok());
    let sources = ui::sources();
    for (i, (name, _)) in sources.iter().enumerate() {
        println!("source {i} : {name}");
    }
    let title = args.iter().position(|a| a == "--titre").and_then(|i| args.get(i + 1));
    let chosen = match title {
        Some(t) => sources.iter().find(|s| s.0.starts_with(t.as_str())),
        None => sources.get(opt("--source").unwrap_or(0)),
    };
    let Some((_, src)) = chosen else { return println!("source inconnue") };
    let Some(q) = engine::QUALITIES.get(opt("--qualite").unwrap_or(2)) else { return println!("qualite inconnue") };
    let procs = audio::Processes::snapshot();
    let sound = match src {
        gpu::Source::Window(h) if args.iter().any(|a| a == "--son") => Some(audio::window_pid(*h, &procs)),
        _ => None,
    };
    let share = match share::Share::start(share::Options {
        source: *src,
        sound,
        quality: *q,
        internet: args.iter().any(|a| a == "--internet"),
        cursor: true,
        boost: !args.iter().any(|a| a == "--volume-brut"),
    }) {
        Ok(s) => s,
        Err(e) => return println!("erreur : {e}"),
    };
    println!("lien {}", share.link());
    let end = opt("--duree").map(|s| Instant::now() + Duration::from_secs(s as u64));
    // --puis TITRE : change de source a mi-parcours, comme le bouton de l'interface.
    let then = args.iter().position(|a| a == "--puis").and_then(|i| args.get(i + 1));
    let mut later = then.and_then(|t| sources.iter().find(|s| s.0.starts_with(t.as_str()))).map(|s| s.1);
    // --rafale : et recommence chaque seconde, d'une source a l'autre.
    let burst = args.iter().any(|a| a == "--rafale");
    let mut other = *src;
    let mut half = Instant::now() + Duration::from_secs(if burst { 5 } else { opt("--duree").unwrap_or(20) as u64 / 2 });
    let mut meter = ui::Meter::new();
    while !share.sh.stop.load(Relaxed) && end.is_none_or(|e| Instant::now() < e) {
        std::thread::sleep(Duration::from_secs(1));
        if Instant::now() > half {
            if let Some(s) = later.take() {
                let pid = match s {
                    gpu::Source::Window(h) if sound.is_some() => Some(audio::window_pid(h, &procs)),
                    _ => None,
                };
                share.sh.switch(s, pid);
                if burst {
                    later = Some(std::mem::replace(&mut other, s));
                    half = Instant::now();
                }
            }
        }
        // --pause : fige le partage quatre secondes a mi-parcours.
        if args.iter().any(|a| a == "--pause") {
            let on = (half..half + Duration::from_secs(4)).contains(&Instant::now());
            if share.sh.paused.swap(on, Relaxed) != on {
                share.sh.engine_wake.set();
            }
        }
        let m = meter.read(&share.sh);
        println!(
            "spectateurs={} ips={:.0} kbps={:.0} cible={} cpu={:.2}% ram={:.1}Mo {} {}",
            share.sh.viewers.load(Relaxed), m.fps, m.kbps, share.sh.target_kbps.load(Relaxed), m.cpu, m.ram_mb,
            share.sh.info.lock().unwrap(), share.sh.internet.lock().unwrap()
        );
    }
    let error = share.sh.error.lock().unwrap().take();
    println!("{}", share.sh.sound_error.lock().unwrap());
    if let Some(e) = error {
        println!("erreur : {e}");
    }
}
