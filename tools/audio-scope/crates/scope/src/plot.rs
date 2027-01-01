//! The last seconds as one PNG, for agents without a screen: every channel's level, every signal, the events. No window
//! system, no fonts needed. font.glyphs: DejaVu Sans (free licence) at 13 and 20 pixels, ASCII 32-126; per size its height, then per
//! character its width and the coverage of each pixel.

use std::io::Write;

const FONT: &[u8] = include_bytes!("font.glyphs");

type Rgb = [u8; 3];
const SURFACE: Rgb = [255, 255, 255];
const INK: Rgb = [0x19, 0x19, 0x19];
const INK2: Rgb = [0x66, 0x66, 0x66];
const GRID: Rgb = [0xe7, 0xe7, 0xe7];
const AXIS: Rgb = [0xc2, 0xc2, 0xc2];
const BAD: Rgb = [0xdc, 0x3c, 0x3d];
/// the series, in their fixed order (blue, orange)
const SERIES: [Rgb; 2] = [[0x25, 0x7d, 0xe0], [0xf4, 0x72, 0x30]];
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Middle,
    Right,
}

fn font(big: bool) -> (usize, &'static [u8]) {
    let mut at = 0;
    if big {
        let h = FONT[0] as usize;
        at = 1;
        for _ in 32..127 {
            at += 1 + FONT[at] as usize * h;
        }
    }
    (FONT[at] as usize, &FONT[at + 1..])
}

fn glyph(big: bool, c: char) -> (usize, usize, &'static [u8]) {
    let (h, data) = font(big);
    let c = if (' '..='~').contains(&c) { c as usize - 32 } else { '?' as usize - 32 };
    let mut at = 0;
    for _ in 0..c {
        at += 1 + data[at] as usize * h;
    }
    let w = data[at] as usize;
    (w, h, &data[at + 1..at + 1 + w * h])
}

fn text_width(big: bool, s: &str) -> usize {
    s.chars().map(|c| glyph(big, c).0).sum()
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Canvas { w, h, px: SURFACE.repeat(w * h) }
    }

    fn blend(&mut self, x: i64, y: i64, c: Rgb, a: f64) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return;
        }
        let at = (y as usize * self.w + x as usize) * 3;
        for i in 0..3 {
            self.px[at + i] = (f64::from(self.px[at + i]) * (1.0 - a) + f64::from(c[i]) * a).round() as u8;
        }
    }

    fn rect(&mut self, x: i64, y: i64, w: i64, h: i64, c: Rgb, a: f64) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.blend(xx, yy, c, a);
            }
        }
    }

    fn text(&mut self, x: i64, y: i64, s: &str, big: bool, align: Align, c: Rgb) {
        let w = text_width(big, s) as i64;
        let mut x = match align {
            Align::Left => x,
            Align::Middle => x - w / 2,
            Align::Right => x - w,
        };
        for ch in s.chars() {
            let (w, h, g) = glyph(big, ch);
            for (i, a) in g.iter().enumerate().filter(|(_, a)| **a > 0) {
                self.blend(x + (i % w) as i64, y + (i / w) as i64, c, f64::from(*a) / 255.0);
            }
            x += w as i64;
            debug_assert!(h > 0);
        }
    }

    /// A polyline of this width: every pixel gets the coverage of its nearest segment once, so joints don't darken.
    fn line(&mut self, pts: &[(f64, f64)], width: f64, c: Rgb, clip: (f64, f64)) {
        let r = width / 2.0;
        let mut cover = std::collections::HashMap::<(i64, i64), f64>::new();
        for s in pts.windows(2) {
            let ((x0, y0), (x1, y1)) = (s[0], s[1]);
            if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
                continue;
            }
            let (dx, dy) = (x1 - x0, y1 - y0);
            let len2 = (dx * dx + dy * dy).max(1e-9);
            for y in (y0.min(y1) - r - 1.0).max(clip.0) as i64..=(y0.max(y1) + r + 1.0).min(clip.1) as i64 {
                // only the columns this row's part of the segment can touch
                let (mut a, mut b) = (x0.min(x1), x0.max(x1));
                if dy.abs() > 1e-6 {
                    let (t0, t1) = ((y as f64 - r - 1.0 - y0) / dy, (y as f64 + r + 1.0 - y0) / dy);
                    let (t0, t1) = (t0.min(t1).clamp(0.0, 1.0), t0.max(t1).clamp(0.0, 1.0));
                    (a, b) = ((x0 + t0 * dx).min(x0 + t1 * dx), (x0 + t0 * dx).max(x0 + t1 * dx));
                }
                for x in (a - r - 1.0) as i64..=(b + r + 1.0) as i64 {
                    let (px, py) = (x as f64, y as f64);
                    let t = (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0);
                    let d = ((px - x0 - t * dx).powi(2) + (py - y0 - t * dy).powi(2)).sqrt();
                    let a = (r + 0.5 - d).clamp(0.0, 1.0);
                    if a > 0.0 {
                        let e = cover.entry((x, y)).or_default();
                        *e = e.max(a);
                    }
                }
            }
        }
        cover.into_iter().for_each(|((x, y), a)| self.blend(x, y, c, a));
    }

    fn png(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity((self.w * 3 + 1) * self.h);
        for row in self.px.chunks(self.w * 3) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
        z.write_all(&raw).expect("into memory");
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let body = [kind, data].concat();
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
        };
        let head = [&(self.w as u32).to_be_bytes()[..], &(self.h as u32).to_be_bytes()[..], &[8, 2, 0, 0, 0]].concat();
        chunk(b"IHDR", &head);
        chunk(b"IDAT", &z.finish().expect("into memory"));
        chunk(b"IEND", &[]);
        out
    }
}

/// Round axis steps for about `n` ticks between lo and hi.
fn ticks(lo: f64, hi: f64, n: f64) -> Vec<f64> {
    let raw = (hi - lo).max(1e-12) / n;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * mag).find(|s| *s >= raw).unwrap_or(10.0 * mag);
    let mut v = vec![];
    let mut t = (lo / step).ceil() * step;
    while t <= hi + step * 1e-6 {
        v.push(if t.abs() < step * 1e-6 { 0.0 } else { t });
        t += step;
    }
    v
}

fn num(v: f64, step: f64) -> String {
    let digits = (-step.log10().floor()).clamp(0.0, 4.0) as usize;
    format!("{v:.digits$}")
}

/// One row: its name, unit, and one or two lines over the same times.
pub struct Row {
    pub name: String,
    pub unit: String,
    pub series: Vec<String>,
    pub t: Vec<f64>,
    pub y: Vec<Vec<f64>>,
    /// a fixed scale
    pub range: Option<(f64, f64)>,
}

/// `events`: when, whether an error, what.
pub fn picture(title: &str, span: (f64, f64), rows: &[Row], events: &[(f64, bool, String)]) -> Vec<u8> {
    const W: i64 = 1400;
    const LEFT: i64 = 70;
    const RIGHT: i64 = 16;
    const TOP: i64 = 66;
    const HIGH: i64 = 96;
    let h = TOP + HIGH * rows.len() as i64 + 34;
    let mut c = Canvas::new(W as usize, h as usize);
    c.text(LEFT, 10, title, true, Align::Left, INK);
    let px = |t: f64| LEFT as f64 + (t - span.0) / (span.1 - span.0).max(1e-9) * (W - LEFT - RIGHT) as f64;
    for (i, r) in rows.iter().enumerate() {
        let (top, bottom) = (TOP + HIGH * i as i64 + 18, TOP + HIGH * (i as i64 + 1) - 8);
        let all = || r.y.iter().flatten().copied().filter(|v| v.is_finite());
        let (mut lo, mut hi) = r.range.unwrap_or((all().fold(f64::MAX, f64::min), all().fold(f64::MIN, f64::max)));
        c.text(LEFT, top - 16, &format!("{}, {}", r.name, r.unit), false, Align::Left, INK);
        let mut x = W - RIGHT;
        if r.series.len() > 1 {
            for (name, color) in r.series.iter().zip(SERIES).rev() {
                c.text(x, top - 16, name, false, Align::Right, INK2);
                x -= text_width(false, name) as i64 + 6;
                c.rect(x - 18, top - 9, 18, 2, color, 1.0);
                x -= 36;
            }
        }
        if lo > hi {
            c.text(LEFT + 6, (top + bottom) / 2 - 8, "nothing there", false, Align::Left, INK2);
            c.rect(LEFT, bottom, W - LEFT - RIGHT, 1, AXIS, 1.0);
            continue;
        }
        if hi - lo < 1e-3 {
            (lo, hi) = (lo - 0.5, hi + 0.5);
        }
        let py = |v: f64| bottom as f64 - (v.clamp(lo, hi) - lo) / (hi - lo) * (bottom - top) as f64;
        let marks = ticks(lo, hi, 3.0);
        let step = marks.get(1).map_or(1.0, |b| b - marks[0]);
        for v in marks {
            c.rect(LEFT, py(v).round() as i64, W - LEFT - RIGHT, 1, GRID, 1.0);
            c.text(LEFT - 8, py(v) as i64 - 8, &num(v, step), false, Align::Right, INK2);
        }
        for (y, color) in r.y.iter().zip(SERIES) {
            let points: Vec<(f64, f64)> = r.t.iter().zip(y).map(|(t, v)| (px(*t), if v.is_finite() { py(*v) } else { f64::NAN })).collect();
            c.line(&points, 1.6, color, (top as f64, bottom as f64));
        }
    }
    let mut free = LEFT;
    for (t, bad, text) in events {
        let x = px(*t) as i64;
        let color = if *bad { BAD } else { INK2 };
        c.rect(x, TOP - 4, 1, h - TOP - 26, color, if *bad { 1.0 } else { 0.5 });
        if x >= free {
            c.text(x + 3, TOP - 20, text, false, Align::Left, color);
            free = x + 12 + text_width(false, text) as i64;
        }
    }
    let marks = ticks(span.0, span.1, 10.0);
    let step = marks.get(1).map_or(1.0, |b| b - marks[0]);
    for t in marks {
        c.rect(px(t) as i64, h - 30, 1, 5, AXIS, 1.0);
        c.text(px(t) as i64, h - 22, &num(t, step), false, Align::Middle, INK2);
    }
    c.png()
}
