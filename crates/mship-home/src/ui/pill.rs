//! A VM's pill: its look for each state, and the way from one look to the next.

use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, Vec2, vec2};
use mship_liquid::scene::{Face, Fill, Glass, Ink, Item, Layer, Material, Next, Picture, Shape};
use mship_liquid::theme::Theme;

use super::kit::{Act, Cx, Out, mix, mix_rect, scaled, smooth};
use super::layout::{self, Line};
use crate::model::{State, Vm};

/// Everything of a pill that has a value in every state.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    glass: Material,
    icon_saturation: f32,
    icon_opacity: f32,
    name: Color,
    state: Color,
    glow: f32,
    wet: f32,
    /// 1: the drops are bright glass, 0: as matt as the pill
    lit: f32,
    /// the launch drop's tint and its symbol
    drop: Color,
    symbol: Color,
    /// the liquid in it
    fill: Color,
}

impl Look {
    fn of(v: &Vm, t: &Theme) -> Look {
        let (g, x, i) = (&t.glass, &t.text, &t.icon);
        let on = Look {
            glass: g.on,
            icon_saturation: 1.0,
            icon_opacity: 1.0,
            name: x.bright,
            state: x.normal,
            glow: x.glow,
            wet: 1.0,
            lit: 1.0,
            drop: x.normal.alpha(0.24),
            symbol: i.symbol_on,
            fill: x.normal.alpha(0.0),
        };
        let off = Look {
            glass: g.off,
            icon_saturation: i.off_saturation,
            icon_opacity: i.off_opacity,
            name: x.off,
            state: x.off,
            glow: 0.0,
            wet: 0.0,
            // it can be started: a little green
            lit: 0.35,
            drop: x.normal.alpha(0.10),
            symbol: i.symbol_off,
            fill: x.off.alpha(0.0),
        };
        let asleep = Look {
            glass: g.asleep,
            icon_saturation: i.asleep_saturation,
            icon_opacity: i.asleep_opacity,
            name: x.normal,
            state: x.dim,
            glow: x.glow * 0.3,
            wet: 0.6,
            lit: 0.6,
            drop: x.dim.alpha(0.22),
            symbol: i.symbol_on.mix(i.symbol_off, 0.4),
            fill: x.normal.alpha(0.0),
        };
        match &v.state {
            _ if !v.intact => Look { glass: g.failed, state: x.error, ..off },
            State::Running if !v.troubles.is_empty() => Look { state: x.warn, ..on },
            State::Running => on,
            State::Asleep => asleep,
            State::Off => off,
            State::Starting => Look { fill: x.normal.alpha(0.28), state: x.bright, icon_saturation: 0.7, icon_opacity: 0.8, ..on },
            // the same liquid as at a start: it runs out
            State::Stopping => Look { fill: x.normal.alpha(0.28), name: x.bright, state: x.bright, icon_opacity: 0.7, ..asleep },
            State::Busy(_) => Look { fill: x.warn.alpha(0.25), state: x.warn, ..asleep },
            State::Failed(_) => {
                let name = x.error.mix(x.bright, 0.45);
                Look { glass: g.failed, icon_saturation: 0.35, icon_opacity: 0.7, name, state: x.error, glow: x.glow * 0.4, wet: 0.7, lit: 0.6, drop: x.error.alpha(0.2), symbol: i.symbol_on, fill: x.error.alpha(0.0) }
            }
        }
    }

    fn mix(self, o: Look, t: f32) -> Look {
        Look {
            glass: self.glass.mix(o.glass, t),
            icon_saturation: mix(self.icon_saturation, o.icon_saturation, t),
            icon_opacity: mix(self.icon_opacity, o.icon_opacity, t),
            name: self.name.mix(o.name, t),
            state: self.state.mix(o.state, t),
            glow: mix(self.glow, o.glow, t),
            wet: mix(self.wet, o.wet, t),
            lit: mix(self.lit, o.lit, t),
            drop: self.drop.mix(o.drop, t),
            symbol: self.symbol.mix(o.symbol, t),
            fill: self.fill.mix(o.fill, t),
        }
    }
}

/// What the state line says.
pub fn words(v: &Vm) -> String {
    match &v.state {
        _ if !v.intact => "damaged".into(),
        State::Off => "off".into(),
        State::Starting => "starting…".into(),
        State::Running if !v.troubles.is_empty() => format!("{} trouble", v.troubles[0].0),
        State::Running if v.shown => "on the screen".into(),
        State::Running => "running".into(),
        State::Asleep => "asleep".into(),
        State::Stopping => "stopping…".into(),
        State::Busy(b) => format!("{b}…"),
        // why is on its page
        State::Failed(_) if v.running => "didn't stop".into(),
        State::Failed(why) if why.contains("hung") => "it hung".into(),
        State::Failed(_) => "didn't start".into(),
    }
}

/// What the launch drop does, and its symbol; None: nothing now.
pub fn launch(v: &Vm) -> Option<(&'static str, Act)> {
    let id = v.id.clone();
    match &v.state {
        _ if !v.intact => None,
        State::Starting | State::Stopping | State::Busy(_) => None,
        _ if v.running => Some(("show", Act::Show(id))),
        _ => Some(("play", Act::Start(id))),
    }
}

/// Whether it can be stopped now: also one that didn't stop the last time.
pub fn stops(v: &Vm) -> bool {
    v.intact && v.running && matches!(v.state, State::Running | State::Asleep | State::Failed(_))
}

/// a second tap sooner than this (s) is a double tap by accident
const SURE_S: f64 = 0.3;

/// the liquid's waves are slow: half the frames do
const WAVES_S: f64 = 1.0 / 30.0;

/// lower than this the liquid is gone
const DRY: f32 = 0.01;

/// room for the moon before "asleep"
const MOON: f32 = 22.0;

fn moon(v: &Vm) -> bool {
    v.state == State::Asleep && v.intact
}

fn flows(s: &State) -> bool {
    matches!(s, State::Starting | State::Stopping | State::Busy(_))
}

pub struct Pill {
    pub id: String,
    /// its place in the list (dp), before scrolling
    pub y: Spring,
    /// 0: not there yet
    pub there: Spring,
    from: Look,
    look: Look,
    /// 0..1 on the way from `from` to `look`
    t: f32,
    state: State,
    /// when that state began
    since: f64,
    symbol: &'static str,
    old_symbol: &'static str,
    /// 1: the launch drop hangs on the pill, 0: it is one with it
    drop: Spring,
    /// 1: the stop drop hangs below the edit drop, 0: they are one
    split: Spring,
    /// 1: it asks "Stop?"
    ask: Spring,
    level: f32,
    /// what is left of the liquid after a stop runs out
    drains: bool,
    phase: f32,
    /// when the liquid last moved: not in every frame
    waved: f64,
}

impl Pill {
    /// `born`: it grows in (else it has always been there).
    pub fn new(v: &Vm, t: &Theme, y: f32, born: bool, now: f64) -> Pill {
        let look = Look::of(v, t);
        let symbol = launch(v).map_or("play", |l| l.0);
        Pill {
            id: v.id.clone(),
            y: Spring::at(y),
            there: if born { Spring { value: 0.0, velocity: 0.0, target: 1.0 } } else { Spring::at(1.0) },
            from: look,
            look,
            t: 1.0,
            state: v.state.clone(),
            since: now,
            symbol,
            old_symbol: symbol,
            drop: Spring::at(if launch(v).is_some() { 1.0 } else { 0.0 }),
            split: Spring::at(if stops(v) { 1.0 } else { 0.0 }),
            ask: Spring::at(0.0),
            drains: false,
            level: if flows(&v.state) { 0.5 } else { 0.0 },
            phase: 0.0,
            waved: now,
        }
    }

    fn now(&self) -> Look {
        self.from.mix(self.look, smooth(self.t))
    }

    pub fn material(&self) -> Material {
        self.now().glass
    }

    /// Towards what the VM is now.
    pub fn update(&mut self, v: &Vm, t: &Theme, now: f64) {
        let look = Look::of(v, t);
        let symbol = launch(v).map_or(self.symbol, |l| l.0);
        if look != self.look || symbol != self.symbol {
            (self.from, self.look, self.t) = (self.now(), look, 0.0);
            // a drop that isn't out comes with its new symbol
            self.old_symbol = if self.drop.value < 0.3 { symbol } else { self.symbol };
            self.symbol = symbol;
        }
        if std::mem::discriminant(&self.state) != std::mem::discriminant(&v.state) {
            self.since = now;
            if matches!(v.state, State::Starting) {
                self.level = 0.0;
            }
            let ends = self.state == State::Stopping && !matches!(v.state, State::Starting);
            self.drains = ends && self.level > DRY && !v.running;
        }
        self.state = v.state.clone();
        self.split.target = if stops(v) { 1.0 } else { 0.0 };
        self.drop.target = if launch(v).is_some() { 1.0 } else { 0.0 };
    }

    /// The liquid's colour: after a stop it is there until the last of it is gone.
    fn colour(&self, t: &Theme, k: Color) -> Color {
        if self.drains { t.text.normal.alpha(0.28) } else { k }
    }

    /// Where the liquid stands: nobody knows how long a start takes, so it rises ever slower.
    fn liquid(&mut self, cx: &Cx, color: Color) -> Option<Fill> {
        let s = (cx.now - self.since) as f32;
        let want = match self.state {
            State::Starting => 0.10 + 0.82 * (1.0 - (-s / 5.0).exp()),
            // from full, and never quite empty before it is off
            State::Stopping => 0.06 + 0.98 * (-s / 3.5).exp(),
            _ if self.drains => -0.06,
            State::Busy(_) => 0.5,
            State::Running | State::Asleep => 1.08,
            _ => 0.0,
        };
        let dt = (cx.now - std::mem::replace(&mut self.waved, cx.now)).clamp(0.0, 0.1) as f32;
        if color.a < 0.004 {
            self.level = want;
            return None;
        }
        self.level += (want - self.level) * (1.0 - (-dt * 5.0).exp());
        self.drains &= self.level > DRY;
        self.phase = (self.phase + dt * cx.theme.motion.wave_speed) % std::f32::consts::TAU;
        Some(Fill { level: self.level, color, phase: self.phase, wave: cx.theme.motion.wave_height })
    }

    /// The liquid as it stood.
    fn rest(&self, cx: &Cx, color: Color) -> Option<Fill> {
        (color.a >= 0.004).then(|| Fill { level: self.level, color, phase: self.phase, wave: cx.theme.motion.wave_height })
    }

    /// Where its parts are.
    pub fn parts(&self, cx: &Cx, v: &Vm, r: Rect) -> layout::Pill {
        let mark = if moon(v) { MOON } else { 0.0 };
        // the edit drop goes to the end when the launch drop has sunk in, and is out of its way before it comes up
        layout::pill(&cx.m, cx.theme, r, &v.name, (&words(v), mark), (smooth(self.drop.value / 0.35), self.split.value))
    }

    /// `lift`: how much of it is gone because its page grows out of it. `still`: nobody sees its liquid move. `asked`: it asks
    /// "Stop?", since when.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, cx: &Cx, out: &mut Out, v: &Vm, r: Rect, lift: f32, still: bool, asked: Option<f64>) {
        let t = cx.theme;
        if self.t < 1.0 {
            self.t = (self.t + cx.dt / t.motion.state_time.max(0.01)).min(1.0);
            out.due(Next::Now);
        }
        let hidden = r.bottom() < -20.0 || r.y > cx.m.size.y + 20.0;
        if (flows(&self.state) || self.drains) && !hidden && !still {
            out.due(Next::At(cx.now + WAVES_S));
        }
        let k = self.now();
        let drop = out.spring(cx, &mut self.drop, t.motion.spring_time, t.motion.spring_damping * 0.8);
        out.spring(cx, &mut self.split, t.motion.spring_time, t.motion.spring_damping);
        self.ask.target = if asked.is_some() { 1.0 } else { 0.0 };
        let ask = out.spring(cx, &mut self.ask, t.motion.spring_time * 0.8, t.motion.spring_damping);
        let there = out.spring(cx, &mut self.there, t.motion.spring_time, t.motion.spring_damping);
        if hidden {
            return;
        }
        let color = self.colour(t, k.fill);
        let fill = if still { self.rest(cx, color) } else { self.liquid(cx, color) };

        let open = Act::Edit(v.id.clone());
        let mut p = self.parts(cx, v, r);
        let seen_ask = ask.clamp(0.0, 1.0);
        // the question takes the state's place; a name of several lines makes room for it
        let over = p.name.last().map_or(0.0, |l| l.rect().bottom() - p.ask.y).max(0.0) * seen_ask;
        p.name.iter_mut().for_each(|l| l.pos.y -= over);
        let size = cx.give(&open) * mix(0.85, 1.0, there);
        let alpha = (there * (1.0 - lift)).clamp(0.0, 1.0);
        let moved = size != 1.0 || alpha != 1.0;
        if moved {
            // a layer grows around the screen's middle: put the pill's middle back
            let mid = cx.m.size * 0.5;
            out.push(Layer { scale: size, offset: (r.center() - mid) * (1.0 - size), opacity: alpha, ..Layer::default() });
        }

        // the body takes the drop in, and gives it back
        let whole = Rect { w: r.w, ..p.body };
        let inner = Rect::round(vec2(r.right() - r.h / 2.0, r.center().y), p.launch.w * 0.8);
        let body = mix_rect(whole, p.body, drop.clamp(0.0, 1.0));
        let (act, press) = match launch(v) {
            Some((_, a)) => (Some(a.clone()), cx.press(&a)),
            None => (None, None),
        };
        let squeeze = 1.0 - 0.10 * press.map_or(0.0, |p| p.1);
        let round = scaled(mix_rect(inner, p.launch, drop), squeeze);
        let clear = k.drop.alpha(drop.clamp(0.0, 1.0));
        let shape = |rect: Rect, radius: f32, tint: Color| Shape { rect, radius, tint };
        out.items.push(Item::Glass(Glass {
            shapes: vec![
                shape(body, t.layout.pill_radius.min(r.h / 2.0), super::kit::CLEAR),
                shape(round, round.w / 2.0, clear),
            ],
            melt: t.motion.melt_distance * 0.5,
            material: k.glass,
            press: press.or(cx.press(&open)),
            fill,
        }));

        // the drops' own glass, on the pill's: what can be pressed stands out
        let raised = k.glass.mix(t.glass.button, k.lit);
        let seen = ((drop - 0.35) / 0.65).clamp(0.0, 1.0);
        if seen > 0.02 {
            let r = scaled(round, 0.86);
            let m = Material { tint: raised.tint.alpha(seen), shadow: raised.shadow * seen, rim: raised.rim * seen, gloss: raised.gloss * seen, glow: raised.glow.alpha(0.0), ..raised };
            out.glass(r, r.w / 2.0, k.drop.alpha(seen), m, press);
        }
        // edit and stop are one drop that divides; stop flows out to its question
        let (asks, stop) = (Act::AskStop(v.id.clone()), Act::Stop(v.id.clone()));
        let split = self.split.value.clamp(0.0, 1.0);
        let pressed = cx.press(&asks).or(cx.press(&stop));
        let plain = k.drop.alpha(0.6);
        let red = plain.mix(t.text.error.alpha(0.30), split).mix(t.glass.danger.tint.alpha(1.3), seen_ask);
        let low = scaled(mix_rect(scaled(p.stop, 0.9), p.ask, ask), 1.0 - 0.06 * pressed.map_or(0.0, |p| p.1));
        out.items.push(Item::Glass(Glass {
            shapes: vec![shape(scaled(p.edit, 0.9), p.edit.w * 0.45, plain), shape(low, low.h / 2.0, red)],
            melt: 9.0,
            material: Material { glow: raised.glow.alpha(0.0), ..raised },
            press: pressed,
            fill: None,
        }));

        // its page has them while it is open
        let here = lift == 0.0;
        if let Some(image) = v.image.as_ref().filter(|_| here) {
            out.items.push(Item::Picture(Picture { image: image.clone(), rect: p.icon, opacity: k.icon_opacity, saturation: k.icon_saturation, tint: None }));
        }
        let ink = |color: Color| Ink { color, glow: k.glow, wet: k.wet };
        if here {
            out.lines("name", &v.id, &p.name, ink(k.name));
            if seen_ask < 0.98 {
                out.lines("state", &v.id, &p.state, Ink { glow: k.glow * 0.5, ..ink(k.state.alpha(1.0 - seen_ask)) });
            }
        }

        let s = smooth(self.t);
        if let (true, Some(l)) = (moon(v), p.state.first()) {
            out.symbol("sleep", Rect::round(vec2(l.pos.x - MOON + 8.0, l.rect().center().y), 17.0), k.state, s * (1.0 - seen_ask));
        }
        let at: Vec2 = round.center();
        let side = p.launch.w * 0.40 * squeeze;
        if self.old_symbol != self.symbol {
            out.symbol(self.old_symbol, scaled(Rect::round(at, side), 1.0 - 0.4 * s), k.symbol, (1.0 - s) * seen);
            out.symbol(self.symbol, scaled(Rect::round(at, side), 0.6 + 0.4 * s), k.symbol, s * seen);
        } else {
            out.symbol(self.symbol, Rect::round(at, side), k.symbol, seen);
        }
        out.symbol("edit", scaled(p.edit, 0.5), k.symbol, 0.85);
        let side = p.stop.w * 0.56;
        if split > 0.0 {
            let small = Rect::round(p.stop.center(), side);
            let at = Rect::round(vec2(p.ask.x + 22.0, p.ask.center().y), side);
            out.symbol("stop", mix_rect(small, at, ask), t.icon.symbol_on.mix(t.text.danger, seen_ask), smooth(split * 2.0 - 1.0));
        }
        let word = smooth((ask - 0.5) * 2.0);
        if word > 0.0 {
            let l = Line::new(&cx.m, "Stop?", Vec2::default(), Face::Bold, t.text.name_dot);
            let l = Line { pos: vec2(low.right() - 14.0 - l.size.x, low.center().y - l.size.y / 2.0), ..l };
            out.line("ask", &v.id, &l, Ink { color: t.text.danger.alpha(word), glow: 0.0, wet: 1.0 });
        }
        if moved {
            out.pop();
        }

        if lift < 0.5 {
            // while it asks, a touch beside the question only takes it back
            out.hit(r, false, if asked.is_some() { Act::Nothing } else { open.clone() });
            out.hit(p.edit_touch, true, open);
            match asked {
                _ if !stops(v) => {}
                None => out.hit(p.stop_touch, true, asks),
                Some(since) => {
                    let sure = cx.now >= since + SURE_S;
                    if !sure {
                        out.due(Next::At(since + SURE_S));
                    }
                    let c = p.ask.center();
                    let h = p.ask.h.max(t.layout.touch_min);
                    out.hit(Rect { y: c.y - h / 2.0, h, ..p.ask }, false, if sure { stop } else { asks });
                }
            }
            if let Some(a) = act {
                out.hit(p.launch, true, a);
            }
        }
    }
}
