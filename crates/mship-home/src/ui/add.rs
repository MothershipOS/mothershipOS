//! The + button's sheet: the VM store, a search in it, installs in progress.

use std::collections::HashMap;

use mship_core::api::Op;
use mship_core::vmconf::NAME_MAX;
use mship_core::vmdata::size_text;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::{Face, Item, Picture};

use super::{Kind, Wish};
use super::field::Field;
use super::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, round_button, row};
use super::layout::Line;
use super::page::Page;
use super::place::Place;
use super::vmpage::{heading, level, paragraph};
use crate::input::{Input, Key};
use crate::model::{Install, Offer};

pub struct Add {
    search: Field,
    focused: bool,
    /// where each install's bar stands
    bars: HashMap<String, Spring>,
}

impl Default for Add {
    fn default() -> Add {
        Add { search: Field::new("", NAME_MAX), focused: false, bars: HashMap::new() }
    }
}

impl Add {
    fn unfocus(&mut self, fx: &mut Fx) {
        if std::mem::take(&mut self.focused) {
            fx.wish(Wish::Keyboard(None));
        }
    }

    fn store(&mut self, fx: &mut Fx) {
        let text = self.search.text().trim().to_string();
        self.unfocus(fx);
        fx.go(if text.is_empty() { Place::Store } else { Place::StoreSearch(text) });
    }

    /// A VM of the store: what it is, and its install.
    fn offer(&mut self, cx: &Cx, out: &mut Out, o: &Offer, at: Rect) -> f32 {
        let t = cx.theme;
        let job = cx.model.installs.iter().find(|i| i.id == o.id);
        let busy = job.is_some_and(|i| !i.failed);
        let (icon, wide) = (44.0, 92.0);
        let can = o.missing.is_empty() && !busy;
        let x = at.x + 14.0 + icon + 12.0;
        let w = at.right() - x - 14.0 - if can { wide + 8.0 } else { 0.0 };
        let (words, color) = match job {
            Some(i) if i.failed => (if i.detail.is_empty() { "it didn't work".into() } else { i.detail.clone() }, t.text.error),
            Some(i) => (i.progress.map_or(i.detail.clone(), |p| format!("{} {:.0} %", i.detail, p * 100.0)), t.text.dim),
            None if !o.missing.is_empty() => (format!("needs {}, which this phone doesn't have", o.missing.join(", ")), t.text.warn),
            None => ([o.summary.as_str(), &size_text(o.size)].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", "), t.text.dim),
        };
        let place = out.items.len();
        let mut y = at.y + 12.0;
        y += paragraph(cx, out, &format!("offer/{}", o.id), &o.name, rect(x, y, w, 0.0), Face::Bold, t.text.body_dot, t.text.bright, 1) + 2.0;
        y += paragraph(cx, out, &format!("offer-what/{}", o.id), &words, rect(x, y, w, 0.0), Face::Small, t.text.small_dot, color, 2);
        if busy {
            y += 8.0;
            y += self.bar(cx, out, &o.id, job.and_then(|i| i.progress), rect(x, y, w, 8.0));
        }
        let h = (y + 12.0 - at.y).max(68.0);
        let mid = at.y + h / 2.0;
        out.items.push(Item::Picture(Picture { image: o.image.clone(), rect: rect(at.x + 14.0, mid - icon / 2.0, icon, icon), opacity: 1.0, saturation: 1.0, tint: None }));
        out.solid(rect(at.x, at.y, at.w, h), 20.0, t.text.bright.alpha(0.05));
        if let Some(card) = out.items.pop() {
            out.items.insert(place, card);
        }
        if can {
            out.sure(&Act::Of("install", o.id.clone()));
            button(cx, out, rect(at.right() - 12.0 - wide, mid - 22.0, wide, 44.0), "", if job.is_some() { "Retry" } else { "Install" }, Tone::Main, Act::Of("install", o.id.clone()));
        }
        h
    }

    /// Nobody knows how far: half, and still.
    fn bar(&mut self, cx: &Cx, out: &mut Out, id: &str, progress: Option<f32>, r: Rect) -> f32 {
        let want = progress.unwrap_or(0.5);
        let s = self.bars.entry(id.into()).or_insert(Spring::at(want));
        s.target = want;
        let v = out.spring(cx, s, 0.6, 1.0);
        level(cx, out, r, v, cx.theme.text.normal.alpha(0.8));
        r.h
    }

    fn install(&mut self, cx: &Cx, out: &mut Out, i: &Install, at: Rect) -> f32 {
        let t = cx.theme;
        let color = if i.failed { t.text.error } else { t.text.bright };
        let (x, w) = (at.x + 16.0, at.w - 32.0 - if i.failed { 88.0 } else { 0.0 });
        let mut y = at.y + 14.0;
        if let Some(p) = i.progress.filter(|_| !i.failed) {
            let l = Line::new(&cx.m, &format!("{:.0}%", p * 100.0), vec2(0.0, y), Face::Bold, t.text.body_dot);
            let l = Line { pos: vec2(x + w - l.size.x, y), ..l };
            out.line("install-percent", &i.id, &l, cx.ink(t.text.normal));
        }
        // the name keeps clear of the number at the right
        y += paragraph(cx, out, &format!("install/{}", i.id), &i.name, rect(x, y, if i.failed { w } else { w - 52.0 }, 0.0), Face::Bold, t.text.body_dot, color, 2);
        let detail = match (i.failed, i.detail.as_str()) {
            (true, "") => "it didn't work",
            (_, d) => d,
        };
        if !detail.is_empty() {
            let c = if i.failed { t.text.error } else { t.text.dim };
            y += 2.0;
            y += paragraph(cx, out, &format!("install-detail/{}", i.id), detail, rect(x, y, w, 0.0), Face::Small, t.text.small_dot, c, 4);
        }
        if !i.failed {
            y += 10.0;
            y += self.bar(cx, out, &i.id, i.progress, rect(x, y, w, 8.0));
        }
        if i.failed {
            out.sure(&Act::Of("install", i.id.clone()));
            button(cx, out, rect(at.right() - 12.0 - 84.0, at.y + 12.0, 84.0, 44.0), "", "Retry", Tone::Main, Act::Of("install", i.id.clone()));
        }
        (y + 14.0 - at.y).max(if i.failed { 68.0 } else { 56.0 })
    }
}

impl Page for Add {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y + 4.0;
        y += heading(cx, out, "add", "Add a VM", rect(at.x, y, at.w, 0.0)) + 16.0;

        // the search: a drop of glass to type in, and one to send it
        let b = 56.0;
        let well = rect(at.x, y, at.w - b - 10.0, b);
        out.glass(well, b / 2.0, if self.focused { t.text.normal.alpha(0.12) } else { CLEAR }, t.glass.button, None);
        out.symbol("search", rect(well.x + 18.0, well.center().y - 10.0, 20.0, 20.0), t.text.dim, 1.0);
        let inner = rect(well.x + 48.0, well.y, well.w - 48.0 - 14.0, well.h);
        self.search.draw(cx, out, inner, "add-search", "search the store", self.focused, Act::Page("field"));
        round_button(cx, out, rect(at.right() - b, y, b, b), "go", Act::Page("search"));
        y += b + 16.0;

        // what the store has, as far as it answered: a few, those that can be installed first
        let mut offers: Vec<&Offer> = cx.model.offers.iter().collect();
        offers.sort_by_key(|o| !o.missing.is_empty());
        offers.truncate(3);
        for o in &offers {
            y += self.offer(cx, out, o, rect(at.x, y, at.w, 0.0)) + 8.0;
        }

        let sub = match cx.model.updates {
            0 => "find, install and update VMs".to_string(),
            1 => "1 update is waiting".to_string(),
            n => format!("{n} updates are waiting"),
        };
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "store", "VM store", &sub, t.text.bright, Some(Act::Page("store")));

        self.bars.retain(|id, _| cx.model.installs.iter().any(|i| i.id == *id && !i.failed));
        // what isn't among the offers: updates, and VMs further down in the store
        let others = |failed: bool| cx.model.installs.iter().filter(move |i| i.failed == failed).filter(|i| !offers.iter().any(|o| o.id == i.id));
        for (title, failed) in [("Installing", false), ("Not installed", true)] {
            if others(failed).next().is_none() {
                continue;
            }
            y += 24.0;
            y += paragraph(cx, out, title, title, rect(at.x + 4.0, y, at.w, 0.0), Face::Regular, t.text.body_dot, t.text.dim, 1) + 8.0;
            for i in others(failed) {
                let place = out.items.len();
                let h = self.install(cx, out, i, rect(at.x, y, at.w, 0.0));
                let back = if i.failed { t.text.error.alpha(0.10) } else { t.text.bright.alpha(0.05) };
                // its height is only known now: the card goes under what was just drawn
                out.solid(rect(at.x, y, at.w, h), 20.0, back);
                if let Some(card) = out.items.pop() {
                    out.items.insert(place, card);
                }
                y += h + 8.0;
            }
            y -= 8.0;
        }
        y + 4.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Of("install", id) => {
                fx.ask(Op::StoreInstall { vm: id.clone() }, "");
                fx.ask(Op::StoreStatus, "");
            }
            Act::Page("field") => {
                self.focused = true;
                fx.wish(Wish::Keyboard(Some(Kind::Text)));
            }
            Act::Page("search") => self.store(fx),
            Act::Page("store") => {
                self.unfocus(fx);
                fx.go(Place::Store);
            }
            _ => {}
        }
    }

    fn typed(&mut self, _cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if !self.focused {
            return false;
        }
        if *i == Input::Key(Key::Enter) {
            self.store(fx);
            return true;
        }
        self.search.input(i)
    }

    fn back(&mut self, _cx: &Cx, fx: &mut Fx) -> bool {
        let typing = self.focused;
        self.unfocus(fx);
        typing
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.unfocus(fx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Ask;
    use crate::ui::tests::Run;

    fn open() -> Run {
        let mut r = Run::new("states");
        r.tap(Act::Add);
        r.pass(1.5);
        r
    }

    #[test]
    fn a_search_opens_the_store_with_the_words() {
        let mut r = open();
        r.tap(Act::Page("field"));
        assert_eq!(r.app.keyboard(), Some(Kind::Text));
        r.input(Input::Text("deb".into()));
        r.input(Input::Key(Key::Enter));
        assert_eq!(r.app.keyboard(), None);
        r.pass(1.5);
        assert!(r.app.sheet.is_none() && r.place() == Some(Place::StoreSearch("deb".into())));
    }

    #[test]
    fn the_store_row_and_an_empty_search_open_the_store() {
        for a in ["store", "search"] {
            let mut r = open();
            r.tap(Act::Page(a));
            r.pass(1.0);
            assert!(r.app.sheet.is_none() && r.place() == Some(Place::Store), "{a}");
        }
    }

    #[test]
    fn back_leaves_the_field_first_and_a_closing_sheet_takes_the_keyboard() {
        let mut r = open();
        r.tap(Act::Page("field"));
        r.input(Input::Key(Key::Back));
        assert_eq!(r.app.keyboard(), None);
        assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing));
        r.tap(Act::Page("field"));
        r.touch_at(vec2(200.0, 40.0));
        assert_eq!(r.app.keyboard(), None);
    }

    #[test]
    fn what_the_store_has_can_be_installed_from_the_sheet() {
        let mut r = Run::new("3");
        r.tap(Act::Add);
        r.pass(1.5);
        assert!(r.says("Debian") && !r.says("PixelOS 2"), "{:?}", r.texts());
        assert!(!r.has(Act::Of("install", "postmarket".into())) && r.says("needs qemu-img"), "{:?}", r.texts());
        r.tap(Act::Of("install", "debian".into()));
        assert!(r.sent().contains(&Op::StoreInstall { vm: "debian".into() }));
        r.pass(4.0);
        assert!(r.says("%") && !r.has(Act::Of("install", "debian".into())), "{:?}", r.texts());
        r.pass(14.0);
        assert!(r.app.model.vm("debian").is_some() && r.app.model.offers.iter().all(|o| o.id != "debian"));
    }

    #[test]
    fn a_failed_install_stands_apart_and_can_be_tried_again() {
        let mut r = open();
        for id in ["pixelos", "debian"] {
            let job = serde_json::json!({"phase": "failed", "done": 0, "total": 0, "detail": "no network"});
            let status = serde_json::json!({"jobs": {id: job}});
            r.app.feed.store(serde_json::from_value(status).unwrap());
            r.app.dirty = true;
            r.pass(0.5);
            assert!(r.says("no network") && !r.says("Installing"), "{id} {:?}", r.texts());
            r.tap(Act::Of("install", id.into()));
            assert!(r.sent().contains(&Op::StoreInstall { vm: id.into() }), "{id}");
        }
    }

    #[test]
    fn without_a_store_the_sheet_is_still_there() {
        for scene in ["offline", "down"] {
            let mut r = Run::new(scene);
            r.app.act(Act::Add, r.now);
            r.pass(1.5);
            assert!(r.has(Act::Page("store")) && r.has(Act::Page("field")), "{scene}");
        }
    }

    #[test]
    fn updates_and_installs_are_shown() {
        let mut r = open();
        assert!(r.says("1 update is waiting"), "{:?}", r.texts());
        // not Debian: the scene is starting it, and what is busy can't be installed over
        r.app.request(Op::StoreInstall { vm: "alpine".into() }, Ask::Store);
        r.pass(4.5);
        assert!(r.says("Alpine") && r.says("%"), "{:?}", r.texts());
    }
}
