//! Drawing: theme colours, text, icons and shapes on top of Direct2D's software renderer.
//! Software keeps the graphics driver out of the process, which is most of a small app's memory.

use crate::image::Dib;
use crate::settings;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use windows::core::{w, Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::Registry::*;
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self { Self { x, y, w, h } }
    pub fn right(&self) -> f32 { self.x + self.w }
    pub fn bottom(&self) -> f32 { self.y + self.h }
    pub fn contains(&self, p: (f32, f32)) -> bool { p.0 >= self.x && p.1 >= self.y && p.0 < self.right() && p.1 < self.bottom() }
    pub fn grow(&self, by: f32) -> Rect { Rect::new(self.x - by, self.y - by, self.w + by * 2.0, self.h + by * 2.0) }
    pub fn between(a: (f32, f32), b: (f32, f32)) -> Rect {
        Rect::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
    }
    fn d2d(&self) -> D2D_RECT_F { D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() } }
}

/// 0xAARRGGBB
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Color(pub u32);

impl Color {
    pub const fn rgb(v: u32) -> Color { Color(0xFF00_0000 | v) }
    pub fn alpha(self, a: f32) -> Color { Color((self.0 & 0xFF_FFFF) | ((a * 255.0) as u32) << 24) }
    /// From this color to another; `t` runs from 0 to 1.
    pub fn mix(self, to: Color, t: f32) -> Color {
        let part = |s: u32| { let (a, b) = ((self.0 >> s & 255) as f32, (to.0 >> s & 255) as f32); ((a + (b - a) * t).round() as u32) << s };
        Color(part(0) | part(8) | part(16) | part(24))
    }
    pub fn brightness(self) -> f32 {
        let c = |s: u32| ((self.0 >> s) & 255) as f32 / 255.0;
        c(16) * 0.3 + c(8) * 0.59 + c(0) * 0.11
    }
    /// Dark or white, whichever stands out against this color.
    pub fn contrast(self) -> Color { if self.brightness() > 0.55 { Color::rgb(0x1C1D1F) } else { Color::rgb(0xFFFFFF) } }

    /// Whether two colors are hard to tell apart.
    pub fn is_close(self, other: Color) -> bool { [16, 8, 0].iter().all(|s| ((self.0 >> s) & 255).abs_diff((other.0 >> s) & 255) < 40) }

    fn d2d(self) -> D2D1_COLOR_F {
        let c = |s: u32| ((self.0 >> s) & 255) as f32 / 255.0;
        D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a: c(24) }
    }
}

/// Neutral greys stay out of the way of the capture. The one accent, an orange,
/// only marks the part of the screen being captured or recorded.
pub struct Theme {
    pub dark: bool,
    pub surface: Color,
    pub canvas: Color,
    pub raised: Color,
    pub hover: Color,
    pub line: Color,
    pub text: Color,
    pub second: Color,
    pub muted: Color,
    pub record: Color,
}

pub const ACCENT: Color = Color::rgb(0xEB5E0B);
/// The capture frame while recording or when scrolling lost its place: a red that can't be taken for the accent.
pub const ALERT: Color = Color::rgb(0xE6003C);

const DARK: Theme = Theme {
    dark: true,
    surface: Color::rgb(0x252628), canvas: Color::rgb(0x18191A), raised: Color::rgb(0x34363A), hover: Color::rgb(0x2E3033),
    line: Color(0x1AFF_FFFF), text: Color::rgb(0xEEEEF0), second: Color::rgb(0xB4B6BB), muted: Color::rgb(0x8B8E95),
    record: Color::rgb(0xF0555A),
};

const LIGHT: Theme = Theme {
    dark: false,
    surface: Color::rgb(0xF8F8F9), canvas: Color::rgb(0xDFE0E3), raised: Color::rgb(0xE3E4E7), hover: Color::rgb(0xEDEEF0),
    line: Color(0x1F00_0000), text: Color::rgb(0x1D1E20), second: Color::rgb(0x505358), muted: Color::rgb(0x686B72),
    record: Color::rgb(0xCF3038),
};

pub fn theme() -> &'static Theme {
    let light = match (std::env::var("MOKASHOT_THEME").as_deref(), settings::theme()) {
        (Ok("light"), _) => true,
        (Ok("dark"), _) => false,
        (_, settings::Theme::Light) => true,
        (_, settings::Theme::Dark) => false,
        _ => {
            let mut v = 0u32;
            let mut n = 4u32;
            unsafe {
                let _ = RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                    w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n));
            }
            v == 1
        }
    };
    if light { &LIGHT } else { &DARK }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font { Body, Strong, Small, Title, Timer }

#[derive(Clone, Copy, PartialEq)]
pub enum Align { Left, Center }

struct Factories {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    fonts: HashMap<(Font, u32), IDWriteTextFormat>,
    round: ID2D1StrokeStyle,
    dashed: ID2D1StrokeStyle,
}

thread_local! { static FACTORIES: RefCell<Option<Factories>> = const { RefCell::new(None) }; }

fn stroke_style(f: &ID2D1Factory, dashes: Option<&[f32]>) -> Result<ID2D1StrokeStyle> {
    let p = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, dashCap: D2D1_CAP_STYLE_FLAT, lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0, dashStyle: if dashes.is_some() { D2D1_DASH_STYLE_CUSTOM } else { D2D1_DASH_STYLE_SOLID }, dashOffset: 0.0,
    };
    unsafe { f.CreateStrokeStyle(&p, dashes) }
}

fn with_factories<R>(f: impl FnOnce(&mut Factories) -> R) -> R {
    FACTORIES.with_borrow_mut(|slot| {
        let factories = slot.get_or_insert_with(|| unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).expect("Direct2D");
            Factories {
                dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).expect("DirectWrite"),
                fonts: HashMap::new(),
                round: stroke_style(&d2d, None).unwrap(),
                dashed: stroke_style(&d2d, Some(&[4.0, 4.0])).unwrap(),
                d2d,
            }
        });
        f(factories)
    })
}

/// Lets go of fonts and factories once no window needs them.
pub fn release() { FACTORIES.with_borrow_mut(|f| *f = None); }

fn format(size: f32, bold: bool, wrap: bool) -> IDWriteTextFormat {
    with_factories(|f| unsafe {
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        let t = f.dwrite.CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("")).unwrap();
        let _ = t.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
        t
    })
}

fn font(which: Font) -> IDWriteTextFormat {
    if let Some(f) = with_factories(|f| f.fonts.get(&(which, 0)).cloned()) { return f; }
    let made = match which {
        Font::Body => format(13.0, false, false),
        Font::Strong => format(13.0, true, false),
        Font::Small => format(12.0, false, true),
        Font::Title => format(14.0, true, false),
        Font::Timer => format(15.0, true, false),
    };
    with_factories(|f| f.fonts.insert((which, 0), made.clone()));
    made
}

pub fn text_layout(text: &str, format: &IDWriteTextFormat, max_w: f32) -> IDWriteTextLayout {
    let wide: Vec<u16> = text.encode_utf16().collect();
    with_factories(|f| unsafe { f.dwrite.CreateTextLayout(&wide, format, max_w, 100_000.0).unwrap() })
}

pub fn text_width(text: &str, which: Font) -> f32 {
    let mut m = DWRITE_TEXT_METRICS::default();
    unsafe { let _ = text_layout(text, &font(which), 100_000.0).GetMetrics(&mut m); }
    m.widthIncludingTrailingWhitespace.ceil()
}

/// The font for text drawn onto a capture.
pub fn note_format(size: f32) -> IDWriteTextFormat { format(size, true, false) }

/// Pixels plus the Direct2D target that draws on them.
pub struct Surface { pub dib: Dib, rt: ID2D1DCRenderTarget }

impl Surface {
    pub fn new(w: usize, h: usize) -> Result<Surface> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
            dpiX: 96.0, dpiY: 96.0, ..Default::default()
        };
        let rt = with_factories(|f| unsafe { f.d2d.CreateDCRenderTarget(&props) })?;
        Ok(Surface { dib: Dib::new(w, h)?, rt })
    }

    /// Draws with one unit equal to `scale` pixels.
    pub fn draw(&mut self, scale: f32, f: impl FnOnce(&Painter)) {
        let all = RECT { left: 0, top: 0, right: self.dib.w as i32, bottom: self.dib.h as i32 };
        unsafe {
            if self.rt.BindDC(self.dib.dc, &all).is_err() { return; }
            self.rt.BeginDraw();
            let base = Matrix3x2 { M11: scale, M12: 0.0, M21: 0.0, M22: scale, M31: 0.0, M32: 0.0 };
            self.rt.SetTransform(&base);
            self.rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            f(&Painter { rt: self.rt.cast().unwrap(), theme: theme(), opacity: Cell::new(1.0) });
            let _ = self.rt.EndDraw(None, None);
        }
    }
}

pub struct Painter { rt: ID2D1RenderTarget, pub theme: &'static Theme, opacity: Cell<f32> }

impl Painter {
    fn brush(&self, c: Color) -> ID2D1SolidColorBrush { unsafe { self.rt.CreateSolidColorBrush(&D2D1_COLOR_F { a: c.d2d().a * self.opacity.get(), ..c.d2d() }, None).unwrap() } }

    /// Draws shapes and text partly see-through, for things that are fading in.
    pub fn faded(&self, opacity: f32, f: impl FnOnce()) { let old = self.opacity.replace(opacity); f(); self.opacity.set(old); }

    pub fn fill(&self, r: Rect, c: Color) { unsafe { self.rt.FillRectangle(&r.d2d(), &self.brush(c)); } }

    pub fn round(&self, r: Rect, radius: f32, c: Color) {
        unsafe { self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }, &self.brush(c)); }
    }

    /// An outline drawn just inside the rectangle.
    pub fn outline(&self, r: Rect, radius: f32, width: f32, c: Color) {
        let r = r.grow(-width / 2.0);
        unsafe { self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }, &self.brush(c), width, None); }
    }

    /// A thin dashed outline just inside the rectangle, in a middle grey that stays quiet on light and dark.
    pub fn dashes(&self, r: Rect, radius: f32) {
        let r = Rect::new(r.x.round(), r.y.round(), r.w.round(), r.h.round());
        let style = with_factories(|f| f.dashed.clone());
        unsafe { self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.grow(-0.5).d2d(), radiusX: radius, radiusY: radius }, &self.brush(Color(0xD985_888E)), 1.0, &style); }
    }

    /// A rectangle outline centred on its edge, with rounded joins.
    pub fn frame(&self, r: Rect, width: f32, c: Color) {
        let style = with_factories(|f| f.round.clone());
        unsafe { self.rt.DrawRectangle(&r.d2d(), &self.brush(c), width, &style); }
    }

    pub fn circle(&self, center: (f32, f32), radius: f32, c: Color) {
        unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point: v(center), radiusX: radius, radiusY: radius }, &self.brush(c)); }
    }

    pub fn ring(&self, center: (f32, f32), radius: f32, width: f32, c: Color) {
        unsafe { self.rt.DrawEllipse(&D2D1_ELLIPSE { point: v(center), radiusX: radius, radiusY: radius }, &self.brush(c), width, None); }
    }

    pub fn line(&self, a: (f32, f32), b: (f32, f32), width: f32, c: Color) {
        let style = with_factories(|f| f.round.clone());
        unsafe { self.rt.DrawLine(v(a), v(b), &self.brush(c), width, &style); }
    }

    pub fn polyline(&self, points: &[(f32, f32)], closed: bool, width: Option<f32>, c: Color) {
        if points.len() < 2 { return; }
        let Ok(g) = path(|s| unsafe {
            s.BeginFigure(v(points[0]), if closed { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
            for p in &points[1..] { s.AddLine(v(*p)); }
            s.EndFigure(if closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
        }) else { return };
        self.geometry(&g, width, c);
    }

    fn geometry(&self, g: &ID2D1PathGeometry, width: Option<f32>, c: Color) {
        let style = with_factories(|f| f.round.clone());
        unsafe {
            match width {
                Some(w) => self.rt.DrawGeometry(g, &self.brush(c), w, &style),
                None => self.rt.FillGeometry(g, &self.brush(c), None),
            }
        }
    }

    pub fn text(&self, text: &str, which: Font, r: Rect, align: Align, c: Color) {
        let layout = text_layout(text, &font(which), r.w.max(1.0));
        unsafe {
            let _ = layout.SetMaxHeight(r.h);
            let _ = layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = layout.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING, Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            });
            self.rt.DrawTextLayout(v((r.x, r.y)), &layout, &self.brush(c), D2D1_DRAW_TEXT_OPTIONS_CLIP);
        }
    }

    pub fn layout(&self, layout: &IDWriteTextLayout, at: (f32, f32), c: Color) {
        unsafe { self.rt.DrawTextLayout(v(at), layout, &self.brush(c), D2D1_DRAW_TEXT_OPTIONS_NONE); }
    }

    pub fn clipped(&self, r: Rect, f: impl FnOnce()) {
        unsafe { self.rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED); f(); self.rt.PopAxisAlignedClip(); }
    }

    /// Draws in another coordinate system: `origin` is where its zero lands, in current units.
    pub fn within(&self, origin: (f32, f32), zoom: f32, f: impl FnOnce(&Painter)) {
        unsafe {
            let mut old = Matrix3x2::default();
            self.rt.GetTransform(&mut old);
            let m = Matrix3x2 { M11: old.M11 * zoom, M12: 0.0, M21: 0.0, M22: old.M22 * zoom, M31: old.M31 + origin.0 * old.M11, M32: old.M32 + origin.1 * old.M22 };
            self.rt.SetTransform(&m);
            f(self);
            self.rt.SetTransform(&old);
        }
    }

    /// Copies pixels in at `r`.
    pub fn pixels(&self, px: &[u32], w: usize, h: usize, r: Rect, smooth: bool) {
        if w == 0 || h == 0 { return; }
        let props = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE }, dpiX: 96.0, dpiY: 96.0 };
        unsafe {
            let Ok(b) = self.rt.CreateBitmap(D2D_SIZE_U { width: w as u32, height: h as u32 }, Some(px.as_ptr() as *const _), w as u32 * 4, &props) else { return };
            self.rt.DrawBitmap(&b, Some(&r.d2d()), 1.0, if smooth { D2D1_BITMAP_INTERPOLATION_MODE_LINEAR } else { D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR }, None);
        }
    }

    /// Draws an icon from the 20 x 20 set below, centred in `r`.
    pub fn icon(&self, i: Icon, r: Rect, c: Color) {
        let at = (r.x + (r.w - 20.0) / 2.0, r.y + (r.h - 20.0) / 2.0);
        self.within(at, 1.0, |p| for part in i.0.split('|') { p.icon_part(part, c); });
    }

    fn icon_part(&self, part: &str, c: Color) {
        let (solid, body) = match part.strip_prefix('*') { Some(b) => (true, b), None => (false, part) };
        let kind = body.as_bytes()[0];
        let n: Vec<f32> = body[1..].split_whitespace().filter_map(|t| t.parse().ok()).collect();
        match kind {
            b'O' if solid => self.circle((n[0], n[1]), n[2], c),
            b'O' => self.ring((n[0], n[1]), n[2], 1.5, c),
            b'R' if solid => self.round(Rect::new(n[0], n[1], n[2], n[3]), n[4], c),
            b'R' => self.outline(Rect::new(n[0], n[1], n[2], n[3]).grow(0.75), n[4], 1.5, c),
            // A quadratic curve: start, control, end, then more control and end pairs.
            b'Q' => {
                let Ok(g) = path(|s| unsafe {
                    s.BeginFigure(v((n[0], n[1])), D2D1_FIGURE_BEGIN_HOLLOW);
                    for q in n[2..].chunks_exact(4) { s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: v((q[0], q[1])), point2: v((q[2], q[3])) }); }
                    s.EndFigure(D2D1_FIGURE_END_OPEN);
                }) else { return };
                self.geometry(&g, Some(1.5), c);
            }
            _ => {
                let pts: Vec<_> = n.chunks_exact(2).map(|p| (p[0], p[1])).collect();
                self.polyline(&pts, solid || kind == b'P', if solid { None } else { Some(1.5) }, c);
            }
        }
    }
}

fn v(p: (f32, f32)) -> Vector2 { Vector2 { X: p.0, Y: p.1 } }

fn path(f: impl FnOnce(&ID2D1GeometrySink)) -> Result<ID2D1PathGeometry> {
    unsafe {
        let g = with_factories(|x| x.d2d.CreatePathGeometry())?;
        let s = g.Open()?;
        f(&s);
        s.Close()?;
        Ok(g)
    }
}

/// Icons share one 20 unit grid and one 1.5 stroke. Parts are separated by '|':
/// L open line, P closed shape, Q curve, O circle, R rounded box; '*' fills instead of outlining.
#[derive(Clone, Copy)]
pub struct Icon(&'static str);

impl Icon {
    pub const SELECT: Icon = Icon("P5 3.5 15.5 9.5 10.8 11 8.6 15.8");
    pub const CROP: Icon = Icon("L6 2.5 6 14 17.5 14|L2.5 6 14 6 14 17.5");
    pub const ARROW: Icon = Icon("L4.5 15.5 15 5|L8 4.5 15.5 4.5 15.5 12");
    pub const LINE: Icon = Icon("L4.5 15.5 15.5 4.5");
    pub const BOX: Icon = Icon("R4 5 12 10 1.5");
    pub const PEN: Icon = Icon("Q3.5 13 5 5 8.5 7 12 9 8.5 12.5 6.5 16 11 15.5 15.5 15 16.5 10.5");
    pub const TEXT: Icon = Icon("L4.5 6.5 4.5 4.5 15.5 4.5 15.5 6.5|L10 4.5 10 15.5|L8 15.5 12 15.5");
    pub const MARKER: Icon = Icon("P8 11.5 13.5 4 16.5 6.2 11 13.7|L8 11.5 6.5 14.5 8 15.6 11 13.7|L3.5 17 16.5 17");
    pub const HIDE: Icon = Icon("*R3.5 3.5 4 4 0.5|*R11.5 3.5 4 4 0.5|*R7.5 7.5 4 4 0.5|*R3.5 11.5 4 4 0.5|*R11.5 11.5 4 4 0.5");
    pub const UNDO: Icon = Icon("L7.5 4 4 7.5 7.5 11|Q4 7.5 11 7.5 13.5 7.5 16 7.8 16 11.2 16 15 11 15 9 15 9 15");
    pub const REDO: Icon = Icon("L12.5 4 16 7.5 12.5 11|Q16 7.5 9 7.5 6.5 7.5 4 7.8 4 11.2 4 15 9 15 11 15 11 15");
    pub const CLOSE: Icon = Icon("L5.5 5.5 14.5 14.5|L14.5 5.5 5.5 14.5");
    pub const PAUSE: Icon = Icon("*R5.5 4.5 3 11 1|*R11.5 4.5 3 11 1");
    pub const SPEAKER: Icon = Icon("P3.5 8 6 8 9.5 5 9.5 15 6 12 3.5 12|Q12 7.5 13.7 10 12 12.5|Q14.3 5.2 17.6 10 14.3 14.8");
    pub const SPEAKER_OFF: Icon = Icon("P3.5 8 6 8 9.5 5 9.5 15 6 12 3.5 12|L12.5 8 16.5 12|L16.5 8 12.5 12");
    pub const MIC: Icon = Icon("R8 3.5 4 8 2.5|Q5.2 9.5 5.2 14 10 14 14.8 14 14.8 9.5|L10 14 10 16.7|L7.5 16.7 12.5 16.7");
    pub const MIC_OFF: Icon = Icon("R8 3.5 4 8 2.5|Q5.2 9.5 5.2 14 10 14 14.8 14 14.8 9.5|L10 14 10 16.7|L7.5 16.7 12.5 16.7|L3.5 3.5 16.5 16.5");
    pub const TRASH: Icon = Icon("L4 6 16 6|L8 6 8 4 12 4 12 6|L5.5 6 6.3 16 13.7 16 14.5 6|L8.5 9 8.5 13|L11.5 9 11.5 13");
    pub const CHEVRON: Icon = Icon("L6.5 8.5 10 12 13.5 8.5");
}
