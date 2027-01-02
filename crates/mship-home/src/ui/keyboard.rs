//! Our own keyboard on the screen: one plate of glass that slides up from below, with the keys on it. It writes
//! [`Input::Stroke`]s like any other keyboard, and [`Input::Edit`]s for what only it can ask: the cursor by a finger along the
//! space bar. It knows nothing of pages: who has it asks with [`Keyboard::show`], passes
//! the fingers that are on it, calls [`Keyboard::tick`] and draws it over everything but toasts. Nothing typed is kept.

mod layouts;

use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Ink, Material, Next};

use self::layouts::{Cap, held, rows};
use super::cards::card_glass;
use super::glide::Glide;
use super::kit::{CLEAR, Cx, Out, scaled};
use super::layout::{Line, Metrics};
use crate::input::{Edit, Input, Key, Mods, Step, Stroke, Touch};

/// What is typed, and so which keys there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// as text, but no key is shown above the finger
    Password,
    /// digits, and what an address is written with
    Number,
    Url,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    English,
    German,
}

impl Lang {
    /// as it calls itself
    pub fn name(self) -> &'static str {
        match self {
            Lang::English => "English",
            Lang::German => "Deutsch",
        }
    }
}

/// Which page of keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pg {
    Letters,
    Signs,
    More,
}

/// Shift, Ctrl, Alt: tapped for one key, tapped twice to stay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Latch {
    #[default]
    Off,
    Once,
    Lock,
}

#[derive(Debug, Clone, Copy, Default)]
struct Modifier {
    latch: Latch,
    /// when it was tapped last
    tapped: Option<f64>,
    /// latched by the keyboard itself (a capital where a sentence begins), not by a finger
    auto: bool,
}

impl Modifier {
    fn tap(&mut self, now: f64) {
        let twice = self.tapped.is_some_and(|t| now - t <= TWICE_S);
        self.latch = match self.latch {
            Latch::Lock => Latch::Off,
            _ if twice => Latch::Lock,
            Latch::Off => Latch::Once,
            Latch::Once => Latch::Off,
        };
        (self.tapped, self.auto) = (Some(now), false);
    }

    fn used(&mut self) {
        if self.latch == Latch::Once {
            self.latch = Latch::Off;
        }
        // a tap after a key is not the second of two
        self.tapped = None;
    }

    fn on(self) -> bool {
        self.latch != Latch::Off
    }
}

const SHIFT: usize = 0;
const CTRL: usize = 1;
const ALT: usize = 2;

fn modifier(c: Cap) -> Option<usize> {
    match c {
        Cap::Shift => Some(SHIFT),
        Cap::Ctrl => Some(CTRL),
        Cap::Alt => Some(ALT),
        _ => None,
    }
}

/// One key in its place, as if the keyboard were fully up.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Place {
    cap: Cap,
    /// what is drawn; a touch belongs to the key whose face is nearest
    face: Rect,
}

/// The second tap of two that latch
const TWICE_S: f64 = 0.35;
const HOLD_S: f64 = 0.38;
const REPEAT_AFTER_S: f64 = 0.4;
const REPEAT_S: f64 = 0.05;
/// a finger that went this far along the space bar (dp) moves the cursor, a step for each [`SLIDE_STEP`] more
const SLIDE_AFTER: f32 = 16.0;
const SLIDE_STEP: f32 = 9.0;
/// a tap of a fast thumb may roll: in this short time it has to go further
const SLIDE_QUICK_S: f64 = 0.12;
const SLIDE_QUICK: f32 = 32.0;

/// a row's pitch and what of it is key: the letters', and the terminal's two rows
const PITCH: (f32, f32) = (56.0, 48.0);
const LOW: (f32, f32) = (48.0, 42.0);
/// the numbers' rows are a little higher
const NUMBER: (f32, f32) = (60.0, 52.0);
const GAP: f32 = 5.0;
const EDGE: f32 = 3.0;
/// above the first row and below the last, inside the plate; more below: the screen's corners are round
const MARGIN: (f32, f32) = (8.0, 14.0);
/// how far above the plate a finger that slid there still keeps its key
const REACH: f32 = 20.0;
/// a choice in the drops a held key offers
const DROP: (f32, f32) = (42.0, 54.0);

/// What is offered above a held key.
#[derive(Debug, Clone)]
struct Choices {
    of: Vec<char>,
    /// where each is
    at: Vec<Rect>,
    chosen: usize,
}

/// A finger on the keyboard.
#[derive(Debug, Clone)]
struct Finger {
    id: i32,
    /// where it came down
    at: Vec2,
    /// it moves the cursor: where the last step was taken
    caret: Option<f32>,
    /// the key it came down on, and the one it is on now (None: slid off)
    from: Cap,
    on: Option<Place>,
    since: f64,
    /// Shift, Ctrl, Alt: held by another finger when this one came down
    with: [bool; 3],
    choices: Option<Choices>,
    repeat: Option<f64>,
    /// it wrote already (a repeating key); letting go writes nothing more
    wrote: bool,
    /// it is spent: another finger came and what it held is written
    done: bool,
    /// a held modifier that served a key: letting go doesn't latch it
    chorded: bool,
}

/// The first finger's number; the others have the touchscreen's.
const FIRST: i32 = i32::MIN;

pub struct Keyboard {
    kind: Option<Kind>,
    /// the kind last shown: drawn while it slides out
    drawn: Kind,
    page: Pg,
    lang: Lang,
    langs: Vec<Lang>,
    /// Shift, Ctrl, Alt
    mods: [Modifier; 3],
    /// a sentence ended: a space makes the next letter a capital
    ended: bool,
    fingers: Vec<Finger>,
    /// 0 down below the screen .. 1 up
    up: Glide,
    /// where it goes from the next frame on
    rise: Option<bool>,
    /// keys a finger was on, on their way back
    pressed: Vec<(Place, Spring)>,
    /// of the last frame
    m: Option<Metrics>,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Keyboard {
    pub fn new() -> Keyboard {
        Keyboard {
            kind: None,
            drawn: Kind::Text,
            page: Pg::Letters,
            lang: Lang::English,
            langs: vec![Lang::English, Lang::German],
            mods: Default::default(),
            ended: false,
            fingers: vec![],
            up: Glide::at(0.0),
            rise: None,
            pressed: vec![],
            m: None,
        }
    }

    /// For a field of this kind; again with the same kind: nothing changes.
    pub fn show(&mut self, kind: Kind) {
        if self.kind != Some(kind) {
            self.page = Pg::Letters;
            self.mods = Default::default();
            self.ended = false;
            self.let_go();
        }
        self.kind = Some(kind);
        self.drawn = kind;
        self.rise = Some(true);
    }

    pub fn hide(&mut self) {
        self.kind = None;
        self.rise = Some(false);
        self.let_go();
    }

    /// What it is up for.
    pub fn shown(&self) -> Option<Kind> {
        self.kind
    }

    /// The text before the caret, when a field gets the keyboard: at its start, or after a sentence, a text begins with a
    /// capital.
    pub fn context(&mut self, before: &str) {
        if self.kind == Some(Kind::Text) {
            let t = before.trim_end();
            let capital = t.is_empty() || (t.len() < before.len() && t.ends_with(['.', '!', '?']));
            let m = &mut self.mods[SHIFT];
            (m.latch, m.auto) = (if capital { Latch::Once } else { Latch::Off }, capital);
        }
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// The one in use; who has the keyboard remembers it.
    pub fn set_lang(&mut self, l: Lang) {
        self.lang = l;
        if !self.langs.contains(&l) {
            self.langs.push(l);
        }
    }

    /// The layouts the globe key goes through; with one there is no globe key.
    pub fn set_langs(&mut self, l: &[Lang]) {
        if let Some(first) = l.first() {
            self.langs = l.to_vec();
            if !l.contains(&self.lang) {
                self.lang = *first;
            }
        }
    }

    /// A finger is on it: its moves and its end are the keyboard's.
    pub fn holds(&self) -> bool {
        self.fingers.iter().any(|f| f.id == FIRST)
    }

    fn let_go(&mut self) {
        self.fingers.clear();
        self.release();
    }

    // ------------------------------------------------ where everything is
    fn rows(&self) -> Vec<layouts::Row> {
        rows(self.drawn, self.page, self.lang, self.langs.len() > 1)
    }

    fn pitch(&self, low: bool) -> (f32, f32) {
        match self.drawn {
            _ if low => LOW,
            Kind::Number => NUMBER,
            _ => PITCH,
        }
    }

    /// The height it covers when it is fully up: what a page has to leave free.
    pub fn height(&self, _m: &Metrics) -> f32 {
        self.rows().iter().map(|r| self.pitch(r.low).0).sum::<f32>() + MARGIN.0 + MARGIN.1
    }

    fn places(&self, m: &Metrics) -> Vec<Place> {
        let mut y = m.size.y - self.height(m) + MARGIN.0;
        let mut out = vec![];
        let wide = m.size.x - 2.0 * EDGE;
        for r in self.rows() {
            let (pitch, tall) = self.pitch(r.low);
            let units: f32 = r.keys.iter().map(|k| k.1).sum::<f32>() + 2.0 * r.inset;
            let u = (wide + GAP) / units;
            let mut x = EDGE + r.inset * u;
            for (cap, w) in r.keys {
                out.push(Place { cap, face: rect(x, y + (pitch - tall) / 2.0, w * u - GAP, tall) });
                x += w * u;
            }
            y += pitch;
        }
        out
    }

    /// The plate's upper edge when it is fully up, and how far below it is now.
    fn top(&self, m: &Metrics) -> (f32, f32) {
        let h = self.height(m);
        (m.size.y - h, h * (1.0 - self.up.value))
    }

    /// A touch here is the keyboard's.
    pub fn covers(&self, p: Vec2) -> bool {
        let Some(m) = self.m.filter(|_| self.kind.is_some()) else { return false };
        let (top, down) = self.top(&m);
        p.y >= top + down
    }

    /// The key nearest to `p`, which is where the screen has it now.
    fn at(&self, p: Vec2) -> Option<Place> {
        let m = self.m?;
        let (top, down) = self.top(&m);
        let p = p - vec2(0.0, down);
        if p.y < top - REACH {
            return None;
        }
        let far = |r: Rect| vec2(p.x - p.x.clamp(r.x, r.right()), p.y - p.y.clamp(r.y, r.bottom())).len();
        self.places(&m).into_iter().min_by(|a, b| far(a.face).total_cmp(&far(b.face)))
    }

    // ------------------------------------------------ fingers
    pub fn down(&mut self, p: Vec2, now: f64) -> Vec<Input> {
        self.start(FIRST, p, now)
    }

    pub fn moved(&mut self, p: Vec2, now: f64) -> Vec<Input> {
        self.slide(FIRST, p, now)
    }

    pub fn up(&mut self, p: Vec2, now: f64) -> Vec<Input> {
        self.end(FIRST, p, now)
    }

    /// Any further finger ([`Input::Extra`]).
    pub fn extra(&mut self, id: i32, t: Touch, p: Vec2, now: f64) -> Vec<Input> {
        match t {
            Touch::Down if self.covers(p) => self.start(id, p, now),
            Touch::Down => vec![],
            Touch::Move => self.slide(id, p, now),
            Touch::Up => self.end(id, p, now),
        }
    }

    /// The touches were taken away: nothing is written.
    pub fn cancel(&mut self) {
        self.let_go();
    }

    fn start(&mut self, id: i32, p: Vec2, now: f64) -> Vec<Input> {
        self.fingers.retain(|f| f.id != id);
        let Some(key) = self.at(p).filter(|_| self.covers(p)) else { return vec![] };
        let mut out = vec![];
        let mut with = [false; 3];
        // two thumbs: the next one is down before the first is up. What the first one is on is written now, in order.
        for i in 0..self.fingers.len() {
            let f = &self.fingers[i];
            // one that moves the cursor goes on doing so: it has nothing left to write
            if f.done || f.caret.is_some() {
                continue;
            }
            if let Some(m) = modifier(f.from) {
                // held while this one types
                if modifier(key.cap) != Some(m) {
                    (self.fingers[i].chorded, with[m]) = (true, true);
                }
                continue;
            }
            let (pick, held) = (f.choices.as_ref().map(|c| c.of[c.chosen]), f.with);
            let cap = pick.map(Cap::Char).or(f.on.map(|k| k.cap));
            if let (Some(cap), false) = (cap, f.wrote)
                && !matches!(cap, Cap::To(_) | Cap::Globe)
                && modifier(cap).is_none()
            {
                out.extend(self.write(cap, held));
            }
            let f = &mut self.fingers[i];
            (f.done, f.choices, f.repeat) = (true, None, None);
        }
        let mut f = Finger {
            id,
            at: p,
            caret: None,
            from: key.cap,
            on: Some(key),
            since: now,
            with,
            choices: None,
            repeat: None,
            wrote: false,
            done: false,
            chorded: false,
        };
        if matches!(key.cap, Cap::Backspace | Cap::Named(Key::Left | Key::Right | Key::Up | Key::Down | Key::PageUp | Key::PageDown, _)) {
            out.extend(self.write(key.cap, with));
            (f.wrote, f.repeat) = (true, Some(now + REPEAT_AFTER_S));
        }
        self.press(key);
        self.fingers.push(f);
        self.release();
        out
    }

    /// A finger moved: to another key, along the held key's choices, or along the space bar with the cursor.
    fn slide(&mut self, id: i32, p: Vec2, now: f64) -> Vec<Input> {
        // one that wrote stays on its key: a thumb that rolls goes on deleting
        let Some(i) = self.fingers.iter().position(|f| f.id == id && !f.done && !f.wrote) else { return vec![] };
        // a thumb on the space bar stays there, wherever it rolls: it writes a space or takes the cursor
        if self.fingers[i].from == Cap::Space {
            return self.cursor(i, p, now);
        }
        if let Some(c) = &mut self.fingers[i].choices {
            // the nearest by its place from left to right: the finger needn't go up to them
            let near = |r: &Rect| (r.center().x - p.x).abs();
            c.chosen = (0..c.at.len()).min_by(|a, b| near(&c.at[*a]).total_cmp(&near(&c.at[*b]))).unwrap_or(c.chosen);
            return vec![];
        }
        let key = self.at(p);
        if key.map(|k| k.face) == self.fingers[i].on.map(|k| k.face) {
            return vec![];
        }
        self.release();
        if let Some(k) = key {
            self.press(k);
        }
        let f = &mut self.fingers[i];
        (f.on, f.since) = (key, now);
        vec![]
    }

    /// The cursor under a finger that came down on the space bar, once it has gone far enough along it.
    fn cursor(&mut self, i: usize, p: Vec2, now: f64) -> Vec<Input> {
        let f = &self.fingers[i];
        let mut steps = 0;
        let mut last = match f.caret {
            Some(x) => x,
            None => {
                let d = p - f.at;
                let far = if now - f.since < SLIDE_QUICK_S { SLIDE_QUICK } else { SLIDE_AFTER };
                if d.x.abs() < far || d.x.abs() <= d.y.abs() {
                    return vec![];
                }
                steps = d.x.signum() as i32;
                f.at.x + d.x.signum() * SLIDE_AFTER
            }
        };
        let more = ((p.x - last) / SLIDE_STEP).trunc();
        (steps, last) = (steps + more as i32, last + more * SLIDE_STEP);
        self.fingers[i].caret = Some(last);
        let with = self.fingers[i].with;
        // the capital a sentence begins with is not a Shift that marks
        let shift = with[SHIFT] || (self.mods[SHIFT].on() && !self.mods[SHIFT].auto);
        let step = if self.mods[CTRL].on() || with[CTRL] { Step::Words(steps) } else { Step::Chars(steps) };
        if steps == 0 { vec![] } else { vec![Input::Edit(Edit::Move(step, shift))] }
    }

    fn end(&mut self, id: i32, p: Vec2, now: f64) -> Vec<Input> {
        // the cursor goes to where the finger left; one that didn't move it before doesn't begin to now
        let moving = self.fingers.iter().any(|f| f.id == id && f.caret.is_some());
        let space = self.fingers.iter().any(|f| f.id == id && f.from == Cap::Space);
        let out = if moving || !space { self.slide(id, p, now) } else { vec![] };
        let Some(i) = self.fingers.iter().position(|f| f.id == id) else { return out };
        let f = self.fingers.remove(i);
        self.release();
        if f.caret.is_some() {
            // latches that were for one key were for this
            self.mods[CTRL].used();
            if !self.mods[SHIFT].auto {
                self.mods[SHIFT].used();
            } else {
                // the cursor is elsewhere now: that a sentence begins there, nobody knows
                self.mods[SHIFT] = Modifier::default();
            }
            self.ended = false;
            return out;
        }
        if f.done || f.wrote {
            return out;
        }
        if let Some(c) = &f.choices {
            return self.write(Cap::Char(c.of[c.chosen]), f.with);
        }
        let Some(key) = f.on else { return vec![] };
        // from Shift (or Ctrl, Alt) to a key: that one key with it
        let mut with = f.with;
        if let Some(m) = modifier(f.from).filter(|_| modifier(key.cap).is_none()) {
            with[m] = true;
        }
        match key.cap {
            Cap::Shift | Cap::Ctrl | Cap::Alt => {
                let m = modifier(key.cap).unwrap_or(SHIFT);
                if !f.chorded {
                    self.mods[m].tap(now);
                }
                vec![]
            }
            Cap::To(page) => {
                self.page = page;
                self.let_go();
                vec![]
            }
            Cap::Globe => {
                let at = self.langs.iter().position(|l| *l == self.lang).map_or(0, |i| i + 1);
                self.lang = self.langs[at % self.langs.len()];
                self.let_go();
                vec![]
            }
            cap => self.write(cap, with),
        }
    }

    /// What a key writes, with the modifiers that are latched and `with` those held. Ones that were for one key are spent.
    fn write(&mut self, cap: Cap, with: [bool; 3]) -> Vec<Input> {
        let [shift, ctrl, alt] = [SHIFT, CTRL, ALT].map(|m| self.mods[m].on() || with[m]);
        let mods = Mods { ctrl, alt, shift, logo: false };
        let stroke = match cap {
            Cap::Char(c) => {
                let capital: String = if shift && c != 'ß' { c.to_uppercase().collect() } else { c.into() };
                Stroke::text(capital, mods)
            }
            Cap::Space => Stroke::text(" ", mods),
            Cap::Enter => Stroke::key(Key::Enter, mods),
            Cap::Backspace => Stroke::key(Key::Backspace, mods),
            Cap::Named(k, _) => Stroke::key(k, mods),
            Cap::Shift | Cap::Ctrl | Cap::Alt | Cap::To(_) | Cap::Globe => return vec![],
        };
        // an arrow with Shift held to mark leaves a latched letter shift alone
        if matches!(cap, Cap::Char(_)) {
            self.mods[SHIFT].used();
        }
        if !matches!(cap, Cap::Backspace) {
            self.mods[CTRL].used();
            self.mods[ALT].used();
        }
        if self.drawn == Kind::Text {
            if cap == Cap::Space && self.ended && !self.mods[SHIFT].on() {
                (self.mods[SHIFT].latch, self.mods[SHIFT].auto) = (Latch::Once, true);
            }
            self.ended = matches!(cap, Cap::Char('.' | '!' | '?'));
        }
        vec![Input::Stroke(stroke)]
    }

    fn press(&mut self, k: Place) {
        self.pressed.retain(|(o, _)| o.face != k.face);
        self.pressed.push((k, Spring { value: 1.0, velocity: 0.0, target: 1.0 }));
    }

    /// Keys no finger is on come up again.
    fn release(&mut self) {
        let fingers = &self.fingers;
        for (k, s) in &mut self.pressed {
            if !fingers.iter().any(|f| !f.done && f.on.is_some_and(|o| o.face == k.face)) {
                s.target = 0.0;
            }
        }
    }

    // ------------------------------------------------ held keys
    /// What held keys have to write by now, and when to come again.
    pub fn tick(&mut self, now: f64) -> (Vec<Input>, Option<f64>) {
        let mut out = vec![];
        let mut next: Option<f64> = None;
        let mut sooner = |t: f64| next = Some(next.map_or(t, |n: f64| n.min(t)));
        for i in 0..self.fingers.len() {
            let f = &self.fingers[i];
            let (Some(key), false) = (f.on, f.done) else { continue };
            if f.choices.is_none()
                && let Cap::Char(c) = key.cap
                && !held(self.lang, c).is_empty()
                && self.drawn != Kind::Number
            {
                if now >= f.since + HOLD_S {
                    let choices = self.choices(key, c);
                    self.fingers[i].choices = choices;
                } else {
                    sooner(f.since + HOLD_S);
                }
            }
            let f = &self.fingers[i];
            let Some(at) = f.repeat else { continue };
            if now >= at {
                let with = f.with;
                out.extend(self.write(key.cap, with));
                // from now on, not from when it was due: after a pause one comes, not all of them
                let f = &mut self.fingers[i];
                (f.wrote, f.repeat) = (true, Some(now + REPEAT_S));
                sooner(now + REPEAT_S);
            } else {
                sooner(at);
            }
        }
        (out, next)
    }

    /// The drops above a held key: the likeliest right above the finger, the others beside it.
    fn choices(&self, key: Place, c: char) -> Option<Choices> {
        let m = self.m?;
        let shift = self.shifted();
        let cased = |c: char| if shift && c != 'ß' { c.to_uppercase().next().unwrap_or(c) } else { c };
        let of: Vec<char> = held(self.lang, c).chars().map(cased).collect();
        let n = of.len();
        let w = DROP.0.min((m.size.x - 2.0 * EDGE) / n.max(1) as f32);
        let middle = key.face.center().x;
        let leftward = middle > m.size.x / 2.0;
        let (first, room) = (middle - w / 2.0, m.size.x - EDGE);
        // which place the first one takes: over the key, with as many as fit on the side there is more room on
        let j = if leftward {
            (((first - EDGE) / w).max(0.0) as usize).min(n.saturating_sub(1))
        } else {
            (((first + n as f32 * w - room) / w).ceil().max(0.0) as usize).min(n.saturating_sub(1))
        };
        let lowest = (first - j as f32 * w).clamp(EDGE, (room - n as f32 * w).max(EDGE));
        let places: Vec<usize> = if leftward { (0..=j).rev().chain(j + 1..n).collect() } else { (j..n).chain((0..j).rev()).collect() };
        let y = key.face.y - DROP.1 - 8.0;
        let at: Vec<Rect> = places.into_iter().take(n).map(|i| rect(lowest + w * i as f32, y, w, DROP.1)).collect();
        Some(Choices { of, at, chosen: 0 })
    }

    // ------------------------------------------------ the picture
    /// Where the space bar is, for tests of pages.
    #[cfg(test)]
    pub fn space(&self) -> Vec2 {
        let m = self.m.unwrap();
        self.places(&m).into_iter().find(|p| p.cap == Cap::Space).unwrap().face.center()
    }

    /// Draws it, as far as it is up, and returns the height it covers now.
    pub fn draw(&mut self, cx: &Cx, out: &mut Out) -> f32 {
        self.m = Some(cx.m);
        let t = cx.theme;
        // the sheet's curve: they move as one
        match self.rise.take() {
            Some(true) if self.up.target() != 1.0 => self.up.go(1.0, t.motion.sheet_up),
            Some(false) if self.up.target() != 0.0 => self.up.go(0.0, t.motion.sheet_down),
            _ => {}
        }
        let k = self.up.step(cx, out);
        let press = t.motion.press_time;
        for (_, s) in &mut self.pressed {
            s.step(cx.dt, press, 1.0);
            if !s.resting() {
                out.due(Next::Now);
            }
        }
        self.pressed.retain(|(_, s)| s.target > 0.0 || s.value > 0.004);
        if self.kind.is_none() && k <= 0.001 && self.up.resting() {
            return 0.0;
        }
        let m = cx.m;
        let h = self.height(&m);
        let (top, low) = self.top(&m);
        let dy = vec2(0.0, low);
        // one body of glass for all: its corners below the screen are not seen
        let plate = Material { thickness: 14.0, bevel: 18.0, shadow: 0.6, ..card_glass(cx) };
        out.glass(rect(0.0, top + low, m.size.x, h + 40.0), 28.0, CLEAR, plate, None);
        let places = self.places(&m);
        for (n, p) in places.iter().enumerate() {
            self.key(cx, out, n, *p, dy);
        }
        // above the finger: what it is on, or what can be chosen instead
        for f in self.fingers.iter().filter(|f| !f.done) {
            if let Some(c) = &f.choices {
                self.offer(cx, out, c, dy);
            } else if let Some(Place { cap: Cap::Char(c), face }) = f.on
                && self.drawn != Kind::Password
            {
                let w = (face.w * 1.4).max(52.0);
                let x = (face.center().x - w / 2.0).clamp(EDGE, m.size.x - EDGE - w);
                let r = rect(x, face.y + low - 66.0, w, 62.0);
                out.glass(r, 22.0, t.text.normal.alpha(0.30), t.glass.button, None);
                let label = self.capital(c);
                let l = Line::new(&m, &label, Vec2::default(), Face::Regular, t.text.title_dot);
                out.line("key-shown", &format!("{}", f.id), &Line { pos: r.center() - l.size * 0.5, ..l }, cx.ink(t.text.bright));
            }
        }
        h * k.clamp(0.0, 1.0)
    }

    /// Whether the letters are capitals now.
    fn shifted(&self) -> bool {
        self.mods[SHIFT].on() || self.fingers.iter().any(|f| f.from == Cap::Shift && !f.done)
    }

    fn capital(&self, c: char) -> String {
        if self.shifted() && c != 'ß' { c.to_uppercase().collect() } else { c.into() }
    }

    fn offer(&self, cx: &Cx, out: &mut Out, c: &Choices, dy: Vec2) {
        let t = cx.theme;
        let both = |a: Rect, b: Rect| rect(a.x.min(b.x), a.y, a.right().max(b.right()) - a.x.min(b.x), a.h);
        let Some(all) = c.at.iter().copied().reduce(both) else { return };
        let all = rect(all.x - 2.0, all.y + dy.y - 2.0, all.w + 4.0, all.h + 4.0);
        out.glass(all, all.h / 2.0, CLEAR, Material { frost: 1.0, ..t.glass.sheet }, None);
        for (i, (ch, r)) in c.of.iter().zip(&c.at).enumerate() {
            let r = rect(r.x + 2.0, r.y + dy.y + 3.0, r.w - 4.0, r.h - 6.0);
            let chosen = i == c.chosen;
            if chosen {
                out.solid(r, r.w / 2.0, t.text.normal.alpha(0.55));
            }
            let l = Line::new(&cx.m, &ch.to_string(), Vec2::default(), Face::Regular, t.text.name_dot * 1.3);
            let ink = Ink { color: if chosen { t.text.bright } else { t.text.normal }, glow: 0.1, wet: 0.5 };
            out.line("key-offer", &i.to_string(), &Line { pos: r.center() - l.size * 0.5, ..l }, ink);
        }
    }

    fn key(&self, cx: &Cx, out: &mut Out, n: usize, p: Place, dy: Vec2) {
        let t = cx.theme;
        let on = self.pressed.iter().find(|(k, _)| k.face == p.face).map_or(0.0, |(_, s)| s.value.clamp(0.0, 1.0));
        let r = scaled(Rect { y: p.face.y + dy.y, ..p.face }, 1.0 + 0.09 * on);
        let latch = modifier(p.cap).map(|m| self.mods[m].latch);
        let held = modifier(p.cap).is_some() && self.fingers.iter().any(|f| f.from == p.cap && !f.done);
        let lit = held || latch.is_some_and(|l| l != Latch::Off);
        // letters on a lighter drop than the keys around them, the latched ones full
        let plain = matches!(p.cap, Cap::Char(_) | Cap::Space);
        let tint = if lit { t.text.normal.alpha(0.45) } else { t.text.bright.alpha(if plain { 0.11 } else { 0.05 }) };
        let radius = 13.0f32.min(r.h / 2.0);
        out.solid(r, radius, tint.mix(t.text.normal.alpha(0.6), on));
        let ink = Ink { color: t.text.bright, glow: 0.1, wet: 0.55 };
        let dim = Ink { color: t.text.normal, glow: 0.0, wet: 0.5 };
        let (label, dot, ink) = match p.cap {
            Cap::Char(c) => (self.capital(c), t.text.name_dot, ink),
            Cap::Named(_, w) => (w.into(), if w.chars().count() == 1 { t.text.name_dot } else { t.text.body_dot }, ink),
            Cap::Ctrl => ("Ctrl".into(), t.text.body_dot, ink),
            Cap::Alt => ("Alt".into(), t.text.body_dot, ink),
            Cap::Space if self.fingers.iter().any(|f| f.caret.is_some()) => ("←  →".into(), t.text.name_dot, ink),
            Cap::Space => (self.lang.name().into(), t.text.body_dot, dim),
            Cap::To(Pg::Letters) => ("ABC".into(), t.text.body_dot, ink),
            Cap::To(Pg::Signs) => ("?123".into(), t.text.body_dot, ink),
            Cap::To(Pg::More) => ("=\\<".into(), t.text.body_dot, ink),
            Cap::Shift | Cap::Backspace | Cap::Enter | Cap::Globe => {
                let name = match p.cap {
                    Cap::Shift if latch == Some(Latch::Lock) => "shift-lock",
                    Cap::Shift => "shift",
                    Cap::Backspace => "backspace",
                    Cap::Enter => "enter",
                    _ => "globe",
                };
                let color: Color = if lit { t.text.bright } else { t.text.normal };
                out.symbol(name, Rect::round(r.center(), 22.0), color, 1.0);
                return;
            }
        };
        let l = Line::new(&cx.m, &label, Vec2::default(), Face::Regular, dot);
        // named by its place and what it says: another letter here is there at once, it doesn't flow
        out.line("key", &format!("{n}/{label}"), &Line { pos: r.center() - l.size * 0.5, ..l }, ink);
        // latched for good
        if latch == Some(Latch::Lock) {
            out.solid(rect(r.center().x - 9.0, r.bottom() - 6.0, 18.0, 2.5), 1.25, t.text.bright);
        }
    }
}

#[cfg(test)]
mod tests;
