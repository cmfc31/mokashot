//! Records an area by driving ffmpeg. Each stretch between pauses goes to its own working
//! file; saving joins them into an MP4 or WebM.

use crate::audio::{Feed, RATE};
use crate::image::IRect;
use crate::settings::{self, Format};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
use windows::Win32::System::JobObjects::*;

const NO_WINDOW: u32 = 0x0800_0000;

pub fn ffmpeg() -> Option<PathBuf> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::iter::once(settings::program_folder()).chain(std::env::split_paths(&path)).chain([PathBuf::from(r"C:\ffmpeg\bin")])
            .map(|d| d.join("ffmpeg.exe")).find(|p| p.is_file())
    }).clone()
}

/// How pictures get from the screen into the file.
#[derive(Clone, PartialEq, Debug)]
pub struct Encoder { pub name: &'static str, filter: &'static str, args: &'static str, on_gpu: bool }

const NV12: &str = "scale=out_color_matrix=bt709:out_range=tv,format=nv12";
const I420: &str = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";

const H264: [Encoder; 4] = [
    Encoder { name: "h264_nvenc", filter: NV12, args: "-preset p4 -rc vbr -cq 21 -b:v 0", on_gpu: false },
    Encoder { name: "h264_amf", filter: NV12, args: "-usage transcoding -quality quality -rc cqp -qp_i 19 -qp_p 21", on_gpu: false },
    Encoder { name: "h264_qsv", filter: NV12, args: "-global_quality 21", on_gpu: false },
    Encoder { name: "libx264", filter: I420, args: "-preset veryfast -crf 20", on_gpu: false },
];
const WEBM: [Encoder; 4] = [
    Encoder { name: "av1_nvenc", filter: NV12, args: "-preset p4 -rc vbr -cq 26 -b:v 0", on_gpu: false },
    Encoder { name: "av1_amf", filter: "", args: "-usage transcoding -quality balanced -rc cqp -qp_i 70 -qp_p 80", on_gpu: true },
    Encoder { name: "av1_qsv", filter: NV12, args: "-global_quality 26", on_gpu: false },
    Encoder { name: "libvpx-vp9", filter: I420, args: "-deadline realtime -cpu-used 8 -row-mt 1 -tile-columns 2 -b:v 0 -crf 30", on_gpu: false },
];

/// Keeps ffmpeg from outliving us if the program is ended abruptly.
fn tie_to_us(child: &Child) {
    static JOB: OnceLock<isize> = OnceLock::new();
    unsafe {
        let job = *JOB.get_or_init(|| {
            let Ok(j) = CreateJobObjectW(None, None) else { return 0 };
            let mut i = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            i.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(j, JobObjectExtendedLimitInformation, &i as *const _ as *const _, size_of_val(&i) as u32);
            j.0 as isize
        });
        if job != 0 { let _ = AssignProcessToJobObject(HANDLE(job as *mut _), HANDLE(child.as_raw_handle())); }
    }
}

fn command(args: &str) -> Command {
    let mut c = Command::new(ffmpeg().unwrap_or_else(|| "ffmpeg.exe".into()));
    c.raw_arg("-hide_banner -y ").raw_arg(args).creation_flags(NO_WINDOW).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    c
}

/// The first encoder that really works here at this size. Hardware encoders can refuse small
/// areas, or quietly widen the picture, so each candidate has to produce a correct short clip.
pub fn choose(format: Format, w: i32, h: i32) -> Encoder {
    type Known = Vec<((Format, i32, i32), Encoder)>;
    static CACHE: Mutex<Known> = Mutex::new(Vec::new());
    if let Some(e) = CACHE.lock().unwrap().iter().find(|c| c.0 == (format, w, h)) { return e.1.clone(); }
    let list = match format { Format::Mp4 => &H264, Format::WebM => &WEBM };
    let works = |e: &Encoder| {
        // AMD pads other widths and only leaves a note to crop them, which not every player reads.
        if e.name == "av1_amf" && w % 16 != 0 { return false; }
        let file = std::env::temp_dir().join(format!("ScrollSnap-probe-{}-{}.mkv", std::process::id(), e.name));
        let filter = if e.filter.is_empty() { "format=nv12" } else { e.filter };
        let made = command(&format!("-f lavfi -i testsrc2=s={w}x{h}:r=30 -frames:v 6 -vf {filter} -c:v {} {} \"{}\"", e.name, e.args, file.display()))
            .output().is_ok_and(|o| o.status.success());
        // Read a frame back: the file's header can claim a size that the picture doesn't have.
        let right = made && command(&format!("-i \"{}\" -vf showinfo -frames:v 1 -f null -", file.display())).output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stderr).contains(&format!(" s:{w}x{h} ")));
        let _ = std::fs::remove_file(file);
        right
    };
    let last = list.len() - 1;
    // Try all hardware encoders at once: the ones for other brands fail immediately.
    let ok: Vec<bool> = std::thread::scope(|s| {
        let jobs: Vec<_> = list[..last].iter().map(|e| s.spawn(|| works(e))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or(false)).collect()
    });
    let best = ok.iter().position(|o| *o).unwrap_or(last);
    CACHE.lock().unwrap().push(((format, w, h), list[best].clone()));
    list[best].clone()
}

/// The monitor that contains the whole area, as ffmpeg's desktop grabber numbers them.
fn monitor_of(r: IRect) -> Option<(usize, i32, i32)> {
    unsafe {
        let adapter = CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok()?;
        (0..).map_while(|i| adapter.EnumOutputs(i).ok()).enumerate().find_map(|(i, o)| {
            let c = o.GetDesc().ok()?.DesktopCoordinates;
            (r.x >= c.left && r.y >= c.top && r.right() <= c.right && r.bottom() <= c.bottom).then_some((i, r.x - c.left, r.y - c.top))
        })
    }
}

#[derive(Clone)]
pub struct Plan { pub area: IRect, pub fps: u32, pub format: Format, pub system: bool, pub microphone: Option<String>, pub output: PathBuf }

pub struct Recorder {
    plan: Plan,
    encoder: Encoder,
    work: PathBuf,
    parts: usize,
    child: Option<Child>,
    feed: Option<Feed>,
    log: Arc<Mutex<String>>,
    before: Duration,
    since: Option<Instant>,
    pub paused: bool,
}

pub struct Sound { pub no_system: bool, pub no_microphone: bool, pub silent_microphone: bool }

impl Recorder {
    pub fn start(mut plan: Plan) -> Result<Recorder, String> {
        if ffmpeg().is_none() { return Err("Recording needs ffmpeg.exe. Put it next to ScrollSnap.exe or on the PATH.".into()); }
        plan.area.w &= !1; // video needs even sizes
        plan.area.h &= !1;
        let encoder = choose(plan.format, plan.area.w, plan.area.h);
        let folder = plan.output.parent().unwrap_or(Path::new("."));
        let work = folder.join(format!(".recording-{}-{}", std::process::id(), crate::audio::now() / 10_000 % 1_000_000));
        std::fs::create_dir_all(&work).map_err(|e| format!("Could not create {}: {e}", work.display()))?;
        let wide: Vec<u16> = work.as_os_str().encode_wide().chain([0]).collect();
        unsafe { let _ = SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN); }
        let mut r = Recorder { plan, encoder, work, parts: 0, child: None, feed: None, log: Default::default(), before: Duration::ZERO, since: None, paused: false };
        r.begin()?;
        Ok(r)
    }

    pub fn elapsed(&self) -> Duration { self.before + self.since.map_or(Duration::ZERO, |s| s.elapsed()) }
    pub fn log(&self) -> String { self.log.lock().unwrap().trim().to_string() }
    pub fn running(&mut self) -> bool { self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) }
    pub fn sound(&self) -> Sound {
        let get = |f: fn(&crate::audio::State) -> bool| self.feed.as_ref().is_some_and(|x| f(&x.state));
        Sound { no_system: get(|s| s.no_system.load(Relaxed)), no_microphone: get(|s| s.no_microphone.load(Relaxed)), silent_microphone: get(|s| s.silent_microphone.load(Relaxed)) }
    }

    fn has_sound(&self) -> bool { self.plan.system || self.plan.microphone.is_some() }

    fn launch(&self, args: &str) -> Result<Child, String> {
        let mut c = command(&format!("-loglevel warning {args}")).spawn().map_err(|e| format!("Could not start ffmpeg: {e}"))?;
        tie_to_us(&c);
        let (err, log) = (c.stderr.take().unwrap(), self.log.clone());
        std::thread::spawn(move || for line in BufReader::new(err).lines().map_while(Result::ok) {
            let mut l = log.lock().unwrap();
            if l.len() < 8000 && !line.contains("Guessed Channel Layout") { l.push_str(&line); l.push('\n'); }
        });
        Ok(c)
    }

    fn begin(&mut self) -> Result<(), String> {
        let (a, fps, e) = (self.plan.area, self.plan.fps, &self.encoder);
        let (input, filter) = match monitor_of(a) {
            Some((i, x, y)) => {
                let grab = format!("ddagrab=output_idx={i}:framerate={fps}:offset_x={x}:offset_y={y}:video_size={}x{}", a.w, a.h);
                // Frames either stay on the graphics card the whole way, or come down once.
                (if e.on_gpu { format!("-f lavfi -i \"{grab},setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709\"") } else { format!("-f lavfi -i \"{grab},hwdownload,format=bgra\"") },
                 if e.on_gpu { String::new() } else { format!("-vf {}", e.filter) })
            }
            // The area spans monitors: use the slower grabber that takes desktop coordinates.
            None => (format!("-f gdigrab -framerate {fps} -offset_x {} -offset_y {} -video_size {}x{} -i desktop", a.x, a.y, a.w, a.h),
                     format!("-vf {}", if e.filter.is_empty() { NV12 } else { e.filter })),
        };
        let mut sound = String::new();
        if self.has_sound() {
            let f = Feed::start(self.plan.system, self.plan.microphone.clone());
            // ffmpeg takes its first picture about 35 ms before it opens the sound (see tests/sync.py).
            sound = format!("-itsoffset 0.035 -thread_queue_size 1024 -probesize 32 -analyzeduration 0 -f f32le -ar {RATE} -ac 2 -i {} -c:a pcm_s16le", f.path);
            self.feed = Some(f);
        }
        let part = self.work.join(format!("part{}.mkv", self.parts));
        self.parts += 1;
        let args = format!("-thread_queue_size 512 {input} {sound} {filter} -c:v {} {} -g {} -color_primaries bt709 -color_trc bt709 -colorspace bt709 \"{}\"", e.name, e.args, fps * 4, part.display());
        match self.launch(&args) {
            Ok(c) => { self.child = Some(c); self.since = Some(Instant::now()); self.paused = false; Ok(()) }
            Err(e) => { if let Some(mut f) = self.feed.take() { f.stop(); } Err(e) }
        }
    }

    fn end(&mut self) {
        self.before = self.elapsed();
        self.since = None;
        if let Some(mut c) = self.child.take() {
            if let Some(i) = c.stdin.as_mut() { let _ = i.write_all(b"q").and_then(|_| i.flush()); }
            let limit = Instant::now() + Duration::from_secs(20);
            while matches!(c.try_wait(), Ok(None)) {
                if Instant::now() > limit { let _ = c.kill(); let _ = c.wait(); break; }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if let Some(mut f) = self.feed.take() { f.stop(); }
    }

    pub fn pause(&mut self) { if !self.paused { self.end(); self.paused = true; } }
    pub fn resume(&mut self) -> Result<(), String> { if self.paused { self.begin() } else { Ok(()) } }

    /// Finishes and writes the file. On failure the working files are kept.
    pub fn save(&mut self) -> Result<PathBuf, String> {
        self.end();
        let names: String = (0..self.parts).map(|i| format!("part{i}.mkv"))
            .filter(|n| std::fs::metadata(self.work.join(n)).is_ok_and(|m| m.len() > 0)).map(|n| format!("file '{n}'\n")).collect();
        if names.is_empty() { return Err(format!("Nothing was recorded.\n{}", self.log())); }
        let list = self.work.join("parts.txt");
        std::fs::write(&list, names).map_err(|e| e.to_string())?;
        let codec = match self.plan.format { Format::Mp4 => "-c:a aac -b:a 192k", Format::WebM => "-c:a libopus -b:a 160k" };
        // Parts rarely end at the same instant in sound and picture; fill even small gaps with silence.
        let sound = if self.has_sound() { format!("-af aresample=async=1:min_hard_comp=0.01:first_pts=0 {codec}") } else { String::new() };
        let tail = if self.plan.format == Format::Mp4 { "-movflags +faststart" } else { "" };
        let out = &self.plan.output;
        let ok = self.launch(&format!("-f concat -safe 0 -i \"{}\" -c:v copy {sound} {tail} \"{}\"", list.display(), out.display()))?.wait().is_ok_and(|s| s.success());
        if !ok || std::fs::metadata(out).map_or(0, |m| m.len()) == 0 {
            return Err(format!("The unfinished recording was kept in {}\n{}", self.work.display(), self.log()));
        }
        let _ = std::fs::remove_dir_all(&self.work);
        Ok(out.clone())
    }

    pub fn discard(&mut self) { self.end(); let _ = std::fs::remove_dir_all(&self.work); }
}
