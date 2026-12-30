//! Things drawn on a capture, the capture itself, and undo.

use crate::gfx::*;
use crate::image::{IRect, Image};
use std::cell::RefCell;
use std::sync::Arc;
use windows::Win32::Graphics::DirectWrite::*;

pub type P = (f32, f32);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind { Arrow, Line, Box, Pen, Text, Highlight, Hide }

struct Tiles { area: IRect, of: *const Image, px: Vec<u32>, w: usize, h: usize, tile: usize }

/// Positions are in image pixels. `a` and `b` are the ends of a line or the corners of a box;
/// text starts at `a` and can have an outline around its letters; a pen stroke uses `points`.
pub struct Shape { pub kind: Kind, pub color: Color, pub size: f32, pub a: P, pub b: P, pub points: Vec<P>, pub text: String, pub outlined: bool, tiles: RefCell<Option<Tiles>> }

impl Clone for Shape {
    fn clone(&self) -> Self {
        Shape { kind: self.kind, color: self.color, size: self.size, a: self.a, b: self.b, points: self.points.clone(), text: self.text.clone(), outlined: self.outlined, tiles: RefCell::new(None) }
    }
}

fn distance(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    let t = if len == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0) };
    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
}

/// Draws text a little way off in every direction, which leaves an edge once the text itself is on top.
pub fn outline_text(p: &Painter, layout: &IDWriteTextLayout, at: P, far: f32, c: Color) {
    for i in 0..16 {
        let (sin, cos) = (i as f32 * std::f32::consts::TAU / 16.0).sin_cos();
        p.layout(layout, (at.0 + cos * far, at.1 + sin * far), c);
    }
}

impl Shape {
    pub fn new(kind: Kind, color: Color, size: f32, at: P) -> Shape {
        Shape { kind, color, size, a: at, b: at, points: if kind == Kind::Pen { vec![at] } else { vec![] }, text: String::new(), outlined: false, tiles: RefCell::new(None) }
    }

    pub fn is_line(&self) -> bool { matches!(self.kind, Kind::Arrow | Kind::Line) }
    pub fn is_box(&self) -> bool { matches!(self.kind, Kind::Box | Kind::Highlight | Kind::Hide) }
    pub fn area(&self) -> Rect { Rect::between(self.a, self.b) }

    pub fn text_layout(&self) -> IDWriteTextLayout { text_layout(&self.text, &note_format(self.size), 100_000.0) }

    /// Where in the text, in bytes, a click at this point belongs.
    pub fn caret_at(&self, p: P) -> usize {
        let (mut after, mut inside, mut m) = (windows::core::BOOL(0), windows::core::BOOL(0), DWRITE_HIT_TEST_METRICS::default());
        if unsafe { self.text_layout().HitTestPoint(p.0 - self.a.0, p.1 - self.a.1, &mut after, &mut inside, &mut m) }.is_err() { return self.text.len(); }
        let mut units = 0;
        for (i, c) in self.text.char_indices() {
            if units >= m.textPosition && (!after.as_bool() || c == '\n' || units >= m.textPosition + m.length) { return i; }
            units += c.len_utf16() as u32;
        }
        self.text.len()
    }

    /// The areas behind some of the letters, given in bytes; one for each line they are on.
    pub fn text_areas(&self, part: std::ops::Range<usize>) -> Vec<Rect> {
        let units = |to: usize| self.text[..to].encode_utf16().count() as u32;
        let (from, to) = (units(part.start), units(part.end));
        let (mut found, mut n) = (vec![DWRITE_HIT_TEST_METRICS::default(); self.text.len() + 1], 0);
        unsafe { let _ = self.text_layout().HitTestTextRange(from, to - from, self.a.0, self.a.1, Some(&mut found), &mut n); }
        found.iter().take(n as usize).map(|m| Rect::new(m.left, m.top, m.width.max(3.0), m.height)).collect()
    }

    /// How far an outline reaches around the letters.
    fn edge(&self) -> f32 { (self.size / 12.0).clamp(1.5, 6.0) }

    pub fn bounds(&self) -> Rect {
        match self.kind {
            Kind::Pen => {
                let f = |pick: fn(&P) -> f32, m: fn(f32, f32) -> f32| self.points.iter().map(pick).reduce(m).unwrap_or(0.0);
                let (l, t, r, b) = (f(|p| p.0, f32::min), f(|p| p.1, f32::min), f(|p| p.0, f32::max), f(|p| p.1, f32::max));
                Rect::new(l, t, r - l, b - t).grow(self.size / 2.0)
            }
            Kind::Text => {
                let mut m = DWRITE_TEXT_METRICS::default();
                unsafe { let _ = self.text_layout().GetMetrics(&mut m); }
                Rect::new(self.a.0, self.a.1, m.widthIncludingTrailingWhitespace.max(2.0), m.height)
            }
            Kind::Arrow | Kind::Line => self.area().grow(self.size * 2.0 + 4.0),
            Kind::Box => self.area().grow(self.size / 2.0),
            _ => self.area(),
        }
    }

    pub fn hit(&self, p: P, slack: f32) -> bool {
        match self.kind {
            Kind::Arrow | Kind::Line => distance(p, self.a, self.b) <= self.size + slack,
            Kind::Pen => self.points.windows(2).any(|w| distance(p, w[0], w[1]) <= self.size / 2.0 + slack),
            // An outline is picked by its edge, so what is inside stays reachable.
            Kind::Box => self.bounds().grow(slack).contains(p) && !self.area().grow(-self.size - slack).contains(p),
            _ => self.bounds().grow(slack).contains(p),
        }
    }

    pub fn shift(&mut self, dx: f32, dy: f32) {
        for p in [&mut self.a, &mut self.b].into_iter().chain(self.points.iter_mut()) { p.0 += dx; p.1 += dy; }
    }

    /// Too small to have been meant.
    pub fn is_nothing(&self) -> bool {
        match self.kind {
            Kind::Text => self.text.trim().is_empty(),
            Kind::Pen => self.points.len() < 2,
            Kind::Arrow | Kind::Line => (self.a.0 - self.b.0).hypot(self.a.1 - self.b.1) < 3.0,
            _ => self.area().w < 3.0 || self.area().h < 3.0,
        }
    }

    pub fn draw(&self, p: &Painter, image: &Image) {
        match self.kind {
            Kind::Line => p.line(self.a, self.b, self.size, self.color),
            Kind::Arrow => {
                let (dx, dy) = (self.b.0 - self.a.0, self.b.1 - self.a.1);
                let len = dx.hypot(dy);
                if len < 1.0 { return; }
                let (ux, uy) = (dx / len, dy / len);
                let head = (self.size * 3.0 + 8.0).min(len);
                let neck = (self.b.0 - ux * head, self.b.1 - uy * head);
                if len > head { p.line(self.a, (neck.0 + ux, neck.1 + uy), self.size, self.color); }
                let half = head * 0.52;
                p.polyline(&[self.b, (neck.0 - uy * half, neck.1 + ux * half), (neck.0 + uy * half, neck.1 - ux * half)], true, None, self.color);
            }
            Kind::Pen => p.polyline(&self.points, false, Some(self.size), self.color),
            Kind::Box => p.frame(self.area(), self.size, self.color),
            Kind::Highlight => p.fill(self.area(), self.color.alpha(0.38)),
            Kind::Text => {
                let layout = self.text_layout();
                if self.outlined { outline_text(p, &layout, self.a, self.edge(), self.color.contrast()); }
                p.layout(&layout, self.a, self.color);
            }
            Kind::Hide => self.draw_tiles(p, image),
        }
    }

    /// Averages big tiles, at most four rows of them, so small text can't be read back.
    fn draw_tiles(&self, p: &Painter, image: &Image) {
        let r = self.area();
        let (x, y) = (r.x.floor() as i32, r.y.floor() as i32);
        let area = IRect::new(x, y, r.right().ceil() as i32 - x, r.bottom().ceil() as i32 - y).intersect(&IRect::new(0, 0, image.w as i32, image.h as i32));
        if area.w < 1 || area.h < 1 { return; }
        let mut cache = self.tiles.borrow_mut();
        if !cache.as_ref().is_some_and(|c| c.area == area && std::ptr::eq(c.of, image)) {
            let (aw, ah) = (area.w as usize, area.h as usize);
            let tile = 14.max(aw.min(ah).div_ceil(4));
            let (w, h) = (aw.div_ceil(tile), ah.div_ceil(tile));
            let mut px = vec![0; w * h];
            for (i, out) in px.iter_mut().enumerate() {
                let (x0, y0) = (i % w * tile, i / w * tile);
                let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
                for sy in y0..(y0 + tile).min(ah) {
                    let row = (area.y as usize + sy) * image.w + area.x as usize;
                    for v in &image.px[row + x0..row + (x0 + tile).min(aw)] {
                        r += (v >> 16 & 255) as u64; g += (v >> 8 & 255) as u64; b += (v & 255) as u64; n += 1;
                    }
                }
                *out = ((r / n) << 16 | (g / n) << 8 | (b / n)) as u32;
            }
            *cache = Some(Tiles { area, of: image, px, w, h, tile });
        }
        let c = cache.as_ref().unwrap();
        let on = Rect::new(area.x as f32, area.y as f32, area.w as f32, area.h as f32);
        p.clipped(on, || p.pixels(&c.px, c.w, c.h, Rect::new(on.x, on.y, (c.w * c.tile) as f32, (c.h * c.tile) as f32), false));
    }
}

#[derive(Clone)]
struct State { image: Arc<Image>, shapes: Vec<Shape> }

/// A capture plus everything drawn on it.
pub struct Document { pub image: Arc<Image>, pub shapes: Vec<Shape>, undo: Vec<State>, redo: Vec<State> }

impl Document {
    pub fn new(image: Arc<Image>) -> Document { Document { image, shapes: vec![], undo: vec![], redo: vec![] } }
    fn state(&self) -> State { State { image: self.image.clone(), shapes: self.shapes.clone() } }
    fn set(&mut self, s: State) { self.image = s.image; self.shapes = s.shapes; }
    /// Call before every change.
    pub fn remember(&mut self) { self.undo.push(self.state()); self.redo.clear(); }
    /// Takes back a `remember` that turned out not to change anything.
    pub fn forget(&mut self) { self.undo.pop(); }
    pub fn can_undo(&self) -> bool { !self.undo.is_empty() }
    pub fn can_redo(&self) -> bool { !self.redo.is_empty() }
    pub fn undo(&mut self) { if let Some(s) = self.undo.pop() { self.redo.push(self.state()); self.set(s); } }
    pub fn redo(&mut self) { if let Some(s) = self.redo.pop() { self.undo.push(self.state()); self.set(s); } }

    pub fn crop(&mut self, r: IRect) {
        let r = r.intersect(&IRect::new(0, 0, self.image.w as i32, self.image.h as i32));
        if r.w < 1 || r.h < 1 || (r.w as usize == self.image.w && r.h as usize == self.image.h) { return; }
        self.remember();
        self.image = Arc::new(self.image.crop(r));
        for s in &mut self.shapes { s.shift(-r.x as f32, -r.y as f32); }
    }

    /// The finished picture: the capture and the drawings, nothing else.
    pub fn flatten(&self) -> Arc<Image> {
        if self.shapes.is_empty() { return self.image.clone(); }
        let mut out = (*self.image).clone();
        let band = 1024.min(out.h);
        let Ok(mut s) = Surface::new(out.w, band) else { return self.image.clone() };
        for top in (0..out.h).step_by(band) {
            let n = band.min(out.h - top) * out.w;
            let here = Rect::new(0.0, top as f32, out.w as f32, band as f32);
            // Bands nothing is drawn on are left exactly as captured.
            let on: Vec<&Shape> = self.shapes.iter().filter(|s| { let b = s.bounds().grow(2.0 + s.edge()); b.bottom() > here.y && b.y < here.bottom() }).collect();
            if on.is_empty() { continue; }
            let at = top * out.w;
            s.dib.pixels_mut()[..n].copy_from_slice(&out.px[at..at + n]);
            s.draw(1.0, |p| p.within((0.0, -(top as f32)), 1.0, |p| for x in &on { x.draw(p, &self.image); }));
            out.px[at..at + n].copy_from_slice(&s.dib.pixels()[..n]);
        }
        Arc::new(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: usize, h: usize) -> Arc<Image> {
        let mut i = Image::new(w, h);
        for (n, p) in i.px.iter_mut().enumerate() { *p = (n as u32).wrapping_mul(2654435761) >> 8; }
        Arc::new(i)
    }
    fn shape(kind: Kind, a: P, b: P) -> Shape { let mut s = Shape::new(kind, Color::rgb(0xFF0000), 4.0, a); s.b = b; s }
    fn same(a: &Image, b: &Image) -> bool { a.w == b.w && a.h == b.h && a.px.iter().zip(&b.px).all(|(x, y)| (x ^ y) & 0xFF_FFFF == 0) }

    #[test]
    fn without_drawings_the_export_is_the_capture() { let i = picture(300, 200); assert!(same(&Document::new(i.clone()).flatten(), &i)); }

    #[test]
    fn drawings_change_only_where_they_are() {
        let i = picture(200, 3000);
        let mut d = Document::new(i.clone());
        d.shapes.push(shape(Kind::Box, (20.0, 1000.0), (80.0, 1100.0))); // crosses two export bands
        let out = d.flatten();
        let at = |i: &Image, x: usize, y: usize| i.px[y * i.w + x] & 0xFF_FFFF;
        assert_eq!(at(&out, 20, 1010), 0xFF0000);
        assert_eq!(at(&out, 20, 1060), 0xFF0000);
        for y in 0..3000 { for x in 0..200 {
            let near = Rect::new(16.0, 996.0, 70.0, 110.0).contains((x as f32, y as f32));
            assert!(near || at(&out, x, y) == at(&i, x, y), "changed at {x},{y}");
        } }
        assert_eq!(at(&out, 50, 1050), at(&i, 50, 1050));
    }

    #[test]
    fn hiding_leaves_at_most_four_rows_of_flat_tiles() {
        let i = picture(300, 100);
        let mut d = Document::new(i);
        d.shapes.push(shape(Kind::Hide, (10.0, 20.0), (210.0, 60.0)));
        let out = d.flatten();
        let mut colors: Vec<u32> = (20..60).map(|y| out.px[y * 300 + 15] & 0xFF_FFFF).collect();
        colors.dedup();
        assert!(colors.len() <= 4, "{colors:?}");
        for y in 20..34 { assert!((10..24).all(|x| (out.px[y * 300 + x] ^ out.px[20 * 300 + 10]) & 0xFF_FFFF == 0)); }
    }

    #[test]
    fn a_click_lands_between_the_letters_it_points_at() {
        let mut s = shape(Kind::Text, (40.0, 30.0), (40.0, 30.0));
        (s.text, s.size) = ("h\u{e9}llo w\n\u{1F600}rld".into(), 28.0);
        let places: Vec<usize> = s.text.char_indices().map(|c| c.0).chain([s.text.len()]).collect();
        for at in places {
            let units = s.text[..at].encode_utf16().count() as u32;
            let (mut x, mut y, mut m) = (0.0, 0.0, DWRITE_HIT_TEST_METRICS::default());
            unsafe { s.text_layout().HitTestTextPosition(units, false, &mut x, &mut y, &mut m).unwrap(); }
            for near in [-1.0, 1.0] {
                if at == 0 && near < 0.0 { continue; }
                assert_eq!(s.caret_at((40.0 + x + near, 30.0 + y + m.height / 2.0)), at, "{at} {near}");
            }
        }
        assert_eq!(s.caret_at((0.0, 40.0)), 0);
        assert_eq!(s.caret_at((900.0, 900.0)), s.text.len());
    }

    #[test]
    fn cropping_moves_drawings_and_can_be_undone() {
        let i = picture(300, 200);
        let mut d = Document::new(i.clone());
        d.shapes.push(shape(Kind::Line, (100.0, 100.0), (150.0, 120.0)));
        d.crop(IRect::new(50, 60, 200, 100));
        assert_eq!((d.image.w, d.image.h, d.shapes[0].a), (200, 100, (50.0, 40.0)));
        assert_eq!(d.image.px[0], i.px[60 * 300 + 50]);
        d.undo();
        assert_eq!((d.image.w, d.shapes[0].a), (300, (100.0, 100.0)));
        d.redo();
        assert_eq!((d.image.w, d.shapes[0].a), (200, (50.0, 40.0)));
    }

    #[test]
    fn crop_outside_or_of_everything_does_nothing() {
        let mut d = Document::new(picture(50, 50));
        d.crop(IRect::new(0, 0, 50, 50));
        d.crop(IRect::new(60, 60, 10, 10));
        assert!(!d.can_undo());
    }

    #[test]
    fn a_box_is_picked_by_its_edge() {
        let s = shape(Kind::Box, (0.0, 0.0), (100.0, 100.0));
        assert!(s.hit((1.0, 50.0), 4.0) && !s.hit((50.0, 50.0), 4.0));
    }
}
