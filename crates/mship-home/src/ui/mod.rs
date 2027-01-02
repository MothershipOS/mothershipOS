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
pub mod glide;
pub mod home;
pub mod keyboard;
pub mod kit;
pub mod layout;
pub mod page;
pub mod pages;
pub mod pill;
pub mod place;
pub mod power;
pub mod scroll;
pub mod sheet;
pub mod show;
pub mod shots;
#[cfg(test)]
mod tests;
pub mod toast;
pub mod vmpage;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use mship_core::api::{Op, ShowResult, StoreList, StoreStatus, Topic};
use mship_core::status::RegionStatus;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Rect, Vec2, vec2};
use mship_liquid::scene::{Item, Next, Scene};
use mship_liquid::theme::Theme;
use serde_json::Value;

use crate::daemon::{Daemon, Incoming, Ticket};
use crate::gauge::Gauges;
use crate::input::{Input, Key};
use crate::keep::Keep;
use crate::model::{Feed, Model, State, Work, blocked, way_back};
use crate::term;
use home::Home;
pub use keyboard::Kind;
use keyboard::{Keyboard, Lang};
use kit::{Act, Cx, Fx, Hit, Out, Press, Touch};
use layout::Metrics;
use page::{Full, Page};
use place::Place;
use sheet::{Of, Sheet};
use toast::Toast;

/// What the UI wants from its surroundings; the backend does it, a test looks at it.
#[derive(Debug, Clone, PartialEq)]
pub enum Wish {
    /// the on-screen keyboard, for what is typed now, or none. It is drawn here: no backend hears of it
    Keyboard(Option<Kind>),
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
    pub day: crate::model::Day,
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
    Sleep(String),
    /// it woke, or was awake: now it is shown
    Wake(Op),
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
    /// true: it was to change something: a refusal is said even when the page is gone
    Page(u64, &'static str, bool),
    /// the first of a line of work
    Work(&'static str),
    /// ... and everybody wants to know
    News(News, u64, &'static str, bool),
}

/// Whether it only asks how things are.
fn reads(op: &Op) -> bool {
    use Op::*;
    matches!(
        op,
        PowerGet | Resources | VmList | VmSize { .. } | HandlesList | HandoverStatus | WifiStatus | WifiScan | SshStatus | CpuStatus | RegionStatus
            | RegionCountries | ScreenStatus | PowerStatus | BatteryStatus | BtStatus | BtScan | StoreList | StoreStatus | CheckRun
    )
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
    /// has to stay where it is, on a button that fills
    Hold,
    Scroll,
    /// came down on the sheet while that moves: takes it when it moves itself
    Catch,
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
/// what confirms something stood still, and no finger was down, for this long (s) before a touch counts
const SURE_S: f64 = 0.5;
/// what is gone for good is held for this long (s)
const HOLD_S: f64 = 1.5;
/// this far (dp), and a sheet on its way is the finger's
const CATCH: f32 = 3.0;
/// a swipe to the right from here (dp from the left edge) goes back
const EDGE: f32 = 20.0;
const LONG_PRESS_S: f64 = 0.5;
const FRAME_S: f64 = 1.0 / 60.0;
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
    /// the theme in use: its `layout.width_dp` is the chosen size's
    theme: Theme,
    /// the width the theme itself says
    theme_wide: f32,
    /// the UI's own choices
    keep: Keep,
    /// the keyboard's language as last kept
    kept_lang: Lang,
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
    /// what is being measured, and whether a curve of it is seen
    gauge: Option<(Arc<Gauges>, bool)>,
    /// over pages and sheets
    keyboard: Keyboard,
    /// it was shown just now, and has not been told what stands before the caret
    fresh: bool,
    /// a password can be read on the screen
    secret: bool,
    /// what lies below a sheet: drawn once, at rest, when the sheet comes, and kept until it is gone
    below: Option<Below>,
    toast: Option<Toast>,
    /// what confirms something, where it is, and since when it stands there
    sures: Vec<(Act, Rect, f64)>,
    /// of those, what has to be held
    holds: Vec<Act>,
    /// when the last finger went up
    lifted: f64,
    /// when a tap closed a sheet: beside it, or on a button of it
    beside: f64,
    touch: Touch,
    hits: Vec<Hit>,
    finger: Option<Finger>,
    presses: Vec<Press>,
    metrics: Metrics,
    /// the screen without what the keyboard covers
    low: Metrics,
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

struct Below {
    items: Vec<Item>,
    hits: Vec<Hit>,
    sures: Vec<Act>,
    holds: Vec<Act>,
    /// the screen, and the page it is; None: the home screen
    of: (Screen, Option<usize>),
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
        Cx { model: &$a.model, theme: &$a.theme, m: $a.metrics, now: $now, dt: $dt, presses: &$a.presses, touch: $a.touch }
    };
}

impl App {
    pub fn new(daemon: Box<dyn Daemon>, theme: Theme) -> App {
        let metrics = Metrics::new(Screen { px: (1080, 2160), top_inset_px: 0 }, &theme);
        let keyboard = Keyboard::new();
        App {
            daemon,
            theme_wide: theme.layout.width_dp,
            theme,
            keep: Keep::default(),
            kept_lang: keyboard.lang(),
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
            gauge: None,
            keyboard,
            fresh: false,
            secret: false,
            below: None,
            toast: None,
            sures: vec![],
            holds: vec![],
            lifted: f64::MIN,
            beside: f64::MIN,
            touch: Touch::default(),
            hits: vec![],
            finger: None,
            presses: vec![],
            metrics,
            low: metrics,
            last: 0.0,
            moving: false,
            minute: None,
            store_at: None,
            owed: true,
            told: false,
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme_wide = theme.layout.width_dp;
        self.theme = theme;
        self.resize();
    }

    /// The choices kept from before, and where the next ones go. Without this nothing is kept.
    pub fn set_keep(&mut self, keep: Keep) {
        let langs = keep.langs();
        self.keyboard.set_langs(&langs);
        if let Some(l) = keep.lang() {
            self.keyboard.set_lang(l);
        }
        self.kept_lang = self.keyboard.lang();
        self.model.size = keep.size();
        self.keep = keep;
        self.resize();
    }

    /// The screen's width in dp as it is drawn: what a backend has to convert a finger's place with.
    pub fn width_dp(&self) -> f32 {
        self.theme.layout.width_dp
    }

    /// The chosen size on the theme's width; what was drawn for the old one is gone.
    fn resize(&mut self) {
        self.theme.layout.width_dp = self.keep.size().width_dp(self.theme_wide);
        self.below = None;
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

    /// Something lies over the home screen.
    pub fn inside(&self) -> bool {
        self.top().is_some() || self.sheet_open()
    }

    /// A password can be read on the screen now: no picture is taken of it.
    pub fn secret(&self) -> bool {
        self.secret
    }

    pub fn keyboard(&self) -> Option<Kind> {
        self.keyboard.shown()
    }

    /// What can be touched, as of the last frame (tests, recordings).
    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    // ------------------------------------------------ input
    pub fn input(&mut self, i: Input, now: f64) {
        let keys = match i {
            Input::Down(p) if self.keyboard.covers(p) => self.keyboard.down(p, now),
            Input::Move(p) if self.keyboard.holds() => self.keyboard.moved(p, now),
            Input::Up(p) if self.keyboard.holds() => self.keyboard.up(p, now),
            Input::Extra(id, touch, p) => self.keyboard.extra(id, touch, p, now),
            i => return self.take(i, now),
        };
        keys.into_iter().for_each(|i| self.take(i, now));
    }

    fn take(&mut self, i: Input, now: f64) {
        match i {
            Input::Down(p) => self.down(p, now),
            Input::Move(p) => self.moved(p, now),
            Input::Up(p) => self.up(p, now),
            Input::Cancel => {
                self.keyboard.cancel();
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
                    self.take(i, now);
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

    /// A touch of `act` is meant: always, but for what confirms something.
    fn sure(&self, act: &Act, now: f64) -> bool {
        let still = self.sures.iter().find(|s| s.0 == *act).map(|s| s.2);
        still.is_none_or(|t| now >= t.max(self.lifted) + SURE_S)
    }

    /// What is below a sheet that goes takes no tap yet, nor right after one beside the sheet: that may be the second of two.
    fn early(&self, now: f64) -> bool {
        match &self.sheet {
            Some(s) if !s.closing => false,
            Some(s) if s.below.is_none() => true,
            _ => now < self.beside + SURE_S,
        }
    }

    fn down(&mut self, p: Vec2, now: f64) {
        self.touch.at = p;
        if self.sheet.as_ref().is_some_and(|s| s.flies(p)) {
            self.finger = Some(Finger { start: p, last: p, since: now, hit: None, mode: Mode::Catch, track: [(now, p)].into() });
            return;
        }
        let caught = self.scroll().hold();
        let early = self.early(now);
        // (it can still be scrolled)
        let hit = self.hits.iter().rev().find(|h| h.at(p)).filter(|h| !early || h.act == Act::Toast).cloned();
        // perhaps the second of the taps that opened the question: it is no answer, and not kept for later
        if hit.as_ref().is_some_and(|h| !self.sure(&h.act, now)) {
            self.finger = Some(Finger { start: p, last: p, since: now, hit: None, mode: Mode::Done, track: [(now, p)].into() });
            return;
        }
        // a question on a pill: a touch anywhere else takes it back
        if !matches!(&hit, Some(Hit { act: Act::AskStop(id) | Act::Stop(id), .. }) if self.home.asks(id)) {
            self.home.unask();
        }
        let bare = hit.as_ref().is_none_or(|h| h.act == Act::Nothing);
        let mode = match self.room() {
            Some(r) if bare && r.contains(p) => Mode::Raw,
            _ if caught => Mode::Scroll,
            _ if hit.as_ref().is_some_and(|h| self.holds.contains(&h.act)) => Mode::Hold,
            _ => Mode::Tap,
        };
        if let (Some(h), Mode::Tap | Mode::Hold) = (&hit, mode)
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
        if f.mode == Mode::Hold && !f.hit.as_ref().is_some_and(|h| h.at(p)) {
            self.release(false);
            f.mode = Mode::Done;
        }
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
                    Some(s) if !s.closing && s.pulls(f.start) && way.y > 0.0 && !level => Mode::Pull,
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
        if f.mode == Mode::Catch && way.len() > CATCH {
            f.mode = if self.sheet.is_some() { Mode::Pull } else { Mode::Done };
        }
        match f.mode {
            Mode::Scroll => self.scroll().drag(d),
            Mode::Pull => {
                if let Some(s) = &mut self.sheet {
                    s.pull(d);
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
        self.lifted = now;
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
            if h.slide.is_some() { self.slide(&f, p, true, now) } else { self.act(h.act.clone(), now) }
        }
    }

    /// The finger left what it moved.
    fn let_go(&mut self, f: &Finger, speed: Vec2, now: f64) {
        self.scroll().fling(if f.mode == Mode::Scroll { speed.y } else { 0.0 });
        match f.mode {
            Mode::Pull => {
                let t = &self.theme.motion;
                if self.sheet.as_mut().is_some_and(|s| s.leave(speed.y, (t.sheet_up, t.sheet_down))) {
                    self.hush();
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
        match w {
            Wish::Keyboard(Some(kind)) => {
                self.fresh |= self.keyboard.shown() != Some(kind);
                self.keyboard.show(kind);
            }
            Wish::Keyboard(None) => self.keyboard.hide(),
        }
    }

    /// Something else comes over what was typed in.
    fn hush(&mut self) {
        if self.keyboard.shown().is_some() {
            self.keyboard.hide();
        }
    }

    /// The end of a page or a sheet: its last wishes.
    fn last_wishes(&mut self, fx: Fx) {
        for (op, _) in fx.asks {
            self.request(op, Ask::Quiet);
        }
        for (op, done) in fx.tells {
            self.request(op, Ask::Tell(done));
        }
        fx.works.into_iter().for_each(|w| self.hand_over(w));
        fx.wishes.into_iter().for_each(|w| self.wish(w));
    }

    fn close_sheet(&mut self) {
        if let Some(s) = self.sheet.as_mut().filter(|s| !s.closing) {
            s.close(self.theme.motion.sheet_down);
            // the tap that closed it, on a button of it too
            self.beside = self.beside.max(self.lifted);
            self.hush();
        }
    }

    /// A sheet's page has ended; the keyboard is somebody else's by now.
    fn bury(&mut self, mut fx: Fx) {
        fx.wishes.retain(|w| !matches!(w, Wish::Keyboard(_)));
        self.last_wishes(fx);
    }

    /// In a sheet from below, or in the one that is there.
    fn open(&mut self, page: Box<dyn Page>, of: Of) {
        // tapped twice
        if of != Of::Page && self.sheet.as_ref().is_some_and(|s| !s.closing && s.of == of) {
            return;
        }
        self.hush();
        self.home.unask();
        self.scroll().fling(0.0);
        self.serial += 1;
        let Some(s) = &mut self.sheet else {
            self.sheet = Some(Sheet::new(page, of, self.serial));
            return;
        };
        let mut old = s.turn(page, of, self.serial, &Cx { m: self.low, ..cx!(self, self.last, 0.0) });
        let mut fx = Fx::default();
        old.closed(&mut fx);
        self.bury(fx);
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
        // the page slides in over the sheet, whether that waits or goes
        let mut under = self.sheet.take();
        if let Some(s) = &mut under {
            s.below = None;
            if !matches!(s.of, Of::Vm(_)) {
                s.close(self.theme.motion.sheet_down);
            }
        }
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
        let serial = p.serial;
        let over = p.under.take().and_then(|mut s| {
            s.below = Some(serial);
            self.sheet.replace(s)
        });
        self.last_wishes(fx);
        if let Some(s) = over {
            self.bury(s.closed());
        }
    }

    /// Whatever lies over the home screen goes.
    fn go_home(&mut self) {
        (0..self.pages.len()).rev().for_each(|i| self.close_page(i));
        // a page may have had a VM's sheet below it
        self.close_sheet();
        self.home.unask();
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

    /// `show` brings the VM onto the screen, once it is awake.
    fn to_screen(&mut self, vm: String, show: Op) {
        // while the screen changes hands; the VM's page says it too
        if let Some(way) = way_back().filter(|_| !std::mem::replace(&mut self.told, true)) {
            self.say(way.into(), false);
        }
        // mothershipd wakes only who is given the phone's own screen
        if self.model.vm(&vm).is_some_and(|v| v.state == State::Asleep) {
            self.request(Op::VmWake { vm, reason: Default::default() }, Ask::Wake(show));
        } else {
            self.request(show, Ask::Show);
        }
    }

    /// Do it as if it were touched (also for tests and recordings).
    pub fn act(&mut self, a: Act, now: f64) {
        match a {
            Act::Nothing => {}
            Act::Outside => {
                self.beside = now;
                self.close_sheet();
            }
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
            Act::Sleep(vm) => {
                self.feed.ask(&vm, State::Busy(crate::model::FALLS.into()));
                self.dirty = true;
                self.request(Op::VmSleep { vm: vm.clone(), by_guest: false, alarm_ms: None }, Ask::Sleep(vm));
            }
            Act::Show(vm) => match show::way(&self.model, &vm) {
                show::Way::Show => self.to_screen(vm.clone(), Op::VmShow { vm }),
                show::Way::Ask(q) => self.open(Box::new(q), Of::Page),
                show::Way::No(why) => self.say(why, true),
            },
            Act::Screen(vm) => self.to_screen(vm.clone(), Op::VmScreen { vm }),
            Act::Edit(id) => {
                if self.model.vm(&id).is_some() {
                    self.open(Box::new(vmpage::VmPage::new(&id)), Of::Vm(id));
                }
            }
            Act::Settings => self.go(Place::Phone),
            Act::Go(p) => self.go(p),
            Act::Back => self.back(now),
            // the power key held is meant; a touch may be a slip
            Act::PowerMenu => self.open(Box::new(power::Power::new(false)), Of::Power),
            Act::Status => self.open(Box::new(power::Power::new(true)), Of::Power),
            Act::Add => {
                self.request(Op::StoreStatus, Ask::Store);
                self.request(Op::StoreList, Ask::Shop);
                self.open(Box::new(add::Add::default()), Of::Add);
            }
            Act::Page(_) | Act::Of(..) => self.with_live(now, |p, cx, fx| p.act(cx, &a, fx)),
        }
    }

    /// `serial`: the page or sheet that wants it.
    fn apply(&mut self, fx: Fx, serial: u64, now: f64) {
        for (op, name) in fx.asks {
            let changes = !reads(&op);
            let who = match op {
                Op::StoreStatus if name.is_empty() => Ask::Store,
                Op::StoreInstall { .. } if name.is_empty() => Ask::Install,
                _ if name.is_empty() => Ask::Quiet,
                _ => News::of(&op).map_or(Ask::Page(serial, name, changes), |n| Ask::News(n, serial, name, changes)),
            };
            self.request(op, who);
        }
        for (op, done) in fx.tells {
            self.request(op, Ask::Tell(done));
        }
        fx.works.into_iter().for_each(|w| self.hand_over(w));
        fx.wishes.into_iter().for_each(|w| self.wish(w));
        if let Some((s, error)) = fx.toast {
            self.say(s, error);
        }
        if fx.clock {
            self.request(Op::RegionStatus, Ask::Region);
        }
        if let Some(size) = fx.size {
            self.keep.set_size(size);
            self.model.size = size;
            self.resize();
        }
        if let Some(r) = fx.sample.and_then(|want| self.daemon.sample(want)) {
            let r = serde_json::to_value(r).map_err(|e| e.to_string());
            self.answer(Ask::Page(serial, "sample", false), r, now);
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
            self.open(page, Of::Page);
        }
        for a in fx.acts {
            self.act(a, now);
        }
    }

    /// At the end of its line; asked for at once if that was empty.
    fn hand_over(&mut self, w: Work) {
        if self.model.waits(w.line, &w.key) {
            return;
        }
        let first = !self.model.work.iter().any(|x| x.line == w.line);
        let all = self.model.jobs.entry(w.line).or_default();
        *all = if first { 1 } else { *all + 1 };
        if first {
            self.request(w.op.clone(), Ask::Work(w.line));
        }
        self.model.work.push(w);
    }

    /// The first of a line is answered: every open page hears it, and the next one goes.
    fn worked(&mut self, line: &'static str, r: Result<Value, String>, now: f64) {
        let Some(i) = self.model.work.iter().position(|w| w.line == line) else { return };
        let w = self.model.work.remove(i);
        if let Some(news) = News::of(&w.op) {
            self.news(news, &r);
            self.dirty = true;
            self.learn(now);
        }
        // nobody is there to do the others either; and a refused country takes the time zone with it that was to follow
        if !self.feed.is_connected() || r.is_err() && matches!(w.op, Op::RegionCountry { .. }) {
            self.model.work.retain(|w| w.line != line);
        }
        let cx = cx!(self, now, 0.0);
        let (mut shown, mut all) = (false, vec![]);
        let sheets = self.sheet.iter_mut().filter(|s| !s.closing).map(|s| (s.serial, &mut s.page));
        let pages = self.pages.iter_mut().filter(|p| !p.closing);
        for (serial, page) in pages.flat_map(|p| std::iter::once((p.serial, &mut p.page)).chain(p.under.iter_mut().map(|s| (s.serial, &mut s.page)))).chain(sheets) {
            let mut fx = Fx::default();
            shown |= page.worked(&cx, line, &w.key, &r, &mut fx);
            all.push((fx, serial));
        }
        if let Some(next) = self.model.work.iter().find(|w| w.line == line).map(|w| w.op.clone()) {
            self.request(next, Ask::Work(line));
        }
        all.into_iter().for_each(|(fx, serial)| self.apply(fx, serial, now));
        if let Err(e) = r
            && !shown
        {
            self.say(e, true);
        }
    }

    fn news(&mut self, news: News, r: &Result<Value, String>) {
        let Ok(v) = r else { return };
        match news {
            News::Store => serde_json::from_value(v.clone()).into_iter().for_each(|s| self.feed.store(s)),
            News::Shop => serde_json::from_value(v.clone()).into_iter().for_each(|l| self.feed.shop(l)),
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

    /// What the last frame needs measured.
    fn gauge(&mut self, what: Option<(Arc<Gauges>, bool)>, now: f64) {
        let same = match (&self.gauge, &what) {
            (Some((a, seen)), Some((b, sees))) => Arc::ptr_eq(a, b) && seen == sees,
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            self.daemon.gauge(what.as_ref().map(|(g, seen)| (g, *seen)), now);
            self.gauge = what;
        }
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
        let mut worked = vec![];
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
                    let menu = self.feed.topic(t, v);
                    if t == Topic::Vms {
                        self.feed.manifests(|vm| self.daemon.manifest(vm));
                    }
                    if menu {
                        self.act(Act::PowerMenu, now);
                    }
                    if self.feed.take_home() {
                        self.go_home();
                    }
                }
                Incoming::Answer(t, r) => {
                    match self.asks.remove(&t) {
                        // mothershipd may be gone: that comes after the answers
                        Some(Ask::Work(line)) => worked.push((line, r)),
                        Some(who) => self.answer(who, r, now),
                        None => {}
                    }
                }
            }
        }
        worked.into_iter().for_each(|(line, r)| self.worked(line, r, now));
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
            Ask::Sleep(id) => match r {
                Ok(_) => self.feed.slept(&id),
                Err(e) => self.answer(Ask::Vm { id, start: false }, Err(e), now),
            },
            // one that woke by itself meanwhile is "not asleep": shown all the same
            Ask::Wake(show) => self.request(show, Ask::Show),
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
            Ask::News(news, serial, name, changes) => {
                self.news(news, &r);
                // the page reads it in the model
                self.dirty = true;
                self.learn(now);
                self.answer(Ask::Page(serial, name, changes), r, now);
            }
            Ask::Page(serial, name, changes) => {
                let gone = !self.pages.iter().any(|p| !p.closing && (p.serial == serial || p.under.as_ref().is_some_and(|s| s.serial == serial)))
                    && !self.sheet.as_ref().is_some_and(|s| !s.closing && s.serial == serial);
                if let Err(e) = r.as_ref()
                    && gone
                    && changes
                {
                    self.say(e.clone(), true);
                }
                let mut fx = Fx::default();
                // one that closes may still be caught
                let sheets = self.sheet.iter_mut();
                let mut all = vec![];
                for p in self.pages.iter_mut().filter(|p| !p.closing) {
                    all.push((p.serial, &mut p.page));
                    all.extend(p.under.iter_mut().map(|s| (s.serial, &mut s.page)));
                }
                let Some((_, page)) = all.into_iter().chain(sheets.map(|s| (s.serial, &mut s.page))).find(|(s, _)| *s == serial) else { return };
                page.answer(&cx!(self, now, 0.0), name, r, &mut fx);
                self.apply(fx, serial, now);
            }
            Ask::Work(line) => self.worked(line, r, now),
            Ask::Topics => {
                if let Err(e) = r {
                    log::info!("topics: {e}");
                }
            }
        }
    }

    fn learn(&mut self, now: f64) {
        if std::mem::take(&mut self.dirty) {
            let (seen, day) = (self.model.seen, self.model.day);
            let (work, jobs) = (std::mem::take(&mut self.model.work), std::mem::take(&mut self.model.jobs));
            self.model = Model { work, jobs, day, ..self.feed.model() };
            self.model.size = self.keep.size();
            if self.model.seen != seen {
                self.daemon.seen(self.model.seen);
                self.minute = None;
                if seen {
                    // the finger that is down now is for whoever has the screen
                    self.take(Input::Cancel, now);
                    // no news any more for who comes back
                    self.toast.take_if(|t| way_back().is_some_and(|w| t.says(w)));
                } else {
                    self.request(Op::RegionStatus, Ask::Region);
                    self.request(Op::StoreStatus, Ask::Store);
                    self.toast.take_if(|t| t.over(now));
                }
            }
        }
    }

    // ------------------------------------------------ a frame
    /// Take what the daemon has, move everything on to `now` (seconds, only forward), and say what to draw.
    pub fn frame(&mut self, screen: Screen, now: f64, wall: Wall) -> Frame {
        self.model.day = wall.day;
        // a motion that begins now has not been going on since the last frame, which may be minutes ago: it is one frame old,
        // so that what a finger let go doesn't stop for a moment
        let dt = (now - self.last).clamp(0.0, if self.moving { 1.0 } else { FRAME_S }) as f32;
        self.last = now;
        self.term.look_away();
        self.metrics = Metrics::new(screen, &self.theme);
        self.incoming(now);
        self.dirty |= crate::icons::collect();
        self.learn(now);
        self.subscribe();
        if !self.model.seen && !self.owed {
            // what it held goes its way: nobody tells when this finger leaves
            if let Some(f) = self.finger.take() {
                self.let_go(&f, Vec2::default(), now);
            }
            self.home.unask();
            self.keyboard.cancel();
            self.secret = false;
            self.moving = false;
            self.presses.clear();
            self.hits.clear();
            self.gauge(None, now);
            return Frame { scene: None, next: Next::Idle };
        }

        let mut out = Out::default();
        // not only at the minute: the time may have been set
        out.due(Next::At(now + wall.left_s.clamp(0.05, CLOCK_S)));
        self.ask_store(now, wall, &mut out);
        self.long_press(now, &mut out);
        self.held(now, dt, &mut out);
        self.tick(now, &mut out);
        if !self.inside() {
            self.hush();
        }
        if self.keyboard.lang() != self.kept_lang {
            self.kept_lang = self.keyboard.lang();
            self.keep.set_lang(self.kept_lang);
        }
        let (keys, next) = self.keyboard.tick(now);
        keys.into_iter().for_each(|i| self.take(i, now));
        if let Some(t) = next {
            out.due(Next::At(t));
        }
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
        // the keyboard is on top of what it takes the room from
        let mut keys = Out::default();
        let foot = self.keyboard.draw(&cx, &mut keys);
        let low = Cx { m: self.metrics.above(foot), ..cx };
        // what isn't scrolled gets its room at once: a terminal would have another size in each frame
        let fixed = Cx { m: self.metrics.above(self.keyboard.shown().map_or(0.0, |_| self.keyboard.height(&cx.m))), ..cx };
        self.home.sync(&cx);
        self.low = low.m;
        // what a page covers isn't drawn; the home screen and the pages never have a finger for the one above them
        self.pages.iter_mut().for_each(|p| p.step(&cx, &mut out));
        let first = self.pages.iter().rposition(Full::covers);
        let top = self.pages.iter().rposition(|p| !p.closing);
        let n = self.pages.len();
        // a sheet lies before the page it was opened from, else on top
        let spot = self.sheet.as_ref().map(|s| s.below.and_then(|b| self.pages.iter().position(|p| p.serial == b)).unwrap_or(n));
        let sheet_at = |pages: &[Full], i: usize| spot == Some(i) || pages.get(i).is_some_and(|p| p.under.is_some());
        let aside = |pages: &[Full], i: usize| pages.get(i).filter(|_| !sheet_at(pages, i)).map(|p| p.aside(&cx));
        let next = first.map_or(0, |f| f + 1);
        if !sheet_at(&self.pages, next) {
            self.below = None;
        } else if self.below.as_ref().is_none_or(|b| b.of != (screen, first)) {
            // a second later everything in it has come to rest
            let still = Cx { dt: 1.0, presses: &[], ..cx };
            let mut o = Out::default();
            match first {
                Some(f) => self.pages[f].draw(&still, &mut o),
                None => self.home.draw(&still, &mut o),
            }
            // kept with everything else: a curve stands still there
            o.mingle();
            self.below = Some(Below { items: o.items, hits: o.hits, sures: o.sures, holds: o.holds, of: (screen, first) });
        }
        if let Some(b) = &self.below {
            out.items.extend(b.items.iter().cloned());
            if top == first {
                out.hits.extend(b.hits.iter().cloned());
                out.sures.extend(b.sures.iter().cloned());
                out.holds.extend(b.holds.iter().cloned());
            }
        } else if first.is_none() {
            let aside = aside(&self.pages, 0);
            out.items.extend(aside.map(Item::Push));
            self.home.draw(&cx, &mut out);
            out.items.extend(aside.map(|_| Item::Pop));
            if top.is_some() {
                out.hits.clear();
            }
        }
        for i in if self.below.is_some() { next } else { first.unwrap_or(0) }..n {
            if first != Some(i) {
                let hits = out.hits.len();
                if let Some(s) = &mut self.pages[i].under {
                    s.draw(&low, &mut out);
                    out.hits.truncate(hits);
                }
                if let Some(s) = self.sheet.as_mut().filter(|_| spot == Some(i)) {
                    s.draw(&low, &mut out);
                }
            }
            let aside = aside(&self.pages, i + 1);
            let hits = out.hits.len();
            out.items.extend(aside.map(Item::Push));
            let m = if self.pages[i].page.fixed() { &fixed } else { &low };
            self.pages[i].draw(m, &mut out);
            if aside.is_some() {
                out.mingle();
            }
            out.items.extend(aside.map(|_| Item::Pop));
            if top != Some(i) {
                out.hits.truncate(hits);
            }
        }
        if !out.moving.is_empty() {
            out.items.push(Item::Still);
            out.mingle();
        }
        if let Some(s) = self.sheet.as_mut().filter(|_| spot == Some(n)) {
            s.draw(&low, &mut out);
            if !out.moving.is_empty() {
                out.items.push(Item::Still);
                out.mingle();
            }
        }
        let gauge = out.gauge.take();
        self.home.status(&cx, &mut out, wall, self.sheet.as_ref().is_none_or(|s| s.closing));
        let unders = self.pages.iter_mut().map(|p| &mut p.under);
        let gone: Vec<Sheet> = unders.chain([&mut self.sheet]).filter_map(|s| s.take_if(|s| s.gone())).collect();
        // one that closes below another that covers it is not seen on its way
        let covered = self.pages.iter().rposition(Full::covers).unwrap_or(0);
        let mut i = 0;
        self.pages.retain(|p| {
            i += 1;
            !(p.gone() || (p.closing && i <= covered))
        });
        if let Some(before) = out.before.take().filter(|_| std::mem::take(&mut self.fresh)) {
            // seen in the next frame
            self.keyboard.context(&before);
            out.due(Next::Now);
        }
        self.secret = out.secret;
        out.items.append(&mut keys.items);
        out.hits.append(&mut keys.hits);
        keys.next.into_iter().for_each(|n| out.due(n));
        if let Some(t) = &mut self.toast {
            t.draw(&low, &mut out);
        }
        self.toast.take_if(|t| t.gone());
        self.gauge(gauge, now);

        for s in gone {
            self.bury(s.closed());
            // what was below is itself again
            out.due(Next::Now);
        }

        let next = out.next.unwrap_or(Next::Idle);
        self.moving = next == Next::Now;
        self.hits = out.hits;
        // since when each stands where it is
        let old = std::mem::take(&mut self.sures);
        self.holds = out.holds;
        for a in out.sures {
            let Some(r) = self.hits.iter().rev().find(|h| h.act == a).map(|h| h.rect) else { continue };
            let since = old.iter().find(|o| o.0 == a && o.1 == r).map_or(now, |o| o.2);
            self.sures.push((a, r, since));
        }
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

    /// A button that has to be held: full, it does it; let go, it runs out again.
    fn held(&mut self, now: f64, dt: f32, out: &mut Out) {
        let on = self.finger.as_ref().filter(|f| f.mode == Mode::Hold).and_then(|f| Some((f.since, f.hit.as_ref()?.act.clone())));
        // it is still there
        match on.filter(|(_, a)| self.hits.iter().any(|h| h.act == *a)) {
            Some((since, act)) => {
                self.touch.held = ((now - since) / HOLD_S).clamp(0.0, 1.0) as f32;
                if self.touch.held >= 1.0 {
                    if let Some(f) = &mut self.finger {
                        f.mode = Mode::Done;
                    }
                    self.release(false);
                    self.act(act, now);
                }
            }
            None if self.touch.held > 0.0 => self.touch.held = (self.touch.held - dt * 4.0).max(0.0),
            None => return,
        }
        out.due(Next::Now);
    }

    fn long_press(&mut self, now: f64, out: &mut Out) {
        let Some(f) = self.finger.as_mut().filter(|f| f.mode == Mode::Tap && f.hit.as_ref().is_some_and(|h| h.act == Act::Settings)) else { return };
        if now < f.since + LONG_PRESS_S {
            out.due(Next::At(f.since + LONG_PRESS_S));
            return;
        }
        f.mode = Mode::Done;
        self.release(false);
        self.act(Act::Status, now);
    }

    fn tick(&mut self, now: f64, out: &mut Out) {
        // their VM is gone (removed, here or elsewhere)
        if self.model.known {
            let gone = |id: &str| self.model.vm(id).is_none();
            let pill = |s: &Sheet| matches!(&s.of, Of::Vm(id) if !s.closing && gone(id)).then_some(s.serial);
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
