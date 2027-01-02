//! What full pages are built from: cards of glass with rows in them, tiles, switches, sliders, choices, graphs, lines to
//! type in. All of it is drawn from what the page knows; what moves between two states is in the page's [`Moves`].

use std::collections::HashMap;

use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Fill, Glass, Ink, Item, Material, Next, Shape};

use super::field::Field;
use super::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, mix, round_button, scaled};
use super::layout::{Line, height, lines};
use super::page::Page;

/// between cards
pub const GAP: f32 = 14.0;
/// a card's inner margin
pub const PAD: f32 = 16.0;
pub const RADIUS: f32 = 28.0;
/// a row's height with one line, with two
const ROW: f32 = 56.0;
const ROW2: f32 = 66.0;

/// The springs of a page's switches, levels and lists, by name.
#[derive(Default)]
pub struct Moves(HashMap<String, Spring>);

impl Moves {
    /// `name` on its way to `target`; the first time it is there already.
    pub fn to(&mut self, cx: &Cx, out: &mut Out, name: &str, target: f32) -> f32 {
        if !self.0.contains_key(name) {
            self.0.insert(name.into(), Spring::at(target));
        }
        let Some(s) = self.0.get_mut(name) else { return target };
        s.target = target;
        out.spring(cx, s, cx.theme.motion.spring_time * 0.8, 0.9)
    }

    /// There at once: a finger holds it.
    pub fn set(&mut self, name: &str, value: f32) {
        self.0.insert(name.into(), Spring::at(value));
    }

    pub fn flag(&mut self, cx: &Cx, out: &mut Out, name: &str, on: bool) -> f32 {
        self.to(cx, out, name, if on { 1.0 } else { 0.0 })
    }
}

/// Text to read, not to look at: no drops, no light. Long lists and sentences.
pub fn calm(color: Color) -> Ink {
    Ink { color, glow: 0.0, wet: 0.0 }
}

fn down(ls: Vec<Line>, y: f32) -> Vec<Line> {
    ls.into_iter().map(|l| Line { pos: l.pos + vec2(0.0, y), ..l }).collect()
}

/// A paragraph at `at` (x, y, w), at most `max` lines. Returns its height.
pub fn para(cx: &Cx, out: &mut Out, at: Rect, who: &str, text: &str, color: Color, max: usize) -> f32 {
    let ls = lines(&cx.m, text, vec2(at.x, at.y), Face::Small, cx.theme.text.small_dot, at.w, max);
    out.lines("para", who, &ls, calm(color));
    ls.iter().map(|l| l.size.y).sum()
}

/// A card's or a list's heading. Returns its height.
pub fn heading(cx: &Cx, out: &mut Out, at: Rect, text: &str) -> f32 {
    let t = cx.theme;
    let l = Line::new(&cx.m, text, vec2(at.x + 6.0, at.y), Face::Bold, t.text.body_dot);
    out.line("heading", text, &l, Ink { color: t.text.normal.mix(t.text.bright, 0.5), glow: t.text.glow * 0.5, wet: 1.0 });
    l.size.y + 8.0
}

/// A body of glass as high as what `inside` draws in it (at x, y, w within its margins; returns its height).
pub fn card(cx: &Cx, out: &mut Out, at: Rect, inside: impl FnOnce(&mut Out, Rect) -> f32) -> f32 {
    let place = out.items.len();
    let h = inside(out, rect(at.x + PAD, at.y + 4.0, at.w - 2.0 * PAD, 0.0)) + 8.0;
    let g = Glass {
        shapes: vec![Shape { rect: rect(at.x, at.y, at.w, h), radius: RADIUS.min(h / 2.0), tint: CLEAR }],
        melt: 0.0,
        material: card_glass(cx),
        press: None,
        fill: None,
    };
    out.items.insert(place, Item::Glass(g));
    h
}

/// A page's cards: the sheet's glass, lighter: nothing lies below them but the background.
pub fn card_glass(cx: &Cx) -> Material {
    let g = &cx.theme.glass;
    Material { thickness: g.sheet.thickness * 0.7, bevel: 14.0, shadow: 0.35, rim: g.sheet.rim * 0.8, ..g.sheet.mix(g.asleep, 0.35) }
}

/// What stands at a row's end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tail<'a> {
    None,
    /// it opens something
    Go,
    /// a value (liquid: it changes)
    Value(&'a str),
    ValueGo(&'a str),
    /// 0 off .. 1 on: from [`Moves::flag`]
    Switch(f32),
    /// the chosen one of several
    Check(bool),
    /// at work; the row says at what
    Busy,
    Button(&'a str, Tone, &'a Act),
    /// a round button: symbol, act
    Round(&'a str, &'a Act),
}

#[derive(Debug, Clone, Copy)]
pub struct Row<'a> {
    /// "": none, and no room for one
    pub symbol: &'a str,
    pub title: &'a str,
    pub sub: &'a str,
    pub tail: Tail<'a>,
    pub act: Option<&'a Act>,
    /// the symbol's and the title's colour; None: as usual
    pub color: Option<Color>,
    /// one of many: plain text
    pub calm: bool,
    /// it can't be touched now; `sub` says why
    pub dead: bool,
    /// how many lines `sub` may have
    pub sub_lines: usize,
}

impl Default for Row<'_> {
    fn default() -> Self {
        Row { symbol: "", title: "", sub: "", tail: Tail::None, act: None, color: None, calm: false, dead: false, sub_lines: 2 }
    }
}

/// A row in a card, at x, y, w. `who` names it: the same row next time. Returns its height.
pub fn row(cx: &Cx, out: &mut Out, at: Rect, who: &str, r: &Row) -> f32 {
    let t = cx.theme;
    let left = if r.symbol.is_empty() { 2.0 } else { 38.0 };
    let value = match r.tail {
        Tail::Value(v) | Tail::ValueGo(v) => Some(Line::new(&cx.m, &fit(cx, v, at.w * 0.5), Vec2::default(), Face::Regular, t.text.body_dot)),
        _ => None,
    };
    let word = if let Tail::Button(w, ..) = r.tail { Line::new(&cx.m, w, Vec2::default(), Face::Bold, t.text.body_dot).size.x + 30.0 } else { 0.0 };
    let right = match r.tail {
        Tail::None => 0.0,
        Tail::Go | Tail::Check(_) | Tail::Busy => 26.0,
        Tail::Value(_) => value.as_ref().map_or(0.0, |v| v.size.x + 10.0),
        Tail::ValueGo(_) => value.as_ref().map_or(0.0, |v| v.size.x + 32.0),
        Tail::Switch(_) => SWITCH.x + 12.0,
        Tail::Button(..) => word + 10.0,
        Tail::Round(..) => 50.0,
    };
    let w = at.w - left - right;
    let x = at.x + left;
    let title = lines(&cx.m, r.title, vec2(x, 0.0), if r.calm { Face::Regular } else { Face::Bold }, t.text.body_dot, w, 2);
    let sub = if r.sub.is_empty() { vec![] } else { lines(&cx.m, r.sub, vec2(x, 0.0), Face::Small, t.text.small_dot, w, r.sub_lines) };
    let (a, b): (f32, f32) = (title.iter().map(|l| l.size.y).sum(), sub.iter().map(|l| l.size.y).sum());
    let tall = a + b + if sub.is_empty() { 0.0 } else { 2.0 };
    let h = (tall + 20.0).max(if sub.is_empty() { ROW } else { ROW2 });
    let body = rect(at.x, at.y, at.w, h);
    let mid = body.center().y;
    let dim = |c: Color| if r.dead { c.mix(t.text.off, 0.7) } else { c };
    if let Some(act) = r.act.filter(|_| !r.dead) {
        let p = cx.press(act).map_or(0.0, |p| p.1);
        if p > 0.0 {
            out.solid(rect(at.x - 8.0, at.y + 2.0, at.w + 16.0, h - 4.0), 18.0, t.text.bright.alpha(0.12 * p));
        }
        out.hit(rect(at.x - PAD, at.y, at.w + 2.0 * PAD, h), false, act.clone());
    }
    let color = dim(r.color.unwrap_or(if r.calm { t.text.bright } else { t.text.normal }));
    if !r.symbol.is_empty() {
        out.symbol(r.symbol, rect(at.x + 2.0, mid - 11.0, 22.0, 22.0), color, 1.0);
    }
    let y = mid - tall / 2.0;
    out.lines("card-row", who, &down(title, y), if r.calm || r.dead { calm(color) } else { cx.ink(color) });
    out.lines("card-sub", who, &down(sub, y + a + 2.0), calm(dim(t.text.dim)));
    let end = at.right();
    if let Some(v) = value {
        let back = if matches!(r.tail, Tail::ValueGo(_)) { 22.0 } else { 0.0 };
        let v = Line { pos: vec2(end - back - v.size.x, mid - v.size.y / 2.0), ..v };
        out.line("card-value", who, &v, Ink { color: dim(t.text.bright), glow: t.text.glow * 0.5, wet: 1.0 });
    }
    match r.tail {
        Tail::Go | Tail::ValueGo(_) => out.symbol("go", rect(end - 16.0, mid - 8.0, 16.0, 16.0), t.text.dim, 0.9),
        Tail::Check(true) => out.symbol("check", rect(end - 22.0, mid - 11.0, 22.0, 22.0), t.text.bright, 1.0),
        Tail::Switch(k) => switch(cx, out, vec2(end - SWITCH.x, mid - SWITCH.y / 2.0), k, r.dead),
        Tail::Busy => busy(cx, out, vec2(end - 12.0, mid)),
        Tail::Button(w, tone, act) => button(cx, out, rect(end - word, mid - 20.0, word, 40.0), "", w, tone, act.clone()),
        Tail::Round(s, act) => round_button(cx, out, rect(end - 42.0, mid - 21.0, 42.0, 42.0), s, act.clone()),
        _ => {}
    }
    h
}

/// The line between two rows of a card.
pub fn hair(cx: &Cx, out: &mut Out, at: Rect) {
    out.solid(rect(at.x, at.y - 0.5, at.w, 1.0), 0.5, cx.theme.text.bright.alpha(0.09));
}

/// Several rows in one card under a heading (may be ""). Returns the height, with the gap below it.
pub fn rows(cx: &Cx, out: &mut Out, at: Rect, title: &str, rs: &[(&str, Row)]) -> f32 {
    if rs.is_empty() {
        return 0.0;
    }
    let head = if title.is_empty() { 0.0 } else { heading(cx, out, at, title) };
    let h = card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
        let mut y = at.y;
        for (i, (who, r)) in rs.iter().enumerate() {
            if i > 0 {
                hair(cx, out, rect(at.x + if r.symbol.is_empty() { 2.0 } else { 38.0 }, y, at.w - if r.symbol.is_empty() { 2.0 } else { 38.0 }, 0.0));
            }
            y += row(cx, out, Rect { y, ..at }, who, r);
        }
        y - at.y
    });
    head + h + GAP
}

/// `text` cut to `w` in the body's size.
fn fit(cx: &Cx, text: &str, w: f32) -> String {
    mship_liquid::font::fit(&mship_liquid::font::clean(text), Face::Regular, cx.theme.text.body_dot, cx.m.scale, w)
}

pub const SWITCH: Vec2 = vec2(54.0, 32.0);

/// A drop in a trough: it swims to the other end, and the trough turns green.
pub fn switch(cx: &Cx, out: &mut Out, at: Vec2, k: f32, dead: bool) {
    let t = cx.theme;
    let r = rect(at.x, at.y, SWITCH.x, SWITCH.y);
    let on = k.clamp(0.0, 1.0);
    let well = Material { thickness: 4.0, bevel: 8.0, shadow: 0.1, rim: 0.5, gloss: 0.3, glow: t.glass.on.glow.alpha(0.25 * on), ..t.glass.off.mix(t.glass.on, on) };
    let tint = t.text.off.alpha(0.16).mix(t.text.normal.alpha(0.55), on);
    let fade = if dead { 0.4 } else { 1.0 };
    out.glass(r, r.h / 2.0, tint.alpha(tint.a * fade), well, None);
    // stretched while it swims
    let far = 1.0 - (2.0 * on - 1.0).abs();
    let d = SWITCH.y - 8.0;
    let (w, x) = (d + 8.0 * far, mix(r.x + 4.0, r.right() - 4.0 - d, on) - 4.0 * far);
    let c = t.text.off.mix(t.text.bright, on);
    let knob = Material { thickness: 8.0, bevel: 11.0, shadow: 0.35, frost: 0.0, ..t.glass.button };
    out.glass(rect(x, r.y + 4.0, w, d), d / 2.0, c.alpha(0.9 * fade), knob, None);
}

/// A trough with liquid up to `k` and a drop on its surface. Its touch is a slide ([`super::kit::Hit::drag`]).
pub fn slider(cx: &Cx, out: &mut Out, r: Rect, k: f32, act: &Act) {
    let t = cx.theme;
    let k = k.clamp(0.0, 1.0);
    let h = 26.0;
    let well = rect(r.x, r.center().y - h / 2.0, r.w, h);
    let d = 36.0;
    let x = well.x + h / 2.0 + (well.w - h) * k;
    let m = Material { thickness: 5.0, bevel: 9.0, ..t.glass.asleep };
    let fill = Fill { level: (x - well.x) / well.w, color: t.text.normal.alpha(0.6), phase: 0.0, wave: 0.0 };
    out.items.push(Item::Glass(Glass { shapes: vec![Shape { rect: well, radius: h / 2.0, tint: CLEAR }], melt: 0.0, material: m, press: None, fill: Some(fill) }));
    let p = cx.press(act).map_or(0.0, |p| p.1);
    let drop = scaled(Rect::round(vec2(x, well.center().y), d), 1.0 + 0.15 * p);
    out.glass(drop, drop.w / 2.0, t.text.bright.alpha(0.35), Material { frost: 0.05, ..t.glass.button }, None);
    out.slide(rect(r.x, r.center().y - 24.0, r.w, 48.0), rect(well.x + h / 2.0, well.y, well.w - h, well.h), act.clone());
}

/// One of a few, side by side: a drop lies under the chosen word. `k`: where it is (from [`Moves::to`] with the chosen number).
pub fn choice(cx: &Cx, out: &mut Out, r: Rect, words: &[(&str, Act)], k: f32) {
    let t = cx.theme;
    let well = Material { thickness: 4.0, bevel: 9.0, shadow: 0.1, ..t.glass.asleep };
    out.glass(r, r.h / 2.0, CLEAR, well, None);
    let n = words.len().max(1);
    let wide: Vec<f32> = words.iter().map(|(word, _)| Line::new(&cx.m, word, Vec2::default(), Face::Bold, t.text.body_dot).size.x).collect();
    // cells all alike; where two words would be closer than the space inside "5 min", each as wide as its word and the same room beside it
    let even = (r.w - 8.0) / n as f32;
    let spare = (r.w - 8.0 - wide.iter().sum::<f32>()) / n as f32;
    let crowded = wide.windows(2).any(|w| even - (w[0] + w[1]) / 2.0 < 6.5);
    let cells: Vec<f32> = wide.iter().map(|w| if crowded { w + spare } else { even }).collect();
    let left = |i: usize| r.x + 4.0 + cells.iter().take(i).sum::<f32>();
    // the drop goes from one cell to the next, taking on its width
    let from = (k.max(0.0) as usize).min(n.saturating_sub(2));
    let (to, f) = ((from + 1).min(n - 1), k - from as f32);
    let (a, b) = (cells.get(from).copied().unwrap_or(even), cells.get(to).copied().unwrap_or(even));
    let drop = rect(left(from) + (left(to) - left(from)) * f, r.y + 4.0, a + (b - a) * f, r.h - 8.0);
    out.glass(drop, drop.h / 2.0, t.text.normal.alpha(0.16), t.glass.button, None);
    for (i, (word, act)) in words.iter().enumerate() {
        let cell = rect(left(i), r.y, cells[i], r.h);
        let near = (1.0 - (k - i as f32).abs()).clamp(0.0, 1.0);
        let l = Line::new(&cx.m, word, Vec2::default(), Face::Bold, t.text.body_dot);
        let c = cell.center();
        out.line("choice", word, &Line { pos: vec2(c.x - l.size.x / 2.0, c.y - l.size.y / 2.0), ..l }, Ink { glow: t.text.glow * near, ..cx.ink(t.text.normal.mix(t.icon.symbol_on, near)) });
        let tall = r.h.max(t.layout.touch_min);
        out.hit(rect(cell.x + 0.25, c.y - tall / 2.0, cell.w - 0.5, tall), false, act.clone());
    }
}

/// How far something is, 0..1; None: nobody knows, the liquid just moves.
pub fn bar(cx: &Cx, out: &mut Out, r: Rect, k: Option<f32>, color: Color) {
    let t = cx.theme;
    let phase = (cx.now * t.motion.wave_speed as f64 % std::f64::consts::TAU) as f32;
    out.due(Next::At(cx.now + 1.0 / 30.0));
    let level = k.map_or(0.5 + 0.35 * phase.sin(), |k| k.clamp(0.0, 1.0));
    let m = Material { thickness: 4.0, bevel: 7.0, shadow: 0.1, ..t.glass.asleep };
    let fill = Fill { level, color: color.alpha(0.7), phase, wave: 1.5 };
    out.items.push(Item::Glass(Glass { shapes: vec![Shape { rect: r, radius: r.h / 2.0, tint: CLEAR }], melt: 0.0, material: m, press: None, fill: Some(fill) }));
}

/// Three drops that rise one after the other: at work.
pub fn busy(cx: &Cx, out: &mut Out, c: Vec2) {
    out.due(Next::At(cx.now + 1.0 / 30.0));
    for i in 0..3 {
        let s = ((cx.now * 5.0) as f32 - i as f32 * 0.9).sin().max(0.0);
        let d = 5.0 + 2.0 * s;
        out.solid(Rect::round(vec2(c.x + (i as f32 - 1.0) * 9.0, c.y - 3.0 * s), d), d / 2.0, cx.theme.text.bright.alpha(0.45 + 0.55 * s));
    }
}

/// The last values (0..1, the newest at the right) as a row of columns. `room`: how many would fit.
pub fn graph(cx: &Cx, out: &mut Out, r: Rect, values: impl DoubleEndedIterator<Item = f32>, room: usize, color: Color) {
    let step = r.w / room.max(1) as f32;
    let w = (step * 0.62).max(1.0);
    for (i, v) in values.rev().take(room).enumerate() {
        let h = (r.h * v.clamp(0.0, 1.0)).max(w);
        let x = r.right() - step * (i as f32 + 1.0);
        out.solid(rect(x, r.bottom() - h, w, h), w / 2.0, color.alpha(0.85 - 0.5 * i as f32 / room as f32));
    }
    out.solid(rect(r.x, r.bottom() + 2.0, r.w, 1.0), 0.5, cx.theme.text.bright.alpha(0.12));
}

/// A tile of a hub: a symbol, what it is, how it is. `level`: liquid standing in it. `lit`: on.
pub struct Tile<'a> {
    pub symbol: &'a str,
    pub title: &'a str,
    pub value: &'a str,
    pub level: Option<f32>,
    pub lit: f32,
    pub act: Act,
    /// a switch on the tile itself: how far on, and its act
    pub switch: Option<(f32, Act)>,
}

pub fn tile(cx: &Cx, out: &mut Out, r: Rect, x: &Tile) {
    let t = cx.theme;
    let r = scaled(r, cx.give(&x.act));
    let m = Material { bevel: 16.0, ..card_glass(cx).mix(t.glass.on, x.lit.clamp(0.0, 1.0) * 0.8) };
    let fill = x.level.map(|level| Fill { level: level.clamp(0.0, 1.0), color: t.text.normal.alpha(0.30), phase: 0.6, wave: t.motion.wave_height });
    out.items.push(Item::Glass(Glass { shapes: vec![Shape { rect: r, radius: RADIUS, tint: CLEAR }], melt: 0.0, material: m, press: cx.press(&x.act), fill }));
    out.hit(r, false, x.act.clone());
    let (px, w) = (r.x + PAD, r.w - 2.0 * PAD);
    let ink = t.text.dim.mix(t.text.bright, x.lit);
    out.symbol(x.symbol, rect(px, r.y + PAD, 26.0, 26.0), ink, 1.0);
    let title = lines(&cx.m, x.title, vec2(px, 0.0), Face::Bold, t.text.body_dot, w, 1);
    let value = lines(&cx.m, x.value, vec2(px, 0.0), Face::Small, t.text.small_dot, w, 2);
    let low: f32 = value.iter().map(|l| l.size.y).sum();
    let y = r.bottom() - PAD + 2.0 - low;
    out.lines("tile-value", x.title, &down(value, y), Ink { color: ink, glow: 0.0, wet: 0.6 });
    out.lines("tile", x.title, &down(title, y - 2.0 - height(&cx.m, Face::Bold, t.text.body_dot)), cx.ink(t.text.normal.mix(t.text.bright, x.lit)));
    if let Some((k, act)) = &x.switch {
        let at = vec2(r.right() - 12.0 - SWITCH.x, r.y + 12.0);
        switch(cx, out, at, *k, false);
        out.hit(rect(at.x - 6.0, at.y - 8.0, SWITCH.x + 12.0, 48.0), false, act.clone());
    }
}

/// The value a page is about, large and liquid, a quieter line below it. Returns its height.
pub fn hero(cx: &Cx, out: &mut Out, at: Rect, who: &str, value: &str, sub: &str) -> f32 {
    let t = cx.theme;
    let dot = t.text.title_dot * 0.9;
    let v = lines(&cx.m, value, vec2(at.x, at.y), Face::Bold, dot, at.w, 1);
    out.lines("hero", who, &v, cx.ink(t.text.bright));
    let y = at.y + v.iter().map(|l| l.size.y).sum::<f32>();
    let s = lines(&cx.m, sub, vec2(at.x, y), Face::Regular, t.text.body_dot, at.w, 2);
    out.lines("hero-sub", who, &s, Ink { color: t.text.dim, glow: 0.0, wet: 0.6 });
    y - at.y + s.iter().map(|l| l.size.y).sum::<f32>()
}

/// A line to type in, in its glass. `symbol` may be "". Returns its height.
#[allow(clippy::too_many_arguments)]
pub fn entry(cx: &Cx, out: &mut Out, at: Rect, symbol: &str, f: &Field, name: &str, hint: &str, focused: bool, act: Act) -> f32 {
    let t = cx.theme;
    let r = rect(at.x, at.y, at.w, 54.0);
    let m = Material { thickness: 6.0, bevel: 12.0, glow: t.glass.button.glow.alpha(if focused { 0.3 } else { 0.0 }), ..t.glass.asleep };
    out.glass(r, r.h / 2.0, CLEAR, m, cx.press(&act));
    let left = if symbol.is_empty() { 20.0 } else { 48.0 };
    if !symbol.is_empty() {
        out.symbol(symbol, rect(r.x + 18.0, r.center().y - 10.0, 20.0, 20.0), t.text.dim, 1.0);
    }
    f.draw(cx, out, rect(r.x + left, r.y, r.w - left - 18.0, r.h), name, hint, focused, act);
    r.h
}

/// What a question shows, wherever it is asked.
pub struct Asked<'a> {
    pub symbol: &'a str,
    pub title: &'a str,
    pub text: &'a str,
    /// one more line; "": room for it
    pub more: Option<&'a str>,
    pub verb: &'a str,
    /// Danger: it takes something away for good
    pub tone: Tone,
    /// it has to be held
    pub hold: bool,
    pub yes: Act,
    pub no: Act,
}

/// Draws it; returns its height. The button that means it is never under the finger that asked: of the two it is the one on
/// the other side, and one to hold stands higher, Cancel below it.
pub fn question(cx: &Cx, out: &mut Out, at: Rect, q: &Asked) -> f32 {
    let t = cx.theme;
    let mid = |ls: Vec<Line>| ls.into_iter().map(|l| Line { pos: vec2(at.center().x - l.size.x / 2.0, l.pos.y), ..l }).collect::<Vec<_>>();
    let tall = |ls: &[Line]| ls.iter().map(|l| l.size.y).sum::<f32>();
    let color = if q.tone == Tone::Danger { t.text.error } else { t.text.bright };
    let mut y = at.y + 4.0;
    out.solid(rect(at.center().x - 32.0, y, 64.0, 64.0), 20.0, color.alpha(0.12));
    out.symbol(q.symbol, rect(at.center().x - 16.0, y + 16.0, 32.0, 32.0), color, 1.0);
    y += 64.0 + 16.0;
    let title = mid(lines(&cx.m, q.title, vec2(0.0, y), Face::Bold, t.text.name_dot, at.w - 16.0, 6));
    y += tall(&title) + 12.0;
    out.lines("question", "title", &title, cx.ink(t.text.bright));
    let text = mid(lines(&cx.m, q.text, vec2(0.0, y), Face::Regular, t.text.body_dot, at.w - 16.0, 8));
    y += tall(&text) + if text.is_empty() { 12.0 } else { 24.0 };
    out.lines("question", "text", &text, calm(t.text.dim));
    if let Some(more) = q.more {
        let ls = mid(lines(&cx.m, more, vec2(0.0, y - 8.0), Face::Bold, t.text.body_dot, at.w - 16.0, 2));
        y += if more.is_empty() { height(&cx.m, Face::Bold, t.text.body_dot) } else { tall(&ls) } + 16.0;
        out.lines("question", "more", &ls, cx.ink(t.text.normal));
    }
    let h = 56.0;
    if q.hold {
        let word = mid(lines(&cx.m, &format!("Hold to {}", q.verb.to_lowercase()), vec2(0.0, y), Face::Regular, t.text.body_dot, at.w - 16.0, 1));
        y += tall(&word) + 8.0;
        out.lines("question", "hold", &word, calm(t.text.bright));
        held_button(cx, out, rect(at.x, y, at.w, h), q.symbol, q.verb, &q.yes);
        y += h + 24.0;
        button(cx, out, rect(at.x, y, at.w, h), "", "Cancel", Tone::Plain, q.no.clone());
        return y + h + 4.0 - at.y;
    }
    let w = (at.w - 12.0) / 2.0;
    let (left, right) = (rect(at.x, y, w, h), rect(at.x + w + 12.0, y, w, h));
    let (no, yes) = if cx.touch.at.x > at.center().x { (right, left) } else { (left, right) };
    button(cx, out, no, "", "Cancel", Tone::Plain, q.no.clone());
    out.sure(&q.yes);
    button(cx, out, yes, "", q.verb, q.tone, q.yes.clone());
    y + h + 4.0 - at.y
}

/// It fills while the finger stays on it.
fn held_button(cx: &Cx, out: &mut Out, r: Rect, symbol: &str, word: &str, act: &Act) {
    let t = cx.theme;
    let level = cx.touch.held;
    let full = (level > 0.0).then(|| Fill {
        level: level * 1.1,
        color: t.text.error.alpha(0.75),
        phase: (cx.now * t.motion.wave_speed as f64 % std::f64::consts::TAU) as f32,
        wave: t.motion.wave_height,
    });
    out.items.push(Item::Glass(Glass {
        shapes: vec![Shape { rect: r, radius: r.h / 2.0, tint: CLEAR }],
        melt: 0.0,
        material: t.glass.danger,
        press: cx.press(act),
        fill: full,
    }));
    let l = Line::new(&cx.m, word, vec2(0.0, 0.0), Face::Bold, t.text.body_dot);
    let x = r.center().x - (l.size.x + 28.0) / 2.0;
    out.symbol(symbol, rect(x, r.center().y - 10.0, 20.0, 20.0), t.text.danger, 1.0);
    let l = Line { pos: vec2(x + 28.0, r.center().y - l.size.y / 2.0), ..l };
    out.line("button", &format!("{act:?}"), &l, cx.ink(t.text.danger));
    out.hold(act);
    out.hit(r, false, act.clone());
}

/// A question over a page: what it is about, what happens, and a button that says it ("Forget", never "OK"). Agreed to, the
/// page below gets `act` as if it were touched there. `fx.sheet(Question { .. })`.
pub struct Question {
    pub symbol: &'static str,
    pub title: String,
    pub text: String,
    pub verb: &'static str,
    /// Danger: it takes something away for good
    pub tone: Tone,
    pub act: Act,
}

impl Page for Question {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let q = Asked {
            symbol: self.symbol,
            title: &self.title,
            text: &self.text,
            more: None,
            verb: self.verb,
            tone: self.tone,
            hold: false,
            yes: Act::Page("yes"),
            no: Act::Page("no"),
        };
        question(cx, out, at, &q)
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == Act::Page("yes") {
            fx.down(self.act.clone());
        }
        fx.close |= matches!(a, Act::Page(_));
    }
}
