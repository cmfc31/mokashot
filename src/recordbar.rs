//! The bar under a recording: choose format and sound, start, pause, stop.

use crate::gfx::*;
use crate::image::IRect;
use crate::record::{self, Plan, Recorder};
use crate::settings::{self, Format};
use crate::ui::{self, Controls, Handler, Look, Outline};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Posted by the app: start if ready, stop if recording.
pub const ADVANCE: u32 = WM_APP + 10;
const WORKED: u32 = WM_APP + 11;

const FORMAT: u32 = 1; // and 2
const SYSTEM: u32 = 3;
const MICROPHONE: u32 = 4;
const START: u32 = 5;
const PAUSE: u32 = 6;
const STOP: u32 = 7;
const DISCARD: u32 = 8;
const SIZE: (f32, f32) = (372.0, 48.0);

#[derive(Clone, Copy, PartialEq)]
enum Stage { Ready, Working(&'static str), Live, Ended }

type Done = Box<dyn FnOnce(Option<PathBuf>)>;
type Outcome = Result<Option<PathBuf>, String>;

struct Bar {
    area: IRect,
    stage: Stage,
    recorder: Arc<Mutex<Option<Recorder>>>,
    outcome: Arc<Mutex<Option<Outcome>>>,
    note: String,
    clock: String,
    paused: bool,
    surface: Option<Surface>,
    controls: Controls,
    outline: Outline,
    done: Option<Done>,
}

pub fn open(area: IRect, done: impl FnOnce(Option<PathBuf>) + 'static) -> HWND {
    let bar = Bar {
        area, stage: Stage::Ready, recorder: Default::default(), outcome: Default::default(), note: String::new(), clock: "00:00".into(), paused: false,
        surface: None, controls: Controls::default(), outline: Outline::new(area, AMBER), done: Some(Box::new(done)),
    };
    let hwnd = ui::create("ScrollSnap recording", WS_POPUP, ui::FLOATING, IRect::new(area.x, area.y, 10, 10), Box::new(bar));
    ui::style_floating(hwnd);
    place(hwnd, area, SIZE.1);
    unsafe {
        let _ = RegisterHotKey(Some(hwnd), 1, HOT_KEY_MODIFIERS(0), VK_ESCAPE.0 as u32);
        SetTimer(Some(hwnd), 1, 200, None);
    }
    warm_up(area);
    hwnd
}

/// Finds a working encoder while the user is still choosing, so starting is immediate.
fn warm_up(area: IRect) {
    let f = settings::get().format;
    std::thread::spawn(move || { if record::ffmpeg().is_some() { record::choose(f, area.w & !1, area.h & !1); } });
}

fn place(hwnd: HWND, area: IRect, height: f32) {
    let s = ui::scale(hwnd);
    let (w, h, gap) = ((SIZE.0 * s) as i32, (height * s) as i32, (12.0 * s) as i32);
    let work = ui::work_area(area);
    let x = (area.x + (area.w - w) / 2).clamp(work.x + gap, (work.right() - w - gap).max(work.x + gap));
    let y = if area.bottom() + gap + h <= work.bottom() { area.bottom() + gap }
        else if area.y - gap - h >= work.y { area.y - gap - h }
        else { work.bottom() - h - gap };
    unsafe { let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW); }
}

impl Bar {
    /// Runs slow recorder work off this thread; WORKED arrives when it is finished.
    fn work(&mut self, hwnd: HWND, label: &'static str, f: impl FnOnce(&mut Option<Recorder>) -> Outcome + Send + 'static) {
        self.stage = Stage::Working(label);
        ui::redraw(hwnd);
        let (r, o, h) = (self.recorder.clone(), self.outcome.clone(), hwnd.0 as usize);
        std::thread::spawn(move || {
            let result = f(&mut r.lock().unwrap());
            *o.lock().unwrap() = Some(result);
            unsafe { let _ = PostMessageW(Some(HWND(h as *mut _)), WORKED, WPARAM(0), LPARAM(0)); }
        });
    }

    fn start(&mut self, hwnd: HWND) {
        let s = settings::get();
        let output = match settings::new_file(&s.video_folder, "Recording", s.format.extension()) {
            Ok(p) => p,
            Err(e) => { self.note = format!("Can't write to the recordings folder: {e}"); return self.show_note(hwnd); }
        };
        let plan = Plan { area: self.area, fps: s.fps, format: s.format, system: s.system_sound, microphone: s.microphone.then_some(s.microphone_name), output };
        unsafe { let _ = UnregisterHotKey(Some(hwnd), 1); }
        self.work(hwnd, "Starting", move |r| { *r = Some(Recorder::start(plan)?); Ok(None) });
    }

    fn stop(&mut self, hwnd: HWND) {
        self.work(hwnd, "Saving", |r| r.as_mut().map_or(Ok(None), |r| r.save().map(Some)));
    }

    fn worked(&mut self, hwnd: HWND) {
        let Some(outcome) = self.outcome.lock().unwrap().take() else { return };
        match outcome {
            Ok(None) if self.stage != Stage::Working("Discarding") => {
                self.stage = Stage::Live;
                self.outline.set(if self.is_paused() { theme().muted } else { theme().record });
                self.tick(hwnd);
            }
            Ok(path) => self.end(hwnd, path),
            Err(e) => { self.end(hwnd, None); ui::later(0, move || ui::problem(&e)); }
        }
        ui::redraw(hwnd);
    }

    fn is_paused(&self) -> bool { self.recorder.lock().unwrap().as_ref().is_some_and(|r| r.paused) }

    fn end(&mut self, hwnd: HWND, path: Option<PathBuf>) {
        self.stage = Stage::Ended;
        if let Some(d) = self.done.take() { ui::later(0, move || d(path)); }
        ui::close(hwnd);
    }

    fn show_note(&self, hwnd: HWND) {
        place(hwnd, self.area, if self.note.is_empty() { SIZE.1 } else { SIZE.1 + 30.0 });
        ui::redraw(hwnd);
    }

    fn tick(&mut self, hwnd: HWND) {
        if self.stage != Stage::Live { return; }
        let (clock, note, alive, paused) = {
            let mut g = self.recorder.lock().unwrap();
            let Some(r) = g.as_mut() else { return };
            let t = r.elapsed().as_secs();
            let clock = if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{:02}:{:02}", t / 60, t % 60) };
            let s = r.sound();
            let mut note = vec![];
            if s.no_system { note.push("No playback device, so no system sound"); }
            if s.no_microphone { note.push("Microphone not found"); } else if s.silent_microphone { note.push("Microphone is silent, check its mute"); }
            (clock, note.join(". "), r.paused || r.running(), r.paused)
        };
        if !alive { return self.stop(hwnd); } // ffmpeg quit by itself: keep what there is
        if note != self.note { self.note = note; self.show_note(hwnd); }
        if clock != self.clock || paused != self.paused { self.clock = clock; self.paused = paused; ui::redraw(hwnd); }
    }

    fn paint(&mut self, hwnd: HWND) {
        let (c, stage, s) = (&self.controls, self.stage, settings::get());
        let (clock, note, paused) = (&self.clock, &self.note, self.paused);
        ui::paint(hwnd, &mut self.surface, |_| {}, |p| {
            let t = p.theme;
            c.begin();
            p.fill(Rect::new(0.0, 0.0, SIZE.0, 100.0), t.surface);
            let b = |x: f32, w: f32| Rect::new(x, 8.0, w, 32.0);
            let sound = |on: bool, yes: Icon, no: Icon| if on { yes } else { no };
            match stage {
                Stage::Ready => {
                    c.choice(p, FORMAT, b(8.0, 128.0), &["MP4", "WebM"], (s.format == Format::WebM) as usize);
                    c.button(p, SYSTEM, b(148.0, 32.0), Look::Quiet, Some(sound(s.system_sound, Icon::SPEAKER, Icon::SPEAKER_OFF)), "", "", true);
                    c.button(p, MICROPHONE, b(184.0, 32.0), Look::Quiet, Some(sound(s.microphone, Icon::MIC, Icon::MIC_OFF)), "", "", true);
                    let r = b(228.0, 96.0);
                    c.button(p, START, r, Look::Primary, None, "    Record", "", true);
                    p.circle((r.x + 20.0, r.y + 16.0), 5.0, p.theme.record);
                    c.button(p, DISCARD, b(332.0, 32.0), Look::Quiet, Some(Icon::CLOSE), "", "", true);
                }
                Stage::Live => {
                    if paused { p.icon(Icon::PAUSE, b(12.0, 20.0), t.second); } else { p.circle((22.0, 24.0), 5.0, t.record); }
                    p.text(clock, Font::Timer, b(38.0, 80.0), Align::Left, t.text);
                    p.icon(sound(s.system_sound, Icon::SPEAKER, Icon::SPEAKER_OFF), b(120.0, 28.0), t.muted);
                    p.icon(sound(s.microphone, Icon::MIC, Icon::MIC_OFF), b(148.0, 28.0), t.muted);
                    c.button(p, PAUSE, b(184.0, 84.0), Look::Quiet, None, if paused { "Resume" } else { "Pause" }, "", true);
                    c.button(p, STOP, b(272.0, 56.0), Look::Primary, None, "Stop", "", true);
                    c.button(p, DISCARD, b(332.0, 32.0), Look::Quiet, Some(Icon::TRASH), "", "", true);
                }
                Stage::Working(label) => p.text(label, Font::Strong, b(16.0, 340.0), Align::Left, t.text),
                Stage::Ended => {}
            }
            if !note.is_empty() {
                p.fill(Rect::new(0.0, 48.0, SIZE.0, 1.0), t.line);
                p.text(note, Font::Small, Rect::new(16.0, 49.0, SIZE.0 - 32.0, 28.0), Align::Left, t.second);
            }
        });
    }
}

impl Handler for Bar {
    fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
        match msg {
            WM_PAINT => { self.paint(hwnd); return Some(0); }
            WM_ERASEBKGND => return Some(1),
            WM_MOUSEACTIVATE => return Some(MA_NOACTIVATE as isize),
            WM_TIMER if w.0 == 1 => { self.tick(hwnd); return Some(0); }
            WORKED => { self.worked(hwnd); return Some(0); }
            ADVANCE => { match self.stage { Stage::Ready => self.start(hwnd), Stage::Live => self.stop(hwnd), _ => {} } return Some(0); }
            WM_HOTKEY => { if self.stage == Stage::Ready { self.end(hwnd, None); } return Some(0); } // Esc
            // The program is closing: keep the recording and wait for it.
            WM_CLOSE | WM_QUERYENDSESSION if matches!(self.stage, Stage::Live | Stage::Working(_)) => {
                let saved = self.recorder.lock().unwrap().as_mut().and_then(|r| r.save().ok());
                self.stage = Stage::Ended;
                if let Some(d) = self.done.take() { ui::later(0, move || d(saved)); }
                return if msg == WM_CLOSE { None } else { Some(1) };
            }
            WM_DESTROY => { if let Some(d) = self.done.take() { ui::later(0, move || d(None)); } return Some(0); }
            _ => {}
        }
        match self.controls.message(hwnd, msg, w, l) {
            Some(id @ (1 | 2)) => {
                let _ = settings::change(|s| s.format = if id == FORMAT { Format::Mp4 } else { Format::WebM });
                warm_up(self.area);
            }
            Some(SYSTEM) => { let _ = settings::change(|s| s.system_sound ^= true); }
            Some(MICROPHONE) => { let _ = settings::change(|s| s.microphone ^= true); }
            Some(START) => self.start(hwnd),
            Some(PAUSE) => {
                if self.is_paused() { self.work(hwnd, "Resuming", |r| r.as_mut().map_or(Ok(()), |r| r.resume()).map(|_| None)); }
                else { self.work(hwnd, "Pausing", |r| { if let Some(r) = r { r.pause(); } Ok(None) }); }
            }
            Some(STOP) => self.stop(hwnd),
            Some(DISCARD) if self.stage == Stage::Ready => self.end(hwnd, None),
            Some(DISCARD) => self.work(hwnd, "Discarding", |r| { if let Some(r) = r { r.discard(); } Ok(None) }),
            _ => return None,
        }
        ui::redraw(hwnd);
        Some(0)
    }
}
