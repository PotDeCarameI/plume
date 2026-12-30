//! Fenetre Win32 native, dessinee avec GDI+ (inclus dans Windows) : pas de webview, quelques Mo de RAM.
use crate::audio::{self, Processes};
use crate::draw::*;
use crate::engine::QUALITIES;
use crate::gpu::Source;
use crate::i18n::{self, decimal, tr};
use crate::settings::Settings;
use crate::share::{Options, Share, Shared};
use crate::update;
use std::cell::RefCell;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;
use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------- Mesures ----------

pub struct Meter {
    at: Instant,
    frames: u64,
    bytes: u64,
    cpu: u64,
}
#[derive(Default)]
pub struct Reading {
    pub fps: f64,
    pub kbps: f64,
    pub cpu: f64,
    pub ram_mb: f64,
}

fn cpu_100ns() -> u64 {
    let (mut a, mut b, mut k, mut u) = Default::default();
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u);
    }
    let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    v(k) + v(u)
}

impl Meter {
    pub fn new() -> Self {
        Self { at: Instant::now(), frames: 0, bytes: 0, cpu: cpu_100ns() }
    }
    /// CPU en % de la machine entiere, comme le Gestionnaire des taches.
    pub fn read(&mut self, sh: &Shared) -> Reading {
        let dt = self.at.elapsed().as_secs_f64().max(0.001);
        let (f, b, c) = (sh.frames.load(Relaxed), sh.bytes.load(Relaxed), cpu_100ns());
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        unsafe {
            let n = std::mem::size_of_val(&m) as u32;
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m as *mut _ as _, n);
        }
        let r = Reading {
            fps: (f - self.frames) as f64 / dt,
            kbps: (b - self.bytes) as f64 * 8.0 / 1000.0 / dt,
            cpu: (c - self.cpu) as f64 / 1e7 / dt / cores * 100.0,
            ram_mb: m.PrivateUsage as f64 / 1048576.0,
        };
        *self = Self { at: Instant::now(), frames: f, bytes: b, cpu: c };
        r
    }
}

// ---------- Ecrans et fenetres ----------

pub fn sources() -> Vec<(String, Source)> {
    unsafe extern "system" fn mon(h: HMONITOR, _: HDC, r: *mut RECT, l: LPARAM) -> BOOL {
        let v = &mut *(l.0 as *mut Vec<(String, Source)>);
        let r = &*r;
        let name = format!("{} {} ({}×{})", tr("Écran", "Screen"), v.len() + 1, r.right - r.left, r.bottom - r.top);
        v.push((name, Source::Monitor(h.0 as isize)));
        true.into()
    }
    unsafe extern "system" fn win(h: HWND, l: LPARAM) -> BOOL {
        let v = &mut *(l.0 as *mut Vec<(String, Source)>);
        let mut t = [0u16; 200];
        let n = GetWindowTextW(h, &mut t) as usize;
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let tool = GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        let class = {
            let mut c = [0u16; 32];
            let n = GetClassNameW(h, &mut c) as usize;
            String::from_utf16_lossy(&c[..n])
        };
        let usable = IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && n > 0 && cloaked == 0 && !tool;
        if usable && class != "Progman" && pid != GetCurrentProcessId() {
            v.push((String::from_utf16_lossy(&t[..n]), Source::Window(h.0 as isize)));
        }
        true.into()
    }
    let mut v: Vec<(String, Source)> = Vec::new();
    unsafe {
        let p = LPARAM(&mut v as *mut _ as isize);
        let _ = EnumDisplayMonitors(None, None, Some(mon), p);
        let _ = EnumWindows(Some(win), p);
    }
    v
}

// ---------- Elements ----------

const ID_SRC: usize = 101;
const ID_QUAL: usize = 102;
const ID_NET: usize = 103;
const ID_GO: usize = 104;
const ID_COPY: usize = 106;
const ID_SOUND: usize = 107;
const ID_UPDATE: usize = 108;
const ID_MIN: usize = 110;
const ID_CLOSE: usize = 111;
const ID_GEAR: usize = 112;
const ID_BACK: usize = 113;
const ID_PREV: usize = 114;
const ID_NEXT: usize = 115;
const ID_PAUSE: usize = 120;
const ID_MUTE: usize = 121;
const ID_LIVE_SOUND: usize = 122;
const ID_LIVE_SRC: usize = 123;
const ID_LANG: usize = 130;
const ID_BOOST: usize = 131;
const ID_CURSOR: usize = 132;
const ID_NOTIFY: usize = 133;
const ID_GITHUB: usize = 134;
const ID_ITEM: usize = 140;
/// Boutons reserves aux listes ; au-dela, on tourne les pages.
const ITEMS: usize = 8;
const TILES: usize = 6;

/// Ordre de creation = ordre de la touche Tab.
const ORDER: [usize; 30] = [
    ID_BACK, ID_SRC, ID_SOUND, ID_QUAL, ID_NET, ID_ITEM, ID_ITEM + 1, ID_ITEM + 2, ID_ITEM + 3, ID_ITEM + 4, ID_ITEM + 5,
    ID_ITEM + 6, ID_ITEM + 7, ID_PREV, ID_NEXT, ID_COPY, ID_PAUSE, ID_MUTE, ID_LIVE_SOUND, ID_LIVE_SRC, ID_LANG, ID_BOOST,
    ID_CURSOR, ID_NOTIFY, ID_GITHUB, ID_GO, ID_UPDATE, ID_GEAR, ID_MIN, ID_CLOSE,
];

/// Une mise a jour vient d'etre installee.
const WM_UPDATED: u32 = WM_APP + 1;

const T_LIVE: usize = 1;
const T_COPIED: usize = 2;
const T_PREVIEW: usize = 3;
const HOTKEY: i32 = 1;

const WIDTH: i32 = 480;
const HEIGHT: i32 = 604;
/// Hauteur de la barre de titre.
const BAR: i32 = 44;
const HISTORY: usize = 60;

// Segoe Fluent Icons (Windows 11) et Segoe MDL2 Assets (Windows 10) partagent ces codes.
const I_MIN: u16 = 0xe921;
const I_CLOSE: u16 = 0xe8bb;
const I_GEAR: u16 = 0xe713;
const I_BACK: u16 = 0xe72b;
const I_LEFT: u16 = 0xe76b;
const I_RIGHT: u16 = 0xe76c;
const I_SOUND: u16 = 0xe767;
const I_MUTE: u16 = 0xe74f;
const I_GLOBE: u16 = 0xe774;
const I_COPY: u16 = 0xe8c8;
const I_CHECK: u16 = 0xe73e;
const I_PAUSE: u16 = 0xe769;
const I_PLAY: u16 = 0xe768;
const I_SCREEN: u16 = 0xe7f4;
const I_VIDEO: u16 = 0xe714;
const I_LANG: u16 = 0xe8c1;
const I_MOUSE: u16 = 0xe962;
const I_BELL: u16 = 0xea8f;
const I_LINK: u16 = 0xe71b;
const I_UPDATE: u16 = 0xe896;
const I_APP: u16 = 0xecaa;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    /// Boutons de la barre de titre.
    Bar,
    Close,
    Primary,
    Stop,
    Pill,
    /// Ligne qui ouvre une liste.
    Row,
    /// Ligne avec interrupteur.
    Switch,
    /// Ligne d'une liste.
    Choice,
    /// Apercu d'un ecran ou d'une fenetre.
    Tile,
    /// Commande pendant le partage : icone au-dessus du libelle.
    Control,
    Round,
}

#[derive(Clone, PartialEq, Debug)]
struct Look {
    kind: Kind,
    icon: u16,
    label: String,
    detail: String,
    on: bool,
    off: bool,
    /// Ecran montre par une tuile, 0 sinon.
    monitor: isize,
}
type Item = (usize, [i32; 4], Look);

fn look(kind: Kind, icon: u16, label: &str) -> Look {
    Look { kind, icon, label: label.into(), detail: String::new(), on: false, off: false, monitor: 0 }
}
impl Look {
    fn detail(mut self, d: &str) -> Self {
        self.detail = d.into();
        self
    }
    fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    fn off(mut self, off: bool) -> Self {
        self.off = off;
        self
    }
    /// Nom lu par les lecteurs d'ecran.
    fn name(&self) -> String {
        match self.kind {
            Kind::Switch => format!("{} : {}", self.label, if self.on { tr("oui", "on") } else { tr("non", "off") }),
            Kind::Choice | Kind::Tile if self.on => format!("{} ({})", self.label, tr("choisi", "selected")),
            _ if self.detail.is_empty() => self.label.clone(),
            _ => format!("{} : {}", self.label, self.detail),
        }
    }
}

/// Cadre de l'image dans une tuile, en coordonnees logiques relatives.
fn frame(w: i32, h: i32) -> [i32; 4] {
    [8, 8, w - 16, h - 50]
}

#[derive(Clone, Copy, PartialEq)]
enum SoundChoice {
    /// L'application de la fenetre partagee.
    Window,
    App(u32),
    None,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Sources,
    Sounds,
    Qualities,
    Settings,
}

/// Ce que montre le fond de la fenetre ; on ne redessine que si quelque chose a change.
#[derive(PartialEq, Clone, Default)]
struct View {
    viewers: u32,
    paused: bool,
    time: String,
    stats: [String; 4],
    note: String,
    detail: String,
    link: String,
}

struct App {
    win: HWND,
    share: Option<Share>,
    since: Instant,
    ticks: u32,
    meter: Meter,
    view: View,
    history: Vec<f32>,
    /// Lien affiche et son QR code, recalcules seulement s'il change.
    link: String,
    qr: Option<qrcodegen::QrCode>,
    copied: bool,

    set: Settings,
    page: Page,
    first: usize,
    list: Vec<(String, Source)>,
    src: Option<(String, Source)>,
    sounds: Vec<(String, SoundChoice)>,
    sound: SoundChoice,
    /// Message sous le bouton, et s'il signale une erreur.
    note: (String, bool),
    updated: bool,
    exe: std::path::PathBuf,

    kids: Vec<(usize, HWND)>,
    shown: Vec<Item>,
    hover: HWND,
    dpi: u32,
    fonts: Fonts,
    /// Miniatures vivantes des fenetres, composees par Windows sans copie.
    thumbs: Vec<isize>,
    /// Photos des ecrans.
    shots: Vec<(isize, HBITMAP, i32, i32)>,
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

/// Lecture depuis un message de dessin, qui peut arriver pendant un traitement en cours.
unsafe fn peek<R>(f: impl FnOnce(&App) -> R) -> Option<R> {
    APP.with(|a| (*a.as_ptr()).as_ref().map(f))
}

unsafe fn text(h: HWND, s: &str) {
    // Ne redessine que si le texte a change.
    let mut cur = [0u16; 512];
    let n = GetWindowTextW(h, &mut cur) as usize;
    if String::from_utf16_lossy(&cur[..n]) != s {
        let _ = SetWindowTextW(h, &HSTRING::from(s));
    }
}

/// Boutons : suivi du survol et curseur main.
unsafe extern "system" fn button_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    let hover = |to: HWND| {
        APP.with(|a| {
            if let Ok(mut a) = a.try_borrow_mut() {
                if let Some(a) = a.as_mut().filter(|a| a.hover != to) {
                    a.hover = to;
                    let _ = InvalidateRect(Some(h), None, false);
                }
            }
        })
    };
    match msg {
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: h,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut t);
            hover(h);
        }
        WM_MOUSELEAVE => hover(HWND::default()),
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(None, IDC_HAND).ok());
            return LRESULT(1);
        }
        WM_ERASEBKGND => return LRESULT(1),
        _ => {}
    }
    DefSubclassProc(h, msg, wp, lp)
}

// ---------- Application ----------

impl App {
    unsafe fn new(win: HWND) -> Self {
        let kids = ORDER.map(|id| {
            let style = WS_CHILD | WINDOW_STYLE(WS_TABSTOP.0 | BS_OWNERDRAW as u32);
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("BUTTON"), PCWSTR::null(), style, 0, 0, 0, 0, Some(win), Some(HMENU(id as _)), None, None,
            )
            .unwrap_or_default();
            let _ = SetWindowSubclass(h, Some(button_proc), 1, 0);
            (id, h)
        });
        let set = Settings::load();
        i18n::set_english(set.english.unwrap_or_else(i18n::system_is_english));
        let dpi = GetDpiForWindow(win);
        let mut app = Self {
            win,
            share: None,
            since: Instant::now(),
            ticks: 0,
            meter: Meter::new(),
            view: View::default(),
            history: Vec::new(),
            link: String::new(),
            qr: None,
            copied: false,
            set,
            page: Page::Home,
            first: 0,
            list: sources(),
            src: None,
            sounds: Vec::new(),
            sound: SoundChoice::None,
            note: Default::default(),
            updated: false,
            exe: std::env::current_exe().unwrap_or_default(),
            kids: kids.to_vec(),
            shown: Vec::new(),
            hover: HWND::default(),
            dpi,
            fonts: Fonts::new(dpi),
            thumbs: Vec::new(),
            shots: Vec::new(),
        };
        app.src = app.list.first().cloned();
        app.refresh_sounds();
        app.welcome();
        app
    }

    fn welcome(&mut self) {
        let t = tr("Le lien s'ouvre dans un navigateur, sans rien installer.", "The link opens in any browser, nothing to install.");
        self.note = (t.into(), false);
    }

    fn px(&self, v: i32) -> i32 {
        (v as f32 * self.dpi as f32 / 96.0).round() as i32
    }

    unsafe fn resize(&self) {
        let _ = SetWindowPos(self.win, None, 0, 0, self.px(WIDTH), self.px(HEIGHT), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    }

    fn per_page(&self) -> usize {
        if self.page == Page::Sources { TILES } else { ITEMS }
    }

    fn count(&self) -> usize {
        match self.page {
            Page::Sources => self.list.len(),
            Page::Sounds => self.sounds.len(),
            Page::Qualities => QUALITIES.len(),
            _ => 0,
        }
    }

    /// Tout ce qui est cliquable sur la page courante.
    fn wanted(&self) -> Vec<Item> {
        use Kind::*;
        let mut v: Vec<Item> = vec![
            (ID_CLOSE, [WIDTH - 46, 0, 46, 40], look(Close, I_CLOSE, tr("Fermer", "Close"))),
            (ID_MIN, [WIDTH - 92, 0, 46, 40], look(Bar, I_MIN, tr("Réduire", "Minimise"))),
        ];
        if self.page != Page::Settings {
            v.push((ID_GEAR, [WIDTH - 138, 0, 46, 40], look(Bar, I_GEAR, tr("Réglages", "Settings"))));
        }
        // Jamais pendant un partage : relancer le couperait.
        if self.updated && self.share.is_none() {
            v.push((ID_UPDATE, [WIDTH - 296, 7, 150, 28], look(Pill, I_UPDATE, tr("Mise à jour prête", "Update ready"))));
        }
        if self.page != Page::Home {
            v.push((ID_BACK, [12, 50, 40, 36], look(Round, I_BACK, tr("Retour", "Back"))));
        }
        let n = self.per_page();
        if self.count() > n {
            v.push((ID_PREV, [WIDTH - 96, 50, 40, 36], look(Round, I_LEFT, tr("Page précédente", "Previous page")).off(self.first == 0)));
            let last = self.first + n >= self.count();
            v.push((ID_NEXT, [WIDTH - 54, 50, 40, 36], look(Round, I_RIGHT, tr("Page suivante", "Next page")).off(last)));
        }
        let row = |i: usize| [20, 100 + 58 * i as i32, 440, 54];
        match self.page {
            Page::Home => match &self.share {
                None => {
                    let (name, src) = self.src.clone().unwrap_or((tr("Rien à partager", "Nothing to share").into(), Source::Window(0)));
                    let mut tile = look(Tile, if matches!(src, Source::Monitor(_)) { I_SCREEN } else { I_APP }, &name);
                    tile.detail = tr("Changer", "Change").into();
                    if let Source::Monitor(m) = src {
                        tile.monitor = m;
                    }
                    let sound = self.sounds.iter().find(|s| s.1 == self.sound).map_or("", |s| s.0.as_str());
                    let mute = self.sound == SoundChoice::None;
                    v.extend([
                        (ID_SRC, [16, 50, 448, 250], tile),
                        (ID_SOUND, [20, 316, 440, 54], look(Row, if mute { I_MUTE } else { I_SOUND }, tr("Son", "Sound")).detail(sound)),
                        (ID_QUAL, [20, 372, 440, 54], look(Row, I_VIDEO, tr("Qualité", "Quality")).detail(QUALITIES[self.set.quality].label())),
                        (ID_NET, [20, 428, 440, 54], look(Switch, I_GLOBE, tr("Accessible par Internet", "Reachable from the Internet"))
                            .detail(tr("Ouvre un port sur la box pendant le partage", "Opens a port on your router while sharing"))
                            .on(self.set.internet)),
                        (ID_GO, [16, 500, 448, 50], look(Primary, 0, tr("Partager", "Start sharing"))),
                    ]);
                }
                Some(s) => {
                    let (paused, muted) = (s.sh.paused.load(Relaxed), s.sh.muted.load(Relaxed));
                    let silent = s.sh.sound_pid.load(Relaxed) == 0;
                    let copy = if self.copied { (I_CHECK, tr("Copié", "Copied")) } else { (I_COPY, tr("Copier le lien", "Copy link")) };
                    let at = |i: i32| [16 + 114 * i, 432, 106, 66];
                    v.extend([
                        (ID_COPY, [32, 368, 190, 40], look(Primary, copy.0, copy.1).off(self.link.is_empty())),
                        (ID_PAUSE, at(0), look(Control, if paused { I_PLAY } else { I_PAUSE }, if paused { tr("Reprendre", "Resume") } else { "Pause" }).on(paused)),
                        (ID_MUTE, at(1), look(Control, if muted { I_MUTE } else { I_SOUND }, if muted { tr("Remettre", "Unmute") } else { tr("Couper", "Mute") })
                            .on(muted && !silent)
                            .off(silent)),
                        (ID_LIVE_SOUND, at(2), look(Control, I_APP, tr("Son de…", "Sound from"))),
                        (ID_LIVE_SRC, at(3), look(Control, I_SCREEN, tr("Source", "Source"))),
                        (ID_GO, [16, 538, 448, 50], look(Stop, 0, tr("Arrêter le partage", "Stop sharing"))),
                    ]);
                }
            },
            Page::Sources => {
                for (i, (name, src)) in self.list.iter().skip(self.first).take(n).enumerate() {
                    let (x, y) = (16 + 228 * (i as i32 % 2), 98 + 164 * (i as i32 / 2));
                    let mut t = look(Tile, if matches!(src, Source::Monitor(_)) { I_SCREEN } else { I_APP }, name);
                    t.on = self.src.as_ref().is_some_and(|s| s.1 == *src);
                    if let Source::Monitor(m) = src {
                        t.monitor = *m;
                    }
                    v.push((ID_ITEM + i, [x, y, 220, 156], t));
                }
            }
            Page::Sounds => {
                for (i, (name, s)) in self.sounds.iter().skip(self.first).take(n).enumerate() {
                    let icon = if *s == SoundChoice::None { I_MUTE } else { I_SOUND };
                    v.push((ID_ITEM + i, row(i), look(Choice, icon, name).on(*s == self.sound)));
                }
            }
            Page::Qualities => {
                for (i, q) in QUALITIES.iter().enumerate() {
                    let mb = if i18n::english() {
                        format!("Up to {} Mbit/s, adapts to the connection", q.kbps / 1000)
                    } else {
                        format!("Jusqu'à {} Mbit/s, s'adapte à la connexion", q.kbps / 1000)
                    };
                    v.push((ID_ITEM + i, row(i), look(Choice, I_VIDEO, q.label()).detail(&mb).on(i == self.set.quality)));
                }
            }
            Page::Settings => {
                let s = &self.set;
                v.extend([
                    (ID_LANG, row(0), look(Row, I_LANG, tr("Langue", "Language")).detail(tr("Français", "English"))),
                    (ID_BOOST, row(1), look(Switch, I_SOUND, tr("Renforcer le son", "Boost quiet sound"))
                        .detail(tr("Remonte les applications trop discrètes", "Raises apps that are too quiet"))
                        .on(s.boost)),
                    (ID_CURSOR, row(2), look(Switch, I_MOUSE, tr("Montrer la souris", "Show the mouse pointer"))
                        .detail(tr("Les spectateurs voient ton curseur", "Viewers can see your pointer"))
                        .on(s.cursor)),
                    (ID_NOTIFY, row(3), look(Switch, I_BELL, tr("Prévenir à l'arrivée", "Notify on arrival"))
                        .detail(tr("Petit son quand un spectateur arrive", "Plays a short sound when a viewer joins"))
                        .on(s.notify)),
                    (ID_GITHUB, row(4), look(Row, I_LINK, tr("Page du projet", "Project page")).detail(&format!("Plume {}, GitHub", update::version()))),
                ]);
            }
        }
        v
    }

    /// Met les boutons en accord avec l'etat, en ne touchant que ce qui change.
    unsafe fn arrange(&mut self) {
        let want = self.wanted();
        for (id, h) in &self.kids {
            let new = want.iter().find(|i| i.0 == *id);
            let old = self.shown.iter().find(|i| i.0 == *id);
            let Some(new) = new else {
                if old.is_some() {
                    let _ = ShowWindow(*h, SW_HIDE);
                }
                continue;
            };
            if old == Some(new) {
                continue;
            }
            if old.is_none_or(|o| o.1 != new.1) {
                let [x, y, w, hh] = new.1.map(|v| self.px(v));
                let _ = MoveWindow(*h, x, y, w, hh, false);
            }
            text(*h, &new.2.name());
            let _ = EnableWindow(*h, !new.2.off);
            let _ = ShowWindow(*h, SW_SHOWNA);
            let _ = InvalidateRect(Some(*h), None, false);
        }
        self.shown = want;
    }

    /// Change de page (ou la rafraichit), et place le clavier sur son premier element.
    unsafe fn go(&mut self, page: Page) {
        self.page = page;
        self.first = 0;
        match page {
            Page::Sources => self.list = sources(),
            Page::Sounds => self.refresh_sounds(),
            _ => {}
        }
        self.turn();
        let first = self.kids.iter().find(|k| ![ID_BACK, ID_COPY].contains(&k.0) && self.shown.iter().any(|s| s.0 == k.0 && !s.2.off));
        if let Some(k) = first {
            let _ = SetFocus(Some(k.1));
        }
    }

    unsafe fn turn(&mut self) {
        self.drop_previews();
        self.arrange();
        self.previews();
        let _ = InvalidateRect(Some(self.win), None, false);
    }

    unsafe fn scroll(&mut self, forward: bool) {
        let n = self.per_page();
        let to = if forward { self.first + n } else { self.first.saturating_sub(n) };
        if to < self.count() && to != self.first {
            self.first = to;
            self.turn();
        }
    }

    // ---------- Apercus ----------

    unsafe fn drop_previews(&mut self) {
        for t in self.thumbs.drain(..) {
            let _ = DwmUnregisterThumbnail(t);
        }
        for s in self.shots.drain(..) {
            let _ = DeleteObject(s.1.into());
        }
    }

    unsafe fn previews(&mut self) {
        let tiles: Vec<_> = self.shown.iter().filter(|i| i.2.kind == Kind::Tile).cloned().collect();
        for (id, [x, y, w, h], l) in tiles {
            let [fx, fy, fw, fh] = frame(w, h);
            let (bw, bh) = (self.px(fw), self.px(fh));
            if l.monitor != 0 {
                if let Some((b, w, h)) = screenshot(l.monitor, bw, bh) {
                    self.shots.push((l.monitor, b, w, h));
                    self.redraw(id);
                }
                continue;
            }
            let src = if id == ID_SRC { self.src.as_ref() } else { self.list.get(self.first + id - ID_ITEM) };
            let Some((_, Source::Window(target))) = src else { continue };
            let Ok(t) = DwmRegisterThumbnail(self.win, HWND(*target as _)) else { continue };
            self.thumbs.push(t);
            let size = DwmQueryThumbnailSourceSize(t).unwrap_or_default();
            let [cx, cy, cw, ch] = centered(size.cx, size.cy, bw, bh);
            let (left, top) = (self.px(x + fx) + cx, self.px(y + fy) + cy);
            let p = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE,
                rcDestination: RECT { left, top, right: left + cw, bottom: top + ch },
                fVisible: true.into(),
                ..Default::default()
            };
            let _ = DwmUpdateThumbnailProperties(t, &p);
        }
    }

    unsafe fn redraw(&self, id: usize) {
        if let Some(k) = self.kids.iter().find(|k| k.0 == id) {
            let _ = InvalidateRect(Some(k.1), None, false);
        }
    }

    /// Accueil : suit la source choisie, seulement quand Plume est au premier plan.
    unsafe fn preview_tick(&mut self) {
        if self.share.is_some() || self.page != Page::Home || GetForegroundWindow() != self.win {
            return;
        }
        match self.src.as_ref().map(|s| s.1) {
            Some(Source::Window(h)) if !IsWindow(Some(HWND(h as _))).as_bool() => {
                self.src = sources().first().cloned();
                self.refresh_sounds();
                self.turn();
            }
            Some(Source::Monitor(_)) => {
                self.drop_previews();
                self.previews();
            }
            _ => {}
        }
    }

    // ---------- Choix ----------

    /// Propose le son de la fenetre choisie, puis celui des autres applications.
    /// Jamais "tout le PC" : les conversations vocales s'y retrouveraient.
    unsafe fn refresh_sounds(&mut self) {
        let procs = Processes::snapshot();
        let mut v = Vec::new();
        if let Some((_, Source::Window(h))) = self.src {
            let name = procs.name(audio::window_pid(h, &procs));
            v.push((format!("{}{name}", tr("Fenêtre partagée : ", "Shared window: ")), SoundChoice::Window));
        }
        v.push((tr("Aucun son", "No sound").into(), SoundChoice::None));
        let mut pids = audio::sessions(&procs);
        for (_, s) in &self.list {
            if let Source::Window(h) = s {
                let p = audio::window_pid(*h, &procs);
                if !pids.contains(&p) {
                    pids.push(p);
                }
            }
        }
        let mut apps: Vec<_> = pids.into_iter().map(|p| (procs.name(p), SoundChoice::App(p))).collect();
        apps.retain(|a| !a.0.is_empty());
        apps.sort_by_key(|a| a.0.to_lowercase());
        v.extend(apps);
        if !v.iter().any(|s| s.1 == self.sound) {
            self.sound = v[0].1;
        }
        self.sounds = v;
    }

    unsafe fn sound_pid(&self) -> Option<u32> {
        match (self.sound, self.src.as_ref()?.1) {
            (SoundChoice::App(p), _) => Some(p),
            (SoundChoice::Window, Source::Window(h)) => Some(audio::window_pid(h, &Processes::snapshot())),
            _ => None,
        }
    }

    /// Applique la source et le son choisis au partage en cours.
    unsafe fn apply(&mut self) {
        let pid = self.sound_pid();
        if let (Some(s), Some((_, src))) = (&self.share, &self.src) {
            s.sh.switch(*src, pid);
        }
    }

    unsafe fn pick(&mut self, i: usize) {
        match self.page {
            Page::Sources => {
                let Some(s) = self.list.get(i).cloned() else { return };
                let window = |s: &Option<(String, Source)>| matches!(s, Some((_, Source::Window(_))));
                // Une application choisie expres reste, "aucun son" sur une fenetre aussi ; sinon, le son suit la fenetre.
                let refused = self.sound == SoundChoice::None && window(&self.src);
                self.src = Some(s);
                if !refused && !matches!(self.sound, SoundChoice::App(_)) {
                    self.sound = SoundChoice::Window;
                }
                self.refresh_sounds();
                self.apply();
            }
            Page::Sounds => {
                let Some(s) = self.sounds.get(i) else { return };
                self.sound = s.1;
                self.apply();
            }
            Page::Qualities => {
                self.set.quality = i.min(QUALITIES.len() - 1);
                self.set.save();
            }
            _ => return,
        }
        self.go(Page::Home);
        self.tick();
    }

    unsafe fn click(&mut self, id: usize) {
        match id {
            ID_GO => return self.toggle(),
            ID_COPY => self.copy_link(),
            ID_SRC | ID_LIVE_SRC => return self.go(Page::Sources),
            ID_SOUND | ID_LIVE_SOUND => return self.go(Page::Sounds),
            ID_QUAL => return self.go(Page::Qualities),
            ID_GEAR => return self.go(Page::Settings),
            ID_BACK => return self.back(),
            ID_PREV => return self.scroll(false),
            ID_NEXT => return self.scroll(true),
            ID_PAUSE => self.pause(),
            ID_MUTE => {
                if let Some(s) = &self.share {
                    s.sh.muted.fetch_xor(true, Relaxed);
                }
            }
            ID_NET => self.set.internet ^= true,
            ID_NOTIFY => self.set.notify ^= true,
            ID_BOOST => {
                self.set.boost ^= true;
                if let Some(s) = &self.share {
                    s.sh.boost.store(self.set.boost, Relaxed);
                }
            }
            ID_CURSOR => {
                self.set.cursor ^= true;
                if let Some(s) = &self.share {
                    s.sh.cursor.store(self.set.cursor, Relaxed);
                }
                self.apply();
            }
            ID_LANG => {
                self.set.english = Some(!i18n::english());
                i18n::set_english(!i18n::english());
                // Les noms deja affiches sont refaits dans la nouvelle langue.
                self.list = sources();
                if let Some(s) = self.src.as_ref().and_then(|s| self.list.iter().find(|l| l.1 == s.1)) {
                    self.src = Some(s.clone());
                }
                self.refresh_sounds();
                self.welcome();
                let _ = InvalidateRect(Some(self.win), None, false);
            }
            ID_GITHUB => {
                let url = HSTRING::from(format!("https://github.com/{}", update::REPO));
                ShellExecuteW(Some(self.win), w!("open"), &url, None, None, SW_SHOWNORMAL);
            }
            ID_UPDATE => return self.restart(),
            i if (ID_ITEM..ID_ITEM + ITEMS).contains(&i) => return self.pick(self.first + i - ID_ITEM),
            _ => return,
        }
        if [ID_NET, ID_NOTIFY, ID_BOOST, ID_CURSOR, ID_LANG].contains(&id) {
            self.set.save();
        }
        self.arrange();
    }

    unsafe fn back(&mut self) {
        if self.page != Page::Home {
            self.go(Page::Home);
            self.tick();
        }
    }

    unsafe fn pause(&mut self) {
        let Some(s) = &self.share else { return };
        s.sh.paused.fetch_xor(true, Relaxed);
        s.sh.engine_wake.set();
        self.tick();
    }

    /// Relance Plume dans la version qui vient d'etre installee.
    unsafe fn restart(&mut self) {
        // --relance : cette instance-ci est encore la pour un instant.
        if self.share.is_none() && std::process::Command::new(&self.exe).arg("--relance").spawn().is_ok() {
            let _ = PostMessageW(Some(self.win), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    // ---------- Partage ----------

    unsafe fn stop(&mut self, note: &str, error: bool) {
        self.share = None;
        self.note = (note.into(), error);
        let _ = KillTimer(Some(self.win), T_LIVE);
        let _ = UnregisterHotKey(Some(self.win), HOTKEY);
        text(self.win, "Plume");
        self.go(Page::Home);
    }

    unsafe fn toggle(&mut self) {
        if self.share.is_some() {
            return self.stop(tr("Partage arrêté.", "Sharing stopped."), false);
        }
        let Some((_, source)) = self.src else { return };
        let options = Options {
            source,
            sound: self.sound_pid(),
            quality: QUALITIES[self.set.quality],
            internet: self.set.internet,
            cursor: self.set.cursor,
            boost: self.set.boost,
        };
        match Share::start(options) {
            Ok(s) => {
                self.share = Some(s);
                self.since = Instant::now();
                self.ticks = 0;
                self.meter = Meter::new();
                self.view = View::default();
                self.history.clear();
                self.link.clear();
                self.qr = None;
                SetTimer(Some(self.win), T_LIVE, 1000, None);
                let _ = RegisterHotKey(Some(self.win), HOTKEY, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_F9.0 as u32);
                self.go(Page::Home);
                self.tick();
            }
            Err(e) => {
                self.note = (e, true);
                let _ = InvalidateRect(Some(self.win), None, false);
            }
        }
    }

    unsafe fn arrival(&self) {
        windows::core::link!("user32.dll" "system" fn MessageBeep(kind: u32) -> BOOL);
        const MB_ICONASTERISK: u32 = 0x40;
        let _ = MessageBeep(MB_ICONASTERISK);
        if GetForegroundWindow() != self.win {
            let f = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd: self.win,
                dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
                uCount: 3,
                dwTimeout: 0,
            };
            let _ = FlashWindowEx(&f);
        }
    }

    unsafe fn tick(&mut self) {
        let Some(s) = &self.share else { return };
        let sh = s.sh.clone();
        if sh.stop.load(Relaxed) {
            let e = sh.error.lock().unwrap().take().unwrap_or_default();
            return self.stop(&e, true);
        }
        let viewers = sh.viewers.load(Relaxed);
        if viewers > self.view.viewers && self.set.notify {
            self.arrival();
        }
        // Tant que la box n'a pas repondu, le lien local serait un piege : on ne le montre pas.
        // L'adresse du PC peut changer (Wi-Fi) : on la relit de temps en temps, pas chaque seconde.
        let opening = sh.opening.load(Relaxed);
        if !opening && (self.link.is_empty() || self.ticks % 30 == 0) {
            let l = s.link();
            if l != self.link {
                self.qr = qrcodegen::QrCode::encode_text(&l, qrcodegen::QrCodeEcc::Low).ok();
                self.link = l;
            }
        }
        self.ticks = self.ticks.wrapping_add(1);
        let paused = sh.paused.load(Relaxed);
        let title = match viewers {
            _ if paused => tr("Plume (en pause)", "Plume (paused)").to_string(),
            0 => tr("Plume (en attente)", "Plume (waiting)").to_string(),
            1 => tr("Plume (1 spectateur)", "Plume (1 viewer)").to_string(),
            n => format!("Plume ({n} {})", tr("spectateurs", "viewers")),
        };
        text(self.win, &title);
        let m = self.meter.read(&sh);
        if self.history.len() >= HISTORY {
            self.history.remove(0);
        }
        self.history.push(m.kbps as f32);
        let internet = sh.internet.lock().unwrap().clone();
        let info = sh.info.lock().unwrap().clone();
        let sound_error = sh.sound_error.lock().unwrap().clone();
        let t = self.since.elapsed().as_secs();
        let time = if t < 3600 { format!("{:02}:{:02}", t / 60, t % 60) } else { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) };
        let source = self.src.as_ref().map_or("", |s| s.0.as_str());
        let percent = if i18n::english() { "%" } else { " %" };
        let view = View {
            viewers,
            paused,
            time,
            stats: [viewers.to_string(), format!("{:.0}", m.fps), decimal(m.kbps / 1000.0), decimal(m.cpu) + percent],
            note: match (opening, internet.is_empty()) {
                (true, _) => tr("Quelques secondes, le temps d'ouvrir la box.", "A few seconds, while the router opens the port.").into(),
                (_, true) => tr("Marche sur ton réseau local uniquement.", "Works on your local network only.").into(),
                _ => internet,
            },
            detail: match viewers {
                _ if !sound_error.is_empty() => sound_error,
                0 => source.into(),
                _ => format!("{source}  ·  {info}  ·  {:.0} {}", m.ram_mb, tr("Mo", "MB")),
            },
            link: self.link.clone(),
        };
        self.view = view;
        if IsIconic(self.win).as_bool() {
            return;
        }
        if self.page == Page::Home {
            self.arrange();
            let _ = InvalidateRect(Some(self.win), None, false);
        }
    }

    unsafe fn copy_link(&mut self) {
        let t: Vec<u16> = self.link.encode_utf16().chain([0]).collect();
        if OpenClipboard(Some(self.win)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, t.len() * 2) {
            let p = GlobalLock(g) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(t.as_ptr(), p, t.len());
                let _ = GlobalUnlock(g);
                const CF_UNICODETEXT: u32 = 13;
                if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(g.0))).is_ok() {
                    self.copied = true;
                    SetTimer(Some(self.win), T_COPIED, 1500, None);
                }
            }
        }
        let _ = CloseClipboard();
    }

    // ---------- Dessin ----------

    unsafe fn paint(&self, c: &Canvas) {
        let f = &self.fonts;
        fill(c.dc, &RECT { left: 0, top: 0, right: c.px(WIDTH) + 1, bottom: c.px(HEIGHT) + 1 }, BG);
        let icon = LoadImageW(Some(HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0)), PCWSTR(1 as _), IMAGE_ICON, c.px(20), c.px(20), LR_SHARED);
        if let Ok(i) = icon {
            let _ = DrawIconEx(c.dc, c.px(16), c.px(11), HICON(i.0), c.px(20), c.px(20), 0, None, DI_NORMAL);
        }
        c.text("Plume", f.bold, TEXT, [44, 9, 120, 24], DT_LEFT);

        let title = match self.page {
            Page::Home if self.share.is_some() => return self.paint_live(c),
            Page::Home => {
                c.card(16, 312, 448, 174);
                let (note, error) = &self.note;
                return c.para(note, f.small, if *error { LIVE } else { DIM }, [24, 560, 432, 36], DT_CENTER);
            }
            Page::Sources => tr("Quoi partager ?", "What to share?"),
            Page::Sounds => tr("Quel son partager ?", "Which sound to share?"),
            Page::Qualities => tr("Qualité", "Quality"),
            Page::Settings => tr("Réglages", "Settings"),
        };
        c.text(title, f.big, TEXT, [58, 50, 300, 36], DT_LEFT);
        let rows = match self.page {
            Page::Sources => return,
            Page::Settings => 5,
            _ => (self.count() - self.first).min(ITEMS) as i32,
        };
        c.card(16, 96, 448, rows * 58 + 4);
        let hint = match self.page {
            Page::Settings => tr(
                "Ctrl + Maj + F9 met le partage en pause ou le reprend, depuis n'importe quelle application.",
                "Ctrl + Shift + F9 pauses or resumes sharing from any application.",
            ),
            Page::Sounds if self.count() <= 6 => tr(
                "Une seule application est partagée : tes conversations vocales restent privées.",
                "Only one app is shared: your voice chats stay private.",
            ),
            _ => return,
        };
        c.para(hint, f.small, DIM, [24, 96 + rows * 58 + 20, 432, 40], DT_LEFT);
    }

    unsafe fn paint_live(&self, c: &Canvas) {
        let (f, v) = (&self.fonts, &self.view);
        c.card(16, 50, 448, 192);
        let (state, dot) = match v.viewers {
            _ if v.paused => (tr("En pause", "Paused"), DIM),
            0 => (tr("En attente d'un spectateur", "Waiting for a viewer"), ACCENT),
            _ => (tr("En direct", "Live"), LIVE),
        };
        c.dot(32.0, 73.0, 10.0, dot);
        c.text(state, f.bold, TEXT, [50, 64, 280, 28], DT_LEFT);
        c.text(&v.time, f.text, DIM, [340, 64, 108, 28], DT_RIGHT);
        let names = [tr("Spectateurs", "Viewers"), tr("Images/s", "Frames/s"), "Mbit/s", tr("Processeur", "CPU")];
        for (i, name) in names.iter().enumerate() {
            let x = 32 + 104 * i as i32;
            c.text(&v.stats[i], f.big, TEXT, [x, 100, 104, 32], DT_LEFT);
            c.text(name, f.small, DIM, [x, 130, 104, 18], DT_LEFT);
        }
        let top = self.history.iter().fold(1000f32, |m, x| m.max(*x)) * 1.1;
        let h: Vec<f32> = self.history.iter().map(|x| x / top).collect();
        c.spark(&h, [32, 164, 416, 62], HISTORY);

        c.card(16, 254, 448, 166);
        c.text(tr("Lien à envoyer", "Link to send"), f.bold, TEXT, [32, 266, 240, 22], DT_LEFT);
        let link = if v.link.is_empty() { tr("Ouverture de la box…", "Opening the router…") } else { v.link.trim_start_matches("http://") };
        c.text(link, f.small, DIM, [32, 290, 252, 20], DT_LEFT);
        c.para(&v.note, f.small, DIM, [32, 314, 252, 50], DT_LEFT);
        if let Some(q) = &self.qr {
            c.qr(q, 308, 266, 142);
        }
        c.text(&v.detail, f.small, DIM, [20, 506, 440, 24], DT_CENTER);
    }

    unsafe fn paint_button(&self, d: &DRAWITEMSTRUCT, c: &Canvas) {
        let Some((_, [_, _, w, h], l)) = self.shown.iter().find(|i| i.0 == d.CtlID as usize) else { return };
        let (w, h, f) = (*w, *h, &self.fonts);
        let focus = d.itemState.0 & ODS_FOCUS.0 != 0 && d.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
        let hot = self.hover == d.hwndItem && !l.off;
        let (wf, hf) = (w as f32, h as f32);
        let ring = focus.then_some(TEXT);
        let row = matches!(l.kind, Kind::Row | Kind::Switch | Kind::Choice);
        let on_card = row || d.CtlID as usize == ID_COPY;
        fill(c.dc, &d.rcItem, if on_card { CARD } else { BG });
        let ink = if l.off { 0x59616d } else { TEXT };
        match l.kind {
            Kind::Bar | Kind::Close => {
                let red = l.kind == Kind::Close;
                if hot || focus {
                    fill(c.dc, &d.rcItem, if red && hot { 0xc93a30 } else { HOVER });
                }
                let font = if l.icon == I_GEAR { f.icon } else { f.icon_small };
                c.icon(l.icon, font, if hot || focus { TEXT } else { DIM }, [0, 0, w, h]);
            }
            Kind::Round => {
                if hot || focus {
                    c.round(1.0, 1.0, wf - 2.0, hf - 2.0, 8.0, HOVER, ring);
                }
                c.icon(l.icon, f.icon, ink, [0, 0, w, h]);
            }
            Kind::Pill => {
                c.round(1.0, 1.0, wf - 2.0, hf - 2.0, 14.0, if hot { HOVER } else { ACCENT_DARK }, ring);
                c.text(&l.label, f.small, ACCENT, [0, 0, w, h - 1], DT_CENTER);
            }
            Kind::Primary | Kind::Stop => {
                let (bg, fg) = match (l.kind, l.off) {
                    (_, true) => (FIELD, DIM),
                    (Kind::Primary, _) => (if hot { ACCENT_HOVER } else { ACCENT }, INK),
                    _ => (if hot { 0x3a2322 } else { 0x2a1c1c }, LIVE),
                };
                c.round(1.0, 1.0, wf - 2.0, hf - 2.0, 10.0, bg, ring);
                if l.icon != 0 {
                    c.icon(l.icon, f.icon, fg, [14, 0, 24, h]);
                    c.text(&l.label, f.bold, fg, [44, 0, w - 52, h - 1], DT_LEFT);
                } else {
                    c.text(&l.label, f.bold, fg, [0, 0, w, h - 1], DT_CENTER);
                }
            }
            Kind::Control => {
                c.round(1.0, 1.0, wf - 2.0, hf - 2.0, 10.0, if hot { HOVER } else { CARD }, Some(ring.unwrap_or(if l.on { ACCENT } else { LINE })));
                let fg = if l.on { ACCENT } else { ink };
                c.icon(l.icon, f.icon, fg, [0, 9, w, 26]);
                c.text(&l.label, f.small, fg, [4, 37, w - 8, 20], DT_CENTER);
            }
            Kind::Row | Kind::Switch | Kind::Choice => {
                if hot || focus {
                    c.round(1.0, 1.0, wf - 2.0, hf - 2.0, 9.0, FIELD, ring);
                }
                let chosen = l.kind == Kind::Choice && l.on;
                c.icon(l.icon, f.icon, if chosen { ACCENT } else { DIM }, [10, 0, 28, h]);
                let room = w - 50 - 56;
                if l.detail.is_empty() {
                    c.text(&l.label, f.text, TEXT, [50, 0, room, h - 1], DT_LEFT);
                } else {
                    c.text(&l.label, f.bold, TEXT, [50, 7, room, 20], DT_LEFT);
                    c.text(&l.detail, f.small, DIM, [50, 27, room, 19], DT_LEFT);
                }
                match l.kind {
                    Kind::Row => c.icon(I_RIGHT, f.icon_small, DIM, [w - 34, 0, 24, h]),
                    Kind::Switch => {
                        c.round(wf - 52.0, 16.0, 40.0, 22.0, 11.0, if l.on { ACCENT } else { 0x3c434e }, None);
                        c.dot(wf - if l.on { 29.0 } else { 49.0 }, 19.0, 16.0, if l.on { INK } else { TEXT });
                    }
                    _ if chosen => c.icon(I_CHECK, f.icon, ACCENT, [w - 40, 0, 28, h]),
                    _ => {}
                }
            }
            Kind::Tile => {
                let line = ring.unwrap_or(if l.on { ACCENT } else if hot { 0x4a525f } else { LINE });
                c.round(1.0, 1.0, wf - 2.0, hf - 2.0, 12.0, if hot { FIELD } else { CARD }, Some(line));
                let [x, y, fw, fh] = frame(w, h);
                c.round(x as f32, y as f32, fw as f32, fh as f32, 6.0, BG, None);
                if let Some((_, b, bw, bh)) = self.shots.iter().find(|s| s.0 == l.monitor) {
                    let (ox, oy) = ((c.px(fw) - bw) / 2, (c.px(fh) - bh) / 2);
                    c.bitmap(*b, c.px(x) + ox, c.px(y) + oy, *bw, *bh);
                }
                c.icon(l.icon, f.icon, if l.on { ACCENT } else { DIM }, [12, h - 40, 24, 36]);
                let change = if l.detail.is_empty() { 0 } else { 90 };
                c.text(&l.label, f.bold, TEXT, [44, h - 40, w - 56 - change, 35], DT_LEFT);
                if change > 0 {
                    c.text(&l.detail, f.small, ACCENT, [w - 104, h - 40, 74, 35], DT_RIGHT);
                    c.icon(I_RIGHT, f.icon_small, ACCENT, [w - 28, h - 39, 18, 36]);
                }
            }
        }
    }
}

unsafe extern "system" fn proc(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // try_borrow : SendMessage peut rappeler cette fonction pendant un traitement.
    let with = |f: &mut dyn FnMut(&mut App)| {
        APP.with(|a| {
            if let Ok(mut a) = a.try_borrow_mut() {
                if let Some(a) = a.as_mut() {
                    f(a)
                }
            }
        })
    };
    match msg {
        // Pas de cadre Windows : notre dessin occupe toute la fenetre, l'ombre et les coins restent.
        WM_NCCALCSIZE if wp.0 != 0 => LRESULT(0),
        WM_NCACTIVATE => DefWindowProcW(win, msg, wp, LPARAM(-1)),
        WM_NCHITTEST => {
            let mut p = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
            let _ = ScreenToClient(win, &mut p);
            let bar = peek(|a| a.px(BAR)).unwrap_or(BAR);
            LRESULT(if p.y < bar { HTCAPTION } else { HTCLIENT } as isize)
        }
        WM_COMMAND => {
            let (id, code) = (wp.0 & 0xffff, (wp.0 >> 16) as u32);
            match (id, code) {
                // Entree : active le bouton qui a le focus. Echap : retour.
                (1, _) => {
                    let f = GetFocus();
                    if peek(|a| a.kids.iter().any(|k| k.1 == f)) == Some(true) {
                        let _ = PostMessageW(Some(f), BM_CLICK, WPARAM(0), LPARAM(0));
                    }
                }
                (2, _) => with(&mut |a| a.back()),
                // Hors de l'emprunt : ces deux messages reviennent aussitot dans cette fonction.
                (ID_MIN, BN_CLICKED) => {
                    let _ = ShowWindow(win, SW_MINIMIZE);
                }
                (ID_CLOSE, BN_CLICKED) => {
                    let _ = PostMessageW(Some(win), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                (id, BN_CLICKED) => with(&mut |a| a.click(id)),
                // Deuxieme clic rapide : compte aussi pour les interrupteurs et les fleches.
                (ID_NET | ID_BOOST | ID_CURSOR | ID_NOTIFY | ID_LANG | ID_PREV | ID_NEXT | ID_PAUSE | ID_MUTE, BN_DBLCLK) => {
                    with(&mut |a| a.click(id))
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            with(&mut |a| a.scroll((wp.0 >> 16) as i16 <= 0));
            LRESULT(0)
        }
        WM_HOTKEY => {
            with(&mut |a| a.pause());
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                T_COPIED => {
                    let _ = KillTimer(Some(win), T_COPIED);
                    with(&mut |a| {
                        a.copied = false;
                        a.arrange();
                    });
                }
                T_PREVIEW => with(&mut |a| a.preview_tick()),
                _ => with(&mut |a| a.tick()),
            }
            LRESULT(0)
        }
        WM_UPDATED => {
            with(&mut |a| {
                a.updated = true;
                if a.share.is_none() {
                    let t = tr("Nouvelle version installée. Elle servira au prochain lancement.", "New version installed. It will be used next time you start Plume.");
                    a.note = (t.into(), false);
                    let _ = InvalidateRect(Some(win), None, false);
                }
                a.arrange();
            });
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(win, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(win, &mut r);
            peek(|a| buffered(dc, r.right, r.bottom, a.dpi, |c| a.paint(c)));
            let _ = EndPaint(win, &ps);
            LRESULT(0)
        }
        WM_DRAWITEM => {
            let d = &*(lp.0 as *const DRAWITEMSTRUCT);
            peek(|a| buffered(d.hDC, d.rcItem.right, d.rcItem.bottom, a.dpi, |c| a.paint_button(d, c)));
            LRESULT(1)
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(win, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            with(&mut |a| {
                a.dpi = (wp.0 & 0xffff) as u32;
                a.fonts = Fonts::new(a.dpi);
                a.resize();
                for i in &mut a.shown {
                    i.1 = [-1; 4]; // tout est a replacer
                }
                a.turn();
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            with(&mut |a| {
                a.drop_previews();
                a.share = None; // referme proprement le port de la box
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(win, msg, wp, lp),
    }
}

/// Une seule fenetre Plume a la fois : sinon, montre celle qui est deja ouverte.
unsafe fn already_open() -> bool {
    // Le verrou vit jusqu'a la fin du programme.
    let Ok(_lock) = CreateMutexW(None, false, w!("Local\\PlumeFenetre")) else { return false };
    if GetLastError() != ERROR_ALREADY_EXISTS || std::env::args().any(|a| a == "--relance") {
        return false;
    }
    let Ok(h) = FindWindowW(w!("Plume"), None) else { return false };
    if IsIconic(h).as_bool() {
        let _ = ShowWindow(h, SW_RESTORE);
    }
    let _ = SetForegroundWindow(h);
    true
}

pub fn run() {
    unsafe {
        if already_open() {
            return;
        }
        let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        let mut token = 0;
        GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("Plume");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let Ok(win) = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0), class, w!("Plume"), style,
            CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(inst.into()), None,
        ) else { return };
        let dark = BOOL::from(true);
        let _ = DwmSetWindowAttribute(win, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        // Windows 11 : coins arrondis et bord discret (ignore ailleurs).
        let _ = DwmSetWindowAttribute(win, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(win, DWMWA_BORDER_COLOR, &rgb(LINE) as *const _ as _, 4);

        let app = App::new(win);
        let (exe, target) = (app.exe.clone(), win.0 as isize);
        APP.with(|a| *a.borrow_mut() = Some(app));
        APP.with(|a| {
            if let Some(a) = a.borrow_mut().as_mut() {
                a.resize();
                let _ = SetWindowPos(win, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
                a.arrange();
            }
        });
        let _ = ShowWindow(win, SW_SHOW);
        APP.with(|a| {
            if let Some(a) = a.borrow_mut().as_mut() {
                a.go(Page::Home);
            }
        });
        SetTimer(Some(win), T_PREVIEW, 2000, None);

        std::thread::spawn(move || {
            if update::check(&exe).is_some() {
                let _ = PostMessageW(Some(HWND(target as _)), WM_UPDATED, WPARAM(0), LPARAM(0));
            }
        });

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if !IsDialogMessageW(win, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}
