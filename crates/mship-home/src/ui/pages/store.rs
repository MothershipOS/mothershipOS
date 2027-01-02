//! The VM store: what it has (Store), and one of them (StoreVm).

use mship_liquid::geom::Rect;

use crate::ui::kit::{Cx, Out};
use crate::ui::page::{Page, stub};
use crate::ui::place::Place;
use crate::ui::shots::Shot;

pub struct Store {
    #[allow(dead_code)]
    search: String,
}

impl Store {
    pub fn new(search: &str) -> Store {
        Store { search: search.into() }
    }
}

impl Page for Store {
    fn title(&self, _cx: &Cx) -> String {
        "VM store".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub struct StoreVm {
    #[allow(dead_code)]
    id: String,
}

impl StoreVm {
    pub fn new(id: &str) -> StoreVm {
        StoreVm { id: id.into() }
    }
}

impl Page for StoreVm {
    fn title(&self, _cx: &Cx) -> String {
        "VM store".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        stub(cx, out, at)
    }
}

pub fn shots() -> Vec<Shot> {
    vec![Shot::new("page-store", Place::Store), Shot::new("page-store-vm", Place::StoreVm("debian".into()))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn it_opens_and_has_a_title() {
        assert!(Run::open(Place::Store).says("VM store"));
        assert!(Run::open(Place::StoreVm("debian".into())).says("VM store"));
    }
}
