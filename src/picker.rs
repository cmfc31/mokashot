//! Freezes the screen and lets the user drag an area, or click a window.

use crate::gfx::*;
use crate::image::{Dib, IRect, Image};
use crate::ui::{self, Handler};
use windows::core::BOOL;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

type Done = Box<dyn FnOnce(Option<(IRect, Image)>)>;

struct Picker {
    desktop: IRect,
    shot: Dib,
    dim: Dib,
    back: Surface,
    windows: Vec<IRect>,
    hint: &'static str,
    mouse: (i32, i32),
    from: Option<(i32, i32)>,
    area: IRect,
    done: Option<Done>,
}

/// Bounds of visible windows, front to back.
fn visible_windows() -> Vec<IRect> {
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> BOOL {
        let found = &mut *(l.0 as *mut Vec<IRect>);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() { return true.into(); }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        let mut name = [0u16; 32];
        let n = GetClassNameW(hwnd, &mut name) as usize;
        let name = String::from_utf16_lossy(&name[..n]);
        let through = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0;
        if cloaked != 0 || through || name == "Progman" || name == "WorkerW" { return true.into(); }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, 16).is_ok() && r.right - r.left > 40 && r.bottom - r.top > 30 {
            found.push(IRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top));
        }
        true.into()
    }
    let mut found = Vec::new();
    unsafe { let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize)); }
    found
}

pub fn desktop() -> IRect {
    unsafe { IRect::new(GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)) }
}

pub fn open(hint: &'static str, done: impl FnOnce(Option<(IRect, Image)>) + 'static) {
    let d = desktop();
    let (w, h) = (d.w as usize, d.h as usize);
    let (Ok(shot), Ok(mut dim), Ok(back)) = (Dib::new(w, h), Dib::new(w, h), Surface::new(w, h)) else { return done(None) };
    unsafe {
        let screen = GetDC(None);
        let _ = BitBlt(shot.dc, 0, 0, d.w, d.h, Some(screen), d.x, d.y, SRCCOPY);
        ReleaseDC(None, screen);
    }
    let src = shot.pixels();
    crate::image::parallel_rows(dim.pixels_mut(), w, |y, row| {
        // Half brightness: clearly set back, still readable.
        for (d, s) in row.iter_mut().zip(&src[y * w..]) { *d = (s >> 1) & 0x7F_7F7F; }
    });
    let c = ui::cursor();
    let windows = visible_windows();
    let mut p = Picker { desktop: d, shot, dim, back, windows, hint, mouse: (c.0 - d.x, c.1 - d.y), from: None, area: IRect::default(), done: Some(Box::new(done)) };
    p.area = p.window_at(p.mouse);
    let hwnd = ui::create("Mokashot area", WS_POPUP, WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0), d, Box::new(p));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

impl Picker {
    fn window_at(&self, p: (i32, i32)) -> IRect {
        let all = IRect::new(0, 0, self.desktop.w, self.desktop.h);
        self.windows.iter().map(|w| IRect::new(w.x - self.desktop.x, w.y - self.desktop.y, w.w, w.h))
            .find(|w| w.contains(p.0, p.1)).map_or(all, |w| w.intersect(&all))
    }

    fn finish(&mut self, hwnd: HWND, keep: bool) {
        let Some(done) = self.done.take() else { return };
        let picked = (keep && self.area.w >= 8 && self.area.h >= 8).then(|| {
            let a = self.area;
            let mut i = Image::new(a.w as usize, a.h as usize);
            let src = self.shot.pixels();
            for (y, row) in i.px.chunks_exact_mut(a.w as usize).enumerate() {
                let at = (a.y as usize + y) * self.shot.w + a.x as usize;
                row.copy_from_slice(&src[at..at + a.w as usize]);
            }
            (IRect::new(a.x + self.desktop.x, a.y + self.desktop.y, a.w, a.h), i)
        });
        unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
        ui::close(hwnd);
        ui::later(0, move || done(picked));
    }

    fn moved(&mut self, hwnd: HWND, p: (i32, i32)) {
        self.mouse = p;
        match self.from {
            Some(f) => {
                let r = IRect::new(f.0.min(p.0), f.1.min(p.1), (f.0 - p.0).abs(), (f.1 - p.1).abs());
                if r.w > 4 || r.h > 4 { self.area = r; }
            }
            None => self.area = self.window_at(p),
        }
        ui::redraw(hwnd);
    }

    fn paint(&mut self, hwnd: HWND) {
        let (w, h, a) = (self.desktop.w, self.desktop.h, self.area);
        let s = ui::scale(hwnd);
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let _ = BitBlt(self.back.dib.dc, 0, 0, w, h, Some(self.dim.dc), 0, 0, SRCCOPY);
            let _ = BitBlt(self.back.dib.dc, a.x, a.y, a.w, a.h, Some(self.shot.dc), a.x, a.y, SRCCOPY);

            // The loupe keeps out of the way by flipping sides near the screen edges.
            let (cells, zoom) = (15, (8.0 * s) as i32);
            let size = cells * zoom;
            let away = (22.0 * s) as i32;
            let label = (26.0 * s) as i32;
            let lx = if self.mouse.0 + away + size + 8 > w { self.mouse.0 - away - size } else { self.mouse.0 + away };
            let ly = if self.mouse.1 + away + size + label + 8 > h { self.mouse.1 - away - size - label } else { self.mouse.1 + away };
            SetStretchBltMode(self.back.dib.dc, COLORONCOLOR);
            let _ = StretchBlt(self.back.dib.dc, lx, ly, size, size, Some(self.shot.dc), self.mouse.0 - cells / 2, self.mouse.1 - cells / 2, cells, cells, SRCCOPY);

            let screen = ui::work_area(IRect::new(self.desktop.x + self.mouse.0, self.desktop.y + self.mouse.1, 1, 1));
            let (hint, dragging, mouse) = (self.hint, self.from.is_some(), self.mouse);
            let (dx, dy) = (self.desktop.x, self.desktop.y);
            self.back.draw(s, |p| {
                let t = p.theme;
                let f = |v: i32| v as f32 / s;
                let r = Rect::new(f(a.x), f(a.y), f(a.w), f(a.h));
                p.outline(r.grow(1.0), 0.0, 1.5, ACCENT);
                // Heavier corners, like the trim marks on a print.
                let n = 14f32.min(r.w / 3.0).min(r.h / 3.0);
                for (x, sx) in [(r.x, 1.0), (r.right(), -1.0)] {
                    for (y, sy) in [(r.y, 1.0), (r.bottom(), -1.0)] { p.polyline(&[(x, y + n * sy), (x, y), (x + n * sx, y)], false, Some(3.0), ACCENT); }
                }
                let l = Rect::new(f(lx), f(ly), f(size), f(size));
                let c = l.w / cells as f32;
                p.outline(Rect::new(l.x + c * 7.0, l.y + c * 7.0, c, c).grow(1.0), 0.0, 1.0, ACCENT);
                let strip = Rect::new(l.x, l.bottom(), l.w, f(label));
                p.fill(strip, t.surface);
                p.outline(Rect::new(l.x, l.y, l.w, l.h + strip.h).grow(1.0), 3.0, 1.0, t.muted);
                let text = if dragging { format!("{} × {}", a.w, a.h) } else { format!("{}, {}", mouse.0 + dx, mouse.1 + dy) };
                p.text(&text, Font::Strong, strip, Align::Center, t.text);
                if !dragging {
                    let hw = text_width(hint, Font::Body) + 32.0;
                    let r = Rect::new(f(screen.x - dx) + (f(screen.w) - hw) / 2.0, f(screen.y - dy) + 24.0, hw, 36.0);
                    if !r.contains((f(mouse.0), f(mouse.1))) { p.round(r, 8.0, t.surface); p.text(hint, Font::Body, r, Align::Center, t.text); }
                }
            });
            let _ = BitBlt(dc, 0, 0, w, h, Some(self.back.dib.dc), 0, 0, SRCCOPY);
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

impl Handler for Picker {
    fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
        match msg {
            WM_PAINT => self.paint(hwnd),
            WM_ERASEBKGND => return Some(1),
            WM_SETCURSOR => unsafe { SetCursor(LoadCursorW(None, IDC_CROSS).ok()); return Some(1); },
            WM_MOUSEMOVE => self.moved(hwnd, ui::point(l)),
            WM_LBUTTONDOWN => { self.from = Some(ui::point(l)); unsafe { SetCapture(hwnd); } }
            WM_LBUTTONUP if self.from.is_some() => {
                self.moved(hwnd, ui::point(l));
                self.from = None;
                unsafe { let _ = ReleaseCapture(); }
                if self.area.w < 8 || self.area.h < 8 { self.moved(hwnd, ui::point(l)); } else { self.finish(hwnd, true); }
            }
            WM_RBUTTONUP => self.finish(hwnd, false),
            WM_KEYDOWN => match VIRTUAL_KEY(w.0 as u16) {
                VK_ESCAPE => self.finish(hwnd, false),
                VK_RETURN if self.from.is_none() => self.finish(hwnd, true),
                // Arrow keys move the pointer one pixel at a time.
                k @ (VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN) => unsafe {
                    let c = ui::cursor();
                    let n = if ui::key_down(VK_SHIFT) { 10 } else { 1 };
                    let (dx, dy) = match k { VK_LEFT => (-n, 0), VK_RIGHT => (n, 0), VK_UP => (0, -n), _ => (0, n) };
                    let _ = SetCursorPos(c.0 + dx, c.1 + dy);
                },
                _ => {}
            },
            WM_CAPTURECHANGED => self.from = None,
            WM_ACTIVATE if w.0 & 0xFFFF == 0 => self.finish(hwnd, false),
            _ => return None,
        }
        Some(0)
    }
}
