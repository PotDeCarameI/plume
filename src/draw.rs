//! Dessin de l'interface avec Direct2D et DirectWrite, en rendu logiciel : pas de pilote 3D a
//! charger pour quelques boutons. Coordonnees logiques (96 ppp). Couleurs : 0xAARRGGBB.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Instant;
use windows::core::{w, Interface, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows_numerics::{Matrix3x2, Vector2};

pub const BG_TOP: u32 = 0xff15_1617;
pub const BG: u32 = 0xff0c_0d0e;
pub const LINE: u32 = 0x14ff_ffff;
pub const HOVER: u32 = 0x0dff_ffff;
pub const TEXT: u32 = 0xfff3_f2ef;
pub const DIM: u32 = 0xffa3_a19c;
pub const FAINT: u32 = 0xff80_7e7a;
pub const ACCENT: u32 = 0xfff2_b45a;
pub const INK: u32 = 0xff20_1706;
pub const LIVE: u32 = 0xffff_7a6b;

/// Melange de deux couleurs, `t` de 0 a 1.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = ((a >> s & 0xff) as f32, (b >> s & 0xff) as f32);
        ((x + (y - x) * t.clamp(0.0, 1.0)).round() as u32) << s
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// Meme couleur, opacite multipliee par `t`.
pub fn fade(c: u32, t: f32) -> u32 {
    let a = ((c >> 24) as f32 * t.clamp(0.0, 1.0)).round() as u32;
    a << 24 | c & 0xff_ffff
}

fn color(c: u32) -> D2D1_COLOR_F {
    let ch = |s: u32| (c >> s & 0xff) as f32 / 255.0;
    D2D1_COLOR_F { r: ch(16), g: ch(8), b: ch(0), a: ch(24) }
}

fn at(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn rect([x, y, w, h]: [f32; 4]) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

/// Styles de texte. Deux graisses seulement : normal et moyen.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font {
    Small,
    Text,
    Medium,
    Title,
    Number,
}
impl Font {
    /// Taille, graisse, espacement des lettres.
    fn style(self) -> (f32, DWRITE_FONT_WEIGHT, f32) {
        match self {
            Font::Small => (12.0, DWRITE_FONT_WEIGHT_NORMAL, 0.0),
            Font::Text => (13.5, DWRITE_FONT_WEIGHT_NORMAL, 0.0),
            Font::Medium => (13.5, DWRITE_FONT_WEIGHT_MEDIUM, 0.0),
            Font::Title => (19.0, DWRITE_FONT_WEIGHT_MEDIUM, -0.3),
            Font::Number => (23.0, DWRITE_FONT_WEIGHT_MEDIUM, -0.5),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Icones Lucide (licence ISC, assets/LUCIDE-LICENSE.txt), dans un carre de 24.
pub mod icon {
    pub const MIN: &str = "M5 12h14";
    pub const CLOSE: &str = "M18 6 6 18M6 6l12 12";
    pub const GEAR: &str = "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2zM9 12a3 3 0 0 0 6 0a3 3 0 0 0-6 0z";
    pub const BACK: &str = "m12 19-7-7 7-7M19 12H5";
    pub const LEFT: &str = "m15 18-6-6 6-6";
    pub const RIGHT: &str = "m9 18 6-6-6-6";
    pub const SOUND: &str = "M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298zM16 9a5 5 0 0 1 0 6M19.364 18.364a9 9 0 0 0 0-12.728";
    pub const MUTE: &str = "M11 4.702a.705.705 0 0 0-1.203-.498L6.413 7.587A1.4 1.4 0 0 1 5.416 8H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.416a1.4 1.4 0 0 1 .997.413l3.383 3.384A.705.705 0 0 0 11 19.298zM22 9l-6 6M16 9l6 6";
    pub const GLOBE: &str = "M2 12a10 10 0 0 0 20 0a10 10 0 0 0-20 0zM12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20M2 12h20";
    pub const COPY: &str = "M10 8h10a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H10a2 2 0 0 1-2-2V10a2 2 0 0 1 2-2zM4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2";
    pub const CHECK: &str = "M20 6 9 17l-5-5";
    pub const PAUSE: &str = "M15 4h2a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1h-2a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM7 4h2a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1z";
    pub const PLAY: &str = "M6 3l14 9-14 9z";
    pub const SCREEN: &str = "M4 3h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM8 21h8M12 17v4";
    pub const APP: &str = "M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM10 4v4M2 8h20M6 4v4";
    pub const QUALITY: &str = "M21 4h-7M10 4H3M21 12h-9M8 12H3M21 20h-5M12 20H3M14 2v4M8 10v4M16 18v4";
    pub const LANG: &str = "m5 8 6 6M4 14l6-6 2-3M2 5h12M7 2h1M22 22l-5-10-5 10M14 18h6";
    pub const MOUSE: &str = "M4.037 4.688a.495.495 0 0 1 .651-.651l16 6.5a.5.5 0 0 1-.063.947l-6.124 1.58a2 2 0 0 0-1.438 1.435l-1.579 6.126a.5.5 0 0 1-.947.063z";
    pub const BELL: &str = "M10.268 21a2 2 0 0 0 3.464 0M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326";
    pub const GITHUB: &str = "M15 22v-4a4.8 4.8 0 0 0-1-3.5c3 0 6-2 6-5.5.08-1.25-.27-2.48-1-3.5.28-1.15.28-2.35 0-3.5 0 0-1 0-3 1.5-2.64-.5-5.36-.5-8 0C6 2 5 2 5 2c-.3 1.15-.3 2.35 0 3.5A5.403 5.403 0 0 0 4 9c0 3.5 3 5.5 6 5.5-.39.49-.68 1.05-.85 1.65-.17.6-.22 1.23-.15 1.85v4M9 18c-4.51 2-5-2-7-2";
    pub const DOCK: &str = "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM3 15h18";
    pub const WAVES: &str = "M2 10v3M6 6v11M10 3v18M14 8v7M18 5v13M22 10v3";
}
const LOGO_FEATHER: &str = "M49 13C31 13 19 23 18 40l-5 11 4 1 5-9c17 1 27-11 27-30z";
const LOGO_QUILL: &str = "M20 45C25 34 32 27 41 21";

/// Decoupe un chemin SVG en commandes et nombres.
fn tokens(d: &str) -> Vec<(char, Vec<f32>)> {
    let mut v: Vec<(char, Vec<f32>)> = Vec::new();
    let mut n = String::new();
    let flush = |n: &mut String, v: &mut Vec<(char, Vec<f32>)>| {
        if let (Ok(x), Some(l)) = (n.parse(), v.last_mut()) {
            l.1.push(x);
        }
        n.clear();
    };
    for c in d.chars() {
        match c {
            '0'..='9' => n.push(c),
            '.' => {
                if n.contains('.') {
                    flush(&mut n, &mut v);
                }
                n.push(c);
            }
            '-' => {
                flush(&mut n, &mut v);
                n.push(c);
            }
            c => {
                flush(&mut n, &mut v);
                if c.is_ascii_alphabetic() {
                    v.push((c, Vec::new()));
                }
            }
        }
    }
    flush(&mut n, &mut v);
    v
}

unsafe fn geometry(f: &ID2D1Factory, d: &str) -> Result<ID2D1PathGeometry> {
    let g = f.CreatePathGeometry()?;
    let s = g.Open()?;
    let (mut p, mut start, mut open) = ((0f32, 0f32), (0f32, 0f32), false);
    for (cmd, n) in tokens(d) {
        let o = |p: (f32, f32)| if cmd.is_ascii_lowercase() { p } else { (0.0, 0.0) };
        match cmd.to_ascii_uppercase() {
            'M' | 'L' => {
                for (i, c) in n.chunks_exact(2).enumerate() {
                    let b = o(p);
                    p = (b.0 + c[0], b.1 + c[1]);
                    if i == 0 && cmd.eq_ignore_ascii_case(&'M') {
                        if open {
                            s.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        s.BeginFigure(at(p.0, p.1), D2D1_FIGURE_BEGIN_FILLED);
                        (start, open) = (p, true);
                    } else {
                        s.AddLine(at(p.0, p.1));
                    }
                }
            }
            'H' => n.iter().for_each(|x| {
                p.0 = o(p).0 + x;
                s.AddLine(at(p.0, p.1));
            }),
            'V' => n.iter().for_each(|y| {
                p.1 = o(p).1 + y;
                s.AddLine(at(p.0, p.1));
            }),
            'C' => {
                for c in n.chunks_exact(6) {
                    let b = o(p);
                    p = (b.0 + c[4], b.1 + c[5]);
                    s.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: at(b.0 + c[0], b.1 + c[1]),
                        point2: at(b.0 + c[2], b.1 + c[3]),
                        point3: at(p.0, p.1),
                    });
                }
            }
            'A' => {
                for c in n.chunks_exact(7) {
                    let b = o(p);
                    p = (b.0 + c[5], b.1 + c[6]);
                    s.AddArc(&D2D1_ARC_SEGMENT {
                        point: at(p.0, p.1),
                        size: D2D_SIZE_F { width: c[0], height: c[1] },
                        rotationAngle: c[2],
                        sweepDirection: D2D1_SWEEP_DIRECTION(c[4] as i32),
                        arcSize: D2D1_ARC_SIZE(c[3] as i32),
                    });
                }
            }
            _ if open => {
                s.EndFigure(D2D1_FIGURE_END_CLOSED);
                (p, open) = (start, false);
            }
            _ => {}
        }
    }
    if open {
        s.EndFigure(D2D1_FIGURE_END_OPEN);
    }
    s.Close()?;
    Ok(g)
}

struct Gfx {
    d2d: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    dw: IDWriteFactory,
    fonts: Option<IDWriteFontCollection>,
    round: ID2D1StrokeStyle,
    /// Chiffres de meme largeur : les compteurs ne tremblent pas.
    digits: IDWriteTypography,
    formats: RefCell<HashMap<Font, (IDWriteTextFormat, IDWriteInlineObject)>>,
    shapes: RefCell<HashMap<&'static str, ID2D1PathGeometry>>,
    used: Cell<Instant>,
}

/// Geist (licence OFL, assets/fonts), lue depuis l'exe : rien a installer.
unsafe fn embedded(dw: &IDWriteFactory) -> Result<IDWriteFontCollection> {
    let f: IDWriteFactory5 = dw.cast()?;
    let loader = f.CreateInMemoryFontFileLoader()?;
    f.RegisterFontFileLoader(&loader)?;
    let set = f.CreateFontSetBuilder()?;
    for d in crate::http::FONTS {
        let file = loader.CreateInMemoryFontFileReference(&f, d.as_ptr() as _, d.len() as u32, None)?;
        set.AddFontFile(&file)?;
    }
    f.CreateFontCollectionFromFontSet(&set.CreateFontSet()?)?.cast()
}

impl Gfx {
    unsafe fn new() -> Result<Self> {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let rt = d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            ..Default::default()
        })?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let round = d2d.CreateStrokeStyle(
            &D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            },
            None,
        )?;
        let digits = dw.CreateTypography()?;
        for t in [DWRITE_FONT_FEATURE_TAG_KERNING, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES] {
            digits.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: t, parameter: 1 })?;
        }
        let fonts = embedded(&dw).inspect_err(|e| log!("police : {e}")).ok();
        Ok(Self { d2d, rt, dw, fonts, round, digits, formats: Default::default(), shapes: Default::default(), used: Cell::new(Instant::now()) })
    }

    unsafe fn format(&self, f: Font) -> Result<(IDWriteTextFormat, IDWriteInlineObject)> {
        if let Some(x) = self.formats.borrow().get(&f) {
            return Ok(x.clone());
        }
        let (size, weight, _) = f.style();
        let name: PCWSTR = if self.fonts.is_some() { w!("Geist") } else { w!("Segoe UI") };
        let t = self.dw.CreateTextFormat(
            name, self.fonts.as_ref(), weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""),
        )?;
        let dots = self.dw.CreateEllipsisTrimmingSign(&t)?;
        self.formats.borrow_mut().insert(f, (t.clone(), dots.clone()));
        Ok((t, dots))
    }

    unsafe fn shape(&self, d: &'static str) -> Result<ID2D1PathGeometry> {
        if let Some(g) = self.shapes.borrow().get(d) {
            return Ok(g.clone());
        }
        let g = geometry(&self.d2d, d)?;
        self.shapes.borrow_mut().insert(d, g.clone());
        Ok(g)
    }
}

thread_local!(static GFX: RefCell<Option<Gfx>> = const { RefCell::new(None) });

/// A appeler avant la fin du programme : libere pendant l'arret de Windows, Direct2D se bloque.
pub fn release() {
    GFX.with(|g| g.take());
}

/// Rend la memoire du moteur de dessin (5 Mo) apres quelques secondes sans rien dessiner ;
/// le recreer prend quelques millisecondes.
pub fn rest() {
    GFX.with(|g| {
        if let Ok(mut g) = g.try_borrow_mut() {
            g.take_if(|g| g.used.get().elapsed().as_secs() >= 3);
        }
    })
}

/// Dessine dans `dc` (w x h pixels) ; Direct2D copie le resultat d'un coup, sans scintillement.
pub unsafe fn paint(dc: HDC, w: i32, h: i32, dpi: u32, f: impl FnOnce(&Canvas)) {
    GFX.with(|g| {
        let Ok(mut g) = g.try_borrow_mut() else { return };
        if g.is_none() {
            *g = Gfx::new().inspect_err(|e| log!("dessin : {e}")).ok();
        }
        let Some(x) = g.as_ref() else { return };
        x.used.set(Instant::now());
        let _ = x.rt.BindDC(dc, &RECT { left: 0, top: 0, right: w, bottom: h });
        x.rt.SetDpi(dpi as f32, dpi as f32);
        x.rt.BeginDraw();
        x.rt.SetTransform(&Matrix3x2::identity());
        f(&Canvas { g: x, k: dpi as f32 / 96.0 });
        if x.rt.EndDraw(None, None).is_err() {
            *g = None; // tout sera recree au prochain dessin
        }
    })
}

pub struct Canvas<'a> {
    g: &'a Gfx,
    pub k: f32,
}

fn rounded([x, y, w, h]: [f32; 4], r: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: rect([x, y, w, h]), radiusX: r, radiusY: r }
}

impl Canvas<'_> {
    unsafe fn brush(&self, c: u32) -> Option<ID2D1SolidColorBrush> {
        self.g.rt.CreateSolidColorBrush(&color(c), None).ok()
    }
    unsafe fn stops(&self, a: u32, b: u32) -> Option<ID2D1GradientStopCollection> {
        let s = [D2D1_GRADIENT_STOP { position: 0.0, color: color(a) }, D2D1_GRADIENT_STOP { position: 1.0, color: color(b) }];
        self.g.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()
    }
    /// Degrade vertical, de `y0` a `y1`.
    unsafe fn vertical(&self, y0: f32, y1: f32, a: u32, b: u32) -> Option<ID2D1Brush> {
        let p = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: at(0.0, y0), endPoint: at(0.0, y1) };
        self.g.rt.CreateLinearGradientBrush(&p, None, &self.stops(a, b)?).ok()?.cast().ok()
    }
    /// Decale le dessin : un bouton peint ainsi le fond de la fenetre qui se trouve derriere lui.
    pub unsafe fn shift(&self, x: f32, y: f32) {
        self.g.rt.SetTransform(&Matrix3x2::translation(x, y));
    }
    /// Fond de la fenetre : gris presque noir, a peine rechauffe en haut par le jaune du logo.
    pub unsafe fn backdrop(&self, w: f32, h: f32) {
        let all = rect([0.0, 0.0, w, h]);
        if let Some(b) = self.vertical(0.0, h * 0.7, BG_TOP, BG) {
            self.g.rt.FillRectangle(&all, &b);
        }
        let glow = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: at(w / 2.0, -40.0),
            gradientOriginOffset: at(0.0, 0.0),
            radiusX: w * 0.8,
            radiusY: 260.0,
        };
        let b = self.stops(fade(ACCENT, 0.06), fade(ACCENT, 0.0)).and_then(|s| self.g.rt.CreateRadialGradientBrush(&glow, None, &s).ok());
        if let Some(b) = b {
            self.g.rt.FillRectangle(&all, &b);
        }
    }
    /// Bords cales sur les pixels : les traits fins restent nets a toutes les echelles.
    fn snap(&self, [x, y, w, h]: [f32; 4]) -> [f32; 4] {
        let s = |v: f32| (v * self.k).round() / self.k;
        [s(x), s(y), s(x + w) - s(x), s(y + h) - s(y)]
    }
    /// Epaisseur d'un trait fin : un pixel, deux sur les ecrans tres denses.
    fn hair(&self) -> f32 {
        self.k.floor().max(1.0) / self.k
    }
    pub unsafe fn round(&self, r: [f32; 4], radius: f32, fill: u32) {
        if let Some(b) = self.brush(fill) {
            self.g.rt.FillRoundedRectangle(&rounded(self.snap(r), radius), &b);
        }
    }
    pub unsafe fn gradient(&self, r: [f32; 4], radius: f32, top: u32, bottom: u32) {
        if let Some(b) = self.vertical(r[1], r[1] + r[3], top, bottom) {
            self.g.rt.FillRoundedRectangle(&rounded(self.snap(r), radius), &b);
        }
    }
    /// Trait fin a l'interieur du cadre, d'une couleur en haut a une autre en bas.
    pub unsafe fn outline(&self, r: [f32; 4], radius: f32, top: u32, bottom: u32) {
        let ([x, y, w, h], t) = (self.snap(r), self.hair());
        let r = [x + t / 2.0, y + t / 2.0, w - t, h - t];
        if let Some(b) = self.vertical(y, y + h, top, bottom) {
            self.g.rt.DrawRoundedRectangle(&rounded(r, (radius - t / 2.0).max(0.0)), &b, t, None);
        }
    }
    pub unsafe fn card(&self, r: [f32; 4]) {
        self.gradient(r, 12.0, 0x0dff_ffff, 0x08ff_ffff);
        self.outline(r, 12.0, 0x1fff_ffff, 0x12ff_ffff);
    }
    pub unsafe fn line(&self, x: f32, y: f32, w: f32) {
        self.bar([x, y, w, self.hair()]);
    }
    pub unsafe fn upright(&self, x: f32, y: f32, h: f32) {
        self.bar([x, y, self.hair(), h]);
    }
    unsafe fn bar(&self, r: [f32; 4]) {
        if let Some(b) = self.brush(LINE) {
            self.g.rt.FillRectangle(&rect(self.snap(r)), &b);
        }
    }
    pub unsafe fn dot(&self, x: f32, y: f32, d: f32, c: u32) {
        if let Some(b) = self.brush(c) {
            let r = d / 2.0;
            self.g.rt.FillEllipse(&D2D1_ELLIPSE { point: at(x + r, y + r), radiusX: r, radiusY: r }, &b);
        }
    }

    pub unsafe fn text(&self, s: &str, f: Font, c: u32, r: [f32; 4], a: Align) {
        self.write(s, f, c, r, a, false);
    }
    /// Texte sur plusieurs lignes, aligne en haut.
    pub unsafe fn para(&self, s: &str, f: Font, c: u32, r: [f32; 4], a: Align) {
        self.write(s, f, c, r, a, true);
    }
    unsafe fn write(&self, s: &str, f: Font, c: u32, [x, y, w, h]: [f32; 4], a: Align, wrap: bool) {
        let go = || -> Result<()> {
            let t: Vec<u16> = s.encode_utf16().collect();
            let all = DWRITE_TEXT_RANGE { startPosition: 0, length: t.len() as u32 };
            let (format, dots) = self.g.format(f)?;
            let l = self.g.dw.CreateTextLayout(&t, &format, w, h)?;
            l.SetTextAlignment(match a {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            l.SetTypography(&self.g.digits, all)?;
            l.cast::<IDWriteTextLayout1>()?.SetCharacterSpacing(0.0, f.style().2, 0.0, all)?;
            if wrap {
                l.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 17.0, 13.0)?;
            } else {
                l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                l.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &dots)?;
            }
            let b = self.g.rt.CreateSolidColorBrush(&color(c), None)?;
            // Les emojis des titres de fenetre gardent leurs couleurs.
            self.g.rt.DrawTextLayout(at(x, y), &l, &b, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            Ok(())
        };
        if !s.is_empty() {
            let _ = go();
        }
    }

    unsafe fn scaled(&self, x: f32, y: f32, k: f32, f: impl FnOnce()) {
        let mut old = Matrix3x2::identity();
        self.g.rt.GetTransform(&mut old);
        self.g.rt.SetTransform(&(Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y } * old));
        f();
        self.g.rt.SetTransform(&old);
    }
    /// Icone de cote `d`, centree dans `r`.
    pub unsafe fn icon(&self, shape: &'static str, c: u32, [x, y, w, h]: [f32; 4], d: f32) {
        let (Ok(g), Some(b)) = (self.g.shape(shape), self.brush(c)) else { return };
        let k = d / 24.0;
        self.scaled(x + (w - d) / 2.0, y + (h - d) / 2.0, k, || self.g.rt.DrawGeometry(&g, &b, 1.4 / k, &self.g.round));
    }
    pub unsafe fn logo(&self, x: f32, y: f32, d: f32) {
        let (Ok(feather), Ok(quill)) = (self.g.shape(LOGO_FEATHER), self.g.shape(LOGO_QUILL)) else { return };
        self.scaled(x, y, d / 64.0, || {
            self.gradient([0.0, 0.0, 64.0, 64.0], 15.0, 0xfff8_c573, 0xffec_a849);
            if let (Some(ink), Some(gold)) = (self.brush(0xff1b_1e24), self.brush(ACCENT)) {
                self.g.rt.FillGeometry(&feather, &ink, None);
                self.g.rt.DrawGeometry(&quill, &gold, 2.6, &self.g.round);
            }
        });
    }

    /// Courbe adoucie et son aire en degrade ; `v` entre 0 et 1, le plus recent a droite.
    pub unsafe fn spark(&self, v: &[f32], [x, y, w, h]: [f32; 4], slots: usize) {
        if v.len() < 2 {
            return;
        }
        let step = w / (slots - 1) as f32;
        let left = x + w - step * (v.len() - 1) as f32;
        let p: Vec<Vector2> = v.iter().enumerate().map(|(i, v)| at(left + i as f32 * step, y + (1.0 - v) * h)).collect();
        let trace = |area: bool| -> Result<ID2D1PathGeometry> {
            let g = self.g.d2d.CreatePathGeometry()?;
            let s = g.Open()?;
            s.BeginFigure(p[0], D2D1_FIGURE_BEGIN_FILLED);
            for a in p.windows(2) {
                // Tangentes horizontales : la courbe ne depasse jamais les mesures.
                let m = (a[0].X + a[1].X) / 2.0;
                s.AddBezier(&D2D1_BEZIER_SEGMENT { point1: at(m, a[0].Y), point2: at(m, a[1].Y), point3: a[1] });
            }
            if area {
                s.AddLine(at(x + w, y + h));
                s.AddLine(at(left, y + h));
            }
            s.EndFigure(if area { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            s.Close()?;
            Ok(g)
        };
        if let (Ok(g), Some(b)) = (trace(true), self.vertical(y, y + h, fade(ACCENT, 0.28), fade(ACCENT, 0.0))) {
            self.g.rt.FillGeometry(&g, &b, None);
        }
        if let (Ok(g), Some(b)) = (trace(false), self.brush(ACCENT)) {
            self.g.rt.DrawGeometry(&g, &b, 1.5, &self.g.round);
        }
    }
    /// QR code dans un carre clair de cote `d`, modules cales sur les pixels.
    pub unsafe fn qr(&self, q: &qrcodegen::QrCode, x: f32, y: f32, d: f32) {
        let [x, y, d, _] = self.snap([x, y, d, d]);
        self.round([x, y, d, d], 10.0, 0xfff7_f5f1);
        let n = q.size();
        let m = ((d * self.k) as i32 / (n + 5)).max(1) as f32 / self.k;
        let pad = (((d - m * n as f32) / 2.0) * self.k).round() / self.k;
        let Some(b) = self.brush(0xff14_1311) else { return };
        for j in 0..n {
            for i in (0..n).filter(|i| q.get_module(*i, j)) {
                self.g.rt.FillRectangle(&rect([x + pad + i as f32 * m, y + pad + j as f32 * m, m, m]), &b);
            }
        }
    }
    /// Photo d'ecran, coins arrondis.
    pub unsafe fn picture(&self, s: &Shot, x: f32, y: f32) {
        let go = || -> Result<()> {
            let p = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0 * self.k,
                dpiY: 96.0 * self.k,
            };
            let size = D2D_SIZE_U { width: s.w as u32, height: s.h as u32 };
            let bmp = self.g.rt.CreateBitmap(size, Some(s.data.as_ptr() as _), s.w as u32 * 4, &p)?;
            let place = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2::translation(x, y) };
            let b = self.g.rt.CreateBitmapBrush(&bmp, None, Some(&place))?;
            let r = [x, y, s.w as f32 / self.k, s.h as f32 / self.k];
            self.g.rt.FillRoundedRectangle(&rounded(r, 5.0), &b);
            Ok(())
        };
        let _ = go();
    }
}

/// Plus grand rectangle de proportions sw:sh, centre dans w x h.
pub fn centered(sw: i32, sh: i32, w: i32, h: i32) -> [i32; 4] {
    if sw <= 0 || sh <= 0 {
        return [0, 0, w, h];
    }
    let k = (w as f64 / sw as f64).min(h as f64 / sh as f64);
    let (a, b) = (((sw as f64 * k) as i32).max(1), ((sh as f64 * k) as i32).max(1));
    [(w - a) / 2, (h - b) / 2, a, b]
}

/// Photo reduite d'un ecran.
pub struct Shot {
    pub monitor: isize,
    pub w: i32,
    pub h: i32,
    data: Vec<u32>,
}

/// Photographie un ecran aux dimensions d'un cadre de w x h pixels.
pub unsafe fn screenshot(monitor: isize, w: i32, h: i32) -> Option<Shot> {
    let mut m = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(HMONITOR(monitor as _), &mut m).as_bool() {
        return None;
    }
    let r = m.rcMonitor;
    let (sw, sh) = (r.right - r.left, r.bottom - r.top);
    let [_, _, w, h] = centered(sw, sh, w, h);
    let screen = GetDC(None);
    let mem = CreateCompatibleDC(Some(screen));
    let bmp = CreateCompatibleBitmap(screen, w, h);
    let old = SelectObject(mem, bmp.into());
    SetStretchBltMode(mem, HALFTONE);
    let ok = StretchBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, sw, sh, SRCCOPY).as_bool();
    SelectObject(mem, old);
    let mut data = vec![0u32; (w * h) as usize];
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // de haut en bas
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let lines = GetDIBits(mem, bmp, 0, h as u32, Some(data.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);
    (ok && lines == h).then_some(Shot { monitor, w, h, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn apercu_garde_les_proportions() {
        assert_eq!(centered(1920, 1080, 160, 160), [0, 35, 160, 90]);
        assert_eq!(centered(0, 0, 10, 20), [0, 0, 10, 20]);
    }
    #[test]
    fn lit_les_chemins_svg() {
        let t = tokens("M11 4.702a.705.705 0 0 0-1.203-.498z");
        assert_eq!(t[1], ('a', vec![0.705, 0.705, 0.0, 0.0, 0.0, -1.203, -0.498]));
        assert_eq!(t[2], ('z', vec![]));
    }
    #[test]
    fn melange_les_couleurs() {
        assert_eq!(mix(0xff00_0000, 0xffff_ffff, 1.0), 0xffff_ffff);
        assert_eq!(fade(0x80ff_ffff, 0.5), 0x40ff_ffff);
    }
    #[test]
    fn la_police_integree_se_charge() {
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            assert_eq!(embedded(&dw).unwrap().GetFontFamilyCount(), 1);
        }
    }
}
