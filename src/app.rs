//! The tray icon, the global shortcuts, and what they start.

use crate::image::{self, IRect, Image};
use crate::ui::{self, Handler};
use crate::{editor, gfx, picker, recordbar, scroll, settings, settings_window};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::core::{w, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const TRAY: u32 = WM_APP + 40;

thread_local! {
    static HWND_TRAY: Cell<isize> = const { Cell::new(0) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static RECORDING: Cell<isize> = const { Cell::new(0) };
    static SETTINGS: Cell<isize> = const { Cell::new(0) };
    static EDITORS: Cell<usize> = const { Cell::new(0) };
    static TAKEN: Cell<[bool; 3]> = const { Cell::new([false; 3]) };
    static VIDEO: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn handle(v: isize) -> HWND { HWND(v as *mut _) }

pub fn taken() -> [bool; 3] { TAKEN.get() }

pub fn show_folder(p: &Path) {
    let _ = std::fs::create_dir_all(p);
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(p), None, None, SW_SHOWNORMAL); }
}

/// Claims or releases the global shortcuts.
pub fn set_shortcuts(on: bool) {
    let h = handle(HWND_TRAY.get());
    if h.is_invalid() { return; }
    let s = settings::get();
    let mut taken = [false; 3];
    for (i, k) in [&s.shot_key, &s.scroll_key, &s.record_key].into_iter().enumerate() {
        unsafe {
            let _ = UnregisterHotKey(Some(h), i as i32 + 1);
            if on { taken[i] = !settings::parse_key(k).is_some_and(|(m, key)| RegisterHotKey(Some(h), i as i32 + 1, HOT_KEY_MODIFIERS(m) | MOD_NOREPEAT, key).is_ok()); }
        }
    }
    TAKEN.set(taken);
}

fn copy_into(to: &mut [u16], text: &str) { for (d, c) in to.iter_mut().zip(text.encode_utf16().take(120).chain([0])) { *d = c; } }

fn notify(what: NOTIFY_ICON_MESSAGE, balloon: Option<(&str, NOTIFY_ICON_INFOTIP_FLAGS)>) {
    unsafe {
        let mut n = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: handle(HWND_TRAY.get()), uID: 1, uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP, uCallbackMessage: TRAY, ..Default::default() };
        let module = GetModuleHandleW(None).unwrap_or_default();
        n.hIcon = LoadImageW(Some(module.into()), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED).map(|h| HICON(h.0)).unwrap_or_default();
        copy_into(&mut n.szTip, "Mokashot");
        if let Some((text, kind)) = balloon {
            n.uFlags |= NIF_INFO;
            n.dwInfoFlags = kind;
            copy_into(&mut n.szInfoTitle, "Mokashot");
            copy_into(&mut n.szInfo, text);
        }
        let _ = Shell_NotifyIconW(what, &n);
    }
}

fn say(text: &str) { notify(NIM_MODIFY, Some((text, NIIF_NONE))); }

/// Fonts, factories and drawing buffers are only kept while a window needs them.
fn rest() { if EDITORS.get() == 0 && SETTINGS.get() == 0 && RECORDING.get() == 0 && !BUSY.get() { gfx::release(); } }

pub fn settings_closed() {
    SETTINGS.set(0);
    if HWND_TRAY.get() == 0 { unsafe { PostQuitMessage(0); } } // opened by itself from the command line
    rest();
}

fn edit(image: Image, copy: bool) {
    let image = Arc::new(image);
    if copy && settings::get().copy_after_capture { let i = image.clone(); ui::worker(move || { let _ = image::copy(&i); }); }
    EDITORS.set(EDITORS.get() + 1);
    editor::open(image, || { EDITORS.set(EDITORS.get() - 1); rest(); });
}

pub fn screenshot() {
    if BUSY.replace(true) { return; }
    picker::open("Drag an area or click a window. Esc cancels", |p| {
        BUSY.set(false);
        match p { Some((_, i)) => edit(i, true), None => rest() }
    });
}

/// Lets the user pick an area, then gives the window that was in front its focus back.
fn pick_then(hint: &'static str, f: impl FnOnce(IRect) + 'static) {
    if BUSY.replace(true) { return; }
    let front = unsafe { GetForegroundWindow() };
    picker::open(hint, move |p| {
        let Some((area, i)) = p else { BUSY.set(false); return rest() };
        drop(i);
        unsafe { let _ = SetForegroundWindow(front); }
        ui::later(150, move || f(area));
    });
}

pub fn scrolling() {
    pick_then("Drag over the part that scrolls. Esc cancels", |area| scroll::open(area, settings::get().auto_scroll, |i| {
        BUSY.set(false);
        match i { Some(i) => edit(i, true), None => rest() }
    }));
}

pub fn record() {
    if RECORDING.get() != 0 { unsafe { let _ = PostMessageW(Some(handle(RECORDING.get())), recordbar::ADVANCE, WPARAM(0), LPARAM(0)); } return; }
    pick_then("Drag an area to record, or click a window. Esc cancels", |area| {
        BUSY.set(false);
        let h = recordbar::open(area, |path| {
            RECORDING.set(0);
            if let Some(p) = path {
                say(&format!("{} saved. Click to show it", p.file_name().unwrap_or_default().to_string_lossy()));
                VIDEO.set(Some(p));
            }
            rest();
        });
        RECORDING.set(h.0 as isize);
    });
}

fn open_image() {
    let mut name = [0u16; 1024];
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32, lpstrFilter: w!("Images\0*.png;*.jpg;*.jpeg;*.bmp\0"), lpstrFile: windows::core::PWSTR(name.as_mut_ptr()),
        nMaxFile: name.len() as u32, Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR, ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut o).as_bool() } { return; }
    let path = String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]);
    match image::load(Path::new(&path)) { Ok(i) => edit(i, false), Err(e) => ui::problem(&format!("This image can't be opened: {}", e.message())) }
}

fn open_settings() {
    if SETTINGS.get() != 0 { unsafe { let _ = SetForegroundWindow(handle(SETTINGS.get())); } return; }
    SETTINGS.set(settings_window::open().0 as isize);
}

fn quit() {
    unsafe {
        // Closing the bar saves a recording in progress; closing editors finishes any save.
        if RECORDING.get() != 0 { let _ = SendMessageW(handle(RECORDING.get()), WM_CLOSE, None, None); }
        notify(NIM_DELETE, None);
        PostQuitMessage(0);
    }
}

fn menu() {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let s = settings::get();
        let add = |id: usize, text: &str, keys: &str| { let t = if keys.is_empty() { text.to_string() } else { format!("{text}\t{keys}") }; let _ = AppendMenuW(m, MF_STRING, id, &HSTRING::from(t)); };
        let gap = || { let _ = AppendMenuW(m, MF_SEPARATOR, 0, None); };
        add(1, "Screenshot", &s.shot_key);
        add(2, "Scrolling capture", &s.scroll_key);
        add(3, if RECORDING.get() != 0 { "Stop recording" } else { "Record" }, &s.record_key);
        gap();
        add(4, "Open image", "");
        add(5, "Open captures folder", "");
        gap();
        add(6, "Settings", "");
        add(7, "Exit", "");
        let h = handle(HWND_TRAY.get());
        let _ = SetForegroundWindow(h); // otherwise the menu stays open when clicking elsewhere
        let c = ui::cursor();
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, c.0, c.1, None, h, None).0;
        let _ = DestroyMenu(m);
        match picked { 1 => screenshot(), 2 => scrolling(), 3 => record(), 4 => open_image(), 5 => show_folder(&s.image_folder), 6 => open_settings(), 7 => quit(), _ => {} }
    }
}

struct Tray { restarted: u32 }

impl Handler for Tray {
    fn message(&mut self, _: HWND, msg: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
        match msg {
            WM_HOTKEY => match w.0 { 1 => ui::later(0, screenshot), 2 => ui::later(0, scrolling), _ => ui::later(0, record) },
            TRAY => match l.0 as u32 {
                WM_LBUTTONUP => ui::later(0, screenshot),
                WM_RBUTTONUP => ui::later(0, menu),
                NIN_BALLOONUSERCLICK => if let Some(p) = VIDEO.take() { reveal(&p) },
                _ => {}
            },
            WM_CLOSE => ui::later(0, quit), // from the installer
            WM_SETTINGCHANGE => { style_menus(); return None; }
            m if m == self.restarted => notify(NIM_ADD, None), // Explorer came back after a crash
            _ => return None,
        }
        Some(0)
    }
}

fn reveal(p: &Path) {
    unsafe { ShellExecuteW(None, w!("open"), w!("explorer.exe"), &HSTRING::from(format!("/select,\"{}\"", p.display())), None, SW_SHOWNORMAL); }
}

/// Gives popup menus the same theme as the windows.
fn style_menus() {
    let mode = if gfx::theme().dark { 2 } else { 3 }; // force dark, force light
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(f) = GetProcAddress(ux, PCSTR(135 as *const u8)) { std::mem::transmute::<_, extern "system" fn(i32) -> i32>(f)(mode); }
        if let Some(f) = GetProcAddress(ux, PCSTR(136 as *const u8)) { std::mem::transmute::<_, extern "system" fn()>(f)(); }
    }
}

/// Every open window and the menus take on the theme just picked.
pub fn theme_changed() {
    style_menus();
    ui::restyle_all();
}

pub fn run() {
    style_menus();
    let restarted = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let h = ui::create("Mokashot", WS_POPUP, WS_EX_TOOLWINDOW, IRect::default(), Box::new(Tray { restarted }));
    HWND_TRAY.set(h.0 as isize);
    notify(NIM_ADD, None);
    set_shortcuts(true);
    let s = settings::get();
    let lost: Vec<&str> = [&s.shot_key, &s.scroll_key, &s.record_key].into_iter().zip(taken()).filter(|x| x.1).map(|x| x.0.as_str()).collect();
    if !lost.is_empty() { notify(NIM_MODIFY, Some((&format!("Another program is using {}. Change it in Settings", lost.join(", ")), NIIF_WARNING))); }
    ui::run_messages();
}
