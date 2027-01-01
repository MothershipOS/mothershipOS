//! The + button's sheet: the VM store, a search in it, installs in progress.

use mship_liquid::geom::Rect;

use super::kit::{Cx, Out};
use super::sheet::Page;

#[derive(Default)]
pub struct Add {}

impl Page for Add {
    fn draw(&mut self, _cx: &Cx, _out: &mut Out, _at: Rect) -> f32 {
        200.0
    }
}
