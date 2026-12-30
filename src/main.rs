#![windows_subsystem = "windows"]
/// Diagnostic : definir PLUME_LOG=1 et utiliser --console.
macro_rules! log {
    ($($a:tt)*) => { if crate::verbose() { println!("log {}", format_args!($($a)*)); } };
}
mod audio;
mod encoder;
mod engine;
mod gpu;
mod http;
mod net;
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
    let share = match share::Share::start(*src, *q, args.iter().any(|a| a == "--internet"), sound) {
        Ok(s) => s,
        Err(e) => return println!("erreur : {e}"),
    };
    println!("lien {}", share.link());
    let end = opt("--duree").map(|s| Instant::now() + Duration::from_secs(s as u64));
    let mut meter = ui::Meter::new();
    while !share.sh.stop.load(Relaxed) && end.is_none_or(|e| Instant::now() < e) {
        std::thread::sleep(Duration::from_secs(1));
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
