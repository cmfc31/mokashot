//! Installs for one person, without administrator rights, and removes again. The installer is
//! this program built with the "setup" feature, carrying the finished ScrollSnap.exe inside.

use crate::settings;
use crate::ui;
use std::path::{Path, PathBuf};
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const ENTRY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\ScrollSnap");

pub fn folder() -> PathBuf { settings::known(&FOLDERID_LocalAppData).join("Programs\\ScrollSnap") }
fn program() -> PathBuf { folder().join("ScrollSnap.exe") }
fn start_menu() -> PathBuf { settings::known(&FOLDERID_Programs).join("ScrollSnap.lnk") }
fn desktop() -> PathBuf { settings::known(&FOLDERID_Desktop).join("ScrollSnap.lnk") }

fn same(a: &Path, b: &Path) -> bool { a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()) }

/// The copy of ScrollSnap waiting in the tray, whichever folder it runs from.
fn running() -> Option<(HWND, u32, PathBuf)> {
    unsafe {
        let hwnd = FindWindowW(w!("ScrollSnapWindow"), w!("ScrollSnap")).ok()?;
        let mut id = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut id));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let (mut name, mut n) = ([0u16; 1024], 1024);
        let got = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, windows::core::PWSTR(name.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        got.ok()?;
        Some((hwnd, id, PathBuf::from(String::from_utf16_lossy(&name[..n as usize]))))
    }
}

fn installed_copy_runs() -> bool { running().is_some_and(|r| same(&r.2, &program())) }

/// Asks the installed copy to exit, as its own menu does, and waits for it. Others are left alone.
fn close_installed_copy() -> Result<(), String> {
    let Some((hwnd, id, path)) = running() else { return Ok(()) };
    if !same(&path, &program()) { return Ok(()); }
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, id) else { return Ok(()) };
        ui::close(hwnd);
        let gone = WaitForSingleObject(p, 15_000) == WAIT_OBJECT_0;
        let _ = CloseHandle(p);
        if gone { Ok(()) } else { Err("ScrollSnap is still running. Exit it from the tray, then try again.".into()) }
    }
}

fn target(shortcut: &Path) -> Option<PathBuf> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(shortcut), STGM_READ).ok()?;
        let mut to = [0u16; 1024];
        link.GetPath(&mut to, &mut WIN32_FIND_DATAW::default(), SLGP_RAWPATH.0 as u32).ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&to[..to.iter().position(|c| *c == 0)?])))
    }
}

/// Removes a shortcut unless it leads to some other copy.
fn remove_shortcut(at: &Path) { if target(at).is_some_and(|t| same(&t, &program())) { let _ = std::fs::remove_file(at); } }

fn ours_starts_with_windows() -> bool {
    settings::startup_command().is_some_and(|c| same(Path::new(c.trim_matches('"')), &program()))
}

pub fn uninstall(quiet: bool) -> Result<(), String> {
    let say = |text: &str, how| unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Remove ScrollSnap"), how | MB_SETFOREGROUND) };
    if !quiet {
        let busy = if installed_copy_runs() { "\n\nIt is running and will be closed. Save any picture you still have open first." } else { "" };
        let text = format!("Remove ScrollSnap and its settings? Your captures and recordings are kept.{busy}");
        if say(&text, MB_YESNO | MB_ICONQUESTION) != IDYES { return Ok(()); }
    }
    if let Err(e) = close_installed_copy().and_then(|_| remove()) {
        if !quiet { ui::problem(&e); }
        return Err(e);
    }
    if !quiet {
        let left = if folder().exists() { format!(" Files that aren't part of it are still in {}.", folder().display()) } else { String::new() };
        say(&format!("ScrollSnap was removed.{left}"), MB_ICONINFORMATION);
    }
    Ok(())
}

fn remove() -> Result<(), String> {
    // A running program can't be deleted, only moved, so this one goes to the temporary folder.
    let away = std::env::temp_dir().join(format!("ScrollSnap-removed-{}.exe", std::process::id()));
    let _ = std::env::set_current_dir(std::env::temp_dir());
    if program().exists() { std::fs::rename(program(), away).map_err(|e| format!("ScrollSnap.exe couldn't be removed: {e}"))?; }
    for shortcut in [start_menu(), desktop()] { remove_shortcut(&shortcut); }
    if ours_starts_with_windows() { settings::start_with_windows(None); }
    unsafe { let _ = RegDeleteTreeW(HKEY_CURRENT_USER, ENTRY); }
    let _ = std::fs::remove_file(folder().join("settings.json"));
    let _ = std::fs::remove_dir(folder()); // stays if anything else was put there
    Ok(())
}

#[cfg(feature = "setup")]
pub use installer::run;

#[cfg(feature = "setup")]
mod installer {
    use super::*;
    use windows::core::Result as Win;
    use crate::gfx::*;
    use crate::image::{self, IRect};
    use crate::record;
    use crate::ui::{Controls, Handler, Look};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    static PROGRAM: &[u8] = include_bytes!("../target/payload.exe");
    const SIZE: (f32, f32) = (460.0, 320.0);
    const FFMPEG: &str = "winget install Gyan.FFmpeg";

    const DESKTOP: u32 = 1;
    const STARTUP: u32 = 2;
    const INSTALL: u32 = 3;
    const CLOSE: u32 = 4;
    const OPEN: u32 = 5;
    const COPY: u32 = 6;

    fn shortcut(at: &Path) -> Win<()> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(program().as_path()))?;
            link.SetWorkingDirectory(&HSTRING::from(folder().as_path()))?;
            link.SetDescription(w!("Screenshots, scrolling captures and screen recordings"))?;
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
        }
    }

    /// Adds it to the installed apps in Windows Settings.
    fn register() -> Win<()> {
        let text = |name: PCWSTR, value: String| unsafe {
            let v: Vec<u16> = value.encode_utf16().chain([0]).collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_SZ.0, Some(v.as_ptr() as *const _), (v.len() * 2) as u32).ok()
        };
        let number = |name: PCWSTR, value: u32| unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, ENTRY, name, REG_DWORD.0, Some(&value as *const u32 as *const _), 4).ok() };
        let exe = program().display().to_string();
        text(w!("DisplayName"), "ScrollSnap".into())?;
        text(w!("DisplayVersion"), env!("CARGO_PKG_VERSION").into())?;
        text(w!("DisplayIcon"), exe.clone())?;
        text(w!("InstallLocation"), folder().display().to_string())?;
        text(w!("UninstallString"), format!("\"{exe}\" --uninstall"))?;
        text(w!("QuietUninstallString"), format!("\"{exe}\" --uninstall --quiet"))?;
        number(w!("EstimatedSize"), (PROGRAM.len() / 1024) as u32)?;
        number(w!("NoModify"), 1)?;
        number(w!("NoRepair"), 1)
    }

    fn install(on_desktop: bool, startup: bool) -> Result<(), String> {
        close_installed_copy()?;
        let failed = |e: std::io::Error| format!("ScrollSnap couldn't be written to {}: {e}", folder().display());
        std::fs::create_dir_all(folder()).map_err(failed)?;
        // Written beside the old one first, so a full disk can't leave half a program behind.
        let new = folder().join("ScrollSnap.new");
        if let Err(e) = std::fs::write(&new, PROGRAM).and_then(|_| std::fs::rename(&new, program())) {
            let _ = std::fs::remove_file(&new);
            return Err(failed(e));
        }
        let text = |e: windows::core::Error| format!("ScrollSnap was copied, but Windows refused the rest: {}", e.message());
        shortcut(&start_menu()).map_err(text)?;
        if on_desktop { shortcut(&desktop()).map_err(text)?; } else { remove_shortcut(&desktop()); }
        if startup { settings::start_with_windows(Some(&program())); } else if ours_starts_with_windows() { settings::start_with_windows(None); }
        register().map_err(text)
    }

    struct Setup { update: bool, desktop: bool, startup: bool, done: bool, copied: bool, other: bool, surface: Option<Surface>, controls: Controls }

    /// Without arguments shows the window. "--quiet" installs with the choices already in place.
    pub fn run(args: &[&str]) -> i32 {
        let (on_desktop, startup) = (desktop().exists(), settings::startup_command().is_some());
        if args == ["--quiet"] {
            return match install(on_desktop, startup) { Ok(()) => 0, Err(e) => { let _ = std::fs::write(std::env::temp_dir().join("ScrollSnap-error.txt"), e); 2 } };
        }
        let me = Setup { update: program().exists(), desktop: on_desktop, startup, done: false, copied: false, other: false, surface: None, controls: Controls::default() };
        let c = ui::cursor();
        let work = ui::work_area(IRect::new(c.0, c.1, 1, 1));
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = ui::create("ScrollSnap setup", style, WINDOW_EX_STYLE(0), IRect::new(work.x, work.y, 300, 300), Box::new(me));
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
        ui::run_messages();
        0
    }

    impl Setup {
        fn pressed(&mut self, hwnd: HWND, id: u32) {
            match id {
                DESKTOP => self.desktop ^= true,
                STARTUP => self.startup ^= true,
                INSTALL => {
                    if installed_copy_runs() {
                        let text = w!("ScrollSnap is running and will be closed. Save any picture you still have open first.");
                        if unsafe { MessageBoxW(Some(hwnd), text, w!("ScrollSnap setup"), MB_OKCANCEL | MB_ICONINFORMATION) } != IDOK { return; }
                    }
                    match install(self.desktop, self.startup) {
                        Ok(()) => { self.done = true; self.other = running().is_some(); self.controls.clear_focus(); }
                        Err(e) => ui::problem(&e),
                    }
                }
                OPEN => match std::process::Command::new(program()).current_dir(folder()).spawn() {
                    Ok(_) => ui::close(hwnd),
                    Err(e) => ui::problem(&format!("ScrollSnap couldn't be started: {e}")),
                },
                COPY => self.copied = image::copy_text(FFMPEG).is_ok(),
                CLOSE => ui::close(hwnd),
                _ => {}
            }
            ui::redraw(hwnd);
        }

        fn draw(&self, p: &Painter) {
            let (t, c) = (p.theme, &self.controls);
            let (left, wide) = (28.0, SIZE.0 - 56.0);
            let line = |y: f32, text: &str, font: Font, color: Color| p.text(text, font, Rect::new(left, y, wide, 20.0), Align::Left, color);
            let title = |text: &str| p.text(text, Font::Title, Rect::new(left, 22.0, wide, 28.0), Align::Left, t.text);
            let row = |i: f32| {
                let r = Rect::new(left, 92.0 + i * 44.0, wide, 44.0);
                p.fill(Rect::new(r.x, r.y, r.w, 1.0), t.line);
                r
            };
            let buttons = |id: u32, label: &str, enabled: bool, other: &str| {
                let w = text_width(label, Font::Strong) + 36.0;
                let r = Rect::new(SIZE.0 - 28.0 - w, SIZE.1 - 56.0, w, 34.0);
                c.button(p, CLOSE, Rect::new(r.x - 84.0, r.y, 76.0, r.h), Look::Quiet, None, other, "", true);
                c.button(p, id, r, Look::Primary, None, label, "", enabled);
            };
            c.begin();
            p.fill(Rect::new(0.0, 0.0, SIZE.0 + 1.0, SIZE.1 + 1.0), t.surface);
            if !self.done {
                title(if self.update { "Update ScrollSnap" } else { "Install ScrollSnap" });
                line(54.0, "Screenshots, scrolling captures and screen recordings", Font::Body, t.second);
                for (i, (id, label, on)) in [(DESKTOP, "Desktop shortcut", self.desktop), (STARTUP, "Start with Windows", self.startup)].into_iter().enumerate() {
                    let r = row(i as f32);
                    p.text(label, Font::Body, r, Align::Left, t.text);
                    c.switch(p, id, r, on);
                }
                row(2.0);
                line(194.0, concat!("Version ", env!("CARGO_PKG_VERSION"), ". Installs for you only, without administrator rights."), Font::Small, t.muted);
                line(212.0, if self.update { "Your settings are kept." } else { "To remove it later, use Installed apps in Windows Settings." }, Font::Small, t.muted);
                buttons(INSTALL, if self.update { "Update" } else { "Install" }, true, "Cancel");
                return;
            }
            title("ScrollSnap is installed");
            line(54.0, "It waits in the tray, next to the clock.", Font::Body, t.second);
            let s = settings::read(&folder());
            for (i, (name, keys)) in [("Screenshot", s.shot_key), ("Scrolling capture", s.scroll_key), ("Record", s.record_key)].into_iter().enumerate() {
                let y = 86.0 + i as f32 * 26.0;
                line(y, name, Font::Body, t.text);
                p.text(&keys, Font::Strong, Rect::new(left + 150.0, y, 220.0, 20.0), Align::Left, t.text);
            }
            if record::ffmpeg().is_none() && !folder().join("ffmpeg.exe").is_file() {
                p.fill(Rect::new(left, 174.0, wide, 1.0), t.line);
                line(182.0, "Recording also needs ffmpeg. To get it, run this in Terminal:", Font::Small, t.muted);
                line(207.0, FFMPEG, Font::Strong, t.text);
                c.button(p, COPY, Rect::new(SIZE.0 - 28.0 - 76.0, 201.0, 76.0, 32.0), Look::Raised, None, if self.copied { "Copied" } else { "Copy" }, "", true);
            }
            if self.other { line(240.0, "Another copy is running. Exit it from the tray before you open this one.", Font::Small, t.record); }
            buttons(OPEN, "Open ScrollSnap", !self.other, "Close");
        }
    }

    impl Handler for Setup {
        fn message(&mut self, hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
            match msg {
                WM_PAINT => {
                    let mut surface = self.surface.take();
                    let me = &*self;
                    ui::paint(hwnd, &mut surface, |_| {}, |p| me.draw(p));
                    self.surface = surface;
                    return Some(0);
                }
                WM_ERASEBKGND => return Some(1),
                WM_SETTINGCHANGE | WM_THEMECHANGED => { ui::style_title(hwnd); ui::redraw(hwnd); return Some(0); }
                WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT => { unsafe { SetCursor(LoadCursorW(None, IDC_ARROW).ok()); } return Some(1); }
                WM_ACTIVATE if self.done && w.0 & 0xFFFF != 0 => { self.other = running().is_some(); ui::redraw(hwnd); return None; }
                WM_KEYDOWN if w.0 == VK_ESCAPE.0 as usize => { ui::close(hwnd); return Some(0); }
                WM_KEYDOWN if w.0 == VK_RETURN.0 as usize && self.controls.keyboard_focus().is_none() => {
                    if !self.done { self.pressed(hwnd, INSTALL); } else if !self.other { self.pressed(hwnd, OPEN); }
                    return Some(0);
                }
                WM_DPICHANGED => unsafe {
                    let r = &*(l.0 as *const RECT);
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    return Some(0);
                },
                WM_DESTROY => { unsafe { PostQuitMessage(0); } return Some(0); }
                _ => {}
            }
            if let Some(id) = self.controls.message(hwnd, msg, w, l) { self.pressed(hwnd, id); return Some(0); }
            None
        }
    }
}
