//! Bluetooth: devices, pairing.

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Bluetooth;

impl Bluetooth {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Bluetooth {
        Bluetooth
    }
}

impl Page for Bluetooth {
    fn title(&self, _cx: &Cx) -> String {
        "Bluetooth".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-bluetooth", Place::Bluetooth)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Bluetooth).says("Bluetooth"));
    }
}
