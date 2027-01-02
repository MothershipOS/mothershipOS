//! A sheet of glass over the blurred home screen: it grows out of what opened it, holds a page, scrolls it, and goes back.

use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{self, Item, Layer, Material, Next, Text};

use super::kit::{Act, CLEAR, Cx, Fx, Out, mix, mix_rect, smooth};
use super::layout;
use super::page::{Aim, Page};
use super::scroll::Scroll;

pub enum Origin {
    /// a VM's pill
    Pill(String),
    Settings,
    Status,
    Add,
    /// what was touched on a page
    At(Rect),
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
    /// a full page lies over it: back in its pill until that one goes
    pub folded: bool,
    pub aim: Aim,
}

/// above the content, for the handle; below it
const HEAD: f32 = 24.0;
const TAIL: f32 = 20.0;
const SIDE: f32 = 18.0;

impl Sheet {
    pub fn new(page: Box<dyn Page>, origin: Origin, serial: u64) -> Sheet {
        let open = Spring { value: 0.0, velocity: 0.0, target: 1.0 };
        Sheet { page, origin, serial, open, pull: Spring::at(0.0), scroll: Scroll::default(), height: None, closing: false, folded: false, aim: Aim::default() }
    }

    pub fn close(&mut self, fx: &mut Fx) {
        if !self.closing {
            (self.closing, self.open.target) = (true, 0.0);
            self.page.closed(fx);
        }
    }

    pub fn fold(&mut self) {
        (self.folded, self.open.target) = (true, 0.0);
    }

    pub fn unfold(&mut self) {
        (self.folded, self.open.target) = (false, 1.0);
    }

    fn leaves(&self) -> bool {
        self.closing || self.folded
    }

    /// Nothing of it is seen.
    pub fn hidden(&self) -> bool {
        self.leaves() && self.open.value < 0.01
    }

    pub fn gone(&self) -> bool {
        self.closing && self.hidden()
    }

    /// It is all there: what is below it is blurred, and may rest.
    pub fn covers(&self) -> bool {
        !self.leaves() && self.open.resting()
    }

    /// How much of its pill is taken by the sheet.
    pub fn lift(&self) -> f32 {
        smooth(self.open.value * 20.0)
    }

    /// `from`: where it grows from, and that thing's glass; `pill`: its parts, if it is one: what the page shows too travels.
    pub fn draw(&mut self, cx: &Cx, out: &mut Out, from: Rect, glass: Material, pill: Option<layout::Pill>) {
        let t = cx.theme;
        let (quick, damping) = if self.leaves() { (0.8, 1.0) } else { (1.0, t.motion.spring_damping) };
        let k = out.spring(cx, &mut self.open, t.motion.spring_time * quick, damping);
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
        if !self.leaves() {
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
            if self.open.resting() {
                self.aim.look(cx, out, &mut self.scroll, (r.y + HEAD, r.bottom() - TAIL));
            }
            out.focus = None;
            if self.leaves() {
                out.hits.truncate(hits);
            }
            let travels = match (&self.origin, pill) {
                (Origin::Pill(id), Some(p)) if k != 1.0 => {
                    // `at` moves with the sheet: from where it will be, they are as far on their way as the glass
                    let rest = vec2(full.x + (full.w - wide) / 2.0 - at.x, full.y + pull - r.y);
                    travel(&mut out.items, items, id, &p, k, rest, self.leaves())
                }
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
/// `rest`: how far the page is from its place. `back`: the lines break as on the pill, from the start of the way.
fn travel(items: &mut Vec<Item>, start: usize, id: &str, pill: &layout::Pill, k: f32, rest: Vec2, back: bool) -> Vec<Item> {
    let texts = [("name", &pill.name), ("state", &pill.state)];
    let lines: Vec<_> = texts.iter().flat_map(|(role, ls)| ls.iter().enumerate().map(move |(i, l)| (scene::id(&[role, &format!("{id}/{i}")]), l))).collect();
    let top = pill.name.first().map_or(Vec2::default(), |l| l.pos);
    let (mut icon, mut head) = (false, None);
    let mut out = vec![];
    let page = items.split_off(start);
    for mut i in page {
        let goes = match &mut i {
            Item::Picture(p) if p.tint.is_none() && !icon => {
                icon = true;
                p.rect = mix_rect(pill.icon, p.rect.moved(rest), k);
                true
            }
            Item::Text(t) => match lines.iter().find(|(id, _)| *id == t.id) {
                Some((_, l)) => {
                    let end = t.pos + rest;
                    head.get_or_insert((end, t.clone()));
                    t.pos = l.pos + (end - l.pos) * k;
                    true
                }
                None => false,
            },
            _ => false,
        };
        if goes { out.push(i) } else { items.push(i) }
    }
    let Some((end, first)) = head.filter(|_| back && pill.name.len() > 1) else { return out };
    // a name of more lines than on the page: its lines and the state keep the pill's distances, soon after they left
    let apart = smooth((1.0 - k) * 4.0);
    for (id, l) in &lines {
        let pos = l.pos + (end - top) * k;
        match out.iter_mut().find_map(|i| if let Item::Text(t) = i && t.id == *id { Some(t) } else { None }) {
            Some(t) => (t.pos, t.text, t.dot) = (t.pos + (pos - t.pos) * apart, l.text.clone(), l.dot),
            None => out.push(Item::Text(Text { id: *id, text: l.text.clone(), pos, dot: l.dot, ..first.clone() })),
        }
    }
    out
}
