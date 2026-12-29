//! Pixels in memory, and getting them from the screen, to disk and to the clipboard.

use std::path::Path;
use windows::core::{w, Interface, Result, GUID, HSTRING};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Variant::{VARIANT, VT_R4};
use windows::Win32::UI::Shell::SHCreateMemStream;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl IRect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self { Self { x, y, w, h } }
    pub fn right(&self) -> i32 { self.x + self.w }
    pub fn bottom(&self) -> i32 { self.y + self.h }
    pub fn contains(&self, x: i32, y: i32) -> bool { x >= self.x && y >= self.y && x < self.right() && y < self.bottom() }
    pub fn intersect(&self, o: &IRect) -> IRect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        IRect::new(x, y, (self.right().min(o.right()) - x).max(0), (self.bottom().min(o.bottom()) - y).max(0))
    }
    pub fn parse(s: &str) -> Option<IRect> {
        let v: Vec<i32> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        (v.len() == 4).then(|| IRect::new(v[0], v[1], v[2], v[3]))
    }
}

/// 32-bit pixels, blue in the low byte. The top byte is not used.
#[derive(Clone, Default)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

impl Image {
    pub fn new(w: usize, h: usize) -> Self { Self { w, h, px: vec![0; w * h] } }

    pub fn crop(&self, r: IRect) -> Image {
        let r = r.intersect(&IRect::new(0, 0, self.w as i32, self.h as i32));
        let mut px = Vec::with_capacity((r.w * r.h) as usize);
        for y in r.y..r.bottom() {
            let at = y as usize * self.w + r.x as usize;
            px.extend_from_slice(&self.px[at..at + r.w as usize]);
        }
        Image { w: r.w as usize, h: r.h as usize, px }
    }

    /// Scales part of the picture into `out`, with a sharp filter when shrinking and keeping hard pixels when enlarging.
    /// `(ox, oy)` is the picture position, in picture pixels, of the output's top left corner.
    pub fn sample(&self, ox: f64, oy: f64, zoom: f64, out: &mut [u32], ow: usize, oh: usize, outside: u32) {
        if zoom < 1.0 { return self.shrink([ox, oy], zoom, out, ow, oh, outside); }
        let spans = |n: usize, o: f64, limit: usize| -> Vec<Option<usize>> {
            (0..n).map(|i| o + (i as f64 + 0.5) / zoom).map(|c| (c >= 0.0 && c < limit as f64).then_some(c as usize)).collect()
        };
        let (xs, ys) = (spans(ow, ox, self.w), spans(oh, oy, self.h));
        parallel_rows(out, ow, |y, row| {
            let Some(sy) = ys[y] else { return row.fill(outside) };
            let src = &self.px[sy * self.w..(sy + 1) * self.w];
            for (d, x) in row.iter_mut().zip(&xs) { *d = x.map_or(outside, |x| src[x]); }
        });
    }

    /// Shrinks with a Catmull-Rom filter, which keeps small text crisp where averaging blurs it.
    /// Each thread holds only the few source rows it is working on.
    fn shrink(&self, [ox, oy]: [f64; 2], zoom: f64, out: &mut [u32], ow: usize, oh: usize, outside: u32) {
        if ow == 0 || oh == 0 { return; }
        let (xs, ys) = (Taps::new(ow, ox, zoom, self.w), Taps::new(oh, oy, zoom, self.h));
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).min(oh);
        let per = oh.div_ceil(threads);
        std::thread::scope(|s| for (part, chunk) in out.chunks_mut(per * ow).enumerate() {
            let (xs, ys) = (&xs, &ys);
            s.spawn(move || {
                // Source rows already shrunk sideways, reused by the following output rows.
                let mut ring = vec![[0f32; 4]; ys.most * ow];
                let mut held = vec![usize::MAX; ys.most];
                let mut sum = vec![[0f32; 4]; ow];
                for (y, row) in chunk.chunks_exact_mut(ow).enumerate() {
                    let (first, weights) = ys.at(part * per + y);
                    if weights.is_empty() { row.fill(outside); continue; }
                    sum.fill([0.0; 4]);
                    for (k, &w) in weights.iter().enumerate() {
                        let (sy, slot) = (first + k, (first + k) % ys.most);
                        let line = &mut ring[slot * ow..(slot + 1) * ow];
                        if held[slot] != sy {
                            held[slot] = sy;
                            let src = &self.px[sy * self.w..(sy + 1) * self.w];
                            for (x, d) in line.iter_mut().enumerate() {
                                let (from, weights) = xs.at(x);
                                let mut c = [0f32; 4];
                                for (p, w) in src[from..].iter().zip(weights) {
                                    let b = p.to_le_bytes();
                                    for i in 0..4 { c[i] += b[i] as f32 * w; }
                                }
                                *d = c;
                            }
                        }
                        for (t, l) in sum.iter_mut().zip(line.iter()) { for i in 0..4 { t[i] += l[i] * w; } }
                    }
                    for (x, (d, c)) in row.iter_mut().zip(&sum).enumerate() {
                        *d = if xs.at(x).1.is_empty() { outside } else { u32::from_le_bytes([c[0], c[1], c[2], 0.0].map(|v| (v + 0.5) as u8)) };
                    }
                }
            });
        });
    }
}

/// Which source pixels make up each output pixel along one axis, and how much each counts.
struct Taps { most: usize, first: Vec<(usize, usize)>, weights: Vec<f32> }

impl Taps {
    fn new(n: usize, origin: f64, zoom: f64, limit: usize) -> Taps {
        let most = (4.0 / zoom).ceil() as usize + 1;
        let mut t = Taps { most, first: Vec::with_capacity(n), weights: vec![0.0; n * most] };
        for i in 0..n {
            let c = origin + (i as f64 + 0.5) / zoom;
            if c < 0.0 || c >= limit as f64 { t.first.push((0, 0)); continue; }
            let from = (c - 2.0 / zoom - 0.5).ceil().max(0.0) as usize;
            let to = ((c + 2.0 / zoom - 0.5).floor() as usize + 1).min(limit).min(from + most);
            let w = &mut t.weights[i * most..][..to - from];
            for (k, w) in w.iter_mut().enumerate() {
                let x = (((from + k) as f64 + 0.5 - c) * zoom).abs() as f32;
                *w = if x < 1.0 { (1.5 * x - 2.5) * x * x + 1.0 } else if x < 2.0 { ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0 } else { 0.0 };
            }
            let total: f32 = w.iter().sum();
            for w in w.iter_mut() { *w /= total; }
            t.first.push((from, to - from));
        }
        t
    }
    fn at(&self, i: usize) -> (usize, &[f32]) { let (from, n) = self.first[i]; (from, &self.weights[i * self.most..][..n]) }
}

/// Runs `f(row index, row)` over a pixel buffer on several threads when it is worth it.
pub fn parallel_rows(out: &mut [u32], width: usize, f: impl Fn(usize, &mut [u32]) + Sync) {
    if width == 0 || out.is_empty() { return; }
    let rows = out.len() / width;
    let threads = if out.len() < 200_000 { 1 } else { std::thread::available_parallelism().map_or(4, |n| n.get()).min(8) };
    if threads == 1 {
        for (y, row) in out.chunks_exact_mut(width).enumerate() { f(y, row); }
        return;
    }
    let per = rows.div_ceil(threads);
    std::thread::scope(|s| {
        for (i, chunk) in out.chunks_mut(per * width).enumerate() {
            let f = &f;
            s.spawn(move || for (y, row) in chunk.chunks_exact_mut(width).enumerate() { f(i * per + y, row); });
        }
    });
}

/// A device-independent bitmap with its own drawing context. Pixels are directly readable.
pub struct Dib {
    pub dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: usize,
    pub h: usize,
}

impl Dib {
    pub fn new(w: usize, h: usize) -> Result<Dib> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32),
                    biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => { let _ = DeleteDC(dc); return Err(e); }
            };
            let old = SelectObject(dc, bitmap.into());
            Ok(Dib { dc, bitmap, old, bits: bits as *mut u32, w, h })
        }
    }

    pub fn pixels(&self) -> &[u32] {
        unsafe { let _ = GdiFlush(); std::slice::from_raw_parts(self.bits, self.w * self.h) }
    }
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { let _ = GdiFlush(); std::slice::from_raw_parts_mut(self.bits, self.w * self.h) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe { SelectObject(self.dc, self.old); let _ = DeleteObject(self.bitmap.into()); let _ = DeleteDC(self.dc); }
    }
}

/// Copies one screen area again and again without reallocating.
pub struct Grabber { area: IRect, screen: HDC, dib: Dib }

impl Grabber {
    pub fn new(area: IRect) -> Result<Grabber> {
        Ok(Grabber { area, screen: unsafe { GetDC(None) }, dib: Dib::new(area.w as usize, area.h as usize)? })
    }
    pub fn grab(&mut self) -> Image {
        unsafe { let _ = BitBlt(self.dib.dc, 0, 0, self.area.w, self.area.h, Some(self.screen), self.area.x, self.area.y, SRCCOPY); }
        Image { w: self.dib.w, h: self.dib.h, px: self.dib.pixels().to_vec() }
    }
}

impl Drop for Grabber { fn drop(&mut self) { unsafe { ReleaseDC(None, self.screen); } } }

fn wic() -> Result<IWICImagingFactory> { unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) } }

fn encode(image: &Image, stream: &IStream, format: &GUID) -> Result<()> {
    unsafe {
        let f = wic()?;
        let encoder = f.CreateEncoder(format, std::ptr::null())?;
        encoder.Initialize(stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.unwrap();
        if *format == GUID_ContainerFormatJpeg {
            if let Some(o) = &options {
                let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
                let bag = PROPBAG2 { pstrName: windows::core::PWSTR(name.as_mut_ptr()), vt: VT_R4, ..Default::default() };
                let _ = o.Write(1, &bag, &VARIANT::from(0.92f32));
            }
        }
        frame.Initialize(options.as_ref())?;
        frame.SetSize(image.w as u32, image.h as u32)?;
        let mut pixel = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut pixel)?;
        // Rows are packed to 24 bits here, a band at a time, so tall captures need no second full copy.
        let stride = (image.w * 3 + 3) & !3;
        let band = 256usize;
        let mut buf = vec![0u8; stride * band.min(image.h)];
        let mut y = 0;
        while y < image.h {
            let n = band.min(image.h - y);
            for i in 0..n {
                let src = &image.px[(y + i) * image.w..(y + i + 1) * image.w];
                for (d, p) in buf[i * stride..].chunks_exact_mut(3).zip(src) { d.copy_from_slice(&p.to_le_bytes()[..3]); }
            }
            frame.WritePixels(n as u32, stride as u32, &buf[..stride * n])?;
            y += n;
        }
        frame.Commit()?;
        encoder.Commit()
    }
}

pub fn save(image: &Image, path: &Path) -> Result<()> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let format = if ext == "jpg" || ext == "jpeg" { GUID_ContainerFormatJpeg } else { GUID_ContainerFormatPng };
    unsafe {
        let stream = wic()?.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path), GENERIC_WRITE.0)?;
        encode(image, &stream.cast()?, &format)
    }
}

pub fn load(path: &Path) -> Result<Image> {
    unsafe {
        let f = wic()?;
        let d = f.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let c = f.CreateFormatConverter()?;
        c.Initialize(&d.GetFrame(0)?, &GUID_WICPixelFormat32bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        c.GetSize(&mut w, &mut h)?;
        let mut image = Image::new(w as usize, h as usize);
        let bytes = std::slice::from_raw_parts_mut(image.px.as_mut_ptr() as *mut u8, image.px.len() * 4);
        c.CopyPixels(std::ptr::null(), w * 4, bytes)?;
        Ok(image)
    }
}

unsafe fn global(size: usize, fill: impl FnOnce(*mut u8)) -> Result<HANDLE> {
    let h = GlobalAlloc(GMEM_MOVEABLE, size)?;
    fill(GlobalLock(h) as *mut u8);
    let _ = GlobalUnlock(h);
    Ok(HANDLE(h.0))
}

fn with_clipboard(fill: impl FnOnce() -> Result<()>) -> Result<()> {
    unsafe {
        // Another program may be holding the clipboard for a moment.
        let mut tries = 0;
        while let Err(e) = OpenClipboard(None) {
            tries += 1;
            if tries > 8 { return Err(e); }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        let done = EmptyClipboard().and_then(|_| fill());
        let _ = CloseClipboard();
        done
    }
}

pub fn copy(image: &Image) -> Result<()> {
    unsafe {
        let stream = SHCreateMemStream(None).ok_or_else(windows::core::Error::from_win32)?;
        encode(image, &stream, &GUID_ContainerFormatPng)?;
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let size = stat.cbSize as usize;
        with_clipboard(|| {
            let png = global(size, |p| { let _ = stream.Read(p as *mut _, size as u32, None); })?;
            SetClipboardData(RegisterClipboardFormatW(w!("PNG")), Some(png))?;
            let row = image.w * 4;
            let dib = global(40 + row * image.h, |p| {
                let header = BITMAPINFOHEADER {
                    biSize: 40, biWidth: image.w as i32, biHeight: image.h as i32, biPlanes: 1, biBitCount: 32,
                    biCompression: BI_RGB.0, biSizeImage: (row * image.h) as u32, ..Default::default()
                };
                std::ptr::write_unaligned(p as *mut BITMAPINFOHEADER, header);
                for y in 0..image.h {
                    let src = image.px.as_ptr().add((image.h - 1 - y) * image.w) as *const u8;
                    std::ptr::copy_nonoverlapping(src, p.add(40 + y * row), row);
                }
            })?;
            SetClipboardData(8 /* CF_DIB */, Some(dib))?;
            Ok(())
        })
    }
}

pub fn copy_text(text: &str) -> Result<()> {
    let wide: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain([0]).collect();
    with_clipboard(|| unsafe {
        let h = global(wide.len() * 2, |p| std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, p, wide.len() * 2))?;
        SetClipboardData(13 /* CF_UNICODETEXT */, Some(h))?;
        Ok(())
    })
}

pub fn paste_text() -> Option<String> {
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(13).ok().map(|h| {
            let g = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            let t = if p.is_null() { String::new() } else { windows::core::PCWSTR(p).to_string().unwrap_or_default() };
            let _ = GlobalUnlock(g);
            t
        });
        let _ = CloseClipboard();
        text.filter(|t| !t.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinking_keeps_flat_colours_and_edges() {
        let mut i = Image::new(301, 407);
        for (n, p) in i.px.iter_mut().enumerate() { *p = if n % 301 < 150 { 0x2040F0 } else { 0xFFFFFF }; }
        for zoom in [0.999, 0.83, 0.5, 0.31, 0.07, 0.004] {
            let (w, h) = ((301.0 * zoom) as usize + 9, (407.0 * zoom) as usize + 9);
            let mut out = vec![0; w * h];
            i.sample(-4.0 / zoom, -4.0 / zoom, zoom, &mut out, w, h, 0x123456);
            assert_eq!(out[0], 0x123456, "outside at {zoom}");
            if zoom < 0.05 { continue; }
            let row = &out[h / 2 * w..(h / 2 + 1) * w];
            assert_eq!((row[5], row[w - 7]), (0x2040F0, 0xFFFFFF), "at {zoom}");
        }
    }
}
