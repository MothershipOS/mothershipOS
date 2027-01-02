//! A terminal's cells. The letters are a small texture made once a face; what the cells show is another one, three texels a cell,
//! made when they changed. The shader (grid.sksl) puts them together in one draw.

use std::sync::Arc;

use skia_safe::gpu::{Budgeted, Mipmapped, images::texture_from_image};
use skia_safe::{AlphaType, ColorType, Data, FilterMode, Image, ImageInfo, MipmapMode, SamplingOptions, TileMode};

use super::Gpu;
use super::fx::{Fx, Uniforms};
use crate::font;
use crate::geom::Vec2;
use crate::scene::{Cell, Cells, CursorShape, Face, Grid};

/// in the third byte of a cell's first texel, next to the lines: bold that the sheet of letters doesn't have
const WIDER: u8 = 1;
/// ... [`font::Slot::half`]
const HALF: u8 = 8;

#[derive(Default)]
pub struct Grids {
    sheets: Vec<(Face, Image)>,
    /// what the last frames showed
    made: Vec<(Face, Arc<Cells>, Image, u64)>,
}

impl Grids {
    /// Upload what `g` needs and isn't there yet: before the pass that draws it begins.
    pub fn prepare(&mut self, gpu: &mut Gpu, g: &Grid, frame: u64) -> Result<(), String> {
        let face = face(g);
        if !self.sheets.iter().any(|s| s.0 == face) {
            let s = font::sheet(face);
            self.sheets.push((face, upload(gpu, (s.w, s.h), ColorType::Alpha8, &s.px)?));
        }
        self.made.retain(|m| m.3 + 2 > frame);
        if let Some(m) = self.find(g) {
            self.made[m].3 = frame;
            return Ok(());
        }
        let (w, h) = (g.cells.cols, g.cells.rows());
        if w == 0 || h == 0 || w.max(h * 3) as i32 > gpu.most() {
            return Ok(());
        }
        let image = upload(gpu, (w, h * 3), ColorType::RGBA8888, &texels(&g.cells, face))?;
        self.made.push((face, g.cells.clone(), image, frame));
        Ok(())
    }

    fn find(&self, g: &Grid) -> Option<usize> {
        self.made.iter().position(|m| m.0 == face(g) && (Arc::ptr_eq(&m.1, &g.cells) || m.1 == g.cells))
    }

    /// The shader with everything it reads. `at`: the grid's top left, `k`: how much a layer scales it, `dot`: px of a font pixel.
    #[allow(clippy::too_many_arguments)]
    pub fn shader(&self, fx: &Fx, g: &Grid, at: Vec2, k: f32, dot: f32, opacity: f32, fade: &[f32; 3]) -> Result<Option<skia_safe::Shader>, String> {
        let face = face(g);
        let (Some(m), Some((_, sheet))) = (self.find(g), self.sheets.iter().find(|s| s.0 == face)) else { return Ok(None) };
        let (w, h) = font::cell(face);
        let (under, middle) = if face == Face::Small { (10.0, 6.0) } else { (13.0, 8.0) };
        let mut u = Uniforms::default();
        u.put(&[at.x, at.y, 1.0 / k, w as f32 * dot, h as f32 * dot, dot, g.cells.cols as f32, g.cells.rows() as f32]);
        u.put(&[under * dot, middle * dot, (dot / 2.0).ceil(), (dot * 0.4).round().max(1.0)]);
        match &g.cursor {
            Some(c) => {
                let shape = match c.shape {
                    CursorShape::Block => 1.0,
                    CursorShape::Hollow => 2.0,
                    CursorShape::Beam => 3.0,
                    CursorShape::Underline => 4.0,
                };
                u.put(&[c.col as f32, c.row as f32, 1.0 + c.wide as u8 as f32, shape]).premul(c.color).premul(c.ink)
            }
            None => u.put(&[0.0; 12]),
        };
        u.put(&[opacity]).put(fade);
        let raw = |i: &Image| {
            let exact = SamplingOptions::new(FilterMode::Nearest, MipmapMode::None);
            i.to_raw_shader((TileMode::Clamp, TileMode::Clamp), exact, None).ok_or("grid: no shader")
        };
        Ok(Some(fx.shader(&u, &[raw(&self.made[m].2)?.into(), raw(sheet)?.into()])?))
    }
}

fn face(g: &Grid) -> Face {
    if g.face == Face::Small { Face::Small } else { Face::Regular }
}

pub fn upload(gpu: &mut Gpu, (w, h): (usize, usize), kind: ColorType, px: &[u8]) -> Result<Image, String> {
    let info = ImageInfo::new((w as i32, h as i32), kind, AlphaType::Premul, None);
    let image = skia_safe::images::raster_from_data(&info, Data::new_copy(px), w * info.bytes_per_pixel()).ok_or("grid: no picture")?;
    texture_from_image(&mut gpu.skia, &image, Mipmapped::No, Budgeted::Yes).ok_or_else(|| "grid: no texture".into())
}

fn texels(cells: &Cells, face: Face) -> Vec<u8> {
    let row = cells.cols * 4;
    let mut px = vec![0u8; row * cells.rows() * 3];
    for (line, out) in cells.cells.chunks_exact(cells.cols).zip(px.chunks_exact_mut(row * 3)) {
        let (what, colors) = out.split_at_mut(row);
        let (ink, back) = colors.split_at_mut(row);
        for (i, c) in line.iter().enumerate() {
            let has = |f: u8| c.flags & f != 0;
            // the fonts have no letter that is two cells wide
            let wide = if has(Cell::WIDE) { Some(false) } else { has(Cell::WIDE_END).then_some(true) };
            let slot = font::slot(face, c.c, has(Cell::BOLD), wide);
            let [low, high] = slot.n.to_le_bytes();
            let how = if has(Cell::BOLD) && !slot.bold { WIDER } else { 0 } | if slot.half { HALF } else { 0 };
            what[i * 4..][..4].copy_from_slice(&[low, high, how | c.flags & (Cell::UNDERLINE | Cell::STRIKE), 255]);
            ink[i * 4..][..4].copy_from_slice(&(c.fg | 255).to_be_bytes());
            let [r, g, b, a] = c.bg.to_be_bytes();
            let m = |v: u8| (v as u16 * a as u16 / 255) as u8;
            back[i * 4..][..4].copy_from_slice(&[m(r), m(g), m(b), a]);
        }
    }
    px
}
