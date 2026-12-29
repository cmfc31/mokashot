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
const PICKED: u32 = WM_APP + 20; // a file name was chosen
const WORKED: u32 = WM_APP + 21; // copying, saving or reading finished
const NOTE_TIMER: usize = 2;

const COLORS: [Color; 6] = [Color::rgb(0xF0484E), AMBER, Color::rgb(0x2FA66A), Color::rgb(0x3E86F5), Color::rgb(0x1C1D1F), Color::rgb(0xFFFFFF)];
const LINES: [f32; 3] = [3.0, 5.0, 9.0];
const TEXTS: [f32; 3] = [18.0, 28.0, 44.0];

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
const COPY_JSON: u32 = 25;
const ZOOM: u32 = 26;
const APPLY: u32 = 27;
const CANCEL: u32 = 28;
const DELETE: u32 = 29;
const COLOR: u32 = 40;
const WIDTH: u32 = 50;
const STRIP_ID: u32 = 60;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Pan((i32, i32), (f64, f64)),
    Strip,
    New,             // drawing the last shape
    Move(P, bool),   // the selected shape, from here; whether it has moved yet
    Shape(i8, i8, bool), // a handle of the selected shape
    CropNew(P),
    CropMove(P),
    CropEdge(i8, i8),
}

struct Typing { at: usize, fresh: bool }

struct Mini { of: *const Image, px: Vec<u32>, w: usize, h: usize }

pub struct Editor {
    doc: Document,
    tool: Tool,
    picked: Option<usize>,
    typing: Option<Typing>,
    crop: Rect,
    drag: Drag,
    zoom: f64, // window pixels per image pixel
    fitted: bool,
    pos: (f64, f64), // image pixel at the canvas corner
    color: Color,
    marker: Color,
    level: usize,
    mini: Option<Mini>,
    surface: Option<Surface>,
    controls: Controls,
    note: Option<String>,
    copied: bool,
    chosen: Rc<RefCell<Option<PathBuf>>>,
    answers: Arc<Mutex<Vec<Result<String, String>>>>,
    workers: Vec<JoinHandle<()>>,
    on_close: Option<Box<dyn FnOnce()>>,
}

pub fn open(image: Arc<Image>, on_close: impl FnOnce() + 'static) -> HWND {
    let work = { let c = ui::cursor(); ui::work_area(IRect::new(c.0, c.1, 1, 1)) };
    let title = format!("{} × {} – ScrollSnap", image.w, image.h);
    let (iw, ih) = (image.w as f32, image.h as f32);
    let e = Editor {
        doc: Document::new(image), tool: Tool::Select, picked: None, typing: None, crop: Rect::default(), drag: Drag::None, zoom: 1.0, fitted: true, pos: (0.0, 0.0),
        color: COLORS[0], marker: AMBER, level: 1, mini: None, surface: None, controls: Controls::default(), note: None, copied: false,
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
        let t = format!("{} × {} – ScrollSnap", self.doc.image.w, self.doc.image.h);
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
            if t.fresh { self.doc.forget(); }
            self.picked = None;
        }
        ui::redraw(hwnd);
    }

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

    fn read_text(&mut self, hwnd: HWND, json: bool) {
        self.end_typing(hwnd);
        let i = self.doc.flatten();
        self.say(hwnd, "Reading text".into(), 60_000);
        self.work(hwnd, move || {
            let lines = ocr::read(&i).map_err(|e| format!("Couldn't read text: {}", e.message()))?;
            if lines.is_empty() { return Err("No text found".into()); }
            let out = if json { ocr::to_json(&lines, i.w, i.h) } else { ocr::to_text(&lines) };
            image::copy_text(&out).map_err(|e| format!("Couldn't copy: {}", e.message()))?;
            Ok(format!("{} lines copied", lines.len()))
        });
    }

    fn worked(&mut self, hwnd: HWND) {
        let all: Vec<_> = self.answers.lock().unwrap().drain(..).collect();
        for a in all {
            match a {
                Ok(t) if t == "Copied" => { self.copied = true; self.note = None; unsafe { SetTimer(Some(hwnd), NOTE_TIMER, 1500, None); } ui::redraw(hwnd); }
                Ok(t) => self.say(hwnd, t, 3000),
                Err(t) => self.say(hwnd, t, 6000),
            }
        }
    }

    fn pressed(&mut self, hwnd: HWND, id: u32) {
        match id {
            1..=9 => self.set_tool(hwnd, TOOLS[id as usize - 1].0),
            UNDO | REDO => self.step(hwnd, id == UNDO),
            COPY => self.copy(hwnd),
            SAVE => self.save(hwnd),
            COPY_TEXT | COPY_JSON => self.read_text(hwnd, id == COPY_JSON),
            ZOOM => if self.fitted && self.zoom < 1.0 { let (w, h) = ui::client(hwnd); self.zoom_to(hwnd, 1.0, (w / 2, h / 2)); } else { self.fit(hwnd); ui::redraw(hwnd); },
            APPLY => self.apply_crop(hwnd),
            CANCEL => self.set_tool(hwnd, Tool::Select),
            DELETE => self.delete(hwnd),
            _ if (COLOR..COLOR + 6).contains(&id) => {
                let c = COLORS[(id - COLOR) as usize];
                if self.kind() == Some(Kind::Highlight) { self.marker = c } else { self.color = c }
                self.restyle(hwnd, |s| s.color = c);
            }
            _ if (WIDTH..WIDTH + 3).contains(&id) => {
                self.level = (id - WIDTH) as usize;
                let l = self.level;
                self.restyle(hwnd, |s| s.size = if s.kind == Kind::Text { TEXTS[l] } else { LINES[l] });
            }
            _ => {}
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
        let at = ui::point(l);
        let p = self.to_image(hwnd, at);
        let slack = self.near(hwnd, 6.0);
        self.controls.clear_focus();
        if self.typing.is_some() {
            let inside = self.doc.shapes.last().is_some_and(|s| s.bounds().grow(slack).contains(p));
            self.end_typing(hwnd);
            // Clicking away finishes the text; it doesn't also start another one.
            if !inside { self.set_tool(hwnd, Tool::Select); return; }
        }
        unsafe { SetCapture(hwnd); }
        self.drag = match self.tool {
            Tool::Crop => {
                let whole = self.crop == self.image_rect();
                match edge_at(self.crop, p, self.near(hwnd, 9.0)) {
                    Some((x, y)) => Drag::CropEdge(x, y),
                    None if self.crop.contains(p) && !whole => Drag::CropMove(p),
                    None => Drag::CropNew(p),
                }
            }
            Tool::Draw(Kind::Text) => {
                self.doc.remember();
                let size = TEXTS[self.level];
                self.doc.shapes.push(Shape::new(Kind::Text, self.color, size, (p.0, p.1 - size * 0.7)));
                self.picked = Some(self.doc.shapes.len() - 1);
                self.typing = Some(Typing { at: 0, fresh: true });
                Drag::None
            }
            Tool::Draw(k) => {
                self.doc.remember();
                self.picked = None;
                self.doc.shapes.push(Shape::new(k, if k == Kind::Highlight { self.marker } else { self.color }, LINES[self.level], p));
                Drag::New
            }
            Tool::Select => {
                if let Some(h) = self.handle_at(hwnd, p) { Drag::Shape(h.0, h.1, false) }
                else if let Some(i) = self.doc.shapes.iter().rposition(|s| s.hit(p, slack)) {
                    self.picked = Some(i);
                    if double && self.doc.shapes[i].kind == Kind::Text {
                        self.doc.remember();
                        let s = self.doc.shapes.remove(i);
                        self.typing = Some(Typing { at: s.text.len(), fresh: false });
                        self.doc.shapes.push(s);
                        self.picked = Some(self.doc.shapes.len() - 1);
                        Drag::None
                    } else { Drag::Move(p, false) }
                } else { self.picked = None; Drag::Pan(at, self.pos) }
            }
        };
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
            Drag::New => {
                let s = self.doc.shapes.last_mut().unwrap();
                if s.kind == Kind::Pen { s.points.push(p); } else {
                    if shift { p = straight(s.a, p, s.is_line()); }
                    s.b = p;
                }
            }
            Drag::Move(from, begun) => {
                if !begun { self.doc.remember(); }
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
        if was == Drag::New {
            if self.doc.shapes.last().is_some_and(|s| s.is_nothing()) { self.doc.shapes.pop(); self.doc.forget(); }
        }
        ui::redraw(hwnd);
    }

    fn cursor(&self, hwnd: HWND) -> PCWSTR {
        let c = ui::cursor();
        let mut q = POINT { x: c.0, y: c.1 };
        unsafe { let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut q); }
        let s = ui::scale(hwnd);
        if self.controls.over_any() || !self.canvas(hwnd).contains((q.x as f32 / s, q.y as f32 / s)) { return IDC_ARROW; }
        let p = self.to_image(hwnd, (q.x, q.y));
        let sizing = |e: (i8, i8)| match e { (0, _) => IDC_SIZENS, (_, 0) => IDC_SIZEWE, (a, b) if a == b => IDC_SIZENWSE, _ => IDC_SIZENESW };
        match (self.tool, self.drag) {
            (_, Drag::Pan(..)) => IDC_SIZEALL,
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
                None if self.doc.shapes.iter().any(|x| x.hit(p, self.near(hwnd, 6.0))) => IDC_SIZEALL,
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
        s.text.insert_str(t.at, text);
        t.at += text.len();
    }

    fn typing_key(&mut self, hwnd: HWND, key: VIRTUAL_KEY) {
        let ctrl = ui::key_down(VK_CONTROL);
        let (Some(t), Some(s)) = (self.typing.as_mut(), self.doc.shapes.last_mut()) else { return };
        let before = s.text[..t.at].chars().next_back().map_or(t.at, |c| t.at - c.len_utf8());
        let after = s.text[t.at..].chars().next().map_or(t.at, |c| t.at + c.len_utf8());
        match key {
            VK_LEFT => t.at = before,
            VK_RIGHT => t.at = after,
            VK_HOME => t.at = s.text[..t.at].rfind('\n').map_or(0, |i| i + 1),
            VK_END => t.at = s.text[t.at..].find('\n').map_or(s.text.len(), |i| t.at + i),
            VK_BACK => { s.text.replace_range(before..t.at, ""); t.at = before; }
            VK_DELETE => { s.text.replace_range(t.at..after, ""); }
            VK_RETURN if ui::key_down(VK_SHIFT) => self.insert("\n"),
            VK_RETURN | VK_ESCAPE => { self.end_typing(hwnd); self.tool = Tool::Select; }
            VK_V if ctrl => if let Some(x) = image::paste_text() { self.insert(&x.replace("\r\n", "\n").replace(['\r', '\t'], " ")); },
            _ => return,
        }
        ui::redraw(hwnd);
    }

    fn key(&mut self, hwnd: HWND, key: VIRTUAL_KEY) {
        if self.typing.is_some() && !(ui::key_down(VK_CONTROL) && matches!(key, VK_S | VK_C | VK_Z)) { return self.typing_key(hwnd, key); }
        let (ctrl, shift) = (ui::key_down(VK_CONTROL), ui::key_down(VK_SHIFT));
        let page = (self.canvas(hwnd).h * ui::scale(hwnd)) as f64 / self.zoom * 0.9;
        let far = if shift { 10.0 } else { 1.0 };
        let middle = { let (w, h) = ui::client(hwnd); (w / 2, h / 2) };
        match key {
            VK_C if ctrl => self.copy(hwnd),
            VK_S if ctrl => self.save(hwnd),
            VK_Z if ctrl => self.step(hwnd, !shift),
            VK_Y if ctrl => self.step(hwnd, false),
            VK_0 if ctrl => { self.fit(hwnd); ui::redraw(hwnd); }
            VK_1 if ctrl => self.zoom_to(hwnd, 1.0, middle),
            VK_OEM_PLUS | VK_ADD if ctrl => self.zoom_to(hwnd, self.zoom * 1.25, middle),
            VK_OEM_MINUS | VK_SUBTRACT if ctrl => self.zoom_to(hwnd, self.zoom / 1.25, middle),
            _ if ctrl => {}
            VK_DELETE | VK_BACK => self.delete(hwnd),
            VK_ESCAPE => if self.tool != Tool::Select { self.set_tool(hwnd, Tool::Select) } else if self.picked.take().is_some() { ui::redraw(hwnd) } else { ui::close(hwnd) },
            VK_RETURN if self.tool == Tool::Crop => self.apply_crop(hwnd),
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

        let (zoom, pos, top) = (self.zoom, self.pos, (BAR * s) as usize);
        let mut surface = self.surface.take();
        let me = &*self;
        ui::paint(hwnd, &mut surface, |f| {
            let (w, h) = (f.dib.w, f.dib.h);
            if h > top { me.doc.image.sample(pos.0, pos.1, zoom, &mut f.dib.pixels_mut()[top * w..], w, h - top, theme().canvas.0 & 0xFF_FFFF); }
        }, |p| {
            me.controls.begin();
            let z = zoom as f32 / s;
            let origin = (-pos.0 as f32 * z, BAR - pos.1 as f32 * z);
            p.clipped(c, || me.paint_shapes(p, origin, z));
            if let Some(v) = &strip { me.paint_strip(p, v, c, s); }
            me.paint_bar(p, Rect::new(0.0, 0.0, me.surface_width(hwnd) / s, BAR));
            me.paint_options(p, c);
            me.controls.draw_tip(p, Rect::new(0.0, 0.0, me.surface_width(hwnd) / s, c.bottom()));
        });
        self.surface = surface;
    }

    fn surface_width(&self, hwnd: HWND) -> f32 { ui::client(hwnd).0 as f32 }

    fn paint_shapes(&self, p: &Painter, o: P, z: f32) {
        let on = |r: Rect| Rect::new(o.0 + r.x * z, o.1 + r.y * z, r.w * z, r.h * z);
        let whole = on(self.image_rect());
        // Clipped to the picture, because that is all that gets exported.
        p.clipped(whole, || p.within(o, z, |p| for s in &self.doc.shapes { s.draw(p, &self.doc.image); }));
        p.outline(whole.grow(1.0), 0.0, 1.0, p.theme.line);

        let dot = |q: P| { p.circle(q, 4.5, AMBER); p.circle(q, 3.0, Color::rgb(0xFFFFFF)); };
        if let Some(i) = self.picked {
            let s = &self.doc.shapes[i];
            if s.is_line() { for q in [s.a, s.b] { dot((o.0 + q.0 * z, o.1 + q.1 * z)); } }
            else if s.is_box() { let r = on(s.area()); p.outline(on(s.bounds()).grow(2.0), 0.0, 1.5, AMBER); for (_, q) in handles(r) { dot(q); } }
            else {
                p.outline(on(s.bounds()).grow(5.0), 3.0, 1.5, AMBER);
                if let Some(t) = &self.typing {
                    let units = s.text[..t.at].encode_utf16().count() as u32;
                    let (mut x, mut y, mut m) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
                    unsafe { let _ = s.text_layout().HitTestTextPosition(units, false, &mut x, &mut y, &mut m); }
                    let r = on(Rect::new(s.a.0 + x, s.a.1 + y, 0.0, if m.height > 0.0 { m.height } else { s.size * 1.3 }));
                    p.fill(Rect::new(r.x, r.y, 1.5, r.h), AMBER);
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
            p.outline(r, 0.0, 1.0, AMBER);
            // Trim marks: heavy corners, short bars on the edges.
            let n = 18f32.min(r.w / 4.0).min(r.h / 4.0);
            for ((x, y), q) in handles(r) {
                let (x, y) = (x as f32, y as f32);
                if x != 0.0 && y != 0.0 { p.polyline(&[(q.0, q.1 - y * n), q, (q.0 - x * n, q.1)], false, Some(3.5), AMBER); }
                else { let (ax, ay) = (y.abs() * n / 2.0, x.abs() * n / 2.0); p.line((q.0 - ax, q.1 - ay), (q.0 + ax, q.1 + ay), 3.5, AMBER); }
            }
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
        p.outline(Rect::new(r.x, y(a), r.w, (y(b) - y(a)).max(6.0)).grow(1.5), 2.0, 2.0, AMBER);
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
            c.button(p, COPY_JSON, right(88.0), Look::Quiet, None, "Copy JSON", "", true);
            c.button(p, COPY_TEXT, right(84.0), Look::Quiet, None, "Copy text", "", true);
        }
        // Size and zoom, or the latest news. Clicking switches between fitted and actual size.
        let text = self.note.clone().unwrap_or_else(|| format!("{}%", (self.zoom * 100.0).round()));
        let w = text_width(&text, Font::Body) + 20.0;
        if e - w > x {
            let b = Rect::new(e - w, 8.0, w, 32.0);
            if self.note.is_none() {
                c.add(ZOOM, b, if self.fitted { "Show at actual size" } else { "Fit in window" });
                if c.is_hot(ZOOM) { p.round(b, 6.0, t.hover); }
            }
            p.text(&text, Font::Body, b, Align::Center, if self.note.is_some() || c.is_hot(ZOOM) { t.text } else { t.second });
        }
    }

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
        if k == Kind::Hide && self.picked.is_none() { return; }
        let sizes = !matches!(k, Kind::Highlight | Kind::Hide);
        let colors = k != Kind::Hide;
        let bin = self.picked.is_some();
        let w = 16.0 + if colors { 6.0 * 30.0 } else { 0.0 } + if sizes { 9.0 + 3.0 * 32.0 } else { 0.0 } + if bin { if colors { 41.0 } else { 32.0 } } else { 0.0 };
        let r = bar(w);
        let mut x = r.x + 8.0;
        let picked = self.picked.map(|i| &self.doc.shapes[i]);
        if colors {
            let now = picked.map_or(if k == Kind::Highlight { self.marker } else { self.color }, |s| s.color);
            for (i, col) in COLORS.iter().enumerate() {
                let id = COLOR + i as u32;
                let cell = Rect::new(x, r.y + 9.0, 30.0, 30.0);
                c.add(id, cell, "");
                let m = (x + 15.0, r.y + 24.0);
                if *col == now { p.ring(m, 12.0, 1.5, t.text); } else if c.is_hot(id) { p.ring(m, 12.0, 1.5, t.muted); }
                p.circle(m, 8.0, *col);
                p.ring(m, 8.0, 1.0, t.line);
                x += 30.0;
            }
        }
        if sizes {
            p.fill(Rect::new(x + 4.0, r.y + 16.0, 1.0, 16.0), t.line);
            x += 9.0;
            let list = if k == Kind::Text { TEXTS } else { LINES };
            let now = picked.map_or(list[self.level], |s| s.size);
            for (i, size) in list.iter().enumerate() {
                let id = WIDTH + i as u32;
                let cell = Rect::new(x, r.y + 8.0, 32.0, 32.0);
                c.button(p, id, cell, if *size == now { Look::Raised } else { Look::Quiet }, None, "", "", true);
                let ink = if *size == now { t.text } else { t.second };
                if k == Kind::Text { p.layout(&text_layout("A", &note_format(12.0 + 4.0 * i as f32), 50.0), (cell.x + 11.5 - 1.5 * i as f32, cell.y + 8.0 - 2.8 * i as f32), ink); }
                else { p.line((x + 9.0, r.y + 24.0), (x + 23.0, r.y + 24.0), [1.5, 3.0, 5.5][i], ink); }
                x += 32.0;
            }
        }
        if bin {
            if colors { p.fill(Rect::new(x + 4.0, r.y + 16.0, 1.0, 16.0), t.line); x += 9.0; }
            c.button(p, DELETE, Rect::new(x, r.y + 8.0, 32.0, 32.0), Look::Quiet, Some(Icon::TRASH), "", "Delete  Del", true);
        }
    }
}

/// Where a picture `len` pixels long may start, given the window pixels it has for itself and
/// has to keep free before and after. Fitted pictures land exactly on the limits, where rounding
/// can put the lower one above the upper one, so this must not use `clamp`, which then panics.
fn in_view(v: f64, len: f64, zoom: f64, [see, before, after]: [f64; 3]) -> f64 {
    let [see, before, after] = [see, before, after].map(|v| v / zoom);
    let v = if len + before + after <= see { (len + after - before - see) / 2.0 } else { v.min(len + after - see).max(-before) };
    (v * zoom).round() / zoom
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
                if ui::key_down(VK_CONTROL) && msg == WM_MOUSEWHEEL {
                    let (x, y) = ui::point(l);
                    let mut q = POINT { x, y };
                    unsafe { let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut q); }
                    self.zoom_to(hwnd, self.zoom * 1.2f64.powf(n), (q.x, q.y));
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
            PICKED => { self.save_to(hwnd); return Some(0); }
            WORKED => { self.worked(hwnd); return Some(0); }
            WM_DESTROY => {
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
