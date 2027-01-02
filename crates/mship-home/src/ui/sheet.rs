//! The bottom sheet, one for everything: it slides up from below the screen as one piece, holds a page and scrolls it,
//! hangs on the finger, and slides down again. What lies below it is a picture meanwhile (see `App::frame`).

use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Item, Layer, Next};

use super::glide::Glide;
use super::kit::{Act, CLEAR, Cx, Fx, Out};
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
    pub closing: bool,
    /// a finger has it, and moved it
    held: bool,
    moved: bool,
    /// the page before this one: its picture from the sheet's corner on, and how long it has been fading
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

impl Sheet {
    pub fn new(page: Box<dyn Page>, of: Of, serial: u64) -> Sheet {
        Sheet {
            page,
            of,
            serial,
            down: None,
            scroll: Scroll::default(),
            height: None,
            closing: false,
            held: false,
            moved: false,
            old: None,
            below: None,
            aim: Aim::default(),
            at: Rect::default(),
        }
    }

    /// Another page in it: the same sheet stays. The page that was there comes back, for its end.
    pub fn turn(&mut self, page: Box<dyn Page>, of: Of, serial: u64, cx: &Cx) -> Box<dyn Page> {
        let mut o = Out::default();
        self.page.draw(&Cx { dt: 0.0, ..*cx }, &mut o, rect(SIDE, HEAD - self.scroll.pos, wide(cx), 0.0));
        for i in &mut o.items {
            // the next page may have a line of the same name: it must not flow out of this one
            if let Item::Text(t) = i {
                t.id ^= 0x5ee7_0ff5_5ee7_0ff5;
            }
        }
        self.old = self.height.is_some().then_some((o.items, 0.0));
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
    /// Caught while it moves.
    pub fn grab(&mut self, p: Vec2) -> bool {
        let moves = self.down.is_some_and(|d| !d.resting()) && self.at.contains(p);
        if moves {
            self.hold();
            self.moved = false;
        }
        moves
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
        self.moved |= by != 0.0;
        if let Some(d) = &mut self.down {
            *d = Glide::at((d.value + by / self.at.h.max(1.0)).clamp(0.0, 1.0));
        }
    }

    /// The finger leaves it with this speed (dp/s). True: it goes.
    pub fn leave(&mut self, speed: f32, (up, down): (f32, f32)) -> bool {
        self.held = false;
        let Some(d) = &mut self.down else { return self.closing };
        // only caught, not moved: on its way again
        let goes = if self.moved { speed > FLICK || (d.value > 1.0 / 3.0 && speed > -FLICK) } else { self.closing };
        let (to, time) = if goes { (1.0, down) } else { (0.0, up) };
        if self.moved { d.toss(to, time, speed / self.at.h.max(1.0)) } else { d.go(to, time) }
        (self.closing, self.moved) = (goes, false);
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
        let height = self.height.get_or_insert_with(|| {
            // drawn once for nobody, to know how high it is
            Glide::at(self.page.draw(&Cx { dt: 0.0, ..*cx }, &mut Out::default(), rect(SIDE, 0.0, wide, 0.0)))
        });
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

        let k = self.old.as_ref().map_or(1.0, |(_, s)| (s / FADE_S).min(1.0));
        let layer = |opacity: f32| Layer { clip: Some(Rect { y: r.y + 2.0, h: (r.h - 2.0).max(0.0), ..r }), feather: 20.0, opacity, ..Layer::default() };
        if let Some((items, s)) = &mut self.old {
            out.push(layer(1.0 - k));
            out.push(Layer { offset: vec2(r.x, r.y), ..Layer::default() });
            out.items.extend(items.iter().cloned());
            out.pop();
            out.pop();
            *s += cx.dt;
            out.due(Next::Now);
        }
        self.old.take_if(|(_, s)| *s > FADE_S);
        out.push(layer(k));
        let hits = out.hits.len();
        let h = self.page.draw(cx, out, rect(r.x + SIDE, r.y + HEAD - self.scroll.pos, wide, 0.0));
        if up {
            self.aim.look(cx, out, &mut self.scroll, (r.y + HEAD, r.bottom() - TAIL));
        } else {
            out.hits.truncate(hits);
        }
        out.focus = None;
        out.pop();
        if let Some(s) = &mut self.height
            && (s.target() - h).abs() > 0.01
        {
            s.go(h, t.motion.sheet_up);
            out.due(Next::Now);
        }
        out.solid(rect(r.center().x - 18.0, r.y + 9.0, 36.0, 4.0), 2.0, t.text.dim.alpha(0.7));
    }
}

/// The page's width in it.
fn wide(cx: &Cx) -> f32 {
    cx.m.size.x - 2.0 * SIDE
}
