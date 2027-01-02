//! How busy the phone is, its clocks, and (Votes) who wants what.

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Performance;

impl Performance {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Performance {
        Performance
    }
}

impl Page for Performance {
    fn title(&self, _cx: &Cx) -> String {
        "Performance".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub struct Votes;

impl Votes {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Votes {
        Votes
    }
}

impl Page for Votes {
    fn title(&self, _cx: &Cx) -> String {
        "Power votes".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-performance", Place::Performance), Shot::new("page-votes", Place::Votes)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Performance).says("Performance"));
        assert!(Run::open(Place::Votes).says("Power votes"));
    }
}
