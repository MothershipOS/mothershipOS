//! The screens. [`App`] is all a backend talks to.
//!
//! - [`layout`]: where everything is (pure, tested)
//! - [`kit`]: what screens are made of
//! - [`home`], [`pill`]: the home screen
//! - [`sheet`]: a sheet over it, with a page on it: [`vmpage`], [`add`], [`power`]
//! - [`scroll`], [`field`], [`toast`]

pub mod add;
pub mod field;
pub mod home;
pub mod kit;
pub mod layout;
pub mod pill;
pub mod power;
pub mod scroll;
pub mod sheet;
#[cfg(test)]
mod tests;
pub mod toast;
pub mod vmpage;

use std::collections::{HashMap, VecDeque};

use mship_core::api::{Op, ShowResult, StoreList, StoreStatus};
use mship_core::status::RegionStatus;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Rect, Vec2, vec2};
use mship_liquid::scene::{Next, Scene};
use mship_liquid::theme::Theme;
use serde_json::Value;

use crate::daemon::{Daemon, Incoming, Ticket};
use crate::input::{Input, Key};
use crate::model::{Feed, Model, State, blocked, way_back};
use home::Home;
use kit::{Act, Cx, Fx, Hit, Out, Press};
use layout::Metrics;
use sheet::{Origin, Page, Sheet};
use toast::Toast;

/// What the UI wants from its surroundings; the backend does it, a test looks at it.
#[derive(Debug, Clone, PartialEq)]
pub enum Wish {
    /// show or hide the on-screen keyboard
    Keyboard(bool),
    /// a page that is still in the GTK shell: its `--page` argument (`phone`, `store`, `store:<search>`, `vm:<id>`, `terminal`)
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
    Page(u64, &'static str),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// may still become a tap
    Tap,
    Scroll,
    /// the sheet hangs on it
    Pull,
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
const LONG_PRESS_S: f64 = 0.5;
/// how late a changed time may be noticed
const CLOCK_S: f64 = 10.0;
/// to read how to come back
const READ_S: f64 = 1.8;

impl Finger {
    fn track(&mut self, p: Vec2, now: f64) {
        self.track.push_back((now, p));
        while self.track.len() > 2 && self.track.front().is_some_and(|(t, _)| now - t > 0.08) {
            self.track.pop_front();
        }
        self.last = p;
    }

    /// dp/s, down
    fn speed(&self, now: f64) -> f32 {
        let (Some(a), Some(b)) = (self.track.front(), self.track.back()) else { return 0.0 };
        let dt = (b.0 - a.0) as f32;
        // it rested before it left
        if dt < 0.004 || now - b.0 > 0.06 { 0.0 } else { (b.1.y - a.1.y) / dt }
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
    home: Home,
    sheet: Option<Sheet>,
    sheets: u64,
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
    /// it was said how to come back from a VM; the first Show waits until that can be read
    told: bool,
    show_at: Option<(f64, String)>,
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
            home: Home::default(),
            sheet: None,
            sheets: 0,
            toast: None,
            hits: vec![],
            finger: None,
            presses: vec![],
            metrics,
            last: 0.0,
            moving: false,
            minute: None,
            store_at: None,
            told: false,
            show_at: None,
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn daemon(&self) -> &dyn Daemon {
        &*self.daemon
    }

    /// since the last call
    pub fn wishes(&mut self) -> Vec<Wish> {
        std::mem::take(&mut self.wishes)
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
                    self.let_go(&f, 0.0);
                }
            }
            Input::Wheel(_, d) => self.scroll().wheel(d),
            Input::Key(Key::Back) => self.back(now),
            i => {
                let mut fx = Fx::default();
                if let Some(s) = self.sheet.as_mut().filter(|s| !s.closing) {
                    s.page.typed(&cx!(self, now, 0.0), &i, &mut fx);
                }
                self.apply(fx, now);
            }
        }
    }

    fn scroll(&mut self) -> &mut scroll::Scroll {
        match &mut self.sheet {
            Some(s) if !s.closing => &mut s.scroll,
            _ => &mut self.home.scroll,
        }
    }

    fn down(&mut self, p: Vec2, now: f64) {
        let caught = self.scroll().hold();
        let hit = self.hits.iter().rev().find(|h| h.at(p)).cloned();
        let mode = if caught { Mode::Scroll } else { Mode::Tap };
        if let (Some(h), Mode::Tap) = (&hit, mode)
            && !matches!(h.act, Act::Nothing | Act::Outside)
        {
            self.presses.retain(|x| x.act != h.act);
            self.presses.push(Press { act: h.act.clone(), at: p, s: Spring { value: 0.0, velocity: 0.0, target: 1.0 } });
        }
        self.finger = Some(Finger { start: p, last: p, since: now, hit, mode, track: [(now, p)].into() });
    }

    fn moved(&mut self, p: Vec2, now: f64) {
        let Some(mut f) = self.finger.take() else { return };
        let d = p.y - f.last.y;
        if f.mode == Mode::Tap && (p - f.start).len() > SLOP {
            self.release(false);
            let down = p.y > f.start.y && (p.y - f.start.y).abs() > (p.x - f.start.x).abs();
            f.mode = match &self.sheet {
                Some(s) if !s.closing && s.scroll.pos <= 0.0 && down => Mode::Pull,
                _ => Mode::Scroll,
            };
        }
        match f.mode {
            Mode::Scroll => self.scroll().drag(d),
            Mode::Pull => {
                if let Some(s) = &mut self.sheet {
                    let v = (s.pull.value + d).max(0.0);
                    s.pull = Spring { value: v, velocity: 0.0, target: v };
                }
            }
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
        self.let_go(&f, if tap { 0.0 } else { speed });
        if let (true, Some(h)) = (tap, &f.hit)
            && h.at(p)
        {
            self.act(h.act.clone(), now);
        }
    }

    /// The finger left the list or the sheet it moved.
    fn let_go(&mut self, f: &Finger, speed: f32) {
        self.scroll().fling(if f.mode == Mode::Scroll { speed } else { 0.0 });
        if f.mode != Mode::Pull {
            return;
        }
        let Some(s) = &mut self.sheet else { return };
        (s.pull.target, s.pull.velocity) = (0.0, speed);
        if s.pull.value > 110.0 || speed > 900.0 {
            self.close_sheet();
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
        let mut fx = Fx::default();
        let Some(s) = self.sheet.as_mut().filter(|s| !s.closing) else { return };
        if !s.page.back(&cx!(self, now, 0.0), &mut fx) {
            fx.close = true;
        }
        self.apply(fx, now);
    }

    fn close_sheet(&mut self) {
        let mut fx = Fx::default();
        if let Some(s) = &mut self.sheet {
            s.close(&mut fx);
        }
        self.wishes.append(&mut fx.wishes);
    }

    fn open(&mut self, page: Box<dyn Page>, origin: Origin) {
        self.close_sheet();
        self.sheets += 1;
        self.home.scroll.fling(0.0);
        self.sheet = Some(Sheet::new(page, origin, self.sheets));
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

    fn act(&mut self, a: Act, now: f64) {
        match a {
            Act::Nothing => {}
            Act::Outside => self.close_sheet(),
            Act::Toast => {
                if let Some(t) = &mut self.toast {
                    t.leave();
                }
            }
            Act::Start(vm) => self.vm_op(vm.clone(), Op::VmStart { vm }, Some(State::Starting)),
            Act::Stop(vm) => self.vm_op(vm.clone(), Op::VmStop { vm }, Some(State::Stopping)),
            Act::Wake(vm) => self.vm_op(vm.clone(), Op::VmWake { vm, reason: Default::default() }, None),
            Act::Sleep(vm) => self.vm_op(vm.clone(), Op::VmSleep { vm, by_guest: false, alarm_ms: None }, None),
            Act::Show(vm) => match way_back().filter(|_| !std::mem::replace(&mut self.told, true)) {
                Some(way) => {
                    self.say(way.into(), false);
                    self.show_at = Some((now + READ_S, vm));
                }
                None => {
                    self.show_at = None;
                    self.request(Op::VmShow { vm }, Ask::Show);
                }
            },
            Act::Edit(id) => {
                if self.model.vm(&id).is_some() {
                    self.open(Box::new(vmpage::VmPage::new(&id)), Origin::Pill(id));
                }
            }
            Act::Settings => self.wishes.push(Wish::Page("phone".into())),
            Act::PowerMenu => self.open(Box::new(power::Power), Origin::Settings),
            Act::Status => self.open(Box::new(power::Power), Origin::Status),
            Act::Add => {
                self.request(Op::StoreStatus, Ask::Store);
                self.request(Op::StoreList, Ask::Shop);
                self.open(Box::new(add::Add::default()), Origin::Add);
            }
            Act::Page(_) | Act::Of(..) => {
                let mut fx = Fx::default();
                if let Some(s) = self.sheet.as_mut().filter(|s| !s.closing) {
                    s.page.act(&cx!(self, now, 0.0), &a, &mut fx);
                }
                self.apply(fx, now);
            }
        }
    }

    fn apply(&mut self, fx: Fx, now: f64) {
        let serial = self.sheet.as_ref().map_or(0, |s| s.serial);
        for (op, name) in fx.asks {
            let who = match op {
                Op::StoreStatus if name.is_empty() => Ask::Store,
                Op::StoreInstall { .. } if name.is_empty() => Ask::Install,
                _ if name.is_empty() => Ask::Quiet,
                _ => Ask::Page(serial, name),
            };
            self.request(op, who);
        }
        for (op, done) in fx.tells {
            self.request(op, Ask::Tell(done));
        }
        self.wishes.extend(fx.wishes);
        if let Some((s, error)) = fx.toast {
            self.say(s, error);
        }
        if fx.close {
            self.close_sheet();
        }
        for a in fx.acts {
            self.act(a, now);
        }
    }

    fn incoming(&mut self, now: f64) {
        for i in self.daemon.poll(now) {
            self.dirty = true;
            match i {
                Incoming::Connected => {
                    self.feed.connected(true);
                    self.request(Op::RegionStatus, Ask::Region);
                    self.request(Op::StoreStatus, Ask::Store);
                }
                Incoming::Lost => self.feed.connected(false),
                Incoming::Topic(t, v) => {
                    let sheet = self.sheet.as_ref().is_some_and(|s| !s.closing && matches!(s.origin, Origin::Settings | Origin::Status));
                    if self.feed.topic(t, v) && !sheet {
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
                if let Some(l) = of::<StoreList>(r).filter(|l| l.error.is_none()) {
                    self.feed.shop(l);
                }
            }
            Ask::Region => {
                if let Some(r) = of::<RegionStatus>(r) {
                    self.feed.clock24(r.conf.clock24);
                }
            }
            Ask::Page(serial, name) => {
                let mut fx = Fx::default();
                match self.sheet.as_mut().filter(|s| s.serial == serial && !s.closing) {
                    Some(s) => s.page.answer(&cx!(self, now, 0.0), name, r, &mut fx),
                    None => return,
                }
                self.apply(fx, now);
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
                if !seen {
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
        self.metrics = Metrics::new(screen, &self.theme);
        self.incoming(now);
        self.dirty |= crate::icons::collect();
        self.learn(now);
        if !self.model.seen {
            (self.finger, self.moving) = (None, false);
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
        match self.show_at.take_if(|(t, _)| now >= *t) {
            Some((_, vm)) => self.act(Act::Show(vm), now),
            None => self.show_at.iter().for_each(|(t, _)| out.due(Next::At(*t))),
        }
        self.learn(now);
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
        let lifted = self.sheet.as_ref().and_then(|s| match &s.origin {
            Origin::Pill(id) => Some((id.clone(), s.lift())),
            _ => None,
        });
        self.home.draw(&cx, &mut out, lifted.as_ref().map(|(i, k)| (i.as_str(), *k)), self.sheet.as_ref().is_some_and(|s| s.covers()));
        if let Some(s) = &mut self.sheet {
            let l = layout::home(&self.metrics, &self.theme, 0);
            let (from, glass) = match &s.origin {
                Origin::Pill(id) => {
                    let glass = self.home.pills.iter().find(|p| p.id == *id).map_or(self.theme.glass.off, |p| p.material());
                    // a pill that is gone: the sheet sinks away
                    (self.home.place(&cx, id).unwrap_or(l.empty.moved(vec2(0.0, self.metrics.size.y))), glass)
                }
                Origin::Status => (Rect { x: l.status.right() - 110.0, w: 110.0, ..l.status }, self.theme.glass.button),
                Origin::Settings => (l.settings, self.theme.glass.button),
                Origin::Add => (l.add, self.theme.glass.button),
            };
            let pill = match &s.origin {
                Origin::Pill(id) => self.home.parts(&cx, id),
                _ => None,
            };
            s.draw(&cx, &mut out, from, glass, pill);
        }
        self.home.status(&cx, &mut out, wall, self.sheet.as_ref().is_none_or(|s| s.closing));
        self.sheet.take_if(|s| s.gone());
        if let Some(t) = &mut self.toast {
            t.draw(&cx, &mut out);
        }
        self.toast.take_if(|t| t.gone());

        let next = out.next.unwrap_or(Next::Idle);
        self.moving = next == Next::Now;
        self.hits = out.hits;
        let parallax = -self.home.scroll.pos * self.theme.background.parallax;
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
        let Some(s) = self.sheet.as_mut().filter(|s| !s.closing) else { return };
        // its VM is gone (removed, here or elsewhere)
        if let Origin::Pill(id) = &s.origin
            && self.model.known
            && self.model.vm(id).is_none()
        {
            return self.close_sheet();
        }
        let mut fx = Fx::default();
        if let Some(t) = s.page.tick(&cx!(self, now, 0.0), &mut fx) {
            out.due(Next::At(t));
        }
        self.apply(fx, now);
    }
}
