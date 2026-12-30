//! Fenetre Win32 native : pas de webview, pas de moteur de rendu, quelques Mo de RAM.
use crate::engine::QUALITIES;
use crate::gpu::Source;
use crate::share::{Share, Shared};
use std::cell::RefCell;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;
use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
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

// ---------- Fenetre ----------

const BG: COLORREF = COLORREF(0x0024_1f1c); // 0x00BBGGRR
const FIELD: COLORREF = COLORREF(0x0035_2d29);
const TEXT: COLORREF = COLORREF(0x00f0_ecea);
const DIM: COLORREF = COLORREF(0x00c0_b6ae);

const ID_SRC: usize = 1;
const ID_NET: usize = 3;
const ID_GO: usize = 4;
const ID_COPY: usize = 5;

struct App {
    share: Option<Share>,
    meter: Meter,
    list: Vec<(String, Source)>,
    src: HWND,
    qual: HWND,
    net: HWND,
    go: HWND,
    link: HWND,
    copy: HWND,
    status: HWND,
    labels: [HWND; 2],
    font: HFONT,
    bg: HBRUSH,
    field: HBRUSH,
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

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
    h
}

impl App {
    unsafe fn new(win: HWND) -> Self {
        let tab = WS_TABSTOP.0;
        let combo = tab | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;
        let app = Self {
            share: None,
            meter: Meter::new(),
            list: Vec::new(),
            labels: [
                child(win, w!("STATIC"), "Quoi partager", 0, 0),
                child(win, w!("STATIC"), "Qualité", 0, 0),
            ],
            src: child(win, w!("COMBOBOX"), "", combo, ID_SRC),
            qual: child(win, w!("COMBOBOX"), "", combo, 2),
            net: child(win, w!("BUTTON"), "Accessible par Internet (ouvre un port sur la box)", tab | BS_AUTOCHECKBOX as u32, ID_NET),
            go: child(win, w!("BUTTON"), "Partager", tab | BS_DEFPUSHBUTTON as u32, ID_GO),
            link: child(win, w!("EDIT"), "", tab | (ES_READONLY | ES_AUTOHSCROLL) as u32, 0),
            copy: child(win, w!("BUTTON"), "Copier le lien", tab, ID_COPY),
            status: child(win, w!("STATIC"), "", 0, 0),
            font: HFONT::default(),
            bg: CreateSolidBrush(BG),
            field: CreateSolidBrush(FIELD),
        };
        for q in QUALITIES {
            SendMessageW(app.qual, CB_ADDSTRING, None, Some(LPARAM(HSTRING::from(q.label).as_ptr() as isize)));
        }
        SendMessageW(app.qual, CB_SETCURSEL, Some(WPARAM(2)), None);
        app
    }

    unsafe fn layout(&mut self, dpi: u32) {
        let s = |v: i32| v * dpi as i32 / 96;
        let old = self.font;
        self.font = CreateFontW(
            -s(14), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        );
        let place = |h: HWND, x: i32, y: i32, w: i32, hh: i32| {
            let _ = MoveWindow(h, s(x), s(y), s(w), s(hh), true);
            SendMessageW(h, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
        };
        place(self.labels[0], 20, 18, 400, 20);
        place(self.src, 20, 40, 400, 400);
        place(self.labels[1], 20, 80, 400, 20);
        place(self.qual, 20, 102, 400, 300);
        place(self.net, 20, 142, 400, 24);
        place(self.go, 20, 178, 400, 36);
        place(self.link, 20, 234, 278, 24);
        place(self.copy, 308, 230, 112, 30);
        place(self.status, 20, 274, 400, 84);
        if !old.is_invalid() {
            let _ = DeleteObject(old.into());
        }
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
    }

    unsafe fn sync(&mut self) {
        let on = self.share.is_some();
        for h in [self.src, self.qual, self.net] {
            let _ = EnableWindow(h, !on);
        }
        for h in [self.link, self.copy] {
            let _ = ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
        }
        text(self.go, if on { "Arrêter le partage" } else { "Partager" });
    }

    unsafe fn toggle(&mut self, win: HWND) {
        if self.share.take().is_some() {
            let _ = KillTimer(Some(win), 1);
            self.sync();
            return text(self.status, "Partage arrêté.");
        }
        let sel = |h| SendMessageW(h, CB_GETCURSEL, None, None).0.max(0) as usize;
        let (Some(src), q) = (self.list.get(sel(self.src)).map(|x| x.1), QUALITIES[sel(self.qual).min(3)]) else {
            return;
        };
        let internet = SendMessageW(self.net, BM_GETCHECK, None, None).0 == 1;
        match Share::start(src, q, internet) {
            Ok(s) => {
                self.share = Some(s);
                self.meter = Meter::new();
                SetTimer(Some(win), 1, 1000, None);
                self.sync();
                self.tick(win);
            }
            Err(e) => text(self.status, &e),
        }
    }

    unsafe fn tick(&mut self, win: HWND) {
        let Some(s) = &self.share else { return };
        if s.sh.stop.load(Relaxed) {
            let e = s.sh.error.lock().unwrap().take().unwrap_or_default();
            self.share = None;
            let _ = KillTimer(Some(win), 1);
            self.sync();
            return text(self.status, &e);
        }
        if IsIconic(win).as_bool() {
            return;
        }
        text(self.link, &s.link());
        let m = self.meter.read(&s.sh);
        let n = s.sh.viewers.load(Relaxed);
        let line = match n {
            0 => "En attente. Envoie le lien, il s'ouvre dans un navigateur.".to_string(),
            _ => format!(
                "{n} spectateur{}, {:.0} images/s, {:.1} Mbit/s\n{}",
                if n > 1 { "s" } else { "" }, m.fps, m.kbps / 1000.0, s.sh.info.lock().unwrap()
            ).replacen('.', ",", 1),
        };
        let usage = format!("CPU {:.1} %, mémoire {:.0} Mo", m.cpu, m.ram_mb).replacen('.', ",", 1);
        let net = s.sh.internet.lock().unwrap().clone();
        text(self.status, &format!("{line}\n{usage}\n{net}"));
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
                (ID_GO, BN_CLICKED) => with(&mut |a| a.toggle(win)),
                (ID_COPY, BN_CLICKED) => with(&mut |a| a.copy_link(win)),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == 2 {
                let _ = KillTimer(Some(win), 2);
                with(&mut |a| text(a.copy, "Copier le lien"));
            } else {
                with(&mut |a| a.tick(win));
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
            let dc = HDC(wp.0 as _);
            let from = HWND(lp.0 as _);
            let mut brush = None;
            APP.with(|a| {
                // Lecture seule meme pendant un traitement en cours : les pinceaux ne changent pas.
                if let Some(a) = &*a.as_ptr() {
                    let field = from == a.link || msg == WM_CTLCOLORLISTBOX;
                    SetTextColor(dc, if from == a.status { DIM } else { TEXT });
                    SetBkColor(dc, if field { FIELD } else { BG });
                    brush = Some(if field { a.field } else { a.bg });
                }
            });
            match brush {
                Some(b) => LRESULT(b.0 as isize),
                None => DefWindowProcW(win, msg, wp, lp),
            }
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(win, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            with(&mut |a| a.layout((wp.0 & 0xffff) as u32));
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

pub fn run() {
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("Plume");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(BG),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let Ok(win) = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0), class, w!("Plume"), style,
            CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(inst.into()), None,
        ) else { return };
        let dark = BOOL::from(true);
        let _ = DwmSetWindowAttribute(win, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);

        let mut app = App::new(win);
        let dpi = GetDpiForWindow(win);
        app.layout(dpi);
        app.refresh();
        app.sync();
        text(app.status, "Choisis un écran ou une fenêtre, puis partage.");
        APP.with(|a| *a.borrow_mut() = Some(app));

        let s = |v: i32| v * dpi as i32 / 96;
        let mut r = RECT { left: 0, top: 0, right: s(440), bottom: s(370) };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let _ = SetWindowPos(win, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER);
        let _ = ShowWindow(win, SW_SHOW);

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if !IsDialogMessageW(win, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}
