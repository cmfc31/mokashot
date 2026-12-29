//! Windows, input and the handful of controls the app is made of.

use crate::gfx::*;
use crate::image::IRect;
use std::cell::RefCell;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// A window's behaviour. Return None to let Windows handle the message.
pub trait Handler {
    fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize>;
}

type Slot = RefCell<Box<dyn Handler>>;

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let c = &*(l.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, c.lpCreateParams as isize);
    }
    let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Slot;
    if slot.is_null() { return DefWindowProcW(hwnd, msg, w, l); }
    if msg == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(slot as *mut Slot));
        return DefWindowProcW(hwnd, msg, w, l);
    }
    // Messages that arrive while a handler is busy (inside a file dialog, say) get the default treatment.
    let answer = match (*slot).try_borrow_mut() { Ok(mut h) => h.message(hwnd, msg, w, l), Err(_) => None };
    match answer { Some(r) => LRESULT(r), None => DefWindowProcW(hwnd, msg, w, l) }
}

pub fn create(title: &str, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, r: IRect, handler: Box<dyn Handler>) -> HWND {
    unsafe {
        let module = GetModuleHandleW(None).unwrap();
        let class = w!("ScrollSnapWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: class,
            style: CS_DBLCLKS, hIcon: LoadIconW(Some(module.into()), PCWSTR(1 as *const u16)).unwrap_or_default(), ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly after the first time
        let slot: *mut Slot = Box::into_raw(Box::new(RefCell::new(handler)));
        CreateWindowExW(ex, class, &HSTRING::from(title), style, r.x, r.y, r.w, r.h, None, None, Some(module.into()), Some(slot as *const _)).expect("window")
    }
}

pub fn scale(hwnd: HWND) -> f32 { unsafe { GetDpiForWindow(hwnd).max(96) as f32 / 96.0 } }
pub fn redraw(hwnd: HWND) { unsafe { let _ = InvalidateRect(Some(hwnd), None, false); } }
pub fn close(hwnd: HWND) { unsafe { let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); } }
pub fn client(hwnd: HWND) -> (i32, i32) { let mut r = RECT::default(); unsafe { let _ = GetClientRect(hwnd, &mut r); } (r.right, r.bottom) }

pub fn point(l: LPARAM) -> (i32, i32) { ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32) }
pub fn key_down(k: VIRTUAL_KEY) -> bool { unsafe { GetKeyState(k.0 as i32) < 0 } }
pub fn cursor() -> (i32, i32) { let mut p = POINT::default(); unsafe { let _ = GetCursorPos(&mut p); } (p.x, p.y) }

/// Usable area of the monitor nearest a rectangle, without the taskbar.
pub fn work_area(near: IRect) -> IRect {
    unsafe {
        let r = RECT { left: near.x, top: near.y, right: near.right(), bottom: near.bottom() };
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut i);
        IRect::new(i.rcWork.left, i.rcWork.top, i.rcWork.right - i.rcWork.left, i.rcWork.bottom - i.rcWork.top)
    }
}

/// Matches the title bar to the app's own surface colour.
pub fn style_title(hwnd: HWND) {
    let t = theme();
    let swap = |c: Color| (c.0 & 0xFF) << 16 | (c.0 & 0xFF00) | (c.0 >> 16 & 0xFF);
    let (dark, back, text) = (t.dark as i32, swap(t.surface), swap(t.second));
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &back as *const _ as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &text as *const _ as *const _, 4);
    }
}

pub const FLOATING: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);

/// Rounds a borderless window and keeps it out of screenshots and recordings.
pub fn style_floating(hwnd: HWND) {
    let round = DWMWCP_ROUND.0;
    unsafe { let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4); }
    hide_from_capture(hwnd);
}

pub fn hide_from_capture(hwnd: HWND) {
    // Set SCROLLSNAP_SHOW_BARS to take pictures of the bars themselves.
    if std::env::var_os("SCROLLSNAP_SHOW_BARS").is_none() { unsafe { let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE); } }
}

/// Repaints a whole window through an off-screen surface.
pub fn paint(hwnd: HWND, surface: &mut Option<Surface>, prepare: impl FnOnce(&mut Surface), f: impl FnOnce(&Painter)) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let (w, h) = client(hwnd);
        if w > 0 && h > 0 {
            if surface.as_ref().map(|s| (s.dib.w, s.dib.h)) != Some((w as usize, h as usize)) { *surface = Surface::new(w as usize, h as usize).ok(); }
            if let Some(s) = surface {
                prepare(s);
                s.draw(scale(hwnd), f);
                let _ = BitBlt(dc, 0, 0, w, h, Some(s.dib.dc), 0, 0, SRCCOPY);
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look { Quiet, Raised, Primary }

/// Which control is under the pointer, pressed or focused. Rebuilt by every paint.
#[derive(Default)]
pub struct Controls {
    mouse: (f32, f32),
    hot: Option<u32>,
    pressed: Option<u32>,
    focus: Option<u32>,
    by_keyboard: bool,
    tracking: bool,
    items: RefCell<Vec<(u32, Rect, &'static str)>>,
    pub tip: Option<u32>,
}

const TIP_TIMER: usize = 0x71;

impl Controls {
    pub fn begin(&self) { self.items.borrow_mut().clear(); }

    pub fn add(&self, id: u32, r: Rect, tip: &'static str) { self.items.borrow_mut().push((id, r, tip)); }

    pub fn is_hot(&self, id: u32) -> bool { self.hot == Some(id) && (self.pressed.is_none() || self.pressed == Some(id)) }
    pub fn is_pressed(&self, id: u32) -> bool { self.pressed == Some(id) && self.hot == Some(id) }
    pub fn over_any(&self) -> bool { self.hot.is_some() }

    fn at(&self, p: (f32, f32)) -> Option<u32> { self.items.borrow().iter().rev().find(|i| i.1.contains(p)).map(|i| i.0) }

    /// Feeds a message to the controls. Returns the control that was activated.
    pub fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<u32> {
        let at = || { let (p, s) = (point(l), scale(hwnd)); (p.0 as f32 / s, p.1 as f32 / s) };
        match msg {
            WM_MOUSEMOVE => {
                self.mouse = at();
                if !self.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe { let _ = TrackMouseEvent(&mut t); }
                    self.tracking = true;
                }
                let now = self.at(self.mouse);
                if now != self.hot {
                    self.hot = now;
                    self.tip = None;
                    unsafe { if now.is_some() { SetTimer(Some(hwnd), TIP_TIMER, 450, None); } else { let _ = KillTimer(Some(hwnd), TIP_TIMER); } }
                    redraw(hwnd);
                }
            }
            WM_MOUSELEAVE => { self.tracking = false; if self.pressed.is_none() { self.hot = None; self.tip = None; redraw(hwnd); } }
            WM_TIMER if w.0 == TIP_TIMER => { unsafe { let _ = KillTimer(Some(hwnd), TIP_TIMER); } self.tip = self.hot; redraw(hwnd); }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.mouse = at();
                self.hot = self.at(self.mouse);
                self.pressed = self.hot;
                self.by_keyboard = false;
                self.tip = None;
                if self.pressed.is_some() { unsafe { SetCapture(hwnd); } redraw(hwnd); }
            }
            WM_LBUTTONUP => {
                if let Some(p) = self.pressed.take() {
                    unsafe { let _ = ReleaseCapture(); }
                    redraw(hwnd);
                    if self.at(at()) == Some(p) { return Some(p); }
                }
            }
            WM_KEYDOWN => {
                let ids: Vec<u32> = self.items.borrow().iter().map(|i| i.0).filter(|i| *i != 0).collect();
                match VIRTUAL_KEY(w.0 as u16) {
                    VK_TAB if !ids.is_empty() => {
                        let now = self.focus.and_then(|f| ids.iter().position(|i| *i == f));
                        let n = ids.len();
                        let next = match (now, key_down(VK_SHIFT)) { (None, false) => 0, (None, true) => n - 1, (Some(i), false) => (i + 1) % n, (Some(i), true) => (i + n - 1) % n };
                        self.focus = Some(ids[next]);
                        self.by_keyboard = true;
                        redraw(hwnd);
                    }
                    VK_SPACE | VK_RETURN if self.by_keyboard => return self.focus.filter(|f| ids.contains(f)),
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    pub fn release(&mut self) { self.pressed = None; }
    pub fn clear_focus(&mut self) { self.by_keyboard = false; self.focus = None; }
    pub fn keyboard_focus(&self) -> Option<u32> { if self.by_keyboard { self.focus } else { None } }

    fn focus_ring(&self, p: &Painter, id: u32, r: Rect, radius: f32) {
        if self.by_keyboard && self.focus == Some(id) { p.outline(r.grow(2.0), radius + 2.0, 1.5, p.theme.accent_ink); }
    }

    /// A button with an icon, a label, or both.
    #[allow(clippy::too_many_arguments)]
    pub fn button(&self, p: &Painter, id: u32, r: Rect, look: Look, icon: Option<Icon>, label: &str, tip: &'static str, enabled: bool) {
        let t = p.theme;
        if enabled { self.add(id, r, tip); }
        let (hot, down) = (enabled && self.is_hot(id), enabled && self.is_pressed(id));
        let (back, ink) = match look {
            Look::Primary => (Some(if down { t.muted } else if hot { t.second } else { t.text }), t.surface),
            Look::Raised => (Some(if hot && !down { t.hover } else { t.raised }), t.text),
            Look::Quiet => (if down { Some(t.raised) } else if hot { Some(t.hover) } else { None }, if hot { t.text } else { t.second }),
        };
        if let Some(b) = back { p.round(r, 6.0, b); }
        let ink = if enabled { ink } else { t.muted.alpha(0.45) };
        match (icon, label.is_empty()) {
            (Some(i), true) => p.icon(i, r, ink),
            (Some(i), false) => {
                let w = 20.0 + 6.0 + text_width(label, Font::Strong);
                let x = r.x + (r.w - w) / 2.0;
                p.icon(i, Rect::new(x, r.y, 20.0, r.h), ink);
                p.text(label, Font::Strong, Rect::new(x + 26.0, r.y, r.right() - x - 26.0, r.h), Align::Left, ink);
            }
            _ => p.text(label, Font::Strong, r, Align::Center, ink),
        }
        self.focus_ring(p, id, r, 6.0);
    }

    pub fn switch(&self, p: &Painter, id: u32, row: Rect, on: bool) {
        let t = p.theme;
        let r = Rect::new(row.right() - 40.0, row.y + (row.h - 20.0) / 2.0, 40.0, 20.0);
        self.add(id, row, "");
        if on { p.round(r, 10.0, t.text); } else { p.outline(r, 10.0, 1.5, if self.is_hot(id) { t.second } else { t.muted }); }
        let x = if on { r.right() - 10.0 } else { r.x + 10.0 };
        p.circle((x, r.y + 10.0), if self.is_hot(id) { 6.5 } else { 6.0 }, if on { t.surface } else { t.second });
        self.focus_ring(p, id, r, 10.0);
    }

    /// Side-by-side choices; option `i` has the id `first + i`.
    pub fn choice(&self, p: &Painter, first: u32, r: Rect, options: &[&str], picked: usize) {
        let t = p.theme;
        p.round(r, 6.0, t.canvas);
        let w = r.w / options.len() as f32;
        for (i, o) in options.iter().enumerate() {
            let cell = Rect::new(r.x + w * i as f32, r.y, w, r.h);
            let id = first + i as u32;
            self.add(id, cell, "");
            if i == picked { p.round(cell.grow(-2.0), 4.0, if t.dark { t.raised } else { Color::rgb(0xFFFFFF) }); }
            p.text(o, if i == picked { Font::Strong } else { Font::Body }, cell, Align::Center, if i == picked || self.is_hot(id) { t.text } else { t.second });
            self.focus_ring(p, id, cell.grow(-2.0), 4.0);
        }
    }

    /// The hint for the control under the pointer, drawn last so it sits on top.
    pub fn draw_tip(&self, p: &Painter, room: Rect) {
        let Some(id) = self.tip.filter(|t| self.hot == Some(*t)) else { return };
        let Some((_, at, text)) = self.items.borrow().iter().find(|i| i.0 == id).copied() else { return };
        if text.is_empty() { return; }
        let w = text_width(text, Font::Small) + 20.0;
        let x = (at.x + at.w / 2.0 - w / 2.0).clamp(room.x + 4.0, (room.right() - w - 4.0).max(room.x + 4.0));
        let y = if at.bottom() + 38.0 < room.bottom() { at.bottom() + 10.0 } else { at.y - 38.0 };
        let r = Rect::new(x, y, w, 28.0);
        p.round(r, 6.0, p.theme.surface);
        p.outline(r, 6.0, 1.0, p.theme.muted.alpha(0.5));
        p.text(text, Font::Small, r, Align::Center, p.theme.text);
    }
}

// ---- Running things later, outside any window's own message handling ----

type Job = Box<dyn FnOnce()>;

thread_local! {
    static JOBS: RefCell<Vec<(usize, Job)>> = const { RefCell::new(Vec::new()) };
    static RUNNER: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

struct Runner;

impl Handler for Runner {
    fn message(&mut self, _: HWND, _: u32, _: WPARAM, _: LPARAM) -> Option<isize> { None }
}

unsafe extern "system" fn run_job(hwnd: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(Some(hwnd), id);
    let job = JOBS.with_borrow_mut(|j| j.iter().position(|x| x.0 == id).map(|i| j.remove(i).1));
    if let Some(j) = job { j(); }
}

/// Runs `f` on this thread once the current message is done and `ms` have passed.
pub fn later(ms: u32, f: impl FnOnce() + 'static) {
    if RUNNER.get() == 0 {
        let h = create("", WS_POPUP, WS_EX_TOOLWINDOW, IRect::default(), Box::new(Runner));
        RUNNER.set(h.0 as isize);
    }
    thread_local! { static NEXT: std::cell::Cell<usize> = const { std::cell::Cell::new(1) }; }
    let id = NEXT.get();
    NEXT.set(id + 1);
    JOBS.with_borrow_mut(|j| j.push((id, Box::new(f))));
    unsafe { SetTimer(Some(HWND(RUNNER.get() as *mut _)), id, ms, Some(run_job)); }
}

pub fn run_messages() {
    unsafe {
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() { let _ = TranslateMessage(&m); DispatchMessageW(&m); }
    }
}

pub fn problem(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("ScrollSnap"), MB_ICONWARNING | MB_SETFOREGROUND); }
}

/// The outline around the area being captured. Clicks go through it and captures don't show it.
pub struct Outline { hwnd: HWND, color: std::rc::Rc<std::cell::Cell<u32>> }

struct OutlineWindow { color: std::rc::Rc<std::cell::Cell<u32>> }

impl Handler for OutlineWindow {
    fn message(&mut self, hwnd: HWND, msg: u32, _: WPARAM, _: LPARAM) -> Option<isize> {
        if msg != WM_PAINT { return None; }
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let c = self.color.get();
            let b = CreateSolidBrush(COLORREF((c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16 & 0xFF)));
            FillRect(dc, &ps.rcPaint, b);
            let _ = DeleteObject(b.into());
            let _ = EndPaint(hwnd, &ps);
        }
        Some(0)
    }
}

impl Outline {
    pub fn new(area: IRect, color: Color) -> Outline {
        let t = 2;
        let color = std::rc::Rc::new(std::cell::Cell::new(color.0));
        let ex = WINDOW_EX_STYLE(FLOATING.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0);
        let hwnd = create("", WS_POPUP, ex, IRect::new(area.x - t, area.y - t, area.w + t * 2, area.h + t * 2), Box::new(OutlineWindow { color: color.clone() }));
        unsafe {
            let ring = CreateRectRgn(0, 0, area.w + t * 2, area.h + t * 2);
            let hole = CreateRectRgn(t, t, area.w + t, area.h + t);
            CombineRgn(Some(ring), Some(ring), Some(hole), RGN_DIFF);
            let _ = DeleteObject(hole.into());
            SetWindowRgn(hwnd, Some(ring), false);
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            hide_from_capture(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Outline { hwnd, color }
    }
    pub fn set(&self, c: Color) { if self.color.replace(c.0) != c.0 { redraw(self.hwnd); } }
}

impl Drop for Outline { fn drop(&mut self) { close(self.hwnd); } }

/// A thread that may use Windows components.
pub fn worker(f: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    std::thread::spawn(move || unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); f(); CoUninitialize(); })
}
