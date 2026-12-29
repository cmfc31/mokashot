#![windows_subsystem = "windows"]
#![cfg_attr(feature = "setup", allow(dead_code))] // the installer only shows its own window

mod app;
mod audio;
mod editor;
mod gfx;
mod image;
mod ocr;
mod picker;
mod record;
mod recordbar;
mod scroll;
mod settings;
mod settings_window;
mod setup;
mod shapes;
mod stitch;
mod ui;

use image::IRect;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;

fn main() {
    // Leave a trace if something goes wrong: the program has no console to print to.
    std::panic::set_hook(Box::new(|p| {
        let _ = std::fs::write(std::env::temp_dir().join("ScrollSnap-error.txt"), format!("{p}\n{}", std::backtrace::Backtrace::force_capture()));
    }));
    unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "setup")]
    std::process::exit(setup::run(&args.iter().map(String::as_str).collect::<Vec<_>>()));
    #[cfg(not(feature = "setup"))]
    start(args);
}

fn start(args: Vec<String>) {
    if !args.is_empty() {
        let code = match command(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
            Ok(true) => 0,
            Ok(false) => 64,
            Err(e) => { let _ = std::fs::write(std::env::temp_dir().join("ScrollSnap-error.txt"), e); 2 }
        };
        std::process::exit(code);
    }
    unsafe {
        let _one = CreateMutexW(None, true, w!("ScrollSnap.SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS { return; }
        app::run();
    }
}

/// Script use:  --shot x,y,w,h out.png    --scroll x,y,w,h out.png    --scroll-by-hand x,y,w,h out.png
///              --record x,y,w,h seconds out.mp4|webm
///              --ocr in.png out.json     --edit in.png    --settings    --uninstall [--quiet]
fn command(a: &[&str]) -> Result<bool, String> {
    let area = |s: &str| IRect::parse(s).ok_or("The area must be x,y,width,height".to_string());
    let text = |e: windows::core::Error| e.message();
    match *a {
        ["--shot", r, out] => {
            let i = image::Grabber::new(area(r)?).map_err(text)?.grab();
            image::save(&i, Path::new(out)).map_err(text)?;
        }
        [how @ ("--scroll" | "--scroll-by-hand"), r, out] => {
            let out = PathBuf::from(out);
            let done = std::rc::Rc::new(std::cell::Cell::new(false));
            let d = done.clone();
            scroll::open(area(r)?, how == "--scroll", move |i| {
                d.set(i.is_some_and(|i| image::save(&i, &out).is_ok()));
                unsafe { PostQuitMessage(0); }
            });
            ui::run_messages();
            if !done.get() { return Err("Nothing was captured".into()); }
        }
        ["--record", r, seconds, out] => {
            let s = settings::get();
            let format = if out.to_lowercase().ends_with(".webm") { settings::Format::WebM } else { settings::Format::Mp4 };
            let plan = record::Plan { area: area(r)?, fps: s.fps, format, system: s.system_sound, microphone: s.microphone.then_some(s.microphone_name), output: out.into() };
            let seconds: f32 = seconds.parse().map_err(|_| "Seconds must be a number")?;
            let mut rec = record::Recorder::start(plan)?;
            std::thread::sleep(std::time::Duration::from_secs_f32(seconds));
            rec.save()?;
        }
        ["--ocr", from, to] => {
            let i = image::load(Path::new(from)).map_err(text)?;
            let lines = std::thread::scope(|s| s.spawn(|| ocr::read(&i)).join()).map_err(|_| "Text recognition stopped")?.map_err(text)?;
            std::fs::write(to, ocr::to_json(&lines, i.w, i.h)).map_err(|e| e.to_string())?;
        }
        ["--edit", from] => {
            let i = image::load(Path::new(from)).map_err(text)?;
            editor::open(Arc::new(i), || unsafe { PostQuitMessage(0) });
            ui::run_messages();
        }
        ["--uninstall"] => setup::uninstall(false)?,
        ["--uninstall", "--quiet"] => setup::uninstall(true)?,
        ["--settings"] => { settings_window::open(); ui::run_messages(); }
        _ => return Ok(false),
    }
    Ok(true)
}
