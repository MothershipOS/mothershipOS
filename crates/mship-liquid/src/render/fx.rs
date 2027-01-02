//! Our shaders (SkSL), compiled once.

use skia_safe::mesh::{Attribute, Varying, attribute, varying};
use skia_safe::runtime_effect::ChildPtr;
use skia_safe::{Data, MeshSpecification, RuntimeEffect, Shader};

use crate::geom::Color;
use crate::scene::MAX_SHAPES;

/// How many shapes the glass programs are made for; the smallest that fits is used.
pub const SHAPES: [usize; 4] = [1, 2, 4, MAX_SHAPES];

pub struct Fx {
    name: &'static str,
    effect: RuntimeEffect,
}

impl Fx {
    fn new(name: &'static str, source: &str) -> Result<Fx, String> {
        let effect = RuntimeEffect::make_for_shader(source, None).map_err(|e| format!("shader {name}: {e}"))?;
        Ok(Fx { name, effect })
    }

    /// The uniforms in the order the shader declares them (all are floats, packed without gaps).
    pub fn shader(&self, uniforms: &Uniforms, children: &[ChildPtr]) -> Result<Shader, String> {
        let n = uniforms.0.len() * 4;
        if n != self.effect.uniform_size() {
            return Err(format!("shader {}: {n} bytes of uniforms, it has {}", self.name, self.effect.uniform_size()));
        }
        self.effect.make_shader(uniforms.data(), children, None).ok_or_else(|| format!("shader {}: not made", self.name))
    }
}

/// Uniforms, one after the other.
#[derive(Default)]
pub struct Uniforms(Vec<f32>);

impl Uniforms {
    pub fn put(&mut self, v: &[f32]) -> &mut Uniforms {
        self.0.extend_from_slice(v);
        self
    }
    pub fn rgb(&mut self, c: Color) -> &mut Uniforms {
        self.put(&[c.r, c.g, c.b])
    }
    pub fn rgba(&mut self, c: Color) -> &mut Uniforms {
        self.put(&[c.r, c.g, c.b, c.a])
    }
    /// alpha multiplied in
    pub fn premul(&mut self, c: Color) -> &mut Uniforms {
        self.put(&[c.r * c.a, c.g * c.a, c.b * c.a, c.a])
    }
    pub fn data(&self) -> Data {
        // floats as bytes
        Data::new_copy(unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 4) })
    }
}

pub struct Shaders {
    pub back: Fx,
    pub down: Fx,
    pub veil: Fx,
    pub glass: [Fx; SHAPES.len()],
    pub picture: Fx,
    pub solid: Fx,
    pub surface: Fx,
    pub grid: Fx,
    pub graph: Fx,
    pub drops: MeshSpecification,
    pub ink: MeshSpecification,
}

/// bytes of one vertex of `drops`: way, size, corner and how much of a drop it is at both ends, its line's place, scale and start
pub const DROP_STRIDE: usize = 64;
/// ... of `ink`: where on the screen and in the picture (texels), colour and opacity, look, the clip's soft edge
pub const INK_STRIDE: usize = 60;

impl Shaders {
    pub fn new() -> Result<Shaders, String> {
        let fade = include_str!("../../shaders/fade.sksl");
        let glass = include_str!("../../shaders/glass.sksl");
        let glass = |n: usize| Fx::new("glass", &format!("{fade}{}", glass.replace("SHAPES", &n.to_string())));
        let drops = MeshSpecification::make(
            &[
                Attribute::new(attribute::Type::Float4, 0, "way"),
                Attribute::new(attribute::Type::Float4, 16, "size"),
                Attribute::new(attribute::Type::Float4, 32, "corner"),
                Attribute::new(attribute::Type::Float4, 48, "line"),
            ],
            DROP_STRIDE,
            &[Varying::new(varying::Type::Float2, "q"), Varying::new(varying::Type::Float2, "much")],
            include_str!("../../shaders/drop_vs.sksl"),
            include_str!("../../shaders/drop_fs.sksl"),
        )
        .map_err(|e| format!("shader drops: {e}"))?;
        let ink = MeshSpecification::make(
            &[
                Attribute::new(attribute::Type::Float4, 0, "at"),
                Attribute::new(attribute::Type::Float4, 16, "color"),
                Attribute::new(attribute::Type::Float4, 32, "look"),
                Attribute::new(attribute::Type::Float3, 48, "fade"),
            ],
            INK_STRIDE,
            &[
                Varying::new(varying::Type::Float2, "uv"),
                Varying::new(varying::Type::Float4, "color"),
                Varying::new(varying::Type::Float4, "look"),
                Varying::new(varying::Type::Float4, "fade"),
            ],
            include_str!("../../shaders/ink_vs.sksl"),
            format!("{fade}{}", include_str!("../../shaders/ink.sksl")),
        )
        .map_err(|e| format!("shader ink: {e}"))?;
        Ok(Shaders {
            back: Fx::new("back", include_str!("../../shaders/back.sksl"))?,
            down: Fx::new("down", include_str!("../../shaders/down.sksl"))?,
            veil: Fx::new("veil", include_str!("../../shaders/veil.sksl"))?,
            glass: [glass(SHAPES[0])?, glass(SHAPES[1])?, glass(SHAPES[2])?, glass(SHAPES[3])?],
            picture: Fx::new("picture", &format!("{fade}{}", include_str!("../../shaders/picture.sksl")))?,
            solid: Fx::new("solid", &format!("{fade}{}", include_str!("../../shaders/solid.sksl")))?,
            surface: Fx::new("surface", include_str!("../../shaders/surface.sksl"))?,
            graph: Fx::new("graph", &format!("{fade}{}", include_str!("../../shaders/graph.sksl")))?,
            grid: Fx::new("grid", &format!("{fade}{}", include_str!("../../shaders/grid.sksl")))?,
            drops,
            ink,
        })
    }
}
