//! What every screen is made of: what it knows ([`Cx`]), what it draws and where it can be touched ([`Out`]), what it
//! wants done ([`Fx`]), and a few pieces: lines, buttons, drops.

use std::sync::Arc;

use mship_core::api::Op;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Glass, Graph, Ink, Item, Layer, Material, Next, Picture, Shape, Solid, Text, id};
use mship_liquid::series::Series;
use mship_liquid::theme::Theme;

use super::Wish;
use super::layout::{Line, Metrics, height};
use super::page::Page;
use super::place::Place;
use crate::gauge::Gauges;
use crate::icons;
use crate::keep::Size;
use crate::model::{Model, Work};
use crate::sample::Want;

/// What a touch means.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// takes the touch and does nothing (a sheet's glass)
    Nothing,
    /// beside a sheet
    Outside,
    Start(String),
    Show(String),
    /// the phone's screen is this VM's from now on, and it is shown: agreed to (ui/show.rs)
    Screen(String),
    Wake(String),
    Sleep(String),
    Stop(String),
    /// a pill asks whether its VM is to be stopped
    AskStop(String),
    /// the VM's page
    Edit(String),
    Settings,
    /// a full page; one that is open already is gone back to
    Go(Place),
    /// one level up: a full page's own button
    Back,
    /// the phone's sheet: the power key held, a long press on the settings button
    PowerMenu,
    /// ... from the status line
    Status,
    Add,
    Toast,
    /// something only the open page knows
    Page(&'static str),
    /// ... and for which of several
    Of(&'static str, String),
}

/// A place that can be touched; of several the last one counts.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub rect: Rect,
    /// only the circle in it
    pub round: bool,
    pub clip: Option<Rect>,
    /// a slider: where the finger is in this, from left to right, is its value
    pub slide: Option<Rect>,
    pub act: Act,
}

impl Hit {
    pub fn at(&self, p: Vec2) -> bool {
        let inside = if self.round { (p - self.rect.center()).len() <= self.rect.w / 2.0 } else { self.rect.contains(p) };
        inside && self.clip.is_none_or(|c| c.contains(p))
    }
}

/// A finger on something, or just off it.
#[derive(Debug, Clone)]
pub struct Press {
    pub act: Act,
    pub at: Vec2,
    pub s: Spring,
}

pub struct Cx<'a> {
    pub model: &'a Model,
    pub theme: &'a Theme,
    pub m: Metrics,
    /// seconds; only forward
    pub now: f64,
    /// since the last frame; 0 when nothing moved then
    pub dt: f32,
    pub presses: &'a [Press],
    pub touch: Touch,
}

/// The last finger.
#[derive(Debug, Clone, Copy, Default)]
pub struct Touch {
    /// where it came down; for what is in a sheet: as its content came
    pub at: Vec2,
    /// how far a button that has to be held is (0..1)
    pub held: f32,
}

impl Cx<'_> {
    pub fn press(&self, a: &Act) -> Option<(Vec2, f32)> {
        self.presses.iter().find(|p| p.act == *a).map(|p| (p.at, p.s.value.clamp(0.0, 1.0)))
    }

    /// How large something is under the finger.
    pub fn give(&self, a: &Act) -> f32 {
        1.0 + (self.theme.motion.press_scale - 1.0) * self.press(a).map_or(0.0, |p| p.1)
    }

    pub fn ink(&self, color: Color) -> Ink {
        Ink { color, glow: self.theme.text.glow, wet: 1.0 }
    }
}

#[derive(Default)]
pub struct Out {
    pub items: Vec<Item>,
    pub hits: Vec<Hit>,
    /// what is another one in every picture or nearly (curves, and the numbers beside them), while the page under it is kept as a
    /// picture. Who draws a page puts it behind [`Item::Still`], or into `items`
    pub moving: Vec<Item>,
    /// what has to be measured for what is drawn, and whether a curve of it is seen
    pub gauge: Option<(Arc<Gauges>, bool)>,
    clips: Vec<Option<Rect>>,
    /// the layers that are open, and how much was in `moving` before each
    layers: Vec<(Layer, usize)>,
    /// where something is typed: it is scrolled into sight
    pub focus: Option<Rect>,
    /// what stands before the caret there, for the keyboard's capital; not of a password
    pub before: Option<String>,
    /// a password can be read
    pub secret: bool,
    /// what confirms something: a touch counts only after a moment without a finger ([`Out::sure`])
    pub sures: Vec<Act>,
    /// what has to be held ([`Out::hold`])
    pub holds: Vec<Act>,
    pub next: Option<Next>,
}

impl Out {
    /// `act` answers a question: it takes no tap of those that opened the question, nor one right behind them. The touch
    /// has to begin when the place stood still and no finger was down for a moment.
    pub fn sure(&mut self, act: &Act) {
        self.sures.push(act.clone());
    }

    /// As [`Out::sure`], and the finger has to stay on it ([`Cx::touch`] says how far it is). For what is gone for good.
    pub fn hold(&mut self, act: &Act) {
        self.sure(act);
        self.holds.push(act.clone());
    }

    /// A frame is due again.
    pub fn due(&mut self, n: Next) {
        self.next = Some(self.next.map_or(n, |o| o.sooner(n)));
    }

    /// Move a spring on, and ask for frames until it rests.
    pub fn spring(&mut self, cx: &Cx, s: &mut Spring, response: f32, damping: f32) -> f32 {
        s.step(cx.dt, response, damping);
        if !s.resting() {
            self.due(Next::Now);
        }
        s.value
    }

    pub fn push(&mut self, l: Layer) {
        let outer = self.clips.last().copied().flatten();
        let clip = match (outer, l.clip) {
            (Some(a), Some(b)) => Some(cut(a, b)),
            (a, b) => b.or(a),
        };
        self.clips.push(clip);
        self.layers.push((l, self.moving.len()));
        self.items.push(Item::Push(l));
    }

    pub fn pop(&mut self) {
        self.clips.pop();
        self.items.push(Item::Pop);
        // what moves is in the same layer
        if let Some((l, from)) = self.layers.pop().filter(|(_, from)| *from < self.moving.len()) {
            self.moving.insert(from, Item::Push(l));
            self.moving.push(Item::Pop);
        }
    }

    /// What `f` draws goes to what moves.
    pub fn moving(&mut self, f: impl FnOnce(&mut Out)) {
        let from = self.items.len();
        f(self);
        self.moving.extend(self.items.drain(from..));
    }

    /// Nothing of this rests: what moves goes with everything else.
    pub fn mingle(&mut self) {
        self.items.append(&mut self.moving);
    }

    /// This is to be measured. `seen`: one of its curves can be seen.
    pub fn gauge(&mut self, g: Option<&Arc<Gauges>>, seen: bool) {
        if let Some(g) = g {
            let before = self.gauge.as_ref().is_some_and(|(of, seen)| *seen && Arc::ptr_eq(of, g));
            self.gauge = Some((g.clone(), seen || before));
        }
    }

    /// A curve through what is measured: (the values, the one at the upper edge, how long ago the right edge is).
    pub fn graph(&mut self, cx: &Cx, g: &Arc<Gauges>, r: Rect, (series, top, delay): (&Arc<Series>, f32, f64)) {
        if !self.sees(r) {
            return;
        }
        self.gauge(Some(g), true);
        let (color, line) = (cx.theme.text.normal, cx.theme.graph.line);
        let (delay, seen) = (delay as f32, series.newest().0);
        self.moving.push(Item::Graph(Graph { rect: r, series: series.clone(), span: g.seconds, delay, top, seen, color, line }));
    }

    pub fn hit(&mut self, rect: Rect, round: bool, act: Act) {
        self.hits.push(Hit { rect, round, clip: self.clips.last().copied().flatten(), slide: None, act });
    }

    pub fn slide(&mut self, rect: Rect, track: Rect, act: Act) {
        self.hits.push(Hit { rect, round: false, clip: self.clips.last().copied().flatten(), slide: Some(track), act });
    }

    /// Whether anything of it can be seen: a long list draws only that.
    pub fn sees(&self, r: Rect) -> bool {
        self.clips.last().copied().flatten().is_none_or(|c| c.overlaps(r))
    }

    /// `role` and `who` name the line: the same names, another text: the letters flow.
    pub fn line(&mut self, role: &str, who: &str, l: &Line, ink: Ink) {
        self.items.push(Item::Text(Text { id: id(&[role, who]), text: l.text.clone(), pos: l.pos, face: l.face, dot: l.dot, ink }));
    }

    pub fn lines(&mut self, role: &str, who: &str, ls: &[Line], ink: Ink) {
        for (i, l) in ls.iter().enumerate() {
            self.line(role, &format!("{who}/{i}"), l, ink);
        }
    }

    pub fn symbol(&mut self, name: &str, r: Rect, color: Color, opacity: f32) {
        if opacity > 0.004 {
            self.items.push(Item::Picture(Picture { image: icons::symbol(name), rect: r, opacity, saturation: 1.0, tint: Some(color) }));
        }
    }

    pub fn solid(&mut self, rect: Rect, radius: f32, color: Color) {
        self.items.push(Item::Solid(Solid { rect, radius, color }));
    }

    pub fn glass(&mut self, rect: Rect, radius: f32, tint: Color, material: Material, press: Option<(Vec2, f32)>) {
        self.items.push(Item::Glass(Glass { shapes: vec![Shape { rect, radius, tint }], melt: 0.0, material, press, fill: None }));
    }
}

fn cut(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    rect(x, y, (a.right().min(b.right()) - x).max(0.0), (a.bottom().min(b.bottom()) - y).max(0.0))
}

pub const CLEAR: Color = Color::hex(0);

/// `r` scaled around its centre.
pub fn scaled(r: Rect, k: f32) -> Rect {
    let c = r.center();
    rect(c.x - r.w * k / 2.0, c.y - r.h * k / 2.0, r.w * k, r.h * k)
}

pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn mix_rect(a: Rect, b: Rect, t: f32) -> Rect {
    rect(mix(a.x, b.x, t), mix(a.y, b.y, t), mix(a.w, b.w, t), mix(a.h, b.h, t))
}

/// 0..1 to 0..1, slow at both ends.
pub fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How much a button wants to be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// the one most likely wanted
    Main,
    Plain,
    /// takes something away
    Danger,
}

/// A round drop with a symbol.
pub fn round_button(cx: &Cx, out: &mut Out, r: Rect, symbol: &str, act: Act) {
    let t = cx.theme;
    let r = scaled(r, 1.0 - (1.0 - cx.give(&act)) * 2.0);
    out.glass(r, r.w / 2.0, CLEAR, t.glass.button, cx.press(&act));
    out.symbol(symbol, scaled(r, 0.44), t.icon.symbol_on, 1.0);
    let touch = Rect::round(r.center(), r.w.max(t.layout.touch_min));
    out.hit(touch, true, act);
}

/// A wide button: a symbol (may be "") and a word, in the middle of `r`. Its word is named after `act`.
pub fn button(cx: &Cx, out: &mut Out, r: Rect, symbol: &str, word: &str, tone: Tone, act: Act) {
    let t = cx.theme;
    let hit = rect(r.x, r.center().y - r.h.max(t.layout.touch_min) / 2.0, r.w, r.h.max(t.layout.touch_min));
    let r = scaled(r, cx.give(&act));
    let glass = if tone == Tone::Danger { t.glass.danger } else { t.glass.button };
    let (tint, color) = match tone {
        Tone::Main => (t.text.normal.alpha(0.16), t.text.bright),
        Tone::Plain => (CLEAR, t.text.normal),
        Tone::Danger => (CLEAR, t.text.danger),
    };
    out.glass(r, r.h / 2.0, tint, glass, cx.press(&act));
    let l = Line::new(&cx.m, word, vec2(0.0, 0.0), Face::Bold, t.text.body_dot);
    let s = if symbol.is_empty() { 0.0 } else { 20.0 };
    let gap = if symbol.is_empty() || word.is_empty() { 0.0 } else { 8.0 };
    let x = r.center().x - (l.size.x + s + gap) / 2.0;
    if s > 0.0 {
        out.symbol(symbol, rect(x, r.center().y - s / 2.0, s, s), color, 1.0);
    }
    let l = Line { pos: vec2(x + s + gap, r.center().y - l.size.y / 2.0), ..l };
    out.line("button", &format!("{act:?}"), &l, cx.ink(color));
    out.hit(hit, false, act);
}

/// A row in a sheet: symbol, title, a quieter line below (may be ""). Returns its height.
pub fn row(cx: &Cx, out: &mut Out, at: Rect, symbol: &str, title: &str, sub: &str, color: Color, act: Option<Act>) -> f32 {
    let t = cx.theme;
    let x = at.x + 46.0;
    let w = at.w - 46.0 - 12.0;
    let title = super::layout::lines(&cx.m, title, vec2(x, 0.0), Face::Bold, t.text.body_dot, w, 1);
    let sub = if sub.is_empty() { vec![] } else { super::layout::lines(&cx.m, sub, vec2(x, 0.0), Face::Small, t.text.small_dot, w, 3) };
    let tall = height(&cx.m, Face::Bold, t.text.body_dot) + sub.iter().map(|l| l.size.y).sum::<f32>() + if sub.is_empty() { 0.0 } else { 2.0 };
    let h = (tall + 20.0).max(56.0);
    let r = rect(at.x, at.y, at.w, h);
    let who = format!("{act:?}{symbol}");
    if let Some(a) = &act {
        let p = cx.press(a).map_or(0.0, |p| p.1);
        out.solid(r, 18.0, t.text.bright.alpha(0.05 + 0.10 * p));
        out.hit(r, false, a.clone());
    }
    out.symbol(symbol, rect(at.x + 14.0, r.center().y - 11.0, 22.0, 22.0), color, 1.0);
    let y = r.center().y - tall / 2.0;
    let down = |ls: Vec<Line>, y: f32| ls.into_iter().map(|l| Line { pos: l.pos + vec2(0.0, y), ..l }).collect::<Vec<_>>();
    let below = y + title[0].size.y + 2.0;
    out.lines("row", &who, &down(title, y), cx.ink(color));
    out.lines("row-sub", &who, &down(sub, below), Ink { color: t.text.dim, glow: 0.0, wet: 0.6 });
    h
}

/// What is to be done after a touch or an answer.
#[derive(Default)]
pub struct Fx {
    /// a request, and the name its answer comes back to the page with ("" : only an error is shown)
    pub asks: Vec<(Op, &'static str)>,
    /// a request, and what is said when it is done (it may take minutes: also when the sheet is long gone)
    pub tells: Vec<(Op, String)>,
    pub works: Vec<Work>,
    pub wishes: Vec<Wish>,
    pub toast: Option<(String, bool)>,
    /// done as if it were touched
    pub acts: Vec<Act>,
    /// this page (or sheet) closes, whatever lies over it
    pub close: bool,
    /// a question or a form over this page; it grows out of what was touched
    pub sheet: Option<Box<dyn Page>>,
    /// a page puts the sheet over it away: what it was for is done
    pub unsheet: bool,
    /// what a sheet's page decided: the page below it gets this as if it were touched there
    pub down: Vec<Act>,
    /// the clock's form (12 or 24 h) was changed
    pub clock: bool,
    /// how large everything is to be drawn from now on, and after a restart
    pub size: Option<Size>,
    /// read the phone ([`crate::sample`]); the answer is named "sample". Only from a page's `tick`: asked again from the answer, it
    /// would never end.
    pub sample: Option<Want>,
}

impl Fx {
    pub fn ask(&mut self, op: Op, name: &'static str) {
        self.asks.push((op, name));
    }

    /// Something that goes on when the page is gone. In one `line` the next is asked for when the one before is answered; the
    /// answers come to [`Page::worked`] with the `key`. What waits is in [`Model::work`]; the same twice is one.
    pub fn work(&mut self, line: &'static str, key: impl Into<String>, op: Op) {
        self.works.push(Work { line, key: key.into(), op });
    }

    pub fn sheet(&mut self, page: impl Page + 'static) {
        self.sheet = Some(Box::new(page));
    }

    pub fn down(&mut self, a: Act) {
        self.down.push(a);
    }

    pub fn go(&mut self, p: Place) {
        self.acts.push(Act::Go(p));
    }

    pub fn wish(&mut self, w: Wish) {
        self.wishes.push(w);
    }

    pub fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), false));
    }

    pub fn error(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), true));
    }
}
