//! Малювання у стилі shadcn/ui: Direct2D + DirectWrite, палітра zinc, світла/темна тема за Windows.
//! Координати — у DIP (1/96 дюйма): рендер-таргет отримує DPI монітора й масштабує сам.

use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::HSTRING;
use windows::Win32::Foundation::{BOOL, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

// ------------------------------------------------------------------ кольори й тема

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);

impl Color {
    pub const fn hex(v: u32) -> Self {
        Color(((v >> 16) & 0xFF) as f32 / 255.0, ((v >> 8) & 0xFF) as f32 / 255.0, (v & 0xFF) as f32 / 255.0, 1.0)
    }
    pub fn alpha(self, a: f32) -> Self {
        Color(self.0, self.1, self.2, self.3 * a)
    }
    /// Змішування з іншим кольором (t = 0 → self, 1 → other).
    pub fn mix(self, o: Color, t: f32) -> Self {
        Color(self.0 + (o.0 - self.0) * t, self.1 + (o.1 - self.1) * t, self.2 + (o.2 - self.2) * t, self.3 + (o.3 - self.3) * t)
    }
    /// COLORREF (0x00BBGGRR) для DWM.
    pub fn colorref(self) -> u32 {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        c(self.0) | (c(self.1) << 8) | (c(self.2) << 16)
    }
    fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.0, g: self.1, b: self.2, a: self.3 }
    }
}

/// Токени shadcn/ui (тема zinc).
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    pub background: Color,
    pub foreground: Color,
    pub muted: Color,
    pub muted_fg: Color,
    pub border: Color,
    pub input: Color,
    pub primary: Color,
    pub primary_fg: Color,
    pub accent: Color,
    pub ring: Color,
    pub success: Color,
    pub warning: Color,
    pub destructive: Color,
}

impl Theme {
    pub fn dark() -> Self {
        Theme {
            dark: true,
            background: Color::hex(0x09090B),
            foreground: Color::hex(0xFAFAFA),
            muted: Color::hex(0x27272A),
            muted_fg: Color::hex(0xA1A1AA),
            border: Color::hex(0x27272A),
            input: Color::hex(0x27272A),
            primary: Color::hex(0xFAFAFA),
            primary_fg: Color::hex(0x18181B),
            accent: Color::hex(0x27272A),
            ring: Color::hex(0xD4D4D8),
            success: Color::hex(0x22C55E),
            warning: Color::hex(0xF59E0B),
            destructive: Color::hex(0xEF4444),
        }
    }

    pub fn light() -> Self {
        Theme {
            dark: false,
            background: Color::hex(0xFFFFFF),
            foreground: Color::hex(0x09090B),
            muted: Color::hex(0xF4F4F5),
            muted_fg: Color::hex(0x71717A),
            border: Color::hex(0xE4E4E7),
            input: Color::hex(0xE4E4E7),
            primary: Color::hex(0x18181B),
            primary_fg: Color::hex(0xFAFAFA),
            accent: Color::hex(0xF4F4F5),
            ring: Color::hex(0x18181B),
            success: Color::hex(0x16A34A),
            warning: Color::hex(0xD97706),
            destructive: Color::hex(0xDC2626),
        }
    }

    /// Тема застосунків Windows (Параметри → Персоналізація → Кольори).
    /// `SOUNDBOOSTER_THEME=light|dark` перевизначає (для розробки інтерфейсу).
    pub fn system() -> Self {
        match std::env::var("SOUNDBOOSTER_THEME").as_deref() {
            Ok("light") => return Self::light(),
            Ok("dark") => return Self::dark(),
            _ => {}
        }
        let light = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
            .map(|v| v != 0)
            .unwrap_or(false);
        if light {
            Self::light()
        } else {
            Self::dark()
        }
    }
}

// ------------------------------------------------------------------ геометрія

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

// ------------------------------------------------------------------ шрифти

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Font {
    Text,
    Display,
    Icon,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Normal,
    Medium,
    Semibold,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Гліфи Segoe Fluent Icons / Segoe MDL2 Assets.
pub mod icon {
    pub const SETTINGS: &str = "\u{E713}";
    pub const VOLUME: &str = "\u{E767}";
    pub const CLOSE: &str = "\u{E711}";
    pub const ADD: &str = "\u{E710}";
    pub const REMOVE: &str = "\u{E738}";
}

struct Shared {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    families: HashMap<Font, HSTRING>,
    formats: HashMap<(Font, u32, Weight), IDWriteTextFormat>,
}

thread_local! {
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn font_exists(dw: &IDWriteFactory, name: &str) -> bool {
    unsafe {
        let mut coll = None;
        if dw.GetSystemFontCollection(&mut coll, false).is_err() {
            return false;
        }
        let Some(coll) = coll else { return false };
        let (mut idx, mut exists) = (0u32, BOOL(0));
        coll.FindFamilyName(&HSTRING::from(name), &mut idx, &mut exists).is_ok() && exists.as_bool()
    }
}

fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> Option<R> {
    SHARED.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            unsafe {
                let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
                let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
                let pick = |names: &[&str]| {
                    HSTRING::from(*names.iter().find(|n| font_exists(&dw, n)).unwrap_or(&names[names.len() - 1]))
                };
                let families = HashMap::from([
                    (Font::Text, pick(&["Segoe UI Variable Text", "Segoe UI"])),
                    (Font::Display, pick(&["Segoe UI Variable Display", "Segoe UI"])),
                    (Font::Icon, pick(&["Segoe Fluent Icons", "Segoe MDL2 Assets"])),
                ]);
                *s = Some(Shared { d2d, dw, families, formats: HashMap::new() });
            }
        }
        s.as_mut().map(f)
    })
}

fn text_format(font: Font, size: f32, weight: Weight) -> Option<IDWriteTextFormat> {
    with_shared(|s| {
        let key = (font, (size * 10.0) as u32, weight);
        if let Some(f) = s.formats.get(&key) {
            return Some(f.clone());
        }
        let w = match weight {
            Weight::Normal => DWRITE_FONT_WEIGHT_NORMAL,
            Weight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
            Weight::Semibold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        };
        let fmt = unsafe {
            s.dw.CreateTextFormat(&s.families[&font], None, w, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, &HSTRING::from("uk-UA"))
                .ok()?
        };
        s.formats.insert(key, fmt.clone());
        Some(fmt)
    })
    .flatten()
}

// ------------------------------------------------------------------ поверхня вікна

/// Рендер-таргет одного вікна. Створюється при першому малюванні, перестворюється після втрати пристрою.
#[derive(Default)]
pub struct Surface {
    rt: Option<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush)>,
}

impl Surface {
    pub fn resize(&mut self, w: u32, h: u32) {
        if let Some((rt, _)) = &self.rt {
            unsafe {
                let _ = rt.Resize(&D2D_SIZE_U { width: w, height: h });
            }
        }
    }

    /// Малює вміст вікна; `dpi` — поточний DPI вікна (96 = 100%).
    pub fn paint(&mut self, hwnd: HWND, dpi: f32, theme: &Theme, f: impl FnOnce(&Canvas)) {
        if self.rt.is_none() {
            self.rt = Self::create(hwnd);
        }
        let Some((rt, brush)) = &self.rt else { return };
        let ok = unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.Clear(Some(&theme.background.d2d()));
            f(&Canvas { rt, brush, t: theme });
            rt.EndDraw(None, None).is_ok()
        };
        if !ok {
            self.rt = None; // D2DERR_RECREATE_TARGET: наступного разу створимо заново
        }
    }

    fn create(hwnd: HWND) -> Option<(ID2D1HwndRenderTarget, ID2D1SolidColorBrush)> {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_UNKNOWN, alphaMode: D2D1_ALPHA_MODE_UNKNOWN },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: (rc.right - rc.left).max(1) as u32, height: (rc.bottom - rc.top).max(1) as u32 },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        with_shared(|s| unsafe {
            let rt = s.d2d.CreateHwndRenderTarget(&props, &hprops).ok()?;
            let brush = rt.CreateSolidColorBrush(&Color(0.0, 0.0, 0.0, 1.0).d2d(), None).ok()?;
            Some((rt, brush))
        })
        .flatten()
    }
}

// ------------------------------------------------------------------ полотно

pub struct Canvas<'a> {
    rt: &'a ID2D1HwndRenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    pub t: &'a Theme,
}

impl Canvas<'_> {
    fn b(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c.d2d()) };
        self.brush
    }

    pub fn fill(&self, r: Rect, radius: f32, c: Color) {
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
            self.rt.FillRoundedRectangle(&rr, self.b(c));
        }
    }

    /// Рамка всередині `r` (як CSS border).
    pub fn stroke(&self, r: Rect, radius: f32, c: Color, width: f32) {
        let r = r.inset(width / 2.0);
        unsafe {
            let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius };
            self.rt.DrawRoundedRectangle(&rr, self.b(c), width, None);
        }
    }

    pub fn circle(&self, cx: f32, cy: f32, radius: f32, c: Color) {
        unsafe {
            let e = D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: radius, radiusY: radius };
            self.rt.FillEllipse(&e, self.b(c));
        }
    }

    pub fn ring(&self, cx: f32, cy: f32, radius: f32, c: Color, width: f32) {
        unsafe {
            let e = D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: radius, radiusY: radius };
            self.rt.DrawEllipse(&e, self.b(c), width, None);
        }
    }

    pub fn hline(&self, x0: f32, x1: f32, y: f32, c: Color) {
        self.fill(Rect::new(x0, y, x1 - x0, 1.0), 0.0, c);
    }

    /// Однорядковий текст, вертикально по центру `r`.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, s: &str, r: Rect, font: Font, size: f32, weight: Weight, c: Color, align: Align) {
        let Some(fmt) = text_format(font, size, weight) else { return };
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let _ = fmt.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            self.rt.DrawText(&w, &fmt, &r.d2d(), self.b(c), D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Ширина однорядкового тексту, DIP.
    pub fn measure(&self, s: &str, font: Font, size: f32, weight: Weight) -> f32 {
        let Some(fmt) = text_format(font, size, weight) else { return 0.0 };
        let w: Vec<u16> = s.encode_utf16().collect();
        with_shared(|sh| unsafe {
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let layout = sh.dw.CreateTextLayout(&w, &fmt, 10_000.0, 1_000.0).ok()?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m).ok()?;
            Some(m.widthIncludingTrailingWhitespace)
        })
        .flatten()
        .unwrap_or(0.0)
    }
}

// ------------------------------------------------------------------ DWM

/// Заокруглені кути й колір рамки (Windows 11), темний заголовок. На Windows 10 тихо ігнорується.
/// Повертає true, якщо система заокруглює кути сама.
pub fn style_window(hwnd: HWND, theme: &Theme, caption: bool) -> bool {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: i32 = 33;
    const DWMWA_BORDER_COLOR: i32 = 34;
    const DWMWA_CAPTION_COLOR: i32 = 35;
    const DWMWCP_ROUND: u32 = 2;
    let set = |attr: i32, v: u32| unsafe {
        DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(attr), &v as *const u32 as _, 4).is_ok()
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32);
    let rounded = set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    set(DWMWA_BORDER_COLOR, theme.border.colorref());
    if caption {
        set(DWMWA_CAPTION_COLOR, theme.background.colorref());
    }
    rounded
}
