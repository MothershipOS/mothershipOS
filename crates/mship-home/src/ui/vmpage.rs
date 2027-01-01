//! A VM's page: its name (which can be changed), what it does now, what can be done with it. Also the few pieces the other
//! sheets' pages share.

use mship_core::api::{Op, VmSize};
use mship_core::pool::{self, GUEST_MIN_MB};
use mship_core::status::Resources;
use mship_core::vmconf::{NAME_MAX, check_name};
use mship_core::vmdata::size_text;
use mship_liquid::anim::Spring;
use mship_liquid::geom::{Color, Rect, rect, vec2};
use mship_liquid::scene::{Face, Ink, Item, Picture};
use serde_json::Value;

use super::Wish;
use super::field::Field;
use super::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, round_button, row, scaled};
use super::layout::{self, Line};
use super::pill;
use super::sheet::Page;
use crate::input::{Input, Key};
use crate::model::{self, State, Vm};

const STEP: u64 = 512;
/// the counters are asked this often (s)
const EVERY: f64 = 2.0;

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
    /// where the three vessels stand
    levels: [Option<Spring>; 3],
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
    /// "Remove?" is what the page shows
    asking: bool,
    size: Option<u64>,
    usage: Usage,
}

/// What the state line is written in: as on the pill.
fn state_color(v: &Vm, cx: &Cx) -> Color {
    let x = &cx.theme.text;
    match &v.state {
        _ if !v.intact => x.error,
        State::Failed(_) => x.error,
        State::Running if !v.troubles.is_empty() => x.warn,
        State::Busy(_) => x.warn,
        State::Off | State::Stopping => x.off,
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
        VmPage { id: id.into(), edit: None, refused: None, renamed: None, limit: None, own: pool::memory_limit(id).is_some(), changed: false, most: pool::vm_size_mb(pool::host_total_mb(), None), asking: false, size: None, usage: Usage::default() }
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
            fx.wish(Wish::Keyboard(false));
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
        let bright = if off && !editing { t.text.off } else { t.text.bright };
        // named as on the pill: there is one name, and it travels
        out.lines("name", &self.id, &moved_down(ls, top), cx.ink(bright));
        out.lines("state", &self.id, &moved_down(state, top + tall_name + 6.0), soft(cx, state_color(v, cx)));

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
            _ if !v.intact => Some("Damaged: it can only be removed."),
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
        if let State::Failed(why) = &v.state {
            let why = if why == model::NO_REASON { "It ended while it started, and didn't say why." } else { why };
            all.push((why.into(), t.text.error));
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

    /// CPU, memory and GPU: three vessels.
    fn tiles(&mut self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let full = self.memory(v).unwrap_or(self.most) as f32;
        let u = &mut self.usage;
        let percent = |p: Option<f32>| p.map_or("–".to_string(), |p| format!("{p:.0}%"));
        let tiles = [
            ("CPU", percent(u.cpu), u.cpu.map_or(0.0, |p| p / 400.0)),
            ("Memory", u.mem.map_or("–".to_string(), |m| format!("{:.1} GB", m / 1024.0)), u.mem.map_or(0.0, |m| m / full)),
            ("GPU", percent(u.gpu), u.gpu.map_or(0.0, |p| p / 100.0)),
        ];
        let (gap, h) = (8.0, 84.0);
        let w = (at.w - 2.0 * gap) / 3.0;
        for (i, (word, value, want)) in tiles.into_iter().enumerate() {
            let r = rect(at.x + i as f32 * (w + gap), at.y, w, h);
            let s = u.levels[i].get_or_insert(Spring::at(0.0));
            let want = want.clamp(0.0, 1.0);
            // not for a hair's width
            if (s.target - want).abs() > 0.01 {
                s.target = want;
            }
            let now = out.spring(cx, s, 0.5, 1.0);
            card(cx, out, r, None);
            let bar = rect(r.x + 12.0, r.bottom() - 20.0, r.w - 24.0, 10.0);
            // a little is still a drop
            level(cx, out, bar, if now > 0.001 { now.max(bar.h / bar.w) } else { 0.0 }, t.text.normal.alpha(0.85));
            let who = format!("{}/{word}", self.id);
            let big = layout::height(&cx.m, Face::Bold, t.text.name_dot);
            centred(cx, out, &format!("tile/{who}"), word, rect(r.x, r.y + 10.0, r.w, 0.0), Face::Small, t.text.small_dot, t.text.dim, 1);
            let top = (r.y + 10.0 + bar.y - big) / 2.0 + 6.0;
            centred(cx, out, &format!("tile-value/{who}"), &value, rect(r.x, top, r.w, 0.0), Face::Bold, t.text.name_dot, t.text.bright, 1);
        }
        h
    }

    /// The limit with its two steps.
    fn memory_card(&self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let mb = self.memory(v);
        let sub = match mb {
            _ if v.running && self.changed => "at next start",
            None => "shares all there is",
            Some(_) if self.own => "set by you",
            Some(_) => "set by its package",
        };
        // two steps at the right, the limit between them
        let plus = rect(at.right() - 8.0 - 48.0, 0.0, 48.0, 48.0);
        let minus = rect(plus.x - 68.0 - 48.0, 0.0, 48.0, 48.0);
        let x = at.x + 46.0;
        let wide = minus.x - 6.0 - x;
        let title = layout::lines(&cx.m, "Memory limit", vec2(x, 0.0), Face::Bold, t.text.body_dot, wide, 1);
        let sub = layout::lines(&cx.m, sub, vec2(x, 0.0), Face::Small, t.text.small_dot, wide, 3);
        let tall: f32 = title.iter().chain(&sub).map(|l| l.size.y).sum::<f32>() + 2.0;
        let h = (tall + 24.0).max(72.0);
        card(cx, out, rect(at.x, at.y, at.w, h), None);
        out.symbol("memory", rect(at.x + 14.0, at.y + h / 2.0 - 11.0, 22.0, 22.0), t.text.normal, 1.0);
        let top = at.y + (h - tall) / 2.0;
        let title_h = title.first().map_or(0.0, |l| l.size.y);
        out.lines("page-memory", &self.id, &moved_down(title, top), cx.ink(t.text.normal));
        out.lines("page-memory-sub", &self.id, &moved_down(sub, top + title_h + 2.0), soft(cx, t.text.dim));
        let y = at.y + (h - 48.0) / 2.0;
        let (minus, plus) = (Rect { y, ..minus }, Rect { y, ..plus });
        stepper(cx, out, minus, false, (mb != Some(GUEST_MIN_MB)).then_some(Act::Page("less")));
        stepper(cx, out, plus, true, mb.map(|_| Act::Page("more")));
        let value = mb.map_or("no limit".to_string(), gigabytes);
        // "no limit" takes two lines
        let between = rect(minus.right() + 1.0, 0.0, plus.x - minus.right() - 2.0, 0.0);
        let n = layout::lines(&cx.m, &value, vec2(0.0, 0.0), Face::Bold, t.text.body_dot, between.w, 2).len() as f32;
        let line = layout::height(&cx.m, Face::Bold, t.text.body_dot);
        let between = Rect { y: at.y + (h - n * line) / 2.0, ..between };
        centred(cx, out, &format!("limit/{}", self.id), &value, between, Face::Bold, t.text.body_dot, t.text.bright, 2);
        h
    }

    fn question(&self, cx: &Cx, out: &mut Out, v: &Vm, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y + 4.0;
        card(cx, out, rect(at.center().x - 32.0, y, 64.0, 64.0), Some(t.text.error.alpha(0.16)));
        out.symbol("remove", rect(at.center().x - 16.0, y + 16.0, 32.0, 32.0), t.text.error, 1.0);
        y += 64.0 + 16.0;
        let title = format!("Remove {}?", self.name(v));
        let inner = |y: f32| rect(at.x + 8.0, y, at.w - 16.0, 0.0);
        y += centred(cx, out, "remove-title", &title, inner(y), Face::Bold, t.text.name_dot, t.text.bright, 6) + 12.0;
        let what = "It is deleted for good, with its apps, files and accounts. This can't be undone.";
        y += centred(cx, out, "remove-what", what, inner(y), Face::Regular, t.text.body_dot, t.text.dim, 5) + 16.0;
        let free = self.size.map_or("…".to_string(), |b| format!("Frees {}", size_text(b)));
        y += centred(cx, out, "remove-free", &free, inner(y), Face::Bold, t.text.body_dot, t.text.normal, 1) + 24.0;
        let w = (at.w - 12.0) / 2.0;
        button(cx, out, rect(at.x, y, w, 56.0), "", "Cancel", Tone::Plain, Act::Page("keep"));
        button(cx, out, rect(at.x + w + 12.0, y, w, 56.0), "remove", "Remove", Tone::Danger, Act::Page("remove-yes"));
        y + 56.0 + 4.0 - at.y
    }

    fn remove_row(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        row(cx, out, at, "remove", "Remove", "deletes it with all its data", cx.theme.text.error, Some(Act::Page("remove")))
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
            u.cpu = Some((v.ticks.saturating_sub(l.ticks) as f64 / dt) as f32);
            u.gpu = Some((100.0 * v.gpu_ns.saturating_sub(l.gpu_ns) as f64 / (dt * 1e9)).min(100.0) as f32);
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
        if self.asking && !is_off(v) {
            self.asking = false;
        }
        if self.asking {
            return self.question(cx, out, v, at);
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
        if measured(v) {
            y += 12.0;
            y += self.tiles(cx, out, v, rect(at.x, y, at.w, 0.0));
        }
        y += 20.0;
        let r = |y: f32| rect(at.x, y, at.w, 0.0);
        if !v.intact {
            y += self.remove_row(cx, out, r(y));
            return y + 4.0 - at.y;
        }

        if let Some(i) = cx.model.installs.iter().find(|i| i.id == self.id) {
            let title = if i.failed { "Retry the update" } else { "Updating…" };
            let act = (i.failed && is_off(v)).then_some(Act::Page("update"));
            let color = if i.failed { t.text.error } else { t.text.bright };
            let sub = match i.progress {
                Some(p) if !i.failed => format!("{} {:.0}%", i.detail, p * 100.0),
                _ => i.detail.clone(),
            };
            y += row(cx, out, r(y), "update", title, &sub, color, act) + 8.0;
        } else if let Some(version) = &v.update {
            let version = if version.is_empty() { "a new version".to_string() } else { format!("version {version}") };
            let (sub, act) = if is_off(v) { (version, Some(Act::Page("update"))) } else { (format!("{version}: stop it first"), None) };
            y += row(cx, out, r(y), "update", "Update", &sub, t.text.bright, act) + 8.0;
        }
        y += row(cx, out, r(y), "hardware", "Hardware", "what of the phone it may use", t.text.normal, Some(Act::Page("hardware"))) + 8.0;
        y += self.memory_card(cx, out, v, r(y));
        if is_off(v) {
            let sub = "makes its disk and files again as its package says; your data stays";
            y += 8.0;
            y += row(cx, out, r(y), "repair", "Repair", sub, t.text.normal, Some(Act::Page("repair")));
            // apart from the rest
            y += 24.0;
            y += self.remove_row(cx, out, r(y));
        }
        y + 4.0 - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let Some(v) = cx.model.vm(&self.id) else { return };
        let id = self.id.clone();
        let vm = || id.clone();
        match a {
            Act::Page("name") => {
                self.edit = Some(Field::new(self.name(v), NAME_MAX));
                self.refused = None;
                fx.wish(Wish::Keyboard(true));
            }
            // the keyboard was put away: back it comes
            Act::Page("field") => fx.wish(Wish::Keyboard(true)),
            Act::Page("cancel") => self.stop_editing(fx),
            Act::Page("save") => self.save(cx, fx),
            Act::Page("hardware") => fx.wish(Wish::Page(format!("vm:{}", self.id))),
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
                fx.tells.push((Op::VmRepair { vm: vm() }, format!("{} is repaired", self.name(v))));
                fx.say(format!("Repairing {}: this can take minutes…", self.name(v)));
            }
            Act::Page("remove") if is_off(v) || !v.intact => {
                self.stop_editing(fx);
                (self.asking, self.size) = (true, None);
                fx.ask(Op::VmSize { vm: vm() }, "size");
            }
            Act::Page("keep") => self.asking = false,
            Act::Page("remove-yes") if self.asking => {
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
        if self.asking {
            self.asking = false;
            return true;
        }
        let editing = self.edit.is_some();
        self.stop_editing(fx);
        editing
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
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
            ("size", Ok(v)) => self.size = serde_json::from_value::<VmSize>(v).ok().map(|s| s.bytes),
            // the store's state is read again: the install shows at once
            ("update", Ok(_)) => fx.ask(Op::StoreStatus, ""),
            ("update", Err(e)) => fx.error(e),
            _ => {}
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !cx.model.vm(&self.id).is_some_and(measured) {
            self.usage = Usage::default();
            return None;
        }
        if cx.now >= self.usage.next {
            self.usage.next = cx.now + EVERY;
            fx.ask(Op::Resources, "resources");
        }
        Some(self.usage.next)
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.stop_editing(fx);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::RefCell;
    use std::os::fd::BorrowedFd;
    use std::rc::Rc;

    use mship_liquid::geom::Vec2;
    use mship_liquid::theme::Theme;

    use super::*;
    use crate::daemon::{Daemon, Incoming, Ticket};
    use crate::sim::Sim;
    use crate::ui::kit::Hit;
    use crate::ui::{App, Screen, Wall};

    pub const NIO: Screen = Screen { px: (1080, 2520), top_inset_px: 60 };

    /// The simulation, and what was asked of it.
    struct Spy(Sim, Rc<RefCell<Vec<Op>>>);

    impl Daemon for Spy {
        fn request(&mut self, op: Op) -> Ticket {
            self.1.borrow_mut().push(op.clone());
            self.0.request(op)
        }
        fn poll(&mut self, now: f64) -> Vec<Incoming> {
            self.0.poll(now)
        }
        fn fd(&self) -> Option<BorrowedFd<'_>> {
            None
        }
        fn due(&self) -> Option<f64> {
            self.0.due()
        }
        fn seen(&mut self, seen: bool) {
            self.0.seen(seen)
        }
    }

    pub struct Run {
        pub app: App,
        pub now: f64,
        screen: Screen,
        asked: Rc<RefCell<Vec<Op>>>,
    }

    impl Run {
        pub fn new(scene: &str, screen: Screen) -> Run {
            let asked = Rc::new(RefCell::new(vec![]));
            let app = App::new(Box::new(Spy(Sim::new(scene), asked.clone())), Theme::default());
            let mut r = Run { app, now: 0.0, screen, asked };
            r.pass(1.0);
            r
        }

        pub fn open(scene: &str, vm: &str) -> Run {
            let mut r = Run::new(scene, NIO);
            r.edit(vm);
            r
        }

        pub fn edit(&mut self, vm: &str) {
            self.app.act(Act::Edit(vm.into()), self.now);
            self.pass(1.5);
        }

        pub fn power(&mut self) {
            self.app.act(Act::PowerMenu, self.now);
            self.pass(1.5);
        }

        fn frame(&mut self) -> crate::ui::Frame {
            let wall = Wall { hour: 12, minute: (self.now / 60.0) as u8 % 60, left_s: 60.0 - self.now % 60.0 };
            self.app.frame(self.screen, self.now, wall)
        }

        pub fn pass(&mut self, s: f64) {
            let end = self.now + s;
            while self.now < end {
                self.now += 1.0 / 60.0;
                self.frame();
            }
        }

        pub fn input(&mut self, i: Input) {
            self.app.input(i, self.now);
            self.pass(0.3);
        }

        pub fn touch_at(&mut self, p: Vec2) {
            self.app.input(Input::Down(p), self.now);
            self.app.input(Input::Up(p), self.now);
            self.pass(0.5);
        }

        fn find(&self, a: &Act) -> Option<&Hit> {
            self.app.hits().iter().rev().find(|h| h.act == *a)
        }

        pub fn has(&self, a: Act) -> bool {
            self.find(&a).is_some()
        }

        /// Tap it, scrolled into view first.
        pub fn tap(&mut self, a: Act) {
            let h = self.find(&a).unwrap_or_else(|| panic!("no {a:?}"));
            let (y, clip) = (h.rect.center().y, h.clip);
            if let (Some(c), Some(s)) = (clip, &mut self.app.sheet) {
                let want = (y - c.y - c.h / 2.0 + s.scroll.pos).clamp(0.0, s.scroll.max);
                s.scroll.wheel(want - s.scroll.pos);
                self.pass(0.05);
            }
            let p = self.find(&a).unwrap().rect.center();
            self.touch_at(p);
        }

        pub fn texts(&mut self) -> Vec<String> {
            let text = |i: &Item| if let Item::Text(t) = i { Some(t.text.clone()) } else { None };
            self.frame().scene.unwrap_or_default().items.iter().filter_map(text).collect()
        }

        pub fn says(&mut self, s: &str) -> bool {
            self.texts().iter().any(|t| t.contains(s))
        }

        pub fn sent(&self) -> Vec<Op> {
            self.asked.borrow().clone()
        }

        fn asked_for(&self, f: impl Fn(&Op) -> bool) -> usize {
            self.asked.borrow().iter().filter(|o| f(o)).count()
        }

        fn name_of(&self, id: &str) -> String {
            self.app.model.vm(id).unwrap().name.clone()
        }

        fn retype(&mut self, text: &str) {
            self.tap(Act::Page("name"));
            for _ in 0..50 {
                self.app.input(Input::Key(Key::Backspace), self.now);
            }
            self.input(Input::Text(text.into()));
        }
    }

    fn renames(r: &Run) -> usize {
        r.asked_for(|o| matches!(o, Op::VmRename { .. }))
    }

    #[test]
    fn a_rename_is_saved_by_the_button_or_enter_and_shown_at_once() {
        for enter in [false, true] {
            let mut r = Run::open("3", "sailfish");
            r.retype("Old phone");
            assert_eq!(r.app.wishes(), [Wish::Keyboard(true)]);
            if enter {
                r.app.input(Input::Key(Key::Enter), r.now);
            } else {
                r.tap(Act::Page("save"));
            }
            r.pass(0.02);
            assert!(r.says("Old phone"));
            r.pass(1.0);
            assert_eq!(r.app.wishes(), [Wish::Keyboard(false)]);
            assert_eq!(r.name_of("sailfish"), "Old phone");
            assert!(!r.has(Act::Page("save")) && r.sent().contains(&Op::VmRename { vm: "sailfish".into(), name: "Old phone".into() }));
        }
    }

    #[test]
    fn back_and_the_cross_leave_the_name_as_it_was() {
        for back in [true, false] {
            let mut r = Run::open("3", "sailfish");
            r.retype("Nope");
            r.app.wishes();
            if back {
                r.input(Input::Key(Key::Back));
            } else {
                r.tap(Act::Page("cancel"));
            }
            assert_eq!(r.app.wishes(), [Wish::Keyboard(false)]);
            assert!(r.app.sheet.as_ref().is_some_and(|s| !s.closing) && r.says("Sailfish OS") && !r.says("Nope"));
            assert_eq!(renames(&r), 0);
        }
    }

    #[test]
    fn an_emptied_name_is_the_packages_again() {
        let mut r = Run::open("3", "sailfish");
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
        let mut r = Run::open("3", "sailfish");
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
        let mut r = Run::open("long", "full");
        r.tap(Act::Page("name"));
        r.tap(Act::Page("save"));
        assert_eq!(renames(&r), 0);
    }

    #[test]
    fn a_closed_sheet_takes_the_keyboard_along() {
        let mut r = Run::open("3", "sailfish");
        r.tap(Act::Page("name"));
        r.app.wishes();
        r.touch_at(vec2(200.0, 30.0));
        assert_eq!(r.app.wishes(), [Wish::Keyboard(false)]);
    }

    #[test]
    fn remove_asks_first_and_only_then_sends() {
        let removes = |r: &Run| r.asked_for(|o| matches!(o, Op::VmRemove { .. }));
        let mut r = Run::open("3", "sailfish");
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

    #[test]
    fn a_running_vm_has_no_remove_and_no_repair() {
        let mut r = Run::open("3", "pixelos");
        assert!(r.has(Act::Sleep("pixelos".into())) && r.has(Act::Stop("pixelos".into())) && r.has(Act::Show("pixelos".into())));
        assert!(!r.has(Act::Page("remove")) && !r.has(Act::Page("repair")) && !r.says("Repair"));
    }

    #[test]
    fn counters_are_asked_only_while_it_runs_and_is_open() {
        let asks = |r: &Run| r.asked_for(|o| *o == Op::Resources);
        let mut r = Run::open("3", "sailfish");
        r.pass(5.0);
        assert_eq!(asks(&r), 0, "it is off");
        let mut r = Run::open("3", "pixelos");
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
        let mut r = Run::open("3", "pixelos");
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
        assert_eq!((stepped(Some(4096), true, 7168), stepped(Some(4096), false, 7168)), (Some(4608), Some(3584)));
        assert_eq!((stepped(Some(GUEST_MIN_MB), false, 7168), stepped(Some(6656), true, 7168)), (Some(GUEST_MIN_MB), None));
        assert_eq!((stepped(None, false, 7168), stepped(None, true, 7168), stepped(Some(3000), true, 7168)), (Some(6656), None, Some(3072)));
        let mut r = Run::open("3", "sailfish");
        r.tap(Act::Page("more"));
        r.tap(Act::Page("more"));
        assert_eq!(r.app.model.vm("sailfish").unwrap().memory_mb, Some(5120));
        assert!(r.says("5 GB"));
    }

    #[test]
    fn repair_update_and_hardware() {
        let mut r = Run::open("states", "sailfish");
        r.tap(Act::Page("hardware"));
        assert_eq!(r.app.wishes(), [Wish::Page("vm:sailfish".into())]);
        r.tap(Act::Page("repair"));
        r.pass(0.5);
        assert!(r.says("repairing") && r.says("One moment") && !r.has(Act::Page("remove")));
        r.pass(4.0);
        assert!(r.says("is repaired"));
        r.tap(Act::Page("update"));
        r.pass(3.0);
        assert!(r.says("Updating") && !r.has(Act::Page("update")), "{:?}", r.texts());
    }

    /// Everything that can be touched on the sheet is large enough and alone.
    fn check(r: &Run, what: &str) {
        let hits = r.app.hits();
        let sheet = hits.iter().position(|h| h.act == Act::Nothing).unwrap_or_else(|| panic!("{what}: no sheet"));
        let room = hits[sheet].rect;
        let own: Vec<&Hit> = hits[sheet + 1..].iter().filter(|h| h.act != Act::Toast).collect();
        assert!(!own.is_empty(), "{what}");
        for (i, a) in own.iter().enumerate() {
            assert!(a.rect.w >= 47.9 && a.rect.h >= 47.9, "{what}: {a:?}");
            assert!(a.rect.x >= room.x && a.rect.right() <= room.right(), "{what}: {a:?}");
            for b in &own[i + 1..] {
                assert!(!a.rect.overlaps(b.rect), "{what}: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn every_target_is_large_and_alone_on_every_sheet() {
        let small = Screen { px: (480, 800), top_inset_px: 0 };
        for screen in [Screen { px: (1080, 2160), top_inset_px: 0 }, small] {
            for scene in ["0", "1", "3", "8", "long", "states", "offline"] {
                let mut r = Run::new(scene, screen);
                let ids: Vec<String> = r.app.model.vms.iter().map(|v| v.id.clone()).collect();
                for id in ids {
                    r.edit(&id);
                    let what = format!("{screen:?} {scene} {id}");
                    check(&r, &what);
                    r.tap(Act::Page("name"));
                    check(&r, &format!("{what} rename"));
                    r.input(Input::Key(Key::Back));
                    if r.has(Act::Page("remove")) {
                        r.tap(Act::Page("remove"));
                        r.pass(1.0);
                        check(&r, &format!("{what} remove"));
                    }
                    r.app.act(Act::Outside, r.now);
                    r.pass(1.0);
                }
                r.app.act(Act::Add, r.now);
                r.pass(1.5);
                check(&r, &format!("{scene} add"));
                r.app.act(Act::Outside, r.now);
                r.pass(1.0);
                r.power();
                check(&r, &format!("{scene} power"));
            }
        }
    }
}
