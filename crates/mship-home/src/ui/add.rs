//! The + button's sheet: the VM store, a search in it, installs in progress.

use std::collections::HashMap;

use mship_core::vmconf::NAME_MAX;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::Face;

use super::Wish;
use super::field::Field;
use super::kit::{Act, CLEAR, Cx, Fx, Out, round_button, row};
use super::layout::Line;
use super::sheet::Page;
use super::vmpage::{heading, level, paragraph};
use crate::input::{Input, Key};
use crate::model::Install;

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
            fx.wish(Wish::Keyboard(false));
        }
    }

    fn store(&mut self, fx: &mut Fx) {
        let text = self.search.text().trim().to_string();
        self.unfocus(fx);
        fx.wish(Wish::Page(if text.is_empty() { "store".into() } else { format!("store:{text}") }));
        fx.close = true;
    }

    fn install(&mut self, cx: &Cx, out: &mut Out, i: &Install, at: Rect) -> f32 {
        let t = cx.theme;
        let color = if i.failed { t.text.error } else { t.text.bright };
        let (x, w) = (at.x + 16.0, at.w - 32.0);
        let mut y = at.y + 14.0;
        if let Some(p) = i.progress.filter(|_| !i.failed) {
            let l = Line::new(&cx.m, &format!("{:.0}%", p * 100.0), vec2(0.0, y), Face::Bold, t.text.body_dot);
            let l = Line { pos: vec2(x + w - l.size.x, y), ..l };
            out.line("install-percent", &i.id, &l, cx.ink(t.text.normal));
        }
        // the name keeps clear of the number at the right
        y += paragraph(cx, out, &format!("install/{}", i.id), &i.name, rect(x, y, w - 52.0, 0.0), Face::Bold, t.text.body_dot, color, 2);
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
            // nobody knows how far: half, and still
            let want = i.progress.unwrap_or(0.5);
            let s = self.bars.entry(i.id.clone()).or_insert(Spring::at(want));
            s.target = want;
            let v = out.spring(cx, s, 0.6, 1.0);
            level(cx, out, rect(x, y, w, 14.0), v, t.text.normal.alpha(0.6));
            y += 14.0;
        }
        (y + 14.0 - at.y).max(56.0)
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
        round_button(cx, out, rect(at.right() - b, y, b, b), "show", Act::Page("search"));
        y += b + 16.0;

        let sub = match cx.model.updates {
            0 => "find, install and update VMs".to_string(),
            1 => "1 update is waiting".to_string(),
            n => format!("{n} updates are waiting"),
        };
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "store", "VM store", &sub, t.text.bright, Some(Act::Page("store")));

        self.bars.retain(|id, _| cx.model.installs.iter().any(|i| i.id == *id && !i.failed));
        if !cx.model.installs.is_empty() {
            y += 24.0;
            y += paragraph(cx, out, "add-installing", "Installing", rect(at.x + 4.0, y, at.w, 0.0), Face::Regular, t.text.body_dot, t.text.dim, 1) + 8.0;
            for i in &cx.model.installs {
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
            Act::Page("field") => {
                self.focused = true;
                fx.wish(Wish::Keyboard(true));
            }
            Act::Page("search") => self.store(fx),
            Act::Page("store") => {
                self.unfocus(fx);
                fx.wish(Wish::Page("store".into()));
                fx.close = true;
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
    use mship_core::api::Op;

    use super::*;
    use crate::ui::Ask;
    use crate::ui::vmpage::tests::{NIO, Run};

    fn open() -> Run {
        let mut r = Run::new("states", NIO);
        r.tap(Act::Add);
        r.pass(1.5);
        r
    }

    #[test]
    fn a_search_opens_the_store_with_the_words() {
        let mut r = open();
        r.tap(Act::Page("field"));
        assert_eq!(r.app.wishes(), [Wish::Keyboard(true)]);
        r.input(Input::Text("deb".into()));
        r.input(Input::Key(Key::Enter));
        assert_eq!(r.app.wishes(), [Wish::Keyboard(false), Wish::Page("store:deb".into())]);
        r.pass(1.5);
        assert!(r.app.sheet.is_none());
    }

    #[test]
    fn the_store_row_and_an_empty_search_open_the_store() {
        for a in ["store", "search"] {
            let mut r = open();
            r.tap(Act::Page(a));
            assert_eq!(r.app.wishes(), [Wish::Page("store".into())]);
        }
    }

    #[test]
    fn back_leaves_the_field_first_and_a_closing_sheet_takes_the_keyboard() {
        let mut r = open();
        r.tap(Act::Page("field"));
        r.app.wishes();
        r.input(Input::Key(Key::Back));
        assert_eq!(r.app.wishes(), [Wish::Keyboard(false)]);
        assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing));
        r.tap(Act::Page("field"));
        r.app.wishes();
        r.touch_at(vec2(200.0, 40.0));
        assert_eq!(r.app.wishes(), [Wish::Keyboard(false)]);
    }

    #[test]
    fn updates_and_installs_are_shown() {
        let mut r = open();
        assert!(r.says("1 update is waiting"), "{:?}", r.texts());
        r.app.request(Op::StoreInstall { vm: "debian".into() }, Ask::Store);
        r.pass(4.5);
        assert!(r.says("Installing") && r.says("Debian") && r.says("%"), "{:?}", r.texts());
    }
}
