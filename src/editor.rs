//! The editor: look over a capture, crop it, mark it up, copy or save it.

use crate::gfx::*;
use crate::image::{self, IRect, Image};
use crate::shapes::*;
use crate::ui::{self, Controls, Handler, Look};
use crate::{ocr, settings};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS;
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const BAR: f32 = 48.0;
const STRIP: f32 = 88.0; // the strip's column, with its margins
const MARGIN: f32 = 28.0;
const UNDER: f32 = 84.0; // room below the picture for the options bar
const CARET_TIMER: usize = 3;
const PICKED: u32 = WM_APP + 20; // a file name was chosen
const WORKED: u32 = WM_APP + 21; // copying, saving or reading finished
const COLORED: u32 = WM_APP + 22; // a color was chosen, 0xRRGGBB
const NOTE_TIMER: usize = 2;

const YELLOW: Color = Color::rgb(0xF0B441);
const COLORS: [Color; 6] = [Color::rgb(0xF0484E), YELLOW, Color::rgb(0x2FA66A), Color::rgb(0x3E86F5), Color::rgb(0x1C1D1F), Color::rgb(0xFFFFFF)];
const HUES: [u32; 6] = [0xF0484E, 0xF0B441, 0x2FA66A, 0x35B5C8, 0x3E86F5, 0xB45FE0];
/// The smallest and largest size of a text, and thickness of a line.
const TEXT_SIZES: (f32, f32) = (8.0, 400.0);
const LINE_SIZES: (f32, f32) = (1.0, 100.0);

#[derive(Clone, Copy, PartialEq)]
enum Tool { Select, Crop, Draw(Kind) }

const TOOLS: [(Tool, Icon, &str, u8); 9] = [
    (Tool::Select, Icon::SELECT, "Select  V", b'V'),
    (Tool::Crop, Icon::CROP, "Crop  C", b'C'),
    (Tool::Draw(Kind::Arrow), Icon::ARROW, "Arrow  A", b'A'),
    (Tool::Draw(Kind::Line), Icon::LINE, "Line  L", b'L'),
    (Tool::Draw(Kind::Box), Icon::BOX, "Box  B", b'B'),
    (Tool::Draw(Kind::Pen), Icon::PEN, "Pen  P", b'P'),
    (Tool::Draw(Kind::Text), Icon::TEXT, "Text  T", b'T'),
    (Tool::Draw(Kind::Highlight), Icon::MARKER, "Highlight  H", b'H'),
    (Tool::Draw(Kind::Hide), Icon::HIDE, "Hide  X", b'X'),
];

const UNDO: u32 = 20;
const REDO: u32 = 21;
const COPY: u32 = 22;
const SAVE: u32 = 23;
const COPY_TEXT: u32 = 24;
const ZOOM: u32 = 26;
const APPLY: u32 = 27;
const CANCEL: u32 = 28;
const DELETE: u32 = 29;
const COLOR: u32 = 40;
const OWN_COLOR: u32 = 46;
const SMALLER: u32 = 47;
const SIZE: u32 = 48;
const BIGGER: u32 = 49;
const OUTLINE: u32 = 53;
const STRIP_ID: u32 = 60;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Pan((i32, i32), (f64, f64)),
    Strip,
    Letters,         // selecting part of a text
    New,             // drawing the last shape
    Move(P, bool),   // the selected shape, from here; whether it has moved yet
    Shape(i8, i8, bool), // a handle of the selected shape
    CropNew(P),
    CropMove(P),
    CropEdge(i8, i8),
}

/// `was` is the text before this round of typing, or none if it is new.
/// The letters between `from` and `at`, the typing position, are selected.
struct Typing { at: usize, from: usize, was: Option<Shape> }

impl Typing {
    fn selected(&self) -> std::ops::Range<usize> { self.at.min(self.from)..self.at.max(self.from) }
}

struct Mini { of: *const Image, px: Vec<u32>, w: usize, h: usize }

/// A change of zoom on its way, from this zoom and position. Only what is shown moves; the
/// editor itself is already there, so clicks land where they will end up.
struct Glide { zoom: f64, pos: (f64, f64), start: Instant }

const GLIDE_MS: f32 = 170.0;

pub struct Editor {
    doc: Document,
    tool: Tool,
    picked: Option<usize>,
    typing: Option<Typing>,
    /// Whether the blinking typing position shows right now.
    caret_on: bool,
    again: bool, // the press landed on what was already selected
    crop: Rect,
    drag: Drag,
    zoom: f64, // window pixels per image pixel
    fitted: bool,
    pos: (f64, f64), // image pixel at the canvas corner
    glide: Option<Glide>,
    color: Color,
    marker: Color,
    line_size: f32,
    /// Where the pointer is, in window pixels, while it is over the window.
    hover: Option<(i32, i32)>,
    text_size: f32,
    text_outline: bool,
    /// The text whose size is being changed, so that a run of steps is undone at once.
    sizing: Option<usize>,
    /// Part of a wheel step not used yet; touchpads send many small ones.
    turned: f64,
    mini: Option<Mini>,
    surface: Option<Surface>,
    controls: Controls,
    note: Option<String>,
    copied: bool,
    leaving: bool, // close once the copy is done, unless something else is pressed first
    chosen: Rc<RefCell<Option<PathBuf>>>,
    answers: Arc<Mutex<Vec<Result<String, String>>>>,
    workers: Vec<JoinHandle<()>>,
    on_close: Option<Box<dyn FnOnce()>>,
}

pub fn open(image: Arc<Image>, on_close: impl FnOnce() + 'static) -> HWND {
    let work = { let c = ui::cursor(); ui::work_area(IRect::new(c.0, c.1, 1, 1)) };
    let title = format!("{} × {} – Mokashot", image.w, image.h);
    let (iw, ih) = (image.w as f32, image.h as f32);
    let e = Editor {
        doc: Document::new(image), tool: Tool::Select, picked: None, typing: None, caret_on: true, again: false, crop: Rect::default(), drag: Drag::None, zoom: 1.0, fitted: true, pos: (0.0, 0.0), glide: None,
        color: COLORS[0], marker: YELLOW, hover: None, line_size: settings::get().line_size.clamp(LINE_SIZES.0, LINE_SIZES.1), text_size: settings::get().text_size.clamp(TEXT_SIZES.0, TEXT_SIZES.1), text_outline: settings::get().text_outline, sizing: None, turned: 0.0, mini: None, surface: None, controls: Controls::default(), note: None, copied: false, leaving: false,
        chosen: Default::default(), answers: Default::default(), workers: vec![], on_close: Some(Box::new(on_close)),
    };
    let hwnd = ui::create(&title, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), IRect::new(work.x, work.y, 900, 600), Box::new(e));
    ui::style_title(hwnd);
    let s = ui::scale(hwnd);
    // Big enough for the picture, small enough to leave the desktop around it.
    let w = ((iw + (MARGIN * 2.0 + 16.0) * s).max(960.0 * s) as i32).min(work.w * 84 / 100);
    let h = ((ih + (BAR + MARGIN + UNDER + 48.0) * s).max(560.0 * s) as i32).min(work.h * 86 / 100);
    unsafe {
        let _ = SetWindowPos(hwnd, None, work.x + (work.w - w) / 2, work.y + (work.h - h) / 2, w, h, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
    }
    hwnd
}

/// Asks for a file name. Runs its own message loop, so call it outside a window's handler.
fn ask_save(owner: HWND, suggested: &std::path::Path) -> Option<PathBuf> {
    let mut name = [0u16; 1024];
    let file: Vec<u16> = suggested.file_name()?.to_string_lossy().encode_utf16().collect();
    name[..file.len()].copy_from_slice(&file);
    let folder = HSTRING::from(suggested.parent()?);
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32, hwndOwner: owner, lpstrFilter: w!("PNG image\0*.png\0JPEG image\0*.jpg\0"), lpstrFile: PWSTR(name.as_mut_ptr()),
        nMaxFile: name.len() as u32, lpstrInitialDir: PCWSTR(folder.as_ptr()), lpstrDefExt: w!("png"), Flags: OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR, ..Default::default()
    };
    unsafe { GetSaveFileNameW(&mut o).as_bool() }.then(|| PathBuf::from(String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)])))
}

/// Asks for any color, starting from one, both 0xRRGGBB. Like `ask_save`, not for use inside a handler.
fn ask_color(owner: HWND, now: u32) -> Option<u32> {
    let swap = |c: u32| (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16 & 0xFF);
    thread_local! { static SLOTS: RefCell<[COLORREF; 16]> = const { RefCell::new([COLORREF(0xFF_FFFF); 16]) }; }
    let mut slots = SLOTS.with_borrow(|s| *s);
    let mut c = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32, hwndOwner: owner, rgbResult: COLORREF(swap(now)), lpCustColors: slots.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR, ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut c).as_bool() };
    SLOTS.set(slots);
    ok.then(|| swap(c.rgbResult.0))
}

fn handles(r: Rect) -> impl Iterator<Item = ((i8, i8), P)> {
    let all = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];
    all.into_iter().map(move |(x, y)| ((x, y), (r.x + r.w * (x as f32 + 1.0) / 2.0, r.y + r.h * (y as f32 + 1.0) / 2.0)))
}

/// Which corner or edge of `r` is near `p`.
fn edge_at(r: Rect, p: P, slack: f32) -> Option<(i8, i8)> {
    if !r.grow(slack).contains(p) { return None; }
    let near = |v: f32, lo: f32, hi: f32| if (v - lo).abs() <= slack && (v - lo).abs() <= (v - hi).abs() { -1 } else if (v - hi).abs() <= slack { 1 } else { 0 };
    let e = (near(p.0, r.x, r.right()), near(p.1, r.y, r.bottom()));
    (e != (0, 0)).then_some(e)
}

impl Editor {
    // ---- Geometry. "Units" are window units at 96 DPI; image positions are image pixels. ----

    fn canvas(&self, hwnd: HWND) -> Rect {
        let (w, h) = ui::client(hwnd);
        let s = ui::scale(hwnd);
        let full = Rect::new(0.0, BAR, w as f32 / s, (h as f32 / s - BAR).max(1.0));
        if self.tall(full, s) { Rect { w: full.w - STRIP, ..full } } else { full }
    }

    /// Whether the picture runs past the bottom, which is when the strip earns its place.
    fn tall(&self, full: Rect, s: f32) -> bool { self.doc.image.h as f64 * self.zoom > ((full.h - MARGIN - UNDER + 1.0) * s) as f64 }

    fn fit(&mut self, hwnd: HWND) {
        let s = ui::scale(hwnd);
        let (w, h) = ui::client(hwnd);
        let (iw, ih) = (self.doc.image.w as f64, self.doc.image.h as f64);
        let room = |strip: f32| ((w as f32 / s - MARGIN * 2.0 - strip) * s).max(40.0) as f64;
        let high = ((h as f32 / s - BAR - MARGIN - UNDER) * s).max(40.0) as f64;
        // Tall captures fill the width and are read by scrolling; anything else is shown whole.
        self.zoom = if ih / iw > 2.2 && ih > high { (room(STRIP) / iw).min(1.0) } else { (room(0.0) / iw).min(high / ih).min(1.0) };
        self.fitted = true;
        if ih * self.zoom > high { self.pos.1 = -1e9; }
        self.settle(hwnd);
    }

    /// Keeps the picture in view and on whole window pixels.
    fn settle(&mut self, hwnd: HWND) {
        let (c, s) = (self.canvas(hwnd), ui::scale(hwnd));
        let axis = |v: f64, room: f32, len: usize, after: f32| in_view(v, len as f64, self.zoom, [room, MARGIN, after].map(|v| (v * s) as f64));
        self.pos = (axis(self.pos.0, c.w, self.doc.image.w, MARGIN), axis(self.pos.1, c.h, self.doc.image.h, UNDER));
    }

    fn zoom_to(&mut self, hwnd: HWND, zoom: f64, about: (i32, i32)) {
        let top = (BAR * ui::scale(hwnd)) as f64;
        let (x, y) = (about.0 as f64, about.1 as f64 - top);
        let at = (self.pos.0 + x / self.zoom, self.pos.1 + y / self.zoom);
        self.zoom = zoom.clamp(0.05, 8.0);
        self.fitted = false;
        self.pos = (at.0 - x / self.zoom, at.1 - y / self.zoom);
        self.settle(hwnd);
        ui::redraw(hwnd);
    }

    /// Runs a change of zoom and lets the picture glide there.
    fn gliding(&mut self, hwnd: HWND, f: impl FnOnce(&mut Self)) {
        let (zoom, pos) = self.shown();
        f(self);
        self.glide = ((zoom, pos) != (self.zoom, self.pos) && ui::animated()).then(|| Glide { zoom, pos, start: Instant::now() });
        ui::redraw(hwnd);
    }

    /// The zoom and position to paint with right now.
    fn shown(&self) -> (f64, (f64, f64)) {
        let Some(g) = &self.glide else { return (self.zoom, self.pos) };
        let t = ui::ease_out(g.start.elapsed().as_secs_f32() * 1000.0 / GLIDE_MS) as f64;
        between((g.zoom, g.pos), (self.zoom, self.pos), t)
    }

    fn to_image(&self, hwnd: HWND, p: (i32, i32)) -> P {
        let top = (BAR * ui::scale(hwnd)) as f64;
        ((self.pos.0 + p.0 as f64 / self.zoom) as f32, (self.pos.1 + (p.1 as f64 - top) / self.zoom) as f32)
    }

    /// `n` window units, in image pixels.
    fn near(&self, hwnd: HWND, n: f32) -> f32 { (n * ui::scale(hwnd)) / self.zoom as f32 }

    fn image_rect(&self) -> Rect { Rect::new(0.0, 0.0, self.doc.image.w as f32, self.doc.image.h as f32) }

    // ---- Actions ----

    fn set_tool(&mut self, hwnd: HWND, t: Tool) {
        self.end_typing(hwnd);
        self.tool = t;
        if t != Tool::Select { self.picked = None; }
        if t == Tool::Crop { self.crop = self.image_rect(); }
        ui::redraw(hwnd);
    }

    fn changed_image(&mut self, hwnd: HWND) {
        self.picked = None;
        self.glide = None;
        let t = format!("{} × {} – Mokashot", self.doc.image.w, self.doc.image.h);
        unsafe { let _ = SetWindowTextW(hwnd, &HSTRING::from(t)); }
        if self.fitted { self.fit(hwnd); } else { self.settle(hwnd); }
        ui::redraw(hwnd);
    }

    fn apply_crop(&mut self, hwnd: HWND) {
        let c = self.crop;
        let (x, y) = (c.x.round() as i32, c.y.round() as i32);
        self.doc.crop(IRect::new(x, y, c.right().round() as i32 - x, c.bottom().round() as i32 - y));
        self.tool = Tool::Select;
        self.fitted = true;
        self.changed_image(hwnd);
    }

    fn step(&mut self, hwnd: HWND, back: bool) {
        self.end_typing(hwnd);
        if back { self.doc.undo(); } else { self.doc.redo(); }
        if self.tool == Tool::Crop { self.crop = self.image_rect(); }
        self.changed_image(hwnd);
    }

    fn delete(&mut self, hwnd: HWND) {
        if let Some(i) = self.picked.take() { self.doc.remember(); self.doc.shapes.remove(i); ui::redraw(hwnd); }
    }

    fn end_typing(&mut self, hwnd: HWND) {
        let Some(t) = self.typing.take() else { return };
        if self.doc.shapes.last().is_some_and(|s| s.is_nothing()) {
            self.doc.shapes.pop();
            if t.was.is_none() { self.doc.forget(); }
            self.picked = None;
        } else if let (Some(was), Some(s)) = (&t.was, self.doc.shapes.last()) {
            if (&was.text, was.color, was.size, was.outlined, was.a) == (&s.text, s.color, s.size, s.outlined, s.a) { self.doc.forget(); }
        }
        ui::redraw(hwnd);
    }

    /// Puts the typing position between the letters nearest to a point.
    fn place_caret(&mut self, p: P) {
        if let (Some(t), Some(s)) = (self.typing.as_mut(), self.doc.shapes.last()) { t.at = s.caret_at(p); t.from = t.at; }
    }

    /// Opens a placed text for typing again.
    fn retype(&mut self, i: usize) {
        self.doc.remember();
        let s = self.doc.shapes.remove(i);
        self.typing = Some(Typing { at: s.text.len(), from: s.text.len(), was: Some(s.clone()) });
        self.doc.shapes.push(s);
        self.picked = Some(self.doc.shapes.len() - 1);
    }

    /// The topmost drawing at a point.
    fn shape_at(&self, p: P, slack: f32) -> Option<usize> { self.doc.shapes.iter().rposition(|s| s.hit(p, slack)) }

    fn picked_text(&self) -> Option<usize> { self.picked.filter(|i| self.doc.shapes[*i].kind == Kind::Text) }

    /// The text that would be moved from this point: the active one by its dashed border, or any
    /// text from anywhere on it while Ctrl is held.
    fn grip(&self, hwnd: HWND, p: P) -> Option<usize> {
        if !matches!(self.tool, Tool::Select | Tool::Draw(Kind::Text)) { return None; }
        let on = |i: usize, reach: f32| self.doc.shapes[i].bounds().grow(self.near(hwnd, reach)).contains(p);
        let active = self.picked_text();
        if ui::key_down(VK_CONTROL) {
            return active.filter(|i| on(*i, 10.0)).or_else(|| (0..self.doc.shapes.len()).rev().find(|i| self.doc.shapes[*i].kind == Kind::Text && on(*i, 6.0)));
        }
        active.filter(|i| on(*i, 10.0) && !on(*i, 1.0))
    }

    /// Whether a point is inside the selected box, which can then be moved by its middle.
    fn in_picked(&self, p: P) -> bool { self.picked.is_some_and(|i| self.doc.shapes[i].is_box() && self.doc.shapes[i].area().contains(p)) }

    fn say(&mut self, hwnd: HWND, text: String, ms: u32) {
        self.note = Some(text);
        unsafe { SetTimer(Some(hwnd), NOTE_TIMER, ms, None); }
        ui::redraw(hwnd);
    }

    /// Encoding a long capture takes a moment, so it happens on another thread.
    fn work(&mut self, hwnd: HWND, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let (answers, h) = (self.answers.clone(), hwnd.0 as usize);
        self.workers.retain(|w| !w.is_finished());
        self.workers.push(ui::worker(move || {
            let r = f();
            answers.lock().unwrap().push(r);
            unsafe { let _ = PostMessageW(Some(HWND(h as *mut _)), WORKED, WPARAM(0), LPARAM(0)); }
        }));
    }

    fn copy(&mut self, hwnd: HWND) {
        self.end_typing(hwnd);
        self.leaving = settings::get().close_after_copy;
        let i = self.doc.flatten();
        self.work(hwnd, move || image::copy(&i).map(|_| "Copied".into()).map_err(|e| format!("Couldn't copy: {}", e.message())));
    }

    fn save(&mut self, hwnd: HWND) {
        self.end_typing(hwnd);
        let s = settings::get();
        let Ok(suggested) = settings::new_file(&s.image_folder, "Capture", ".png") else { return self.say(hwnd, "The captures folder can't be opened".into(), 4000) };
        let chosen = self.chosen.clone();
        ui::later(0, move || if let Some(p) = ask_save(hwnd, &suggested) {
            *chosen.borrow_mut() = Some(p);
            unsafe { let _ = PostMessageW(Some(hwnd), PICKED, WPARAM(0), LPARAM(0)); }
        });
    }

    fn save_to(&mut self, hwnd: HWND) {
        let Some(p) = self.chosen.borrow_mut().take() else { return };
        let i = self.doc.flatten();
        self.work(hwnd, move || match image::save(&i, &p) {
            Ok(_) => Ok(format!("Saved as {}", p.file_name().unwrap_or_default().to_string_lossy())),
            Err(e) => Err(format!("Couldn't save: {}", e.message())),
        });
    }

    fn read_text(&mut self, hwnd: HWND) {
        self.end_typing(hwnd);
        let i = self.doc.flatten();
        self.say(hwnd, "Reading text".into(), 60_000);
        self.work(hwnd, move || {
            let lines = ocr::read(&i).map_err(|e| format!("Couldn't read text: {}", e.message()))?;
            if lines.is_empty() { return Err("No text found".into()); }
            image::copy_text(&lines.join("\n")).map_err(|e| format!("Couldn't copy: {}", e.message()))?;
            Ok(format!("{} lines copied", lines.len()))
        });
    }

    fn worked(&mut self, hwnd: HWND) {
        let all: Vec<_> = self.answers.lock().unwrap().drain(..).collect();
        for a in all {
            match a {
                Ok(t) if t == "Copied" && self.leaving => return ui::close(hwnd),
                Ok(t) if t == "Copied" => { self.copied = true; self.note = None; unsafe { SetTimer(Some(hwnd), NOTE_TIMER, 1500, None); } ui::redraw(hwnd); }
                Ok(t) => self.say(hwnd, t, 3000),
                Err(t) => self.say(hwnd, t, 6000),
            }
        }
    }

    fn pressed(&mut self, hwnd: HWND, id: u32) {
        self.leaving = false;
        match id {
            1..=9 => self.set_tool(hwnd, TOOLS[id as usize - 1].0),
            UNDO | REDO => self.step(hwnd, id == UNDO),
            COPY => self.copy(hwnd),
            SAVE => self.save(hwnd),
            COPY_TEXT => self.read_text(hwnd),
            ZOOM => self.gliding(hwnd, |e| if e.fitted && e.zoom < 1.0 { let (w, h) = ui::client(hwnd); e.zoom_to(hwnd, 1.0, (w / 2, h / 2)); } else { e.fit(hwnd); }),
            APPLY => self.apply_crop(hwnd),
            CANCEL => self.set_tool(hwnd, Tool::Select),
            DELETE => self.delete(hwnd),
            _ if (COLOR..COLOR + 6).contains(&id) => self.recolor(hwnd, COLORS[(id - COLOR) as usize]),
            OWN_COLOR => {
                let now = self.color_now();
                let start = if COLORS.contains(&now) { settings::get().own_color.unwrap_or(now.0 & 0xFF_FFFF) } else { now.0 & 0xFF_FFFF };
                ui::later(0, move || if let Some(c) = ask_color(hwnd, start) {
                    let _ = settings::change(|s| s.own_color = Some(c));
                    unsafe { let _ = PostMessageW(Some(hwnd), COLORED, WPARAM(c as usize), LPARAM(0)); }
                });
            }
            SMALLER | BIGGER => self.resize(hwnd, if id == BIGGER { 1 } else { -1 }),
            OUTLINE => {
                let on = !self.outline_now();
                self.text_outline = on;
                self.restyle(hwnd, |s| s.outlined = on);
            }
            _ => {}
        }
    }

    fn recolor(&mut self, hwnd: HWND, c: Color) {
        if self.kind() == Some(Kind::Highlight) { self.marker = c } else { self.color = c }
        self.restyle(hwnd, |s| s.color = c);
    }

    /// The color of the selected shape, or of the next one.
    fn color_now(&self) -> Color {
        match self.picked { Some(i) => self.doc.shapes[i].color, None if self.kind() == Some(Kind::Highlight) => self.marker, None => self.color }
    }

    /// The font size or thickness of the selected shape, or of the next one.
    fn size_now(&self) -> f32 { self.picked.map_or(if self.kind() == Some(Kind::Text) { self.text_size } else { self.line_size }, |i| self.doc.shapes[i].size) }
    /// Whether the shape the options bar is about has a font size or thickness.
    fn has_size(&self) -> bool { self.kind().is_some_and(|k| !matches!(k, Kind::Highlight | Kind::Hide)) }
    fn outline_now(&self) -> bool { self.picked.map_or(self.text_outline, |i| self.doc.shapes[i].outlined) }

    fn resize(&mut self, hwnd: HWND, steps: i32) {
        let text = self.kind() == Some(Kind::Text);
        let (old, mut size) = (self.size_now(), self.size_now());
        for _ in 0..steps.abs() { size = next_size(size, steps > 0, if text { TEXT_SIZES } else { LINE_SIZES }); }
        if text { self.text_size = size; } else { self.line_size = size; }
        if self.drag == Drag::New {
            // The one being drawn right now.
            if let Some(s) = self.doc.shapes.last_mut() { s.size = size; }
            ui::redraw(hwnd);
        } else if size != old && self.picked.is_some() && self.sizing == self.picked {
            // Still the same run of steps, which is already remembered.
            if let Some(i) = self.picked { self.doc.shapes[i].size = size; }
            ui::redraw(hwnd);
        } else if size != old {
            self.sizing = self.picked;
            self.restyle(hwnd, |s| s.size = size);
        }
    }

    fn restyle(&mut self, hwnd: HWND, f: impl FnOnce(&mut Shape)) {
        if let Some(i) = self.picked { if self.typing.is_none() { self.doc.remember(); } f(&mut self.doc.shapes[i]); }
        ui::redraw(hwnd);
    }

    /// The kind of shape the options bar is about.
    fn kind(&self) -> Option<Kind> {
        match (self.picked, self.tool) { (Some(i), _) => Some(self.doc.shapes[i].kind), (None, Tool::Draw(k)) => Some(k), _ => None }
    }

    // ---- Pointer ----

    fn strip_drag(&mut self, hwnd: HWND, y: f32) {
        let (c, s) = (self.canvas(hwnd), ui::scale(hwnd));
        let Some(v) = self.strip(c, s) else { return };
        let see = (c.h * s) as f64 / self.zoom;
        // While dragging, the strip itself slides, so map the pointer across the whole picture.
        let share = if v.slides { ((y - v.bay.y) / v.bay.h).clamp(0.0, 1.0) as f64 * self.doc.image.h as f64 } else { ((y - v.bay.y) / v.scale) as f64 };
        self.pos.1 = share - see / 2.0;
        self.settle(hwnd);
        ui::redraw(hwnd);
    }

    fn down(&mut self, hwnd: HWND, l: LPARAM, double: bool) {
        self.leaving = false;
        let at = ui::point(l);
        let p = self.to_image(hwnd, at);
        let slack = self.near(hwnd, 6.0);
        self.controls.clear_focus();
        if let Some(i) = self.grip(hwnd, p) {
            // Typing goes on while its text is moved, and undoing the typing puts it back.
            let typing = self.typing.is_some() && i + 1 == self.doc.shapes.len();
            if !typing { self.end_typing(hwnd); self.tool = Tool::Select; }
            self.picked = Some(i);
            self.again = false;
            self.drag = Drag::Move(p, typing);
            unsafe { SetCapture(hwnd); }
            return ui::redraw(hwnd);
        }
        if self.typing.is_some() {
            let inside = self.doc.shapes.last().is_some_and(|s| s.bounds().grow(slack).contains(p));
            // Clicking away finishes the text; it doesn't also start another one.
            if !inside { return self.set_tool(hwnd, Tool::Select); }
            let from = self.typing.as_ref().map(|t| t.from);
            self.place_caret(p);
            if let (Some(t), Some(s)) = (self.typing.as_mut(), self.doc.shapes.last()) {
                if double { let w = word_at(&s.text, t.at); (t.from, t.at) = (w.start, w.end); }
                else {
                    if ui::key_down(VK_SHIFT) { t.from = from.unwrap_or(t.at); }
                    self.drag = Drag::Letters;
                    unsafe { SetCapture(hwnd); }
                }
            }
            return ui::redraw(hwnd);
        }
        self.drag = match self.tool {
            Tool::Crop => {
                let whole = self.crop == self.image_rect();
                match edge_at(self.crop, p, self.near(hwnd, 9.0)) {
                    Some((x, y)) => Drag::CropEdge(x, y),
                    None if self.crop.contains(p) && !whole => Drag::CropMove(p),
                    None => Drag::CropNew(p),
                }
            }
            Tool::Draw(Kind::Text) => if let Some(i) = self.shape_at(p, slack).filter(|i| self.doc.shapes[*i].kind == Kind::Text) {
                self.retype(i);
                self.place_caret(p);
                Drag::Letters
            } else {
                self.doc.remember();
                let size = self.text_size;
                let mut s = Shape::new(Kind::Text, self.color, size, (p.0, p.1 - size * 0.7));
                s.outlined = self.text_outline;
                self.doc.shapes.push(s);
                self.picked = Some(self.doc.shapes.len() - 1);
                self.typing = Some(Typing { at: 0, from: 0, was: None });
                Drag::None
            }
            Tool::Draw(k) => {
                self.doc.remember();
                self.picked = None;
                self.doc.shapes.push(Shape::new(k, if k == Kind::Highlight { self.marker } else { self.color }, self.line_size, p));
                Drag::New
            }
            Tool::Select => {
                if let Some(h) = self.handle_at(hwnd, p) { Drag::Shape(h.0, h.1, false) }
                else if let Some(i) = self.shape_at(p, slack).or(self.picked.filter(|_| self.in_picked(p))) {
                    self.again = self.picked == Some(i);
                    self.picked = Some(i);
                    if double && self.doc.shapes[i].kind == Kind::Text {
                        self.retype(i);
                        self.place_caret(p);
                        Drag::None
                    } else { Drag::Move(p, false) }
                } else { self.picked = None; Drag::Pan(at, self.pos) }
            }
        };
        // Only for a drag: Windows stops updating the pointer while the mouse is captured.
        if self.drag != Drag::None { unsafe { SetCapture(hwnd); } }
        ui::redraw(hwnd);
    }

    /// A handle of the selected shape under the pointer. Line ends are (-1, 0) and (1, 0).
    fn handle_at(&self, hwnd: HWND, p: P) -> Option<(i8, i8)> {
        let s = &self.doc.shapes[self.picked?];
        let slack = self.near(hwnd, 8.0);
        if s.is_line() {
            let close = |q: P| (p.0 - q.0).hypot(p.1 - q.1) <= slack;
            return if close(s.b) { Some((1, 0)) } else if close(s.a) { Some((-1, 0)) } else { None };
        }
        if s.is_box() { edge_at(s.area(), p, slack) } else { None }
    }

    fn moved(&mut self, hwnd: HWND, l: LPARAM) {
        let at = ui::point(l);
        let mut p = self.to_image(hwnd, at);
        let shift = ui::key_down(VK_SHIFT);
        let inside = (p.0.clamp(0.0, self.doc.image.w as f32), p.1.clamp(0.0, self.doc.image.h as f32));
        match self.drag {
            Drag::None => return,
            Drag::Strip => return self.strip_drag(hwnd, at.1 as f32 / ui::scale(hwnd)),
            Drag::Pan(from, pos) => {
                self.pos = (pos.0 - (at.0 - from.0) as f64 / self.zoom, pos.1 - (at.1 - from.1) as f64 / self.zoom);
                self.settle(hwnd);
            }
            Drag::Letters => if let (Some(t), Some(s)) = (self.typing.as_mut(), self.doc.shapes.last()) { t.at = s.caret_at(p); },
            Drag::New => {
                let s = self.doc.shapes.last_mut().unwrap();
                if s.kind == Kind::Pen { s.points.push(p); } else {
                    if shift { p = straight(s.a, p, s.is_line()); }
                    s.b = p;
                }
            }
            Drag::Move(from, begun) => {
                if !begun {
                    if (p.0 - from.0).hypot(p.1 - from.1) < self.near(hwnd, 3.0) { return; } // still a click
                    self.doc.remember();
                }
                if let Some(i) = self.picked { self.doc.shapes[i].shift(p.0 - from.0, p.1 - from.1); }
                self.drag = Drag::Move(p, true);
            }
            Drag::Shape(x, y, begun) => {
                if !begun { self.doc.remember(); }
                let mut next = (x, y);
                if let Some(i) = self.picked {
                    let s = &mut self.doc.shapes[i];
                    if s.is_line() {
                        let (end, other) = if x > 0 { (&mut s.b, s.a) } else { (&mut s.a, s.b) };
                        *end = if shift { straight(other, p, true) } else { p };
                    } else {
                        let (r, e) = resize(s.area(), (x, y), p);
                        (s.a, s.b, next) = ((r.x, r.y), (r.right(), r.bottom()), e);
                    }
                }
                self.drag = Drag::Shape(next.0, next.1, true);
            }
            Drag::CropNew(from) => {
                let r = Rect::between((from.0.clamp(0.0, self.image_rect().w), from.1.clamp(0.0, self.image_rect().h)), inside);
                if r.w >= 2.0 && r.h >= 2.0 { self.crop = r; }
            }
            Drag::CropMove(from) => {
                let (c, i) = (self.crop, self.image_rect());
                self.crop.x = (c.x + p.0 - from.0).clamp(0.0, (i.w - c.w).max(0.0));
                self.crop.y = (c.y + p.1 - from.1).clamp(0.0, (i.h - c.h).max(0.0));
                self.drag = Drag::CropMove(p);
            }
            Drag::CropEdge(x, y) => {
                let (r, e) = resize(self.crop, (x, y), inside);
                if r.w >= 1.0 && r.h >= 1.0 { self.crop = r; self.drag = Drag::CropEdge(e.0, e.1); }
            }
        }
        ui::redraw(hwnd);
    }

    fn up(&mut self, hwnd: HWND) {
        let was = std::mem::replace(&mut self.drag, Drag::None);
        unsafe { let _ = ReleaseCapture(); }
        if was == Drag::New && !self.doc.shapes.is_empty() {
            let last = self.doc.shapes.len() - 1;
            let (at, kind) = (self.doc.shapes[last].a, self.doc.shapes[last].kind);
            if self.doc.shapes[last].is_nothing() {
                // A click without a drag picks what is there.
                self.doc.shapes.pop();
                self.doc.forget();
                self.picked = self.shape_at(at, self.near(hwnd, 6.0));
                if self.picked.is_some() { self.tool = Tool::Select; }
            } else if matches!(kind, Kind::Arrow | Kind::Line | Kind::Box) {
                // Ready to be adjusted. Pens, highlights and hiding are often used several times in a row.
                self.picked = Some(last);
                self.tool = Tool::Select;
            }
        }
        // Like in a file list, a second, separate click on a text opens it.
        if let (Drag::Move(p, false), true, Some(i)) = (was, self.again, self.picked_text()) { self.retype(i); self.place_caret(p); }
        ui::redraw(hwnd);
    }

    /// Whether the pointer shows the size of what would be drawn at this place in the window.
    fn aims(&self, hwnd: HWND, at: (i32, i32)) -> bool {
        let Tool::Draw(k) = self.tool else { return false };
        let s = ui::scale(hwnd);
        let q = (at.0 as f32 / s, at.1 as f32 / s);
        let free = self.drag == Drag::None || self.drag == Drag::New && k == Kind::Pen;
        if !free || !self.has_size() || self.typing.is_some() || !self.canvas(hwnd).contains(q) || self.controls.at(q).is_some() { return false; }
        let p = self.to_image(hwnd, at);
        // A click on a text opens or moves that one.
        self.grip(hwnd, p).is_none() && !(k == Kind::Text && self.shape_at(p, self.near(hwnd, 6.0)).is_some_and(|i| self.doc.shapes[i].kind == Kind::Text))
    }

    /// Stands in for the pointer: a circle as wide as the line, or the typing position and some letters.
    fn paint_aim(&self, p: &Painter, at: P, on: P, z: f32, px: f32) {
        // On a part of the picture with the same color it would be lost, with no other pointer to see.
        let (x, y, image) = (on.0.floor(), on.1.floor(), &self.doc.image);
        let inside = x >= 0.0 && y >= 0.0 && (x as usize) < image.w && (y as usize) < image.h;
        let below = if inside { Color::rgb(image.px[y as usize * image.w + x as usize] & 0xFF_FFFF) } else { p.theme.canvas };
        let color = if below.is_close(self.color) { self.color.contrast() } else { self.color };
        if self.kind() == Some(Kind::Text) {
            let mut s = Shape::new(Kind::Text, self.color, self.text_size, (0.0, -self.text_size * 0.7));
            s.text = "Aa".into();
            s.outlined = self.text_outline;
            let h = s.bounds().h * z;
            p.faded(0.45, || p.within(at, z, |p| s.draw(p, image)));
            p.fill(Rect::new((at.0 * px).round() / px, at.1 + s.a.1 * z, px.round().max(1.0) / px, h), color);
        } else {
            p.ring(at, self.line_size * z / 2.0 + 0.75, 1.5, color);
        }
    }

    fn cursor(&self, hwnd: HWND) -> PCWSTR {
        let c = ui::cursor();
        let mut q = POINT { x: c.0, y: c.1 };
        unsafe { let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut q); }
        let s = ui::scale(hwnd);
        if self.controls.over_any() || !self.canvas(hwnd).contains((q.x as f32 / s, q.y as f32 / s)) { return IDC_ARROW; }
        if self.hover.is_some() && self.aims(hwnd, (q.x, q.y)) { return PCWSTR::null(); }
        let p = self.to_image(hwnd, (q.x, q.y));
        let sizing = |e: (i8, i8)| match e { (0, _) => IDC_SIZENS, (_, 0) => IDC_SIZEWE, (a, b) if a == b => IDC_SIZENWSE, _ => IDC_SIZENESW };
        match (self.tool, self.drag) {
            (_, Drag::Pan(..) | Drag::Move(..)) => IDC_SIZEALL,
            (_, Drag::Letters) => IDC_IBEAM,
            (_, Drag::None) if self.grip(hwnd, p).is_some() => IDC_SIZEALL,
            (_, Drag::None) if self.typing.is_some() && self.doc.shapes.last().is_some_and(|s| s.bounds().grow(self.near(hwnd, 1.0)).contains(p)) => IDC_IBEAM,
            (_, Drag::CropEdge(x, y)) => sizing((x, y)),
            (Tool::Crop, _) => match edge_at(self.crop, p, self.near(hwnd, 9.0)) {
                Some(e) => sizing(e),
                None if self.crop.contains(p) && self.crop != self.image_rect() => IDC_SIZEALL,
                None => IDC_CROSS,
            },
            (Tool::Draw(Kind::Text), _) => IDC_IBEAM,
            (Tool::Draw(_), _) => IDC_CROSS,
            (Tool::Select, _) => match self.handle_at(hwnd, p) {
                Some(_) if self.picked.is_some_and(|i| self.doc.shapes[i].is_line()) => IDC_CROSS,
                Some(e) => sizing(e),
                None if self.shape_at(p, self.near(hwnd, 6.0)).is_some() || self.in_picked(p) => IDC_SIZEALL,
                None => IDC_ARROW,
            },
        }
    }

    // ---- Keys ----

    fn type_char(&mut self, hwnd: HWND, c: u16) {
        // Characters outside the basic plane arrive as two halves.
        thread_local! { static HALF: std::cell::Cell<u16> = const { std::cell::Cell::new(0) }; }
        if (0xD800..0xDC00).contains(&c) { HALF.set(c); return; }
        let units = [HALF.replace(0), c];
        let text = String::from_utf16_lossy(if units[0] != 0 { &units } else { &units[1..] });
        if text.chars().all(|c| !c.is_control()) { self.insert(&text); ui::redraw(hwnd); }
    }

    fn insert(&mut self, text: &str) {
        let (Some(t), Some(s)) = (self.typing.as_mut(), self.doc.shapes.last_mut()) else { return };
        let old = t.selected();
        t.at = old.start + text.len();
        t.from = t.at;
        s.text.replace_range(old, text);
    }

    fn typing_key(&mut self, hwnd: HWND, key: VIRTUAL_KEY) {
        let (ctrl, shift) = (ui::key_down(VK_CONTROL), ui::key_down(VK_SHIFT));
        let (Some(t), Some(s)) = (self.typing.as_mut(), self.doc.shapes.last_mut()) else { return };
        let before = s.text[..t.at].chars().next_back().map_or(t.at, |c| t.at - c.len_utf8());
        let after = s.text[t.at..].chars().next().map_or(t.at, |c| t.at + c.len_utf8());
        let picked = t.selected();
        match key {
            // Without Shift, the arrows leave a selection at its near end.
            VK_LEFT => t.at = if shift || picked.is_empty() { before } else { picked.start },
            VK_RIGHT => t.at = if shift || picked.is_empty() { after } else { picked.end },
            VK_HOME => t.at = s.text[..t.at].rfind('\n').map_or(0, |i| i + 1),
            VK_END => t.at = s.text[t.at..].find('\n').map_or(s.text.len(), |i| t.at + i),
            VK_BACK | VK_DELETE if !picked.is_empty() => return { self.insert(""); ui::redraw(hwnd) },
            VK_BACK => { s.text.replace_range(before..t.at, ""); t.at = before; }
            VK_DELETE => { s.text.replace_range(t.at..after, ""); }
            VK_RETURN if shift => return { self.insert("\n"); ui::redraw(hwnd) },
            VK_RETURN | VK_ESCAPE => return { self.end_typing(hwnd); self.tool = Tool::Select; ui::redraw(hwnd) },
            VK_A if ctrl => return { (t.from, t.at) = (0, s.text.len()); ui::redraw(hwnd) },
            VK_C | VK_X if ctrl && !picked.is_empty() => return match image::copy_text(&s.text[picked]) {
                Ok(()) => { if key == VK_X { self.insert(""); } ui::redraw(hwnd) }
                Err(e) => self.say(hwnd, format!("Couldn't copy: {}", e.message()), 6000),
            },
            VK_V if ctrl => return if let Some(x) = image::paste_text() { self.insert(&x.replace("\r\n", "\n").replace(['\r', '\t'], " ")); ui::redraw(hwnd) },
            _ => return,
        }
        if !shift || matches!(key, VK_BACK | VK_DELETE) { t.from = t.at; }
        ui::redraw(hwnd);
    }

    fn key(&mut self, hwnd: HWND, key: VIRTUAL_KEY) {
        if key != VK_CONTROL { self.leaving = false; }
        // Copying copies the picture, unless letters are selected.
        let letters = self.typing.as_ref().is_some_and(|t| t.at != t.from);
        if self.typing.is_some() && !(ui::key_down(VK_CONTROL) && (matches!(key, VK_S | VK_Z) || key == VK_C && !letters)) { return self.typing_key(hwnd, key); }
        let (ctrl, shift) = (ui::key_down(VK_CONTROL), ui::key_down(VK_SHIFT));
        let page = (self.canvas(hwnd).h * ui::scale(hwnd)) as f64 / self.zoom * 0.9;
        let far = if shift { 10.0 } else { 1.0 };
        let middle = { let (w, h) = ui::client(hwnd); (w / 2, h / 2) };
        match key {
            VK_C if ctrl => self.copy(hwnd),
            VK_S if ctrl => self.save(hwnd),
            VK_Z if ctrl => self.step(hwnd, !shift),
            VK_Y if ctrl => self.step(hwnd, false),
            VK_0 if ctrl => self.gliding(hwnd, |e| e.fit(hwnd)),
            VK_1 if ctrl => self.gliding(hwnd, |e| e.zoom_to(hwnd, 1.0, middle)),
            VK_OEM_PLUS | VK_ADD if ctrl => self.gliding(hwnd, |e| e.zoom_to(hwnd, e.zoom * 1.25, middle)),
            VK_OEM_MINUS | VK_SUBTRACT if ctrl => self.gliding(hwnd, |e| e.zoom_to(hwnd, e.zoom / 1.25, middle)),
            _ if ctrl => {}
            VK_DELETE | VK_BACK => self.delete(hwnd),
            VK_ESCAPE => if self.tool != Tool::Select { self.set_tool(hwnd, Tool::Select) } else if self.picked.take().is_some() { ui::redraw(hwnd) } else { ui::close(hwnd) },
            VK_RETURN if self.tool == Tool::Crop => self.apply_crop(hwnd),
            VK_RETURN | VK_F2 if self.picked_text().is_some() => { if let Some(i) = self.picked_text() { self.retype(i); } ui::redraw(hwnd); }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN if self.picked.is_some() => {
                let (dx, dy) = match key { VK_LEFT => (-far, 0.0), VK_RIGHT => (far, 0.0), VK_UP => (0.0, -far), _ => (0.0, far) };
                self.restyle(hwnd, |s| s.shift(dx, dy));
            }
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END => {
                self.pos.1 = match key { VK_UP => self.pos.1 - 60.0 / self.zoom, VK_DOWN => self.pos.1 + 60.0 / self.zoom, VK_PRIOR => self.pos.1 - page, VK_NEXT => self.pos.1 + page, VK_HOME => -1e9, _ => 1e9 };
                self.settle(hwnd);
                ui::redraw(hwnd);
            }
            k => if let Some(t) = TOOLS.iter().find(|t| t.3 as u16 == k.0) { self.set_tool(hwnd, t.0); },
        }
    }

    // ---- Painting ----

    fn strip(&self, c: Rect, s: f32) -> Option<StripView> {
        let full = Rect { w: c.w, ..c };
        if !self.tall(full, s) { return None; }
        let i = &self.doc.image;
        let bay = Rect::new(c.right(), c.y + 12.0, STRIP - 12.0, c.h - 24.0);
        let scale = (bay.w / i.w as f32).min(1.0);
        let h = i.h as f32 * scale;
        let see = (c.h * s) / self.zoom as f32;
        let slides = h > bay.h;
        // When the strip is longer than the window it slides, so the marker always stays in view.
        let along = ((self.pos.1 as f32).max(0.0) / (i.h as f32 - see).max(1.0)).clamp(0.0, 1.0);
        let top = if slides { (h - bay.h) * along } else { 0.0 };
        Some(StripView { bay: Rect { h: bay.h.min(h), ..bay }, scale, top, slides })
    }

    fn paint(&mut self, hwnd: HWND) {
        let s = ui::scale(hwnd);
        let c = self.canvas(hwnd);
        let strip = self.strip(c, s);
        if let Some(v) = &strip {
            let img = &self.doc.image;
            if !self.mini.as_ref().is_some_and(|m| std::ptr::eq(m.of, Arc::as_ptr(img))) {
                let z = (v.scale * s) as f64;
                let (w, h) = (((img.w as f64 * z).round() as usize).max(1), ((img.h as f64 * z).round() as usize).max(1));
                let mut px = vec![0; w * h];
                img.sample(0.0, 0.0, z, &mut px, w, h, 0);
                self.mini = Some(Mini { of: Arc::as_ptr(img), px, w, h });
            }
        } else { self.mini = None; }

        if self.glide.as_ref().is_some_and(|g| g.start.elapsed().as_secs_f32() * 1000.0 >= GLIDE_MS) { self.glide = None; }
        let ((zoom, pos), top, began) = (self.shown(), (BAR * s) as usize, Instant::now());
        let aim = self.hover.filter(|at| self.aims(hwnd, *at)).map(|at| ((at.0 as f32 / s, at.1 as f32 / s), self.to_image(hwnd, at)));
        let mut surface = self.surface.take();
        let me = &*self;
        ui::paint(hwnd, &mut surface, |f| {
            let (w, h) = (f.dib.w, f.dib.h);
            if h > top { me.doc.image.sample(pos.0, pos.1, zoom, &mut f.dib.pixels_mut()[top * w..], w, h - top, theme().canvas.0 & 0xFF_FFFF); }
        }, |p| {
            me.controls.begin();
            let z = zoom as f32 / s;
            let origin = (-pos.0 as f32 * z, BAR - pos.1 as f32 * z);
            p.clipped(c, || { me.paint_shapes(p, origin, z, s); if let Some((at, on)) = aim { me.paint_aim(p, at, on, z, s); } });
            if let Some(v) = &strip { me.paint_strip(p, v, c, s); }
            me.paint_bar(p, Rect::new(0.0, 0.0, me.surface_width(hwnd) / s, BAR));
            if me.has_options() {
                let a = me.controls.appear(0);
                p.faded(a, || me.paint_options(p, Rect { h: c.h + (1.0 - a) * 6.0, ..c }));
            }
            if me.glide.is_some() { ui::keep_moving(); }
            me.controls.draw_tip(p, Rect::new(0.0, 0.0, me.surface_width(hwnd) / s, c.bottom()));
        });
        self.surface = surface;
        // A picture too big to redraw smoothly goes straight to the end instead of stuttering.
        if began.elapsed().as_millis() > 40 { self.glide = None; }
    }

    fn surface_width(&self, hwnd: HWND) -> f32 { ui::client(hwnd).0 as f32 }

    fn paint_shapes(&self, p: &Painter, o: P, z: f32, px: f32) {
        let on = |r: Rect| Rect::new(o.0 + r.x * z, o.1 + r.y * z, r.w * z, r.h * z);
        let whole = on(self.image_rect());
        // Clipped to the picture, because that is all that gets exported.
        p.clipped(whole, || p.within(o, z, |p| for s in &self.doc.shapes { s.draw(p, &self.doc.image); }));
        p.outline(whole.grow(1.0), 0.0, 1.0, p.theme.line);

        // White with a dark edge shows on any picture. The accent is only for areas of the screen.
        let (white, edge) = (Color::rgb(0xFFFFFF), Color(0xB01C_1D1F));
        let dot = |q: P| { p.circle(q, 5.0, edge); p.circle(q, 4.0, white); };
        if let Some(i) = self.picked {
            let s = &self.doc.shapes[i];
            if s.is_line() { for q in [s.a, s.b] { dot((o.0 + q.0 * z, o.1 + q.1 * z)); } }
            else if s.is_box() { let r = on(s.area()); for (_, q) in handles(r) { dot(q); } }
            else {
                p.dashes(on(s.bounds()).grow(5.0), 3.0);
                if let Some(t) = self.typing.as_ref().filter(|t| t.at != t.from) {
                    // Inverted, because a fixed color would be lost on text or pictures of that color.
                    let layout = s.text_layout();
                    for r in s.text_areas(t.selected()) {
                        p.fill(on(r), s.color);
                        p.clipped(on(r), || p.within(o, z, |p| p.layout(&layout, s.a, s.color.contrast())));
                    }
                }
                if let Some(t) = self.typing.as_ref().filter(|t| self.caret_on && t.at == t.from) {
                    let units = s.text[..t.at].encode_utf16().count() as u32;
                    let (mut x, mut y, mut m) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
                    unsafe { let _ = s.text_layout().HitTestTextPosition(units, false, &mut x, &mut y, &mut m); }
                    let r = on(Rect::new(s.a.0 + x, s.a.1 + y, 0.0, if m.height > 0.0 { m.height } else { s.size * 1.3 }));
                    // Thin and on whole pixels, so that it isn't taken for a letter.
                    p.fill(Rect::new((r.x * px).round() / px, r.y, px.round().max(1.0) / px, r.h), s.color);
                }
            }
        }
        if self.tool == Tool::Crop {
            let r = on(self.crop);
            let dim = Color(0x9A00_0000);
            p.fill(Rect::new(whole.x, whole.y, whole.w, r.y - whole.y), dim);
            p.fill(Rect::new(whole.x, r.bottom(), whole.w, whole.bottom() - r.bottom()), dim);
            p.fill(Rect::new(whole.x, r.y, r.x - whole.x, r.h), dim);
            p.fill(Rect::new(r.right(), r.y, whole.right() - r.right(), r.h), dim);
            p.outline(r.grow(1.0), 0.0, 1.0, white);
            // Trim marks: heavy corners, short bars on the edges.
            let n = 18f32.min(r.w / 4.0).min(r.h / 4.0);
            for (width, color) in [(5.5, edge), (3.5, white)] { for ((x, y), q) in handles(r) {
                let (x, y) = (x as f32, y as f32);
                if x != 0.0 && y != 0.0 { p.polyline(&[(q.0, q.1 - y * n), q, (q.0 - x * n, q.1)], false, Some(width), color); }
                else { let (ax, ay) = (y.abs() * n / 2.0, x.abs() * n / 2.0); p.line((q.0 - ax, q.1 - ay), (q.0 + ax, q.1 + ay), width, color); }
            } }
        }
    }

    fn paint_strip(&self, p: &Painter, v: &StripView, c: Rect, s: f32) {
        let Some(m) = &self.mini else { return };
        let t = p.theme;
        p.fill(Rect::new(c.right(), c.y, STRIP, c.h), t.canvas);
        let from = ((v.top * s) as usize).min(m.h);
        let rows = ((v.bay.h * s) as usize).min(m.h - from);
        let r = Rect::new(v.bay.x, v.bay.y, m.w as f32 / s, rows as f32 / s);
        p.pixels(&m.px[from * m.w..(from + rows) * m.w], m.w, rows, r, false);
        let see = (c.h * s) / self.zoom as f32;
        let (a, b) = ((self.pos.1 as f32).max(0.0), (self.pos.1 as f32 + see).min(self.doc.image.h as f32));
        let y = |v2: f32| (r.y + v2 * v.scale - v.top).clamp(r.y, r.bottom());
        let shade = if t.dark { Color(0x8C00_0000) } else { Color(0x7AFF_FFFF) };
        p.fill(Rect::new(r.x, r.y, r.w, y(a) - r.y), shade);
        p.fill(Rect::new(r.x, y(b), r.w, r.bottom() - y(b)), shade);
        p.outline(Rect::new(r.x, y(a), r.w, (y(b) - y(a)).max(6.0)).grow(1.5), 2.0, 2.0, t.text);
        self.controls.add(STRIP_ID, r.grow(4.0), "");
    }

    fn paint_bar(&self, p: &Painter, r: Rect) {
        let (t, c) = (p.theme, &self.controls);
        p.fill(r, t.surface);
        p.fill(Rect::new(0.0, r.h - 1.0, r.w, 1.0), t.line);
        let mut x = 10.0;
        for (i, (tool, icon, tip, _)) in TOOLS.iter().enumerate() {
            let on = *tool == self.tool;
            c.button(p, i as u32 + 1, Rect::new(x, 8.0, 32.0, 32.0), if on { Look::Raised } else { Look::Quiet }, Some(*icon), "", tip, true);
            x += if i == 1 { 45.0 } else { 34.0 };
            if i == 1 { p.fill(Rect::new(x - 7.0, 16.0, 1.0, 16.0), t.line); }
        }
        p.fill(Rect::new(x + 4.0, 16.0, 1.0, 16.0), t.line);
        x += 11.0;
        c.button(p, UNDO, Rect::new(x, 8.0, 32.0, 32.0), Look::Quiet, Some(Icon::UNDO), "", "Undo  Ctrl+Z", self.doc.can_undo());
        c.button(p, REDO, Rect::new(x + 34.0, 8.0, 32.0, 32.0), Look::Quiet, Some(Icon::REDO), "", "Redo  Ctrl+Y", self.doc.can_redo());
        x += 74.0;

        let mut e = r.w - 10.0;
        let mut right = |w: f32| { e -= w; let b = Rect::new(e, 8.0, w, 32.0); e -= 6.0; b };
        c.button(p, COPY, right(76.0), Look::Primary, None, if self.copied { "Copied" } else { "Copy" }, "", true);
        c.button(p, SAVE, right(64.0), Look::Raised, None, "Save", "", true);
        if settings::get().ocr {
            c.button(p, COPY_TEXT, right(84.0), Look::Quiet, None, "Copy text", "", true);
        }
        // Size and zoom, or the latest news. Clicking switches between fitted and actual size.
        let text = self.note.clone().unwrap_or_else(|| format!("{}%", (self.zoom * 100.0).round()));
        let w = text_width(&text, Font::Body) + 20.0;
        if e - w > x {
            let b = Rect::new(e - w, 8.0, w, 32.0);
            if self.note.is_none() {
                c.add(ZOOM, b, if self.fitted { "Show at actual size" } else { "Fit in window" });
                p.round(b, 6.0, t.hover.alpha(c.warmth(ZOOM)));
            }
            p.text(&text, Font::Body, b, Align::Center, if self.note.is_some() || c.is_hot(ZOOM) { t.text } else { t.second });
        }
    }

    fn has_options(&self) -> bool { self.tool == Tool::Crop || self.kind().is_some_and(|k| k != Kind::Hide || self.picked.is_some()) }

    /// What the current tool or the selected shape can be set to.
    fn paint_options(&self, p: &Painter, area: Rect) {
        let (t, c) = (p.theme, &self.controls);
        let bar = |w: f32| {
            let r = Rect::new((area.x + (area.w - w) / 2.0).round(), area.bottom() - 64.0, w, 48.0);
            p.round(r.grow(1.0), 11.0, t.line);
            p.round(r, 10.0, t.surface);
            c.add(0, r, ""); // clicks between buttons shouldn't reach the picture
            r
        };
        if self.tool == Tool::Crop {
            let r = bar(296.0);
            let (w, h) = (self.crop.right().round() - self.crop.x.round(), self.crop.bottom().round() - self.crop.y.round());
            p.text(&format!("{w} × {h}"), Font::Strong, Rect::new(r.x + 16.0, r.y, 120.0, r.h), Align::Left, t.text);
            c.button(p, CANCEL, Rect::new(r.right() - 152.0, r.y + 8.0, 72.0, 32.0), Look::Quiet, None, "Cancel", "", true);
            c.button(p, APPLY, Rect::new(r.right() - 72.0, r.y + 8.0, 64.0, 32.0), Look::Primary, None, "Crop", "", true);
            return;
        }
        let Some(k) = self.kind() else { return };
        let sizes = self.has_size();
        let colors = k != Kind::Hide;
        let bin = self.picked.is_some();
        let w = 16.0 + if colors { 7.0 * 30.0 } else { 0.0 } + if k == Kind::Text { 9.0 + 96.0 + 9.0 + 32.0 } else if sizes { 9.0 + 3.0 * 32.0 } else { 0.0 } + if bin { if colors { 41.0 } else { 32.0 } } else { 0.0 };
        let r = bar(w);
        let mut x = r.x + 8.0;
        if colors {
            let now = self.color_now();
            for (i, col) in COLORS.iter().enumerate() {
                let id = COLOR + i as u32;
                let cell = Rect::new(x, r.y + 9.0, 30.0, 30.0);
                c.add(id, cell, "");
                let m = (x + 15.0, r.y + 24.0);
                if *col == now { p.ring(m, 12.0, 1.5, t.text); } else { p.ring(m, 12.0, 1.5, t.muted.alpha(c.warmth(id))); }
                p.circle(m, 8.0, *col);
                p.ring(m, 8.0, 1.0, t.line);
                x += 30.0;
            }
            // Any other color: a wheel of hues around the last one picked.
            c.add(OWN_COLOR, Rect::new(x, r.y + 9.0, 30.0, 30.0), "Other color");
            let m = (x + 15.0, r.y + 24.0);
            let used = !COLORS.contains(&now);
            if used { p.ring(m, 12.0, 1.5, t.text); } else { p.ring(m, 12.0, 1.5, t.muted.alpha(c.warmth(OWN_COLOR))); }
            for (i, hue) in HUES.iter().enumerate() {
                let arc: Vec<P> = (0..=4).map(|j| { let (sin, cos) = ((i as f32 + j as f32 / 4.0) * std::f32::consts::FRAC_PI_3).sin_cos(); (m.0 + cos * 6.75, m.1 + sin * 6.75) }).collect();
                p.polyline(&arc, false, Some(2.5), Color::rgb(*hue));
            }
            let own = if used { Some(now) } else { settings::get().own_color.map(Color::rgb) };
            if let Some(own) = own { p.circle(m, 4.5, own); }
            x += 30.0;
        }
        if sizes {
            p.fill(Rect::new(x + 4.0, r.y + 16.0, 1.0, 16.0), t.line);
            x += 9.0;
        }
        if sizes {
            let text = k == Kind::Text;
            let tips = if text { ["Smaller  Shift+wheel", "Font size  Shift+wheel", "Bigger  Shift+wheel"] } else { ["Thinner  Shift+wheel", "Thickness  Shift+wheel", "Thicker  Shift+wheel"] };
            for (id, dx, tip) in [(SMALLER, 0.0, tips[0]), (BIGGER, 68.0, tips[2])] {
                let cell = Rect::new(x + dx, r.y + 8.0, 28.0, 32.0);
                c.button(p, id, cell, Look::Quiet, None, "", tip, true);
                let m = (cell.x + 14.0, r.y + 24.0);
                p.line((m.0 - 4.5, m.1), (m.0 + 4.5, m.1), 1.5, t.second);
                if id == BIGGER { p.line((m.0, m.1 - 4.5), (m.0, m.1 + 4.5), 1.5, t.second); }
            }
            let cell = Rect::new(x + 28.0, r.y + 8.0, 40.0, 32.0);
            c.add(SIZE, cell, tips[1]);
            p.text(&format!("{}", self.size_now()), Font::Strong, cell, Align::Center, t.text);
            x += 96.0;
        }
        if k == Kind::Text {
            p.fill(Rect::new(x + 4.0, r.y + 16.0, 1.0, 16.0), t.line);
            x += 9.0;
            // A letter with an outline around it.
            let on = self.outline_now();
            c.button(p, OUTLINE, Rect::new(x, r.y + 8.0, 32.0, 32.0), if on { Look::Raised } else { Look::Quiet }, None, "", if on { "Outline is on" } else { "Outline is off" }, true);
            let (letter, at) = (text_layout("A", &note_format(17.0), 50.0), (x + 9.8, r.y + 12.0));
            outline_text(p, &letter, at, 1.6, if on { t.text } else { t.second });
            p.layout(&letter, at, if on { t.raised } else { t.surface });
            x += 32.0;
        }
        if bin {
            if colors { p.fill(Rect::new(x + 4.0, r.y + 16.0, 1.0, 16.0), t.line); x += 9.0; }
            c.button(p, DELETE, Rect::new(x, r.y + 8.0, 32.0, 32.0), Look::Quiet, Some(Icon::TRASH), "", "Delete  Del", true);
        }
    }
}

/// The word around a position in a text, or the run of spaces or signs there.
fn word_at(text: &str, at: usize) -> std::ops::Range<usize> {
    let kind = |c: char| if c.is_alphanumeric() || c == '_' { 0 } else if c.is_whitespace() { 1 } else { 2 };
    let (left, right) = (text[..at].chars().next_back().map(kind), text[at..].chars().next().map(kind));
    let Some(k) = [left, right].into_iter().flatten().min() else { return at..at };
    let start = text[..at].char_indices().rev().take_while(|c| kind(c.1) == k).last().map_or(at, |c| c.0);
    let end = text[at..].char_indices().find(|c| kind(c.1) != k).map_or(text.len(), |c| at + c.0);
    start..end
}

/// One step bigger or smaller: fine steps for small sizes, larger ones for large sizes.
fn next_size(size: f32, up: bool, (least, most): (f32, f32)) -> f32 {
    let step = |v: f32| if v < 20.0 { 1.0 } else if v < 48.0 { 2.0 } else if v < 120.0 { 4.0 } else { 8.0 };
    (if up { size + step(size) } else { size - step(size - 0.5) }).clamp(least, most)
}

/// Where a picture `len` pixels long may start, given the window pixels it has for itself and
/// has to keep free before and after. Fitted pictures land exactly on the limits, where rounding
/// can put the lower one above the upper one, so this must not use `clamp`, which then panics.
fn in_view(v: f64, len: f64, zoom: f64, [see, before, after]: [f64; 3]) -> f64 {
    let [see, before, after] = [see, before, after].map(|v| v / zoom);
    let v = if len + before + after <= see { (len + after - before - see) / 2.0 } else { v.min(len + after - see).max(-before) };
    (v * zoom).round() / zoom
}

/// Part of the way between two zooms and positions, along a path where one spot of the picture
/// stays put, so it doesn't swing sideways on the way.
fn between(from: (f64, (f64, f64)), to: (f64, (f64, f64)), t: f64) -> (f64, (f64, f64)) {
    let zoom = from.0 * (to.0 / from.0).powf(t);
    let way = if (to.0 - from.0).abs() > 1e-9 { (zoom - from.0) / (to.0 - from.0) } else { t };
    let axis = |a: f64, b: f64| (a * from.0 + (b * to.0 - a * from.0) * way) / zoom;
    (zoom, (axis(from.1.0, to.1.0), axis(from.1.1, to.1.1)))
}

struct StripView { bay: Rect, scale: f32, top: f32, slides: bool }

/// Moves the grabbed edges of `r` to `p`. Dragging past the far side swaps edges.
fn resize(r: Rect, e: (i8, i8), p: P) -> (Rect, (i8, i8)) {
    let axis = |lo: f32, hi: f32, e: i8, v: f32| match e {
        0 => (lo, hi, 0),
        -1 => if v <= hi { (v, hi, -1) } else { (hi, v, 1) },
        _ => if v >= lo { (lo, v, 1) } else { (v, lo, -1) },
    };
    let (x0, x1, ex) = axis(r.x, r.right(), e.0, p.0);
    let (y0, y1, ey) = axis(r.y, r.bottom(), e.1, p.1);
    (Rect::new(x0, y0, x1 - x0, y1 - y0), (ex, ey))
}

/// With Shift: lines snap to 45 degrees, boxes become squares.
fn straight(from: P, p: P, line: bool) -> P {
    let (dx, dy) = (p.0 - from.0, p.1 - from.1);
    if line {
        let step = std::f32::consts::FRAC_PI_4;
        let a = (dy.atan2(dx) / step).round() * step;
        let len = dx.hypot(dy);
        return (from.0 + a.cos() * len, from.1 + a.sin() * len);
    }
    let n = dx.abs().max(dy.abs());
    (from.0 + n.copysign(dx), from.1 + n.copysign(dy))
}

impl Handler for Editor {
    fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
        // Taking hold of the picture ends a glide at once.
        if matches!(msg, WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_SIZE | WM_DPICHANGED) { self.glide = None; }
        if msg == WM_LBUTTONDOWN || msg == WM_KEYDOWN && w.0 != VK_SHIFT.0 as usize { self.sizing = None; }
        // The typing position blinks at the speed set in Windows, starting over with every key and
        // click, and is gone while another window has the keyboard.
        if matches!(msg, WM_KEYDOWN | WM_CHAR | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_SETFOCUS) {
            self.caret_on = true;
            let blink = unsafe { GetCaretBlinkTime() };
            if blink != 0 && blink != u32::MAX { unsafe { SetTimer(Some(hwnd), CARET_TIMER, blink, None); } }
            if msg == WM_SETFOCUS && self.typing.is_some() { ui::redraw(hwnd); }
        }
        if msg == WM_KILLFOCUS || msg == WM_TIMER && w.0 == CARET_TIMER {
            if msg == WM_KILLFOCUS || self.typing.is_none() { unsafe { let _ = KillTimer(Some(hwnd), CARET_TIMER); } }
            self.caret_on = msg == WM_TIMER && !self.caret_on;
            if self.typing.is_some() { ui::redraw(hwnd); }
            if msg == WM_TIMER { return Some(0); }
        }
        if matches!(msg, WM_MOUSEMOVE | WM_MOUSELEAVE) {
            let before = self.hover.is_some_and(|at| self.aims(hwnd, at));
            self.hover = (msg == WM_MOUSEMOVE).then(|| ui::point(l));
            if before || self.hover.is_some_and(|at| self.aims(hwnd, at)) { ui::redraw(hwnd); }
        }
        // Ctrl and picking a tool change what the pointer would do, so show that without waiting for it to move.
        if (msg == WM_KEYUP || msg == WM_KEYDOWN && w.0 == VK_CONTROL.0 as usize) && self.drag == Drag::None {
            if self.hover.is_some_and(|_| matches!(self.tool, Tool::Draw(_))) { ui::redraw(hwnd); }
            let (x, y) = ui::cursor();
            unsafe { if WindowFromPoint(POINT { x, y }) == hwnd { SetCursor(LoadCursorW(None, self.cursor(hwnd)).ok()); } }
        }
        match msg {
            WM_PAINT => { self.paint(hwnd); return Some(0); }
            WM_ERASEBKGND => return Some(1),
            WM_SIZE => { if self.fitted { self.fit(hwnd); } else { self.settle(hwnd); } ui::redraw(hwnd); return Some(0); }
            WM_GETMINMAXINFO => {
                let s = ui::scale(hwnd);
                unsafe { (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: (640.0 * s) as i32, y: (400.0 * s) as i32 }; }
                return Some(0);
            }
            WM_DPICHANGED => unsafe {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                self.mini = None;
                return Some(0);
            },
            WM_SETTINGCHANGE | WM_THEMECHANGED => { ui::style_title(hwnd); ui::redraw(hwnd); return Some(0); }
            WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT => { unsafe { SetCursor(LoadCursorW(None, self.cursor(hwnd)).ok()); } return Some(1); }
            WM_TIMER if w.0 == NOTE_TIMER => { unsafe { let _ = KillTimer(Some(hwnd), NOTE_TIMER); } self.note = None; self.copied = false; ui::redraw(hwnd); return Some(0); }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let n = (w.0 >> 16) as i16 as f64 / 120.0;
                let (x, y) = ui::point(l);
                let mut q = POINT { x, y };
                unsafe { let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut q); }
                let s = ui::scale(hwnd);
                let on_size = matches!(self.controls.at((q.x as f32 / s, q.y as f32 / s)), Some(SMALLER | SIZE | BIGGER));
                if ui::key_down(VK_CONTROL) && msg == WM_MOUSEWHEEL {
                    self.zoom_to(hwnd, self.zoom * 1.2f64.powf(n), (q.x, q.y));
                } else if msg == WM_MOUSEWHEEL && self.has_size() && (ui::key_down(VK_SHIFT) || on_size) {
                    self.turned += n;
                    let steps = self.turned.trunc();
                    self.turned -= steps;
                    self.resize(hwnd, steps as i32);
                } else {
                    let far = n * 110.0 * ui::scale(hwnd) as f64 / self.zoom;
                    if msg == WM_MOUSEHWHEEL { self.pos.0 += far; } else if ui::key_down(VK_SHIFT) { self.pos.0 -= far; } else { self.pos.1 -= far; }
                    self.settle(hwnd);
                    ui::redraw(hwnd);
                }
                return Some(0);
            }
            WM_MBUTTONDOWN => { self.drag = Drag::Pan(ui::point(l), self.pos); unsafe { SetCapture(hwnd); } return Some(0); }
            WM_MBUTTONUP => { self.up(hwnd); return Some(0); }
            WM_CHAR if self.typing.is_some() => { self.type_char(hwnd, w.0 as u16); return Some(0); }
            WM_KEYDOWN => {
                let k = VIRTUAL_KEY(w.0 as u16);
                if self.typing.is_none() {
                    if let Some(id) = self.controls.message(hwnd, msg, w, l) { self.pressed(hwnd, id); return Some(0); }
                    if k == VK_TAB || (k == VK_ESCAPE && self.controls.keyboard_focus().is_some()) { if k == VK_ESCAPE { self.controls.clear_focus(); ui::redraw(hwnd); } return Some(0); }
                }
                self.key(hwnd, k);
                return Some(0);
            }
            COLORED => { self.recolor(hwnd, Color::rgb(w.0 as u32)); return Some(0); }
            PICKED => { self.save_to(hwnd); return Some(0); }
            WORKED => { self.worked(hwnd); return Some(0); }
            WM_DESTROY => {
                let now = (self.text_size, self.line_size, self.text_outline);
                let s = settings::get();
                if (s.text_size, s.line_size, s.text_outline) != now { let _ = settings::change(|s| (s.text_size, s.line_size, s.text_outline) = now); }
                for t in self.workers.drain(..) { let _ = t.join(); } // let a save finish
                if let Some(f) = self.on_close.take() { ui::later(0, f); }
                return Some(0);
            }
            _ => {}
        }
        if self.drag != Drag::None {
            match msg { WM_MOUSEMOVE => { self.moved(hwnd, l); return Some(0); } WM_LBUTTONUP => { self.up(hwnd); return Some(0); } WM_CAPTURECHANGED => { self.drag = Drag::None; return Some(0); } _ => {} }
        }
        if let Some(id) = self.controls.message(hwnd, msg, w, l) { self.pressed(hwnd, id); return Some(0); }
        if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
            let s = ui::scale(hwnd);
            let at = ui::point(l);
            if self.controls.is_hot(STRIP_ID) { self.controls.release(); self.drag = Drag::Strip; unsafe { SetCapture(hwnd); } self.strip_drag(hwnd, at.1 as f32 / s); }
            else if !self.controls.over_any() && self.canvas(hwnd).contains((at.0 as f32 / s, at.1 as f32 / s)) { self.down(hwnd, l, msg == WM_LBUTTONDBLCLK); }
            return Some(0);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glide_starts_ends_and_holds_one_spot() {
        let (a, b) = ((0.3, (-90.0, 0.0)), (1.0, (400.0, 700.0)));
        let near = |p: f64, q: f64| (p - q).abs() < 1e-6;
        for (t, want) in [(0.0, a), (1.0, b)] { let g = between(a, b, t); assert!(near(g.0, want.0) && near(g.1.0, want.1.0) && near(g.1.1, want.1.1)); }
        let still = (b.1.0 * b.0 - a.1.0 * a.0) / (b.0 - a.0); // the spot both views show in the same place
        for t in [0.2, 0.5, 0.9] { let g = between(a, b, t); assert!(near((still - g.1.0) * g.0, (still - a.1.0) * a.0)); }
    }

    #[test]
    fn a_double_click_takes_the_word() {
        let t = "se\u{f1}al 42, ok";
        for (at, want) in [(0, "se\u{f1}al"), (2, "se\u{f1}al"), (6, "se\u{f1}al"), (7, "42"), (9, "42"), (10, " "), (t.len(), "ok")] { assert_eq!(&t[word_at(t, at)], want, "{at}"); }
        assert_eq!(word_at("", 0), 0..0);
    }

    #[test]
    fn sizes_go_up_and_back_down_the_same_way() {
        // Each starts at a size that is one of its steps.
        for (range, start) in [(TEXT_SIZES, 28.0), (LINE_SIZES, 5.0)] {
            let (mut size, mut met) = (range.0, false);
            while size < range.1 {
                met |= size == start;
                let up = next_size(size, true, range);
                assert!(up > size && next_size(up, false, range) == size, "{size} {up}");
                size = up;
            }
            assert!(met);
            assert_eq!((next_size(range.1, true, range), next_size(range.0, false, range)), (range.1, range.0));
        }
    }

    #[test]
    fn any_picture_fits_any_window() {
        for len in (50..4000).step_by(37) {
            for see in 200..1500 {
                let (see, len) = (see as f64, len as f64);
                let zoom = ((see - 112.0) / len).min(1.0); // what fitting to the window does
                for v in [-1e9, 0.0, 1e9] {
                    let at = in_view(v, len, zoom, [see, 28.0, 84.0]);
                    assert!((-at * zoom) >= 27.0 && (len - at) * zoom <= see - 83.0, "{len} in {see}: {at}");
                }
            }
        }
    }
}
