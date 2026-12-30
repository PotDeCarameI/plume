//! Fenetre Win32 native, dessinee avec GDI+ (inclus dans Windows) : pas de webview, quelques Mo de RAM.
use crate::audio::{self, Processes};
use crate::engine::QUALITIES;
use crate::gpu::Source;
use crate::share::{Share, Shared};
use crate::update;
use std::cell::RefCell;
use std::result::Result::Ok; // GDI+ exporte aussi une constante Ok
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;
use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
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
        let name = format!("Écran {} ({}×{})", v.len() + 1, r.right - r.left, r.bottom - r.top);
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

// ---------- Dessin ----------

const BG: u32 = 0x15181d; // 0xRRGGBB
const CARD: u32 = 0x1e2229;
const FIELD: u32 = 0x2a2f38;
const HOVER: u32 = 0x353b46;
const TEXT: u32 = 0xeceef1;
const DIM: u32 = 0xa3abb6;
const ACCENT: u32 = 0xf2b45a;
const ACCENT_HOVER: u32 = 0xffc673;
const INK: u32 = 0x1b1e24;
const LIVE: u32 = 0xff6b5e;

fn rgb(c: u32) -> COLORREF {
    COLORREF((c & 0xff) << 16 | c & 0xff00 | c >> 16)
}

/// Surface de dessin : formes lissees par GDI+, texte par GDI. Coordonnees logiques (96 ppp).
struct Canvas {
    dc: HDC,
    g: *mut GpGraphics,
    k: f32,
}
impl Canvas {
    unsafe fn new(dc: HDC, dpi: u32) -> Self {
        let mut g = std::ptr::null_mut();
        GdipCreateFromHDC(dc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        Self { dc, g, k: dpi as f32 / 96.0 }
    }
    unsafe fn brush(&self, c: u32) -> *mut GpBrush {
        let mut b = std::ptr::null_mut();
        GdipCreateSolidFill(0xff00_0000 | c, &mut b);
        b as _
    }
    unsafe fn round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: u32, line: Option<u32>) {
        let k = self.k;
        let (x, y, w, h, d) = (x * k, y * k, w * k - 1.0, h * k - 1.0, (2.0 * r * k).min(h * k - 1.0));
        let mut p = std::ptr::null_mut();
        GdipCreatePath(FillModeAlternate, &mut p);
        GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(p);
        let b = self.brush(fill);
        GdipFillPath(self.g, b, p);
        GdipDeleteBrush(b);
        if let Some(c) = line {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(0xff00_0000 | c, 1.5 * k, UnitPixel, &mut pen);
            GdipDrawPath(self.g, pen, p);
            GdipDeletePen(pen);
        }
        GdipDeletePath(p);
    }
    unsafe fn dot(&self, x: f32, y: f32, d: f32, c: u32) {
        let (b, k) = (self.brush(c), self.k);
        GdipFillEllipse(self.g, b, x * k, y * k, d * k, d * k);
        GdipDeleteBrush(b);
    }
    #[allow(clippy::too_many_arguments)]
    unsafe fn text(&self, s: &str, font: HFONT, c: u32, x: i32, y: i32, w: i32, h: i32, align: DRAW_TEXT_FORMAT) {
        let k = |v: i32| (v as f32 * self.k).round() as i32;
        let mut r = RECT { left: k(x), top: k(y), right: k(x + w), bottom: k(y + h) };
        let mut t: Vec<u16> = s.encode_utf16().collect();
        let old = SelectObject(self.dc, font.into());
        SetBkMode(self.dc, TRANSPARENT);
        SetTextColor(self.dc, rgb(c));
        DrawTextW(self.dc, &mut t, &mut r, align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        SelectObject(self.dc, old);
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.g);
        }
    }
}

/// Dessine hors ecran puis copie d'un coup : aucun scintillement.
unsafe fn buffered(dc: HDC, w: i32, h: i32, dpi: u32, f: impl FnOnce(&Canvas)) {
    let mem = CreateCompatibleDC(Some(dc));
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old = SelectObject(mem, bmp.into());
    {
        let c = Canvas::new(mem, dpi);
        f(&c);
    }
    let _ = BitBlt(dc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
    SelectObject(mem, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
}

unsafe fn fill(dc: HDC, r: &RECT, c: u32) {
    let b = CreateSolidBrush(rgb(c));
    FillRect(dc, r, b);
    let _ = DeleteObject(b.into());
}

// ---------- Fenetre ----------

const ID_SRC: usize = 101;
const ID_QUAL: usize = 102;
const ID_NET: usize = 103;
const ID_GO: usize = 104;
const ID_LINK: usize = 105;
const ID_COPY: usize = 106;
const ID_SOUND: usize = 107;
const ID_UPDATE: usize = 108;

/// Une mise a jour vient d'etre installee.
const WM_UPDATED: u32 = WM_APP + 1;

#[derive(Clone, Copy, PartialEq)]
enum SoundChoice {
    /// L'application de la fenetre partagee.
    Window,
    App(u32),
    None,
}

const WIDTH: i32 = 440;
const HEIGHT_IDLE: i32 = 462;
const HEIGHT_LIVE: i32 = 626;

/// Ce que montre la fenetre ; on ne redessine que si quelque chose a change.
#[derive(PartialEq, Clone, Default)]
struct View {
    on: bool,
    viewers: u32,
    stats: [String; 4],
    note: String,
    detail: String,
}

struct App {
    share: Option<Share>,
    meter: Meter,
    list: Vec<(String, Source)>,
    view: View,
    internet: bool,
    hover: HWND,
    dpi: u32,
    src: HWND,
    qual: HWND,
    sound: HWND,
    sounds: Vec<(String, SoundChoice)>,
    update: HWND,
    updated: bool,
    exe: std::path::PathBuf,
    net: HWND,
    go: HWND,
    link: HWND,
    copy: HWND,
    labels: [HWND; 3],
    font: HFONT,
    small: HFONT,
    bold: HFONT,
    big: HFONT,
    card: HBRUSH,
    field: HBRUSH,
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

unsafe fn child(parent: HWND, class: PCWSTR, label: &str, style: u32, id: usize) -> HWND {
    let h = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        &HSTRING::from(label),
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
        0, 0, 0, 0,
        Some(parent),
        Some(HMENU(id as _)),
        None,
        None,
    )
    .unwrap_or_default();
    let theme = if class == w!("COMBOBOX") { w!("DarkMode_CFD") } else { w!("DarkMode_Explorer") };
    let _ = SetWindowTheme(h, theme, PCWSTR::null());
    if style & 0xf == BS_OWNERDRAW as u32 && class == w!("BUTTON") {
        let _ = SetWindowSubclass(h, Some(button_proc), 1, 0);
    }
    h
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

impl App {
    unsafe fn new(win: HWND) -> Self {
        let tab = WS_TABSTOP.0;
        let combo = tab | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;
        let button = tab | BS_OWNERDRAW as u32;
        // L'ordre de creation est celui de la touche Tab ; chaque libelle precede son champ
        // pour que les lecteurs d'ecran les associent.
        let l0 = child(win, w!("STATIC"), "Quoi partager", 0, 0);
        let src = child(win, w!("COMBOBOX"), "", combo, ID_SRC);
        let l2 = child(win, w!("STATIC"), "Son", 0, 0);
        let sound = child(win, w!("COMBOBOX"), "", combo, ID_SOUND);
        let l1 = child(win, w!("STATIC"), "Qualité", 0, 0);
        let qual = child(win, w!("COMBOBOX"), "", combo, ID_QUAL);
        let app = Self {
            share: None,
            meter: Meter::new(),
            list: Vec::new(),
            view: View::default(),
            internet: false,
            hover: HWND::default(),
            dpi: 96,
            src,
            qual,
            labels: [l0, l1, l2],
            sound,
            sounds: Vec::new(),
            update: child(win, w!("BUTTON"), "Mise à jour prête", button, ID_UPDATE),
            updated: false,
            exe: std::env::current_exe().unwrap_or_default(),
            net: child(win, w!("BUTTON"), "Accessible par Internet : non", button, ID_NET),
            go: child(win, w!("BUTTON"), "Partager", button, ID_GO),
            link: child(win, w!("EDIT"), "", tab | (ES_READONLY | ES_AUTOHSCROLL) as u32, ID_LINK),
            copy: child(win, w!("BUTTON"), "Copier", button, ID_COPY),
            font: HFONT::default(),
            small: HFONT::default(),
            bold: HFONT::default(),
            big: HFONT::default(),
            card: CreateSolidBrush(rgb(CARD)),
            field: CreateSolidBrush(rgb(FIELD)),
        };
        for q in QUALITIES {
            SendMessageW(app.qual, CB_ADDSTRING, None, Some(LPARAM(HSTRING::from(q.label).as_ptr() as isize)));
        }
        SendMessageW(app.qual, CB_SETCURSEL, Some(WPARAM(2)), None);
        app
    }

    unsafe fn layout(&mut self, dpi: u32) {
        self.dpi = dpi;
        let s = |v: i32| v * dpi as i32 / 96;
        let font = |px: i32, weight: i32| {
            CreateFontW(
                -s(px), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
            )
        };
        let old = [self.font, self.small, self.bold, self.big];
        (self.font, self.small, self.bold, self.big) = (font(14, 400), font(12, 400), font(15, 600), font(20, 600));
        let place = |h: HWND, f: HFONT, x: i32, y: i32, w: i32, hh: i32| {
            SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
            let _ = MoveWindow(h, s(x), s(y), s(w), s(hh), true);
        };
        for c in [self.src, self.qual, self.sound] {
            SendMessageW(c, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), None);
            SendMessageW(c, CB_SETITEMHEIGHT, Some(WPARAM(usize::MAX)), Some(LPARAM(s(26) as isize)));
            SendMessageW(c, CB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(s(24) as isize)));
        }
        place(self.labels[0], self.small, 32, 76, 376, 18);
        place(self.src, self.font, 32, 96, 376, 400);
        place(self.labels[2], self.small, 32, 142, 376, 18);
        place(self.sound, self.font, 32, 162, 376, 400);
        place(self.labels[1], self.small, 32, 208, 376, 18);
        place(self.qual, self.font, 32, 228, 376, 300);
        place(self.net, self.font, 28, 274, 384, 50);
        place(self.go, self.bold, 16, 352, 408, 46);
        place(self.link, self.font, 42, 453, 250, 20);
        place(self.copy, self.bold, 312, 444, 96, 38);
        place(self.update, self.small, 176, 13, 140, 30);
        for f in old {
            if !f.is_invalid() {
                let _ = DeleteObject(f.into());
            }
        }
    }

    unsafe fn resize(&self, win: HWND) {
        let h = if self.share.is_some() { HEIGHT_LIVE } else { HEIGHT_IDLE };
        let s = |v: i32| v * self.dpi as i32 / 96;
        let mut r = RECT { left: 0, top: 0, right: s(WIDTH), bottom: s(h) };
        let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), self.dpi);
        let _ = SetWindowPos(win, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    }

    unsafe fn paint(&self, c: &Canvas) {
        let v = &self.view;
        let h = if v.on { HEIGHT_LIVE } else { HEIGHT_IDLE };
        let px = |x: i32| (x as f32 * c.k).ceil() as i32;
        fill(c.dc, &RECT { left: 0, top: 0, right: px(WIDTH) + 1, bottom: px(h) + 1 }, BG);

        let icon = LoadImageW(Some(HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0)), PCWSTR(1 as _), IMAGE_ICON, px(28), px(28), LR_SHARED);
        if let Ok(i) = icon {
            let _ = DrawIconEx(c.dc, px(16), px(14), HICON(i.0), px(28), px(28), 0, None, DI_NORMAL);
        }
        c.text("Plume", self.big, TEXT, 54, 12, 160, 32, DT_LEFT);
        c.text(&format!("v{}", update::version()), self.small, DIM, 118, 17, 56, 26, DT_LEFT);
        let (state, dot) = match (v.on, v.viewers) {
            (false, _) => ("Hors ligne", DIM),
            (true, 0) => ("En attente", ACCENT),
            _ => ("En direct", LIVE),
        };
        c.round(324.0, 15.0, 100.0, 26.0, 13.0, CARD, None);
        c.dot(336.0, 24.0, 8.0, dot);
        c.text(state, self.small, TEXT, 351, 15, 70, 26, DT_LEFT);

        c.round(16.0, 60.0, 408.0, 276.0, 10.0, CARD, None);
        if !v.on {
            return c.text(&v.note, self.small, DIM, 16, 412, 408, 24, DT_CENTER);
        }
        c.round(16.0, 414.0, 408.0, 196.0, 10.0, CARD, None);
        c.text("Lien à envoyer", self.small, DIM, 32, 420, 376, 20, DT_LEFT);
        c.round(32.0, 444.0, 272.0, 38.0, 6.0, FIELD, None);
        for (i, name) in ["Spectateurs", "Images/s", "Mbit/s", "CPU"].iter().enumerate() {
            let x = 32 + 96 * i as i32;
            c.text(&v.stats[i], self.big, TEXT, x, 496, 94, 28, DT_LEFT);
            c.text(name, self.small, DIM, x, 522, 94, 18, DT_LEFT);
        }
        c.text(&v.note, self.small, TEXT, 32, 554, 376, 20, DT_LEFT);
        c.text(&v.detail, self.small, DIM, 32, 576, 376, 20, DT_LEFT);
    }

    unsafe fn paint_button(&self, d: &DRAWITEMSTRUCT, c: &Canvas) {
        let h = d.hwndItem;
        let off = d.itemState.0 & ODS_DISABLED.0 != 0;
        let focus = d.itemState.0 & ODS_FOCUS.0 != 0 && d.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
        let hot = self.hover == h && !off;
        let (w, ht) = (d.rcItem.right as f32 / c.k, d.rcItem.bottom as f32 / c.k);
        let ring = focus.then_some(TEXT);
        let mut t = [0u16; 64];
        let n = GetWindowTextW(h, &mut t) as usize;
        let label = String::from_utf16_lossy(&t[..n]);
        fill(c.dc, &d.rcItem, if h == self.go || h == self.update { BG } else { CARD });
        if h == self.net {
            c.round(1.0, 1.0, w - 2.0, ht - 2.0, 8.0, if hot { 0x252a32 } else { CARD }, ring);
            c.text("Accessible par Internet", self.font, if off { DIM } else { TEXT }, 6, 5, 300, 20, DT_LEFT);
            c.text("Ouvre un port sur la box pendant le partage", self.small, DIM, 6, 25, 310, 18, DT_LEFT);
            let on = self.internet;
            let track = match (on, off) {
                (true, false) => ACCENT,
                (true, true) => 0x8a7048,
                _ => 0x454c58,
            };
            c.round(w - 48.0, 14.0, 40.0, 22.0, 11.0, track, None);
            c.dot(w - if on { 25.0 } else { 45.0 }, 17.0, 16.0, if on { INK } else { TEXT });
            return;
        }
        if h == self.update {
            c.round(1.0, 1.0, w - 2.0, ht - 2.0, 14.0, if hot { HOVER } else { FIELD }, ring);
            return c.text(&label, self.small, ACCENT, 0, 0, w as i32, ht as i32 - 1, DT_CENTER);
        }
        let stop = h == self.go && self.share.is_some();
        let (bg, fg) = match (h == self.go, stop) {
            (true, false) => (if hot { ACCENT_HOVER } else { ACCENT }, INK),
            (true, true) => (if hot { HOVER } else { FIELD }, LIVE),
            _ => (if hot { HOVER } else { FIELD }, if off { DIM } else { TEXT }),
        };
        c.round(1.0, 1.0, w - 2.0, ht - 2.0, 8.0, bg, ring);
        c.text(&label, self.bold, fg, 0, 0, w as i32, ht as i32 - 1, DT_CENTER);
    }

    unsafe fn show(&mut self, win: HWND, v: View) {
        if v == self.view {
            return;
        }
        let title = match (v.on, v.viewers) {
            (false, _) => "Plume".to_string(),
            (true, 0) => "Plume (en attente)".to_string(),
            (true, n) => format!("Plume (en direct, {n} spectateur{})", if n > 1 { "s" } else { "" }),
        };
        self.view = v;
        text(win, &title);
        let _ = InvalidateRect(Some(win), None, false);
    }

    unsafe fn idle(&mut self, win: HWND, note: &str) {
        self.show(win, View { note: note.into(), ..Default::default() });
    }

    unsafe fn refresh(&mut self) {
        let sel = SendMessageW(self.src, CB_GETCURSEL, None, None).0;
        let keep = self.list.get(sel.max(0) as usize).map(|x| x.1);
        self.list = sources();
        SendMessageW(self.src, CB_RESETCONTENT, None, None);
        for (n, _) in &self.list {
            SendMessageW(self.src, CB_ADDSTRING, None, Some(LPARAM(HSTRING::from(n.as_str()).as_ptr() as isize)));
        }
        let i = self.list.iter().position(|x| Some(x.1) == keep).unwrap_or(0);
        SendMessageW(self.src, CB_SETCURSEL, Some(WPARAM(i)), None);
        self.refresh_sound(false);
    }

    /// Propose le son de la fenetre choisie, puis celui des autres applications.
    /// Jamais "tout le PC" : les conversations vocales s'y retrouveraient.
    unsafe fn refresh_sound(&mut self, reset: bool) {
        let at = |h| SendMessageW(h, CB_GETCURSEL, None, None).0.max(0) as usize;
        let keep = self.sounds.get(at(self.sound)).map(|x| x.1).filter(|k| !reset || matches!(k, SoundChoice::App(_)));
        let src = self.list.get(at(self.src)).map(|x| x.1);
        let procs = Processes::snapshot();
        let mut v = Vec::new();
        if let Some(Source::Window(h)) = src {
            let name = procs.name(audio::window_pid(h, &procs));
            v.push((format!("Fenêtre partagée : {name}"), SoundChoice::Window));
        }
        v.push(("Aucun son".into(), SoundChoice::None));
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
        self.sounds = v;
        SendMessageW(self.sound, CB_RESETCONTENT, None, None);
        for (n, _) in &self.sounds {
            SendMessageW(self.sound, CB_ADDSTRING, None, Some(LPARAM(HSTRING::from(n.as_str()).as_ptr() as isize)));
        }
        let i = self.sounds.iter().position(|x| Some(x.1) == keep).unwrap_or(0);
        SendMessageW(self.sound, CB_SETCURSEL, Some(WPARAM(i)), None);
    }

    unsafe fn sound_pid(&self, src: Source) -> Option<u32> {
        let i = SendMessageW(self.sound, CB_GETCURSEL, None, None).0.max(0) as usize;
        match (self.sounds.get(i)?.1, src) {
            (SoundChoice::App(p), _) => Some(p),
            (SoundChoice::Window, Source::Window(h)) => Some(audio::window_pid(h, &Processes::snapshot())),
            _ => None,
        }
    }

    /// Relance Plume dans la version qui vient d'etre installee.
    unsafe fn restart(&mut self, win: HWND) {
        if self.share.is_none() && std::process::Command::new(&self.exe).spawn().is_ok() {
            let _ = PostMessageW(Some(win), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    unsafe fn sync(&mut self, win: HWND) {
        let on = self.share.is_some();
        for h in [self.src, self.qual, self.sound, self.net] {
            let _ = EnableWindow(h, !on);
        }
        for h in [self.link, self.copy] {
            let _ = ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
        }
        // Jamais pendant un partage : relancer le couperait.
        let _ = ShowWindow(self.update, if self.updated && !on { SW_SHOW } else { SW_HIDE });
        text(self.go, if on { "Arrêter le partage" } else { "Partager" });
        self.resize(win);
    }

    unsafe fn toggle_net(&mut self) {
        self.internet = !self.internet;
        text(self.net, if self.internet { "Accessible par Internet : oui" } else { "Accessible par Internet : non" });
        let _ = InvalidateRect(Some(self.net), None, false);
    }

    unsafe fn toggle(&mut self, win: HWND) {
        if self.share.take().is_some() {
            let _ = KillTimer(Some(win), 1);
            self.sync(win);
            return self.idle(win, "Partage arrêté.");
        }
        let sel = |h| SendMessageW(h, CB_GETCURSEL, None, None).0.max(0) as usize;
        let (Some(src), q) = (self.list.get(sel(self.src)).map(|x| x.1), QUALITIES[sel(self.qual).min(3)]) else {
            return;
        };
        match Share::start(src, q, self.internet, self.sound_pid(src)) {
            Ok(s) => {
                self.share = Some(s);
                self.meter = Meter::new();
                SetTimer(Some(win), 1, 1000, None);
                self.sync(win);
                self.tick(win);
            }
            Err(e) => self.idle(win, &e),
        }
    }

    unsafe fn tick(&mut self, win: HWND) {
        let Some(s) = &self.share else { return };
        if s.sh.stop.load(Relaxed) {
            let e = s.sh.error.lock().unwrap().take().unwrap_or_default();
            self.share = None;
            let _ = KillTimer(Some(win), 1);
            self.sync(win);
            return self.idle(win, &e);
        }
        if IsIconic(win).as_bool() {
            return;
        }
        // Tant que la box n'a pas repondu, le lien local serait un piege : on ne le montre pas.
        let opening = s.sh.opening.load(Relaxed);
        text(self.link, &if opening { "Ouverture de la box…".to_string() } else { s.link() });
        if IsWindowEnabled(self.copy).as_bool() == opening {
            let _ = EnableWindow(self.copy, !opening);
        }
        let m = self.meter.read(&s.sh);
        let viewers = s.sh.viewers.load(Relaxed);
        let internet = s.sh.internet.lock().unwrap().clone();
        let info = s.sh.info.lock().unwrap().clone();
        let sound_error = s.sh.sound_error.lock().unwrap().clone();
        let fr = |v: f64, unit: &str| format!("{v:.1}{unit}").replace('.', ",");
        let view = View {
            on: true,
            viewers,
            stats: [viewers.to_string(), format!("{:.0}", m.fps), fr(m.kbps / 1000.0, ""), fr(m.cpu, " %")],
            note: match (opening, internet.is_empty()) {
                (true, _) => "Quelques secondes, le temps de préparer le lien.".into(),
                (_, true) => "Le lien marche sur ton réseau local uniquement.".into(),
                _ => internet,
            },
            detail: match viewers {
                _ if !sound_error.is_empty() => sound_error,
                0 => "Il s'ouvre dans un navigateur, sans rien installer.".into(),
                _ => format!("{info}, {:.0} Mo de mémoire", m.ram_mb),
            },
        };
        self.show(win, view);
    }

    unsafe fn copy_link(&self, win: HWND) {
        let Some(s) = &self.share else { return };
        let t: Vec<u16> = s.link().encode_utf16().chain([0]).collect();
        if OpenClipboard(Some(win)).is_err() {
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
                    text(self.copy, "Copié");
                    SetTimer(Some(win), 2, 1500, None);
                }
            }
        }
        let _ = CloseClipboard();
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
        WM_COMMAND => {
            let (id, code) = (wp.0 & 0xffff, (wp.0 >> 16) as u32);
            match (id, code) {
                (ID_SRC, CBN_DROPDOWN) => with(&mut |a| a.refresh()),
                (ID_SRC, CBN_SELCHANGE) => with(&mut |a| a.refresh_sound(true)),
                (ID_SOUND, CBN_DROPDOWN) => with(&mut |a| a.refresh_sound(false)),
                (ID_UPDATE, BN_CLICKED) => with(&mut |a| a.restart(win)),
                (ID_NET, BN_CLICKED) => with(&mut |a| a.toggle_net()),
                (ID_GO, BN_CLICKED) => with(&mut |a| a.toggle(win)),
                (ID_COPY, BN_CLICKED) => with(&mut |a| a.copy_link(win)),
                // Entree : active le bouton qui a le focus.
                (1, _) => {
                    let f = GetFocus();
                    if peek(|a| [a.net, a.go, a.copy, a.update].contains(&f)) == Some(true) {
                        let _ = PostMessageW(Some(f), BM_CLICK, WPARAM(0), LPARAM(0));
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == 2 {
                let _ = KillTimer(Some(win), 2);
                with(&mut |a| text(a.copy, "Copier"));
            } else {
                with(&mut |a| a.tick(win));
            }
            LRESULT(0)
        }
        WM_UPDATED => {
            with(&mut |a| {
                a.updated = true;
                a.sync(win);
                if a.share.is_none() {
                    a.idle(win, "Nouvelle version installée. Elle servira au prochain lancement.");
                }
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
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let dc = HDC(wp.0 as _);
            let from = HWND(lp.0 as _);
            let brush = peek(|a| {
                let field = from == a.link || msg == WM_CTLCOLORLISTBOX;
                SetTextColor(dc, rgb(if a.labels.contains(&from) { DIM } else { TEXT }));
                SetBkColor(dc, rgb(if field { FIELD } else { CARD }));
                if field { a.field } else { a.card }
            });
            match brush {
                Some(b) => LRESULT(b.0 as isize),
                None => DefWindowProcW(win, msg, wp, lp),
            }
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(win, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            with(&mut |a| {
                a.layout((wp.0 & 0xffff) as u32);
                a.resize(win);
            });
            let _ = InvalidateRect(Some(win), None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            with(&mut |a| a.share = None); // referme proprement le port de la box
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(win, msg, wp, lp),
    }
}

const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);

pub fn run() {
    unsafe {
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
        let Ok(win) = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0), class, w!("Plume"), STYLE,
            CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(inst.into()), None,
        ) else { return };
        let dark = BOOL::from(true);
        let _ = DwmSetWindowAttribute(win, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        // Barre de titre de la meme couleur que le fond (Windows 11, ignore ailleurs).
        let bar = rgb(BG);
        let _ = DwmSetWindowAttribute(win, DWMWA_CAPTION_COLOR, &bar as *const _ as _, 4);

        let mut app = App::new(win);
        app.layout(GetDpiForWindow(win));
        app.refresh();
        app.sync(win);
        app.idle(win, "Choisis un écran ou une fenêtre, puis partage.");
        let go = app.go;
        let (exe, target) = (app.exe.clone(), win.0 as isize);
        APP.with(|a| *a.borrow_mut() = Some(app));
        let _ = ShowWindow(win, SW_SHOW);
        let _ = InvalidateRect(Some(go), None, false);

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
