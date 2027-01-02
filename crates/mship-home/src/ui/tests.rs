//! The whole App against the simulated mothershipd, and what every page's tests need for that: [`Run`], [`targets`].

use std::cell::RefCell;
use std::os::fd::BorrowedFd;
use std::rc::Rc;

use mship_core::api::{Op, Topic};
use mship_liquid::geom::{Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Item, Next};
use mship_liquid::theme::Theme;
use serde_json::Value;

use super::kit::{Act, Cx, Fx, Hit, Out};
use super::page::{Full, Page};
use super::place::Place;
use super::{App, Frame, Kind, Screen, Wall, Wish};
use crate::daemon::{Daemon, Incoming, Ticket};
use crate::input::{Input, Key};
use crate::sim::{Script, Sim};

pub const NIO: Screen = Screen { px: (1080, 2520), top_inset_px: 60 };
/// as polaris with the keyboard open
pub const SHORT: Screen = Screen { px: (1080, 1300), top_inset_px: 60 };

/// The simulation, and what was asked of it.
struct Spy(Sim, Rc<RefCell<Vec<Op>>>);

impl Daemon for Spy {
    fn request(&mut self, op: Op) -> Ticket {
        self.1.borrow_mut().push(op.clone());
        self.0.request(op)
    }
    fn poll(&mut self, now: f64) -> Vec<Incoming> {
        self.0.poll(now)
    }
    fn fd(&self) -> Option<BorrowedFd<'_>> {
        None
    }
    fn due(&self) -> Option<f64> {
        self.0.due()
    }
    fn seen(&mut self, seen: bool) {
        self.0.seen(seen)
    }
    fn manifest(&self, vm: &str) -> Value {
        self.0.manifest(vm)
    }
    fn sample(&mut self, want: crate::sample::Want) -> Option<crate::sample::Reading> {
        self.0.sample(want)
    }
    fn gauge(&mut self, what: Option<(&std::sync::Arc<crate::gauge::Gauges>, bool)>, now: f64) {
        self.0.gauge(what, now)
    }
}

/// The App, its time and its finger.
pub struct Run {
    pub app: App,
    pub now: f64,
    pub screen: Screen,
    asked: Rc<RefCell<Vec<Op>>>,
}

impl Run {
    /// A scene of the simulation, one second old.
    pub fn new(scene: &str) -> Run {
        Run::on(scene, NIO)
    }

    pub fn on(scene: &str, screen: Screen) -> Run {
        Run::with(Sim::new(scene), screen)
    }

    pub fn with(sim: Sim, screen: Screen) -> Run {
        let asked = Rc::new(RefCell::new(vec![]));
        let app = App::new(Box::new(Spy(sim, asked.clone())), Theme::default());
        let mut r = Run { app, now: 0.0, screen, asked };
        r.pass(1.0);
        r
    }

    /// The scene "3" with this page open and at rest.
    pub fn open(place: Place) -> Run {
        let mut r = Run::new("3");
        r.go(place);
        r
    }

    pub fn go(&mut self, place: Place) {
        self.act(Act::Go(place));
        self.pass(1.5);
    }

    /// A VM's own sheet.
    pub fn vm(scene: &str, vm: &str) -> Run {
        let mut r = Run::new(scene);
        r.edit(vm);
        r
    }

    pub fn edit(&mut self, vm: &str) {
        self.act(Act::Edit(vm.into()));
        self.pass(1.5);
    }

    pub fn power(&mut self) {
        self.act(Act::PowerMenu);
        self.pass(1.5);
    }

    /// As if it were touched, wherever it is.
    pub fn act(&mut self, a: Act) {
        self.app.act(a, self.now);
    }

    pub fn frame(&mut self) -> Frame {
        let wall = Wall { hour: 12, minute: (self.now / 60.0) as u8 % 60, day: crate::model::Day { weekday: 6, day: 2, month: 1 }, left_s: 60.0 - self.now % 60.0 };
        let f = self.app.frame(self.screen, self.now, wall);
        if f.scene.is_some() {
            self.app.drew();
        }
        f
    }

    /// `s` seconds, frame by frame; the last frame.
    pub fn pass(&mut self, s: f64) -> Frame {
        let end = self.now + s;
        while self.now < end {
            self.now += 1.0 / 60.0;
            self.frame();
        }
        self.frame()
    }

    /// As [`Run::pass`], in few frames: where only what comes of it matters.
    pub fn skip(&mut self, s: f64) {
        for _ in 0..(s * 10.0).ceil() as usize {
            self.now += 0.1;
            self.frame();
        }
    }

    pub fn input(&mut self, i: Input) {
        self.app.input(i, self.now);
        self.pass(0.3);
    }

    pub fn key(&mut self, k: Key) {
        self.input(Input::Key(k));
    }

    pub fn write(&mut self, s: &str) {
        self.input(Input::Text(s.into()));
    }

    /// A finger from here by that much, in 0.1 s.
    pub fn touch(&mut self, from: Vec2, by: Vec2) {
        self.app.input(Input::Down(from), self.now);
        for i in 1..=6 {
            self.pass(0.015);
            self.app.input(Input::Move(from + by * (i as f32 / 6.0)), self.now);
        }
        self.app.input(Input::Up(from + by), self.now);
        self.frame();
    }

    pub fn touch_at(&mut self, p: Vec2) {
        self.app.input(Input::Down(p), self.now);
        self.app.input(Input::Up(p), self.now);
        self.pass(0.5);
    }

    pub fn find(&self, a: &Act) -> Option<&Hit> {
        self.app.hits().iter().rev().find(|h| h.act == *a)
    }

    pub fn has(&self, a: Act) -> bool {
        self.find(&a).is_some()
    }

    /// Where it is, scrolled into view.
    pub fn at(&mut self, a: &Act) -> Rect {
        let h = self.find(a).unwrap_or_else(|| panic!("no {a:?}"));
        let (y, clip) = (h.rect.center().y, h.clip);
        if let Some(c) = clip
            && self.app.room().is_none()
        {
            let s = self.app.scroll();
            let want = (y - c.y - c.h / 2.0 + s.pos).clamp(0.0, s.max);
            s.wheel(want - s.pos);
            self.pass(0.05);
        }
        self.find(a).unwrap_or_else(|| panic!("{a:?} is gone")).rect
    }

    /// Tap it, scrolled into view first.
    pub fn tap(&mut self, a: Act) {
        let p = self.at(&a).center();
        // somebody who read the question first
        if self.app.sures.iter().any(|s| s.0 == a) {
            self.pass(0.6);
        }
        if self.app.holds.contains(&a) {
            self.app.input(Input::Down(p), self.now);
            self.pass(1.6);
            self.app.input(Input::Up(p), self.now);
            self.pass(0.5);
            return;
        }
        self.touch_at(p);
    }

    /// The slider `a` by the finger from where it is now to `k` (0..1).
    pub fn slide(&mut self, a: Act, from: f32, k: f32) {
        self.at(&a);
        let h = self.find(&a).unwrap();
        let t = h.slide.unwrap_or_else(|| panic!("{a:?} is no slider"));
        let p = vec2(t.x + t.w * from, h.rect.center().y);
        self.touch(p, vec2(t.w * (k - from), 0.0));
        self.pass(0.3);
    }

    pub fn texts(&mut self) -> Vec<String> {
        let text = |i: &Item| if let Item::Text(t) = i { Some(t.text.clone()) } else { None };
        self.frame().scene.unwrap_or_default().items.iter().filter_map(text).collect()
    }

    /// Anywhere on the screen, also below its edge. A long text is several lines: ask for a word or two.
    pub fn says(&mut self, s: &str) -> bool {
        self.texts().iter().any(|t| t.contains(s))
    }

    /// Every request since the start.
    pub fn sent(&self) -> Vec<Op> {
        self.asked.borrow().clone()
    }

    pub fn asked_for(&self, f: impl Fn(&Op) -> bool) -> usize {
        self.asked.borrow().iter().filter(|o| f(o)).count()
    }

    /// The full page that is open.
    pub fn place(&self) -> Option<Place> {
        self.app.place().cloned()
    }

    /// A sheet is open.
    pub fn sheet(&self) -> bool {
        self.app.sheet_open()
    }

    pub fn name_of(&self, id: &str) -> String {
        self.app.model.vm(id).unwrap().name.clone()
    }

    pub fn retype(&mut self, text: &str) {
        self.tap(Act::Page("name"));
        for _ in 0..50 {
            self.app.input(Input::Key(Key::Backspace), self.now);
        }
        self.write(text);
    }
}

/// Everything that can be touched on the open page or sheet is large enough, on the screen and alone, or as a whole on
/// something larger (a switch on its tile).
pub fn targets(r: &Run, what: &str) {
    let hits = r.app.hits();
    let page = hits.iter().rposition(|h| h.act == Act::Nothing).unwrap_or_else(|| panic!("{what}: no page"));
    let room = hits[page].rect;
    let own: Vec<&Hit> = hits[page + 1..].iter().filter(|h| !matches!(h.act, Act::Toast | Act::Status)).collect();
    assert!(!own.is_empty(), "{what}");
    for (i, a) in own.iter().enumerate() {
        assert!(a.rect.w >= 47.9 && a.rect.h >= 47.9, "{what}: {a:?}");
        assert!(a.rect.x >= room.x && a.rect.right() <= room.right(), "{what}: {a:?}");
        // what scrolls goes below the bar
        for b in own[i + 1..].iter().filter(|b| b.clip == a.clip) {
            let whole = a.rect.contains(vec2(b.rect.x, b.rect.y)) && a.rect.right() >= b.rect.right() && a.rect.bottom() >= b.rect.bottom();
            assert!(!a.rect.overlaps(b.rect) || (whole && a.rect.h > b.rect.h * 1.5), "{what}: {a:?} {b:?}");
        }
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
    let p = r.at(&Act::Start("sailfish".into())).center();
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
        assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing && s.up()));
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
fn settings_opens_its_page_and_held_the_power_menu() {
    let mut r = Run::new("3");
    r.tap(Act::Settings);
    r.pass(1.0);
    assert!(r.place() == Some(Place::Phone) && !r.has(Act::Settings) && r.app.wishes().is_empty());
    r.key(Key::Back);
    r.pass(1.0);
    assert!(r.place().is_none() && r.app.pages.is_empty());
    let p = r.at(&Act::Settings).center();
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
    let f = r.pass(1.0);
    assert!(f.scene.is_none() && f.next == Next::Idle);
    r.app.say("later".into(), false);
    r.pass(5.0);
    assert!(r.says("later"), "a message waits for who reads it");
    assert!(r.says("PixelOS"), "and it is back with the screen");
}

#[test]
fn the_first_picture_is_drawn_although_nobody_sees_it() {
    // as the backend asks: a scene that isn't drawn yet is still owed
    let mut app = App::new(Box::new(Sim::new("3")), Theme::default());
    let wall = Wall { hour: 12, minute: 0, day: crate::model::Day { weekday: 6, day: 2, month: 1 }, left_s: 60.0 };
    app.model.seen = false;
    app.feed.topic(Topic::Handover, serde_json::json!({"holders": {"display": "/x/pixelos"}, "assoc": {}}));
    app.learn(0.0);
    for again in [false, true] {
        if again {
            app.owe();
        }
        for _ in 0..2 {
            app.feed.topic(Topic::Handover, serde_json::json!({"holders": {"display": "/x/pixelos"}, "assoc": {}}));
            app.dirty = true;
            assert!(app.frame(NIO, 1.0, wall).scene.is_some_and(|s| !s.items.is_empty()));
            app.feed.topic(Topic::Handover, serde_json::json!({"holders": {"display": "/x/pixelos"}, "assoc": {}}));
            app.dirty = true;
        }
        app.drew();
        let f = app.frame(NIO, 1.0, wall);
        assert!(f.scene.is_none() && f.next == Next::Idle, "then it rests");
    }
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
fn the_first_show_says_how_to_come_back_and_waits_for_nothing() {
    let mut r = Run::new("3");
    let Some(way) = crate::model::way_back() else { return };
    r.app.act(Act::Show("pixelos".into()), r.now);
    assert!(r.app.toast.as_ref().is_some_and(|t| t.says(way)));
    assert!(r.pass(0.5).scene.is_none(), "the VM has the screen");
    r.pass(5.0);
    assert!(r.app.toast.is_none(), "not again when back");
    r.app.act(Act::Show("pixelos".into()), r.now);
    assert!(r.app.toast.is_none());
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
fn liquid_below_a_sheet_or_a_page_asks_for_no_frames() {
    for a in [Act::Status, Act::Settings] {
        let mut r = Run::new("3");
        r.tap(Act::Start("sailfish".into()));
        r.tap(a.clone());
        let f = r.pass(1.0);
        assert!(r.app.model.vm("sailfish").unwrap().state == crate::model::State::Starting, "it still starts");
        assert!(matches!(f.next, Next::At(t) if t - r.now > 1.0), "{a:?}: {:?}", f.next);
    }
}

// ------------------------------------------------ the sheet

/// Without the sheet's own items: what lies below it, and what is in it from its upper edge on.
fn parts(r: &mut Run) -> (Vec<Item>, Vec<Item>, f32) {
    let all = r.frame().scene.unwrap().items;
    let i = all.iter().rposition(|i| matches!(i, Item::Backdrop { .. })).expect("a sheet");
    let y = r.app.sheet.as_ref().unwrap().at.y;
    let mut own = all[i + 1..].to_vec();
    // the clock and the battery are above it
    let end = own.iter().rposition(|i| matches!(i, Item::Solid(s) if s.rect.w == 36.0 && s.rect.h == 4.0)).unwrap();
    // (what moves on a sheet that rests comes first of what follows its `Still`, in one layer; then they are drawn)
    let mut moving = own.iter().position(|i| matches!(i, Item::Still)).map(|i| own.split_off(i + 1));
    if let Some(m) = &mut moving {
        let mut depth = 0;
        let last = m.iter().position(|i| {
            depth += matches!(i, Item::Push(_)) as i32 - matches!(i, Item::Pop) as i32;
            depth == 0
        });
        m.truncate(last.map_or(0, |i| i + 1));
    }
    own.truncate(end + 1);
    own.extend(moving.into_iter().flatten());
    for i in &mut own {
        match i {
            Item::Text(t) => t.pos.y -= y,
            Item::Picture(p) => p.rect.y -= y,
            Item::Solid(s) => s.rect.y -= y,
            Item::Glass(g) => g.shapes.iter_mut().for_each(|s| s.rect.y -= y),
            Item::Push(l) => l.clip.iter_mut().for_each(|c| c.y -= y),
            Item::Graph(g) => g.rect.y -= y,
            _ => {}
        }
    }
    (all[..i].to_vec(), own, y)
}

fn close_to(a: &[Item], b: &[Item]) -> bool {
    let places = |v: &[Item]| -> Vec<(u8, f32, f32, f32, f32)> {
        let of = |n: u8, r: Rect| (n, r.x, r.y, r.w, r.h);
        // in any order: once the sheet rests, what moves on it is drawn after the rest
        let mut v: Vec<_> = v
            .iter()
            .filter_map(|i| {
                Some(match i {
                    Item::Text(t) => (1, t.pos.x, t.pos.y, t.dot, t.ink.color.a),
                    Item::Picture(p) => of(2, p.rect),
                    Item::Solid(s) => of(3, s.rect),
                    Item::Glass(g) => of(4, g.shapes[0].rect),
                    Item::Push(l) => (5, l.opacity, l.clip.map_or(0.0, |c| c.y), l.offset.x, l.offset.y),
                    Item::Graph(g) => of(6, g.rect),
                    _ => return None,
                })
            })
            .collect();
        let key = |i: &(u8, f32, f32, f32, f32)| (i.0, [i.1, i.2, i.3, i.4].map(|x| (x * 10.0).round() as i32));
        v.sort_by_key(key);
        // (in layers of its own, the same ones)
        v.dedup_by(|a, b| a.0 == 5 && key(a) == key(b));
        v
    };
    let (a, b) = (places(a), places(b));
    let near = |x: f32, y: f32| (x - y).abs() < 0.01;
    a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| a.0 == b.0 && near(a.1, b.1) && near(a.2, b.2) && near(a.3, b.3) && near(a.4, b.4))
}

/// One frame after the other (60 a second) while it moves: the sheet's upper edge in each.
fn edges(r: &mut Run, s: f64) -> Vec<f32> {
    (0..(s * 60.0) as usize)
        .map_while(|_| {
            r.now += 1.0 / 60.0;
            r.frame();
            r.app.sheet.as_ref().map(|s| s.at.y)
        })
        .collect()
}

#[test]
fn a_sheet_comes_up_as_one_piece_over_a_still_picture() {
    for a in [Act::Edit("pixelos".into()), Act::Status, Act::Add] {
        let mut r = Run::new("3");
        r.tap(Act::Start("sailfish".into()));
        r.pass(0.5);
        r.act(a.clone());
        let (below, mut own, mut y) = parts(&mut r);
        let h = r.app.sheet.as_ref().unwrap().at.h;
        assert!(y > r.app.metrics.size.y - 0.3 * h, "it begins below the screen: {y}");
        for i in 1..=21 {
            r.now += 1.0 / 60.0;
            let (b, o, now) = parts(&mut r);
            if i == 1 {
                // what it asked for when it opened is here
                own = o.clone();
            }
            assert!(b == below, "{a:?}: what lies below it moved in frame {i}");
            assert!(close_to(&o, &own), "{a:?}: its content moved in itself in frame {i}: {:?}", o.iter().zip(&own).find(|(a, b)| !close_to(&[(*a).clone()], &[(*b).clone()])));
            assert!(now <= y, "{a:?}: {now} after {y}");
            y = now;
        }
        assert!(r.app.sheet.as_ref().unwrap().up(), "{a:?}: there in 0.35 s");
        let f = r.pass(0.1);
        assert!(!matches!(f.next, Next::Now), "{a:?}: it rests, and so does the liquid below it");
        // down again: the same picture until the last frame
        r.input(Input::Key(Key::Back));
        for _ in 0..30 {
            r.now += 1.0 / 60.0;
            let all = r.frame().scene.unwrap().items;
            let Some(i) = all.iter().rposition(|i| matches!(i, Item::Backdrop { .. })) else { break };
            assert!(all[..i] == below[..]);
        }
        assert!(r.app.sheet.is_none() && r.says("PixelOS"));
    }
}

#[test]
fn a_sheet_goes_down_in_its_time() {
    let mut r = Run::vm("3", "pixelos");
    r.input(Input::Key(Key::Back));
    let y = edges(&mut r, 0.5);
    assert!(y.len() <= 14 && y.windows(2).all(|w| w[1] >= w[0]), "{y:?}");
}

/// A finger on the sheet: down, then moves by `d` a frame for `n` frames.
fn drag(r: &mut Run, from: Vec2, d: f32, n: usize) -> Vec2 {
    let mut p = from;
    r.app.input(Input::Down(p), r.now);
    for _ in 0..n {
        r.now += 1.0 / 60.0;
        p.y += d;
        r.app.input(Input::Move(p), r.now);
        r.frame();
    }
    p
}

#[test]
fn a_sheet_hangs_on_the_finger_and_a_third_of_it_or_a_flick_closes_it() {
    let open = || Run::vm("3", "pixelos");
    let top = open().app.sheet.as_ref().unwrap().at;
    for from in [vec2(196.0, top.y + 10.0), vec2(196.0, top.y + top.h * 0.5)] {
        let mut r = open();
        let p = drag(&mut r, from, 4.0, 5);
        let was = r.app.sheet.as_ref().unwrap().at.y;
        r.app.input(Input::Move(p + vec2(0.0, 57.0)), r.now);
        r.frame();
        assert!((r.app.sheet.as_ref().unwrap().at.y - was - 57.0).abs() < 0.1, "one to one");
        // never higher than it stands
        r.app.input(Input::Move(p - vec2(0.0, 300.0)), r.now);
        r.frame();
        assert!((r.app.sheet.as_ref().unwrap().at.y - top.y).abs() < 0.01);
        r.app.input(Input::Up(p), r.now);
    }
    let from = vec2(196.0, top.y + 10.0);
    for (part, rests, goes) in [(0.25, true, false), (0.45, true, true), (0.12, false, true)] {
        let mut r = open();
        let n = if rests { 30 } else { 5 };
        let p = drag(&mut r, from, top.h * part / n as f32, n);
        if rests {
            r.pass(0.1);
        }
        r.app.input(Input::Up(p), r.now);
        let y = edges(&mut r, 0.5);
        assert_eq!(r.app.sheet.is_none(), goes, "{part}");
        let on = |w: &[f32]| if goes { w[1] >= w[0] - 0.01 } else { w[1] <= w[0] + 0.01 };
        assert!(y.windows(2).all(on), "{part}: {y:?}");
    }
}

#[test]
fn a_flick_hands_its_speed_to_the_sheet() {
    let mut r = Run::vm("3", "pixelos");
    let top = r.app.sheet.as_ref().unwrap().at;
    let p = drag(&mut r, vec2(196.0, top.y + 10.0), 25.0, 5);
    let was = r.app.sheet.as_ref().unwrap().at.y;
    r.app.input(Input::Up(p), r.now);
    let y = edges(&mut r, 0.05);
    assert!((y[0] - was - 25.0).abs() < 9.0, "{was} {y:?}");
}

#[test]
fn a_sheet_is_caught_on_its_way_and_goes_on_from_there() {
    for closes in [false, true] {
        let mut r = Run::new("3");
        r.edit("pixelos");
        r.pass(1.0);
        let top = r.app.sheet.as_ref().unwrap().at;
        r.app.input(Input::Key(Key::Back), r.now);
        if !closes {
            r.pass(1.0);
            r.act(Act::Edit("pixelos".into()));
            r.frame();
        }
        edges(&mut r, 0.07);
        let p = vec2(200.0, r.app.sheet.as_ref().unwrap().at.y + 60.0);
        r.app.input(Input::Down(p), r.now);
        r.app.input(Input::Move(p - vec2(0.0, 4.0)), r.now);
        r.frame();
        let at = r.app.sheet.as_ref().unwrap().at.y;
        assert!(edges(&mut r, 0.2).iter().all(|y| (*y - at).abs() < 0.01), "the finger has it");
        r.app.input(Input::Move(p - vec2(0.0, 24.0)), r.now);
        r.frame();
        assert!((r.app.sheet.as_ref().unwrap().at.y - (at - 20.0).max(top.y)).abs() < 0.1);
        // upwards with a flick: it comes, also one that was on its way out
        for i in 1..=5 {
            r.now += 1.0 / 60.0;
            r.app.input(Input::Move(p - vec2(0.0, 24.0 + 20.0 * i as f32)), r.now);
            r.frame();
        }
        r.app.input(Input::Up(p - vec2(0.0, 124.0)), r.now);
        r.pass(0.5);
        assert!(r.app.sheet.as_ref().is_some_and(|s| s.up()), "{closes}");
    }
}

#[test]
fn a_touch_alone_stops_no_sheet_on_its_way() {
    let (mut a, mut b) = (Run::new("3"), Run::new("3"));
    for r in [&mut a, &mut b] {
        r.act(Act::Edit("pixelos".into()));
        r.frame();
        edges(r, 0.1);
    }
    b.app.input(Input::Down(vec2(200.0, 780.0)), b.now);
    assert_eq!(edges(&mut a, 0.1), edges(&mut b, 0.1));
}

#[test]
fn two_taps_open_one_sheet_and_touch_nothing_in_it() {
    for a in [Act::Edit("pixelos".into()), Act::Add, Act::Status] {
        let mut r = Run::new("3");
        let p = r.at(&a).center();
        for gap in [0.02, 0.09] {
            r.app.input(Input::Down(p), r.now);
            r.pass(0.03);
            r.app.input(Input::Up(p), r.now);
            r.pass(gap);
        }
        r.pass(1.0);
        let s = r.app.sheet.as_ref().unwrap();
        assert!(s.up() && s.serial == 1 && r.sent().iter().all(|o| !matches!(o, Op::VmStop { .. } | Op::VmSleep { .. })), "{a:?}");
    }
}

#[test]
fn from_sheet_to_sheet_the_sheet_stays() {
    let mut r = Run::new("3");
    r.tap(Act::Add);
    r.pass(1.0);
    let (was, h) = (r.app.sheet.as_ref().unwrap().at.y, r.app.sheet.as_ref().unwrap().at.h);
    r.act(Act::Status);
    let y = edges(&mut r, 0.4);
    let end = r.app.sheet.as_ref().unwrap().at;
    assert!((end.h - h).abs() > 20.0 && end.bottom() == r.app.metrics.size.y && r.says("Power off"));
    assert!(y.windows(2).all(|w| (w[1] - w[0]) * (end.y - was) >= 0.0) && (y[0] - was).abs() < (end.y - was).abs() * 0.4, "{was} {y:?}");
    let scene = r.frame().scene.unwrap();
    assert_eq!(scene.items.iter().filter(|i| matches!(i, Item::Backdrop { .. })).count(), 1);
}

#[test]
fn a_question_in_a_sheet_fades_in_and_its_height_flows() {
    let mut r = Run::vm("3", "sailfish");
    let old = r.app.sheet.as_ref().unwrap().at;
    r.act(Act::Page("remove"));
    let mut last = old.y;
    for i in 0..22 {
        r.now += 1.0 / 60.0;
        let all = r.frame().scene.unwrap().items;
        let y = r.app.sheet.as_ref().unwrap().at.y;
        assert!(y >= last - 0.01 && y - last < 60.0, "{last} {y}");
        last = y;
        let has = |s: &str| all.iter().any(|i| matches!(i, Item::Text(t) if t.text.contains(s)));
        assert!(has("Hardware") == (i < 8) && has("Remove Sailfish"), "frame {i}: what was there fades");
    }
    assert!(last > old.y + 40.0);
}

#[test]
fn the_keyboard_lifts_the_sheet_on_its_own_curve() {
    let mut r = Run::vm("3", "sailfish");
    let low = r.app.sheet.as_ref().unwrap().at.bottom();
    let mut top = r.app.sheet.as_ref().unwrap().at.y;
    r.act(Act::Page("name"));
    let mut last = low;
    for _ in 0..25 {
        r.now += 1.0 / 60.0;
        r.frame();
        let b = r.app.sheet.as_ref().unwrap().at.bottom();
        assert!(b <= last + 0.01 && last - b < 90.0, "{last} {b}");
        let y = r.app.sheet.as_ref().unwrap().at.y;
        assert!(y >= top - 0.01, "the sheet gets lower, so its upper edge only goes down: {top} {y}");
        top = y;
        last = b;
    }
    assert_eq!(r.app.keyboard(), Some(Kind::Text));
    let free = r.app.metrics.size.y - r.app.keyboard.height(&r.app.metrics);
    assert!((last - free).abs() < 0.1, "it stands on the keyboard: {last} {free}");
    // both go together
    r.touch_at(vec2(200.0, 20.0));
    r.pass(0.5);
    assert!(r.app.sheet.is_none() && r.app.keyboard().is_none());
    assert!(!matches!(r.pass(0.5).next, Next::Now));
}

#[test]
fn keys_of_our_own_keyboard_write_into_the_field_and_touch_nothing_below() {
    let mut r = Run::vm("3", "sailfish");
    r.retype("");
    r.pass(1.0);
    let b = r.app.metrics.size.y;
    // somewhere among the letters
    for x in [60.0, 200.0, 330.0] {
        r.touch_at(vec2(x, b - 150.0));
    }
    r.tap(Act::Page("save"));
    r.pass(1.0);
    let name = r.name_of("sailfish");
    assert!(name.chars().count() == 3 && name.chars().all(char::is_alphabetic), "{name:?}");
}

#[test]
fn the_home_key_held_closes_everything_and_what_is_open_is_told() {
    let keys = |n: u64| serde_json::json!({"power_menu": 0, "home": n});
    let mut r = Run::new("3");
    assert!(!r.app.inside());
    r.app.feed.topic(Topic::Keys, keys(4));
    assert!(!r.app.feed.take_home(), "the first value is only remembered");
    r.edit("pixelos");
    r.pass(1.0);
    assert!(r.app.inside());
    r.go(Place::VmHardware("pixelos".into()));
    r.act(Act::Status);
    r.pass(1.0);
    assert!(r.app.inside());
    r.app.feed.topic(Topic::Keys, keys(5));
    assert!(r.app.feed.take_home());
    r.app.go_home();
    assert!(!r.app.inside());
    r.pass(1.0);
    assert!(r.app.sheet.is_none() && r.app.pages.is_empty() && r.has(Act::Settings));
}

// ------------------------------------------------ stopping from a pill

fn ask(id: &str) -> Act {
    Act::AskStop(id.into())
}

fn stop(id: &str) -> Act {
    Act::Stop(id.into())
}

fn stops(r: &Run) -> usize {
    r.asked_for(|o| matches!(o, Op::VmStop { .. }))
}

#[test]
fn a_pill_asks_before_it_stops_its_vm_awake_or_asleep() {
    for id in ["pixelos", "ubuntu"] {
        let mut r = Run::new("3");
        r.tap(ask(id));
        assert!(r.says("Stop?") && stops(&r) == 0 && !r.sheet(), "{id}");
        r.tap(stop(id));
        assert!(stops(&r) == 1 && r.says("stopping") && !r.says("Stop?") && !r.has(ask(id)) && !r.has(stop(id)), "{id} {:?}", r.texts());
        r.pass(5.0);
        assert!(r.has(Act::Start(id.into())) && !r.has(ask(id)), "{id} is off");
        assert!(matches!(r.pass(3.0).next, Next::At(t) if t - r.now > 1.0), "and its pill rests");
    }
}

#[test]
fn only_what_runs_has_a_stop_button() {
    let r = Run::new("states");
    for (id, can) in [("pixelos", true), ("ubuntu", true), ("sailfish", false), ("debian", false), ("ubuntu-touch", false), ("work", false), ("kids", false)] {
        assert_eq!(r.has(ask(id)), can, "{id}");
    }
}

#[test]
fn the_question_goes_by_itself_by_back_and_by_a_touch_elsewhere() {
    for way in 0..4 {
        let mut r = Run::new("3");
        r.tap(ask("pixelos"));
        match way {
            0 => {
                r.pass(2.2);
                assert!(r.says("Stop?"), "3 s are not over");
                r.pass(0.6);
            }
            1 => r.key(Key::Back),
            2 => r.touch_at(vec2(200.0, 700.0)),
            // its own pill beside the question
            _ => {
                let p = r.app.hits().iter().find(|h| h.act == Act::Nothing).unwrap().rect;
                r.touch_at(vec2(p.x + 50.0, p.center().y));
            }
        }
        r.pass(0.7);
        assert!(!r.says("Stop?") && r.has(ask("pixelos")) && stops(&r) == 0 && !r.sheet(), "way {way}");
    }
}

#[test]
fn a_double_tap_stops_nothing() {
    let mut r = Run::new("3");
    let p = r.at(&ask("pixelos")).center();
    for _ in 0..2 {
        r.app.input(Input::Down(p), r.now);
        r.pass(0.05);
        r.app.input(Input::Up(p), r.now);
        r.pass(0.05);
    }
    r.pass(0.5);
    assert!(stops(&r) == 0 && r.says("Stop?"), "it still asks");
    r.touch_at(p);
    assert_eq!(stops(&r), 1, "the same place, a moment later");
}

#[test]
fn one_pill_at_a_time_asks() {
    let mut r = Run::new("3");
    r.tap(ask("pixelos"));
    r.tap(ask("ubuntu"));
    assert!(r.has(ask("pixelos")) && r.has(stop("ubuntu")) && !r.has(stop("pixelos")));
    r.pass(0.5);
    assert_eq!(r.texts().iter().filter(|t| *t == "Stop?").count(), 1);
}

#[test]
fn a_refused_stop_says_why_and_the_button_is_there_again() {
    let mut r = Run::new("errors");
    let id = r.app.model.vms.iter().find(|v| v.running).unwrap().id.clone();
    r.tap(ask(&id));
    r.tap(stop(&id));
    r.pass(1.0);
    assert!(r.app.toast.is_some() && r.has(ask(&id)) && !r.says("stopping"), "{:?}", r.texts());
}

#[test]
fn a_vm_that_does_not_stop_says_so_and_can_be_asked_again() {
    let mut r = Run::new("1");
    let list = |busy: Option<&str>, last: Option<&str>| {
        let v = serde_json::json!({"vm": "pixelos", "name": "PixelOS", "manifest": true, "running": true, "busy": busy, "last_stop": last,
            "display_mode": null, "output": "", "workspace": 1, "memory_mb": null});
        serde_json::json!({"vms": [v]})
    };
    for (busy, last) in [(Some("stopping"), None), (None, Some("failed"))] {
        r.app.feed.topic(Topic::Vms, list(busy, last));
        r.app.dirty = true;
        r.pass(1.5);
        assert_eq!(r.has(ask("pixelos")), busy.is_none());
    }
    assert!(r.says("didn't stop") && r.has(Act::Show("pixelos".into())));
    r.tap(ask("pixelos"));
    assert!(r.says("Stop?") && !r.has(Act::Start("pixelos".into())));
}

#[test]
fn a_pill_that_asks_keeps_its_targets_apart() {
    for scene in ["3", "long"] {
        let mut r = Run::new(scene);
        let id = r.app.model.vms.iter().find(|v| v.running).unwrap().id.clone();
        for asks in [false, true] {
            if asks {
                r.tap(ask(&id));
            }
            let own = [Act::Edit(id.clone()), if asks { stop(&id) } else { ask(&id) }, Act::Show(id.clone())].map(|a| r.find(&a).unwrap().clone());
            for (i, a) in own.iter().enumerate() {
                assert!(a.rect.w >= 47.9 && a.rect.h >= 47.9, "{a:?}");
                // in every spot of it, it is what the finger hits
                for k in [vec2(0.5, 0.05), vec2(0.5, 0.95), vec2(0.05, 0.5), vec2(0.95, 0.5)] {
                    let p = vec2(a.rect.x + a.rect.w * k.x, a.rect.y + a.rect.h * k.y);
                    assert!(own.iter().enumerate().all(|(j, b)| i == j || !b.at(p)), "{a:?} {p:?}");
                }
            }
        }
        let name = r.app.model.vm(&id).unwrap().name.clone();
        let first = name.split(' ').next().unwrap();
        assert!(r.says(first), "the name stays");
    }
}

// ------------------------------------------------ full pages

/// A page with one of everything: fields far down, a slider, a question, an answer to wait for.
#[derive(Default)]
struct Demo {
    log: Rc<RefCell<Vec<String>>>,
    fixed: bool,
    /// the field has the focus
    typing: bool,
    /// it goes back in itself once
    inner: bool,
}

struct Ask;

impl Page for Demo {
    fn draw(&mut self, _cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let item = |n: f32| rect(at.x, at.y + 100.0 * n, at.w, 60.0);
        if self.fixed {
            out.hit(item(1.0), false, Act::Page("own"));
            return 0.0;
        }
        out.slide(item(0.0), rect(at.x + 20.0, at.y, at.w - 40.0, 60.0), Act::Page("level"));
        out.hit(item(1.0), false, Act::Page("ask"));
        out.hit(item(12.0), false, Act::Page("field"));
        if self.typing {
            out.focus = Some(item(12.0));
        }
        1300.0
    }
    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("ask") => fx.sheet(Ask),
            Act::Page("field") => {
                self.typing = true;
                fx.wish(Wish::Keyboard(Some(Kind::Text)));
            }
            _ => {}
        }
        self.log.borrow_mut().push(format!("{a:?}"));
    }
    fn slide(&mut self, _cx: &Cx, _a: &Act, k: f32, end: bool, _fx: &mut Fx) {
        self.log.borrow_mut().push(format!("{k:.1} {end}"));
    }
    fn back(&mut self, _cx: &Cx, _fx: &mut Fx) -> bool {
        std::mem::take(&mut self.inner)
    }
    fn answer(&mut self, _cx: &Cx, name: &'static str, _r: Result<Value, String>, _fx: &mut Fx) {
        self.log.borrow_mut().push(name.into());
    }
    fn closed(&mut self, _fx: &mut Fx) {
        self.log.borrow_mut().push("closed".into());
    }
    fn topics(&self) -> &'static [Topic] {
        &[Topic::Cpu, Topic::Host]
    }
    fn fixed(&self) -> bool {
        self.fixed
    }
    fn finger(&mut self, _cx: &Cx, i: &Input, _fx: &mut Fx) {
        self.log.borrow_mut().push(format!("{i:?}").chars().take_while(|c| c.is_alphabetic()).collect());
    }
}

impl Page for Ask {
    fn draw(&mut self, _cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        out.hit(rect(at.x, at.y, at.w, 60.0), false, Act::Page("yes"));
        60.0
    }
    fn act(&mut self, _cx: &Cx, _a: &Act, fx: &mut Fx) {
        fx.down(Act::Of("answer", "42".into()));
        fx.close = true;
    }
}

/// Over the home screen, at rest; what the page says it got.
fn demo(d: Demo) -> (Run, Rc<RefCell<Vec<String>>>) {
    let (mut r, log) = (Run::new("3"), d.log.clone());
    r.app.serial += 1;
    r.app.pages.push(Full::new(Box::new(d), Place::About, r.app.serial, None));
    r.pass(1.5);
    (r, log)
}

#[test]
fn pages_lie_over_each_other_and_back_goes_one_level_up() {
    let mut r = Run::open(Place::Phone);
    r.app.pages[0].scroll.wheel(50.0);
    r.go(Place::Region);
    r.go(Place::Zones);
    assert!(r.says("Time zone") && !r.says("Region & time") && !r.says("PixelOS"), "what is covered isn't drawn: {:?}", r.texts());
    r.tap(Act::Back);
    r.pass(1.0);
    assert!(r.place() == Some(Place::Region) && r.app.pages.len() == 2);
    r.key(Key::Back);
    r.pass(1.0);
    assert!(r.place() == Some(Place::Phone) && r.app.pages[0].scroll.pos == 50.0, "as it was");
    // the same page again is the one that is there
    r.go(Place::Region);
    r.go(Place::Zones);
    r.go(Place::Phone);
    assert!(r.app.pages.len() == 1 && r.place() == Some(Place::Phone));
}

#[test]
fn back_twice_in_a_hurry_goes_two_levels_up_and_a_page_can_open_while_one_leaves() {
    let mut r = Run::open(Place::Phone);
    r.go(Place::Region);
    r.app.input(Input::Key(Key::Back), r.now);
    r.pass(0.1);
    r.app.input(Input::Key(Key::Back), r.now);
    r.pass(0.05);
    assert!(r.place().is_none() && r.says("PixelOS") && r.has(Act::Settings));
    r.act(Act::Go(Place::Store));
    r.pass(1.5);
    assert!(r.place() == Some(Place::Store) && r.app.pages.len() == 1);
}

#[test]
fn the_home_screen_never_shines_through_a_page_on_its_way() {
    let mut r = Run::new("3");
    for a in [Act::Go(Place::Region), Act::Back] {
        r.act(a);
        for _ in 0..90 {
            r.now += 1.0 / 60.0;
            let all = r.frame().scene.unwrap().items;
            let says = |s: &str| all.iter().any(|i| matches!(i, Item::Text(t) if t.text == s));
            let slab = all.iter().any(|i| matches!(i, Item::Glass(g) if g.shapes[0].rect.w > 700.0));
            assert_eq!(says("mothershipOS") && says("Region & time"), slab);
        }
    }
}

#[test]
fn a_swipe_from_the_left_edge_takes_the_page_along() {
    let mut r = Run::open(Place::Phone);
    r.touch(vec2(6.0, 400.0), vec2(40.0, 0.0));
    r.pass(0.3);
    assert!(r.place().is_some(), "not far enough");
    r.pass(1.0);
    assert!(r.app.pages[0].covers());
    r.app.input(Input::Down(vec2(6.0, 400.0)), r.now);
    for x in [50.0, 150.0, 250.0] {
        r.app.input(Input::Move(vec2(x, 410.0)), r.now);
        r.pass(0.1);
    }
    assert!((r.app.pages[0].open.value - (1.0 - 244.0 / 393.0)).abs() < 0.01 && r.says("PixelOS"), "it hangs on the finger");
    r.app.input(Input::Up(vec2(250.0, 410.0)), r.now);
    r.pass(1.0);
    assert!(r.app.pages.is_empty());
    // the same way elsewhere is no way back
    let mut r = Run::open(Place::Phone);
    r.touch(vec2(100.0, 400.0), vec2(250.0, 0.0));
    r.pass(1.0);
    assert!(r.place().is_some());
}

#[test]
fn a_page_that_goes_back_in_itself_stays() {
    for swipe in [false, true] {
        let (mut r, _) = demo(Demo { inner: true, ..Demo::default() });
        if swipe { r.touch(vec2(6.0, 400.0), vec2(300.0, 0.0)) } else { r.key(Key::Back) }
        r.pass(1.0);
        assert!(r.app.pages.len() == 1 && r.app.pages[0].covers());
        r.key(Key::Back);
        r.pass(1.0);
        assert!(r.app.pages.is_empty());
    }
}

#[test]
fn a_slider_follows_the_finger_and_only_level_drags_are_its() {
    let (mut r, log) = demo(Demo::default());
    r.slide(Act::Page("level"), 0.2, 0.8);
    let said = log.take();
    assert!(said.len() > 3 && said.last().unwrap() == "0.8 true" && said[..said.len() - 1].iter().all(|s| s.ends_with("false")), "{said:?}");
    assert_eq!(r.app.pages[0].scroll.pos, 0.0);
    r.tap(Act::Page("level"));
    assert_eq!(log.take(), ["0.5 true"], "a tap sets it");
    let p = r.at(&Act::Page("level")).center();
    r.touch(p, vec2(5.0, -80.0));
    assert!(log.take().is_empty() && r.app.pages[0].scroll.pos > 30.0, "up and down scrolls");
}

#[test]
fn what_a_sheet_decides_gets_to_the_page_below() {
    let (mut r, log) = demo(Demo::default());
    r.tap(Act::Page("ask"));
    r.pass(1.0);
    assert!(r.sheet() && log.take() == ["Page(\"ask\")"]);
    targets(&r, "the question");
    r.tap(Act::Page("yes"));
    r.pass(1.0);
    assert!(!r.sheet() && r.app.sheet.is_none() && r.place().is_some());
    assert_eq!(log.take(), ["Of(\"answer\", \"42\")"]);
}

#[test]
fn the_field_stays_in_sight_when_the_keyboard_comes() {
    let (mut r, _) = demo(Demo::default());
    r.tap(Act::Page("field"));
    r.screen = SHORT;
    r.pass(1.5);
    let seen = |r: &Run| {
        let f = r.find(&Act::Page("field")).unwrap().rect;
        f.y > 90.0 && f.bottom() < r.app.metrics.size.y
    };
    assert!(seen(&r), "{:?}", r.find(&Act::Page("field")));
    // scrolled away by hand it stays away, until something is typed
    r.touch(vec2(200.0, 200.0), vec2(0.0, 250.0));
    r.pass(1.0);
    assert!(!seen(&r));
    r.write("a");
    r.pass(1.0);
    assert!(seen(&r));
}

#[test]
fn a_fixed_page_gets_the_finger_but_for_its_own_buttons_and_the_edge() {
    let (mut r, log) = demo(Demo { fixed: true, ..Demo::default() });
    r.touch(vec2(200.0, 500.0), vec2(0.0, -100.0));
    let said = log.take();
    assert!(said[0] == "Down" && said[1] == "Move" && said.last().unwrap() == "Up", "{said:?}");
    r.tap(Act::Page("own"));
    assert_eq!(log.take(), ["Page(\"own\")"]);
    r.app.input(Input::Down(vec2(200.0, 500.0)), r.now);
    r.app.input(Input::Cancel, r.now);
    assert_eq!(log.take(), ["Down", "Cancel"]);
    r.touch(vec2(5.0, 500.0), vec2(300.0, 0.0));
    r.pass(1.0);
    assert_eq!(log.take(), ["Down", "Cancel", "closed"]);
    assert!(r.app.pages.is_empty());
}

#[test]
fn its_own_topics_are_subscribed_only_while_it_is_open_and_seen() {
    let (mut r, _) = demo(Demo::default());
    let on = || Op::Subscribe { topics: vec![Topic::Cpu] };
    let off = || Op::Unsubscribe { topics: vec![Topic::Cpu] };
    let subs = |r: &Run| r.sent().into_iter().filter(|o| matches!(o, Op::Subscribe { .. } | Op::Unsubscribe { .. })).collect::<Vec<_>>();
    assert_eq!(subs(&r), [on()]);
    r.act(Act::Show("pixelos".into()));
    r.pass(1.0);
    assert_eq!(subs(&r), [on(), off()], "a VM has the screen");
    r.pass(4.0);
    assert_eq!(subs(&r), [on(), off(), on()]);
    assert!(r.place() == Some(Place::About) && r.app.pages[0].covers(), "and it is there as it was");
    r.go(Place::Store);
    assert_eq!(subs(&r).last(), Some(&off()), "another page covers it");
    r.key(Key::Back);
    r.pass(1.0);
    r.key(Key::Back);
    r.pass(1.0);
    assert_eq!(subs(&r)[4..], [on(), off()]);
}

#[test]
fn an_answer_finds_its_page_below_others_and_none_when_it_is_closed() {
    let (mut r, log) = demo(Demo::default());
    let serial = r.app.serial;
    r.app.request(Op::WifiStatus, super::Ask::Page(serial, "wifi", false));
    r.go(Place::Store);
    assert_eq!(log.take(), ["wifi"]);
    r.act(Act::Go(Place::About));
    r.pass(1.0);
    r.app.request(Op::WifiStatus, super::Ask::Page(serial, "wifi", false));
    r.app.input(Input::Key(Key::Back), r.now);
    r.pass(1.0);
    assert_eq!(log.take(), ["closed"]);
}

#[test]
fn the_page_of_a_vm_that_is_removed_goes_too() {
    let mut r = Run::vm("3", "sailfish");
    r.tap(Act::Page("hardware"));
    r.pass(1.0);
    assert!(r.place().is_some());
    r.app.request(Op::VmRemove { vm: "sailfish".into() }, super::Ask::Quiet);
    r.pass(5.0);
    assert!(r.app.pages.is_empty() && r.app.sheet.is_none());
}

#[test]
fn the_phones_sheet_opens_over_a_page_and_leaves_it_there() {
    let mut r = Run::open(Place::Region);
    r.tap(Act::Status);
    r.pass(1.0);
    assert!(r.sheet() && r.says("Power off"));
    r.key(Key::Back);
    r.pass(1.0);
    assert!(!r.sheet() && r.place() == Some(Place::Region));
}

#[test]
fn a_page_at_rest_asks_for_no_frames_and_every_target_is_large() {
    for place in [Place::Phone, Place::Region, Place::Terminal, Place::VmHardware("pixelos".into())] {
        for screen in [NIO, Screen { px: (480, 800), top_inset_px: 0 }] {
            let mut r = Run::on("3", screen);
            r.go(place.clone());
            targets(&r, &format!("{place:?}"));
            assert!(matches!(r.pass(2.0).next, Next::At(_) | Next::Idle), "{place:?}");
        }
    }
}

// ------------------------------------------------ what confirms something

/// Three taps at one point, `gap` s from one to the next.
fn hammer(r: &mut Run, p: Vec2, gap: f64) {
    for _ in 0..3 {
        r.app.input(Input::Down(p), r.now);
        r.pass(0.03);
        r.app.input(Input::Up(p), r.now);
        r.pass(gap - 0.03);
    }
    r.skip(1.0);
}

/// Whatever opens a question: taps at the same place never answer it, at no size of the interface.
fn no_taps_confirm(what: &str, open: impl Fn(&mut Run), ask: Act, sends: impl Fn(&Op) -> bool) {
    no_taps_confirm_in("3", what, open, ask, sends);
}

fn no_taps_confirm_in(scene: &str, what: &str, open: impl Fn(&mut Run), ask: Act, sends: impl Fn(&Op) -> bool) {
    use crate::keep::{Keep, Size};
    for size in [Size::Small, Size::Normal, Size::Large] {
        for (gap, across) in [(0.05, 0.5), (0.1, 0.1), (0.3, 0.9), (0.5, 0.5)] {
            let mut r = Run::new(scene);
            let mut keep = Keep::default();
            keep.set_size(size);
            r.app.set_keep(keep);
            r.pass(0.1);
            open(&mut r);
            r.skip(1.0);
            let b = r.at(&ask);
            r.skip(0.6);
            hammer(&mut r, vec2(b.x + b.w * across, b.center().y), gap);
            assert_eq!(r.sent().iter().filter(|o| sends(o)).count(), 0, "{what}, {size:?}: three taps every {gap} s");
        }
    }
}

#[test]
fn no_taps_confirm_remove_or_repair() {
    let open = |r: &mut Run| r.edit("sailfish");
    no_taps_confirm("remove", open, Act::Page("remove"), |o| matches!(o, Op::VmRemove { .. }));
    no_taps_confirm("repair", open, Act::Page("repair"), |o| matches!(o, Op::VmRepair { .. }));
}

#[test]
fn no_taps_confirm_restart_or_power_off() {
    for act in ["reboot", "off"] {
        no_taps_confirm(act, |r| { r.tap(Act::Status); }, Act::Page(act), |o| matches!(o, Op::Reboot | Op::PowerOff));
    }
}

#[test]
fn no_taps_stop_a_vm() {
    no_taps_confirm("the pill", |_| {}, ask("pixelos"), |o| matches!(o, Op::VmStop { .. }));
    no_taps_confirm("its sheet", |_| {}, Act::Edit("pixelos".into()), |o| matches!(o, Op::VmStop { .. }));
}

#[test]
fn no_taps_switch_wifi_or_ssh_off() {
    let off = |o: &Op| matches!(o, Op::WifiRadio { on: false } | Op::WifiDisconnect);
    no_taps_confirm("Wi-Fi's page", |r| r.go(Place::Wifi), Act::Page("radio"), off);
    no_taps_confirm("the tile", |r| r.go(Place::Phone), Act::Page("radio"), off);
    no_taps_confirm("disconnect", |r| r.go(Place::Wifi), Act::Page("leave"), off);
    no_taps_confirm("SSH", |r| r.go(Place::Ssh), Act::Page("enabled"), |o| matches!(o, Op::SshSet { .. }));
}

#[test]
fn no_taps_forget_a_network_or_a_device() {
    let wifi = |r: &mut Run| {
        r.go(Place::Wifi);
        r.pass(3.0);
    };
    no_taps_confirm("a network", wifi, Act::Of("forget", "Cabin".into()), |o| matches!(o, Op::WifiForget { .. }));
    let mac = {
        let r = Run::open(Place::Bluetooth);
        r.app.hits().iter().find_map(|h| if let Act::Of("forget-ask", m) = &h.act { Some(m.clone()) } else { None }).expect("one that is paired")
    };
    no_taps_confirm("a device", |r| r.go(Place::Bluetooth), Act::Of("forget-ask", mac), |o| matches!(o, Op::BtRemove { .. }));
}

#[test]
fn no_taps_take_hardware_that_is_used() {
    let take = |o: &Op| matches!(o, Op::HandoverAssign { owner, .. } if owner == "host");
    no_taps_confirm("everything", |r| r.go(Place::Hardware), Act::Page("everything"), take);
}

#[test]
fn no_taps_install_or_update() {
    let install = |o: &Op| matches!(o, Op::StoreInstall { .. });
    no_taps_confirm("the + button", |_| {}, Act::Add, install);
    no_taps_confirm_in("states", "a VM with an update", |_| {}, Act::Edit("sailfish".into()), install);
}

#[test]
fn no_taps_confirm_with_the_keyboard_up() {
    let typing = |r: &mut Run, vm: &str| {
        r.edit(vm);
        r.tap(Act::Page("name"));
        r.pass(1.0);
        assert!(r.app.keyboard().is_some());
    };
    // what stands there when the field is gone: Stop, Repair, Remove
    let gone = |o: &Op| matches!(o, Op::VmStop { .. } | Op::VmRemove { .. } | Op::VmRepair { .. } | Op::StoreInstall { .. });
    for act in ["save", "cancel"] {
        no_taps_confirm("off, typing its name", |r| typing(r, "sailfish"), Act::Page(act), gone);
        no_taps_confirm("running, typing its name", |r| typing(r, "pixelos"), Act::Page(act), gone);
    }
}

#[test]
fn every_way_to_switch_wifi_off_asks_while_ssh_runs_over_it() {
    for place in [Place::Wifi, Place::Phone] {
        let mut r = Run::open(place);
        r.tap(Act::Page("radio"));
        r.pass(1.0);
        assert!(r.says("Switch Wi-Fi off?") && !r.sent().contains(&Op::WifiRadio { on: false }), "{:?}", r.texts());
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert_eq!(r.asked_for(|o| *o == Op::WifiRadio { on: false }), 1);
        // on again is nothing to ask about
        r.tap(Act::Page("radio"));
        r.pass(1.0);
        assert!(!r.sheet() && r.sent().contains(&Op::WifiRadio { on: true }));
    }
}

#[test]
fn what_is_gone_for_good_is_held_and_taken_back_by_letting_go() {
    let begin = || {
        let mut r = Run::vm("3", "sailfish");
        r.pass(2.0);
        r.tap(Act::Page("remove"));
        r.pass(1.0);
        assert!(r.says("Hold to remove"));
        let b = r.find(&Act::Page("remove-yes")).unwrap().rect;
        r.app.input(Input::Down(b.center()), r.now);
        (r, b)
    };
    let gone = |r: &Run| r.sent().iter().filter(|o| matches!(o, Op::VmRemove { .. })).count();
    let (mut r, b) = begin();
    r.pass(1.4);
    assert!(r.app.touch.held > 0.9 && gone(&r) == 0);
    r.app.input(Input::Up(b.center()), r.now);
    r.pass(3.0);
    assert!(gone(&r) == 0 && r.app.touch.held == 0.0 && r.has(Act::Page("remove-yes")), "let go too soon");
    // off it, and back on it: that is another touch
    let (mut r, b) = begin();
    r.pass(0.8);
    r.app.input(Input::Move(b.center() - vec2(0.0, 80.0)), r.now);
    r.pass(0.1);
    r.app.input(Input::Move(b.center()), r.now);
    r.pass(3.0);
    assert_eq!(gone(&r), 0);
    // a finger that isn't quite still is one
    let (mut r, b) = begin();
    for i in 0..100 {
        r.app.input(Input::Move(b.center() + vec2((i % 15) as f32, 0.0)), r.now);
        r.pass(1.0 / 60.0);
    }
    assert_eq!(gone(&r), 1);
    // no key does it
    let (mut r, b) = begin();
    r.app.input(Input::Up(b.center()), r.now);
    r.key(Key::Enter);
    r.pass(2.0);
    assert_eq!(gone(&r), 0);
}

// ------------------------------------------------ work that outlives a page

/// Hands over three things at a touch, and writes down what it hears.
struct Worker {
    log: Rc<RefCell<Vec<String>>>,
    shows: bool,
}

impl Page for Worker {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        out.hit(rect(at.x, at.y, at.w, 60.0), false, Act::Page("go"));
        self.log.borrow_mut().push(format!("{:?}", cx.model.worked("demo")));
        self.log.borrow_mut().dedup();
        60.0
    }
    fn act(&mut self, _cx: &Cx, _a: &Act, fx: &mut Fx) {
        for g in ["internet", "nothing", "bluetooth", "bluetooth"] {
            fx.work("demo", g, Op::HandoverAssign { item: g.into(), owner: "pixelos".into() });
        }
    }
    fn worked(&mut self, _cx: &Cx, line: &str, key: &str, r: &Result<Value, String>, _fx: &mut Fx) -> bool {
        self.log.borrow_mut().push(format!("{line} {key} {}", r.is_ok()));
        self.shows
    }
}

fn worker(shows: bool) -> (Run, Rc<RefCell<Vec<String>>>) {
    let log = Rc::new(RefCell::new(vec![]));
    let mut r = Run::new("3");
    r.app.open(Box::new(Worker { log: log.clone(), shows }), super::Of::Page);
    r.pass(1.0);
    (r, log)
}

fn given(r: &Run) -> usize {
    r.sent().iter().filter(|o| matches!(o, Op::HandoverAssign { .. })).count()
}

#[test]
fn work_goes_one_after_the_other_and_the_page_hears_each_answer() {
    let (mut r, log) = worker(true);
    r.act(Act::Page("go"));
    assert!(given(&r) == 1 && r.app.model.work.len() == 3 && r.app.model.waits("demo", "bluetooth"));
    r.pass(3.0);
    assert!(given(&r) == 3 && r.app.model.work.is_empty() && r.app.model.worked("demo") == (3, 3));
    let log = log.borrow();
    let heard: Vec<&str> = log.iter().map(String::as_str).filter(|l| l.starts_with("demo")).collect();
    assert_eq!(heard, ["demo internet true", "demo nothing false", "demo bluetooth true"]);
    assert!(log.contains(&"(1, 3)".to_string()) && r.app.toast.is_none(), "the page shows the refusal: {log:?}");
}

#[test]
fn work_goes_on_without_its_page_and_a_refusal_is_a_toast_then() {
    for closed in [true, false] {
        let (mut r, log) = worker(false);
        r.act(Act::Page("go"));
        if closed {
            r.app.back(r.now);
        }
        r.pass(1.5);
        assert_eq!((given(&r), r.sheet()), (3, !closed));
        assert!(r.app.toast.is_some(), "nobody shows it: {:?}", r.texts());
        assert_eq!(log.borrow().iter().any(|l| l.starts_with("demo")), !closed);
    }
}

#[test]
fn work_that_waits_is_dropped_when_mothershipd_goes() {
    let (mut r, _) = worker(false);
    r.act(Act::Page("go"));
    r.app.feed.connected(false);
    r.app.worked("demo", Err("mothershipd isn't running".into()), r.now);
    assert!(given(&r) == 1 && r.app.model.work.is_empty() && r.app.toast.is_some(), "{} {:?}", given(&r), r.app.model.work);
}

#[test]
fn the_hardware_page_follows_what_is_changed_elsewhere() {
    let mut r = Run::open(Place::Hardware);
    let was = r.texts();
    // not by this page
    r.app.request(Op::HandoverAssign { item: "bluetooth".into(), owner: "pixelos".into() }, super::Ask::Quiet);
    r.pass(1.5);
    let now = r.texts();
    assert!(r.app.toast.is_none() && was != now, "{now:?}");
    // a VM that is gone is on no list of it
    assert!(r.says("Sailfish OS"));
    r.app.request(Op::VmRemove { vm: "sailfish".into() }, super::Ask::Quiet);
    r.pass(6.0);
    assert!(!r.says("Sailfish OS"), "{:?}", r.texts());
}

/// Two quick taps at `p`, beside the sheet that is open; then everything has come to rest.
fn twice_beside(r: &mut Run, p: Vec2, gap: f64) {
    assert!(r.sheet());
    let hit = r.app.hits().iter().rev().find(|h| h.at(p)).map(|h| h.act.clone());
    assert_eq!(hit, Some(Act::Outside), "{p:?} is not beside the sheet");
    for _ in 0..2 {
        r.app.input(Input::Down(p), r.now);
        r.pass(0.03);
        r.app.input(Input::Up(p), r.now);
        r.pass(gap - 0.03);
    }
    r.pass(1.0);
}

#[test]
fn the_second_of_two_taps_on_a_sheets_button_does_nothing_to_what_is_below() {
    for gap in [0.06, 0.15, 0.25, 0.4] {
        let mut r = Run::open(Place::Hardware);
        r.act(Act::Show("ubuntu".into()));
        r.pass(1.5);
        let p = r.at(&Act::Page("no")).center();
        r.pass(1.0);
        r.app.input(Input::Down(p), r.now);
        r.pass(0.03);
        r.app.input(Input::Up(p), r.now);
        assert!(!r.sheet(), "no is no");
        // whatever lies there when the sheet is gone
        r.pass(gap - 0.03);
        assert!(r.app.early(r.now), "every {gap} s");
        r.pass(1.0);
        assert!(!r.app.early(r.now), "and then it is touched as ever");
    }
}

#[test]
fn the_second_of_two_taps_beside_a_sheet_does_nothing_to_what_is_below() {
    for gap in [0.06, 0.15, 0.25, 0.4] {
        // the store: nothing is installed
        let mut r = Run::open(Place::Store);
        let p = r.at(&Act::Of("install", "debian".into())).center();
        r.act(Act::Page("address"));
        r.pass(1.5);
        twice_beside(&mut r, p, gap);
        assert_eq!(r.asked_for(|o| matches!(o, Op::StoreInstall { .. })), 0, "{gap}");
        assert!(!r.sheet());

        // a VM's hardware: no tile moves, no question comes
        let mut beside = 0;
        for g in ["internet", "usb", "display"] {
            let mut r = Run::open(Place::VmHardware("sailfish".into()));
            let p = r.find(&Act::Of("tile", g.into())).unwrap().rect.center();
            r.act(Act::Page("phone"));
            r.pass(1.5);
            if p.y < r.app.sheet.as_ref().unwrap().at.y {
                beside += 1;
                twice_beside(&mut r, p, gap);
                assert_eq!(r.asked_for(|o| matches!(o, Op::HandoverAssign { .. })), 0, "{g} {gap}");
                assert!(!r.sheet());
            }
        }
        assert!(beside > 1);

        // the home screen: nothing starts, shows or opens
        let mut r = Run::new("3");
        let pill = |h: &&Hit| matches!(h.act, Act::Start(_) | Act::Show(_) | Act::Wake(_));
        let (act, p) = r.app.hits().iter().filter(pill).map(|h| (h.act.clone(), h.rect.center())).min_by(|a, b| a.1.y.total_cmp(&b.1.y)).unwrap();
        r.power();
        let sent = |r: &Run| r.asked_for(|o| matches!(o, Op::VmStart { .. } | Op::VmShow { .. } | Op::VmWake { .. }));
        twice_beside(&mut r, p, gap);
        assert_eq!(sent(&r), 0, "{gap}");
        assert!(!r.app.inside());
        // it isn't deaf: a tap that is meant counts
        assert_eq!(r.find(&act).map(|h| h.rect.center()), Some(p));
        r.touch_at(p);
        assert_eq!(sent(&r), 1);
    }
}

#[test]
fn a_sheet_held_while_the_screen_goes_dark_is_let_go() {
    for (by, stays) in [(60.0, true), (4000.0, false)] {
        let mut r = Run::vm("3", "pixelos");
        let at = r.app.sheet.as_ref().unwrap().at;
        let p = vec2(at.center().x, at.y + 10.0);
        r.app.input(Input::Down(p), r.now);
        for i in 1..=6 {
            r.pass(0.02);
            r.app.input(Input::Move(p + vec2(0.0, i as f32 * by / 6.0)), r.now);
        }
        r.pass(0.3);
        r.app.model.seen = false;
        r.now += 1.0;
        assert!(r.frame().scene.is_none());
        r.app.model.seen = true;
        r.pass(2.0);
        assert_eq!(r.sheet(), stays);
        // it stands, or it is gone: not half way, held by nobody
        assert!(r.app.sheet.as_ref().is_none_or(|s| s.up()), "stuck");
        assert_eq!(r.app.sheet.is_some(), stays);
    }
}

#[test]
fn a_change_refused_after_its_page_closed_is_said_and_an_unread_state_is_not() {
    for (op, said) in [(Op::VmRename { vm: "nobody".into(), name: "x".into() }, true), (Op::VmSize { vm: "nobody".into() }, false)] {
        let mut r = Run::open(Place::Phone);
        let serial = r.app.pages[0].serial;
        let fx = Fx { asks: vec![(op, "rename")], ..Fx::default() };
        r.app.apply(fx, serial, r.now);
        r.app.back(r.now);
        r.pass(1.0);
        assert_eq!(r.app.toast.is_some(), said);
    }
}

#[test]
fn what_a_page_asks_for_while_it_closes_is_sent() {
    struct Last;
    impl Page for Last {
        fn draw(&mut self, _cx: &Cx, _out: &mut Out, _at: Rect) -> f32 {
            60.0
        }
        fn closed(&mut self, fx: &mut Fx) {
            fx.ask(Op::BrightnessSet { percent: 7 }, "");
        }
    }
    let mut r = Run::new("3");
    r.app.open(Box::new(Last), super::Of::Page);
    r.pass(1.0);
    r.app.back(r.now);
    r.pass(1.0);
    assert_eq!(r.asked_for(|o| *o == Op::BrightnessSet { percent: 7 }), 1);
}

#[test]
fn a_sheet_held_while_the_screen_goes_to_a_vm_is_let_go() {
    let mut r = Run::vm("3", "sailfish");
    let top = r.app.sheet.as_ref().unwrap().at;
    drag(&mut r, vec2(196.0, top.y + 10.0), 6.0, 5);
    assert!(r.app.finger.is_some());
    r.app.feed.topic(Topic::Handover, serde_json::json!({"assoc": {}, "holders": {"display": "pixelos"}}));
    r.app.dirty = true;
    r.app.learn(r.now);
    assert!(!r.app.model.seen && r.app.finger.is_none());
    r.app.feed.topic(Topic::Handover, serde_json::json!({"assoc": {}, "holders": {"display": "host"}}));
    r.app.dirty = true;
    r.app.learn(r.now);
    r.pass(1.5);
    assert!(r.app.sheet.as_ref().is_none_or(|s| s.up()), "it came to rest");
}
