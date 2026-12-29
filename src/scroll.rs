//! Watches an area while the user scrolls it (or scrolls it for them), stitches what it sees,
//! and shows the strip growing beside it.

use crate::gfx::*;
use crate::image::{Grabber, IRect, Image};
use crate::stitch::{Step, Stitcher};
use crate::ui::{self, Controls, Handler, Look, Outline};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CHANGED: u32 = WM_APP + 1;
const FINISHED: u32 = WM_APP + 2;
const STRIP: (usize, usize) = (116, 236);

#[derive(Default)]
struct Shared {
    auto: AtomicBool,
    stop: AtomicBool,
    end_here: AtomicBool,
    lost: AtomicBool,
    below: AtomicUsize, // captured rows below what is on screen
    height: AtomicUsize,
    note: Mutex<&'static str>,
    preview: Mutex<Image>,
    window: AtomicUsize,
    result: Mutex<Option<Image>>,
}

fn sleep(ms: u64) { std::thread::sleep(Duration::from_millis(ms)); }

fn wheel(delta: i32) {
    let i = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { mouseData: delta as u32, dwFlags: MOUSEEVENTF_WHEEL, ..Default::default() } } };
    unsafe { SendInput(&[i], size_of::<INPUT>() as i32); }
}

/// Ignores something as small as a blinking caret.
fn same(a: &Image, b: &Image) -> bool {
    let allowed = a.px.len() / 7000;
    let mut differ = 0;
    for (p, q) in a.px.iter().step_by(7).zip(b.px.iter().step_by(7)) {
        if (p ^ q) & 0xFF_FFFF != 0 { differ += 1; if differ > allowed { return false; } }
    }
    true
}

struct Worker { area: IRect, shared: Arc<Shared>, stitch: Stitcher, eye: Grabber, parked: Option<(i32, i32)>, shown: (usize, Instant) }

impl Worker {
    fn stopped(&self) -> bool { self.shared.stop.load(Relaxed) }

    fn tell(&mut self, note: &'static str) {
        let mut news = std::mem::replace(&mut *self.shared.note.lock().unwrap(), note) != note;
        let (height, below) = (self.stitch.height(), self.stitch.below());
        news |= self.shared.height.swap(height, Relaxed) != height;
        news |= self.shared.below.swap(below, Relaxed) != below;
        // Shrinking the strip takes time that is better spent watching, so do it now and then.
        if self.shown.0 != height && self.shown.1.elapsed().as_millis() > 90 {
            *self.shared.preview.lock().unwrap() = self.stitch.tail(STRIP.0 * 2, STRIP.1 * 2);
            self.shown = (height, Instant::now());
            news = true;
        }
        if !news { return; }
        let h = self.shared.window.load(Relaxed);
        if h != 0 { unsafe { let _ = PostMessageW(Some(HWND(h as *mut _)), CHANGED, WPARAM(0), LPARAM(0)); } }
    }

    /// Waits for movement to begin (up to `patience`) and then for two equal frames in a row.
    fn settle(&mut self, before: Option<&Image>, patience: u64) -> Image {
        let start = Instant::now();
        let mut prev = self.eye.grab();
        let mut began = before.is_none().then(Instant::now);
        while !self.stopped() {
            sleep(16);
            let f = self.eye.grab();
            match began {
                None if !before.is_some_and(|b| same(&f, b)) => began = Some(Instant::now()),
                None => if start.elapsed().as_millis() as u64 > patience { return f; },
                Some(b) => if same(&f, &prev) || b.elapsed().as_millis() > 1500 { return f; },
            }
            prev = f;
        }
        prev
    }

    /// Parks the pointer over the area, but yields while the user is moving it.
    fn pointer_is_ours(&mut self) -> bool {
        let p = ui::cursor();
        if self.parked == Some(p) { return true; }
        if self.parked.is_some() {
            for _ in 0..12 { if self.stopped() { return false; } sleep(80); if ui::cursor() != p { return false; } }
            if !self.area.contains(p.0, p.1) { return false; } // probably on the panel
        }
        unsafe { let _ = SetCursorPos(self.area.x + self.area.w / 2, self.area.y + self.area.h / 2); }
        self.parked = Some(ui::cursor());
        sleep(50);
        true
    }

    fn run(mut self) {
        let before = ui::cursor();
        let first = self.settle(None, 0);
        self.stitch.add(first, 0);
        let mut note = if self.shared.auto.load(Relaxed) { "" } else { "Scroll the page, then press Done" };
        self.tell(note);
        // Wheel steps start small, then grow once the distance per step is known.
        let (mut delta, mut still, mut misses, mut moved) = (120, 0, 0, 0);
        while !self.stopped() {
            if !self.shared.auto.load(Relaxed) {
                let f = self.eye.grab();
                note = match self.stitch.add(f, 0) {
                    Step::NoMatch => "Lost track. Scroll back a little",
                    Step::AboveStart => "Above the start. Scroll down",
                    Step::Full => "Reached the size limit",
                    Step::NoChange => note,
                    _ => "",
                };
                self.shared.lost.store(note.starts_with("Lost"), Relaxed);
                self.tell(note);
                (self.parked, still, moved) = (None, 0, 0);
                sleep(8);
                continue;
            }
            if !self.pointer_is_ours() { self.tell("Waiting while you use the mouse"); sleep(60); continue; }
            let earlier = self.eye.grab();
            self.stitch.add(earlier.clone(), 0);
            wheel(-delta);
            let now = self.settle(Some(&earlier), if still == 0 { 400 } else { 900 });
            if self.stopped() { break; }
            match self.stitch.add(now, moved) {
                Step::Added | Step::Moved | Step::First => {
                    (still, misses, moved) = (0, 0, self.stitch.shift);
                    // Aim for just under half a screen per step so frames overlap well.
                    if moved > 0 {
                        let want = (delta as f64 / 120.0 * self.area.h as f64 * 0.42 / moved as f64).round() as i32 * 120;
                        let next = want.min(1200).min(delta * 3).max(delta.min(120));
                        moved = (moved as i64 * next as i64 / delta as i64) as i32;
                        delta = next;
                    }
                    self.tell("");
                }
                Step::NoChange => {
                    // If the mouse moved during the step, the wheel may have gone to another window.
                    if self.parked != Some(ui::cursor()) { continue; }
                    still += 1;
                    if still >= 3 { break; }
                }
                Step::Full => break,
                Step::NoMatch | Step::AboveStart => {
                    misses += 1;
                    if misses > 4 { self.shared.auto.store(false, Relaxed); misses = 0; note = "Lost track. Scroll back a little"; self.tell(note); continue; }
                    // Lost the overlap: go back and take smaller steps.
                    wheel(delta);
                    self.settle(None, 0);
                    delta = (delta / 2).max(40);
                    moved = 0;
                }
            }
        }
        if self.parked == Some(ui::cursor()) { unsafe { let _ = SetCursorPos(before.0, before.1); } }
        if self.shared.end_here.load(Relaxed) { self.stitch.end_here(); }
        *self.shared.result.lock().unwrap() = self.stitch.finish();
        let h = self.shared.window.load(Relaxed);
        unsafe { let _ = PostMessageW(Some(HWND(h as *mut _)), FINISHED, WPARAM(0), LPARAM(0)); }
    }
}

type Done = Box<dyn FnOnce(Option<Image>)>;

struct Panel { shared: Arc<Shared>, surface: Option<Surface>, controls: Controls, cancelled: bool, done: Option<Done>, automatic: bool, outline: Outline }

const DONE: u32 = 1;
const TOGGLE: u32 = 2;
const CANCEL: u32 = 3;
const END_HERE: u32 = 4;
const SIZE: (f32, f32) = (140.0, 374.0);

pub fn open(area: IRect, auto: bool, done: impl FnOnce(Option<Image>) + 'static) {
    let Ok(eye) = Grabber::new(area) else { return done(None) };
    let shared = Arc::new(Shared::default());
    shared.auto.store(auto, Relaxed);
    let panel = Panel { shared: shared.clone(), surface: None, controls: Controls::default(), cancelled: false, done: Some(Box::new(done)), automatic: auto, outline: Outline::new(area, AMBER) };
    let hwnd = ui::create("ScrollSnap scrolling capture", WS_POPUP, ui::FLOATING, IRect::new(area.x, area.y, 10, 10), Box::new(panel));
    ui::style_floating(hwnd);
    let s = ui::scale(hwnd);
    let (w, h, gap) = ((SIZE.0 * s) as i32, (SIZE.1 * s) as i32, (12.0 * s) as i32);
    let work = ui::work_area(area);
    let x = if area.right() + gap + w <= work.right() { area.right() + gap } else if area.x - gap - w >= work.x { area.x - gap - w } else { work.right() - gap - w };
    let y = area.y.clamp(work.y + gap, (work.bottom() - h - gap).max(work.y + gap));
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = RegisterHotKey(Some(hwnd), 1, HOT_KEY_MODIFIERS(0), VK_ESCAPE.0 as u32);
        let _ = RegisterHotKey(Some(hwnd), 2, HOT_KEY_MODIFIERS(0), VK_RETURN.0 as u32);
    }
    shared.window.store(hwnd.0 as usize, Relaxed);
    struct Moved(Worker);
    unsafe impl Send for Moved {}
    let w = Moved(Worker { area, shared, stitch: Stitcher::default(), eye, parked: None, shown: (0, Instant::now() - Duration::from_secs(1)) });
    std::thread::spawn(move || { let w = w; w.0.run() });
}

impl Panel {
    fn paint(&mut self, hwnd: HWND) {
        let (c, s, automatic) = (&self.controls, &self.shared, self.automatic);
        ui::paint(hwnd, &mut self.surface, |_| {}, |p| {
            let t = p.theme;
            c.begin();
            p.fill(Rect::new(0.0, 0.0, SIZE.0, SIZE.1), t.surface);
            let bay = Rect::new(12.0, 12.0, STRIP.0 as f32, STRIP.1 as f32);
            p.round(bay, 4.0, t.canvas);
            {
                let i = s.preview.lock().unwrap();
                if i.w > 0 {
                    let h = i.h as f32 * bay.w / i.w as f32;
                    let r = Rect::new(bay.x, bay.y, bay.w, h.min(bay.h));
                    p.pixels(&i.px, i.w, i.h, r, true);
                    // Where new rows are being added.
                    if r.bottom() < bay.bottom() - 1.0 { p.fill(Rect::new(r.x, r.bottom(), r.w, 2.0), AMBER); }
                }
            }
            let note = *s.note.lock().unwrap();
            let y = bay.bottom() + 6.0;
            if note.is_empty() {
                p.text(&format!("{} px", grouped(s.height.load(Relaxed))), Font::Title, Rect::new(12.0, y, bay.w, 36.0), Align::Center, t.text);
            } else {
                p.text(note, Font::Small, Rect::new(8.0, y, SIZE.0 - 16.0, 36.0), Align::Center, t.text);
            }
            let auto = s.auto.load(Relaxed);
            c.button(p, DONE, Rect::new(12.0, y + 42.0, bay.w, 32.0), Look::Primary, None, "Done", "", true);
            // After scrolling back up, what is on screen can become the end.
            let other = if !auto && s.below.load(Relaxed) > 30 { Some((END_HERE, "End here")) }
                else if automatic { Some((TOGGLE, if auto { "Pause" } else { "Auto" })) } else { None };
            if let Some((id, label)) = other {
                c.button(p, id, Rect::new(8.0, y + 80.0, 66.0, 30.0), Look::Quiet, None, label, "", true);
                c.button(p, CANCEL, Rect::new(74.0, y + 80.0, 58.0, 30.0), Look::Quiet, None, "Cancel", "", true);
            } else { c.button(p, CANCEL, Rect::new(12.0, y + 80.0, bay.w, 30.0), Look::Quiet, None, "Cancel", "", true); }
        });
    }
}

/// 9362 as "9,362"
pub fn grouped(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() { if i > 0 && (s.len() - i) % 3 == 0 { out.push(','); } out.push(c); }
    out
}

impl Handler for Panel {
    fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
        match msg {
            WM_PAINT => { self.paint(hwnd); return Some(0); }
            WM_ERASEBKGND => return Some(1),
            WM_MOUSEACTIVATE => return Some(MA_NOACTIVATE as isize),
            CHANGED => {
                self.outline.set(if self.shared.lost.load(Relaxed) { theme().record } else { AMBER });
                ui::redraw(hwnd);
                return Some(0);
            }
            WM_HOTKEY => { self.cancelled = w.0 == 1; self.shared.stop.store(true, Relaxed); return Some(0); }
            FINISHED => {
                let result = self.shared.result.lock().unwrap().take().filter(|_| !self.cancelled);
                if let Some(done) = self.done.take() { ui::later(0, move || done(result)); }
                ui::close(hwnd);
                return Some(0);
            }
            WM_DESTROY => unsafe { let _ = UnregisterHotKey(Some(hwnd), 1); let _ = UnregisterHotKey(Some(hwnd), 2); self.shared.stop.store(true, Relaxed); },
            _ => {}
        }
        match self.controls.message(hwnd, msg, w, l) {
            Some(DONE) => self.shared.stop.store(true, Relaxed),
            Some(END_HERE) => { self.shared.end_here.store(true, Relaxed); self.shared.stop.store(true, Relaxed); }
            Some(TOGGLE) => { self.shared.auto.fetch_xor(true, Relaxed); ui::redraw(hwnd); }
            Some(CANCEL) => { self.cancelled = true; self.shared.stop.store(true, Relaxed); }
            _ => return None,
        }
        Some(0)
    }
}
