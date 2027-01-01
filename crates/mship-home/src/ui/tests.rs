//! The whole App against the simulated mothershipd.

use mship_liquid::geom::{Vec2, vec2};
use mship_liquid::scene::{Item, Next};
use mship_liquid::theme::Theme;

use super::kit::Act;
use super::{App, Frame, Screen, Wall, Wish};
use crate::input::{Input, Key};
use crate::sim::{Script, Sim};

const NIO: Screen = Screen { px: (1080, 2520), top_inset_px: 60 };

struct Run {
    app: App,
    now: f64,
    screen: Screen,
}

impl Run {
    fn new(scene: &str) -> Run {
        Run::with(Sim::new(scene), NIO)
    }

    fn with(sim: Sim, screen: Screen) -> Run {
        let mut r = Run { app: App::new(Box::new(sim), Theme::default()), now: 0.0, screen };
        r.pass(1.0);
        r
    }

    fn frame(&mut self) -> Frame {
        let wall = Wall { hour: 12, minute: (self.now / 60.0) as u8 % 60, left_s: 60.0 - self.now % 60.0 };
        self.app.frame(self.screen, self.now, wall)
    }

    fn pass(&mut self, s: f64) -> Frame {
        let end = self.now + s;
        while self.now < end {
            self.now += 1.0 / 60.0;
            self.frame();
        }
        self.frame()
    }

    fn at(&self, a: &Act) -> Vec2 {
        self.app.hits().iter().rev().find(|h| h.act == *a).unwrap_or_else(|| panic!("no {a:?}")).rect.center()
    }

    fn touch(&mut self, from: Vec2, by: Vec2) {
        self.app.input(Input::Down(from), self.now);
        for i in 1..=6 {
            self.pass(0.015);
            self.app.input(Input::Move(from + by * (i as f32 / 6.0)), self.now);
        }
        self.app.input(Input::Up(from + by), self.now);
        self.frame();
    }

    fn tap(&mut self, a: Act) {
        let p = self.at(&a);
        self.touch(p, Vec2::default());
    }

    fn says(&mut self, s: &str) -> bool {
        self.frame().scene.unwrap_or_default().items.iter().any(|i| matches!(i, Item::Text(t) if t.text.contains(s)))
    }
}

#[test]
fn at_rest_a_frame_is_due_only_for_the_clock() {
    for scene in ["0", "1", "3", "8", "long"] {
        let mut r = Run::new(scene);
        let f = r.pass(3.0);
        assert!(matches!(f.next, Next::At(t) if t - r.now > 9.0), "{scene}: {:?}", f.next);
        assert!(r.frame().scene == r.frame().scene);
    }
}

#[test]
fn launch_starts_a_vm_that_is_off_and_the_pill_says_so_at_once() {
    let mut r = Run::new("3");
    r.tap(Act::Start("sailfish".into()));
    assert!(r.says("starting"));
    let f = r.pass(2.0);
    assert!(matches!(f.next, Next::At(t) if (0.03..0.04).contains(&(t - r.now))), "its liquid moves, in every other frame: {:?}", f.next);
    r.pass(6.0);
    assert!(!r.says("starting"));
    r.at(&Act::Show("sailfish".into()));
    assert!(matches!(r.pass(3.0).next, Next::At(_)), "and rests");
}

#[test]
fn a_tap_that_became_a_scroll_does_nothing() {
    let mut r = Run::new("8");
    let p = r.at(&Act::Start("sailfish".into()));
    r.touch(p, vec2(0.0, -60.0));
    r.pass(1.0);
    assert!(!r.says("starting"));
    assert!(r.app.home.scroll.pos > 30.0);
    assert!(r.app.sheet.is_none());
}

#[test]
fn a_page_opens_from_the_pill_and_closes_by_back_a_pull_or_beside_it() {
    let mut r = Run::new("3");
    for way in 0..3 {
        r.tap(Act::Edit("pixelos".into()));
        r.pass(1.0);
        assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing && s.open.value == 1.0));
        match way {
            0 => r.app.input(Input::Key(Key::Back), r.now),
            1 => {
                let y = r.app.hits().iter().find(|h| h.act == Act::Nothing).unwrap().rect.y;
                r.touch(vec2(200.0, y + 12.0), vec2(0.0, 220.0));
            }
            _ => r.touch(vec2(200.0, 40.0), Vec2::default()),
        }
        r.pass(1.0);
        assert!(r.app.sheet.is_none(), "way {way}");
    }
}

#[test]
fn settings_opens_the_gtk_page_and_held_the_power_menu() {
    let mut r = Run::new("3");
    r.tap(Act::Settings);
    assert_eq!(r.app.wishes(), [Wish::Page("phone".into())]);
    let p = r.at(&Act::Settings);
    r.app.input(Input::Down(p), r.now);
    r.pass(0.7);
    assert!(r.app.sheet.is_some());
    r.app.input(Input::Up(p), r.now);
    r.pass(1.0);
    assert!(r.app.sheet.is_some() && r.app.wishes().is_empty(), "letting go is no tap");
}

#[test]
fn the_power_key_held_opens_its_menu() {
    let mut sim = Sim::new("3");
    sim.at(2.0, Script::PowerMenu);
    let mut r = Run::with(sim, NIO);
    r.pass(2.0);
    assert!(r.app.sheet.is_some());
}

#[test]
fn a_refused_start_is_short_on_the_pill_and_in_full_on_its_page() {
    let mut r = Run::with(Sim::new("8"), Screen { px: (1080, 4000), top_inset_px: 0 });
    r.tap(Act::Start("lab".into()));
    r.pass(5.0);
    assert!(r.app.toast.is_none() && r.says("didn't start") && !r.says("its disk"));
    r.tap(Act::Edit("lab".into()));
    r.pass(1.0);
    assert!(r.says("its disk"));
}

#[test]
fn behind_a_vm_nothing_is_drawn() {
    let mut r = Run::new("3");
    r.tap(Act::Show("pixelos".into()));
    let f = r.pass(3.0);
    assert!(f.scene.is_none() && f.next == Next::Idle);
    r.app.say("later".into(), false);
    r.pass(5.0);
    assert!(r.says("later"), "a message waits for who reads it");
    assert!(r.says("PixelOS"), "and it is back with the screen");
}

#[test]
fn a_flick_scrolls_to_the_last_pill_clear_of_the_buttons() {
    let mut r = Run::new("8");
    for _ in 0..4 {
        r.touch(vec2(150.0, 600.0), vec2(0.0, -300.0));
        r.pass(0.3);
    }
    r.pass(3.0);
    let (last, add) = (r.app.home.pills.last().unwrap().id.clone(), r.at(&Act::Add));
    let pill = r.app.hits().iter().find(|h| h.act == Act::Edit(last.clone())).unwrap().rect;
    assert!(pill.bottom() < add.y - 20.0, "{last} {pill:?} {add:?}");
}

#[test]
fn the_first_show_says_how_to_come_back_and_waits_until_it_is_read() {
    let mut r = Run::new("3");
    let Some(way) = crate::model::way_back() else { return };
    r.tap(Act::Show("pixelos".into()));
    assert!(r.pass(1.0).scene.is_some() && r.app.toast.is_some());
    assert!(r.pass(1.5).scene.is_none());
    r.pass(5.0);
    assert!(!r.app.toast.as_ref().is_some_and(|t| !t.over(r.now)), "not again when back");
    r.tap(Act::Show("pixelos".into()));
    assert!(r.pass(0.5).scene.is_none(), "{way}");
}

#[test]
fn a_page_and_what_is_typed_outlive_mothershipd() {
    let mut r = Run::new("3");
    r.tap(Act::Edit("pixelos".into()));
    r.pass(1.0);
    r.tap(Act::Page("name"));
    r.app.input(Input::Text("x".into()), r.now);
    r.app.feed.connected(false);
    r.app.dirty = true;
    r.pass(0.5);
    r.app.feed.connected(true);
    r.app.dirty = true;
    r.pass(0.5);
    assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing) && r.says("x") && !r.says("no VMs yet"));
}

#[test]
fn liquid_below_a_sheet_asks_for_no_frames() {
    let mut r = Run::new("3");
    r.tap(Act::Start("sailfish".into()));
    r.pass(0.5);
    r.tap(Act::Status);
    let f = r.pass(2.5);
    assert!(matches!(f.next, Next::At(t) if t - r.now > 1.0), "{:?}", f.next);
}

#[test]
fn a_closed_page_and_the_way_back_ask_for_the_clocks_form() {
    let mut r = Run::new("3");
    r.app.asks.clear();
    r.app.page_closed();
    assert!(r.app.asks.values().any(|a| matches!(a, super::Ask::Region)));
}
