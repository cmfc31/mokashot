//! Preferences, kept in settings.json beside the program so the folder can be moved anywhere.

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use windows::core::{w, GUID, HSTRING};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Format { Mp4, WebM }

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Theme { Windows, Light, Dark }

impl Format {
    pub fn extension(self) -> &'static str { match self { Format::Mp4 => ".mp4", Format::WebM => ".webm" } }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub shot_key: String,
    pub scroll_key: String,
    pub record_key: String,
    pub image_folder: PathBuf,
    pub video_folder: PathBuf,
    pub copy_after_capture: bool,
    pub close_after_copy: bool,
    pub auto_scroll: bool,
    pub ocr: bool,
    pub format: Format,
    pub fps: u32,
    pub system_sound: bool,
    pub microphone: bool,
    /// Empty means whichever microphone Windows uses by default.
    pub microphone_name: String,
    pub theme: Theme,
    /// The last color picked in the editor beyond the ready ones, as 0xRRGGBB.
    pub own_color: Option<u32>,
    /// How the last text in the editor was set.
    pub text_size: f32,
    pub line_size: f32,
    pub text_outline: bool,
}

pub fn known(id: &GUID) -> PathBuf {
    unsafe {
        match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
                PathBuf::from(s)
            }
            Err(_) => PathBuf::from("."),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            shot_key: "Ctrl+Shift+S".into(),
            scroll_key: "Ctrl+Shift+L".into(),
            record_key: "Ctrl+Shift+R".into(),
            image_folder: known(&FOLDERID_Pictures).join("Mokashot"),
            video_folder: known(&FOLDERID_Videos).join("Mokashot"),
            copy_after_capture: true,
            close_after_copy: true,
            auto_scroll: false,
            ocr: false,
            format: Format::Mp4,
            fps: 30,
            system_sound: true,
            microphone: false,
            microphone_name: String::new(),
            theme: Theme::Windows,
            own_color: None,
            text_size: 28.0,
            line_size: 5.0,
            text_outline: false,
        }
    }
}

thread_local! { static CURRENT: RefCell<Option<Settings>> = const { RefCell::new(None) }; }

pub fn program_folder() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default()
}

fn file() -> PathBuf { program_folder().join("settings.json") }

pub fn read(folder: &Path) -> Settings {
    std::fs::read(folder.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn get() -> Settings {
    CURRENT.with_borrow_mut(|c| {
        c.get_or_insert_with(|| read(&program_folder())).clone()
    })
}

/// Asked for on every repaint, so this doesn't copy the rest.
pub fn theme() -> Theme { CURRENT.with_borrow_mut(|c| c.get_or_insert_with(|| read(&program_folder())).theme) }

pub fn change(f: impl FnOnce(&mut Settings)) -> std::io::Result<()> {
    let mut s = get();
    f(&mut s);
    CURRENT.with_borrow_mut(|c| *c = Some(s.clone()));
    std::fs::write(file(), serde_json::to_vec_pretty(&s)?)
}

pub fn new_file(folder: &PathBuf, prefix: &str, ext: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let t = unsafe { GetLocalTime() };
    let name = format!("{prefix} {:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let mut path = folder.join(format!("{name}{ext}"));
    let mut n = 2;
    while path.exists() { path = folder.join(format!("{name} ({n}){ext}")); n += 1; }
    Ok(path)
}

/// "Ctrl+Shift+S" to modifier flags and a key code.
pub fn parse_key(text: &str) -> Option<(u32, u32)> {
    let (mut mods, mut key) = (0, 0);
    for part in text.split('+') {
        match part {
            "Alt" => mods |= 1,
            "Ctrl" => mods |= 2,
            "Shift" => mods |= 4,
            "Print Screen" => key = 0x2C,
            p if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => key = p.as_bytes()[0].to_ascii_uppercase() as u32,
            p => key = p.strip_prefix('F')?.parse::<u32>().ok().filter(|n| (1..=24).contains(n))? + 0x6F,
        }
    }
    (key != 0).then_some((mods, key))
}

/// The reverse of `parse_key`. None for keys that would get in the way of normal typing.
pub fn key_name(mods: u32, key: u32) -> Option<String> {
    let name = match key {
        0x2C => "Print Screen".to_string(),
        0x30..=0x39 | 0x41..=0x5A => (key as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        _ => return None,
    };
    if mods & 3 == 0 && !(key == 0x2C || key >= 0x70) { return None; }
    let mut s = String::new();
    for (bit, m) in [(2, "Ctrl+"), (1, "Alt+"), (4, "Shift+")] { if mods & bit != 0 { s += m; } }
    Some(s + &name)
}

const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// What Windows runs for us at sign-in, if anything.
pub fn startup_command() -> Option<String> {
    let mut v = [0u16; 1024];
    let mut n = size_of_val(&v) as u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Mokashot"), RRF_RT_REG_SZ, None, Some(v.as_mut_ptr() as *mut _), Some(&mut n)).ok().ok()?; }
    Some(String::from_utf16_lossy(&v[..v.iter().position(|c| *c == 0)?]))
}

/// Starts this program at sign-in, or none.
pub fn start_with_windows(program: Option<&Path>) {
    unsafe {
        if let Some(p) = program {
            let v: Vec<u16> = format!("\"{}\"", p.display()).encode_utf16().chain([0]).collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Mokashot"), REG_SZ.0, Some(v.as_ptr() as *const _), (v.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from("Mokashot"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcuts_round_trip() {
        for s in ["Ctrl+Shift+S", "Ctrl+Alt+Shift+4", "F9", "Print Screen", "Alt+F4"] {
            let (m, k) = parse_key(s).unwrap();
            assert_eq!(key_name(m, k).unwrap(), s);
        }
    }
    #[test]
    fn plain_letters_are_refused() { assert!(key_name(0, 0x41).is_none() && key_name(4, 0x41).is_none()); }
    #[test]
    fn older_files_get_new_settings() {
        let s: Settings = serde_json::from_str(r#"{"copy_after_capture": false}"#).unwrap();
        assert!(s.close_after_copy && !s.copy_after_capture && s.theme == Theme::Windows);
    }
    #[test]
    fn nonsense_is_refused() { assert!(parse_key("Ctrl+").is_none() && parse_key("Ctrl+Banana").is_none()); }
}
