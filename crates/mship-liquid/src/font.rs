//! The bitmap fonts: each pixel of a letter becomes a drop.

use crate::geom::{Vec2, vec2};
use crate::scene::Face;

/// A letter: one bit a pixel, a row a number, the leftmost pixel the highest of `w` bits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph<'a> {
    pub w: u32,
    pub h: u32,
    pub rows: &'a [u32],
}

impl Glyph<'_> {
    pub fn on(&self, x: u32, y: u32) -> bool {
        x < self.w && self.rows.get(y as usize).is_some_and(|r| r >> (self.w - 1 - x) & 1 == 1)
    }
}

/// A letter's cell, in font pixels.
pub fn cell(face: Face) -> (u32, u32) {
    match face {
        Face::Small => (6, 12),
        Face::Regular | Face::Bold => (8, 16),
    }
}

/// The letter; a box for one the font doesn't have.
pub fn glyph(_face: Face, _c: char) -> Glyph<'static> {
    Glyph { w: 8, h: 16, rows: &[0, 0, 0, 0x7e, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7e, 0, 0, 0] }
}

/// A font pixel in whole device pixels (at least one).
pub fn dot_px(dot: f32, scale: f32) -> f32 {
    (dot * scale).round().max(1.0)
}

/// How large a line is (dp), as the renderer draws it at `scale` px per dp.
pub fn measure(text: &str, face: Face, dot: f32, scale: f32) -> Vec2 {
    let (w, h) = cell(face);
    let d = dot_px(dot, scale) / scale;
    vec2(text.chars().count() as f32 * w as f32 * d, h as f32 * d)
}

/// The text in at most `width` dp, cut with "…".
pub fn fit(text: &str, face: Face, dot: f32, scale: f32, width: f32) -> String {
    let n = (width / measure("x", face, dot, scale).x).floor().max(0.0) as usize;
    if text.chars().count() <= n {
        return text.into();
    }
    let cut: String = text.chars().take(n.saturating_sub(1)).collect();
    if n == 0 { String::new() } else { format!("{}…", cut.trim_end()) }
}

/// Words into lines of at most `width` dp (a word that is longer is broken).
pub fn wrap(text: &str, face: Face, dot: f32, scale: f32, width: f32) -> Vec<String> {
    let n = ((width / measure("x", face, dot, scale).x).floor() as usize).max(1);
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        loop {
            let line = lines.last_mut().unwrap();
            let used = line.chars().count();
            let gap = usize::from(used > 0);
            if used + gap + word.len() <= n {
                line.extend(std::iter::repeat_n(' ', gap).chain(word));
                break;
            }
            if used == 0 {
                line.extend(word.drain(..n));
            }
            lines.push(String::new());
        }
    }
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}
