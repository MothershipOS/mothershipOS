//! Liquid text. Each font pixel is a drop. What a line looks like (how much of a pixel the liquid covers, its light, where its
//! surface leans) is a texture that is made once per change; colour and light are put on when it is drawn. While a text
//! changes, that texture is made anew each frame, from drops that only the vertex shader moves.

use std::collections::HashMap;

use skia_safe::mesh::{IndexBuffer, Mode, VertexBuffer};
use skia_safe::{BlendMode, Canvas, Image, Mesh, Paint, Rect, Surface};

use super::fx::{DROP_STRIDE, Shaders, Uniforms};
use super::steps::{copy, linear};
use super::{Again, Gpu};
use crate::font;
use crate::geom::{Vec2, vec2};
use crate::scene::{Face, Text};
use crate::theme::{Liquid, Theme};

/// how far a drop's light reaches, in font pixels
const LIGHT: f32 = 6.0;
/// how far a drop's spline reaches, in font pixels
const REACH: f32 = 2.0;
/// how much of a drop lies between two that touch only at a corner: without it a diagonal is thinner than a straight stroke
const BRIDGE: f32 = 0.3;
/// the light is made at this part of the resolution
const LIGHT_DIV: i32 = 4;
/// drops in one line: more would not fit one draw with 16 bit indices
const MOST_DROPS: usize = 16000;
/// lines that become a texture of their own in one frame: each is a pass
const MOST_BAKED: usize = 8;
/// lines remembered, so that one that comes back doesn't appear anew
const MOST_LINES: usize = 1024;
/// bytes of lines' textures kept
const MOST_BYTES: usize = 64 << 20;
const MOST_HIGH: i32 = 4096;
const MOST_WIDE: i32 = 4096;

/// A drop's way: from, to, how much of it there is at both ends (0: it comes or goes), when it leaves (0..1), how far to the side it goes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drop {
    from: Vec2,
    to: Vec2,
    grow: (f32, f32),
    /// how much of a drop it is, there and there: a whole one or a [`BRIDGE`]
    much: (f32, f32),
    delay: f32,
    aside: f32,
}

/// where a drop is, how much of one it is
type Dot = (Vec2, f32);

struct Line {
    /// as the scene has it, and as much of it as fits a texture
    whole: String,
    text: String,
    face: Face,
    /// a font pixel in px
    dot: i32,
    /// its box in font pixels
    cells: (i32, i32),
    /// Some while it flows: since when, for how long
    flow: Option<(f64, f32)>,
    drops: Vec<Drop>,
    mesh: Option<(VertexBuffer, usize)>,
    made: Option<Made>,
    /// its own texture, or this frame's place in the shared one
    own: bool,
    used: u64,
}

#[derive(Clone)]
struct Made {
    image: Image,
    at: (i32, i32),
}

/// What [`Lines::get`] says: the texture, where the line starts in it, and how large the line is around its start (px).
pub struct Drawn {
    pub image: Image,
    pub at: (i32, i32),
    pub margin: i32,
    pub size: (i32, i32),
}

#[derive(Default)]
pub struct Lines {
    lines: HashMap<u64, Line>,
    quads: Option<IndexBuffer>,
    field: Option<Surface>,
    light: Option<Surface>,
    shared: Option<Surface>,
    /// when the surfaces above were last needed
    idle_since: u64,
    liquid: Option<Liquid>,
}

fn margin(dot: i32) -> i32 {
    // whole pixels of the light's texture, or it would be shifted against the letters
    ((LIGHT + 1.0) * dot as f32 / LIGHT_DIV as f32).ceil() as i32 * LIGHT_DIV
}

/// The level of the surface, so that a stroke of one font pixel is twice `drop` wide (the splines are drop_fs.sksl's).
fn level(l: &Liquid) -> f32 {
    let d = l.drop.clamp(0.3, 0.9);
    let one = 1.0 - d;
    let two = if d < 0.5 { 0.75 - d * d } else { 0.5 * (1.5 - d).powi(2) };
    let three = (4.0 - 6.0 * d * d + 3.0 * d * d * d) / 6.0;
    let m = l.melt.clamp(0.0, 1.5);
    if m < 1.0 { one + (two - one) * m } else { two + (three - two) * (m - 1.0) }
}

/// Where a drop is at `time` (0..1), as drop_vs.sksl has it.
fn place(d: &Drop, time: f32, l: &Liquid) -> (Dot, f32) {
    let spread = l.flow_spread.clamp(0.0, 0.9);
    let t = ((time - d.delay * spread) / (1.0 - spread)).clamp(0.0, 1.0);
    let s = t * t * (3.0 - 2.0 * t);
    let way = 1.0 - (1.0 - s) * (-3.5 * t).exp() * (t * 9.0 * l.flow_bounce).cos();
    let mid = 4.0 * t * (1.0 - t);
    let dir = d.to - d.from;
    let at = d.from + dir * way + vec2(-dir.y, dir.x) * (mid * d.aside);
    ((at, d.much.0 + (d.much.1 - d.much.0) * s), d.grow.0 + (d.grow.1 - d.grow.0) * if d.grow.1 < d.grow.0 { (s * 1.5).min(1.0) } else { s })
}

fn hash(p: Vec2) -> f32 {
    let v = (p.x * 12.9898 + p.y * 78.233).sin() * 43758.547;
    v - v.floor()
}

/// The line's size in font pixels.
fn cells(text: &str, face: Face) -> (i32, i32) {
    (font::place(text, face).1.max(1), font::cell(face).1 as i32)
}

/// The text's drops, where and how much: one in each font pixel, and a part of one between two that touch at a corner.
fn dots(text: &str, face: Face) -> Vec<Dot> {
    let mut v = vec![];
    for (c, left) in font::place(text, face).0.into_iter().filter(|(c, _)| *c != ' ') {
        let g = font::glyph(face, c);
        let left = left as f32;
        for y in 0..g.h {
            for x in (0..g.w).filter(|&x| g.on(x, y)) {
                let at = vec2(left + x as f32 + 0.5, y as f32 + 0.5);
                v.push((at, 1.0));
                if g.on(x + 1, y + 1) && !g.on(x + 1, y) && !g.on(x, y + 1) {
                    v.push((at + vec2(0.5, 0.5), BRIDGE));
                }
                if x > 0 && g.on(x - 1, y + 1) && !g.on(x - 1, y) && !g.on(x, y + 1) {
                    v.push((at + vec2(-0.5, 0.5), BRIDGE));
                }
            }
        }
    }
    v.truncate(MOST_DROPS);
    v
}

fn still((at, much): Dot) -> Drop {
    Drop { from: at, to: at, grow: (1.0, 1.0), much: (much, much), delay: 0.0, aside: 0.0 }
}

/// The way from what is there to the new letters: who is already right stays, the others take short ways; what is too
/// much joins a drop near it, what is missing splits off from one.
fn ways(old: &[(Dot, f32)], new: &[Dot]) -> Vec<Drop> {
    let key = |p: Vec2| ((p.x * 2.0).round() as i32, (p.y * 2.0).round() as i32);
    let there: HashMap<_, _> = old.iter().enumerate().filter(|(_, (d, s))| *s > 0.95 && on_grid(d.0)).map(|(i, (d, _))| (key(d.0), i)).collect();
    let (mut from_done, mut to_done) = (vec![false; old.len()], vec![false; new.len()]);
    let mut v = Vec::with_capacity(new.len() + 16);
    for (i, &n) in new.iter().enumerate() {
        if let Some(&o) = there.get(&key(n.0)) {
            (from_done[o], to_done[i]) = (true, true);
            v.push(Drop { much: (old[o].0.1, n.1), ..still(n) });
        }
    }
    let mut by_x: Vec<usize> = (0..new.len()).filter(|&i| !to_done[i]).collect();
    by_x.sort_by(|&a, &b| new[a].0.x.total_cmp(&new[b].0.x));
    const NEAR: f32 = 9.0;
    let mut pairs = vec![];
    for (o, &((p, _), _)) in old.iter().enumerate().filter(|(o, _)| !from_done[*o]) {
        let first = by_x.partition_point(|&i| new[i].0.x < p.x - NEAR);
        for &i in by_x[first..].iter().take_while(|&&i| new[i].0.x <= p.x + NEAR) {
            let d = new[i].0 - p;
            pairs.push((d.x * d.x + d.y * d.y, o as u32, i as u32));
        }
    }
    pairs.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let go = |from: Dot, to: Dot, grow| Drop { from: from.0, to: to.0, grow, much: (from.1, to.1), delay: 0.0, aside: (hash(to.0) - 0.5) * 0.3 };
    for (_, o, i) in pairs {
        let (o, i) = (o as usize, i as usize);
        if !from_done[o] && !to_done[i] {
            (from_done[o], to_done[i]) = (true, true);
            v.push(go(old[o].0, new[i], (old[o].1, 1.0)));
        }
    }
    let nearest = |p: Vec2, all: &mut dyn Iterator<Item = Vec2>| all.min_by(|a, b| (*a - p).len().total_cmp(&(*b - p).len())).filter(|n| (*n - p).len() < 12.0);
    for (_, &((p, much), s)) in old.iter().enumerate().filter(|(o, _)| !from_done[*o]) {
        // towards the nearest, not all the way: many on one spot would be a lump
        let to = nearest(p, &mut new.iter().map(|n| n.0)).map_or(p + vec2(0.0, 1.0), |n| p + (n - p) * (3.5 / (n - p).len().max(0.1)).min(1.0));
        v.push(go((p, much), (to, much), (s, 0.0)));
    }
    for (_, &n) in new.iter().enumerate().filter(|(i, _)| !to_done[*i]) {
        // nothing near: it condenses out of the air
        let from = nearest(n.0, &mut old.iter().map(|o| o.0.0)).unwrap_or(n.0 + vec2(hash(n.0) - 0.5, hash(n.0 + vec2(3.0, 1.0)) - 0.2) * 1.6);
        v.push(go((from, n.1), n, (0.0, 1.0)));
    }
    // they leave from left to right, a little mixed: neighbours stay together
    let moving = || v.iter().filter(|d| d.from != d.to);
    let (a, b) = moving().fold((f32::MAX, f32::MIN), |(a, b), d| (a.min(d.to.x), b.max(d.to.x)));
    for d in v.iter_mut().filter(|d| d.from != d.to) {
        d.delay = (d.to.x - a) / (b - a).max(8.0) * 0.94 + hash(d.to) * 0.06;
    }
    v
}

/// On the grid, not on its way somewhere.
fn on_grid(p: Vec2) -> bool {
    ((p.x * 2.0).round() - p.x * 2.0).abs() < 0.02 && ((p.y * 2.0).round() - p.y * 2.0).abs() < 0.02
}

impl Lines {
    /// The line is on the screen in this frame: take over what changed. Its key for [`Lines::get`].
    pub fn update(&mut self, t: &Text, dot: i32, now: f64, theme: &Theme, frame: u64) -> u64 {
        let mut key = t.id;
        // two lines of one id would flow into each other for ever
        while self.lines.get(&key).is_some_and(|l| l.used == frame) {
            key = key.wrapping_mul(31).wrapping_add(7);
        }
        // in nearly every frame nothing is new
        if let Some(line) = self.lines.get_mut(&key).filter(|l| l.whole == t.text && l.face == t.face && l.dot == dot) {
            line.used = frame;
            return key;
        }
        let l = &theme.liquid;
        // a line is one texture: what no screen shows of it is left out
        let most = MOST_WIDE / dot - 2 * (LIGHT as i32 + 2);
        let end = font::place(&t.text, t.face).0.iter().position(|(_, x)| *x > most);
        let text: String = end.map_or_else(|| t.text.clone(), |n| t.text.chars().take(n.saturating_sub(1)).collect());
        let fresh = |drops: Vec<Drop>, flow| Line {
            whole: t.text.clone(),
            text: text.clone(),
            face: t.face,
            dot,
            cells: cells(&text, t.face),
            flow,
            drops,
            mesh: None,
            made: None,
            own: false,
            used: frame,
        };
        match self.lines.get_mut(&key) {
            None => {
                let drops = ways(&[], &dots(&text, t.face));
                self.lines.insert(key, fresh(drops, Some((now, (l.flow_time * 0.6).max(0.01)))));
            }
            Some(line) if line.face != t.face || line.dot != dot => {
                *line = fresh(dots(&text, t.face).into_iter().map(still).collect(), None);
            }
            Some(line) if line.text != text => {
                let old: Vec<(Dot, f32)> = match line.flow {
                    Some((since, time)) => {
                        let at = ((now - since) as f32 / time).clamp(0.0, 1.0);
                        line.drops.iter().map(|d| place(d, at, l)).filter(|d| d.1 > 0.02).collect()
                    }
                    None => dots(&line.text, line.face).into_iter().map(|p| (p, 1.0)).collect(),
                };
                let drops = ways(&old, &dots(&text, t.face));
                let wide = line.cells.0.max(cells(&text, t.face).0);
                *line = fresh(drops, Some((now, l.flow_time.max(0.01))));
                line.cells.0 = wide;
            }
            Some(line) => (line.whole, line.used) = (t.text.clone(), frame),
        }
        key
    }

    /// Make the textures of `keys` that are missing or flow. What needs another frame.
    pub fn prepare(&mut self, gpu: &mut Gpu, sh: &Shaders, theme: &Theme, keys: &[u64], now: f64, frame: u64) -> Result<Vec<Again>, String> {
        if self.liquid.as_ref() != Some(&theme.liquid) {
            self.liquid = Some(theme.liquid);
            self.lines.values_mut().for_each(|l| l.made = None);
        }
        let mut live = vec![];
        let mut again = vec![];
        let mut baked = 0;
        for &k in keys {
            let Some(line) = self.lines.get_mut(&k) else { continue };
            if let Some((since, time)) = line.flow {
                if now - since < time as f64 {
                    again.push(Again::Flows(k));
                } else {
                    line.flow = None;
                    line.mesh = None;
                    line.made = None;
                    line.drops.clear();
                    line.cells = cells(&line.text, line.face);
                }
            }
            if line.made.is_some() && line.own {
                continue;
            }
            line.own = line.flow.is_none() && baked < MOST_BAKED;
            if line.own {
                baked += 1;
            } else if line.flow.is_none() {
                // its turn is in the next frame
                again.push(Again::Waits(k));
            }
            live.push(k);
        }
        if live.is_empty() {
            if frame > self.idle_since + 120 {
                (self.field, self.light, self.shared) = (None, None, None);
            }
            self.tidy(frame);
            return Ok(again);
        }
        self.idle_since = frame;
        // places in the shared textures, in rows
        let wide = live.iter().filter_map(|k| self.lines.get(k)).map(|l| l.cells.0 * l.dot + 2 * margin(l.dot)).max().unwrap_or(1).max(1024).min(gpu.most());
        let mut todo = live.as_slice();
        while !todo.is_empty() {
            let (mut x, mut y, mut row) = (0, 0, 0);
            let mut places = vec![];
            for &k in todo {
                let l = &self.lines[&k];
                let size = (l.cells.0 * l.dot + 2 * margin(l.dot), l.cells.1 * l.dot + 2 * margin(l.dot));
                let size = ((size.0 + 3) / 4 * 4, (size.1 + 3) / 4 * 4);
                if x + size.0 > wide {
                    (x, y, row) = (0, y + row, 0);
                }
                if y + size.1 > MOST_HIGH && !places.is_empty() {
                    break;
                }
                places.push((k, (x, y), size));
                x += size.0;
                row = row.max(size.1);
            }
            // what doesn't fit at once gets textures of its own, or the next round would paint over this one
            let several = places.len() < todo.len() || todo.len() < live.len();
            todo = &todo[places.len()..];
            self.round(gpu, sh, theme, &places, (wide, y + row), several, now)?;
        }
        self.tidy(frame);
        Ok(again)
    }

    #[allow(clippy::too_many_arguments)]
    fn round(&mut self, gpu: &mut Gpu, sh: &Shaders, theme: &Theme, places: &[(u64, (i32, i32), (i32, i32))], size: (i32, i32), own: bool, now: f64) -> Result<(), String> {
        let l = &theme.liquid;
        let level = level(l);
        let light_size = (size.0 / LIGHT_DIV, size.1 / LIGHT_DIV);
        // sums over 1 don't fit a target of 8 bits
        let amount = [0.5, 0.5];
        let glow = 1.0 / (std::f32::consts::PI * LIGHT * LIGHT);
        let glow = [0.9 * 3.0 * glow, 0.9 * 10.0 * glow];
        let quads = self.quads(gpu)?;
        let mut meshes = vec![];
        for &(k, at, _) in places {
            let line = self.lines.get_mut(&k).ok_or("text: line lost")?;
            if line.mesh.is_none() {
                if line.drops.is_empty() {
                    line.drops = dots(&line.text, line.face).into_iter().map(still).collect();
                }
                line.mesh = Some(vertices(gpu, &line.drops)?);
            }
            let Some((buffer, n)) = line.mesh.clone().filter(|m| m.1 > 0) else { continue };
            let time = line.flow.map_or(1.0, |(since, time)| ((now - since) as f32 / time).clamp(0.0, 1.0));
            let m = margin(line.dot);
            let mesh = |div: f32, reach_: f32, light: f32, amount: [f32; 2]| {
                let mut u = Uniforms::default();
                u.put(&[(at.0 + m) as f32 / div, (at.1 + m) as f32 / div, line.dot as f32 / div, reach_]);
                u.put(&[time, l.flow_spread.clamp(0.0, 0.9), l.flow_bounce, l.flow_swell]);
                u.put(&[l.melt.clamp(0.0, 1.5), light, LIGHT]).put(&amount);
                let bounds = Rect::from_wh(size.0 as f32 / div, size.1 as f32 / div);
                Mesh::make_indexed(&sh.drops, Mode::Triangles, &buffer, n * 4, 0, &quads, n * 6, 0, u.data(), &[], bounds).map_err(|e| format!("text: {e}"))
            };
            meshes.push((mesh(1.0, REACH, 0.0, amount)?, mesh(LIGHT_DIV as f32, LIGHT, 1.0, glow)?));
        }
        let mut add = Paint::default();
        // a colour over what is there with an alpha of 0 is a sum. Skia's own `Plus` reads the target in the shader when that
        // holds floats, once for all drops of a line
        add.set_blend_mode(BlendMode::SrcOver).set_anti_alias(false);
        let fields = gpu.field;
        let field = gpu.scratch("text field", &mut self.field, size, fields, |c| meshes.iter().for_each(|m| draw(c, &m.0, &add)))?;
        let light = gpu.scratch("text light", &mut self.light, light_size, fields, |c| meshes.iter().for_each(|m| draw(c, &m.1, &add)))?;
        let paint = |from: (i32, i32), to: (i32, i32), dot: i32| {
            let d = (from.0 - to.0, from.1 - to.1);
            let k = 1.0 / LIGHT_DIV as f32;
            let mut u = Uniforms::default();
            u.put(&[d.0 as f32, d.1 as f32, d.0 as f32 * k, d.1 as f32 * k, k, 1.0 / amount[0], 1.0 / amount[1], level, l.edge.max(0.3), dot as f32]);
            let kids = [&field, &light].map(|i| i.to_shader(None, linear(), None).map(Into::into));
            let [Some(a), Some(b)] = kids else { return Err("text: no shader".to_string()) };
            Ok(copy(sh.surface.shader(&u, &[a, b])?))
        };
        let plain = gpu.plain;
        let mut rest = vec![];
        for &(k, at, sz) in places {
            let line = self.lines.get_mut(&k).ok_or("text: line lost")?;
            if line.own || own {
                let p = paint(at, (0, 0), line.dot)?;
                let image = gpu.pass("text", sz, plain, |c| {
                    c.draw_rect(Rect::from_wh(sz.0 as f32, sz.1 as f32), &p);
                    Ok(())
                })?;
                line.made = Some(Made { image, at: (0, 0) });
                if line.own {
                    (line.mesh, line.drops) = (None, vec![]);
                }
            } else {
                rest.push((Rect::from_xywh(at.0 as f32, at.1 as f32, sz.0 as f32, sz.1 as f32), paint((0, 0), (0, 0), line.dot)?));
            }
        }
        if !rest.is_empty() {
            let image = gpu.scratch("text", &mut self.shared, size, plain, |c| rest.iter().for_each(|(r, p)| _ = c.draw_rect(r, p)))?;
            for &(k, at, _) in places {
                if let Some(line) = self.lines.get_mut(&k).filter(|l| !l.own && !own) {
                    line.made = Some(Made { image: image.clone(), at });
                }
            }
        }
        Ok(())
    }

    /// Whether the line looks different in each frame now.
    pub fn flows(&self, key: u64) -> bool {
        self.lines.get(&key).is_some_and(|l| l.flow.is_some())
    }

    pub fn get(&self, key: u64) -> Option<Drawn> {
        let l = self.lines.get(&key)?;
        let m = l.made.as_ref()?;
        let margin = margin(l.dot);
        Some(Drawn { image: m.image.clone(), at: m.at, margin, size: (l.cells.0 * l.dot, l.cells.1 * l.dot) })
    }

    /// After the frame: what lies in the shared texture is gone.
    pub fn forget_shared(&mut self) {
        self.lines.values_mut().filter(|l| !l.own).for_each(|l| l.made = None);
    }

    fn quads(&mut self, gpu: &mut Gpu) -> Result<IndexBuffer, String> {
        if self.quads.is_none() {
            let v: Vec<u8> = (0..MOST_DROPS).flat_map(|i| [0, 1, 2, 2, 1, 3].map(|k| (i * 4 + k) as u16)).flat_map(u16::to_ne_bytes).collect();
            self.quads = skia_safe::gpu::meshes::make_index_buffer(&mut gpu.skia, &v);
        }
        self.quads.clone().ok_or_else(|| "text: no index buffer".into())
    }

    fn tidy(&mut self, frame: u64) {
        let bytes = |l: &Line| if l.own && let Some(m) = &l.made { (m.image.width() * m.image.height() * 4) as usize } else { 0 };
        let mut sum: usize = self.lines.values().map(bytes).sum();
        if sum < MOST_BYTES && self.lines.len() < MOST_LINES {
            return;
        }
        let mut old: Vec<(u64, u64)> = self.lines.iter().filter(|(_, l)| l.used < frame).map(|(k, l)| (l.used, *k)).collect();
        old.sort_unstable();
        for (_, k) in old {
            if sum < MOST_BYTES * 3 / 4 && self.lines.len() < MOST_LINES * 3 / 4 {
                break;
            }
            sum -= self.lines.get(&k).map_or(0, bytes);
            if self.lines.len() >= MOST_LINES * 3 / 4 {
                self.lines.remove(&k);
            } else if let Some(l) = self.lines.get_mut(&k) {
                l.made = None;
            }
        }
    }
}

fn draw(c: &Canvas, m: &Mesh, p: &Paint) {
    c.draw_mesh(m, skia_safe::Blender::mode(BlendMode::Dst), p);
}

fn vertices(gpu: &mut Gpu, drops: &[Drop]) -> Result<(VertexBuffer, usize), String> {
    let n = drops.len().min(MOST_DROPS);
    let mut v: Vec<u8> = Vec::with_capacity(n.max(1) * 4 * DROP_STRIDE);
    for d in &drops[..n] {
        for c in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0f32)] {
            let f = [d.from.x, d.from.y, d.to.x, d.to.y, d.grow.0, d.grow.1, d.delay, d.aside, c.0, c.1, d.much.0, d.much.1];
            v.extend(f.iter().flat_map(|f| f.to_ne_bytes()));
        }
    }
    v.resize(v.len().max(DROP_STRIDE), 0);
    let b = skia_safe::gpu::meshes::make_vertex_buffer(&mut gpu.skia, &v).ok_or("text: no vertex buffer")?;
    Ok((b, n))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn unchanged_letters_stay_and_every_new_pixel_is_reached() {
        let (a, b) = (dots("Ubuntu 26", Face::Regular), dots("Ubuntu 27", Face::Regular));
        let key = |p: Vec2| ((p.x * 2.0) as i32, (p.y * 2.0) as i32);
        let w = ways(&a.iter().map(|&d| (d, 1.0)).collect::<Vec<_>>(), &b);
        assert!(w.iter().filter(|d| d.grow.1 == 1.0 && d.to.x < cells("Ubuntu 2", Face::Regular).0 as f32).all(|d| d.from == d.to), "a letter that stays moves");
        let ends: HashSet<_> = w.iter().filter(|d| d.grow.1 == 1.0).map(|d| key(d.to)).collect();
        
        assert_eq!(ends, b.iter().map(|d| key(d.0)).collect());
        assert_eq!(w.iter().filter(|d| d.grow.1 == 1.0).count(), b.len());
        assert!(w.iter().all(|d| (d.to - d.from).len() < 12.0));
    }

    #[test]
    fn a_way_starts_and_ends_exactly() {
        let l = Theme::default().liquid;
        let d = Drop { from: vec2(1.5, 2.5), to: vec2(7.5, 4.5), grow: (0.0, 1.0), much: (1.0, 1.0), delay: 0.7, aside: 0.1 };
        assert_eq!(place(&d, 0.0, &l), ((d.from, 1.0), 0.0));
        let ((p, _), s) = place(&d, 1.0, &l);
        assert!((p - d.to).len() < 1e-4 && s == 1.0, "{p:?}");
    }
}
