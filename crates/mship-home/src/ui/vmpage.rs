//! A VM's page: its name (which can be changed), what it does now, what can be done with it. Also the few pieces the other
//! sheets' pages share.

use std::sync::Arc;

use mship_core::api::{Op, VmSize};
use mship_core::pool::{self, GUEST_MIN_MB};
use mship_core::status::Resources;
use mship_core::vmconf::{NAME_MAX, check_name};
use mship_core::vmdata::size_text;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, rect, vec2};
use mship_liquid::scene::{Face, Ink, Item, Layer, Next, Picture};
use serde_json::Value;

use super::{Kind, Wish};
use super::cards::{Asked, question};
use super::field::Field;
use super::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, round_button, row, scaled, smooth};
use super::layout::{self, Line};
use super::pill;
use super::page::Page;
use super::pages::check::Notice;
use super::pages::performance::{gpu_behind, gpu_rate};
use super::place::Place;
use crate::gauge::{Gauges, SELDOM, SLOW};
use crate::input::{Input, Key};
use crate::model::{self, FALLS, State, Vm};

const STEP: u64 = 256;
/// the counters are asked this often (s)
const EVERY: f64 = 2.0;
/// how long the self check's notice grows (s)
const GROWS_S: f64 = 0.3;

// ------------------------------------------------ pieces

/// A sheet's title; returns its height.
pub(super) fn heading(cx: &Cx, out: &mut Out, who: &str, text: &str, at: Rect) -> f32 {
    let dot = cx.theme.text.name_dot * 1.3;
    paragraph(cx, out, who, text, rect(at.x + 4.0, at.y, at.w - 8.0, 0.0), Face::Bold, dot, cx.theme.text.bright, 2)
}

/// Lines of `at.w` from `at`'s corner; returns their height.
#[allow(clippy::too_many_arguments)]
pub(super) fn paragraph(cx: &Cx, out: &mut Out, who: &str, text: &str, at: Rect, face: Face, dot: f32, color: Color, max: usize) -> f32 {
    let ls = layout::lines(&cx.m, text, vec2(at.x, at.y), face, dot, at.w, max);
    out.lines("page", who, &ls, soft(cx, color));
    ls.iter().map(|l| l.size.y).sum()
}

/// As [`paragraph`], each line in the middle of `at`.
#[allow(clippy::too_many_arguments)]
fn centred(cx: &Cx, out: &mut Out, who: &str, text: &str, at: Rect, face: Face, dot: f32, color: Color, max: usize) -> f32 {
    let ls: Vec<Line> = layout::lines(&cx.m, text, vec2(0.0, at.y), face, dot, at.w, max)
        .into_iter()
        .map(|l| Line { pos: vec2(at.x + (at.w - l.size.x) / 2.0, l.pos.y), ..l })
        .collect();
    out.lines("page", who, &ls, soft(cx, color));
    ls.iter().map(|l| l.size.y).sum()
}

/// Quiet text has no light around it: easier to read.
fn soft(cx: &Cx, color: Color) -> Ink {
    let t = cx.theme;
    if color == t.text.dim || color == t.text.off { Ink { color, glow: 0.0, wet: 0.5 } } else { cx.ink(color) }
}

fn moved_down(ls: Vec<Line>, y: f32) -> Vec<Line> {
    ls.into_iter().map(|l| Line { pos: vec2(l.pos.x, l.pos.y + y), ..l }).collect()
}

/// A bar filled up to `level` (0..1), round at both ends also when there is next to nothing in it.
pub(super) fn level(cx: &Cx, out: &mut Out, r: Rect, level: f32, color: Color) {
    let t = cx.theme;
    out.solid(r, r.h / 2.0, t.text.bright.alpha(0.12));
    out.solid(Rect { w: (r.w * level.clamp(0.0, 1.0)).max(r.h), ..r }, r.h / 2.0, color);
}

/// Over what rests, when curves glide beside it.
fn lively(out: &mut Out, moves: bool, f: impl FnOnce(&mut Out)) {
    if moves { out.moving(f) } else { f(out) }
}

/// A card that things stand on.
fn card(cx: &Cx, out: &mut Out, r: Rect, color: Option<Color>) {
    out.solid(r, 20.0, color.unwrap_or(cx.theme.text.bright.alpha(0.05)));
}

/// A round button with a minus or a plus; dim and dead when there is no further.
fn stepper(cx: &Cx, out: &mut Out, r: Rect, plus: bool, act: Option<Act>) {
    let t = cx.theme;
    let press = act.as_ref().and_then(|a| cx.press(a));
    let drop = scaled(r, act.as_ref().map_or(1.0, |a| cx.give(a)) * 0.88);
    out.glass(drop, drop.w / 2.0, CLEAR, if act.is_some() { t.glass.button } else { t.glass.off }, press);
    let color = if act.is_some() { t.icon.symbol_on } else { t.icon.symbol_off.alpha(0.5) };
    let c = r.center();
    out.solid(rect(c.x - 7.0, c.y - 1.5, 14.0, 3.0), 1.5, color);
    if plus {
        out.solid(rect(c.x - 1.5, c.y - 7.0, 3.0, 14.0), 1.5, color);
    }
    if let Some(a) = act {
        out.hit(r, true, a);
    }
}

// ------------------------------------------------ the page

/// A counter's last reading.
#[derive(Clone, Copy)]
struct Sample {
    t: f64,
    ticks: u64,
    gpu_ns: u64,
}

#[derive(Default)]
struct Usage {
    last: Option<Sample>,
    /// % of one core, MB, % of the GPU
    cpu: Option<f32>,
    mem: Option<f32>,
    gpu: Option<f32>,
    /// when it is asked again
    next: f64,
    /// what is measured many times a second while it is awake, and when the numbers are read from it
    gauges: Option<Arc<Gauges>>,
    since: f64,
    read: f64,
    /// where the three vessels stand
    levels: [Option<Spring>; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Asks {
    Remove,
    Repair,
}

pub struct VmPage {
    id: String,
    edit: Option<Field>,
    /// why the typed name can't be used
    refused: Option<String>,
    /// the name asked for, shown until the model has it
    renamed: Option<String>,
    /// the memory limit asked for, until the model has it
    limit: Option<Option<u64>>,
    /// the limit is the user's, not its package's
    own: bool,
    /// it was changed here: a VM that runs has the old one
    changed: bool,
    /// what a VM without a limit gets (MB)
    most: u64,
    /// "Remove?" or "Repair?" is what the page shows
    asking: Option<Asks>,
    size: Option<u64>,
    /// it is being measured
    sizing: bool,
    usage: Usage,
    /// the phone's processor cores
    cores: usize,
    /// what the self check says about it
    notice: Notice,
    /// when that came
    told: f64,
}

/// What the state line is written in: as on the pill, but one that is off is as easy to read as the rest of the page.
fn state_color(v: &Vm, cx: &Cx) -> Color {
    let x = &cx.theme.text;
    match &v.state {
        _ if !v.intact => x.error,
        State::Failed(_) => x.error,
        State::Running if !v.troubles.is_empty() => x.warn,
        State::Busy(b) if b == FALLS => x.normal,
        State::Busy(_) => x.warn,
        State::Off | State::Stopping => x.dim,
        State::Asleep => x.dim,
        State::Running | State::Starting => x.normal,
    }
}

/// Neither running nor becoming anything: what may be repaired or removed.
fn is_off(v: &Vm) -> bool {
    !v.running && matches!(v.state, State::Off | State::Failed(_))
}

/// Its counters mean something.
fn measured(v: &Vm) -> bool {
    v.running && matches!(v.state, State::Running | State::Asleep)
}

fn gigabytes(mb: u64) -> String {
    if mb.is_multiple_of(1024) { format!("{} GB", mb / 1024) } else { format!("{:.1} GB", mb as f64 / 1024.0) }
}

/// One step down or up; None: no limit.
fn stepped(now: Option<u64>, up: bool, most: u64) -> Option<u64> {
    match (now, up) {
        (None, true) => None,
        (None, false) => Some((most.saturating_sub(1) / STEP * STEP).max(GUEST_MIN_MB)),
        (Some(mb), true) => Some((mb / STEP + 1) * STEP).filter(|&m| m < most),
        (Some(mb), false) => Some((mb.saturating_sub(1) / STEP * STEP).max(GUEST_MIN_MB)),
    }
}

impl VmPage {
    pub fn new(id: &str) -> VmPage {
        VmPage { id: id.into(), edit: None, refused: None, renamed: None, limit: None, own: pool::memory_limit(id).is_some(), changed: false, most: pool::vm_size_mb(pool::host_total_mb(), None), asking: None, size: None, sizing: false, usage: Usage::default(), cores: pool::host_cpus().len().max(1), notice: Notice::of_vm(id), told: 0.0 }
    }

    fn name<'a>(&'a self, v: &'a Vm) -> &'a str {
        self.renamed.as_deref().unwrap_or(&v.name)
    }

    fn memory(&self, v: &Vm) -> Option<u64> {
        self.limit.unwrap_or(v.memory_mb)
    }

    fn stop_editing(&mut self, fx: &mut Fx) {
        self.refused = None;
        if self.edit.take().is_some() {
            fx.wish(Wish::Keyboard(None));
        }
    }

    fn save(&mut self, cx: &Cx, fx: &mut Fx) {
        let (Some(field), Some(v)) = (&self.edit, cx.model.vm(&self.id)) else { return };
        let typed = field.text();
        // a long package name doesn't fit the field: leaving it as it was renames nothing
        if typed == Field::new(self.name(v), NAME_MAX).text() {
            return self.stop_editing(fx);
        }
        let others: Vec<String> = cx.model.vms.iter().filter(|o| o.id != self.id).map(|o| o.name.clone()).collect();
        match check_name(&typed, &v.package_name, &others) {
            Err(e) => {
                self.refused = Some(e.clone());
                fx.error(e);
            }
            Ok(name) => {
                let shown = name.clone().unwrap_or_else(|| v.package_name.clone());
                if shown != self.name(v) {
                    self.renamed = Some(shown);
                    fx.ask(Op::VmRename { vm: self.id.clone(), name: name.unwrap_or_default() }, "rename");
                }
                self.stop_editing(fx);
            }
        }
    }

    /// Icon, name, state; the name as a field while it is changed.
    fn header(&self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let off = !v.intact || v.state == State::Off;
        if let Some(image) = &v.image {
            let (opacity, saturation) = match v.state {
                _ if off => (t.icon.off_opacity, t.icon.off_saturation),
                State::Asleep => (t.icon.asleep_opacity, t.icon.asleep_saturation),
                _ => (1.0, 1.0),
            };
            out.items.push(Item::Picture(Picture { image: image.clone(), rect: rect(at.x, at.y, 64.0, 64.0), opacity, saturation, tint: None }));
        }
        let x = at.x + 64.0 + 14.0;
        let wide = at.right() - 48.0 - 6.0 - x;
        let editing = self.edit.is_some();
        let name = if editing { "Rename".to_string() } else { self.name(v).to_string() };
        // large letters for two lines, else smaller ones for up to four
        let large = layout::lines(&cx.m, &name, vec2(x, 0.0), Face::Bold, t.text.name_dot, wide, 9);
        let (dot, max) = if large.len() <= 2 { (t.text.name_dot, 2) } else { (t.text.body_dot, 4) };
        let ls = layout::lines(&cx.m, &name, vec2(x, 0.0), Face::Bold, dot, wide, max);
        let words = pill::words(v);
        let state = layout::lines(&cx.m, &words, vec2(x, 0.0), Face::Regular, t.text.state_dot, wide, 2);
        let tall_name: f32 = ls.iter().map(|l| l.size.y).sum();
        let tall = tall_name + 6.0 + state.iter().map(|l| l.size.y).sum::<f32>();
        let h = tall.max(64.0);
        let top = at.y + (h - tall) / 2.0;
        out.lines("vm-name", &self.id, &moved_down(ls, top), cx.ink(t.text.bright));
        out.lines("vm-state", &self.id, &moved_down(state, top + tall_name + 6.0), soft(cx, state_color(v, cx)));

        let side = rect(at.right() - 44.0, at.y + h / 2.0 - 22.0, 44.0, 44.0);
        if !editing {
            out.hit(rect(x, at.y, wide, h), false, Act::Page("name"));
            round_button(cx, out, side, "edit", Act::Page("name"));
            return h;
        }
        round_button(cx, out, side, "close", Act::Page("cancel"));

        let mut y = at.y + h + 14.0;
        let b = 56.0;
        let well = rect(at.x, y, at.w - b - 10.0, b);
        let tint = if self.refused.is_some() { t.text.error.alpha(0.16) } else { t.text.normal.alpha(0.12) };
        out.glass(well, b / 2.0, tint, t.glass.button, None);
        if let Some(f) = &self.edit {
            f.draw(cx, out, rect(well.x + 20.0, well.y, well.w - 34.0, well.h), "vm-name", &v.package_name, true, Act::Page("field"));
        }
        round_button(cx, out, rect(at.right() - b, y, b, b), "check", Act::Page("save"));
        y += b + 8.0;
        let (hint, color) = match &self.refused {
            Some(e) => (e.clone(), t.text.error),
            None => (format!("Leave it empty for {}.", v.package_name), t.text.dim),
        };
        y += paragraph(cx, out, "rename-hint", &hint, rect(at.x + 8.0, y, at.w - 16.0, 0.0), Face::Small, t.text.small_dot, color, 3);
        y - at.y
    }

    /// Start, or Show, Sleep and Stop, or what fits; returns the height.
    fn actions(&self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let id = || v.id.clone();
        let quiet = match &v.state {
            _ if !v.intact && !v.running => Some("Damaged: it can only be removed."),
            State::Starting | State::Stopping | State::Busy(_) => Some("One moment…"),
            _ => None,
        };
        if let Some(q) = quiet {
            card(cx, out, rect(at.x, at.y, at.w, 56.0), None);
            let line = layout::height(&cx.m, Face::Regular, t.text.body_dot);
            let n = layout::lines(&cx.m, q, vec2(0.0, 0.0), Face::Regular, t.text.body_dot, at.w - 24.0, 2).len() as f32;
            let place = rect(at.x + 12.0, at.y + (56.0 - n * line) / 2.0, at.w - 24.0, 0.0);
            centred(cx, out, "quiet", q, place, Face::Regular, t.text.body_dot, t.text.dim, 2);
            return 56.0;
        }
        let all: Vec<(&str, &str, Tone, Act)> = match v.state {
            _ if !v.intact => vec![("stop", "Stop", Tone::Danger, Act::Stop(id()))],
            State::Asleep => vec![("wake", "Wake", Tone::Main, Act::Wake(id())), ("stop", "Stop", Tone::Danger, Act::Stop(id()))],
            _ if v.running => vec![
                ("show", "Show", Tone::Main, Act::Show(id())),
                ("sleep", "Sleep", Tone::Plain, Act::Sleep(id())),
                ("stop", "Stop", Tone::Danger, Act::Stop(id())),
            ],
            _ => vec![("play", "Start", Tone::Main, Act::Start(id()))],
        };
        let gap = 8.0;
        let w = (at.w - gap * (all.len() - 1) as f32) / all.len() as f32;
        for (i, (symbol, word, tone, act)) in all.into_iter().enumerate() {
            if tone == Tone::Danger {
                out.sure(&act);
            }
            button(cx, out, rect(at.x + i as f32 * (w + gap), at.y, w, 56.0), symbol, word, tone, act);
        }
        let mut h = 56.0;
        if let Some(way) = model::way_back().filter(|_| v.running && v.state != State::Asleep) {
            h += 8.0;
            h += paragraph(cx, out, "way-back", way, rect(at.x + 8.0, at.y + h, at.w - 16.0, 0.0), Face::Small, t.text.small_dot, t.text.dim, 2);
        }
        h
    }

    /// What is wrong, in full.
    fn wrong(&self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let mut all: Vec<(String, Color)> = vec![];
        if !v.intact && v.running {
            all.push(("Damaged: it runs, but it will not start again. It can only be stopped and removed.".into(), t.text.error));
        }
        if let State::Failed(why) = &v.state {
            let why = match v.last_stop.as_deref() {
                _ if why == model::NO_REASON => "It ended while it started, and didn't say why.",
                Some("killed") => "It hung and was killed. What it had not saved is lost.",
                _ => why,
            };
            all.push((why.into(), t.text.error));
        }
        if v.state == State::Off && v.last_stop.as_deref() == Some("unplugged") {
            all.push(("It didn't shut down, so its power was cut. What it had not saved is lost.".into(), t.text.warn));
        }
        all.extend(v.troubles.iter().map(|(what, why)| (format!("{what}: {why}"), t.text.warn)));
        let mut y = at.y;
        for (i, (text, color)) in all.iter().enumerate() {
            let ls = layout::lines(&cx.m, text, vec2(at.x + 46.0, 0.0), Face::Regular, t.text.body_dot, at.w - 58.0, 8);
            let tall: f32 = ls.iter().map(|l| l.size.y).sum();
            let h = (tall + 24.0).max(48.0);
            card(cx, out, rect(at.x, y, at.w, h), Some(color.alpha(0.12)));
            out.symbol("warning", rect(at.x + 14.0, y + h / 2.0 - 11.0, 22.0, 22.0), *color, 1.0);
            out.lines("page-wrong", &format!("{}/{i}", self.id), &moved_down(ls, y + (h - tall) / 2.0), cx.ink(*color));
            y += h + 8.0;
        }
        if all.is_empty() { 0.0 } else { y - 8.0 - at.y }
    }

    /// What the self check says. It comes a moment after the page: it grows in, and what is below it isn't moved by a leap.
    fn notice(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let place = rect(at.x, at.y + 20.0, at.w, 0.0);
        let k = smooth(((cx.now - self.told) / GROWS_S).clamp(0.0, 1.0) as f32);
        let h = if k < 1.0 { self.notice.draw(cx, &mut Out::default(), place) } else { self.notice.draw(cx, out, place) };
        if h <= 0.0 {
            return 0.0;
        }
        let h = (20.0 + h - 12.0) * k;
        if k < 1.0 {
            out.due(Next::Now);
            out.push(Layer { clip: Some(rect(0.0, at.y, cx.m.size.x, h)), feather: 12.0, opacity: k, ..Layer::default() });
            self.notice.draw(cx, out, place);
            out.pop();
        }
        h
    }

    /// CPU and GPU as curves, memory as a vessel. (Asleep there is nothing to measure often: three vessels.)
    fn tiles(&mut self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let full = self.memory(v).unwrap_or(self.most) as f32;
        let u = &mut self.usage;
        let percent = |p: Option<f32>| p.map_or("–".to_string(), |p| format!("{p:.0}%"));
        // the CPU's is that of one core: what all of them make is said below
        let cores = self.cores as f32 * 100.0;
        let gauges = u.gauges.clone().filter(|_| v.state == State::Running);
        // whether mothershipd counts for the curve shows in a moment
        let rate = gauges.as_ref().filter(|g| g.counted().is_some() || cx.now > u.since + 1.0).and_then(|g| gpu_rate(g.counted(), t.graph.hz));
        let tiles = [
            ("CPU", percent(u.cpu), u.cpu.map_or(0.0, |p| p / cores), format!("of {cores:.0}%")),
            ("Memory", u.mem.map_or("–".to_string(), |m| format!("{:.1} GB", m / 1024.0)), u.mem.map_or(0.0, |m| m / full), format!("of {}", gigabytes(full as u64))),
            ("GPU", percent(u.gpu), u.gpu.map_or(0.0, |p| p / 100.0), rate.unwrap_or("of 100%".into())),
        ];
        let small = layout::height(&cx.m, Face::Small, t.text.small_dot);
        let (gap, h) = (8.0, 102.0 + small);
        // measured as long as this is drawn
        out.gauge(gauges.as_ref(), false);
        let w = (at.w - 2.0 * gap) / 3.0;
        for (i, (word, value, want, of)) in tiles.into_iter().enumerate() {
            let r = rect(at.x + i as f32 * (w + gap), at.y, w, h);
            let want = want.clamp(0.0, 1.0);
            // the first value is simply there: only what changes moves
            let known = value != "–";
            let curve = gauges.as_ref().filter(|_| i != 1);
            if curve.is_some() {
                u.levels[i] = None; // no vessel: nothing that has to move
            }
            let s = if known { u.levels[i].get_or_insert(Spring::at(want)) } else { &mut Spring::at(0.0) };
            // not for a hair's width
            if (s.target - want).abs() > 0.01 {
                s.target = want;
            }
            let now = out.spring(cx, s, 0.5, 1.0);
            card(cx, out, r, None);
            let low = rect(r.x + 12.0, r.bottom() - 36.0, r.w - 24.0, 24.0);
            let bar = rect(low.x, low.center().y - 5.0, low.w, 10.0);
            match curve {
                Some(g) => {
                    // the CPU's has its own scale: one busy core is high, not an eighth
                    let curve = if i == 0 { (&g.cpu, g.top(&g.cpu, 100.0), 3.0 * g.cpu.step()) } else { (&g.gpu, 100.0, gpu_behind(g)) };
                    out.graph(cx, g, low, curve);
                    out.solid(rect(low.x, low.bottom() + 2.0, low.w, 1.0), 0.5, t.text.bright.alpha(0.12));
                }
                // a little is still a drop
                _ => lively(out, gauges.is_some(), |out| level(cx, out, bar, if now > 0.001 { now.max(bar.h / bar.w) } else { 0.0 }, t.text.normal.alpha(0.85))),
            }
            let who = format!("{}/{word}", self.id);
            let big = layout::height(&cx.m, Face::Bold, t.text.name_dot);
            centred(cx, out, &format!("tile/{who}"), word, rect(r.x, r.y + 10.0, r.w, 0.0), Face::Small, t.text.small_dot, t.text.dim, 1);
            let top = (r.y + 10.0 + low.y - small - big) / 2.0 + 6.0;
            centred(cx, out, &format!("tile-of/{who}"), &of, rect(r.x, low.y - small - 7.0, r.w, 0.0), Face::Small, t.text.small_dot, t.text.dim, 1);
            let who = if known { who } else { who + "/none" };
            let at = rect(r.x, top, r.w, 0.0);
            // beside a curve simply another number: one that flows would draw the whole sheet anew for it
            let who = if gauges.is_some() { format!("{who}/{value}") } else { who };
            lively(out, gauges.is_some(), |out| _ = centred(cx, out, &format!("tile-value/{who}"), &value, at, Face::Bold, t.text.name_dot, t.text.bright, 1));
        }
        h
    }

    /// The limit with its two steps.
    fn memory_card(&self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let mb = self.memory(v);
        let all = || format!("up to {}", gigabytes(self.most));
        let sub = match mb {
            // it has the old limit until it starts again
            Some(_) if v.running && self.changed => "at most this, from its next start".to_string(),
            None if v.running && self.changed => format!("{}, from its next start", all()),
            Some(_) if v.running => "at most this; a change counts from its next start".into(),
            None if v.running => format!("{}, shared; a change counts from its next start", all()),
            None => format!("{}, shared with the other VMs", all()),
            Some(_) if self.own => "at most this, set by you".into(),
            Some(_) => "at most this, set by its package".into(),
        };
        // the words, below them the two steps with the limit between: beside each other there is no room for both
        let x = at.x + 46.0;
        let wide = at.right() - 14.0 - x;
        let title = layout::lines(&cx.m, "Memory limit", vec2(x, 0.0), Face::Bold, t.text.body_dot, wide, 1);
        let sub = layout::lines(&cx.m, &sub, vec2(x, 0.0), Face::Small, t.text.small_dot, wide, 3);
        let tall: f32 = title.iter().chain(&sub).map(|l| l.size.y).sum::<f32>() + 2.0;
        let h = 12.0 + tall + 8.0 + 48.0 + 10.0;
        card(cx, out, rect(at.x, at.y, at.w, h), None);
        out.symbol("memory", rect(at.x + 14.0, at.y + 12.0 + tall / 2.0 - 11.0, 22.0, 22.0), t.text.normal, 1.0);
        let top = at.y + 12.0;
        let title_h = title.first().map_or(0.0, |l| l.size.y);
        out.lines("page-memory", &self.id, &moved_down(title, top), cx.ink(t.text.normal));
        out.lines("page-memory-sub", &self.id, &moved_down(sub, top + title_h + 2.0), soft(cx, t.text.dim));
        let y = top + tall + 8.0;
        let (minus, plus) = (rect(x - 4.0, y, 48.0, 48.0), rect(at.right() - 10.0 - 48.0, y, 48.0, 48.0));
        stepper(cx, out, minus, false, (mb != Some(GUEST_MIN_MB)).then_some(Act::Page("less")));
        stepper(cx, out, plus, true, mb.map(|_| Act::Page("more")));
        let value = mb.map_or("no limit".to_string(), gigabytes);
        let line = layout::height(&cx.m, Face::Bold, t.text.name_dot);
        let between = rect(minus.right(), y + (48.0 - line) / 2.0, plus.x - minus.right(), 0.0);
        centred(cx, out, &format!("limit/{}", self.id), &value, between, Face::Bold, t.text.name_dot, t.text.bright, 1);
        h
    }

    fn question(&self, cx: &Cx, out: &mut Out, v: &Vm, asks: Asks, at: Rect) -> f32 {
        let name = self.name(v);
        let frees = self.size.map(|b| format!("Frees {}", size_text(b)));
        let title = format!("{asks:?} {name}?");
        question(cx, out, at, &match asks {
            Asks::Remove => Asked {
                symbol: "remove",
                title: &title,
                text: "It is deleted for good, with its apps, files and accounts. This can't be undone.",
                // the room is kept while it is measured; when nobody knows, there is no line
                more: frees.as_deref().or(self.sizing.then_some("")),
                verb: "Remove",
                tone: Tone::Danger,
                hold: true,
                yes: Act::Page("remove-yes"),
                no: Act::Page("keep"),
            },
            Asks::Repair => Asked {
                symbol: "repair",
                title: &title,
                text: "Its disk and its own files are made again as its package says. Your data stays. It can take minutes.",
                more: None,
                verb: "Repair",
                tone: Tone::Main,
                hold: false,
                yes: Act::Page("repair-yes"),
                no: Act::Page("keep"),
            },
        })
    }

    fn remove_row(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        row(cx, out, at, "remove", "Remove", "deletes it with all its data", cx.theme.text.error, Some(Act::Page("remove")))
    }

    /// How far its update is, or what a newer package would change.
    fn update_sub(&self, cx: &Cx, v: &Vm) -> String {
        let store = cx.model.store.as_ref();
        if let Some(j) = store.and_then(|s| s.jobs.get(&self.id)) {
            return match j.phase.as_str() {
                "downloading" if j.total > 0 => format!("{} %, {} of {}", j.done.min(j.total) * 100 / j.total, size_text(j.done), size_text(j.total)),
                "downloading" => "downloading".into(),
                _ => j.detail.clone(),
            };
        }
        let new = v.update.as_deref().unwrap_or_default();
        let old = store.and_then(|s| s.installed.get(&self.id)).map_or("", String::as_str);
        match (old, new) {
            (_, "") => "a newer package".into(),
            ("", new) => format!("version {new}"),
            (old, new) if old == new => format!("a newer package of {new}"),
            (old, new) => format!("{old} to {new}"),
        }
    }

    /// Rates need two readings.
    fn sample(&mut self, r: &Resources) {
        let u = &mut self.usage;
        let Some(v) = r.vms.iter().find(|v| v.dir.rsplit('/').next() == Some(self.id.as_str())) else {
            (u.last, u.cpu, u.mem, u.gpu) = (None, None, None, None);
            return;
        };
        u.mem = Some(v.pss_kb as f32 / 1024.0);
        if let Some(l) = u.last.filter(|l| r.t > l.t) {
            let dt = r.t - l.t;
            let gpu = (100.0 * v.gpu_ns.saturating_sub(l.gpu_ns) as f64 / (dt * 1e9)).min(100.0) as f32;
            match &u.gauges {
                // an older mothershipd doesn't count for the curve: a point now and then
                Some(g) => _ = g.counted().is_none().then(|| g.seldom(g.time(r.t), gpu)),
                None => (u.cpu, u.gpu) = (Some((v.ticks.saturating_sub(l.ticks) as f64 / dt) as f32), Some(gpu)),
            }
        }
        u.last = Some(Sample { t: r.t, ticks: v.ticks, gpu_ns: v.gpu_ns });
    }
}

impl Page for VmPage {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let Some(v) = cx.model.vm(&self.id) else { return 0.0 };
        let t = cx.theme;
        if self.renamed.as_ref() == Some(&v.name) {
            self.renamed = None;
        }
        if self.limit == Some(v.memory_mb) {
            self.limit = None;
        }
        // it was started from elsewhere: nothing to remove now
        if !is_off(v) && (v.intact || v.running) {
            self.asking = None;
        }
        if let Some(what) = self.asking {
            return self.question(cx, out, v, what, at);
        }

        let mut y = at.y + 4.0;
        y += self.header(cx, out, v, rect(at.x, y, at.w, 0.0)) + 20.0;
        // only the name while it is typed: with the keyboard there is little room
        if self.edit.is_some() {
            return y - 12.0 - at.y;
        }
        y += self.actions(cx, out, v, rect(at.x, y, at.w, 0.0));
        let h = self.wrong(cx, out, v, rect(at.x, y + 12.0, at.w, 0.0));
        if h > 0.0 {
            y += 12.0 + h;
        }
        y += self.notice(cx, out, rect(at.x, y, at.w, 0.0));
        if measured(v) {
            y += 12.0;
            y += self.tiles(cx, out, v, rect(at.x, y, at.w, 0.0));
        }
        y += 20.0;
        let r = |y: f32| rect(at.x, y, at.w, 0.0);
        if !v.intact {
            y += if v.running { row(cx, out, r(y), "remove", "Remove", "stop it first", t.text.dim, None) } else { self.remove_row(cx, out, r(y)) };
            return y + 4.0 - at.y;
        }

        if let Some(i) = cx.model.installs.iter().find(|i| i.id == self.id) {
            let title = if i.failed { "Retry the update" } else { "Updating…" };
            let act = (i.failed && is_off(v)).then_some(Act::Page("update"));
            let color = if i.failed { t.text.error } else { t.text.bright };
            y += row(cx, out, r(y), "update", title, &self.update_sub(cx, v), color, act) + 8.0;
        } else if v.update.is_some() {
            let sub = self.update_sub(cx, v);
            let (sub, act) = if is_off(v) { (sub, Some(Act::Page("update"))) } else { (format!("{sub}: stop it first"), None) };
            y += row(cx, out, r(y), "update", "Update", &sub, t.text.bright, act) + 8.0;
        }
        out.sure(&Act::Page("update"));
        y += row(cx, out, r(y), "hardware", "Hardware", "what of the phone it may use", t.text.normal, Some(Act::Page("hardware"))) + 8.0;
        y += self.memory_card(cx, out, v, r(y));
        // only what is off can be repaired or removed: until then the two say what they wait for
        let wait = match v.state {
            _ if is_off(v) => None,
            State::Busy(_) => Some("when it is done"),
            _ => Some("stop it first"),
        };
        y += 8.0;
        y += match wait {
            None => {
                let sub = "makes its disk and files again as its package says; your data stays";
                row(cx, out, r(y), "repair", "Repair", sub, t.text.normal, Some(Act::Page("repair")))
            }
            Some(w) => row(cx, out, r(y), "repair", "Repair", w, t.text.dim, None),
        };
        // apart from the rest
        y += 24.0;
        y += match wait {
            None => self.remove_row(cx, out, r(y)),
            Some(w) => row(cx, out, r(y), "remove", "Remove", w, t.text.dim, None),
        };
        y + 4.0 - at.y
    }

    fn view(&self) -> u32 {
        match self.asking {
            Some(a) => 2 + a as u32,
            None => self.edit.is_some() as u32,
        }
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let Some(v) = cx.model.vm(&self.id) else { return };
        let id = self.id.clone();
        let vm = || id.clone();
        match a {
            Act::Page("name") => {
                self.edit = Some(Field::new(self.name(v), NAME_MAX));
                self.refused = None;
                fx.wish(Wish::Keyboard(Some(Kind::Text)));
            }
            // the keyboard was put away: back it comes
            Act::Page("field") => fx.wish(Wish::Keyboard(Some(Kind::Text))),
            Act::Page("cancel") => self.stop_editing(fx),
            Act::Page("save") => self.save(cx, fx),
            Act::Page("hardware") => fx.go(Place::VmHardware(self.id.clone())),
            Act::Page("update") => {
                fx.ask(Op::StoreInstall { vm: vm() }, "update");
                fx.say(format!("Updating {}…", self.name(v)));
            }
            Act::Page(step @ ("less" | "more")) => {
                let mb = stepped(self.memory(v), *step == "more", self.most);
                (self.limit, self.own, self.changed) = (Some(mb), mb.is_some(), true);
                fx.ask(Op::VmMemory { vm: vm(), mb }, "memory");
            }
            Act::Page("repair") if is_off(v) => {
                self.stop_editing(fx);
                self.asking = Some(Asks::Repair);
            }
            Act::Page("repair-yes") if self.asking == Some(Asks::Repair) => {
                self.asking = None;
                fx.tells.push((Op::VmRepair { vm: vm() }, format!("{} is repaired", self.name(v))));
                fx.say(format!("Repairing {}: this can take minutes…", self.name(v)));
            }
            Act::Page("remove") if is_off(v) || !(v.intact || v.running) => {
                self.stop_editing(fx);
                (self.asking, self.size, self.sizing) = (Some(Asks::Remove), None, true);
                fx.ask(Op::VmSize { vm: vm() }, "size");
            }
            Act::Page("keep") => self.asking = None,
            Act::Page("remove-yes") if self.asking == Some(Asks::Remove) => {
                fx.tells.push((Op::VmRemove { vm: vm() }, format!("{} is removed", self.name(v))));
                fx.say(format!("Removing {}…", self.name(v)));
                fx.close = true;
            }
            _ => {}
        }
    }

    fn typed(&mut self, cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if self.edit.is_none() {
            return false;
        }
        if *i == Input::Key(Key::Enter) {
            self.save(cx, fx);
            return true;
        }
        let taken = self.edit.as_mut().is_some_and(|f| f.input(i));
        if taken {
            self.refused = None;
        }
        taken
    }

    fn back(&mut self, _cx: &Cx, fx: &mut Fx) -> bool {
        if self.asking.take().is_some() {
            return true;
        }
        let editing = self.edit.is_some();
        self.stop_editing(fx);
        editing
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        if self.notice.answer(name, &r) {
            self.told = cx.now;
            return;
        }
        match (name, r) {
            ("resources", Ok(v)) => {
                if let Ok(r) = serde_json::from_value::<Resources>(v) {
                    self.sample(&r);
                }
            }
            ("rename", Err(e)) => {
                self.renamed = None;
                fx.error(e);
            }
            // without a limit of the user's, its package's may be what is left
            ("memory", Ok(_)) if self.limit == Some(None) => self.limit = None,
            ("memory", Err(e)) => {
                (self.limit, self.own) = (None, pool::memory_limit(&self.id).is_some());
                fx.error(e);
            }
            ("size", r) => (self.size, self.sizing) = (r.ok().and_then(|v| serde_json::from_value::<VmSize>(v).ok()).map(|s| s.bytes), false),
            ("update", Err(e)) => fx.error(e),
            _ => {}
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        self.notice.ask(fx);
        if !cx.model.vm(&self.id).is_some_and(measured) {
            self.usage = Usage::default();
            return None;
        }
        let u = &mut self.usage;
        if cx.now >= u.next {
            u.next = cx.now + EVERY;
            fx.ask(Op::Resources, "resources");
        }
        if cx.model.vm(&self.id).is_none_or(|v| v.state != State::Running) {
            u.gauges = None;
            return Some(u.next);
        }
        let t = &cx.theme.graph;
        let fits = |g: &Arc<Gauges>| (g.cpu.step() * t.hz as f64 - 1.0).abs() < 1e-3 && g.seconds == t.seconds;
        if !u.gauges.as_ref().is_some_and(fits) {
            u.gauges = Some(Arc::new(Gauges::new(cx.now, t.hz, t.seconds, Some(self.id.clone()))));
            // the first numbers come once the sheet is up: it comes as one piece
            (u.since, u.read) = (cx.now, cx.now + cx.theme.motion.sheet_up as f64 + 0.1);
        }
        if let Some(g) = u.gauges.as_ref().filter(|_| cx.now >= u.read) {
            u.read = cx.now + SLOW;
            let over = if g.counted().is_some() { SLOW } else { 1.5 * SELDOM };
            // (the numbers from before it was measured stay until there are new ones)
            u.cpu = Gauges::calm(&g.cpu, cx.now, SLOW).or(u.cpu);
            u.gpu = Gauges::calm(&g.gpu, cx.now, over).or(u.gpu);
        }
        Some(u.next.min(u.read))
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.stop_editing(fx);
    }
}

#[cfg(test)]
mod tests {
    use mship_liquid::geom::vec2;

    use super::*;
    use crate::ui::Screen;
    use crate::ui::tests::{Run, targets};

    fn renames(r: &Run) -> usize {
        r.asked_for(|o| matches!(o, Op::VmRename { .. }))
    }

    #[test]
    fn a_rename_is_saved_by_the_button_or_enter_and_shown_at_once() {
        for enter in [false, true] {
            let mut r = Run::vm("3", "sailfish");
            r.retype("Old phone");
            assert_eq!(r.app.keyboard(), Some(Kind::Text));
            if enter {
                r.app.input(Input::Key(Key::Enter), r.now);
            } else {
                r.tap(Act::Page("save"));
            }
            r.pass(0.02);
            assert!(r.says("Old phone"));
            r.pass(1.0);
            assert_eq!(r.app.keyboard(), None);
            assert_eq!(r.name_of("sailfish"), "Old phone");
            assert!(!r.has(Act::Page("save")) && r.sent().contains(&Op::VmRename { vm: "sailfish".into(), name: "Old phone".into() }));
        }
    }

    #[test]
    fn back_and_the_cross_leave_the_name_as_it_was() {
        for back in [true, false] {
            let mut r = Run::vm("3", "sailfish");
            r.retype("Nope");
            if back {
                r.input(Input::Key(Key::Back));
            } else {
                r.tap(Act::Page("cancel"));
            }
            assert_eq!(r.app.keyboard(), None);
            assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing) && r.says("Sailfish OS") && !r.says("Nope"));
            assert_eq!(renames(&r), 0);
        }
    }

    #[test]
    fn an_emptied_name_is_the_packages_again() {
        let mut r = Run::vm("3", "sailfish");
        r.retype("Old phone");
        r.tap(Act::Page("save"));
        r.pass(1.0);
        r.retype("");
        r.tap(Act::Page("save"));
        r.pass(1.0);
        assert_eq!(r.name_of("sailfish"), "Sailfish OS");
        assert_eq!(r.sent().last(), Some(&Op::VmRename { vm: "sailfish".into(), name: String::new() }));
    }

    #[test]
    fn a_name_another_vm_has_is_refused_and_can_be_mended() {
        let mut r = Run::vm("3", "sailfish");
        r.retype("ubuntu");
        r.tap(Act::Page("save"));
        assert!(r.says("Another VM") && r.has(Act::Page("save")));
        assert_eq!(renames(&r), 0);
        r.input(Input::Text(" two".into()));
        r.tap(Act::Page("save"));
        r.pass(1.0);
        assert_eq!(r.name_of("sailfish"), "ubuntu two");
    }

    #[test]
    fn a_long_name_left_alone_is_not_cut() {
        let mut r = Run::vm("long", "full");
        r.tap(Act::Page("name"));
        r.tap(Act::Page("save"));
        assert_eq!(renames(&r), 0);
    }

    #[test]
    fn a_closed_sheet_takes_the_keyboard_along() {
        let mut r = Run::vm("3", "sailfish");
        r.tap(Act::Page("name"));
        r.touch_at(vec2(200.0, 30.0));
        assert_eq!(r.app.keyboard(), None);
    }

    #[test]
    fn remove_asks_first_and_only_then_sends() {
        let removes = |r: &Run| r.asked_for(|o| matches!(o, Op::VmRemove { .. }));
        let mut r = Run::vm("3", "sailfish");
        r.tap(Act::Page("remove"));
        assert!(r.says("Remove Sailfish OS?") && r.says("Frees") && removes(&r) == 0, "{:?}", r.texts());
        r.tap(Act::Page("keep"));
        assert!(!r.has(Act::Page("remove-yes")) && removes(&r) == 0);
        r.tap(Act::Page("remove"));
        r.input(Input::Key(Key::Back));
        assert!(r.has(Act::Page("remove")) && !r.has(Act::Page("remove-yes")));
        r.tap(Act::Page("remove"));
        r.tap(Act::Page("remove-yes"));
        assert_eq!(removes(&r), 1);
        r.pass(1.0);
        assert!(r.app.sheet.is_none() && r.says("Removing Sailfish OS"));
        r.pass(3.0);
        assert!(r.says("Sailfish OS is removed") && r.app.model.vm("sailfish").is_none());
    }

    /// However fast it is tapped, and wherever in the row: the taps that ask are no answer.
    #[test]
    fn taps_on_remove_or_repair_never_confirm_it() {
        for (ask, yes) in [("remove", "remove-yes"), ("repair", "repair-yes")] {
            for (across, down) in [(0.05, 0.1), (0.5, 0.5), (0.8, 0.9), (0.95, 0.1)] {
                for (gap, taps) in [(0.05, 3), (0.1, 3), (0.2, 3), (0.3, 3), (0.4, 3), (0.5, 2), (0.7, 2)] {
                    let mut r = Run::vm("3", "sailfish");
                    r.pass(2.0);
                    let row = r.at(&Act::Page(ask));
                    let p = vec2(row.x + row.w * across, row.y + row.h * down);
                    for _ in 0..taps {
                        r.app.input(Input::Down(p), r.now);
                        r.pass(0.03);
                        r.app.input(Input::Up(p), r.now);
                        r.pass(gap - 0.03);
                    }
                    r.pass(5.0);
                    let done = r.asked_for(|o| matches!(o, Op::VmRemove { .. } | Op::VmRepair { .. }));
                    assert!(done == 0 && r.app.model.vm("sailfish").is_some(), "{ask} at {across} {down}, {taps} taps every {gap} s");
                }
            }
            // and it isn't where the row was
            let mut r = Run::vm("3", "sailfish");
            r.pass(2.0);
            let row = r.at(&Act::Page(ask));
            r.touch_at(row.center());
            r.pass(1.0);
            let b = r.find(&Act::Page(yes)).unwrap().rect;
            assert!(b.bottom() <= row.y || b.y >= row.bottom(), "{ask}: {row:?} {b:?}");
        }
    }

    #[test]
    fn a_running_vm_says_that_it_must_stop_before_it_is_repaired_or_removed() {
        let mut r = Run::vm("3", "pixelos");
        assert!(r.has(Act::Sleep("pixelos".into())) && r.has(Act::Stop("pixelos".into())) && r.has(Act::Show("pixelos".into())));
        assert!(!r.has(Act::Page("remove")) && !r.has(Act::Page("repair")));
        assert!(r.says("Repair") && r.says("Remove") && r.says("stop it first"));
    }

    #[test]
    fn counters_are_asked_only_while_it_runs_and_is_open() {
        let asks = |r: &Run| r.asked_for(|o| *o == Op::Resources);
        let mut r = Run::vm("3", "sailfish");
        r.pass(5.0);
        assert_eq!(asks(&r), 0, "it is off");
        let mut r = Run::vm("3", "pixelos");
        r.pass(5.0);
        let n = asks(&r);
        assert!((3..=5).contains(&n), "every 2 s: {n}");
        assert!(r.says("%") && r.says("GB"), "{:?}", r.texts());
        r.input(Input::Key(Key::Back));
        r.pass(6.0);
        assert_eq!(asks(&r), n, "closed");
    }

    #[test]
    fn between_two_readings_nothing_moves() {
        let mut r = Run::vm("3", "pixelos");
        r.pass(6.0);
        let mut still = 0;
        for _ in 0..120 {
            r.pass(0.01);
            still += usize::from(!matches!(r.frame().next, mship_liquid::scene::Next::Now));
        }
        assert!(still > 40, "{still}");
    }

    #[test]
    fn memory_goes_in_steps_up_to_no_limit() {
        assert_eq!((stepped(Some(4096), true, 7168), stepped(Some(4096), false, 7168)), (Some(4352), Some(3840)));
        assert_eq!((stepped(Some(GUEST_MIN_MB), false, 7168), stepped(Some(6912), true, 7168)), (Some(GUEST_MIN_MB), None));
        assert_eq!((stepped(None, false, 7168), stepped(None, true, 7168), stepped(Some(3000), true, 7168)), (Some(6912), None, Some(3072)));
        let mut r = Run::vm("3", "sailfish");
        r.tap(Act::Page("more"));
        r.tap(Act::Page("more"));
        assert_eq!(r.app.model.vm("sailfish").unwrap().memory_mb, Some(4608));
        assert!(r.says("4.5 GB"));
    }

    #[test]
    fn a_vm_whose_power_was_cut_says_what_is_lost_until_it_starts_again() {
        let mut r = Run::vm("cut", "sailfish");
        assert!(r.says("so its power was") && r.says("had not saved is lost"), "{:?}", r.texts());
        r.tap(Act::Start("sailfish".into()));
        r.pass(8.0);
        r.edit("sailfish");
        assert!(!r.says("so its power was"), "{:?}", r.texts());
        assert!(Run::vm("cut", "work").says("It hung and was killed."));
    }

    #[test]
    fn the_self_checks_problems_of_a_vm_are_on_its_page_and_open_the_check() {
        let mut r = Run::vm("3", "sailfish");
        assert_eq!(r.asked_for(|o| *o == Op::CheckRun), 1);
        r.pass(3.0);
        assert!(r.says("Needs attention") && r.says("can't start"), "{:?}", r.texts());
        assert_eq!(r.asked_for(|o| *o == Op::CheckRun), 1, "once");
        r.tap(Act::Go(Place::Check));
        r.pass(1.0);
        assert!(r.place() == Some(Place::Check));
        let mut r = Run::vm("3", "ubuntu");
        r.pass(3.0);
        assert!(!r.says("Needs attention"), "{:?}", r.texts());
        // what is missing for installs is on the check's page and in the store, not on a VM's
        let mut r = Run::vm("3", "pixelos");
        r.pass(3.0);
        assert!(r.says("Finding cameras") && !r.says("Python"), "{:?}", r.texts());
    }

    #[test]
    fn the_notice_grows_in_and_the_rows_below_it_stay_where_they_are() {
        let mut r = Run::new("3");
        r.act(Act::Edit("sailfish".into()));
        let (mut last, mut most) = (None::<(f32, f32)>, 0.0f32);
        for _ in 0..240 {
            r.now += 1.0 / 60.0;
            r.frame();
            let s = r.app.sheet.as_ref().unwrap();
            let Some(y) = r.find(&Act::Page("repair")).map(|h| h.rect.y).filter(|_| s.up()) else { continue };
            if let Some((l, h)) = last {
                assert!((y - l).abs() < 2.0 && (s.at.h - h).abs() < 30.0, "{l} {y}, {h} {}", s.at.h);
                most = most.max(s.at.h - h);
            }
            last = Some((y, s.at.h));
        }
        assert!(r.says("Needs attention") && most > 1.0, "it grew while the sheet was up");
    }

    #[test]
    fn a_running_vm_is_measured_while_its_page_is_seen_and_an_open_sheet_rests_behind_its_curves() {
        let still = |r: &mut Run| {
            (0..60).find_map(|_| {
                r.pass(0.0);
                let f = r.frame();
                r.now += 1.0 / 60.0;
                f.scene
            })
        };
        let curves = |s: &mship_liquid::scene::Scene| {
            let at = s.items.iter().position(|i| matches!(i, Item::Still));
            let of = |items: &[Item]| items.iter().filter(|i| matches!(i, Item::Graph(_))).count();
            (at.is_some(), of(&s.items[at.unwrap_or(0)..]))
        };
        let mut r = Run::vm("3", "pixelos");
        r.pass(3.0);
        let (g, seen) = r.app.gauge.clone().expect("it is measured");
        assert!(g.vm.as_deref() == Some("pixelos") && seen && Gauges::calm(&g.cpu, r.now, SLOW).is_some());
        let s = still(&mut r).expect("a number changes");
        assert_eq!(curves(&s), (true, 2));
        // pulled, all of it moves
        let top = r.app.sheet.as_ref().unwrap().at;
        r.app.input(Input::Down(vec2(196.0, top.y + 10.0)), r.now);
        for i in 1..6 {
            r.app.input(Input::Move(vec2(196.0, top.y + 10.0 + 8.0 * i as f32)), r.now);
            r.pass(1.0 / 60.0);
        }
        r.app.input(Input::Move(vec2(196.0, top.y + 60.0)), r.now);
        let s = still(&mut r).unwrap();
        assert_eq!(curves(&s), (false, 2));
        r.app.input(Input::Cancel, r.now);
        r.pass(1.0);
        r.key(Key::Back);
        r.pass(1.0);
        assert!(r.app.gauge.is_none(), "nobody looks");
        r.edit("sailfish");
        r.pass(3.0);
        assert!(r.app.gauge.is_none(), "it doesn't run");
    }

    #[test]
    fn a_damaged_vm_that_runs_can_be_stopped_and_then_removed() {
        let mut r = Run::vm("broken", "work");
        assert!(r.says("Damaged: it runs") && r.says("stop it first") && !r.has(Act::Page("remove")), "{:?}", r.texts());
        r.tap(Act::Stop("work".into()));
        r.pass(0.3);
        assert!(r.says("stopping"));
        r.pass(6.0);
        assert!(r.has(Act::Page("remove")) && !r.has(Act::Stop("work".into())), "{:?}", r.texts());
        // and from its pill
        let mut r = Run::new("broken");
        r.tap(Act::AskStop("work".into()));
        r.pass(1.0);
        r.tap(Act::Stop("work".into()));
        assert_eq!(r.asked_for(|o| matches!(o, Op::VmStop { .. })), 1);
    }

    #[test]
    fn a_size_nobody_knows_leaves_no_line() {
        let mut r = Run::vm("3", "sailfish");
        r.act(Act::Page("remove"));
        let vm = |r: &Run| r.app.model.vm("sailfish").unwrap().clone();
        let mut p = VmPage::new("sailfish");
        (p.asking, p.sizing) = (Some(Asks::Remove), true);
        let v = vm(&r);
        let high = |p: &VmPage, r: &Run| {
            let cx = Cx { model: &r.app.model, theme: &r.app.theme, m: r.app.metrics, now: r.now, dt: 0.0, presses: &[], touch: Default::default() };
            p.question(&cx, &mut Out::default(), &v, Asks::Remove, mship_liquid::geom::rect(0.0, 0.0, 340.0, 0.0))
        };
        let waits = high(&p, &r);
        p.size = Some(3 << 30);
        assert_eq!(high(&p, &r), waits, "the number comes without a jump");
        (p.size, p.sizing) = (None, false);
        assert!(high(&p, &r) < waits - 10.0);
    }

    #[test]
    fn repair_update_and_hardware() {
        let mut r = Run::vm("states", "sailfish");
        r.tap(Act::Page("hardware"));
        r.pass(1.0);
        assert!(r.place() == Some(Place::VmHardware("sailfish".into())) && r.app.sheet.is_none());
        r.input(Input::Key(Key::Back));
        r.pass(1.0);
        assert!(r.place().is_none() && r.app.sheet.is_some(), "its sheet is there again");
        r.tap(Act::Page("repair"));
        assert!(r.says("Repair") && r.says("Your data stays") && r.asked_for(|o| matches!(o, Op::VmRepair { .. })) == 0);
        r.tap(Act::Page("repair-yes"));
        r.pass(0.5);
        assert!(r.says("repairing") && r.says("One moment") && !r.has(Act::Page("remove")));
        r.pass(4.0);
        assert!(r.says("is repaired"));
        assert!(r.says(" to ") || r.says("a newer package of"), "{:?}", r.texts());
        r.tap(Act::Page("update"));
        r.pass(3.0);
        assert!(r.says(" %, "), "{:?}", r.texts());
        assert!(r.says("Updating") && !r.has(Act::Page("update")), "{:?}", r.texts());
    }

    #[test]
    fn every_target_is_large_and_alone_on_every_sheet() {
        let small = Screen { px: (480, 800), top_inset_px: 0 };
        for screen in [Screen { px: (1080, 2160), top_inset_px: 0 }, small] {
            for scene in ["0", "1", "3", "8", "long", "states", "offline", "down"] {
                let mut r = Run::on(scene, screen);
                let ids: Vec<String> = r.app.model.vms.iter().map(|v| v.id.clone()).collect();
                for id in ids {
                    r.edit(&id);
                    let what = format!("{screen:?} {scene} {id}");
                    targets(&r, &what);
                    r.tap(Act::Page("name"));
                    targets(&r, &format!("{what} rename"));
                    r.input(Input::Key(Key::Back));
                    if r.has(Act::Page("remove")) {
                        r.tap(Act::Page("remove"));
                        r.pass(1.0);
                        targets(&r, &format!("{what} remove"));
                    }
                    r.app.act(Act::Outside, r.now);
                    r.pass(1.0);
                }
                r.app.act(Act::Add, r.now);
                r.pass(1.5);
                targets(&r, &format!("{scene} add"));
                r.app.act(Act::Outside, r.now);
                r.pass(1.0);
                r.power();
                targets(&r, &format!("{scene} power"));
            }
        }
    }
}
