//! Curves through measured values. What is known of a [`Series`] is a row of texels, made again when something new was measured;
//! the shader (graph.sksl) draws line and body in one draw, and gliding is one number that changes.

use std::sync::{Arc, Weak};

use skia_safe::{FilterMode, Image, MipmapMode, SamplingOptions, TileMode};

use super::Gpu;
use super::fx::{Fx, Uniforms};
use super::grid::upload;
use crate::geom::{Rect, rect};
use crate::scene::Graph;
use crate::series::Series;

/// how long the scale takes for most of its way to another `top` (s)
const SCALE_TIME: f64 = 0.15;
/// more of a series than this isn't drawn
const MOST: usize = 4096;

#[derive(Default)]
pub struct Graphs {
    rows: Vec<Row>,
    scales: Vec<Scale>,
}

/// What is known of a series.
struct Row {
    of: Weak<Series>,
    /// the slot of its last texel
    newest: u32,
    /// the last slot in which something was measured; 0: none
    last: u32,
    texels: Image,
    /// the value of a texel that is full
    full: f32,
    used: u64,
}

/// What the upper edge means while it is on its way to [`Graph::top`].
struct Scale {
    of: Weak<Series>,
    top: f32,
    at: f64,
    used: u64,
}

/// A graph in this frame.
pub struct Drawn {
    texels: Image,
    /// how far the newest slot is from the right edge, and how many slots there are between the edges
    shift: f32,
    room: f32,
    /// a full texel's part of the height
    full: f32,
    /// it looks different in the next frame
    pub glides: bool,
}

impl Graphs {
    /// Before the pass that draws it begins. None: nothing was measured yet.
    pub fn prepare(&mut self, gpu: &mut Gpu, g: &Graph, now: f64, frame: u64) -> Result<Option<Drawn>, String> {
        self.rows.retain(|r| r.used + 2 > frame);
        self.scales.retain(|s| s.used + 2 > frame);
        // asked for first: a value that comes meanwhile is there in the next frame
        let newest = g.series.newest().0;
        if newest == 0 {
            return Ok(None);
        }
        let same = |w: &Weak<Series>| std::ptr::eq(w.as_ptr(), Arc::as_ptr(&g.series));
        let at = match self.rows.iter().position(|r| same(&r.of)) {
            Some(i) if self.rows[i].newest == newest => i,
            old => {
                let new = row(gpu, &g.series, newest)?;
                old.into_iter().for_each(|i| _ = self.rows.swap_remove(i));
                self.rows.push(new);
                self.rows.len() - 1
            }
        };
        let row = &mut self.rows[at];
        row.used = frame;

        let want = if g.top > 0.0 { g.top } else { f32::MIN_POSITIVE };
        // a series may be in two graphs, each with its own scale: they come in the same order in each frame
        let top = match self.scales.iter_mut().find(|s| same(&s.of) && s.used < frame) {
            Some(s) => {
                s.top += (want - s.top) * (1.0 - (-(now - s.at).max(0.0) / SCALE_TIME).exp()) as f32;
                if (s.top - want).abs() < want * 0.002 {
                    s.top = want;
                }
                (s.at, s.used) = (now, frame);
                s.top
            }
            None => {
                self.scales.push(Scale { of: Arc::downgrade(&g.series), top: want, at: now, used: frame });
                want
            }
        };
        let edge = g.series.at(now - g.delay as f64);
        let room = (g.span as f64 / g.series.step()).max(1.0);
        let seen = row.last > 0 && row.last as f64 > edge - room;
        Ok(Some(Drawn {
            texels: row.texels.clone(),
            shift: (edge - row.newest as f64) as f32,
            room: room as f32,
            full: row.full / top,
            glides: seen || top != want,
        }))
    }
}

fn row(gpu: &mut Gpu, series: &Arc<Series>, newest: u32) -> Result<Row, String> {
    let n = series.kept().min(MOST).min(gpu.most().max(1) as usize).min(newest as usize) as u32;
    let first = newest - n + 1;
    let values: Vec<f32> = (first..=newest).map(|s| series.get(s)).collect();
    let full = values.iter().copied().filter(|v| v.is_finite()).fold(0.0, f32::max).max(f32::MIN_POSITIVE);
    let texels = values.iter().flat_map(|v| {
        let [high, low] = (((v / full).clamp(0.0, 1.0) * 65535.0).round() as u16).to_be_bytes();
        if v.is_finite() { [high, low, 255, 255] } else { [0, 0, 0, 255] }
    });
    let texels = upload(gpu, (n as usize, 1), skia_safe::ColorType::RGBA8888, &texels.collect::<Vec<_>>())?;
    let last = values.iter().rposition(|v| v.is_finite()).map_or(0, |i| first + i as u32);
    Ok(Row { of: Arc::downgrade(series), newest, last, texels, full, used: 0 })
}

/// Where it can be seen: its light goes over the upper and the lower edge.
pub fn bounds(g: &Graph, r: Rect, scale: f32) -> Rect {
    let light = (g.line * scale * 4.5).ceil();
    rect(r.x, r.y - light, r.w, r.h + 2.0 * light)
}

/// `r`: its place in px, `scale`: px of a dp.
pub fn shader(fx: &Fx, g: &Graph, d: &Drawn, r: Rect, scale: f32, opacity: f32, fade: &[f32; 3]) -> Result<skia_safe::Shader, String> {
    let apart = r.w / d.room;
    let mut u = Uniforms::default();
    u.put(&[r.x, r.y, r.w, r.h, d.texels.width() as f32, apart, d.shift * apart, d.full, (g.line * scale / 2.0).max(0.5)]);
    u.rgba(g.color).put(&[opacity]).put(fade);
    let exact = SamplingOptions::new(FilterMode::Nearest, MipmapMode::None);
    let samples = d.texels.to_raw_shader((TileMode::Clamp, TileMode::Clamp), exact, None).ok_or("graph: no shader")?;
    fx.shader(&u, &[samples.into()])
}
