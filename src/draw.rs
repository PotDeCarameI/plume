//! Dessin : formes lissees par GDI+, texte par GDI. Coordonnees logiques (96 ppp).
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;

pub const BG: u32 = 0x0e1013; // 0xRRGGBB
pub const CARD: u32 = 0x16191e;
pub const LINE: u32 = 0x252a32;
pub const FIELD: u32 = 0x1f242b;
pub const HOVER: u32 = 0x2a303a;
pub const TEXT: u32 = 0xf0f2f5;
pub const DIM: u32 = 0x9aa3af;
pub const ACCENT: u32 = 0xf2b45a;
pub const ACCENT_HOVER: u32 = 0xffc673;
pub const ACCENT_DARK: u32 = 0x33291b;
pub const INK: u32 = 0x16181c;
pub const LIVE: u32 = 0xff6b5e;

pub fn rgb(c: u32) -> COLORREF {
    COLORREF((c & 0xff) << 16 | c & 0xff00 | c >> 16)
}

/// Premiere police installee de la liste (GDI remplace sans prevenir celles qui manquent).
unsafe fn face(names: &[PCWSTR]) -> PCWSTR {
    let dc = CreateCompatibleDC(None);
    let found = names.iter().copied().find(|n| {
        let f = CreateFontW(
            -12, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, *n,
        );
        let old = SelectObject(dc, f.into());
        let mut got = [0u16; 64];
        let len = GetTextFaceW(dc, Some(&mut got)).max(1) as usize - 1;
        SelectObject(dc, old);
        let _ = DeleteObject(f.into());
        got[..len] == *n.as_wide()
    });
    let _ = DeleteDC(dc);
    found.unwrap_or(names[names.len() - 1])
}

pub struct Fonts {
    pub text: HFONT,
    pub small: HFONT,
    pub bold: HFONT,
    pub big: HFONT,
    pub icon: HFONT,
    pub icon_small: HFONT,
}
impl Fonts {
    pub unsafe fn new(dpi: u32) -> Self {
        let body = face(&[w!("Segoe UI Variable Text"), w!("Segoe UI")]);
        let title = face(&[w!("Segoe UI Variable Display"), w!("Segoe UI")]);
        let icons = face(&[w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")]);
        let font = |px: i32, weight: i32, name: PCWSTR| {
            CreateFontW(
                -(px * dpi as i32 / 96), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY, 0, name,
            )
        };
        Self {
            text: font(14, 400, body),
            small: font(12, 400, body),
            bold: font(14, 600, body),
            big: font(22, 600, title),
            icon: font(18, 400, icons),
            icon_small: font(11, 400, icons),
        }
    }
}
impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.text, self.small, self.bold, self.big, self.icon, self.icon_small] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

pub struct Canvas {
    pub dc: HDC,
    g: *mut GpGraphics,
    pub k: f32,
}
impl Canvas {
    unsafe fn new(dc: HDC, dpi: u32) -> Self {
        let mut g = std::ptr::null_mut();
        GdipCreateFromHDC(dc, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        Self { dc, g, k: dpi as f32 / 96.0 }
    }
    pub fn px(&self, v: i32) -> i32 {
        (v as f32 * self.k).round() as i32
    }
    unsafe fn brush(&self, c: u32) -> *mut GpBrush {
        let mut b = std::ptr::null_mut();
        GdipCreateSolidFill(0xff00_0000 | c, &mut b);
        b as _
    }
    pub unsafe fn round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: u32, line: Option<u32>) {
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
            GdipCreatePen1(0xff00_0000 | c, k, UnitPixel, &mut pen);
            GdipDrawPath(self.g, pen, p);
            GdipDeletePen(pen);
        }
        GdipDeletePath(p);
    }
    pub unsafe fn card(&self, x: i32, y: i32, w: i32, h: i32) {
        self.round(x as f32, y as f32, w as f32, h as f32, 12.0, CARD, Some(LINE));
    }
    pub unsafe fn dot(&self, x: f32, y: f32, d: f32, c: u32) {
        let (b, k) = (self.brush(c), self.k);
        GdipFillEllipse(self.g, b, x * k, y * k, d * k, d * k);
        GdipDeleteBrush(b);
    }
    pub unsafe fn text(&self, s: &str, font: HFONT, c: u32, r: [i32; 4], align: DRAW_TEXT_FORMAT) {
        self.draw(s, font, c, r, align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    }
    /// Texte sur plusieurs lignes.
    pub unsafe fn para(&self, s: &str, font: HFONT, c: u32, r: [i32; 4], align: DRAW_TEXT_FORMAT) {
        self.draw(s, font, c, r, align | DT_WORDBREAK);
    }
    unsafe fn draw(&self, s: &str, font: HFONT, c: u32, [x, y, w, h]: [i32; 4], f: DRAW_TEXT_FORMAT) {
        let mut r = RECT { left: self.px(x), top: self.px(y), right: self.px(x + w), bottom: self.px(y + h) };
        let mut t: Vec<u16> = s.encode_utf16().collect();
        if t.is_empty() {
            return;
        }
        let old = SelectObject(self.dc, font.into());
        SetBkMode(self.dc, TRANSPARENT);
        SetTextColor(self.dc, rgb(c));
        DrawTextW(self.dc, &mut t, &mut r, f | DT_NOPREFIX);
        SelectObject(self.dc, old);
    }
    pub unsafe fn icon(&self, code: u16, font: HFONT, c: u32, r: [i32; 4]) {
        let s = String::from_utf16_lossy(&[code]);
        self.text(&s, font, c, r, DT_CENTER);
    }
    /// Courbe pleine ; `v` entre 0 et 1, le plus recent a droite.
    pub unsafe fn spark(&self, v: &[f32], [x, y, w, h]: [i32; 4], slots: usize) {
        if v.len() < 2 {
            return;
        }
        let (step, k) = (w as f32 / (slots - 1) as f32, self.k);
        let left = (x + w) as f32 - step * (v.len() - 1) as f32;
        let mut p: Vec<PointF> = v
            .iter()
            .enumerate()
            .map(|(i, v)| PointF { X: (left + i as f32 * step) * k, Y: (y as f32 + (1.0 - v) * h as f32) * k })
            .collect();
        let n = p.len() as i32;
        let base = (y + h) as f32 * k;
        p.push(PointF { X: (x + w) as f32 * k, Y: base });
        p.push(PointF { X: left * k, Y: base });
        let b = self.brush(ACCENT_DARK);
        GdipFillPolygon(self.g, b, p.as_ptr(), p.len() as i32, FillModeAlternate);
        GdipDeleteBrush(b);
        let mut pen = std::ptr::null_mut();
        GdipCreatePen1(0xff00_0000 | ACCENT, 1.5 * k, UnitPixel, &mut pen);
        GdipDrawLines(self.g, pen, p.as_ptr(), n);
        GdipDeletePen(pen);
    }
    /// QR code dans un carre blanc de cote `d`, modules cales sur les pixels.
    pub unsafe fn qr(&self, q: &qrcodegen::QrCode, x: i32, y: i32, d: i32) {
        self.round(x as f32, y as f32, d as f32, d as f32, 8.0, 0xffffff, None);
        let (n, side) = (q.size(), self.px(d));
        let m = (side / (n + 6)).max(1);
        let pad = (side - m * n) / 2;
        let (x, y) = (self.px(x) + pad, self.px(y) + pad);
        let b = CreateSolidBrush(rgb(0));
        for j in 0..n {
            for i in (0..n).filter(|i| q.get_module(*i, j)) {
                FillRect(self.dc, &RECT { left: x + i * m, top: y + j * m, right: x + (i + 1) * m, bottom: y + (j + 1) * m }, b);
            }
        }
        let _ = DeleteObject(b.into());
    }
    pub unsafe fn bitmap(&self, b: HBITMAP, x: i32, y: i32, w: i32, h: i32) {
        let mem = CreateCompatibleDC(Some(self.dc));
        let old = SelectObject(mem, b.into());
        let _ = BitBlt(self.dc, x, y, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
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
pub unsafe fn buffered(dc: HDC, w: i32, h: i32, dpi: u32, f: impl FnOnce(&Canvas)) {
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

pub unsafe fn fill(dc: HDC, r: &RECT, c: u32) {
    let b = CreateSolidBrush(rgb(c));
    FillRect(dc, r, b);
    let _ = DeleteObject(b.into());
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

/// Photo reduite d'un ecran, aux dimensions d'un cadre de w x h pixels.
pub unsafe fn screenshot(monitor: isize, w: i32, h: i32) -> Option<(HBITMAP, i32, i32)> {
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
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);
    if !ok {
        let _ = DeleteObject(bmp.into());
        return None;
    }
    Some((bmp, w, h))
}

#[cfg(test)]
mod tests {
    #[test]
    fn apercu_garde_les_proportions() {
        assert_eq!(super::centered(1920, 1080, 160, 160), [0, 35, 160, 90]);
        assert_eq!(super::centered(0, 0, 10, 20), [0, 0, 10, 20]);
    }
}
