//! Points, rectangles and colours. Lengths are in dp: the screen is `layout.width_dp` wide, whatever its pixels.

use std::ops::{Add, Mul, Sub};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

pub const fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2 { x, y }
}

impl Vec2 {
    pub fn len(self) -> f32 {
        self.x.hypot(self.y)
    }
}

impl Add for Vec2 {
    type Output = Vec2;
    fn add(self, o: Vec2) -> Vec2 {
        vec2(self.x + o.x, self.y + o.y)
    }
}

impl Sub for Vec2 {
    type Output = Vec2;
    fn sub(self, o: Vec2) -> Vec2 {
        vec2(self.x - o.x, self.y - o.y)
    }
}

impl Mul<f32> for Vec2 {
    type Output = Vec2;
    fn mul(self, k: f32) -> Vec2 {
        vec2(self.x * k, self.y * k)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn round(center: Vec2, d: f32) -> Rect {
        rect(center.x - d / 2.0, center.y - d / 2.0, d, d)
    }
    pub fn right(self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn center(self) -> Vec2 {
        vec2(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn contains(self, p: Vec2) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
    pub fn moved(self, d: Vec2) -> Rect {
        rect(self.x + d.x, self.y + d.y, self.w, self.h)
    }
    /// Larger by `d` on every side (smaller when negative, never below zero).
    pub fn grown(self, d: f32) -> Rect {
        let (w, h) = ((self.w + 2.0 * d).max(0.0), (self.h + 2.0 * d).max(0.0));
        rect(self.center().x - w / 2.0, self.center().y - h / 2.0, w, h)
    }
    pub fn overlaps(self, o: Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

/// sRGB as written in the theme, 0..1, alpha not multiplied in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn hex(rgba: u32) -> Color {
        Color {
            r: ((rgba >> 24) & 255) as f32 / 255.0,
            g: ((rgba >> 16) & 255) as f32 / 255.0,
            b: ((rgba >> 8) & 255) as f32 / 255.0,
            a: (rgba & 255) as f32 / 255.0,
        }
    }
    /// As [`Color::hex`] takes it.
    pub fn rgba(self) -> u32 {
        [self.r, self.g, self.b, self.a].iter().fold(0, |h, v| h << 8 | (v.clamp(0.0, 1.0) * 255.0).round() as u32)
    }
    pub fn alpha(self, a: f32) -> Color {
        Color { a: self.a * a, ..self }
    }
    pub fn mix(self, o: Color, t: f32) -> Color {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Color { r: m(self.r, o.r), g: m(self.g, o.g), b: m(self.b, o.b), a: m(self.a, o.a) }
    }
}
