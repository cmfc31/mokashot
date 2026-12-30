//! Text recognition with the engine built into Windows. Nothing leaves the machine.

use crate::image::Image;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

const SLICE: usize = 2000;
const OVERLAP: usize = 120;

/// The lines of text, from top to bottom. Call from a thread of its own: this waits for the engine.
pub fn read(image: &Image) -> windows::core::Result<Vec<String>> {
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
            let (mut t, mut b) = (f32::MAX, 0f32);
            for word in line.Words()? {
                let x = word.BoundingRect()?;
                (t, b) = (t.min(x.Y), b.max(x.Y + x.Height));
            }
            // Slices overlap; each line belongs to the slice whose share its middle falls in.
            let middle = (t + b) / 2.0;
            if top > 0 && middle < OVERLAP as f32 / 2.0 || !last && middle >= h as f32 - OVERLAP as f32 / 2.0 { continue; }
            lines.push(line.Text()?.to_string());
        }
        if last { return Ok(lines); }
        top += SLICE - OVERLAP;
    }
}

