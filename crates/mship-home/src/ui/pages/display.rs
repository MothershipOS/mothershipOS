//! The screen: brightness, when it goes off.

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Display;

impl Display {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Display {
        Display
    }
}

impl Page for Display {
    fn title(&self, _cx: &Cx) -> String {
        "Display".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-display", Place::Display)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Display).says("Display"));
    }
}
