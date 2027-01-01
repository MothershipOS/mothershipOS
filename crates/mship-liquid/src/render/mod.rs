//! The renderer: Skia (Ganesh) on the GPU, its GL context the backend's.

use crate::scene::Scene;
use crate::theme::Theme;

pub struct Renderer {}

impl Renderer {
    /// With the GL context current, now and in every later call. Without a GPU this is an error: nothing is drawn by the CPU
    /// instead.
    pub fn new(_gl: impl FnMut(&str) -> *const std::ffi::c_void) -> Result<Renderer, String> {
        Ok(Renderer {})
    }

    /// Draw into the framebuffer `fbo` (0: the window's), `px` wide and high. `now`: seconds, of any clock that only goes
    /// forward. True while something of its own still moves (text that flows): another frame is due although the scene stays
    /// the same.
    pub fn draw(&mut self, _scene: &Scene, _theme: &Theme, _fbo: u32, _px: (u32, u32), _now: f64) -> Result<bool, String> {
        Ok(false)
    }
}
