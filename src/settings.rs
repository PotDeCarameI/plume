//! Reglages gardes d'un lancement a l'autre, dans %APPDATA%\Plume\reglages.txt.
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// None : la langue de Windows.
    pub english: Option<bool>,
    pub quality: usize,
    pub internet: bool,
    /// Remonte le volume des applications trop discretes.
    pub boost: bool,
    pub cursor: bool,
    /// Previent quand un spectateur arrive.
    pub notify: bool,
    /// La croix range Plume pres de l'horloge au lieu de le quitter.
    pub tray: bool,
    /// L'utilisateur a deja ete prevenu qu'il y reste.
    pub tray_told: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { english: None, quality: 2, internet: false, boost: true, cursor: true, notify: true, tray: true, tray_told: false }
    }
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Plume").join("reglages.txt"))
}

impl Settings {
    pub fn load() -> Self {
        file().and_then(|f| std::fs::read_to_string(f).ok()).map(|s| Self::parse(&s)).unwrap_or_default()
    }

    /// Une ligne illisible ou inconnue est ignoree : on garde la valeur par defaut.
    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            let flag = match v.trim() {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            match (k.trim(), flag) {
                ("anglais", f) => s.english = f,
                ("internet", Some(f)) => s.internet = f,
                ("volume_auto", Some(f)) => s.boost = f,
                ("curseur", Some(f)) => s.cursor = f,
                ("prevenir", Some(f)) => s.notify = f,
                ("horloge", Some(f)) => s.tray = f,
                ("horloge_dit", Some(f)) => s.tray_told = f,
                ("qualite", _) => s.quality = v.trim().parse().ok().filter(|q| *q < 4).unwrap_or(s.quality),
                _ => {}
            }
        }
        s
    }

    fn text(&self) -> String {
        let lang = self.english.map_or("auto".to_string(), |e| (e as u8).to_string());
        format!(
            "anglais={lang}\nqualite={}\ninternet={}\nvolume_auto={}\ncurseur={}\nprevenir={}\nhorloge={}\nhorloge_dit={}\n",
            self.quality, self.internet as u8, self.boost as u8, self.cursor as u8, self.notify as u8, self.tray as u8, self.tray_told as u8
        )
    }

    pub fn save(&self) {
        if let Some(f) = file() {
            let _ = std::fs::create_dir_all(f.parent().unwrap());
            let _ = std::fs::write(f, self.text());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aller_retour_et_valeurs_abimees() {
        let s = Settings { english: Some(true), quality: 0, internet: true, boost: false, cursor: false, notify: false, tray: false, tray_told: true };
        assert_eq!(Settings::parse(&s.text()), s);
        assert_eq!(Settings::parse(&Settings::default().text()), Settings::default());
        assert_eq!(Settings::parse("qualite=99\ninternet=oui\nn'importe quoi"), Settings::default());
    }
}
