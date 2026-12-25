// Colours, fonts and drawing. GDI+ draws the smooth shapes, GDI draws the text.
use std::cell::Cell;
use std::ptr::null_mut;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

// Colours are 0xRRGGBB.
#[derive(Clone, Copy, PartialEq)]
pub struct Theme {
    pub back: u32,
    pub text: u32,
    pub quiet: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub panel: u32,
    pub line: u32,
    pub dark: bool,
    pub contrast: bool,
}

const DARK: Theme = Theme {
    back: 0x12202B, text: 0xF1F5F7, quiet: 0x9FB3C0, accent: 0xFF7A4D, on_accent: 0x12202B, panel: 0x1B2F3D, line: 0x5E7686,
    dark: true, contrast: false,
};
const LIGHT: Theme = Theme {
    back: 0xEDF2F5, text: 0x152733, quiet: 0x4E626F, accent: 0xC9401A, on_accent: 0xFFFFFF, panel: 0xFFFFFF, line: 0x7F919C,
    dark: false, contrast: false,
};

thread_local! {
    static THEME: Cell<Theme> = const { Cell::new(DARK) };
    static FONTS: Cell<[isize; 8]> = const { Cell::new([0; 8]) };
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static TOKEN: Cell<usize> = const { Cell::new(0) };
}

pub fn theme() -> Theme {
    THEME.get()
}
pub fn scale() -> f32 {
    SCALE.get()
}
pub fn px(v: f32) -> i32 {
    (v * scale()).round() as i32
}

// Reads the Windows colours again. forced is only for test copies.
pub fn read_theme(forced: Option<&str>) {
    unsafe {
        let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
        let asked = SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some((&raw mut hc).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        if (asked.is_ok() && hc.dwFlags.contains(HCF_HIGHCONTRASTON)) || forced == Some("contrast") {
            let c = |i| swap(GetSysColor(i));
            let text = c(COLOR_WINDOWTEXT);
            return THEME.set(Theme {
                back: c(COLOR_WINDOW), text, quiet: text, accent: c(COLOR_HIGHLIGHT), on_accent: c(COLOR_HIGHLIGHTTEXT),
                panel: c(COLOR_WINDOW), line: text, dark: false, contrast: true,
            });
        }
        let (mut light, mut size) = (1u32, 4u32);
        let _ = RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some((&raw mut light).cast()), Some(&mut size));
        let dark = match forced {
            Some("flip") => !theme().dark,
            Some(name) => name == "dark",
            None => light == 0,
        };
        THEME.set(if dark { DARK } else { LIGHT });
    }
}

pub fn paint_title_bar(h: HWND) {
    let t = theme();
    let set = |what, value: u32| unsafe { let _ = DwmSetWindowAttribute(h, what, (&raw const value).cast(), 4); };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, t.dark as u32);
    // 0xFFFFFFFF gives the colour back to Windows.
    set(DWMWA_CAPTION_COLOR, if t.contrast { u32::MAX } else { swap(t.back) });
    set(DWMWA_TEXT_COLOR, if t.contrast { u32::MAX } else { swap(t.text) });
}

fn swap(c: u32) -> u32 {
    (c & 0xFF) << 16 | c & 0xFF00 | c >> 16 & 0xFF
}
pub fn mix(a: u32, b: u32, part: f32) -> u32 {
    let one = |shift: u32| {
        let (x, y) = ((a >> shift & 0xFF) as f32, (b >> shift & 0xFF) as f32);
        ((x + (y - x) * part) as u32) << shift
    };
    one(16) | one(8) | one(0)
}

// ---- Things that live only while the window is open ----

pub fn start() {
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    let mut token = 0;
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
    TOKEN.set(token);
}

pub fn stop() {
    free_fonts();
    let token = TOKEN.replace(0);
    if token != 0 {
        unsafe { GdiplusShutdown(token) };
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Font {
    Body,
    Small,
    Strong,
    Title,
    Code,
    Button,
    Link,
    Field,
}

fn free_fonts() {
    for f in FONTS.replace([0; 8]).into_iter().filter(|f| *f != 0) {
        unsafe { let _ = DeleteObject(HGDIOBJ(f as *mut _)); }
    }
}

fn have_font(name: &str) -> bool {
    unsafe {
        let dc = GetDC(None);
        let f = CreateFontW(-16, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, &HSTRING::from(name));
        let old = SelectObject(dc, f.into());
        let mut face = [0u16; 64];
        let n = GetTextFaceW(dc, Some(&mut face));
        SelectObject(dc, old);
        let _ = DeleteObject(f.into());
        ReleaseDC(None, dc);
        String::from_utf16_lossy(&face[..n.max(0) as usize]).trim_end_matches('\0') == name
    }
}

pub fn make_fonts(new_scale: f32) {
    free_fonts();
    SCALE.set(new_scale);
    // Windows 11 has the newer font. Windows 10 uses plain Segoe UI.
    let new = have_font("Segoe UI Variable Display Semib");
    let make = |size: f32, bold: bool, underline: bool| unsafe {
        let face = match (new, bold) {
            (true, true) => w!("Segoe UI Variable Display Semib"),
            (true, false) => w!("Segoe UI Variable Display"),
            _ => w!("Segoe UI"),
        };
        let weight = if bold && !new { 600 } else { 400 };
        CreateFontW(-px(size), 0, 0, 0, weight, 0, underline as u32, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, face).0 as isize
    };
    FONTS.set([
        make(14.5, false, false), make(13.5, false, false), make(13.5, true, false), make(25.0, true, false),
        make(46.0, true, false), make(14.5, true, false), make(13.5, false, true), make(15.0, false, false),
    ]);
}

pub fn font(f: Font) -> HFONT {
    HFONT(FONTS.get()[f as usize] as *mut _)
}

pub fn text_width(f: Font, text: &str) -> f32 {
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font(f).into());
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        size.cx as f32 / scale()
    }
}

pub fn text(dc: HDC, f: Font, colour: u32, mut r: RECT, how: DRAW_TEXT_FORMAT, text: &str) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    unsafe {
        let old = SelectObject(dc, font(f).into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(swap(colour)));
        DrawTextW(dc, &mut wide, &mut r, how | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

// For WM_CTLCOLOR messages: a brush that belongs to Windows, so there is nothing to free.
pub fn control_brush(dc: HDC, back: u32) -> LRESULT {
    unsafe {
        SetTextColor(dc, COLORREF(swap(theme().text)));
        SetBkColor(dc, COLORREF(swap(back)));
        SetDCBrushColor(dc, COLORREF(swap(back)));
        LRESULT(GetStockObject(DC_BRUSH).0 as isize)
    }
}

pub fn fill(dc: HDC, r: &RECT, colour: u32) {
    unsafe {
        SetDCBrushColor(dc, COLORREF(swap(colour)));
        FillRect(dc, r, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}

// Draws into a picture in memory first and shows it in one go, so nothing flickers.
// Inside, the top left corner of r is 0, 0.
pub fn buffered(dc: HDC, r: RECT, draw: impl FnOnce(HDC, RECT)) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let bitmap = CreateCompatibleBitmap(dc, w, h);
        let old = SelectObject(mem, bitmap.into());
        let inside = RECT { left: 0, top: 0, right: w, bottom: h };
        fill(mem, &inside, theme().back);
        draw(mem, inside);
        let _ = BitBlt(dc, r.left, r.top, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
    }
}

// Smooth shapes. All places and sizes are in units of 1/96 inch.
pub struct Canvas {
    g: *mut GpGraphics,
    pub alpha: u8,
}

impl Canvas {
    pub fn new(dc: HDC) -> Canvas {
        let mut g = null_mut();
        unsafe {
            GdipCreateFromHDC(dc, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        }
        Canvas { g, alpha: 255 }
    }

    fn brush(&self, colour: u32, use_it: impl FnOnce(*mut GpBrush)) {
        let mut b = null_mut();
        unsafe {
            GdipCreateSolidFill((self.alpha as u32) << 24 | colour, &mut b);
            use_it(b.cast());
            GdipDeleteBrush(b.cast());
        }
    }
    fn pen(&self, colour: u32, width: f32, use_it: impl FnOnce(*mut GpPen)) {
        let mut p = null_mut();
        unsafe {
            GdipCreatePen1((self.alpha as u32) << 24 | colour, width * scale(), UnitPixel, &mut p);
            GdipSetPenLineJoin(p, LineJoinRound);
            GdipSetPenStartCap(p, LineCapRound);
            GdipSetPenEndCap(p, LineCapRound);
            use_it(p);
            GdipDeletePen(p);
        }
    }
    fn round(r: Rect, radius: f32, use_it: impl FnOnce(*mut GpPath)) {
        let s = scale();
        let (x, y, w, h) = (r.x * s, r.y * s, r.w * s, r.h * s);
        let d = (radius * s * 2.0).min(w).min(h).max(0.1);
        let mut p = null_mut();
        unsafe {
            GdipCreatePath(FillModeWinding, &mut p);
            GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
            GdipClosePathFigure(p);
            use_it(p);
            GdipDeletePath(p);
        }
    }

    pub fn fill_round(&self, r: Rect, radius: f32, colour: u32) {
        self.brush(colour, |b| Self::round(r, radius, |p| unsafe { GdipFillPath(self.g, b, p); }));
    }
    pub fn draw_round(&self, r: Rect, radius: f32, colour: u32, width: f32) {
        self.pen(colour, width, |n| Self::round(r, radius, |p| unsafe { GdipDrawPath(self.g, n, p); }));
    }
    pub fn line(&self, a: (f32, f32), b: (f32, f32), colour: u32, width: f32) {
        let s = scale();
        self.pen(colour, width, |n| unsafe { GdipDrawLine(self.g, n, a.0 * s, a.1 * s, b.0 * s, b.1 * s); });
    }
    // A curve from a to b, pulled toward c.
    pub fn curve(&self, a: (f32, f32), c: (f32, f32), b: (f32, f32), colour: u32, width: f32) {
        let s = scale();
        let third = |p: (f32, f32)| ((p.0 + (c.0 - p.0) * 2.0 / 3.0) * s, (p.1 + (c.1 - p.1) * 2.0 / 3.0) * s);
        let (p, q) = (third(a), third(b));
        self.pen(colour, width, |n| unsafe { GdipDrawBezier(self.g, n, a.0 * s, a.1 * s, p.0, p.1, q.0, q.1, b.0 * s, b.1 * s); });
    }
    pub fn shape(&self, points: &[(f32, f32)], colour: u32) {
        let s = scale();
        let pts: Vec<PointF> = points.iter().map(|p| PointF { X: p.0 * s, Y: p.1 * s }).collect();
        self.brush(colour, |b| unsafe { GdipFillPolygon(self.g, b, pts.as_ptr(), pts.len() as i32, FillModeWinding); });
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.g); }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn grow(&self, by: f32) -> Rect {
        Rect::new(self.x - by, self.y - by, self.w + 2.0 * by, self.h + 2.0 * by)
    }
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn pixels(&self) -> RECT {
        RECT { left: px(self.x), top: px(self.y), right: px(self.right()), bottom: px(self.bottom()) }
    }
    pub fn from_pixels(r: RECT) -> Rect {
        let s = scale();
        Rect::new(r.left as f32 / s, r.top as f32 / s, (r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
    }
}

pub fn dark_scrollbars(h: HWND) {
    let name = if theme().dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
    unsafe { let _ = windows::Win32::UI::Controls::SetWindowTheme(h, name, None); }
}

