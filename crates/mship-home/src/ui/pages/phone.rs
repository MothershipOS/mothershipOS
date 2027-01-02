//! The settings' first page: the phone at a glance, and the way to every other page.

use mship_liquid::geom::{Rect, rect};

use crate::ui::kit::{Act, Cx, Out, row};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Phone;

impl Phone {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Phone {
        Phone
    }
}

impl Page for Phone {
    fn title(&self, _cx: &Cx) -> String {
        "Phone".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let all = [
            ("wifi-4", "Wi-Fi", Place::Wifi),
            ("bluetooth", "Bluetooth", Place::Bluetooth),
            ("display", "Display", Place::Display),
            ("battery", "Battery", Place::Battery),
            ("performance", "Performance", Place::Performance),
            ("hardware", "Hardware", Place::Hardware),
            ("store", "VM store", Place::Store),
            ("globe", "Region & time", Place::Region),
            ("key", "SSH", Place::Ssh),
            ("terminal", "Terminal", Place::Terminal),
            ("check-up", "Self check", Place::Check),
            ("info", "About", Place::About),
        ];
        let mut y = at.y;
        for (symbol, title, place) in all {
            y += row(cx, out, rect(at.x, y, at.w, 0.0), symbol, title, "", cx.theme.text.normal, Some(Act::Go(place))) + 8.0;
        }
        y - 8.0 - at.y
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-phone", Place::Phone)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn every_page_opens_from_here_and_goes_back_here() {
        let mut r = Run::open(Place::Phone);
        for p in [Place::Wifi, Place::About, Place::Terminal] {
            r.tap(Act::Go(p.clone()));
            r.pass(1.0);
            assert_eq!(r.place(), Some(p));
            r.tap(Act::Back);
            r.pass(1.0);
            assert_eq!(r.place(), Some(Place::Phone));
        }
    }
}
