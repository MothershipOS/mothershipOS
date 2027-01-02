//! The screens. [`App`] is all a backend talks to.
//!
//! - [`layout`]: where everything is (pure, tested)
//! - [`kit`]: what screens are made of
//! - [`home`], [`pill`]: the home screen
//! - [`page`]: what is on a sheet or fills the screen, and the stack of full pages; [`place`]: their names; [`pages`]
//! - [`sheet`]: a sheet over it all, with a page on it: [`vmpage`], [`add`], [`power`], a page's questions
//! - [`cards`]: what full pages are built from; [`shots`]: their scenes for pictures
//! - [`scroll`], [`field`], [`toast`]

pub mod add;
pub mod cards;
pub mod field;
pub mod home;
pub mod kit;
pub mod layout;
pub mod page;
pub mod pages;
pub mod pill;
pub mod place;
pub mod power;
pub mod scroll;
pub mod sheet;
pub mod shots;
#[cfg(test)]
mod tests;
pub mod toast;
pub mod vmpage;

use std::collections::{HashMap, VecDeque};

use mship_core::api::{Op, ShowResult, StoreList, StoreStatus, Topic};
use mship_core::status::RegionStatus;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Rect, Vec2, vec2};
use mship_liquid::scene::{Item, Material, Next, Scene};
use mship_liquid::theme::Theme;
use serde_json::Value;

use crate::daemon::{Daemon, Incoming, Ticket};
use crate::input::{Input, Key};
use crate::model::{Feed, Model, State, blocked, way_back};
use crate::term;
use home::Home;
use kit::{Act, Cx, Fx, Hit, Out, Press};
use layout::Metrics;
use page::{Full, Page};
use place::Place;
use sheet::{Origin, Sheet};
use toast::Toast;

/// What the UI wants from its surroundings; the backend does it, a test looks at it.
#[derive(Debug, Clone, PartialEq)]
pub enum Wish {
    /// show or hide the on-screen keyboard
    Keyboard(bool),
    /// a page of the GTK shell, the fallback: nothing here asks for one now: its `--page` argument (`phone`, `store`, `store:<search>`, `vm:<id>`, `terminal`)
    Page(String),
}

/// The screen as the backend has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    /// device pixels
    pub px: (u32, u32),
    /// px hidden at the top (a camera cutout)
    pub top_inset_px: u32,
}

/// The local time, and the seconds until its next minute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wall {
    pub hour: u8,
    pub minute: u8,
    pub left_s: f64,
}

pub struct Frame {
    /// None: nobody sees the screen, there is nothing to draw
    pub scene: Option<Scene>,
    pub next: Next,
}

/// Who waits for an answer.
enum Ask {
    /// a VM's start, stop, ...: a refused start is shown on its pill
    Vm { id: String, start: bool },
    Show,
    /// only an error is shown
    Quiet,
    /// told when it is done
    Tell(String),
    /// asked by the UI itself: not even an error is shown
    Store,
    /// an install: the store's state, and what went wrong
    Install,
    Shop,
    Region,
    Topics,
    Page(u64, &'static str),
    /// ... and everybody wants to know
    News(News, u64, &'static str),
}

enum News {
    Store,
    Shop,
}

impl News {
    fn of(op: &Op) -> Option<News> {
        match op {
            Op::StoreStatus | Op::StoreInstall { .. } | Op::StoreSet { .. } => Some(News::Store),
            Op::StoreList => Some(News::Shop),
            _ => None,
        }
    }
}

/// What the home screen itself needs: always subscribed.
const TOPICS: &[Topic] = &[Topic::Power, Topic::Vms, Topic::Handover, Topic::Host, Topic::Handles, Topic::Keys];

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// may still become a tap
    Tap,
    Scroll,
    /// the sheet hangs on it
    Pull,
    /// the full page hangs on it: a swipe from the left edge
    Aside,
    /// on a slider
    Slide,
    /// a fixed page gets it as it is
    Raw,
    /// whatever it does now, it is over
    Done,
}

struct Finger {
    start: Vec2,
    last: Vec2,
    since: f64,
    hit: Option<Hit>,
    mode: Mode,
    /// where it was in the last moments: its speed
    track: VecDeque<(f64, Vec2)>,
}

/// this far (dp) and a tap is a scroll
const SLOP: f32 = 9.0;
/// a swipe to the right from here (dp from the left edge) goes back
const EDGE: f32 = 20.0;
const LONG_PRESS_S: f64 = 0.5;
/// how late a changed time may be noticed
const CLOCK_S: f64 = 10.0;

impl Finger {
    fn track(&mut self, p: Vec2, now: f64) {
        self.track.push_back((now, p));
        while self.track.len() > 2 && self.track.front().is_some_and(|(t, _)| now - t > 0.08) {
            self.track.pop_front();
        }
        self.last = p;
    }

    /// dp/s
    fn speed(&self, now: f64) -> Vec2 {
        let (Some(a), Some(b)) = (self.track.front(), self.track.back()) else { return Vec2::default() };
        let dt = (b.0 - a.0) as f32;
        // it rested before it left
        if dt < 0.004 || now - b.0 > 0.06 { Vec2::default() } else { (b.1 - a.1) * (1.0 / dt) }
    }
}

pub struct App {
    daemon: Box<dyn Daemon>,
    theme: Theme,
    feed: Feed,
    model: Model,
    /// the feed changed
    dirty: bool,
    asks: HashMap<Ticket, Ask>,
    wishes: Vec<Wish>,
    /// the shell behind the terminal's page
    term: term::Handle,
    home: Home,
    /// over the home screen, the last one on top
    pages: Vec<Full>,
    /// over the pages
    sheet: Option<Sheet>,
    /// counts pages and sheets
    serial: u64,
    /// what the open page subscribed to
    topics: Vec<Topic>,
    /// the on-screen keyboard is wanted
    keyboard: bool,
    /// the last thing tapped, and when: a sheet grows out of it
    tapped: (Rect, f64),
    toast: Option<Toast>,
    hits: Vec<Hit>,
    finger: Option<Finger>,
    presses: Vec<Press>,
    metrics: Metrics,
    /// the last frame's time, and whether something moved in it
    last: f64,
    moving: bool,
    minute: Option<u8>,
    /// when the store is asked again while it installs
    store_at: Option<f64>,
    /// nothing of ours was on the screen yet: the splash waits for it, seen or not
    owed: bool,
    /// it was said how to come back from a VM: once, at the first Show
    told: bool,
}

/// What the fingers and the keys are for: the sheet, else the last page, each with its number.
fn live<'a>(sheet: &'a mut Option<Sheet>, pages: &'a mut [Full]) -> Option<(&'a mut Box<dyn Page>, u64)> {
    match sheet {
        Some(s) if !s.closing => Some((&mut s.page, s.serial)),
        _ => pages.iter_mut().rev().find(|p| !p.closing).map(|p| (&mut p.page, p.serial)),
    }
}

/// The pieces of `App` a screen sees; a macro, so that the rest stays free to change.
macro_rules! cx {
    ($a:ident, $now:expr, $dt:expr) => {
        Cx { model: &$a.model, theme: &$a.theme, m: $a.metrics, now: $now, dt: $dt, presses: &$a.presses }
    };
}

impl App {
    pub fn new(daemon: Box<dyn Daemon>, theme: Theme) -> App {
        let metrics = Metrics::new(Screen { px: (1080, 2160), top_inset_px: 0 }, &theme);
        App {
            daemon,
            theme,
            feed: Feed::default(),
            model: Model { seen: true, ..Model::default() },
            dirty: false,
            asks: HashMap::new(),
            wishes: vec![],
            term: term::Handle::new(term::Source::picture()),
            home: Home::default(),
            pages: vec![],
            sheet: None,
            serial: 0,
            topics: vec![],
            keyboard: false,
            tapped: (Rect::default(), f64::NEG_INFINITY),
            toast: None,
            hits: vec![],
            finger: None,
            presses: vec![],
            metrics,
            last: 0.0,
            moving: false,
            minute: None,
            store_at: None,
            owed: true,
            told: false,
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn daemon(&self) -> &dyn Daemon {
        &*self.daemon
    }

    /// A picture's bytes until the backend gives it a real shell, and waits for that.
    pub fn terminal(&self) -> term::Handle {
        self.term.clone()
    }

    /// since the last call
    pub fn wishes(&mut self) -> Vec<Wish> {
        std::mem::take(&mut self.wishes)
    }

    /// The last frame's scene is on the screen.
    pub fn drew(&mut self) {
        self.owed = false;
    }

    /// The screen has nothing of ours (any more): the next frame has a scene, whether anybody sees it or not.
    pub fn owe(&mut self) {
        self.owed = true;
    }

    /// A page of the GTK shell has ended: what was set there may be different now.
    pub fn page_closed(&mut self) {
        self.request(Op::RegionStatus, Ask::Region);
        self.request(Op::StoreStatus, Ask::Store);
    }

    /// What can be touched, as of the last frame (tests, recordings).
    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    // ------------------------------------------------ input
    pub fn input(&mut self, i: Input, now: f64) {
        match i {
            Input::Down(p) => self.down(p, now),
            Input::Move(p) => self.moved(p, now),
            Input::Up(p) => self.up(p, now),
            Input::Cancel => {
                self.release(false);
                if let Some(f) = self.finger.take() {
                    self.let_go(&f, Vec2::default(), now);
                }
            }
            Input::Wheel(p, d) => match self.room().filter(|r| r.contains(p)) {
                Some(r) => self.finger_to(Input::Wheel(p - vec2(r.x, r.y), d), now),
                None => self.scroll().wheel(d),
            },
            Input::Stroke(s) => {
                let mut taken = false;
                self.with_live(now, |p, cx, fx| taken = p.stroke(cx, &s, fx));
                if let Some(i) = s.plain().filter(|_| !taken) {
                    self.input(i, now);
                }
            }
            Input::Key(Key::Back) => self.back(now),
            i => {
                match &mut self.sheet {
                    Some(s) if !s.closing => s.aim.again = true,
                    _ => self.pages.iter_mut().for_each(|p| p.aim.again = true),
                }
                self.with_live(now, |p, cx, fx| {
                    p.typed(cx, &i, fx);
                });
            }
        }
    }

    fn sheet_open(&self) -> bool {
        self.sheet.as_ref().is_some_and(|s| !s.closing)
    }

    /// The full page that is open, whatever sheet lies over it.
    fn top(&self) -> Option<usize> {
        self.pages.iter().rposition(|p| !p.closing)
    }

    /// Which page (also below a sheet) is open.
    pub fn place(&self) -> Option<&Place> {
        self.top().map(|i| &self.pages[i].place)
    }

    fn with_live(&mut self, now: f64, f: impl FnOnce(&mut dyn Page, &Cx, &mut Fx)) {
        let mut fx = Fx::default();
        let Some((page, serial)) = live(&mut self.sheet, &mut self.pages) else { return };
        f(&mut **page, &cx!(self, now, 0.0), &mut fx);
        self.apply(fx, serial, now);
    }

    fn scroll(&mut self) -> &mut scroll::Scroll {
        if let Some(s) = self.sheet.as_mut().filter(|s| !s.closing) {
            return &mut s.scroll;
        }
        match self.pages.iter_mut().rev().find(|p| !p.closing) {
            Some(p) => &mut p.scroll,
            None => &mut self.home.scroll,
        }
    }

    /// Where a fixed page takes the finger itself.
    fn room(&self) -> Option<Rect> {
        let p = &self.pages[self.top().filter(|_| !self.sheet_open())?];
        p.page.fixed().then_some(p.room)
    }

    fn finger_to(&mut self, i: Input, now: f64) {
        self.with_live(now, |p, cx, fx| p.finger(cx, &i, fx));
    }

    /// A finger's input, as the fixed page sees it.
    fn raw(&mut self, i: fn(Vec2) -> Input, p: Vec2, now: f64) {
        if let Some(r) = self.room() {
            self.finger_to(i(p - vec2(r.x, r.y)), now);
        }
    }

    fn down(&mut self, p: Vec2, now: f64) {
        let caught = self.scroll().hold();
        let hit = self.hits.iter().rev().find(|h| h.at(p)).cloned();
        // a question on a pill: a touch anywhere else takes it back
        if !matches!(&hit, Some(Hit { act: Act::AskStop(id) | Act::Stop(id), .. }) if self.home.asks(id)) {
            self.home.unask();
        }
        let bare = hit.as_ref().is_none_or(|h| h.act == Act::Nothing);
        let mode = match self.room() {
            Some(r) if bare && r.contains(p) => Mode::Raw,
            _ if caught => Mode::Scroll,
            _ => Mode::Tap,
        };
        if let (Some(h), Mode::Tap) = (&hit, mode)
            && !matches!(h.act, Act::Nothing | Act::Outside)
        {
            self.presses.retain(|x| x.act != h.act);
            self.presses.push(Press { act: h.act.clone(), at: p, s: Spring { value: 0.0, velocity: 0.0, target: 1.0 } });
        }
        self.finger = Some(Finger { start: p, last: p, since: now, hit, mode, track: [(now, p)].into() });
        if mode == Mode::Raw {
            self.raw(Input::Down, p, now);
        }
    }

    /// The slider under the finger, and how far that is along it.
    fn slide(&mut self, f: &Finger, p: Vec2, end: bool, now: f64) {
        let Some((act, track)) = f.hit.as_ref().and_then(|h| Some((h.act.clone(), h.slide?))) else { return };
        let k = ((p.x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0);
        self.with_live(now, |page, cx, fx| page.slide(cx, &act, k, end, fx));
    }

    fn moved(&mut self, p: Vec2, now: f64) {
        let Some(mut f) = self.finger.take() else { return };
        let d = p.y - f.last.y;
        let way = p - f.start;
        if matches!(f.mode, Mode::Tap | Mode::Raw) && way.len() > SLOP {
            let level = way.x.abs() > way.y.abs();
            let page = self.top().filter(|_| !self.sheet_open());
            let mode = if page.is_some() && level && way.x > 0.0 && f.start.x < EDGE {
                Mode::Aside
            } else if f.mode == Mode::Raw {
                Mode::Raw
            } else if level && f.hit.as_ref().is_some_and(|h| h.slide.is_some()) {
                Mode::Slide
            } else if self.room().is_some() {
                Mode::Done
            } else {
                match &self.sheet {
                    Some(s) if !s.closing && s.scroll.pos <= 0.0 && way.y > 0.0 && !level => Mode::Pull,
                    _ => Mode::Scroll,
                }
            };
            if mode != Mode::Slide {
                self.release(false);
            }
            if f.mode == Mode::Raw && mode == Mode::Aside {
                self.finger_to(Input::Cancel, now);
            }
            f.mode = mode;
        }
        match f.mode {
            Mode::Scroll => self.scroll().drag(d),
            Mode::Pull => {
                if let Some(s) = &mut self.sheet {
                    let v = (s.pull.value + d).max(0.0);
                    s.pull = Spring { value: v, velocity: 0.0, target: v };
                }
            }
            Mode::Aside => {
                let wide = self.metrics.size.x;
                if let Some(i) = self.top() {
                    self.pages[i].open = Spring::at((1.0 - way.x / wide).clamp(0.0, 1.0));
                }
            }
            Mode::Slide => self.slide(&f, p, false, now),
            Mode::Raw => self.raw(Input::Move, p, now),
            _ => {}
        }
        f.track(p, now);
        self.finger = Some(f);
    }

    fn up(&mut self, p: Vec2, now: f64) {
        let Some(f) = self.finger.take() else { return };
        let tap = f.mode == Mode::Tap;
        self.release(tap);
        let speed = f.speed(now);
        if matches!(f.mode, Mode::Raw) {
            return self.raw(Input::Up, p, now);
        }
        self.let_go(&f, if tap { Vec2::default() } else { speed }, now);
        if let (true, Some(h)) = (tap, &f.hit)
            && h.at(p)
        {
            self.tapped = (h.rect, now);
            if h.slide.is_some() { self.slide(&f, p, true, now) } else { self.act(h.act.clone(), now) }
        }
    }

    /// The finger left what it moved.
    fn let_go(&mut self, f: &Finger, speed: Vec2, now: f64) {
        self.scroll().fling(if f.mode == Mode::Scroll { speed.y } else { 0.0 });
        match f.mode {
            Mode::Pull => {
                let Some(s) = &mut self.sheet else { return };
                (s.pull.target, s.pull.velocity) = (0.0, speed.y);
                if s.pull.value > 110.0 || speed.y > 900.0 {
                    self.close_sheet();
                }
            }
            Mode::Aside => {
                let wide = self.metrics.size.x;
                let Some(i) = self.top() else { return };
                let o = &mut self.pages[i].open;
                (o.target, o.velocity) = (1.0, -speed.x / wide);
                // the page may only go back in itself: then it is here again
                if speed.x > 500.0 || (o.value < 0.6 && speed.x > -200.0) {
                    self.back(now);
                }
            }
            Mode::Slide => self.slide(f, f.last, true, now),
            // only a touch that was taken away comes here
            Mode::Raw => self.finger_to(Input::Cancel, now),
            _ => {}
        }
    }

    /// The pressed thing comes up again; a short tap is seen all the same.
    fn release(&mut self, tapped: bool) {
        for p in &mut self.presses {
            if tapped && p.s.target == 1.0 {
                p.s.value = p.s.value.max(0.7);
            }
            p.s.target = 0.0;
        }
    }

    fn back(&mut self, now: f64) {
        if self.home.unask() {
            return;
        }
        self.with_live(now, |p, cx, fx| fx.close |= !p.back(cx, fx));
    }

    fn wish(&mut self, w: Wish) {
        if let Wish::Keyboard(on) = w {
            self.keyboard = on;
        }
        self.wishes.push(w);
    }

    /// Something else comes over what was typed in.
    fn hush(&mut self) {
        if self.keyboard {
            self.wish(Wish::Keyboard(false));
        }
    }

    /// The end of a page or a sheet: its last wishes.
    fn last_wishes(&mut self, fx: Fx) {
        fx.wishes.into_iter().for_each(|w| self.wish(w));
    }

    fn close_sheet(&mut self) {
        let mut fx = Fx::default();
        if let Some(s) = &mut self.sheet {
            s.close(&mut fx);
        }
        self.last_wishes(fx);
    }

    fn open(&mut self, page: Box<dyn Page>, origin: Origin) {
        self.close_sheet();
        self.hush();
        self.home.unask();
        self.serial += 1;
        self.scroll().fling(0.0);
        self.sheet = Some(Sheet::new(page, origin, self.serial));
    }

    /// A page over what is there. A VM's sheet waits below it; any other is done with.
    fn go(&mut self, place: Place) {
        if let Some(i) = self.pages.iter().position(|p| !p.closing && p.place == place) {
            self.close_sheet();
            (i + 1..self.pages.len()).rev().for_each(|i| self.close_page(i));
            return;
        }
        self.hush();
        self.home.unask();
        let mut under = None;
        if self.sheet.as_ref().is_some_and(|s| !s.closing && matches!(s.origin, Origin::Pill(_))) {
            under = self.sheet.take();
            under.as_mut().into_iter().for_each(Sheet::fold);
        }
        self.close_sheet();
        self.serial += 1;
        self.scroll().fling(0.0);
        self.pages.push(Full::new(place.page(&self.term), place, self.serial, under));
    }

    fn close_page(&mut self, i: usize) {
        let p = &mut self.pages[i];
        if p.closing {
            return;
        }
        let mut fx = Fx::default();
        (p.closing, p.open.target) = (true, 0.0);
        p.page.closed(&mut fx);
        if let Some(mut s) = p.under.take() {
            s.unfold();
            self.sheet = Some(s);
        }
        self.last_wishes(fx);
    }

    /// The sheet or the page with this number.
    fn close(&mut self, serial: u64) {
        if self.sheet.as_ref().is_some_and(|s| s.serial == serial) {
            return self.close_sheet();
        }
        if let Some(i) = self.pages.iter().position(|p| p.serial == serial) {
            // what lies over it has no reason to be there
            if self.top() != Some(i) {
                (i + 1..self.pages.len()).rev().for_each(|i| self.close_page(i));
            }
            self.close_sheet();
            self.close_page(i);
        }
        if let Some(p) = self.pages.iter_mut().find(|p| p.under.as_ref().is_some_and(|s| s.serial == serial)) {
            p.under = None;
        }
    }

    // ------------------------------------------------ what is done
    fn request(&mut self, op: Op, who: Ask) {
        let t = self.daemon.request(op);
        self.asks.insert(t, who);
    }

    fn say(&mut self, text: String, error: bool) {
        self.toast = Some(Toast::show(self.toast.take(), text, error, self.theme.motion.toast_time));
    }

    fn vm_op(&mut self, id: String, op: Op, then: Option<State>) {
        let start = then == Some(State::Starting);
        if let Some(s) = then {
            self.feed.ask(&id, s);
            self.dirty = true;
        }
        self.request(op, Ask::Vm { id, start });
    }

    /// Do it as if it were touched (also for tests and recordings).
    pub fn act(&mut self, a: Act, now: f64) {
        match a {
            Act::Nothing => {}
            Act::Outside => self.close_sheet(),
            Act::Toast => {
                if let Some(t) = &mut self.toast {
                    t.leave();
                }
            }
            Act::Start(vm) => self.vm_op(vm.clone(), Op::VmStart { vm }, Some(State::Starting)),
            Act::AskStop(vm) => self.home.ask(&vm, now),
            Act::Stop(vm) => {
                self.home.unask();
                self.vm_op(vm.clone(), Op::VmStop { vm }, Some(State::Stopping));
            }
            Act::Wake(vm) => self.vm_op(vm.clone(), Op::VmWake { vm, reason: Default::default() }, None),
            Act::Sleep(vm) => self.vm_op(vm.clone(), Op::VmSleep { vm, by_guest: false, alarm_ms: None }, None),
            Act::Show(vm) => {
                // while the screen changes hands; the VM's page says it too
                if let Some(way) = way_back().filter(|_| !std::mem::replace(&mut self.told, true)) {
                    self.say(way.into(), false);
                }
                self.request(Op::VmShow { vm }, Ask::Show);
            }
            Act::Edit(id) => {
                if self.model.vm(&id).is_some() {
                    self.open(Box::new(vmpage::VmPage::new(&id)), Origin::Pill(id));
                }
            }
            Act::Settings => self.go(Place::Phone),
            Act::Go(p) => self.go(p),
            Act::Back => self.back(now),
            Act::PowerMenu => self.open(Box::new(power::Power), Origin::Settings),
            Act::Status => self.open(Box::new(power::Power), Origin::Status),
            Act::Add => {
                self.request(Op::StoreStatus, Ask::Store);
                self.request(Op::StoreList, Ask::Shop);
                self.open(Box::new(add::Add::default()), Origin::Add);
            }
            Act::Page(_) | Act::Of(..) => self.with_live(now, |p, cx, fx| p.act(cx, &a, fx)),
        }
    }

    /// `serial`: the page or sheet that wants it.
    fn apply(&mut self, fx: Fx, serial: u64, now: f64) {
        for (op, name) in fx.asks {
            let who = match op {
                Op::StoreStatus if name.is_empty() => Ask::Store,
                Op::StoreInstall { .. } if name.is_empty() => Ask::Install,
                _ if name.is_empty() => Ask::Quiet,
                _ => News::of(&op).map_or(Ask::Page(serial, name), |n| Ask::News(n, serial, name)),
            };
            self.request(op, who);
        }
        for (op, done) in fx.tells {
            self.request(op, Ask::Tell(done));
        }
        fx.wishes.into_iter().for_each(|w| self.wish(w));
        if let Some((s, error)) = fx.toast {
            self.say(s, error);
        }
        if fx.clock {
            self.request(Op::RegionStatus, Ask::Region);
        }
        if let Some(r) = fx.sample.and_then(|want| self.daemon.sample(want)) {
            let r = serde_json::to_value(r).map_err(|e| e.to_string());
            self.answer(Ask::Page(serial, "sample"), r, now);
        }
        if fx.unsheet && self.sheet.as_ref().is_some_and(|s| s.serial != serial) {
            self.close_sheet();
        }
        for a in fx.down {
            self.down_to(serial, &a, now);
        }
        if fx.close {
            self.close(serial);
        }
        if let Some(page) = fx.sheet {
            let (r, at) = self.tapped;
            let foot = Rect { x: self.metrics.size.x / 2.0 - 40.0, y: self.metrics.size.y, w: 80.0, h: 48.0 };
            self.open(page, Origin::At(if now - at < 1.0 { r } else { foot }));
        }
        for a in fx.acts {
            self.act(a, now);
        }
    }

    /// What the page `serial` decided, for the one below it.
    fn down_to(&mut self, serial: u64, a: &Act, now: f64) {
        let mut fx = Fx::default();
        let below = match self.pages.iter().position(|p| p.serial == serial) {
            Some(i) => self.pages[..i].iter().rposition(|p| !p.closing),
            None => self.top(),
        };
        let Some(p) = below.map(|i| &mut self.pages[i]) else { return };
        let serial = p.serial;
        p.page.act(&cx!(self, now, 0.0), a, &mut fx);
        self.apply(fx, serial, now);
    }

    /// The open page's own topics, while somebody looks.
    fn subscribe(&mut self) {
        let want = match self.top().filter(|_| self.model.seen) {
            Some(i) => self.pages[i].page.topics(),
            None => &[],
        };
        let want: Vec<Topic> = want.iter().copied().filter(|t| !TOPICS.contains(t)).collect();
        if want == self.topics || !self.model.connected {
            return;
        }
        let old = std::mem::replace(&mut self.topics, want.clone());
        let only = |a: &[Topic], b: &[Topic]| a.iter().copied().filter(|t| !b.contains(t)).collect::<Vec<_>>();
        let (gone, new) = (only(&old, &want), only(&want, &old));
        if !gone.is_empty() {
            self.request(Op::Unsubscribe { topics: gone }, Ask::Topics);
        }
        if !new.is_empty() {
            self.request(Op::Subscribe { topics: new }, Ask::Topics);
        }
    }

    fn incoming(&mut self, now: f64) {
        for i in self.daemon.poll(now) {
            self.dirty = true;
            match i {
                Incoming::Connected => {
                    self.feed.connected(true);
                    // a new mothershipd knows of no subscriptions
                    self.topics.clear();
                    self.request(Op::RegionStatus, Ask::Region);
                    self.request(Op::StoreStatus, Ask::Store);
                }
                Incoming::Lost => self.feed.connected(false),
                Incoming::Topic(t, v) => {
                    let sheet = self.sheet.as_ref().is_some_and(|s| !s.closing && matches!(s.origin, Origin::Settings | Origin::Status));
                    let menu = self.feed.topic(t, v);
                    if t == Topic::Vms {
                        self.feed.manifests(|vm| self.daemon.manifest(vm));
                    }
                    if menu && !sheet {
                        self.act(Act::PowerMenu, now);
                    }
                }
                Incoming::Answer(t, r) => {
                    if let Some(who) = self.asks.remove(&t) {
                        self.answer(who, r, now);
                    }
                }
            }
        }
    }

    fn answer(&mut self, who: Ask, r: Result<Value, String>, now: f64) {
        fn of<T: serde::de::DeserializeOwned>(r: Result<Value, String>) -> Option<T> {
            serde_json::from_value(r.ok()?).ok()
        }
        match who {
            Ask::Vm { id, start } => {
                let Err(e) = r else { return };
                self.feed.refused(&id, start.then_some(e.as_str()));
                // a start's reason is on its page
                if !start {
                    self.say(e, true);
                } else if blocked(&e) {
                    self.request(Op::StoreStatus, Ask::Store);
                }
            }
            Ask::Show => match r {
                Ok(v) => {
                    if let Some(m) = serde_json::from_value::<ShowResult>(v).ok().and_then(|s| s.message) {
                        self.say(m, false);
                    }
                }
                Err(e) => self.say(e, true),
            },
            Ask::Quiet | Ask::Tell(_) if r.is_err() => self.say(r.unwrap_err(), true),
            Ask::Quiet => {}
            Ask::Tell(s) => self.say(s, false),
            Ask::Install if r.is_err() => self.say(r.unwrap_err(), true),
            Ask::Store | Ask::Install => match r {
                Ok(v) => {
                    if let Ok(s) = serde_json::from_value::<StoreStatus>(v) {
                        self.feed.store(s);
                    }
                }
                Err(e) => log::info!("store: {e}"),
            },
            Ask::Shop => {
                if let Some(l) = of::<StoreList>(r) {
                    self.feed.shop(l);
                }
            }
            Ask::Region => {
                if let Some(r) = of::<RegionStatus>(r) {
                    self.feed.clock24(r.conf.clock24);
                }
            }
            Ask::News(news, serial, name) => {
                match news {
                    News::Store => of(r.clone()).into_iter().for_each(|s| self.feed.store(s)),
                    News::Shop => of(r.clone()).into_iter().for_each(|l| self.feed.shop(l)),
                }
                // the page reads it in the model
                self.dirty = true;
                self.learn(now);
                self.answer(Ask::Page(serial, name), r, now);
            }
            Ask::Page(serial, name) => {
                let mut fx = Fx::default();
                let sheets = self.sheet.iter_mut().filter(|s| !s.closing);
                let mut all = vec![];
                for p in self.pages.iter_mut().filter(|p| !p.closing) {
                    all.push((p.serial, &mut p.page));
                    all.extend(p.under.iter_mut().map(|s| (s.serial, &mut s.page)));
                }
                let Some((_, page)) = all.into_iter().chain(sheets.map(|s| (s.serial, &mut s.page))).find(|(s, _)| *s == serial) else { return };
                page.answer(&cx!(self, now, 0.0), name, r, &mut fx);
                self.apply(fx, serial, now);
            }
            Ask::Topics => {
                if let Err(e) = r {
                    log::info!("topics: {e}");
                }
            }
        }
    }

    fn learn(&mut self, now: f64) {
        if std::mem::take(&mut self.dirty) {
            let seen = self.model.seen;
            self.model = self.feed.model();
            if self.model.seen != seen {
                self.daemon.seen(self.model.seen);
                self.minute = None;
                if seen {
                    // no news any more for who comes back
                    self.toast.take_if(|t| way_back().is_some_and(|w| t.says(w)));
                } else {
                    self.request(Op::RegionStatus, Ask::Region);
                    self.toast.take_if(|t| t.over(now));
                }
            }
        }
    }

    // ------------------------------------------------ a frame
    /// Take what the daemon has, move everything on to `now` (seconds, only forward), and say what to draw.
    pub fn frame(&mut self, screen: Screen, now: f64, wall: Wall) -> Frame {
        // a motion that begins now has not been going on since the last frame, which may be minutes ago
        let dt = if self.moving { (now - self.last).clamp(0.0, 1.0) as f32 } else { 0.0 };
        self.last = now;
        self.term.look_away();
        self.metrics = Metrics::new(screen, &self.theme);
        self.incoming(now);
        self.dirty |= crate::icons::collect();
        self.learn(now);
        self.subscribe();
        if !self.model.seen && !self.owed {
            if self.finger.take().is_some_and(|f| f.mode == Mode::Raw) {
                self.finger_to(Input::Cancel, now);
            }
            self.home.unask();
            self.moving = false;
            self.presses.clear();
            self.hits.clear();
            return Frame { scene: None, next: Next::Idle };
        }

        let mut out = Out::default();
        // not only at the minute: the time may have been set
        out.due(Next::At(now + wall.left_s.clamp(0.05, CLOCK_S)));
        self.ask_store(now, wall, &mut out);
        self.long_press(now, &mut out);
        self.tick(now, &mut out);
        self.learn(now);
        self.subscribe();
        // a picture is being drawn elsewhere
        if crate::icons::waiting() {
            out.due(Next::At(now + 0.1));
        }

        let press = self.theme.motion.press_time;
        for p in &mut self.presses {
            p.s.step(dt, press, 1.0);
            if !p.s.resting() {
                out.due(Next::Now);
            }
        }
        self.presses.retain(|p| p.s.target > 0.0 || p.s.value > 0.004);

        let cx = cx!(self, now, dt);
        self.home.sync(&cx);
        // what a page covers isn't drawn; the home screen and the pages never have a finger for the one above them
        self.pages.iter_mut().for_each(|p| p.step(&cx, &mut out));
        let first = self.pages.iter().rposition(Full::covers);
        let top = self.pages.iter().rposition(|p| !p.closing);
        let sheets = || self.pages.iter().filter_map(|p| p.under.as_ref()).chain(&self.sheet).filter(|s| !s.hidden());
        if first.is_none() {
            let lifted = sheets().find_map(|s| if let Origin::Pill(id) = &s.origin { Some((id.clone(), s.lift())) } else { None });
            let still = sheets().any(Sheet::covers);
            let aside = self.pages.first().map(|p| p.aside(&cx));
            out.items.extend(aside.map(Item::Push));
            self.home.draw(&cx, &mut out, lifted.as_ref().map(|(i, k)| (i.as_str(), *k)), still);
            out.items.extend(aside.map(|_| Item::Pop));
            if top.is_some() {
                out.hits.clear();
            }
        }
        for i in first.unwrap_or(0)..self.pages.len() {
            let aside = self.pages.get(i + 1).map(|p| p.aside(&cx));
            let hits = out.hits.len();
            out.items.extend(aside.map(Item::Push));
            self.pages[i].draw(&cx, &mut out);
            out.items.extend(aside.map(|_| Item::Pop));
            if top != Some(i) {
                out.hits.truncate(hits);
            }
        }
        for s in self.pages.iter_mut().filter_map(|p| p.under.as_mut()).chain(&mut self.sheet).filter(|s| !s.hidden()) {
            let (from, glass, pill) = origin(&self.home, &cx, &s.origin);
            s.draw(&cx, &mut out, from, glass, pill);
        }
        self.home.status(&cx, &mut out, wall, self.sheet.as_ref().is_none_or(|s| s.closing));
        self.sheet.take_if(|s| s.gone());
        // one that closes below another that covers it is not seen on its way
        let covered = self.pages.iter().rposition(Full::covers).unwrap_or(0);
        let mut i = 0;
        self.pages.retain(|p| {
            i += 1;
            !(p.gone() || (p.closing && i <= covered))
        });
        if let Some(t) = &mut self.toast {
            t.draw(&cx, &mut out);
        }
        self.toast.take_if(|t| t.gone());

        let next = out.next.unwrap_or(Next::Idle);
        self.moving = next == Next::Now;
        self.hits = out.hits;
        let scrolled = self.home.scroll.pos + self.pages.iter().map(Full::parallax).sum::<f32>();
        let parallax = -scrolled * self.theme.background.parallax;
        Frame { scene: Some(Scene { size: self.metrics.size, parallax, tilt: Vec2::default(), items: out.items }), next }
    }

    /// The store's state: with each new minute of the clock, and every 2 s while something installs.
    fn ask_store(&mut self, now: f64, wall: Wall, out: &mut Out) {
        let minute = self.minute.replace(wall.minute).is_some_and(|m| m != wall.minute);
        let busy = self.model.installs.iter().any(|i| !i.failed);
        if !busy {
            self.store_at = None;
        }
        if self.model.connected && (minute || self.store_at.is_some_and(|t| now >= t)) {
            self.store_at = None;
            self.request(Op::StoreStatus, Ask::Store);
        }
        if busy {
            out.due(Next::At(*self.store_at.get_or_insert(now + 2.0)));
        }
    }

    fn long_press(&mut self, now: f64, out: &mut Out) {
        let Some(f) = self.finger.as_mut().filter(|f| f.mode == Mode::Tap && f.hit.as_ref().is_some_and(|h| h.act == Act::Settings)) else { return };
        if now < f.since + LONG_PRESS_S {
            out.due(Next::At(f.since + LONG_PRESS_S));
            return;
        }
        f.mode = Mode::Done;
        self.release(false);
        self.act(Act::PowerMenu, now);
    }

    fn tick(&mut self, now: f64, out: &mut Out) {
        // their VM is gone (removed, here or elsewhere)
        if self.model.known {
            let gone = |id: &str| self.model.vm(id).is_none();
            let pill = |s: &Sheet| matches!(&s.origin, Origin::Pill(id) if !s.closing && gone(id)).then_some(s.serial);
            let mut all: Vec<u64> = self.sheet.iter().filter_map(pill).collect();
            for p in self.pages.iter().filter(|p| !p.closing) {
                all.extend(p.under.iter().filter_map(pill));
                all.extend(p.place.vm().filter(|id| gone(id)).map(|_| p.serial));
            }
            all.into_iter().for_each(|s| self.close(s));
        }
        // the page below a sheet is still seen
        let mut all = vec![];
        if let Some(i) = self.top() {
            all.push(self.pages[i].serial);
        }
        all.extend(self.sheet.iter().filter(|s| !s.closing).map(|s| s.serial));
        for serial in all {
            let mut fx = Fx::default();
            let pages = self.pages.iter_mut().map(|p| (p.serial, &mut p.page));
            let Some((_, page)) = pages.chain(self.sheet.iter_mut().map(|s| (s.serial, &mut s.page))).find(|(s, _)| *s == serial) else { continue };
            if let Some(t) = page.tick(&cx!(self, now, 0.0), &mut fx) {
                out.due(Next::At(t));
            }
            self.apply(fx, serial, now);
        }
    }
}

/// Where a sheet grows from, that thing's glass, and its parts if it is a pill.
fn origin(home: &Home, cx: &Cx, o: &Origin) -> (Rect, Material, Option<layout::Pill>) {
    let (m, t) = (&cx.m, cx.theme);
    let l = layout::home(m, t, 0);
    match o {
        Origin::Pill(id) => {
            let glass = home.pills.iter().find(|p| p.id == *id).map_or(t.glass.off, |p| p.material());
            // a pill that is gone: the sheet sinks away
            (home.place(cx, id).unwrap_or(l.empty.moved(vec2(0.0, m.size.y))), glass, home.parts(cx, id))
        }
        Origin::Status => (Rect { x: l.status.right() - 110.0, w: 110.0, ..l.status }, t.glass.button, None),
        Origin::Settings => (l.settings, t.glass.button, None),
        Origin::Add => (l.add, t.glass.button, None),
        Origin::At(r) => (*r, t.glass.button, None),
    }
}
