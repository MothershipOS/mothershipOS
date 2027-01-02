//! The bottom sheet, one for everything: it slides up from below the screen as one piece, holds a page and scrolls it,
//! hangs on the finger, and slides down again. What lies below it is a picture meanwhile (see `App::frame`).

use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Item, Layer, Next};

use super::glide::Glide;
use super::kit::{Act, CLEAR, Cx, Fx, Out, Touch};
use super::layout;
use super::page::{Aim, Page};
use super::scroll::Scroll;

/// What it is for.
#[derive(Debug, Clone, PartialEq)]
pub enum Of {
    /// this VM's page
    Vm(String),
    Power,
    Add,
    /// a question or a form of a page
    Page,
}

pub struct Sheet {
    pub page: Box<dyn Page>,
    pub of: Of,
    /// which sheet an answer is for
    pub serial: u64,
    /// 0: up, 1: below the screen. None: not drawn yet
    down: Option<Glide>,
    pub scroll: Scroll,
    /// the page's height
    height: Option<Glide>,
    /// the page changes its height from frame to frame
    grows: bool,
    /// where it was scrolled to in the last frame
    stood: f32,
    /// where the finger was that asked for what it shows
    from: Vec2,
    pub closing: bool,
    /// a finger has it
    held: bool,
    /// what it showed in the last frame, from its corner on, and which view that was
    last: (Vec<Item>, u32),
    /// what was there before: it fades, for so long already
    old: Option<(Vec<Item>, f32)>,
    /// the full page it was opened from and lies under, while that one leaves
    pub below: Option<u64>,
    pub aim: Aim,
    /// where it was drawn
    pub at: Rect,
}

/// above the content, for the handle; below it
const HEAD: f32 = 24.0;
const TAIL: f32 = 28.0;
const SIDE: f32 = 26.0;
/// so much from its upper edge pulls it, whatever is scrolled
const GRIP: f32 = 64.0;
/// dp/s: a flick
const FLICK: f32 = 600.0;
/// one page to the next
const FADE_S: f32 = 0.12;
/// a page whose height changes by less than this (dp) in one frame is moving it itself
const STEP: f32 = 40.0;

impl Sheet {
    pub fn new(page: Box<dyn Page>, of: Of, serial: u64) -> Sheet {
        Sheet {
            page,
            of,
            serial,
            down: None,
            scroll: Scroll::default(),
            height: None,
            grows: false,
            stood: 0.0,
            from: Vec2::default(),
            closing: false,
            held: false,
            last: (vec![], 0),
            old: None,
            below: None,
            aim: Aim::default(),
            at: Rect::default(),
        }
    }

    /// Another page in it: the same sheet stays. The page that was there comes back, for its end.
    pub fn turn(&mut self, page: Box<dyn Page>, of: Of, serial: u64, cx: &Cx) -> Box<dyn Page> {
        // the new page's first frame is another view, whatever its number
        self.last.1 = u32::MAX;
        (self.of, self.serial, self.scroll, self.aim, self.below) = (of, serial, Scroll::default(), Aim::default(), None);
        if std::mem::take(&mut self.closing)
            && let Some(d) = &mut self.down
        {
            d.go(0.0, cx.theme.motion.sheet_up);
        }
        std::mem::replace(&mut self.page, page)
    }

    /// Its page is told when the sheet is gone: until then it can be caught.
    pub fn close(&mut self, time: f32) {
        if !self.closing {
            self.closing = true;
            self.down.get_or_insert(Glide::at(1.0)).go(1.0, time);
        }
    }

    /// The page's end.
    pub fn closed(mut self) -> Fx {
        let mut fx = Fx::default();
        self.page.closed(&mut fx);
        fx
    }

    /// Nothing of it is seen any more.
    pub fn gone(&self) -> bool {
        self.closing && !self.held && self.down.is_none_or(|d| d.resting())
    }

    pub fn up(&self) -> bool {
        !self.closing && !self.held && self.down.is_some_and(|d| d.resting())
    }

    // ------------------------------------------------ the finger
    /// It is on its way under `p`. A touch alone doesn't stop it (it may be the second of two taps), a move takes it.
    pub fn flies(&self, p: Vec2) -> bool {
        self.down.is_some_and(|d| !d.resting()) && self.at.contains(p)
    }

    fn hold(&mut self) {
        self.held = true;
        self.down = self.down.map(|d| Glide::at(d.value));
    }

    /// Whether a finger that came down at `p` and moves down has the sheet, and not what is in it.
    pub fn pulls(&self, p: Vec2) -> bool {
        self.scroll.pos <= 0.0 || (self.at.contains(p) && p.y < self.at.y + GRIP)
    }

    /// It follows the finger, never higher than it stands.
    pub fn pull(&mut self, by: f32) {
        self.hold();
        if let Some(d) = &mut self.down {
            *d = Glide::at((d.value + by / self.at.h.max(1.0)).clamp(0.0, 1.0));
        }
    }

    /// The finger leaves it with this speed (dp/s). True: it goes.
    pub fn leave(&mut self, speed: f32, (up, down): (f32, f32)) -> bool {
        self.held = false;
        let Some(d) = &mut self.down else { return self.closing };
        let goes = speed > FLICK || (d.value > 1.0 / 3.0 && speed > -FLICK);
        let (to, time) = if goes { (1.0, down) } else { (0.0, up) };
        d.toss(to, time, speed / self.at.h.max(1.0));
        self.closing = goes;
        goes
    }

    // ------------------------------------------------ the picture
    pub fn draw(&mut self, cx: &Cx, out: &mut Out) {
        let (t, m) = (cx.theme, &cx.m);
        self.scroll.step(cx.dt, t.motion.scroll_friction);
        if self.scroll.moving() {
            out.due(Next::Now);
        }
        let wide = wide(cx);
        let view = self.page.view();
        if self.grows && self.height.as_ref().is_some_and(Glide::resting) {
            // measured before it is drawn: what is below the part that grows stays where it is
            let h = self.page.draw(&Cx { dt: 0.0, ..*cx }, &mut Out::default(), rect(SIDE, 0.0, wide, 0.0));
            self.grows = self.height.as_ref().is_some_and(|s| (s.target() - h).abs() > 0.01);
            if self.grows {
                self.height = Some(Glide::at(h));
            }
        }
        if self.height.is_none() || self.last.1 != view {
            self.from = cx.touch.at;
        }
        let cx = &Cx { touch: Touch { at: self.from, ..cx.touch }, ..*cx };
        if self.height.is_none() || self.last.1 != view {
            // drawn once for nobody, to know how high it is: its height and the keyboard below it move from the same frame on
            let h = self.page.draw(&Cx { dt: 0.0, ..*cx }, &mut Out::default(), rect(SIDE, 0.0, wide, 0.0));
            match &mut self.height {
                None => self.height = Some(Glide::at(h)),
                Some(g) => {
                    g.go(h, t.motion.sheet_up);
                    self.old = Some((std::mem::take(&mut self.last.0), 0.0));
                    self.scroll = Scroll::default();
                }
            }
            self.last.1 = view;
        }
        let height = self.height.get_or_insert(Glide::at(0.0));
        let tall = height.step(cx, out);
        let full = layout::sheet(m, tall + HEAD + TAIL);
        let end = height.target() + HEAD + TAIL;
        self.scroll.max = (end - layout::sheet(m, end).h).max(0.0);

        let down = self.down.get_or_insert_with(|| {
            let mut d = Glide::at(1.0);
            d.go(0.0, t.motion.sheet_up);
            d
        });
        let down = down.step(cx, out);
        let r = full.moved(vec2(0.0, full.h * down));
        self.at = r;
        let seen = 1.0 - down;
        out.items.push(Item::Backdrop { blur: seen, dim: Color::hex(0x010302ff).alpha(0.5 * seen) });
        let up = self.up();
        if !self.closing {
            // not before it is up: the second tap of two meant what was there at the first
            out.hit(rect(0.0, 0.0, m.size.x, m.full), false, if up { Act::Outside } else { Act::Nothing });
        }
        out.hit(r, false, Act::Nothing);
        // its lower corners are never seen
        let radius = t.layout.sheet_radius;
        out.glass(Rect { h: r.h + 2.0 * radius, ..r }, radius, CLEAR, t.glass.sheet, None);

        // one goes before the other comes: two texts over each other are none
        let k = self.old.as_ref().map_or(1.0, |(_, s)| (s / FADE_S).min(1.0));
        let (goes, comes) = ((1.0 - k / 0.6).max(0.0), ((k - 0.4) / 0.6).clamp(0.0, 1.0));
        let layer = |opacity: f32| Layer { clip: Some(Rect { y: r.y + 2.0, h: (r.h - 2.0).max(0.0), ..r }), feather: 20.0, opacity, ..Layer::default() };
        if let Some((items, s)) = &mut self.old {
            out.push(layer(goes));
            out.push(Layer { offset: vec2(r.x, r.y), ..Layer::default() });
            out.items.extend(items.iter().cloned());
            out.pop();
            out.pop();
            *s += cx.dt;
            out.due(Next::Now);
        }
        self.old.take_if(|(_, s)| *s > FADE_S);
        out.push(layer(comes));
        let (hits, items, moving) = (out.hits.len(), out.items.len(), out.moving.len());
        let h = self.page.draw(cx, out, rect(r.x + SIDE, r.y + HEAD - self.scroll.pos, wide, 0.0));
        let stands = up && self.old.is_none() && self.height.as_ref().is_some_and(|s| s.resting() && (s.target() - h).abs() <= 0.01);
        // only a sheet at rest is kept as a picture
        let stood = std::mem::replace(&mut self.stood, self.scroll.pos);
        if !stands || self.scroll.moving() || stood != self.scroll.pos {
            out.mingle();
        }
        // nothing is touched that is on its way: after a question turned in, other things lie under the finger
        if stands {
            self.aim.look(cx, out, &mut self.scroll, (r.y + HEAD, r.bottom() - TAIL));
        } else {
            out.hits.truncate(hits);
        }
        out.focus = None;
        // a line of the same name elsewhere (below, in the view before) must not flow into this one
        let own = (self.serial << 32 | view as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let moving = moving.min(out.moving.len());
        for i in out.items[items..].iter_mut().chain(&mut out.moving[moving..]) {
            if let Item::Text(t) = i {
                t.id ^= own;
            }
        }
        // kept as it lies in the sheet
        self.last.0.clear();
        self.last.0.push(Item::Push(Layer { offset: vec2(-r.x, -r.y), ..Layer::default() }));
        self.last.0.extend_from_slice(&out.items[items..]);
        self.last.0.extend_from_slice(&out.moving[moving..]);
        self.last.0.push(Item::Pop);
        out.pop();
        if let Some(s) = &mut self.height
            && (s.target() - h).abs() > 0.01
        {
            // the page moves it itself in small steps: followed at once; a leap is made smooth
            self.grows = s.resting() && (s.target() - h).abs() < STEP;
            if self.grows { *s = Glide::at(h) } else { s.go(h, t.motion.sheet_up) }
            out.due(Next::Now);
        }
        out.solid(rect(r.center().x - 18.0, r.y + 9.0, 36.0, 4.0), 2.0, t.text.dim.alpha(0.7));
    }
}

/// The page's width in it.
fn wide(cx: &Cx) -> f32 {
    cx.m.size.x - 2.0 * SIDE
}
