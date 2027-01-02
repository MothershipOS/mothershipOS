//! What lies behind glass: a picture, and three steps of it that are each half as large (and blurred) as the one before.

use skia_safe::runtime_effect::ChildPtr;
use skia_safe::{BlendMode, FilterMode, Image, Matrix, MipmapMode, Paint, Rect, SamplingOptions, TileMode};

use super::Gpu;
use super::fx::{Shaders, Uniforms};
use crate::theme::Theme;

pub fn linear() -> SamplingOptions {
    SamplingOptions::new(FilterMode::Linear, MipmapMode::None)
}

pub struct Steps {
    /// the whole screen each; the first is sharp
    pub images: [Image; 4],
    /// the screen's size in px
    px: (f32, f32),
    tile: TileMode,
}

/// A paint that only puts a shader's colours there.
pub fn copy(shader: skia_safe::Shader) -> Paint {
    let mut p = Paint::default();
    p.set_shader(shader).set_blend_mode(BlendMode::Src).set_anti_alias(false);
    p
}

impl Steps {
    /// The theme's background.
    pub fn background(gpu: &mut Gpu, sh: &Shaders, theme: &Theme, px: (u32, u32)) -> Result<Steps, String> {
        let b = &theme.background;
        let size = (px.0 as i32, px.1 as i32);
        let mut u = Uniforms::default();
        u.put(&[size.0 as f32, size.1 as f32]).rgb(b.top).rgb(b.bottom).rgb(b.light_a).rgb(b.light_b).rgb(b.light_c).put(&[b.light_strength, b.grain]);
        let paint = copy(sh.back.shader(&u, &[])?);
        let sharp = gpu.pass("background", size, gpu.plain, |c| {
            c.draw_rect(Rect::from_wh(size.0 as f32, size.1 as f32), &paint);
            Ok(())
        })?;
        Steps::blurred(gpu, sh, sharp, px, TileMode::Repeat)
    }

    /// `sharp` shows the whole screen of `px`, at any resolution.
    pub fn blurred(gpu: &mut Gpu, sh: &Shaders, sharp: Image, px: (u32, u32), tile: TileMode) -> Result<Steps, String> {
        let mut from = sharp.clone();
        let mut next = |gpu: &mut Gpu, div: u32| -> Result<Image, String> {
            let size = (px.0.div_ceil(div) as i32, px.1.div_ceil(div) as i32);
            // halves only: a larger step would leave pixels out
            while from.width() > size.0 * 2 {
                from = half(gpu, sh, &from, ((from.width() + 1) / 2, (from.height() + 1) / 2), tile)?;
            }
            from = half(gpu, sh, &from, size, tile)?;
            Ok(from.clone())
        };
        let images = [sharp, next(gpu, 4)?, next(gpu, 8)?, next(gpu, 16)?];
        Ok(Steps { images, px: (px.0 as f32, px.1 as f32), tile })
    }

    /// For a page that nobody sees blurred.
    pub fn sharp(sharp: Image, px: (u32, u32)) -> Steps {
        Steps { images: [sharp.clone(), sharp.clone(), sharp.clone(), sharp], px: (px.0 as f32, px.1 as f32), tile: TileMode::Clamp }
    }

    /// The steps as shaders in px of the screen, `dy` px further down.
    pub fn shaders(&self, dy: f32) -> Result<[ChildPtr; 4], String> {
        let mut v = [const { None }; 4];
        for (i, (v, s)) in v.iter_mut().zip(&self.images).enumerate() {
            let mut m = Matrix::scale((self.px.0 / s.width() as f32, self.px.1 / s.height() as f32));
            m.post_translate((0.0, -dy));
            *v = Some(s.to_shader((TileMode::Clamp, self.tile), linear(), &m).ok_or_else(|| format!("step {i} of blur: no shader"))?.into());
        }
        Ok(v.map(Option::unwrap))
    }
}

fn half(gpu: &mut Gpu, sh: &Shaders, from: &Image, size: (i32, i32), tile: TileMode) -> Result<Image, String> {
    let size = (size.0.max(1), size.1.max(1));
    let image = from.to_shader((TileMode::Clamp, tile), linear(), None).ok_or("blur: no shader")?;
    let mut u = Uniforms::default();
    u.put(&[from.width() as f32 / size.0 as f32, from.height() as f32 / size.1 as f32]);
    let paint = copy(sh.down.shader(&u, &[image.into()])?);
    gpu.pass("blur", size, gpu.fine, |c| {
        c.draw_rect(Rect::from_wh(size.0 as f32, size.1 as f32), &paint);
        Ok(())
    })
}
