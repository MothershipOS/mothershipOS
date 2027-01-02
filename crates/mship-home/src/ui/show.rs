//! A VM is to be shown. One the phone's screen isn't assigned to would get nothing: whose the screen is is said, and whether it
//! is to change hands is asked. Agreed to, mothershipd assigns the screen and the volume keys and shows it, all in one request.

use mship_core::handle::{can_lend, can_show};
use mship_liquid::geom::Rect;

use super::cards::Question;
use super::kit::{Act, Cx, Fx, Out, Tone};
use super::page::Page;
use crate::model::{Model, State, Vm};

/// What becomes of "show it".
pub enum Way {
    /// mothershipd does it
    Show,
    Ask(Give),
    /// it can't be, and why
    No(String),
}

pub fn way(m: &Model, id: &str) -> Way {
    let (Some(v), Some(h)) = (m.vm(id), &m.handover) else { return Way::Show };
    let its = |g: &str| h.assoc.get(g).is_some_and(|o| o == id);
    let Some(owner) = h.assoc.get("display").filter(|o| *o != id) else { return Way::Show };
    // on the external display: that is its place
    if its("display-ext") {
        return Way::Show;
    }
    let can = |g: &str| {
        let Some(l) = m.handles.as_ref().filter(|_| !v.conf.is_null()) else { return true };
        let all = || l.handles.iter().map(|i| &i.handle);
        let group = l.groups.iter().find(|i| i.name == g);
        group.is_some_and(|i| can_lend(i, all(), &v.conf).is_ok() && (g != "display" || can_show(i, all(), &v.conf).is_ok()))
    };
    if !can("display") {
        return Way::No(format!("{} can't use the phone's screen", name(m, v)));
    }
    Way::Ask(Give { vm: id.into(), ask: question(m, v, owner, can("buttons")) })
}

/// Its name, and with what tells it apart when another VM has the same.
fn name(m: &Model, v: &Vm) -> String {
    let twins: Vec<&Vm> = m.vms.iter().filter(|o| o.id != v.id && o.name == v.name).collect();
    match &twins[..] {
        [] => v.name.clone(),
        t if t.iter().all(|o| o.package_name != v.package_name) => format!("{} ({})", v.name, v.package_name),
        _ => format!("{} ({})", v.name, v.id),
    }
}

fn question(m: &Model, v: &Vm, owner: &str, keys: bool) -> Question {
    let (what, them) = if keys { ("The phone's screen and volume keys", "them") } else { ("The phone's screen", "it") };
    let mut text = match m.vm(owner) {
        Some(o) => {
            let its = name(m, o);
            // what mothershipd does when it takes the screen from a VM: no more than that
            let then = match o.state {
                State::Asleep => "It sleeps on without a screen".to_string(),
                _ if o.running => "It goes on running without a screen".into(),
                _ => "It starts without a screen from then on".into(),
            };
            format!("The screen belongs to {its}. {then} and keeps its other hardware, until you give {them} back.")
        }
        None => format!("{what} belong{} to no VM yet.", if keys { "" } else { "s" }),
    };
    if m.vm(owner).is_some() && keys {
        text += " The volume keys go with the screen.";
    }
    match v.state {
        _ if v.boots || v.state == State::Starting => text += &format!(" {} is still starting: it is shown with its first picture.", v.name),
        State::Asleep => text += &format!(" {} sleeps: it is woken.", v.name),
        _ => {}
    }
    Question { symbol: "phone", title: format!("Give the screen to {}?", name(m, v)), text, verb: "Give it", tone: Tone::Main, act: Act::Screen(v.id.clone()) }
}

/// The question, from wherever the VM was to be shown: its answer is the app's, not the page's below.
pub struct Give {
    vm: String,
    ask: Question,
}

impl Page for Give {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        // it came up or fell asleep meanwhile, or somebody else has the screen by now
        if let Way::Ask(new) = way(cx.model, &self.vm) {
            self.ask = new.ask;
        }
        self.ask.draw(cx, out, at)
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == Act::Page("yes") {
            fx.acts.push(Act::Screen(self.vm.clone()));
        }
        fx.close |= matches!(a, Act::Page(_));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use mship_core::api::Op;
    use mship_liquid::geom::Vec2;

    use super::*;
    use crate::input::Input;
    use crate::ui::tests::Run;

    const YES: Act = Act::Page("yes");

    fn show(id: &str) -> Act {
        Act::Show(id.into())
    }

    fn assoc(r: &Run) -> BTreeMap<String, String> {
        r.app.model.handover.as_ref().unwrap().assoc.clone()
    }

    fn screens(r: &Run) -> usize {
        r.sent().iter().filter(|o| matches!(o, Op::VmScreen { .. })).count()
    }

    /// Also when it is broken into lines.
    fn told(r: &mut Run, s: &str) -> bool {
        r.texts().join(" ").contains(s)
    }

    /// Sailfish OS runs, the screen is PixelOS's.
    fn two() -> Run {
        let mut r = Run::new("3");
        r.act(Act::Start("sailfish".into()));
        r.pass(6.0);
        assert_eq!(assoc(&r)["display"], "pixelos");
        r
    }

    #[test]
    fn the_screen_of_another_vm_is_asked_for_and_only_it_and_the_keys_move() {
        let mut r = two();
        let before = assoc(&r);
        r.tap(show("sailfish"));
        r.pass(1.0);
        assert!(r.sheet() && told(&mut r, "Give the screen to Sailfish OS?") && told(&mut r, "belongs to PixelOS") && told(&mut r, "goes on running"), "{:?}", r.texts());
        assert!(!r.sent().iter().any(|o| matches!(o, Op::VmShow { .. } | Op::VmScreen { .. })), "nothing before the answer");
        r.tap(YES);
        r.pass(0.5);
        let after = assoc(&r);
        let moved: Vec<&str> = after.iter().filter(|(g, o)| before[*g] != **o).map(|x| x.0.as_str()).collect();
        assert_eq!((moved, after["display"].as_str()), (vec!["buttons", "display"], "sailfish"));
        let h = r.app.model.handover.clone().unwrap();
        assert!(h.holders["display"].ends_with("/sailfish") && r.app.toast.is_none(), "{h:?}");
        assert!(r.app.model.vm("pixelos").unwrap().running, "who had it goes on");
        // its own now: no more questions
        r.pass(6.0);
        r.act(show("sailfish"));
        r.pass(0.5);
        assert!(!r.sheet() && r.sent().contains(&Op::VmShow { vm: "sailfish".into() }));
    }

    #[test]
    fn a_screen_that_is_nobodys_is_asked_for_too_and_its_keys_go_with_it() {
        let mut r = Run::new("3");
        for g in ["display", "buttons"] {
            r.app.request(Op::HandoverAssign { item: g.into(), owner: "host".into() }, crate::ui::Ask::Quiet);
        }
        r.pass(0.5);
        let before = assoc(&r);
        r.act(show("pixelos"));
        r.pass(1.0);
        assert!(told(&mut r, "volume keys belong to no VM yet"), "{:?}", r.texts());
        r.tap(YES);
        r.pass(0.5);
        let moved: Vec<String> = assoc(&r).into_iter().filter(|(g, o)| before[g] != *o).map(|x| x.0).collect();
        assert_eq!(moved, ["buttons", "display"]);
    }

    #[test]
    fn no_is_no() {
        let mut r = two();
        let before = assoc(&r);
        r.tap(show("sailfish"));
        r.pass(1.0);
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && assoc(&r) == before && screens(&r) == 0);
    }

    #[test]
    fn three_quick_taps_answer_nothing() {
        for gap in [0.05, 0.1, 0.2, 0.3, 0.5] {
            let mut r = two();
            let p: Vec2 = r.at(&show("sailfish")).center();
            for _ in 0..3 {
                r.app.input(Input::Down(p), r.now);
                r.pass(0.03);
                r.app.input(Input::Up(p), r.now);
                r.pass(gap - 0.03);
            }
            r.pass(1.0);
            assert_eq!(screens(&r), 0, "every {gap} s");
            // the same on the button itself, as it comes up
            let mut r = two();
            r.act(show("sailfish"));
            r.pass(1.0);
            let p = r.at(&YES).center();
            r.key(crate::input::Key::Back);
            r.pass(1.0);
            r.act(show("sailfish"));
            r.frame();
            for _ in 0..3 {
                r.app.input(Input::Down(p), r.now);
                r.pass(0.03);
                r.app.input(Input::Up(p), r.now);
                r.pass(gap - 0.03);
            }
            assert_eq!(screens(&r), 0, "on the button, every {gap} s");
        }
    }

    #[test]
    fn one_that_still_starts_is_shown_when_it_is_up() {
        let mut r = Run::new("3");
        r.act(Act::Start("sailfish".into()));
        r.pass(1.0);
        r.act(show("sailfish"));
        r.pass(1.0);
        assert!(told(&mut r, "still starting"), "{:?}", r.texts());
        r.tap(YES);
        r.pass(0.5);
        assert!(told(&mut r, "with its first picture") && assoc(&r)["display"] == "sailfish", "{:?}", r.texts());
        assert!(!r.app.model.vm("sailfish").unwrap().shown);
        r.pass(3.0);
        assert!(r.app.model.vm("sailfish").unwrap().shown);
        // its process runs, its guest hasn't drawn: the same, also when the screen is its own
        for own in [false, true] {
            let mut r = Run::new("3");
            r.act(Act::Start("sailfish".into()));
            r.pass(4.3);
            let v = r.app.model.vm("sailfish").unwrap();
            assert!(v.boots && v.state == State::Running, "{v:?}");
            if own {
                r.app.request(Op::HandoverAssign { item: "display".into(), owner: "sailfish".into() }, crate::ui::Ask::Quiet);
                r.pass(0.1);
            }
            r.act(show("sailfish"));
            r.pass(0.1);
            if !own {
                assert!(told(&mut r, "still starting"), "{:?}", r.texts());
                r.act(Act::Screen("sailfish".into()));
                r.pass(0.1);
            }
            let v = r.app.model.vm("sailfish").unwrap();
            assert!(v.boots && !v.shown, "no black screen: {v:?}");
            assert!(told(&mut r, "with its first picture"), "{:?}", r.texts());
            r.pass(1.5);
            let v = r.app.model.vm("sailfish").unwrap();
            assert!(v.shown && !v.boots, "{v:?}");
        }
    }

    #[test]
    fn one_that_sleeps_is_woken_and_shown() {
        let mut r = Run::new("3");
        assert_eq!(r.app.model.vm("ubuntu").unwrap().state, State::Asleep);
        r.act(show("ubuntu"));
        r.pass(1.0);
        assert!(told(&mut r, "sleeps: it is woken"), "{:?}", r.texts());
        assert!(!r.sent().iter().any(|o| matches!(o, Op::VmWake { .. })), "not before the answer");
        r.tap(YES);
        r.pass(0.5);
        let v = r.app.model.vm("ubuntu").unwrap();
        assert!(v.shown && v.state == State::Running, "{v:?}");
    }

    #[test]
    fn two_of_one_name_are_told_apart_and_one_on_the_external_display_is_not_asked() {
        let mut r = two();
        let mut m = r.app.model.clone();
        m.vms.iter_mut().filter(|v| v.id == "sailfish").for_each(|v| (v.name, v.package_name) = ("PixelOS".into(), "PixelOS".into()));
        let Way::Ask(g) = way(&m, "sailfish") else { panic!() };
        assert!(g.ask.title.contains("PixelOS (sailfish)") && g.ask.text.contains("PixelOS (pixelos)"), "{} {}", g.ask.title, g.ask.text);
        m.vms.iter_mut().filter(|v| v.id == "sailfish").for_each(|v| v.package_name = "Android 17".into());
        let Way::Ask(g) = way(&m, "sailfish") else { panic!() };
        assert!(g.ask.title.contains("PixelOS (Android 17)"), "{}", g.ask.title);
        m.handover.as_mut().unwrap().assoc.insert("display-ext".into(), "sailfish".into());
        assert!(matches!(way(&m, "sailfish"), Way::Show));
        r.pass(0.1);
    }

    #[test]
    fn one_without_a_place_for_a_screen_says_so() {
        let r = two();
        let mut m = r.app.model.clone();
        m.vms.iter_mut().for_each(|v| v.conf = std::sync::Arc::new(serde_json::json!({"platform": {"id": "efi-virt-arm64"}, "slots": {}})));
        let Way::No(why) = way(&m, "sailfish") else { panic!() };
        assert_eq!(why, "Sailfish OS can't use the phone's screen");
    }
}
