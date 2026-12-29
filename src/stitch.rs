//! Joins successive captures of one scrolling area into a tall image.
//!
//! Each frame is reduced to a signature: the average brightness of a few dozen
//! horizontal blocks per row. Signatures find the likely scroll distances cheaply;
//! real pixels then decide between them. Rows that stay put at the top and bottom
//! (sticky headers and footers) and columns that stay put (sidebars) are left out
//! of the comparison, so they don't vote for "nothing moved".

use crate::image::Image;

const BLOCKS: usize = 48;
const SCROLLBAR_MARGIN: usize = 20; // ignored at the right edge when matching
const CAP: i32 = 160; // one block can't outvote the rest
const CLOSE_MISMATCH: f64 = 0.12; // still pages score 0; anything under this is taken
const ROWS_AGREE: f64 = 0.35; // otherwise at least this share of rows has to match exactly,
const CLEAR_LEAD: f64 = 0.2; // and clearly more of them than at any other distance
pub const MAX_HEIGHT: usize = 50_000;
const MAX_PIXELS: usize = 160_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step { First, NoChange, Added, Moved, NoMatch, AboveStart, Full }

type Row = [i16; BLOCKS];

#[derive(Default)]
pub struct Stitcher {
    last: Image,
    last_sig: Vec<Row>,
    canvas: Vec<u32>,
    width: usize,
    frame_h: usize,
    top: usize,    // canvas row where the last frame starts
    filled: usize, // canvas rows painted so far
    pub shift: i32,
}

impl Stitcher {
    pub fn height(&self) -> usize { self.filled }

    /// How many captured rows lie below what is on screen now, after scrolling back up.
    pub fn below(&self) -> usize { self.filled.saturating_sub(self.top + self.frame_h) }

    /// Drops everything below what is on screen now.
    pub fn end_here(&mut self) { self.filled -= self.below(); }

    pub fn finish(mut self) -> Option<Image> {
        if self.filled == 0 { return None; }
        self.canvas.truncate(self.filled * self.width);
        Some(Image { w: self.width, h: self.filled, px: self.canvas })
    }

    /// The bottom end of the capture, shrunk to `w` pixels wide and at most `h` tall.
    pub fn tail(&self, w: usize, h: usize) -> Image {
        if self.width == 0 { return Image::default(); }
        let zoom = w as f64 / self.width as f64;
        let full = ((self.filled as f64 * zoom).round() as usize).max(1);
        let h = h.min(full);
        let first = (((full - h) as f64) / zoom) as usize;
        let rows = Image { w: self.width, h: self.filled - first, px: self.canvas[first * self.width..self.filled * self.width].to_vec() };
        let mut out = Image::new(w, h);
        rows.sample(0.0, 0.0, zoom.min(0.999), &mut out.px, w, h, 0);
        out
    }

    /// `expected` is the scroll distance to prefer when several fit equally well; 0 if unknown.
    pub fn add(&mut self, f: Image, expected: i32) -> Step {
        let sig = signature(&f);
        if self.filled == 0 {
            self.width = f.w;
            self.frame_h = f.h;
            self.canvas = f.px.clone();
            self.filled = f.h;
            self.accept(f, sig);
            return Step::First;
        }
        if f.w != self.width || f.h != self.frame_h { return Step::NoMatch; }

        let h = self.frame_h;
        let same = |y: usize| sig[y].iter().zip(&self.last_sig[y]).all(|(a, b)| (a - b).abs() <= 3);
        let head = (0..h).take_while(|&y| same(y)).count();
        if head == h { self.shift = 0; return Step::NoChange; }
        let foot = (0..h - head).take_while(|&i| same(h - 1 - i)).count();

        let active = self.active_blocks(&sig, head, foot);
        let Some(shift) = self.find_shift(&f, &sig, head, foot, &active, expected) else { return Step::NoMatch };
        self.shift = shift;
        if shift == 0 { self.accept(f, sig); return Step::NoChange; }

        let new_top = self.top as i64 + shift as i64;
        if new_top < 0 { return Step::AboveStart; }
        let new_top = new_top as usize;
        let mut step = Step::Moved;
        let new_filled = new_top + h;
        if new_filled > self.filled {
            if new_filled > MAX_HEIGHT || new_filled * self.width > MAX_PIXELS { return Step::Full; }
            self.canvas.resize(new_filled * self.width, 0);
            // Repaint from the middle of the frame down. That covers the previous
            // frame's sticky footer and floating buttons, and never repeats a header.
            let start = (self.filled - foot).min(new_top + head.max(h * 2 / 5)).max(new_top);
            self.canvas[start * self.width..].copy_from_slice(&f.px[(start - new_top) * self.width..]);
            self.filled = new_filled;
            step = Step::Added;
        }
        self.top = new_top;
        self.accept(f, sig);
        step
    }

    fn accept(&mut self, f: Image, sig: Vec<Row>) { self.last = f; self.last_sig = sig; }

    /// Blocks that contain detail yet didn't change at all belong to something fixed.
    fn active_blocks(&self, sig: &[Row], head: usize, foot: usize) -> [bool; BLOCKS] {
        let (mut change, mut detail) = ([0i64; BLOCKS], [0i64; BLOCKS]);
        for y in head + 1..self.frame_h - foot {
            for b in 0..BLOCKS {
                change[b] += (sig[y][b] - self.last_sig[y][b]).abs() as i64;
                detail[b] += (sig[y][b] - sig[y - 1][b]).abs() as i64;
            }
        }
        let mut active = [true; BLOCKS];
        for b in 0..BLOCKS { active[b] = !(detail[b] > 0 && change[b] * 50 < detail[b]); }
        if active.contains(&true) { active } else { [true; BLOCKS] }
    }

    fn find_shift(&self, f: &Image, sig: &[Row], head: usize, foot: usize, active: &[bool; BLOCKS], expected: i32) -> Option<i32> {
        let h = self.frame_h;
        let body = h - head - foot;
        let max_shift = body as i32 - (body as i32 / 10).max(12);
        // Only a sliver changed (a caret, a spinner): treat it as standing still.
        if max_shift < 1 { return Some(0); }

        // Blank out the blocks that don't count, so the inner loop has no branches.
        let mask = |rows: &[Row]| -> Vec<Row> {
            rows.iter().map(|r| std::array::from_fn(|b| if active[b] { r[b] } else { 0 })).collect()
        };
        let (new, old) = (mask(sig), mask(&self.last_sig));

        // Detail per row, so an overlap that is only blank paper can't win.
        let mut detail = vec![0i64; h + 1];
        for y in 0..h {
            let d = if y == 0 { 0 } else { row_difference(&new[y], &new[y - 1]) as i64 };
            detail[y + 1] = detail[y] + d;
        }
        let min_detail = ((detail[h - foot] - detail[head]) / 50).max(200);

        let mut score = vec![f64::MAX; (max_shift * 2 + 1) as usize];
        let one = |d: i32| -> f64 {
            let from = head + (-d).max(0) as usize;
            let to = h - foot - d.max(0) as usize;
            let energy = detail[to] - detail[from];
            if energy < min_detail { return f64::MAX; }
            let a = &new[from..to];
            let b = &old[(from as i32 + d) as usize..(to as i32 + d) as usize];
            let diff: i64 = a.iter().zip(b).map(|(x, y)| row_difference(x, y) as i64).sum();
            diff as f64 / energy as f64
        };
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        let per = score.len().div_ceil(threads);
        std::thread::scope(|s| {
            for (i, chunk) in score.chunks_mut(per).enumerate() {
                let one = &one;
                s.spawn(move || for (k, v) in chunk.iter_mut().enumerate() { *v = one((i * per + k) as i32 - max_shift); });
            }
        });

        let mut candidates: Vec<i32> = (0..score.len())
            .filter(|&i| score[i] < f64::MAX && (i == 0 || score[i] <= score[i - 1]) && (i + 1 == score.len() || score[i] <= score[i + 1]))
            .map(|i| i as i32 - max_shift)
            .collect();
        candidates.sort_by(|a, b| score[(a + max_shift) as usize].total_cmp(&score[(b + max_shift) as usize]));
        candidates.truncate(10);
        if !candidates.contains(&0) { candidates.push(0); }

        let judged: Vec<(i32, f64, f64)> = candidates.iter().map(|&d| {
            let (wrong, exact) = self.compare_pixels(f, head, foot, active, d);
            (d, wrong, exact)
        }).collect();
        let best = judged.iter().map(|j| j.1).fold(f64::MAX, f64::min);
        if best > CLOSE_MISMATCH {
            // Either something on the page is moving, a video say, or this is a different place.
            // With a video the other rows still match exactly, at one distance only. In another
            // part of a list everything matches a little, at many distances.
            let top = judged.iter().max_by(|a, b| a.2.total_cmp(&b.2)).unwrap();
            let rival = judged.iter().filter(|j| (j.0 - top.0).abs() > 2).map(|j| j.2).fold(0.0, f64::max);
            return (top.2 >= ROWS_AGREE && top.2 - rival >= CLEAR_LEAD).then_some(top.0);
        }

        // Repeating content can fit at several distances. Take the one nearest the
        // distance we expect, or the smallest forward move when there is no hint.
        let distance = |d: i32| -> f64 {
            if expected != 0 { (d - expected).abs() as f64 } else if d >= 0 { d as f64 } else { -d as f64 + 0.5 }
        };
        judged.iter().filter(|j| j.1 <= best + 0.01).map(|j| j.0).min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
    }

    /// Compares the detailed pixels with the new frame moved by `d`: the share that disagrees,
    /// and the share of rows in which (nearly) all agree.
    fn compare_pixels(&self, f: &Image, head: usize, foot: usize, active: &[bool; BLOCKS], d: i32) -> (f64, f64) {
        let w = self.width;
        let from = (head + (-d).max(0) as usize).max(1);
        let to = self.frame_h - foot - d.max(0) as usize;
        let usable = usable_width(w);
        let step = (usable / 500).max(1);
        let (mut seen, mut wrong) = (0u32, 0u32);
        let (mut rows, mut exact) = (0u32, 0u32);
        for y in from..to {
            if y as i32 + d < 1 { continue; }
            let (a, c) = (y * w, (y as i32 + d) as usize * w);
            let before = (seen, wrong);
            for x in (y % step..usable).step_by(step) {
                if !active[(x * BLOCKS / usable).min(BLOCKS - 1)] { continue; }
                let (p, q) = (luma(f.px[a + x]), luma(self.last.px[c + x]));
                let (pu, qu) = (luma(f.px[a - w + x]), luma(self.last.px[c - w + x]));
                if (p - pu).abs() < 12 && (q - qu).abs() < 12 { continue; }
                seen += 1;
                wrong += ((p - q).abs() > 24) as u32;
            }
            if seen - before.0 >= 4 {
                rows += 1;
                exact += ((wrong - before.1) * 20 <= seen - before.0) as u32;
            }
        }
        if seen < 20 { (1.0, 0.0) } else { (wrong as f64 / seen as f64, exact as f64 / rows.max(1) as f64) }
    }
}

fn luma(p: u32) -> i32 { ((((p >> 16) & 255) * 77 + ((p >> 8) & 255) * 150 + (p & 255) * 29) >> 8) as i32 }

fn usable_width(w: usize) -> usize { if w > 200 { w - SCROLLBAR_MARGIN } else { w } }

#[inline]
fn row_difference(a: &Row, b: &Row) -> i32 {
    let mut sum = 0;
    for i in 0..BLOCKS { sum += ((a[i] - b[i]).abs() as i32).min(CAP); }
    sum
}

fn signature(f: &Image) -> Vec<Row> {
    let usable = usable_width(f.w);
    let edge: Vec<usize> = (0..=BLOCKS).map(|b| usable * b / BLOCKS).collect();
    f.px.chunks_exact(f.w)
        .map(|row| {
            std::array::from_fn(|b| {
                let part = &row[edge[b]..edge[b + 1]];
                if part.is_empty() { return 0; }
                let sum: u32 = part.iter().map(|&p| (((p >> 16) & 255) * 77 + ((p >> 8) & 255) * 150 + (p & 255) * 29) >> 8).sum();
                (sum * 4 / part.len() as u32) as i16
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    //! Builds a known tall page, scrolls a fake window over it and compares the result with the page.
    use super::*;

    const W: usize = 700;
    const H: usize = 520;
    const PAGE: usize = 6000;

    struct Rng(u32);
    impl Rng { fn next(&mut self, n: u32) -> u32 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 17; self.0 ^= self.0 << 5; self.0 % n } }

    fn fill(i: &mut Image, x: usize, y: usize, w: usize, h: usize, c: u32) {
        for r in y..(y + h).min(i.h) { for p in &mut i.px[r * i.w + x.min(i.w)..r * i.w + (x + w).min(i.w)] { *p = c; } }
    }

    /// Lines of blocky "letters", about as dense as small text.
    fn letters(i: &mut Image, x: usize, y: usize, n: usize, c: u32, rng: &mut Rng) {
        for k in 0..n {
            let bits = rng.next(1 << 15) | 1;
            for b in 0..15 { if bits >> b & 1 == 1 { fill(i, x + k * 8 + (b as usize % 3) * 2, y + (b as usize / 3) * 2, 2, 2, c); } }
        }
    }

    fn page(w: usize, repeating: bool) -> Image {
        let mut i = Image { w, h: PAGE, px: vec![0xFFFFFF; w * PAGE] };
        let mut rng = Rng(77);
        for (n, y) in (8..PAGE - 20).step_by(26).enumerate() {
            if !repeating && n % 23 > 17 { continue; } // blank stretches
            if repeating {
                letters(&mut i, 12, y, 30, 0x202020, &mut Rng(5));
                if n % 9 == 0 { letters(&mut i, 300, y, 4, 0x202020, &mut rng); }
            } else {
                let count = 20 + rng.next(30) as usize;
                letters(&mut i, 12, y, count, 0x202020, &mut rng);
            }
            fill(&mut i, 0, y + 22, w, 1, 0xDCDCDC);
        }
        i
    }

    #[derive(Clone, Copy, Default)]
    struct Look { header: usize, footer: usize, sidebar: usize, bubble: bool, repeating: bool }

    fn view(page: &Image, y: usize, l: Look, max: usize) -> Image {
        let mut v = Image { w: W, h: H, px: vec![0xFFFFFF; W * H] };
        for r in l.header..H - l.footer {
            let s = (y + r - l.header) * page.w;
            v.px[r * W + l.sidebar..r * W + l.sidebar + page.w].copy_from_slice(&page.px[s..s + page.w]);
        }
        fill(&mut v, 0, 0, W, l.header, 0x000080);
        if l.header > 0 { letters(&mut v, 10, 12, 13, 0xFFFFFF, &mut Rng(9)); }
        fill(&mut v, 0, H - l.footer, W, l.footer, 0x006400);
        if l.footer > 0 { letters(&mut v, 10, H - l.footer + 8, 13, 0xFFFFFF, &mut Rng(11)); }
        if l.sidebar > 0 { for i in 0..12 { letters(&mut v, 6, l.header + 10 + i * 30, 6, 0x696969, &mut Rng(20 + i as u32)); } }
        if l.bubble { fill(&mut v, W - 90, H - l.footer - 70, 50, 50, 0xDC143C); }
        let thumb = l.header + y * (H - l.header - l.footer - 40) / max;
        fill(&mut v, W - 12, thumb, 10, 40, 0x808080);
        v
    }

    fn run(l: Look, step: impl Fn(usize) -> i32, hint: bool) {
        let page = page(W - l.sidebar, l.repeating);
        let max = PAGE - (H - l.header - l.footer);
        let mut st = Stitcher::default();
        let (mut y, mut n, mut moved) = (0usize, 0usize, 0i32);
        loop {
            let r = st.add(view(&page, y, l, max), if hint { moved } else { 0 });
            assert_ne!(r, Step::NoMatch, "lost at {y}");
            if n > 0 { assert_eq!(st.shift, moved, "wrong distance at {y}"); }
            if y == max { break; }
            let next = (y as i32 + step(n)).clamp(0, max as i32);
            n += 1;
            moved = next - y as i32;
            y = next as usize;
        }
        assert_eq!(st.height(), l.header + PAGE + l.footer);
        let out = st.finish().unwrap();
        for py in 0..PAGE {
            for x in 0..W - l.sidebar - 100 {
                assert_eq!(out.px[(py + l.header) * W + x + l.sidebar], page.px[py * page.w + x], "pixel {x},{py}");
            }
        }
    }

    fn even(_: usize) -> i32 { 200 }
    fn uneven(i: usize) -> i32 { 37 + (i as i32 * 91) % 260 }
    fn back_and_forth(i: usize) -> i32 { if i % 4 == 3 { -90 } else { 170 } }

    /// A list whose rows all look alike: the same label, then a few words from a short vocabulary.
    fn look_alike_list(rows: usize) -> Image {
        let mut p = Image::new(500, rows * 41);
        p.px.fill(0xFFFFFF);
        let mut r = Rng(77);
        let word = |p: &mut Image, seed: u32, x: usize, y: usize, w: usize| {
            let mut g = Rng(seed * 7919 + 13);
            for yy in 0..12 { for xx in 0..w { if g.next(3) == 0 { p.px[(y + yy) * 500 + x + xx] = 0x202020; } } }
        };
        for row in 0..rows {
            let y = row * 41;
            p.px[(y + 40) * 500..(y + 41) * 500].fill(0xD8D8E8);
            word(&mut p, 1, 16, y + 14, 30);
            word(&mut p, 100 + row as u32, 50, y + 14, 20);
            let mut x = 106;
            for _ in 0..3 + r.next(5) { let w = r.next(13); word(&mut p, 2 + w, x, y + 14, 40); x += 46; }
        }
        p
    }

    #[test]
    fn a_jump_in_a_look_alike_list_is_refused() {
        let page = look_alike_list(220);
        let view = |y: usize| page.crop(crate::image::IRect::new(0, y as i32, 500, 660));
        for to in (2000..8000).step_by(97) {
            let mut s = Stitcher::default();
            s.add(view(300), 0);
            assert_eq!(s.add(view(to), 0), Step::NoMatch, "jump to {to}");
            assert_eq!(s.add(view(500), 0), Step::Added, "back after {to}");
            assert_eq!(s.height(), 860);
        }
    }

    #[test]
    fn a_playing_video_does_not_lose_track() {
        let page = look_alike_list(60);
        let mut r = Rng(5);
        let mut s = Stitcher::default();
        for y in [0usize, 150, 300, 420] {
            let mut f = page.crop(crate::image::IRect::new(0, y as i32, 500, 660));
            // 300 x 200 at row 450 of the page, with a completely different picture in every frame.
            let colors: Vec<u32> = (0..12 * 10).map(|_| r.next(0xFFFFFF)).collect();
            for yy in 0..200 { for xx in 0..300 { if yy + 450 >= y { f.px[(yy + 450 - y) * 500 + xx + 100] = colors[yy / 20 * 12 + xx / 25]; } } }
            assert_ne!(s.add(f, 0), Step::NoMatch, "at {y}");
        }
        assert_eq!(s.height(), 420 + 660);
    }

    #[test]
    fn ending_where_the_page_was_scrolled_back_to() {
        let page = page(400, false);
        let view = |y: usize| page.crop(crate::image::IRect::new(0, y as i32, 400, 500));
        let mut s = Stitcher::default();
        for y in [0, 200, 400, 600, 800, 650, 500] { s.add(view(y), 0); }
        assert_eq!((s.height(), s.below()), (1300, 300));
        s.end_here();
        let out = s.finish().unwrap();
        assert_eq!(out.h, 1000);
        assert!(out.px == page.px[..400 * 1000]);
    }

    #[test]
    fn above_the_start_is_not_lost() {
        let page = page(400, false);
        let view = |y: usize| page.crop(crate::image::IRect::new(0, y as i32, 400, 500));
        let mut s = Stitcher::default();
        s.add(view(1000), 0);
        assert_eq!(s.add(view(900), 0), Step::AboveStart);
        assert_eq!(s.add(view(1100), 0), Step::Added);
        assert_eq!(s.height(), 600);
    }

    #[test] fn plain() { run(Look::default(), even, true); }
    #[test] fn uneven_steps_without_hint() { run(Look::default(), uneven, false); }
    #[test] fn sticky_header() { run(Look { header: 48, ..Default::default() }, even, true); }
    #[test] fn header_and_footer() { run(Look { header: 48, footer: 36, ..Default::default() }, uneven, false); }
    #[test] fn sidebar() { run(Look { sidebar: 160, ..Default::default() }, even, true); }
    #[test] fn floating_button() { run(Look { header: 48, bubble: true, ..Default::default() }, even, true); }
    #[test] fn scrolling_back_up() { run(Look { header: 40, ..Default::default() }, back_and_forth, false); }
    #[test] fn repeating_rows() { run(Look { repeating: true, ..Default::default() }, even, true); }
    #[test] fn unrelated_frame_is_refused() {
        let mut st = Stitcher::default();
        let l = Look::default();
        st.add(view(&page(W, false), 0, l, 100), 0);
        let mut other = Image { w: W, h: H, px: vec![0x303030; W * H] };
        letters(&mut other, 40, 200, 60, 0xF0F0F0, &mut Rng(1234));
        letters(&mut other, 40, 300, 60, 0xF0F0F0, &mut Rng(4321));
        assert_eq!(st.add(other, 0), Step::NoMatch);
    }
}
