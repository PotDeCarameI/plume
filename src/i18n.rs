//! Francais et anglais. La langue suit Windows, sauf choix explicite dans les reglages.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn english() -> bool {
    ENGLISH.load(Relaxed)
}

pub fn set_english(on: bool) {
    ENGLISH.store(on, Relaxed);
}

/// Windows est-il dans une autre langue que le francais ?
pub fn system_is_english() -> bool {
    windows_core::link!("kernel32.dll" "system" fn GetUserDefaultUILanguage() -> u16);
    const FRENCH: u16 = 0x0c;
    unsafe { GetUserDefaultUILanguage() & 0x3ff != FRENCH }
}

pub fn tr<'a>(fr: &'a str, en: &'a str) -> &'a str {
    if english() { en } else { fr }
}

/// Nombre a une decimale, avec la virgule en francais.
pub fn decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    if english() { s } else { s.replace('.', ",") }
}
