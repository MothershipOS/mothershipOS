//! Restart, power off, and the terminal: the power key held, or a long press on the settings button.

use mship_liquid::geom::Rect;

use super::kit::{Cx, Out};
use super::sheet::Page;

pub struct Power;

impl Page for Power {
    fn draw(&mut self, _cx: &Cx, _out: &mut Out, _at: Rect) -> f32 {
        200.0
    }
}
