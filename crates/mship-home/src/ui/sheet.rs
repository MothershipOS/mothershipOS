//! A sheet of glass over the blurred home screen: it grows out of what opened it, holds a page, scrolls it, and goes back.

use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, rect, vec2};
use mship_liquid::scene::{self, Item, Layer, Material, Next};
use serde_json::Value;

use super::kit::{Act, CLEAR, Cx, Fx, Out, mix, mix_rect, smooth};
use super::layout;
use super::scroll::Scroll;
use crate::input::Input;

/// What is on a sheet.
pub trait Page {
    /// Draw at `at` (x and width; y is its top, already scrolled) and say how high it is. Touches arrive as [`Act`]s:
    /// its own are [`Act::Page`] and [`Act::Of`].
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32;
    fn act(&mut self, _cx: &Cx, _a: &Act, _fx: &mut Fx) {}
    /// Typed text and keys but Back; false: not wanted.
    fn typed(&mut self, _cx: &Cx, _i: &Input, _fx: &mut Fx) -> bool {
        false
    }
    /// True: it went back by itself (a field, a question); false: the sheet closes.
    fn back(&mut self, _cx: &Cx, _fx: &mut Fx) -> bool {
        false
    }
    /// The answer to a request it made with a name.
    fn answer(&mut self, _cx: &Cx, _name: &'static str, _r: Result<Value, String>, _fx: &mut Fx) {}
    /// Once a frame while it is open and seen: what it has to ask again and again. When it wants the next one.
    fn tick(&mut self, _cx: &Cx, _fx: &mut Fx) -> Option<f64> {
        None
    }
    /// It closes: the keyboard, for one, goes with it.
    fn closed(&mut self, _fx: &mut Fx) {}
}

pub enum Origin {
    /// a VM's pill
    Pill(String),
    Settings,
    Status,
    Add,
}

pub struct Sheet {
    pub page: Box<dyn Page>,
    pub origin: Origin,
    /// which sheet an answer is for
    pub serial: u64,
    /// 0: still what it grew out of, 1: open
    pub open: Spring,
    /// pulled down by the finger (dp)
    pub pull: Spring,
    pub scroll: Scroll,
    height: Option<Spring>,
    pub closing: bool,
}

/// above the content, for the handle; below it
const HEAD: f32 = 24.0;
const TAIL: f32 = 20.0;
const SIDE: f32 = 18.0;

impl Sheet {
    pub fn new(page: Box<dyn Page>, origin: Origin, serial: u64) -> Sheet {
        let open = Spring { value: 0.0, velocity: 0.0, target: 1.0 };
        Sheet { page, origin, serial, open, pull: Spring::at(0.0), scroll: Scroll::default(), height: None, closing: false }
    }

    pub fn close(&mut self, fx: &mut Fx) {
        if !self.closing {
            (self.closing, self.open.target) = (true, 0.0);
            self.page.closed(fx);
        }
    }

    pub fn gone(&self) -> bool {
        self.closing && self.open.value < 0.01
    }

    /// How much of its pill is taken by the sheet.
    pub fn lift(&self) -> f32 {
        smooth(self.open.value * 4.0)
    }

    /// `from`: where it grows from, and that thing's glass; `pill`: its parts, if it is one: what the page shows too travels.
    pub fn draw(&mut self, cx: &Cx, out: &mut Out, from: Rect, glass: Material, pill: Option<layout::Pill>) {
        let t = cx.theme;
        let response = t.motion.spring_time * if self.closing { 0.8 } else { 1.0 };
        let k = out.spring(cx, &mut self.open, response, if self.closing { 1.0 } else { t.motion.spring_damping });
        let pull = out.spring(cx, &mut self.pull, 0.35, 1.0);
        self.scroll.step(cx.dt, t.motion.scroll_friction);
        if self.scroll.moving() {
            out.due(Next::Now);
        }

        let wide = cx.m.size.x - 16.0 - 2.0 * SIDE;
        let height = self.height.get_or_insert_with(|| {
            // drawn once for nobody, to know how high it is
            let still = Cx { dt: 0.0, ..*cx };
            Spring::at(self.page.draw(&still, &mut Out::default(), rect(8.0 + SIDE, 0.0, wide, 0.0)))
        });
        let tall = out.spring(cx, height, t.motion.spring_time, 1.0);
        let full = layout::sheet(&cx.m, tall + HEAD + TAIL);
        self.scroll.max = (height.target + HEAD + TAIL - full.h).max(0.0);

        let seen = k.clamp(0.0, 1.0);
        let r = mix_rect(from, full, k).moved(vec2(0.0, pull));
        out.items.push(Item::Backdrop { blur: seen, dim: Color::hex(0x010302ff).alpha(0.5 * seen * (1.0 - pull / (2.0 * full.h)).clamp(0.3, 1.0)) });
        if !self.closing {
            out.hit(rect(0.0, 0.0, cx.m.size.x, cx.m.size.y), false, Act::Outside);
            out.hit(r, false, Act::Nothing);
        }
        let radius = mix(from.h / 2.0, t.layout.sheet_radius, seen).min(r.h / 2.0);
        out.glass(r, radius, CLEAR, glass.mix(t.glass.sheet, smooth(seen * 2.0)), None);

        let show = smooth((seen - 0.3) / 0.7);
        if k > 0.0 {
            out.push(Layer { clip: Some(Rect { y: r.y + 2.0, h: (r.h - 4.0).max(0.0), ..r }), feather: 20.0, opacity: show, ..Layer::default() });
            let at = rect(r.x + (r.w - wide) / 2.0, r.y + HEAD - self.scroll.pos, wide, 0.0);
            let (hits, items) = (out.hits.len(), out.items.len());
            let h = self.page.draw(cx, out, at);
            if self.closing {
                out.hits.truncate(hits);
            }
            let travels = match (&self.origin, pill) {
                (Origin::Pill(id), Some(p)) if k != 1.0 => travel(&mut out.items, items, id, &p, k),
                _ => vec![],
            };
            out.pop();
            out.items.extend(travels);
            if let Some(s) = &mut self.height
                && s.target != h
            {
                s.target = h;
                out.due(Next::Now);
            }
            out.solid(rect(r.center().x - 18.0, r.y + 9.0, 36.0, 4.0), 2.0, t.text.dim.alpha(0.7 * show));
        }
    }
}

/// Take the VM's icon, name and state out of the page's items (from `start` on), and put them where they are on their way.
fn travel(items: &mut Vec<Item>, start: usize, id: &str, pill: &layout::Pill, k: f32) -> Vec<Item> {
    let texts = [("name", &pill.name), ("state", &pill.state)];
    let from: Vec<_> = texts.iter().flat_map(|(role, ls)| ls.iter().enumerate().map(move |(i, l)| (scene::id(&[role, &format!("{id}/{i}")]), l.pos))).collect();
    let mut icon = false;
    let mut out = vec![];
    let page = items.split_off(start);
    for mut i in page {
        let goes = match &mut i {
            Item::Picture(p) if p.tint.is_none() && !icon => {
                icon = true;
                p.rect = mix_rect(pill.icon, p.rect, k);
                true
            }
            Item::Text(t) => match from.iter().find(|(id, _)| *id == t.id) {
                Some((_, pos)) => {
                    t.pos = *pos + (t.pos - *pos) * k;
                    true
                }
                None => false,
            },
            _ => false,
        };
        if goes { out.push(i) } else { items.push(i) }
    }
    out
}
