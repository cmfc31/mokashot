//! Text recognition with the engine built into Windows. Nothing leaves the machine.

use crate::image::{IRect, Image};
use serde::Serialize;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

const SLICE: usize = 2000;
const OVERLAP: usize = 120;

pub struct Line { pub text: String, pub area: IRect }

/// Call from a thread of its own: this waits for the engine.
pub fn read(image: &Image) -> windows::core::Result<Vec<Line>> {
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
    let mut lines = Vec::new();
    let mut top = 0;
    loop {
        let h = SLICE.min(image.h - top);
        let last = top + h >= image.h;
        let px = &image.px[top * image.w..(top + h) * image.w];
        let w = DataWriter::new()?;
        w.WriteBytes(unsafe { std::slice::from_raw_parts(px.as_ptr() as *const u8, px.len() * 4) })?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&w.DetachBuffer()?, BitmapPixelFormat::Bgra8, image.w as i32, h as i32, BitmapAlphaMode::Ignore)?;
        for line in engine.RecognizeAsync(&bitmap)?.get()?.Lines()? {
            let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, 0f32, 0f32);
            for word in line.Words()? {
                let x = word.BoundingRect()?;
                (l, t, r, b) = (l.min(x.X), t.min(x.Y), r.max(x.X + x.Width), b.max(x.Y + x.Height));
            }
            // Slices overlap; each line belongs to the slice whose share its middle falls in.
            let middle = (t + b) / 2.0;
            if top > 0 && middle < OVERLAP as f32 / 2.0 || !last && middle >= h as f32 - OVERLAP as f32 / 2.0 { continue; }
            lines.push(Line { text: line.Text()?.to_string(), area: IRect::new(l as i32, t as i32 + top as i32, (r - l).ceil() as i32, (b - t).ceil() as i32) });
        }
        if last { return Ok(lines); }
        top += SLICE - OVERLAP;
    }
}

pub fn to_text(lines: &[Line]) -> String { lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n") }

/// Boxes are [x, y, width, height] as fractions of the image.
pub fn to_json(lines: &[Line], w: usize, h: usize) -> String {
    #[derive(Serialize)]
    struct Item<'a> { text: &'a str, r#box: [f64; 4] }
    #[derive(Serialize)]
    struct Page<'a> { width: usize, height: usize, lines: Vec<Item<'a>> }
    let part = |v: i32, of: usize| (v as f64 / of as f64 * 10_000.0).round() / 10_000.0;
    let lines = lines.iter().map(|l| Item { text: &l.text, r#box: [part(l.area.x, w), part(l.area.y, h), part(l.area.w, w), part(l.area.h, h)] }).collect();
    serde_json::to_string(&Page { width: w, height: h, lines }).unwrap_or_default()
}
