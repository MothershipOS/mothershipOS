//! What is on a sheet or fills the screen ([`Page`]), and the full pages over the home screen ([`Full`]): one over the other, each
//! with its own scroll. A page flows in from the right as a slab of glass, and back out the same way.

use mship_core::api::Topic;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Layer, Material, Next};
use serde_json::Value;

use super::kit::{Act, CLEAR, Cx, Fx, Out, mix, round_button, smooth};
use super::layout;
use super::place::Place;
use super::scroll::Scroll;
use super::sheet::Sheet;
use crate::input::{Input, Stroke};

/// What is on a sheet, or a full page.
pub trait Page {
    /// Draw at `at` (x and width; y is its top, already scrolled) and say how high it is. Touches arrive as [`Act`]s:
    /// its own are [`Act::Page`] and [`Act::Of`].
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32;
    fn act(&mut self, _cx: &Cx, _a: &Act, _fx: &mut Fx) {}
    /// A slider ([`Out::slide`]) under the finger, 0..1. `end`: the finger left it there (a tap is only that).
    fn slide(&mut self, _cx: &Cx, _a: &Act, _k: f32, _end: bool, _fx: &mut Fx) {}
    /// Typed text and keys but Back; false: not wanted.
    fn typed(&mut self, _cx: &Cx, _i: &Input, _fx: &mut Fx) -> bool {
        false
    }
    /// A key with all that is held with it, before it is made [`Page::typed`] or [`Page::back`] of: true: that is all.
    fn stroke(&mut self, _cx: &Cx, _s: &Stroke, _fx: &mut Fx) -> bool {
        false
    }
    /// True: it went back by itself (a field, a question); false: it closes.
    fn back(&mut self, _cx: &Cx, _fx: &mut Fx) -> bool {
        false
    }
    /// The answer to a request it made with a name. It comes too while other pages lie over this one.
    fn answer(&mut self, _cx: &Cx, _name: &'static str, _r: Result<Value, String>, _fx: &mut Fx) {}
    /// Once a frame while it is open and seen (also below a sheet, not below another page): what it has to ask again and
    /// again. When it wants the next one.
    fn tick(&mut self, _cx: &Cx, _fx: &mut Fx) -> Option<f64> {
        None
    }
    /// It closes: the keyboard, for one, goes with it.
    fn closed(&mut self, _fx: &mut Fx) {}

    // ------------------------------------------------ full pages only
    fn title(&self, _cx: &Cx) -> String {
        String::new()
    }
    /// A round button at the title's right: its symbol.
    fn action(&self, _cx: &Cx) -> Option<(&'static str, Act)> {
        None
    }
    /// Topics the home screen doesn't need: subscribed only while this page is open and seen.
    fn topics(&self) -> &'static [Topic] {
        &[]
    }
    /// It fills the screen below the bar and doesn't scroll: `at` has a height, and [`Page::finger`] gets what touches it.
    fn fixed(&self) -> bool {
        false
    }
    /// A fixed page: Down, Move, Up, Cancel and Wheel where nothing of its own was hit, from the corner of its `at`.
    fn finger(&mut self, _cx: &Cx, _i: &Input, _fx: &mut Fx) {}
}

/// Keeps the field that is typed in where it can be seen: when it gets the focus, when the keyboard takes a part of the
/// screen, and when something is typed.
#[derive(Default)]
pub struct Aim {
    was: Option<f32>,
    /// something was typed
    pub again: bool,
}

impl Aim {
    /// The field as drawn is [`Out::focus`]; seen from `top` to `bottom`.
    pub fn look(&mut self, cx: &Cx, out: &mut Out, scroll: &mut Scroll, (top, bottom): (f32, f32)) {
        let Some(f) = out.focus.take() else {
            *self = Aim::default();
            return;
        };
        let same = self.was.replace(cx.m.size.y) == Some(cx.m.size.y);
        if same && !std::mem::take(&mut self.again) {
            return;
        }
        let by = if f.y < top || f.h > bottom - top { f.y - top } else { (f.bottom() - bottom).max(0.0) };
        if by != 0.0 {
            scroll.glide(scroll.pos + by);
            out.due(Next::Now);
        }
    }
}

pub struct Full {
    pub page: Box<dyn Page>,
    pub place: Place,
    /// which page an answer is for
    pub serial: u64,
    /// 0: right of the screen, 1: open
    pub open: Spring,
    pub scroll: Scroll,
    pub closing: bool,
    /// the VM's sheet it was opened from: it waits, and is there again after this page
    pub under: Option<Sheet>,
    /// a fixed page's place on the screen
    pub room: Rect,
    pub aim: Aim,
}

/// what lies below moves this part of the screen's width to the left
const ASIDE: f32 = 0.22;
/// the fade below the bar
const FADE: f32 = 16.0;
const FOOT: f32 = 28.0;

impl Full {
    pub fn new(page: Box<dyn Page>, place: Place, serial: u64, under: Option<Sheet>) -> Full {
        let open = Spring { value: 0.0, velocity: 0.0, target: 1.0 };
        Full { page, place, serial, open, scroll: Scroll::default(), closing: false, under, room: Rect::default(), aim: Aim::default() }
    }

    /// Nothing below it is seen.
    pub fn covers(&self) -> bool {
        !self.closing && self.open.value >= 1.0
    }

    pub fn gone(&self) -> bool {
        self.closing && self.open.value < 0.003
    }

    fn k(&self) -> f32 {
        self.open.value.clamp(0.0, 1.0)
    }

    /// Where the page or the home screen below it is.
    pub fn aside(&self, cx: &Cx) -> Layer {
        Layer { offset: vec2(-ASIDE * self.k() * cx.m.size.x, 0.0), ..Layer::default() }
    }

    /// How far its scrolling moves the background.
    pub fn parallax(&self) -> f32 {
        self.scroll.pos * self.k()
    }

    /// Move on, before it is asked what is seen of it and of what lies below.
    pub fn step(&mut self, cx: &Cx, out: &mut Out) {
        out.spring(cx, &mut self.open, cx.theme.motion.spring_time, 1.0);
    }

    pub fn draw(&mut self, cx: &Cx, out: &mut Out) {
        let (t, m) = (cx.theme, &cx.m);
        let k = self.k();
        self.scroll.step(cx.dt, t.motion.scroll_friction);
        let all = rect(0.0, 0.0, m.size.x, m.size.y);
        if k < 1.0 {
            out.solid(all, 0.0, Color::hex(0x010302ff).alpha(0.45 * k));
            // glass takes the colour of the glass below its middle: this one's is far above the screen, for it covers many
            let slab = rect((1.0 - k) * m.size.x, -3.0 * m.size.y, 2.0 * m.size.x, 4.2 * m.size.y);
            out.glass(slab, 0.0, CLEAR, clear(t.glass.sheet).mix(t.glass.sheet, smooth((1.0 - k) * 2.5)), None);
            out.push(Layer { offset: vec2((1.0 - k) * m.size.x, 0.0), ..Layer::default() });
        }
        out.hit(all, false, Act::Nothing);
        let action = self.page.action(cx);
        let l = layout::page(m, t, &self.page.title(cx), action.is_some());
        let top = l.back.bottom();

        if self.page.fixed() {
            // no large title: every line counts
            self.room = Rect { y: top + 6.0, h: (m.size.y - top - 6.0).max(0.0), ..all };
            out.push(Layer { clip: Some(self.room), ..Layer::default() });
            self.page.draw(cx, out, self.room);
            out.pop();
            out.focus = None;
            title(cx, out, self.serial, &l, 1.0, l.small);
        } else {
            out.push(Layer { clip: Some(Rect { y: top, h: m.size.y - top + FADE, ..all }), feather: FADE, ..Layer::default() });
            let at = rect(t.layout.margin, l.content - self.scroll.pos, m.size.x - 2.0 * t.layout.margin, 0.0);
            let h = self.page.draw(cx, out, at);
            out.pop();
            // it may be shorter now (an entry is gone, the keyboard went away): then it flows back
            self.scroll.max = (l.content + h + FOOT - m.size.y).max(0.0);
            self.aim.look(cx, out, &mut self.scroll, (top + FADE, m.size.y - 20.0));
            // up with the content, smaller and smaller, until it is in the bar
            let way = (self.scroll.pos / (l.content - top)).clamp(0.0, 1.0);
            let large = l.title.pos - vec2(0.0, self.scroll.pos.min(0.0));
            title(cx, out, self.serial, &l, way, vec2(mix(large.x, l.small.x, smooth(way * 2.2)), mix(large.y, l.small.y, way)));
        }
        if self.scroll.moving() {
            out.due(Next::Now);
        }
        round_button(cx, out, l.back, "back", Act::Back);
        if let Some((symbol, act)) = action {
            round_button(cx, out, l.action, symbol, act);
        }
        if k < 1.0 {
            out.pop();
        }
    }
}

/// The title at `pos`, `way` from its large size to the bar's.
fn title(cx: &Cx, out: &mut Out, serial: u64, l: &layout::Page, way: f32, pos: Vec2) {
    let s = mix(1.0, l.shrink, way);
    // a layer shrinks around the screen's middle
    let mid = cx.m.size * 0.5;
    let layer = Layer { scale: s, offset: pos - mid - (l.title.pos - mid) * s, ..Layer::default() };
    let moved = s != 1.0 || layer.offset.len() > 0.01;
    if moved {
        out.push(layer);
    }
    out.line("page-title", &serial.to_string(), &l.title, cx.ink(cx.theme.text.bright));
    if moved {
        out.pop();
    }
}

/// Glass that isn't there: the background as it is.
fn clear(like: Material) -> Material {
    Material { tint: like.tint.alpha(0.0), frost: 0.0, thickness: 0.0, dispersion: 0.0, rim: 0.0, gloss: 0.0, saturation: 1.0, glow: like.glow.alpha(0.0), shadow: 0.0, ..like }
}

/// What a page that isn't made yet says.
pub fn stub(cx: &Cx, out: &mut Out, at: Rect) -> f32 {
    let t = cx.theme;
    let ls = layout::lines(&cx.m, "This page isn't here yet.", vec2(at.x + 6.0, at.y), Face::Regular, t.text.body_dot, at.w - 12.0, 2);
    out.lines("stub", "", &ls, cx.ink(t.text.dim));
    ls.iter().map(|l| l.size.y).sum()
}
