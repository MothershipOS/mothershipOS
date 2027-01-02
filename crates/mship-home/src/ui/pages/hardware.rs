//! Who uses what of the phone: all of it (Hardware), or what one VM may have (VmHardware).

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Hardware;

impl Hardware {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Hardware {
        Hardware
    }
}

impl Page for Hardware {
    fn title(&self, _cx: &Cx) -> String {
        "Hardware".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub struct VmHardware {
    #[allow(dead_code)]
    id: String,
}

impl VmHardware {
    pub fn new(id: &str) -> VmHardware {
        VmHardware { id: id.into() }
    }
}

impl Page for VmHardware {
    fn title(&self, _cx: &Cx) -> String {
        "Hardware".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-hardware", Place::Hardware), Shot::new("page-vm-hardware", Place::VmHardware("pixelos".into()))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Hardware).says("Hardware"));
        assert!(Run::open(Place::VmHardware("pixelos".into())).says("Hardware"));
    }
}
