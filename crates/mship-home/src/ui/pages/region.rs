//! Region and time; Countries and Zones choose one of many.

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Region;

impl Region {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Region {
        Region
    }
}

impl Page for Region {
    fn title(&self, _cx: &Cx) -> String {
        "Region & time".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub struct Countries;

impl Countries {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Countries {
        Countries
    }
}

impl Page for Countries {
    fn title(&self, _cx: &Cx) -> String {
        "Country".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub struct Zones;

impl Zones {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Zones {
        Zones
    }
}

impl Page for Zones {
    fn title(&self, _cx: &Cx) -> String {
        "Time zone".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-region", Place::Region), Shot::new("page-countries", Place::Countries), Shot::new("page-zones", Place::Zones)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Region).says("Region & time"));
        assert!(Run::open(Place::Countries).says("Country"));
        assert!(Run::open(Place::Zones).says("Time zone"));
    }
}
