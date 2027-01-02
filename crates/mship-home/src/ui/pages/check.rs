//! The self check.

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Check;

impl Check {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Check {
        Check
    }
}

impl Page for Check {
    fn title(&self, _cx: &Cx) -> String {
        "Self check".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-check", Place::Check)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Check).says("Self check"));
    }
}
