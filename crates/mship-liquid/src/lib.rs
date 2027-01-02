//! mship-liquid: what mothershipOS's touch UI is drawn with. Glass surfaces, and terminal text whose pixels are drops of
//! liquid that flow together.
//!
//! It knows no window system: a [`scene::Scene`] (a list of things to draw, in dp) goes in, [`render::Renderer`] draws it
//! with Skia on the GPU into a framebuffer. Who owns the surface is the program's business (`mship-home`'s
//! backends), or nobody's ([`offscreen`]: pictures and tests).
//!
//! - [`theme`]: every colour, size, liquid parameter and timing, from one commented file, reloaded live
//! - [`scene`]: what the UI emits each frame
//! - [`series`]: measured values, written and drawn at the same time
//! - [`font`]: the bitmap font whose pixels become drops
//! - [`anim`]: springs and easings
//! - [`render`]: the renderer (Skia, our shaders in it)

pub mod anim;
pub mod font;
pub mod geom;
pub mod offscreen;
pub mod render;
#[doc(hidden)]
pub mod sample;
pub mod scene;
pub mod series;
pub mod theme;
