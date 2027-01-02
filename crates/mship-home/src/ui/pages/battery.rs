//! The battery: how full, how warm, how fast it charges.

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Battery;

impl Battery {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Battery {
        Battery
    }
}

impl Page for Battery {
    fn title(&self, _cx: &Cx) -> String {
        "Battery".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-battery", Place::Battery)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Battery).says("Battery"));
    }
}
