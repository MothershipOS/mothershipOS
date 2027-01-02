//! Curves through measured values: the samples are a small texture, made when there is a new one; the shader (graph.sksl) draws
//! line and body in one draw.

use std::sync::Arc;

use skia_safe::{FilterMode, Image, MipmapMode, SamplingOptions, TileMode};

use super::Gpu;
use super::fx::{Fx, Uniforms};
use super::grid::upload;
use crate::geom::Rect;
use crate::scene::Graph;

#[derive(Default)]
pub struct Graphs {
    /// what the last frames showed
    made: Vec<(Arc<Vec<f32>>, Image, u64)>,
}

impl Graphs {
    /// Upload its samples if they aren't there yet: before the pass that draws them begins.
    pub fn prepare(&mut self, gpu: &mut Gpu, g: &Graph, frame: u64) -> Result<(), String> {
        self.made.retain(|m| m.2 + 2 > frame);
        if let Some(m) = self.made.iter_mut().find(|m| Arc::ptr_eq(&m.0, &g.values)) {
            m.2 = frame;
            return Ok(());
        }
        let n = g.values.len();
        if n == 0 || n as i32 > gpu.most() {
            return Ok(());
        }
        let texels = g.values.iter().flat_map(|v| {
            let [high, low] = ((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_be_bytes();
            if v.is_nan() { [0, 0, 0, 255] } else { [high, low, 255, 255] }
        });
        let image = upload(gpu, (n, 1), skia_safe::ColorType::RGBA8888, &texels.collect::<Vec<_>>())?;
        self.made.push((g.values.clone(), image, frame));
        Ok(())
    }

    /// `r`: its place in px, `scale`: px of a dp.
    pub fn shader(&self, fx: &Fx, g: &Graph, r: Rect, scale: f32, opacity: f32, fade: &[f32; 3]) -> Result<Option<skia_safe::Shader>, String> {
        let Some(m) = self.made.iter().find(|m| Arc::ptr_eq(&m.0, &g.values)) else { return Ok(None) };
        let apart = r.w / g.room.max(1.0);
        let mut u = Uniforms::default();
        u.put(&[r.x, r.y, r.w, r.h, g.values.len() as f32, apart, g.shift * apart, (g.line * scale / 2.0).max(0.5)]).rgba(g.color).put(&[opacity]).put(fade);
        let exact = SamplingOptions::new(FilterMode::Nearest, MipmapMode::None);
        let samples = m.1.to_raw_shader((TileMode::Clamp, TileMode::Clamp), exact, None).ok_or("graph: no shader")?;
        Ok(Some(fx.shader(&u, &[samples.into()])?))
    }
}
