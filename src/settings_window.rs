//! Settings. Every change takes effect at once, so there is nothing to confirm.

use crate::gfx::*;
use crate::image::IRect;
use crate::settings::{self, Format, Settings, Theme};
use crate::ui::{self, Controls, Handler, Look};
use crate::{app, audio, record};
use std::path::{Path, PathBuf};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: (f32, f32) = (700.0, 440.0);
const NAV: f32 = 168.0;
const PAGES: [&str; 4] = ["Shortcuts", "Captures", "Recording", "General"];
pub const REFRESH: u32 = WM_APP + 30;

const PAGE: u32 = 1;
const KEYS: u32 = 10;
const COPY_AFTER: u32 = 20;
const AUTO: u32 = 21;
const OCR: u32 = 22;
const IMAGES: u32 = 23;
const VIDEOS: u32 = 24;
const CLOSE_AFTER: u32 = 25;
const FORMAT: u32 = 30;
const FPS: u32 = 32;
const SYSTEM: u32 = 34;
const MIC: u32 = 35;
const DEVICE: u32 = 36;
const STARTUP: u32 = 40;
const OPEN_FOLDER: u32 = 41;
const THEME: u32 = 50;
const THEMES: [Theme; 3] = [Theme::Windows, Theme::Light, Theme::Dark];

struct SettingsWindow { page: usize, listening: Option<usize>, refused: Option<usize>, surface: Option<Surface>, controls: Controls }

pub fn open() -> HWND {
    let c = ui::cursor();
    let work = ui::work_area(IRect::new(c.0, c.1, 1, 1));
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let me = SettingsWindow { page: 0, listening: None, refused: None, surface: None, controls: Controls::default() };
    let hwnd = ui::create("Mokashot settings", style, WINDOW_EX_STYLE(0), IRect::new(work.x, work.y, 300, 300), Box::new(me));
    ui::style_title(hwnd);
    unsafe {
        let s = ui::scale(hwnd);
        let mut r = RECT { left: 0, top: 0, right: (SIZE.0 * s) as i32, bottom: (SIZE.1 * s) as i32 };
        let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), (s * 96.0) as u32);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let _ = SetWindowPos(hwnd, None, work.x + (work.w - w) / 2, work.y + (work.h - h) / 2, w, h, SWP_NOZORDER);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    hwnd
}

fn ask_folder(owner: HWND, now: &Path) -> Option<PathBuf> {
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(now), None) { let _ = d.SetFolder(&i); }
        d.Show(Some(owner)).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// The last parts of a path that fit in `room`.
fn short(path: &Path, room: f32) -> String {
    let full = path.display().to_string();
    if text_width(&full, Font::Body) <= room { return full; }
    let parts: Vec<&str> = full.split('\\').collect();
    (1..parts.len()).map(|i| format!("…\\{}", parts[i..].join("\\"))).find(|t| text_width(t, Font::Body) <= room).unwrap_or_else(|| parts[parts.len() - 1].into())
}

impl SettingsWindow {
    fn change(&self, f: impl FnOnce(&mut Settings)) {
        if let Err(e) = settings::change(f) { ui::later(0, move || ui::problem(&format!("Settings couldn't be saved: {e}"))); }
    }

    fn listen(&mut self, hwnd: HWND, which: Option<usize>) {
        // Our own shortcuts are released meanwhile, so that they can be typed here.
        if which.is_some() != self.listening.is_some() { app::set_shortcuts(which.is_none()); }
        self.listening = which;
        ui::redraw(hwnd);
    }

    fn typed(&mut self, hwnd: HWND, key: u32) {
        let Some(i) = self.listening else { return };
        let mods = [(VK_MENU, 1), (VK_CONTROL, 2), (VK_SHIFT, 4)].iter().filter(|m| ui::key_down(m.0)).map(|m| m.1).sum();
        if key == VK_ESCAPE.0 as u32 { return self.listen(hwnd, None); }
        if (0x10..=0x12).contains(&key) || key == 0x5B || key == 0x5C { return; } // still only modifiers
        let Some(name) = settings::key_name(mods, key) else { self.refused = Some(i); return ui::redraw(hwnd) };
        self.refused = None;
        self.change(|s| {
            let old = std::mem::replace([&mut s.shot_key, &mut s.scroll_key, &mut s.record_key][i], name.clone());
            // Taking another action's shortcut swaps the two.
            for (n, k) in [&mut s.shot_key, &mut s.scroll_key, &mut s.record_key].into_iter().enumerate() { if n != i && *k == name { *k = old.clone(); } }
        });
        self.listen(hwnd, None);
    }

    fn pressed(&mut self, hwnd: HWND, id: u32) {
        self.refused = None;
        if self.listening.is_some() && !(KEYS..KEYS + 3).contains(&id) { self.listen(hwnd, None); }
        match id {
            1..=4 => self.page = (id - PAGE) as usize,
            _ if (KEYS..KEYS + 3).contains(&id) => { let i = (id - KEYS) as usize; self.listen(hwnd, if self.listening == Some(i) { None } else { Some(i) }); }
            COPY_AFTER => self.change(|s| s.copy_after_capture ^= true),
            CLOSE_AFTER => self.change(|s| s.close_after_copy ^= true),
            AUTO => self.change(|s| s.auto_scroll ^= true),
            OCR => self.change(|s| s.ocr ^= true),
            SYSTEM => self.change(|s| s.system_sound ^= true),
            MIC => self.change(|s| s.microphone ^= true),
            30 | 31 => self.change(|s| s.format = if id == FORMAT { Format::Mp4 } else { Format::WebM }),
            32 | 33 => self.change(|s| s.fps = if id == FPS { 30 } else { 60 }),
            50..=52 => { self.change(|s| s.theme = THEMES[(id - THEME) as usize]); app::theme_changed(); }
            STARTUP => settings::start_with_windows(if settings::startup_command().is_some() { None } else { std::env::current_exe().ok() }.as_deref()),
            OPEN_FOLDER => app::show_folder(&settings::program_folder()),
            IMAGES | VIDEOS => ui::later(0, move || {
                let s = settings::get();
                if let Some(p) = ask_folder(hwnd, if id == IMAGES { &s.image_folder } else { &s.video_folder }) {
                    let _ = settings::change(|s| if id == IMAGES { s.image_folder = p } else { s.video_folder = p });
                    ui::redraw(hwnd);
                }
            }),
            DEVICE => {
                let (r, s) = (self.row(2), ui::scale(hwnd));
                let mut at = POINT { x: ((r.right() - 232.0) * s) as i32, y: ((r.y + 40.0) * s) as i32 };
                unsafe { let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut at); }
                ui::later(0, move || unsafe {
                    let names = audio::microphones();
                    let now = settings::get().microphone_name;
                    let Ok(m) = CreatePopupMenu() else { return };
                    let tick = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
                    let _ = AppendMenuW(m, tick(now.is_empty()), 1, w!("Windows default"));
                    for (i, n) in names.iter().enumerate() { let _ = AppendMenuW(m, tick(*n == now), i + 2, &HSTRING::from(n.replace('&', "&&"))); }
                    let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, None, hwnd, None).0 as usize;
                    let _ = DestroyMenu(m);
                    if picked > 0 { let _ = settings::change(|s| s.microphone_name = if picked == 1 { String::new() } else { names[picked - 2].clone() }); ui::redraw(hwnd); }
                });
            }
            _ => {}
        }
        ui::redraw(hwnd);
    }

    fn row(&self, i: usize) -> Rect { Rect::new(NAV + 32.0, 68.0 + i as f32 * 56.0, SIZE.0 - NAV - 64.0, 56.0) }

    /// A row's label and note. Returns the row.
    fn label(&self, p: &Painter, i: usize, title: &str, note: &str) -> Rect {
        let r = self.row(i);
        if i > 0 { p.fill(Rect::new(r.x, r.y, r.w, 1.0), p.theme.line); }
        if note.is_empty() { p.text(title, Font::Body, r, Align::Left, p.theme.text); }
        else {
            p.text(title, Font::Body, Rect::new(r.x, r.y + 9.0, r.w, 20.0), Align::Left, p.theme.text);
            p.text(note, Font::Small, Rect::new(r.x, r.y + 28.0, r.w, 18.0), Align::Left, p.theme.muted);
        }
        r
    }

    fn folder(&self, p: &Painter, i: usize, id: u32, title: &str, path: &Path) {
        let r = self.label(p, i, title, &short(path, 330.0));
        self.controls.button(p, id, Rect::new(r.right() - 76.0, r.y + 12.0, 76.0, 32.0), Look::Raised, None, "Change", "", true);
    }

    fn paint(&mut self, hwnd: HWND) {
        let mut surface = self.surface.take();
        let me = &*self;
        ui::paint(hwnd, &mut surface, |_| {}, |p| me.draw(p));
        self.surface = surface;
    }

    fn draw(&self, p: &Painter) {
        let (t, c, s) = (p.theme, &self.controls, settings::get());
        c.begin();
        p.fill(Rect::new(0.0, 0.0, SIZE.0 + 1.0, SIZE.1 + 1.0), t.surface);
        p.fill(Rect::new(NAV, 0.0, 1.0, SIZE.1), t.line);
        for (i, name) in PAGES.iter().enumerate() {
            let r = Rect::new(12.0, 16.0 + i as f32 * 36.0, NAV - 24.0, 32.0);
            let id = PAGE + i as u32;
            let on = i == self.page;
            c.button(p, id, r, if on { Look::Raised } else { Look::Quiet }, None, "", "", true);
            p.text(name, if on { Font::Strong } else { Font::Body }, Rect::new(r.x + 12.0, r.y, r.w, r.h), Align::Left, if on { t.text } else { t.second.mix(t.text, c.warmth(id)) });
        }
        p.text(PAGES[self.page], Font::Title, Rect::new(NAV + 32.0, 24.0, 300.0, 28.0), Align::Left, t.text);
        let switch = |i: usize, id: u32, title: &str, note: &str, on: bool| { let r = self.label(p, i, title, note); c.switch(p, id, r, on); };
        match self.page {
            0 => {
                let taken = app::taken();
                for (i, (name, keys)) in [("Screenshot", &s.shot_key), ("Scrolling capture", &s.scroll_key), ("Start or stop recording", &s.record_key)].into_iter().enumerate() {
                    let listening = self.listening == Some(i);
                    let note = if self.refused == Some(i) { "Add Ctrl or Alt, or use a function key" }
                        else if listening { "Press the new shortcut, or Esc to keep this one" }
                        else if taken[i] && self.listening.is_none() { "Another program is using this shortcut" } else { "" };
                    let r = self.label(p, i, name, note);
                    self.keys(p, KEYS + i as u32, r, keys, listening);
                }
                let r = self.row(3);
                p.text("Click a shortcut to change it.", Font::Small, Rect::new(r.x, r.y + 8.0, r.w, 20.0), Align::Left, t.muted);
            }
            1 => {
                self.folder(p, 0, IMAGES, "Save captures in", &s.image_folder);
                switch(1, COPY_AFTER, "Copy each capture", "A new capture is ready to paste right away", s.copy_after_capture);
                switch(2, CLOSE_AFTER, "Close after copying", "The editor closes when you press Copy or Ctrl+C", s.close_after_copy);
                switch(3, AUTO, "Scroll automatically", "Goes down to the end by itself. When off, you scroll", s.auto_scroll);
                switch(4, OCR, "Text recognition", "Adds Copy text to the editor. Runs on this computer", s.ocr);
            }
            2 => {
                self.folder(p, 0, VIDEOS, "Save recordings in", &s.video_folder);
                switch(1, SYSTEM, "System sound", "", s.system_sound);
                let r = self.label(p, 2, "Microphone", "");
                c.switch(p, MIC, Rect::new(r.right() - 40.0, r.y, 40.0, r.h), s.microphone);
                let b = Rect::new(r.right() - 288.0, r.y + 12.0, 232.0, 32.0);
                c.button(p, DEVICE, b, Look::Raised, None, "", "", true);
                let name = if s.microphone_name.is_empty() { "Windows default" } else { &s.microphone_name };
                let room = Rect::new(b.x + 12.0, b.y, b.w - 44.0, b.h);
                p.clipped(room, || p.text(name, Font::Body, room, Align::Left, t.text));
                p.icon(Icon::CHEVRON, Rect::new(b.right() - 30.0, b.y, 24.0, b.h), t.second);
                let r = self.label(p, 3, "Format", if s.format == Format::Mp4 { "Plays everywhere" } else { "Smaller files, made for the web" });
                c.choice(p, FORMAT, Rect::new(r.right() - 160.0, r.y + 12.0, 160.0, 32.0), &["MP4", "WebM"], (s.format == Format::WebM) as usize);
                let r = self.label(p, 4, "Frames per second", "");
                c.choice(p, FPS, Rect::new(r.right() - 160.0, r.y + 12.0, 160.0, 32.0), &["30", "60"], (s.fps == 60) as usize);
                let r = self.row(5);
                if record::ffmpeg().is_none() { p.text("Recording needs ffmpeg.exe next to Mokashot.exe or on the PATH.", Font::Small, Rect::new(r.x, r.y + 4.0, r.w, 20.0), Align::Left, t.record); }
            }
            _ => {
                let r = self.label(p, 0, "Theme", if s.theme == Theme::Windows { "Follows light or dark in Windows" } else { "" });
                c.choice(p, THEME, Rect::new(r.right() - 240.0, r.y + 12.0, 240.0, 32.0), &["Windows", "Light", "Dark"], THEMES.iter().position(|t| *t == s.theme).unwrap_or(0));
                switch(1, STARTUP, "Start with Windows", "Waits in the tray until a shortcut is pressed", settings::startup_command().is_some());
                let r = self.label(p, 2, "Program folder", concat!("Version ", env!("CARGO_PKG_VERSION"), ". Settings are kept here too"));
                c.button(p, OPEN_FOLDER, Rect::new(r.right() - 76.0, r.y + 12.0, 76.0, 32.0), Look::Raised, None, "Open", "", true);
            }
        }
    }

    /// The shortcut drawn as key caps.
    fn keys(&self, p: &Painter, id: u32, row: Rect, keys: &str, listening: bool) {
        let t = p.theme;
        let parts: Vec<&str> = keys.split('+').collect();
        let widths: Vec<f32> = parts.iter().map(|k| (text_width(k, Font::Body) + 16.0).max(28.0)).collect();
        let total = widths.iter().sum::<f32>() + 4.0 * (parts.len() - 1) as f32;
        let area = Rect::new(row.right() - total, row.y + 14.0, total, 28.0);
        self.controls.button(p, id, area.grow(4.0), Look::Quiet, None, "", "", true);
        if listening { p.outline(area.grow(4.0), 7.0, 1.5, t.text); }
        let mut x = area.x;
        for (k, w) in parts.iter().zip(widths) {
            let r = Rect::new(x, area.y, w, 27.0);
            p.round(Rect::new(r.x, r.y + 1.5, r.w, r.h), 5.0, t.muted.alpha(0.55));
            p.round(r, 5.0, t.raised);
            p.text(k, Font::Body, r, Align::Center, if listening { t.muted } else { t.text });
            x += w + 4.0;
        }
    }
}

impl Handler for SettingsWindow {
    fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
        match msg {
            WM_PAINT => { self.paint(hwnd); return Some(0); }
            WM_ERASEBKGND => return Some(1),
            WM_SETTINGCHANGE | WM_THEMECHANGED => { ui::style_title(hwnd); ui::redraw(hwnd); return Some(0); }
            WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT => { unsafe { SetCursor(LoadCursorW(None, IDC_ARROW).ok()); } return Some(1); }
            REFRESH => { ui::redraw(hwnd); return Some(0); }
            WM_KEYDOWN | WM_SYSKEYDOWN if self.listening.is_some() => { self.typed(hwnd, w.0 as u32); return Some(0); }
            WM_KEYUP | WM_SYSKEYUP if w.0 == 0x2C => { self.typed(hwnd, 0x2C); return Some(0); } // Print Screen has no key-down
            WM_KEYDOWN if w.0 == VK_ESCAPE.0 as usize => { ui::close(hwnd); return Some(0); }
            WM_ACTIVATE if w.0 & 0xFFFF == 0 => { self.listen(hwnd, None); return None; }
            WM_DPICHANGED => unsafe {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                return Some(0);
            },
            WM_DESTROY => { self.listen(hwnd, None); ui::later(0, app::settings_closed); return Some(0); }
            _ => {}
        }
        if let Some(id) = self.controls.message(hwnd, msg, w, l) { self.pressed(hwnd, id); return Some(0); }
        None
    }
}
