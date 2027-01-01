//! A VM's page.

use mship_liquid::geom::Rect;

use super::kit::{Cx, Out};
use super::sheet::Page;

pub struct VmPage {
    id: String,
}

impl VmPage {
    pub fn new(id: &str) -> VmPage {
        VmPage { id: id.into() }
    }
}

impl Page for VmPage {
    fn draw(&mut self, cx: &Cx, _out: &mut Out, _at: Rect) -> f32 {
        cx.model.vm(&self.id).map_or(0.0, |_| 400.0)
    }
}
