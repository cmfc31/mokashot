//! System sound and microphone, mixed and streamed to ffmpeg through a named pipe.

use std::io::Write;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use windows::core::HSTRING;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
use windows::Win32::System::Com::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Pipes::*;

pub const RATE: i64 = 48_000;
// Time allowed for packets to arrive. ffmpeg holds the picture back, losing frames, whenever
// sound runs more than 100 ms behind it, and it reads sound in blocks of 40 ms.
const LAG: i64 = RATE * 30 / 1000;
const SNAP: i64 = RATE * 30 / 1000;

/// Now, in the 100 ns units that audio packets are stamped with.
pub fn now() -> i64 {
    let (mut c, mut f) = (0, 0);
    unsafe { let _ = QueryPerformanceCounter(&mut c); let _ = QueryPerformanceFrequency(&mut f); }
    (c as i128 * 10_000_000 / f.max(1) as i128) as i64
}

fn devices() -> windows::core::Result<IMMDeviceEnumerator> { unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } }

fn name(d: &IMMDevice) -> String {
    unsafe { d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default() }
}

fn all(flow: EDataFlow) -> Vec<IMMDevice> {
    unsafe {
        let Ok(list) = devices().and_then(|d| d.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)) else { return vec![] };
        (0..list.GetCount().unwrap_or(0)).filter_map(|i| list.Item(i).ok()).collect()
    }
}

pub fn microphones() -> Vec<String> { all(eCapture).iter().map(name).filter(|n| !n.is_empty()).collect() }

fn find(flow: EDataFlow, wanted: &str) -> Option<IMMDevice> {
    if wanted.is_empty() { return unsafe { devices().ok()?.GetDefaultAudioEndpoint(flow, eConsole).ok() }; }
    all(flow).into_iter().find(|d| name(d) == wanted)
}

fn id(d: &IMMDevice) -> String {
    unsafe {
        d.GetId().map(|p| { let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as *const _)); s }).unwrap_or_default()
    }
}

/// A stretch of stereo sound addressed by time. Sources add what they heard at the moment
/// they heard it; whatever nobody fills in stays silent.
struct Timeline { ring: Vec<[f32; 2]>, read: i64 }

impl Timeline {
    fn new() -> Self { Timeline { ring: vec![[0.0; 2]; RATE as usize * 2], read: 0 } }

    fn mix(&mut self, at: i64, samples: &[[f32; 2]]) {
        let n = self.ring.len() as i64;
        for (i, s) in samples.iter().enumerate() {
            let f = at + i as i64;
            if f < self.read || f >= self.read + n { continue; }
            let slot = &mut self.ring[(f % n) as usize];
            slot[0] += s[0];
            slot[1] += s[1];
        }
    }

    /// Hands out everything before `until` as 32-bit float bytes.
    fn take(&mut self, until: i64, out: &mut Vec<u8>) {
        out.clear();
        let n = self.ring.len() as i64;
        for _ in 0..(until - self.read).clamp(0, n) {
            let slot = &mut self.ring[(self.read % n) as usize];
            for c in slot.iter_mut() { out.extend_from_slice(&c.clamp(-1.0, 1.0).to_le_bytes()); *c = 0.0; }
            self.read += 1;
        }
    }
}

struct Source {
    flow: EDataFlow,
    wanted: String,
    open: Option<(IAudioClient, IAudioCaptureClient, String)>,
    next: Option<i64>, // where the following packet should land
    shift: i64,        // extra delay for a device that is slower than LAG allows
    heard: i64,        // when something other than zeros last arrived
}

impl Source {
    fn new(flow: EDataFlow, wanted: &str) -> Self { Source { flow, wanted: wanted.into(), open: None, next: None, shift: 0, heard: 0 } }

    /// Opens the device, and moves to the new one if the default has changed.
    fn refresh(&mut self) {
        let device = find(self.flow, &self.wanted);
        let now_id = device.as_ref().map(id);
        if self.open.as_ref().map(|o| &o.2) == now_id.as_ref() { return; }
        self.close();
        let (Some(d), Some(i)) = (device, now_id) else { return };
        let format = WAVEFORMATEX { wFormatTag: 3 /* float */, nChannels: 2, nSamplesPerSec: RATE as u32, nAvgBytesPerSec: RATE as u32 * 8, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
        // Let Windows convert to our format; playback devices are read in loopback mode.
        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if self.flow == eRender { flags |= AUDCLNT_STREAMFLAGS_LOOPBACK; }
        let opened = unsafe {
            (|| -> windows::core::Result<_> {
                let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 10_000_000, 0, &format, None)?;
                let capture: IAudioCaptureClient = client.GetService()?;
                client.Start()?;
                Ok((client, capture))
            })()
        };
        if let Ok((client, capture)) = opened { self.open = Some((client, capture, i)); self.next = None; self.shift = 0; self.heard = now(); }
    }

    /// Decides where a packet of `n` frames goes, given the frame it was stamped with and the
    /// first frame that has not been handed out yet.
    fn place(&mut self, stamped: i64, n: i64, read: i64) -> i64 {
        let mut at = stamped + self.shift;
        // Timestamps wobble a little. Follow on from the last packet unless there was a real gap.
        if let Some(x) = self.next.filter(|x| (at - x).abs() < SNAP) { at = x; }
        // Too late for its place: move this device back once, rather than lose sound every time.
        if at < read && stamped >= 0 {
            let more = read - at + RATE / 200;
            self.shift = (self.shift + more).min(RATE / 2);
            at += more;
        }
        self.next = Some(at + n);
        at
    }

    /// Moves waiting sound into the timeline, whose first frame happened at `origin`.
    fn pump(&mut self, line: &mut Timeline, origin: i64) {
        while let Some(capture) = self.open.as_ref().map(|o| o.1.clone()) {
            let (mut data, mut frames, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0u64);
            if unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut time)) }.is_err() {
                self.close(); // unplugged; refresh will look for it again
                return;
            }
            if frames == 0 { return; }
            let n = frames as i64;
            let stamp = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { now() - n * 10_000_000 / RATE } else { time as i64 };
            let at = self.place((stamp - origin) * RATE / 10_000_000, n, line.read);
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 {
                let s = unsafe { std::slice::from_raw_parts(data as *const [f32; 2], frames as usize) };
                line.mix(at, s);
                if s.iter().any(|s| s[0] != 0.0 || s[1] != 0.0) { self.heard = now(); }
            }
            unsafe { let _ = capture.ReleaseBuffer(frames); }
        }
    }

    fn close(&mut self) { if let Some((c, _, _)) = self.open.take() { unsafe { let _ = c.Stop(); } } }

    /// Open, but delivering nothing except zeros for two seconds: usually a mute switch.
    fn silent(&self) -> bool { self.open.is_some() && now() - self.heard > 20_000_000 }
}

#[derive(Default)]
pub struct State { pub no_system: AtomicBool, pub no_microphone: AtomicBool, pub silent_microphone: AtomicBool }

pub struct Feed { pub path: String, pub state: Arc<State>, stop: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<()>> }

impl Feed {
    /// Opens the devices and the pipe; ffmpeg may connect once this returns.
    /// `microphone` is None for no microphone, or a device name, empty for the default.
    pub fn start(system: bool, microphone: Option<String>) -> Feed {
        let path = format!(r"\\.\pipe\ScrollSnap-{}-{}", std::process::id(), now());
        let (state, stop) = (Arc::new(State::default()), Arc::new(AtomicBool::new(false)));
        let (ready, wait) = mpsc::channel();
        let (p, s, e) = (path.clone(), state.clone(), stop.clone());
        let thread = std::thread::spawn(move || run(&p, system, microphone, &s, &e, ready));
        let _ = wait.recv_timeout(Duration::from_secs(5));
        Feed { path, state, stop, thread: Some(thread) }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Relaxed);
        // If ffmpeg never connected, the thread is still waiting for someone to.
        drop(std::fs::File::open(&self.path));
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

fn run(path: &str, system: bool, microphone: Option<String>, state: &State, stop: &AtomicBool, ready: mpsc::Sender<()>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut sources = [system.then(|| Source::new(eRender, "")), microphone.map(|m| Source::new(eCapture, &m))];
        let refresh = |s: &mut [Option<Source>; 2]| {
            for x in s.iter_mut().flatten() { x.refresh(); }
            state.no_system.store(s[0].as_ref().is_some_and(|x| x.open.is_none()), Relaxed);
            state.no_microphone.store(s[1].as_ref().is_some_and(|x| x.open.is_none()), Relaxed);
            state.silent_microphone.store(s[1].as_ref().is_some_and(|x| x.silent()), Relaxed);
        };
        let pipe = CreateNamedPipeW(&HSTRING::from(path), PIPE_ACCESS_OUTBOUND, PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 1 << 20, 0, 0, None);
        if pipe.is_invalid() { return; }
        let mut out = std::fs::File::from_raw_handle(pipe.0);
        refresh(&mut sources);
        let _ = ready.send(());
        let _ = ConnectNamedPipe(pipe, None);

        let origin = now();
        let mut checked = origin;
        let mut line = Timeline::new();
        let mut bytes = Vec::new();
        #[cfg(feature = "sync-test")]
        let test_tone = std::env::var("SCROLLSNAP_TEST_TONE").ok();
        #[cfg(feature = "sync-test")]
        let mut toned = None;
        while !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
            let t = now();
            if t - checked > 10_000_000 { refresh(&mut sources); checked = t; }
            for s in sources.iter_mut().flatten() { s.pump(&mut line, origin); }
            #[cfg(feature = "sync-test")]
            if let Some(f) = &test_tone {
                if let Some(at) = std::fs::read_to_string(f).ok().and_then(|s| s.trim().parse::<i64>().ok()).filter(|a| toned != Some(*a)) {
                    toned = Some(at);
                    let tone: Vec<[f32; 2]> = (0..RATE / 5).map(|i| [0.3 * (i as f32 * 0.1309).sin(); 2]).collect();
                    line.mix((at - origin) * RATE / 10_000_000, &tone);
                }
            }
            line.take((t - origin) * RATE / 10_000_000 - LAG, &mut bytes);
            if !bytes.is_empty() && out.write_all(&bytes).is_err() { break; } // ffmpeg closed its end
        }
        #[cfg(feature = "sync-test")]
        for s in sources.iter().flatten() { let _ = std::fs::write(format!("{}.shift{}", test_tone.as_deref().unwrap_or(""), s.flow.0), format!("{:.1} ms", s.shift as f64 / 48.0)); }
        for s in sources.iter_mut().flatten() { s.close(); }
        drop(sources);
        CoUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn floats(b: &[u8]) -> Vec<f32> { b.chunks_exact(8).map(|c| f32::from_le_bytes(c[..4].try_into().unwrap())).collect() }

    #[test]
    fn overlapping_sources_add_and_gaps_are_silent() {
        let (mut t, mut out) = (Timeline::new(), vec![]);
        t.mix(2, &[[0.25; 2]; 3]);
        t.mix(4, &[[0.5; 2]; 2]);
        t.take(8, &mut out);
        assert_eq!(floats(&out), [0.0, 0.0, 0.25, 0.25, 0.75, 0.5, 0.0, 0.0]);
    }
    #[test]
    fn a_slow_device_is_moved_back_once() {
        let mut s = Source::new(eCapture, "");
        assert_eq!(s.place(0, 480, 0), 0);
        assert_eq!(s.place(500, 480, 400), 480); // wobble: follows on
        let first = s.place(960, 480, 2000); // due long ago
        assert_eq!(first, 2240);
        assert_eq!(s.place(1440, 480, 2480), first + 480); // no further jumps
        assert_eq!(Source::new(eCapture, "").place(-900, 480, 0), -900); // from before the start: dropped
    }
    #[test]
    fn late_sound_is_dropped_and_loud_sound_is_limited() {
        let (mut t, mut out) = (Timeline::new(), vec![]);
        t.take(4, &mut out);
        t.mix(2, &[[0.9; 2]; 4]);
        t.mix(4, &[[0.9; 2]; 1]);
        t.take(6, &mut out);
        assert_eq!(floats(&out), [1.0, 0.9]);
    }
}
