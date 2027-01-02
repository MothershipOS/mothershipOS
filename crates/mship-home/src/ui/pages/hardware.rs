//! Who uses what of the phone: all of it, by owner (Hardware), or what one VM may have (VmHardware).
//!
//! A group of handles belongs to somebody (`assoc`: "host" or a VM) and is held by somebody right now (`holders`). Both pages
//! move groups with [`Mover`], one after the other: mothershipd does them one by one anyway, and each answer has its group.

use std::collections::BTreeMap;

use mship_core::api::{GroupInfo, HandoverState, Op};
use mship_core::handle::{Lend, Progress, can_lend};
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Item, Picture};
use serde_json::Value;

use super::store::notice;
use crate::model::{self, Vm};
use crate::ui::cards::{GAP, Moves, PAD, Question, Row, SWITCH, Tail, busy, calm, card, heading, para, rows, switch};
use crate::ui::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, scaled};
use crate::ui::layout::{Line, lines};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// Groups by what they are for, in this order; one that isn't here (a newer mothershipd's) is in "Other".
const PARTS: &[(&str, &[&str])] = &[
    ("Screen & buttons", &["display", "buttons"]),
    ("Sound", &["speaker", "earpiece", "headset", "microphone"]),
    ("Network", &["wifi-5g", "wifi-2g", "cellular", "bluetooth", "nfc", "usb", "internet"]),
    ("Camera & location", &["cameras", "location"]),
    ("External display", &["display-ext"]),
    ("Other", &[]),
];

/// The phone is every group but these: another VM can have them beside it.
const NOT_PHONE: &[&str] = &["display-ext", "internet"];

/// (group, symbol, a name short enough for a tile)
const NAMES: &[(&str, &str, &str)] = &[
    ("display", "display", "Screen"),
    ("buttons", "buttons", "Buttons"),
    ("speaker", "speaker", "Speaker"),
    ("earpiece", "earpiece", "Earpiece"),
    ("headset", "headset", "Headset"),
    ("microphone", "mic", "Microphone"),
    ("wifi-2g", "wifi-4", "Wi-Fi 2.4 GHz"),
    ("wifi-5g", "wifi-4", "Wi-Fi 5 GHz"),
    ("cellular", "cellular", "Mobile"),
    ("bluetooth", "bluetooth", "Bluetooth"),
    ("nfc", "nfc", "NFC"),
    ("usb", "usb", "USB"),
    ("internet", "internet", "Internet"),
    ("cameras", "camera", "Cameras"),
    ("location", "pin", "Location"),
    ("display-ext", "monitor", "USB-C screen"),
    ("fingerprint", "fingerprint", "Fingerprint"),
];

fn symbol(group: &str) -> &'static str {
    NAMES.iter().find(|n| n.0 == group).map_or("hardware", |n| n.1)
}

fn short(g: &GroupInfo) -> &str {
    NAMES.iter().find(|n| n.0 == g.name).map_or(&g.label, |n| n.2)
}

/// "a", "a and b", "a, b and c"
fn and(all: &[&str]) -> String {
    match all {
        [] => String::new(),
        [one] => one.to_string(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The groups of a part, in its order.
fn of_part<'a>(groups: &'a [GroupInfo], names: &[&str]) -> Vec<&'a GroupInfo> {
    if names.is_empty() {
        return groups.iter().filter(|g| !PARTS.iter().any(|p| p.1.contains(&g.name.as_str()))).collect();
    }
    names.iter().filter_map(|n| groups.iter().find(|g| g.name == *n)).collect()
}

/// mothershipd's "<label> can't go to <owner>: <why>", only the why, for who doesn't know a vm.json.
fn plain(why: &str) -> String {
    let why = why.split_once(" can't go to ").and_then(|(_, r)| r.split_once(": ")).map_or(why, |x| x.1).trim();
    if why.contains("has no place for it") {
        return "the VM has no place for it".into();
    }
    if let Some((_, r)) = why.split_once("the VM needs ") {
        return format!("the VM is made for another mothershipOS (it needs {r})");
    }
    why.trim_end_matches('.').into()
}

fn person<'a>(cx: &'a Cx, owner: &'a str) -> &'a str {
    if owner == "host" { "mothershipOS" } else { cx.model.vm(owner).map_or(owner, |v| &v.name) }
}

/// Who has it right now: a VM, or None.
fn holder<'a>(h: &'a HandoverState, group: &str) -> Option<&'a str> {
    h.holders.get(group).and_then(|o| o.rsplit('/').next()).filter(|o| *o != "host")
}

/// Does giving it away cut who works on the phone over Wi-Fi? While a VM uses a band, mship-wifi keeps the phone's own Wi-Fi
/// disconnected. (The shared internet leaves it alone.)
fn cuts(cx: &Cx, group: &str) -> bool {
    group.starts_with("wifi-") && cx.model.host.as_ref().is_none_or(|h| h.wifi.state == "connected" && h.ssh.enabled && h.ssh.listen == "all")
}

fn cut(vm: &str) -> String {
    format!("SSH is reachable over this Wi-Fi and stops once {vm} uses it. The USB cable still works.")
}

// ------------------------------------------------ moving

/// The App's list of work for hardware: it goes on when the page is left.
const LINE: &str = "hardware";
/// mothershipd's news may come a moment after its answer.
const LATE_S: f64 = 2.0;

/// What these pages sent, and what came of it.
#[derive(Default)]
struct Mover {
    /// sent: to whom
    sent: BTreeMap<String, String>,
    /// answered, until `handover` says it too, or that time has come
    late: BTreeMap<String, (String, f64)>,
    /// what was refused, and why: until it is tried again
    refused: BTreeMap<String, String>,
}

/// The groups on their way: (group, to whom), the first is with mothershipd.
fn way<'a>(cx: &'a Cx) -> impl Iterator<Item = (&'a str, &'a str)> {
    cx.model.work.iter().filter(|w| w.line == LINE).filter_map(|w| match &w.op {
        Op::HandoverAssign { item, owner } => Some((item.as_str(), owner.as_str())),
        _ => None,
    })
}

/// "3 of 14"
fn count(cx: &Cx) -> String {
    let (done, all) = cx.model.worked(LINE);
    format!("{} of {}", (done + 1).min(all), all)
}

impl Mover {
    fn send(&mut self, group: &str, to: &str, fx: &mut Fx) {
        self.refused.remove(group);
        self.late.remove(group);
        self.sent.insert(group.into(), to.into());
        fx.work(LINE, group, Op::HandoverAssign { item: group.into(), owner: to.into() });
    }

    /// True: it is shown here.
    fn worked(&mut self, cx: &Cx, line: &str, group: &str, r: &Result<Value, String>) -> bool {
        if line != LINE {
            return false;
        }
        let to = self.sent.remove(group);
        match r {
            Ok(_) => {
                self.late.extend(to.map(|to| (group.to_string(), (to, cx.now + LATE_S))));
            }
            Err(e) => {
                self.refused.insert(group.into(), e.clone());
            }
        }
        true
    }

    fn tick(&mut self, cx: &Cx) -> Option<f64> {
        let assoc = cx.model.handover.as_ref().map(|h| &h.assoc);
        self.late.retain(|g, (to, t)| cx.now < *t && assoc.is_some_and(|a| a.get(g).map_or("host", String::as_str) != to));
        self.late.values().map(|l| l.1).reduce(f64::min)
    }

    /// Whose it is, or will be.
    fn owner<'a>(&'a self, cx: &'a Cx, h: &'a HandoverState, group: &str) -> &'a str {
        let asked = way(cx).find(|w| w.0 == group).map(|w| w.1);
        asked.or(self.late.get(group).map(|l| l.0.as_str())).or(h.assoc.get(group).map(String::as_str)).unwrap_or("host")
    }
}

fn moving(cx: &Cx, group: &str) -> bool {
    cx.model.waits(LINE, group)
}

// ------------------------------------------------ pieces

fn down(ls: Vec<Line>, y: f32) -> Vec<Line> {
    ls.into_iter().map(|l| Line { pos: l.pos + vec2(0.0, y), ..l }).collect()
}

fn tall(ls: &[Line]) -> f32 {
    ls.iter().map(|l| l.size.y).sum()
}

fn picture(out: &mut Out, v: &Vm, r: Rect) {
    if let Some(image) = &v.image {
        out.items.push(Item::Picture(Picture { image: image.clone(), rect: r, opacity: 1.0, saturation: 1.0, tint: None }));
    }
}

/// A list the page can't do without, or what is said instead. Returns that height.
fn waiting(cx: &Cx, out: &mut Out, at: Rect) -> f32 {
    if !cx.model.connected {
        return notice(cx, out, at, "mothershipOS's service doesn't answer", "Nothing can be moved until it does.", Tail::None, true);
    }
    if cx.model.handles.is_none() || cx.model.handover.is_none() {
        return notice(cx, out, at, "One moment…", "", Tail::Busy, false);
    }
    0.0
}

/// What every VM has anyway, and what this phone doesn't have.
fn rest(cx: &Cx, out: &mut Out, at: Rect, groups: &[GroupInfo], leave: impl Fn(&str) -> bool) -> f32 {
    let t = &cx.theme.text;
    let Some(l) = &cx.model.handles else { return 0.0 };
    let mut y = at.y;
    // no glass below these: in the dim colour they were hard to read where the background is light
    let text = |y: f32| rect(at.x + 6.0, y, at.w - 12.0, 0.0);
    let shared: Vec<&str> = l.handles.iter().map(|i| &i.handle).filter(|h| h.lend == Lend::EveryVm && h.present).map(|h| h.label.as_str()).collect();
    if !shared.is_empty() {
        y += heading(cx, out, Rect { y, ..at }, "Shared by all VMs");
        y += para(cx, out, text(y), "shared", &format!("{}.", and(&shared)), t.normal, 6) + GAP;
    }
    let gone: Vec<&GroupInfo> = groups.iter().filter(|g| !g.present && !leave(&g.name)).collect();
    if !gone.is_empty() {
        y += heading(cx, out, Rect { y, ..at }, "Not there");
        for g in gone {
            let why = l.handles.iter().map(|i| &i.handle).filter(|h| h.group.as_deref() == Some(&g.name)).find_map(|h| h.why.as_deref());
            y += para(cx, out, text(y), &format!("gone/{}", g.name), &format!("{}: {}.", short(g), why.unwrap_or("not there now").trim_end_matches('.')), t.normal, 3) + 4.0;
        }
        y += GAP - 4.0;
    }
    y - at.y
}

// ------------------------------------------------ all of it

const EVERYTHING: Act = Act::Page("everything");

#[derive(Default)]
pub struct Hardware {
    mover: Mover,
}

impl Hardware {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Hardware {
        Hardware::default()
    }

    /// An owner and what it has: what is lent to it right now is bright.
    fn owner(&self, cx: &Cx, out: &mut Out, at: Rect, v: Option<&Vm>, has: &[&GroupInfo], h: &HandoverState) -> f32 {
        let t = cx.theme;
        let act = v.map(|v| Act::Go(Place::VmHardware(v.id.clone())));
        let who = v.map_or("host", |v| v.id.as_str());
        let place = out.hits.len();
        let tall = card(cx, out, at, |out, at| {
            let x = if let Some(v) = v {
                picture(out, v, rect(at.x, at.y + 12.0, 52.0, 52.0));
                at.x + 66.0
            } else {
                out.symbol("phone", rect(at.x + 12.0, at.y + 24.0, 28.0, 28.0), t.text.normal, 1.0);
                at.x + 66.0
            };
            let wide = at.right() - x - 26.0;
            let name = lines(&cx.m, person(cx, who), vec2(x, 0.0), Face::Bold, t.text.name_dot, wide, 2);
            let now = has.iter().filter(|g| holder(h, &g.name) == Some(who)).count();
            let text = match v {
                None => "what no VM has".to_string(),
                Some(v) if !v.running => "gets this when it runs".into(),
                Some(_) if now == has.len() => "uses all of it now".into(),
                Some(_) => format!("uses {now} of {} now", has.len()),
            };
            let sub = lines(&cx.m, &text, vec2(x, 0.0), Face::Small, t.text.small_dot, wide, 2);
            let high = tall(&name) + 3.0 + tall(&sub);
            let (y, head) = (at.y + 38.0 - high.min(76.0) / 2.0, high.max(52.0) + 24.0);
            let below = y + tall(&name) + 3.0;
            out.lines("owner", who, &down(name, y), cx.ink(t.text.bright));
            out.lines("owner-sub", who, &down(sub, below), calm(t.text.dim));
            if v.is_some() {
                out.symbol("go", rect(at.right() - 16.0, at.y + 30.0, 16.0, 16.0), t.text.dim, 0.9);
            }
            // drops with a symbol and a word, as many in a line as fit
            let (mut px, mut py) = (at.x, at.y + head);
            for g in has {
                let l = Line::new(&cx.m, short(g), Vec2::default(), Face::Small, t.text.small_dot);
                let w = l.size.x + 46.0;
                if px > at.x && px + w > at.right() {
                    (px, py) = (at.x, py + 40.0);
                }
                let on = v.is_none() || holder(h, &g.name) == Some(who);
                let r = rect(px, py, w, 32.0);
                out.solid(r, 16.0, if on { t.text.normal.alpha(0.16) } else { t.text.off.alpha(0.10) });
                let color = if on { t.text.bright } else { t.text.off };
                out.symbol(symbol(&g.name), rect(px + 10.0, r.center().y - 9.0, 18.0, 18.0), color, 1.0);
                out.line("chip", &g.name, &Line { pos: vec2(px + 34.0, r.center().y - l.size.y / 2.0), ..l }, calm(color));
                px += w + 8.0;
            }
            head + if has.is_empty() { 0.0 } else { py - at.y - head + 32.0 + 8.0 }
        });
        if let Some(a) = act {
            out.hit(Rect { h: tall, ..at }, false, a);
            debug_assert!(out.hits.len() > place);
        }
        tall + GAP
    }
}

impl Page for Hardware {
    fn title(&self, _cx: &Cx) -> String {
        "Hardware".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y;
        y += waiting(cx, out, at);
        let (Some(l), Some(h)) = (&cx.model.handles, &cx.model.handover) else { return y - at.y };
        let has = |who: &str| PARTS.iter().flat_map(|p| of_part(&l.groups, p.1)).filter(|g| h.assoc.get(&g.name).map_or("host", String::as_str) == who).collect::<Vec<_>>();
        let (some, none): (Vec<_>, Vec<_>) = cx.model.vms.iter().filter(|v| v.intact).map(|v| (v, has(&v.id))).partition(|x| !x.1.is_empty());
        for (v, has) in &some {
            y += self.owner(cx, out, Rect { y, ..at }, Some(v), has, h);
        }
        // what isn't there is told below
        let own: Vec<_> = has("host").into_iter().filter(|g| g.present).collect();
        if !own.is_empty() {
            y += self.owner(cx, out, Rect { y, ..at }, None, &own, h);
        }
        let acts: Vec<Act> = none.iter().map(|(v, _)| Act::Go(Place::VmHardware(v.id.clone()))).collect();
        let others: Vec<(&str, Row)> = none.iter().zip(&acts).map(|((v, _), a)| (v.id.as_str(), Row { title: &v.name, calm: true, tail: Tail::Go, act: Some(a), ..Row::default() })).collect();
        y += rows(cx, out, Rect { y, ..at }, "Without hardware", &others);
        if let Some(first) = way(cx).next() {
            let text = format!("{}, {}", if first.1 == "host" { "Taking it back" } else { "Giving it" }, count(cx));
            out.line("moving", "", &Line::new(&cx.m, &text, vec2(at.x + 6.0, y + 16.0), Face::Regular, t.text.body_dot), cx.ink(t.text.normal));
            busy(cx, out, vec2(at.right() - 20.0, y + 26.0));
            y += 52.0 + GAP;
        } else if !some.is_empty() && cx.model.connected {
            button(cx, out, rect(at.x, y, at.w, 52.0), "undo", "Take everything back", Tone::Danger, EVERYTHING);
            y += 52.0 + GAP;
        }
        for (g, why) in &self.mover.refused {
            let name = l.groups.iter().find(|i| i.name == *g).map_or(g.as_str(), short);
            y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), &format!("refused/{g}"), &format!("{name} stays: {}.", plain(why)), t.text.error, 4) + GAP;
        }
        y += rest(cx, out, Rect { y, ..at }, &l.groups, |_| false);
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let Some(h) = &cx.model.handover else { return };
        let lent: Vec<(&String, &String)> = h.assoc.iter().filter(|(_, o)| *o != "host").collect();
        match a {
            a if *a == EVERYTHING && !lent.is_empty() => {
                let who: Vec<&str> = cx.model.vms.iter().filter(|v| lent.iter().any(|l| *l.1 == v.id)).map(|v| v.name.as_str()).collect();
                let loses = if who.len() == 1 { "loses" } else { "lose" };
                fx.sheet(Question {
                    symbol: "undo",
                    title: "Take everything back?".into(),
                    text: format!("{} {loses} all hardware at once, also what is in use. You can give it again.", and(&who)),
                    verb: "Take back",
                    tone: Tone::Danger,
                    act: Act::Page("everything-yes"),
                });
            }
            Act::Page("everything-yes") => lent.iter().for_each(|(g, _)| self.mover.send(g, "host", fx)),
            _ => {}
        }
    }

    fn worked(&mut self, cx: &Cx, line: &str, key: &str, r: &Result<Value, String>, _fx: &mut Fx) -> bool {
        self.mover.worked(cx, line, key, r)
    }

    fn tick(&mut self, cx: &Cx, _fx: &mut Fx) -> Option<f64> {
        self.mover.tick(cx)
    }
}

// ------------------------------------------------ one VM's

const PHONE: Act = Act::Page("phone");

fn tile_act(group: &str) -> Act {
    Act::Of("tile", group.into())
}

/// How a group is, for this VM.
struct Look {
    /// 0: not its, 0.6: its, but not now, 1: it has it
    lit: f32,
    /// a few words on the tile
    sub: String,
    color: Color,
    /// more than fits there, below the tiles
    note: Option<(String, Color)>,
    dead: bool,
}

pub struct VmHardware {
    id: String,
    mover: Mover,
    /// the tile that was touched last, and when
    touched: Option<(String, f64)>,
    moves: Moves,
    /// what is known of this VM on this phone
    tested: String,
}

/// how long after one tile the others take a quick tap, s
const QUICK_S: f64 = 2.0;
/// between tiles
const APART: f32 = 10.0;
const TILE: f32 = 64.0;

impl VmHardware {
    pub fn new(id: &str) -> VmHardware {
        // "..., doesn't work: wifi-2g, usb"
        let label = mship_core::check::vm_label(id);
        let name = |g: &str| NAMES.iter().find(|n| n.0 == g).map_or(g, |n| n.2).to_string();
        let tested = match label.split_once(": ") {
            Some((a, b)) => format!("{a}: {}", b.split(", ").map(name).collect::<Vec<_>>().join(", ")),
            None => label,
        };
        VmHardware { id: id.into(), mover: Mover::default(), touched: None, moves: Moves::default(), tested }
    }

    /// Why this VM can't have it, as far as its vm.json is known.
    fn no(&self, cx: &Cx, v: &Vm, g: &GroupInfo) -> Option<String> {
        if v.conf.is_null() {
            return (!g.present).then(|| "not there".into());
        }
        can_lend(g, cx.model.handles.iter().flat_map(|l| &l.handles).map(|i| &i.handle), &v.conf).err()
    }

    /// What makes it the phone.
    fn all<'a>(&self, cx: &'a Cx, v: &Vm) -> Vec<&'a GroupInfo> {
        let groups = cx.model.handles.iter().flat_map(|l| &l.groups);
        groups.filter(|g| !NOT_PHONE.contains(&g.name.as_str()) && self.no(cx, v, g).is_none()).collect()
    }

    /// Groups are on their way to this VM, or back from it: the switch's way. Also when the page is opened again. `full`: with
    /// them it has all.
    fn phone(&self, cx: &Cx, h: &HandoverState, full: bool) -> Option<bool> {
        let (_, to) = way(cx).next().filter(|_| full || cx.model.worked(LINE).1 > 1)?;
        let mine = |g: &str| h.assoc.get(g).is_some_and(|o| *o == self.id);
        if to == self.id { Some(true) } else { way(cx).any(|(g, to)| to == "host" && mine(g)).then_some(false) }
    }

    fn look(&self, cx: &Cx, v: &Vm, g: &GroupInfo, h: &HandoverState) -> Look {
        let t = &cx.theme.text;
        let owner = self.mover.owner(cx, h, &g.name);
        let mine = owner == self.id;
        let mut l = Look { lit: if mine { 1.0 } else { 0.0 }, sub: String::new(), color: if mine { t.dim } else { t.off }, note: None, dead: !cx.model.connected };
        if moving(cx, &g.name) {
            (l.sub, l.lit) = (if mine { "on its way…" } else { "taken back…" }.into(), l.lit * 0.6);
            return l;
        }
        if let Some(why) = self.mover.refused.get(&g.name) {
            (l.sub, l.color, l.note) = ("refused".into(), t.error, Some((format!("{} wasn't moved: {}.", short(g), plain(why)), t.error)));
            return l;
        }
        if !mine {
            let now = holder(h, &g.name).filter(|n| *n != self.id);
            l.sub = now.map_or_else(|| person(cx, owner).to_string(), |n| format!("{} uses it", person(cx, n)));
            return l;
        }
        // mothershipd may still talk of who had it before
        let Some(s) = h.states.get(&g.name).filter(|s| s.vm == self.id) else {
            l.lit = if v.running { 1.0 } else { 0.6 };
            return l;
        };
        let why = plain(&s.report.why);
        let note = |color| (!why.is_empty()).then(|| (format!("{}: {why}.", short(g)), color));
        match s.report.state {
            _ if s.trouble => (l.sub, l.color, l.note) = ("stopped working".into(), t.error, note(t.error)),
            Progress::Refused => (l.sub, l.color, l.lit, l.note) = ("refused".into(), t.error, 0.3, note(t.error)),
            // one that is off gets none of it: said once, above
            Progress::Assigned if !v.running => l.lit = 0.6,
            Progress::Assigned if g.lend == Lend::WhileShown => (l.sub, l.lit) = ("while it is shown".into(), 0.6),
            Progress::Assigned => (l.sub, l.color, l.lit, l.note) = ("not yet".into(), t.warn, 0.6, note(t.dim)),
            Progress::Lent => (l.sub, l.color, l.lit, l.note) = ("waits for it".into(), t.warn, 0.6, note(t.dim)),
            Progress::Unchecked | Progress::Ready | Progress::Working => {}
        }
        l
    }

    fn head(&mut self, cx: &Cx, out: &mut Out, at: Rect, v: &Vm, h: &HandoverState) -> f32 {
        let t = cx.theme;
        let all = self.all(cx, v);
        let has = all.iter().filter(|g| self.mover.owner(cx, h, &g.name) == self.id).count();
        let phone = self.phone(cx, h, has == all.len());
        let on = phone.unwrap_or(!all.is_empty() && has == all.len());
        let dead = all.is_empty() || !cx.model.connected;
        let text = match phone {
            Some(_) => format!("{} {}…", if on { "gets it," } else { "gives it back," }, count(cx)),
            None if all.is_empty() => "it can't use any of the hardware".into(),
            None if on => "it has all it can use".into(),
            None if has == 0 => "gives it all it can use".into(),
            None => format!("it has {has} of {}", all.len()),
        };
        let k = self.moves.flag(cx, out, "phone", on);
        card(cx, out, at, |out, at| {
            let (x, wide) = (at.x + 66.0, at.w - 66.0 - SWITCH.x - 14.0);
            picture(out, v, rect(at.x, at.y + 12.0, 52.0, 52.0));
            let name = lines(&cx.m, "Is the phone", vec2(x, 0.0), Face::Bold, t.text.name_dot, wide, 1);
            let sub = lines(&cx.m, &text, vec2(x, 0.0), Face::Small, t.text.small_dot, wide, 2);
            let y = at.y + 38.0 - (tall(&name) + 3.0 + tall(&sub)) / 2.0;
            let below = y + tall(&name) + 3.0;
            out.lines("phone", "title", &down(name, y), cx.ink(if dead { t.text.off } else { t.text.bright }));
            out.lines("phone", "sub", &down(sub, below), calm(t.text.dim));
            switch(cx, out, vec2(at.right() - SWITCH.x, at.y + 38.0 - SWITCH.y / 2.0), k, dead);
            if !dead {
                out.sure(&PHONE);
                out.hit(rect(at.x - PAD, at.y - 4.0, at.w + 2.0 * PAD, 84.0), false, PHONE);
            }
            76.0
        }) + GAP
    }

    fn tile(&mut self, cx: &Cx, out: &mut Out, r: Rect, g: &GroupInfo, l: &Look) {
        let t = cx.theme;
        let act = tile_act(&g.name);
        let lit = self.moves.to(cx, out, &g.name, l.lit);
        if !l.dead {
            // who goes from tile to tile may be quick; any other fast tap was for what was here before
            if !self.touched.as_ref().is_some_and(|(of, t)| *of != g.name && cx.now - t < QUICK_S) {
                out.sure(&act);
            }
            out.hit(r, false, act.clone());
        }
        if !out.sees(r) {
            return;
        }
        let drop = scaled(r, cx.give(&act));
        out.glass(drop, 24.0, CLEAR, t.glass.off.mix(t.glass.on, lit), cx.press(&act));
        let ink = t.text.off.mix(t.text.bright, lit);
        out.symbol(symbol(&g.name), rect(r.x + 14.0, r.center().y - 12.0, 24.0, 24.0), ink, 1.0);
        let moves = moving(cx, &g.name);
        let (x, wide) = (r.x + 48.0, r.w - 48.0 - if moves { 40.0 } else { 10.0 });
        let name = lines(&cx.m, short(g), vec2(x, 0.0), Face::Bold, t.text.body_dot, wide, 1);
        let sub = if l.sub.is_empty() { vec![] } else { lines(&cx.m, &l.sub, vec2(x, 0.0), Face::Small, t.text.small_dot, wide, 1) };
        let y = r.center().y - (tall(&name) + tall(&sub)) / 2.0;
        let below = y + tall(&name) + 1.0;
        out.lines("group", &g.name, &down(name, y), if l.lit > 0.0 { cx.ink(ink) } else { calm(ink) });
        out.lines("group-sub", &g.name, &down(sub, below), calm(l.color));
        if moves {
            busy(cx, out, vec2(r.right() - 24.0, r.center().y));
        }
    }
}

impl Page for VmHardware {
    fn title(&self, cx: &Cx) -> String {
        cx.model.vm(&self.id).map_or("Hardware".into(), |v| v.name.clone())
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = &cx.theme.text;
        let text = |y: f32| rect(at.x + 6.0, y, at.w - 12.0, 0.0);
        let mut y = at.y;
        y += waiting(cx, out, at);
        let (Some(v), Some(l), Some(h)) = (cx.model.vm(&self.id), &cx.model.handles, &cx.model.handover) else { return y - at.y };
        y += self.head(cx, out, Rect { y, ..at }, v, h);
        if !v.running {
            y += para(cx, out, text(y), "off", &format!("{} is off: it gets what is its own when it runs.", v.name), t.dim, 3) + GAP;
        }
        // what it can't have, and why: below
        let mut never: Vec<(&GroupInfo, String)> = vec![];
        for (title, names) in PARTS {
            let mut of = of_part(&l.groups, names);
            // what it has all the same can be taken back
            of.retain(|g| match self.no(cx, v, g) {
                Some(why) if self.mover.owner(cx, h, &g.name) != self.id && !self.mover.refused.contains_key(&g.name) => {
                    if g.present {
                        never.push((g, why));
                    }
                    false
                }
                _ => true,
            });
            if of.is_empty() {
                continue;
            }
            y += heading(cx, out, Rect { y, ..at }, title);
            let w = (at.w - APART) / 2.0;
            let mut notes = vec![];
            for (i, g) in of.iter().enumerate() {
                let wide = if i == of.len() - 1 && i % 2 == 0 { at.w } else { w };
                let look = self.look(cx, v, g, h);
                self.tile(cx, out, rect(at.x + (w + APART) * (i % 2) as f32, y + (TILE + APART) * (i / 2) as f32, wide, TILE), g, &look);
                notes.extend(look.note.map(|n| (g.name.as_str(), n)));
                // what a user should know of what it has
                let wakes = l.handles.iter().map(|i| &i.handle).filter(|x| x.group.as_deref() == Some(&g.name)).filter_map(|x| x.wake.as_ref());
                if let Some(w) = wakes.into_iter().find(|w| !w.works).filter(|_| look.lit > 0.0) {
                    notes.push((g.name.as_str(), (format!("{} can't wake the sleeping phone: {}.", short(g), w.why.trim_end_matches('.')), t.dim)));
                }
            }
            y += (TILE + APART) * of.len().div_ceil(2) as f32;
            for (i, (g, (note, color))) in notes.iter().enumerate() {
                y += para(cx, out, text(y), &format!("note/{g}/{i}"), note, *color, 4) + 4.0;
            }
            y += if notes.is_empty() { 6.0 } else { GAP };
        }
        if !never.is_empty() {
            y += heading(cx, out, Rect { y, ..at }, &format!("Not for {}", v.name));
            let (plainly, other): (Vec<_>, Vec<_>) = never.iter().partition(|n| n.1.contains("has no place for it"));
            if !plainly.is_empty() {
                let names: Vec<&str> = plainly.iter().map(|n| short(n.0)).collect();
                y += para(cx, out, text(y), "never", &format!("It has no driver for {}.", and(&names)), t.dim, 6) + 4.0;
            }
            for (g, why) in other {
                y += para(cx, out, text(y), &format!("never/{}", g.name), &format!("{}: {}.", short(g), plain(why)), t.dim, 4) + 4.0;
            }
            y += GAP - 4.0;
        }
        y += rest(cx, out, Rect { y, ..at }, &l.groups, |g| self.mover.owner(cx, h, g) == self.id);
        let mut how = "A VM has its devices while it runs, and the screen while it is shown.".to_string();
        if let Some(w) = model::way_back() {
            how += &format!(" {w}");
        }
        y += heading(cx, out, Rect { y, ..at }, "Good to know");
        y += para(cx, out, text(y), "how", &how, t.dim, 5) + 6.0;
        y += para(cx, out, text(y), "tested", &format!("With this VM: {}.", self.tested), t.dim, 5) + 4.0;
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let (Some(v), Some(l), Some(h)) = (cx.model.vm(&self.id), &cx.model.handles, &cx.model.handover) else { return };
        let used = |g: &str| holder(h, g).filter(|o| *o != self.id);
        match a {
            Act::Of("tile", g) => {
                let Some(group) = l.groups.iter().find(|i| i.name == *g).filter(|_| !moving(cx, g)) else { return };
                let mine = self.mover.owner(cx, h, g) == self.id;
                match used(g) {
                    Some(o) if !mine => fx.sheet(Question {
                        symbol: symbol(g),
                        title: format!("Take it from {}?", person(cx, o)),
                        text: {
                            let text = format!("{}: {} is using it right now and loses it at once.", short(group), person(cx, o));
                            if cuts(cx, g) { format!("{text} {}", cut(&v.name)) } else { text }
                        },
                        verb: "Take it",
                        tone: Tone::Main,
                        act: Act::Of("take", g.clone()),
                    }),
                    // it is in the middle of using it
                    _ if mine && v.running && holder(h, g) == Some(&self.id) => fx.sheet(Question {
                        symbol: symbol(g),
                        title: format!("Take it from {}?", v.name),
                        text: format!("{}: {} is using it right now and loses it at once.", short(group), v.name),
                        verb: "Take it",
                        tone: Tone::Main,
                        act: Act::Of("back", g.clone()),
                    }),
                    _ if !mine && cuts(cx, g) => fx.sheet(Question {
                        symbol: symbol(g),
                        title: format!("Give {} to {}?", short(group), v.name),
                        text: cut(&v.name),
                        verb: "Give it",
                        tone: Tone::Main,
                        act: Act::Of("take", g.clone()),
                    }),
                    _ => {
                        self.touched = Some((g.clone(), cx.now));
                        self.mover.send(g, if mine { "host" } else { &self.id }, fx);
                    }
                }
            }
            Act::Of("take", g) => self.mover.send(g, &self.id, fx),
            Act::Of("back", g) => self.mover.send(g, "host", fx),
            a if *a == PHONE || *a == Act::Page("phone-yes") || *a == Act::Page("phone-back") => {
                if self.phone(cx, h, false).is_some() {
                    return;
                }
                let all = self.all(cx, v);
                let missing: Vec<&GroupInfo> = all.iter().filter(|g| self.mover.owner(cx, h, &g.name) != self.id).copied().collect();
                if *a == Act::Page("phone-back") || (*a == PHONE && missing.is_empty()) {
                    // only what the switch gives: the external display and the internet stay
                    let back: Vec<&String> = h.assoc.iter().filter(|(g, o)| **o == self.id && !NOT_PHONE.contains(&g.as_str())).map(|x| x.0).collect();
                    if *a == PHONE && v.running && back.iter().any(|g| holder(h, g) == Some(&self.id)) {
                        return fx.sheet(Question {
                            symbol: "phone",
                            title: format!("Take the phone from {}?", v.name),
                            text: format!("{} is running and loses its screen, its sound and everything else of the phone at once.", v.name),
                            verb: "Take back",
                            tone: Tone::Danger,
                            act: Act::Page("phone-back"),
                        });
                    }
                    back.into_iter().for_each(|g| self.mover.send(g, "host", fx));
                    return;
                }
                let taken: Vec<&&GroupInfo> = missing.iter().filter(|g| used(&g.name).is_some()).collect();
                let cuts = missing.iter().any(|g| cuts(cx, &g.name));
                if *a == PHONE && (cuts || !taken.is_empty()) {
                    let mut who: Vec<&str> = taken.iter().filter_map(|g| used(&g.name)).map(|o| person(cx, o)).collect();
                    who.sort();
                    who.dedup();
                    let what: Vec<&str> = taken.iter().map(|g| short(g)).collect();
                    let (uses, loses) = if who.len() == 1 { ("is using", "loses") } else { ("are using", "lose") };
                    return fx.sheet(Question {
                        symbol: "phone",
                        title: format!("Make {} the phone?", v.name),
                        text: {
                            let text = if who.is_empty() { String::new() } else { format!("{} {uses} {} right now and {loses} that at once. ", and(&who), and(&what)) };
                            if cuts { text + &cut(&v.name) } else { text.trim_end().into() }
                        },
                        verb: "Give it all",
                        tone: Tone::Main,
                        act: Act::Page("phone-yes"),
                    });
                }
                missing.into_iter().for_each(|g| self.mover.send(&g.name, &self.id, fx));
            }
            _ => {}
        }
    }

    fn worked(&mut self, cx: &Cx, line: &str, key: &str, r: &Result<Value, String>, _fx: &mut Fx) -> bool {
        self.mover.worked(cx, line, key, r)
    }

    fn tick(&mut self, cx: &Cx, _fx: &mut Fx) -> Option<f64> {
        self.mover.tick(cx)
    }
}

pub fn shots() -> Vec<Shot> {
    let sim = |s: &str| crate::sim::Sim::new(s);
    let vm = |name, id: &str, scene: &str| Shot::new(name, Place::VmHardware(id.into())).sim(sim(scene));
    vec![
        Shot::new("page-hardware", Place::Hardware),
        Shot::new("page-hardware-many", Place::Hardware).sim(sim("8")),
        Shot::new("page-hardware-bare", Place::Hardware).sim(sim("bare")),
        Shot::new("page-hardware-back", Place::Hardware).then(1.6, Do::Act(EVERYTHING)),
        vm("page-vm-hardware", "pixelos", "3"),
        vm("page-vm-hardware-ubuntu", "ubuntu", "3"),
        vm("page-vm-hardware-sailfish", "sailfish", "3"),
        vm("page-vm-hardware-bare", "pixelos", "bare"),
        vm("page-vm-hardware-trouble", "pixelos", "states"),
        vm("page-vm-hardware-refused", "pixelos", "errors").then(1.6, Do::Act(tile_act("bluetooth"))),
        vm("page-vm-hardware-take", "sailfish", "3").then(1.6, Do::Act(tile_act("speaker"))),
        vm("page-vm-hardware-back", "pixelos", "3").then(1.6, Do::Act(tile_act("speaker"))),
        vm("page-vm-hardware-phone", "sailfish", "3").then(1.6, Do::Act(PHONE)),
        vm("page-vm-hardware-slow", "pixelos", "slow").then(1.6, Do::Act(PHONE)).end(3.0),
        vm("page-vm-hardware-down", "pixelos", "down"),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ui::tests::{Run, targets};

    fn vm(scene: &str, id: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::VmHardware(id.into()));
        r
    }

    fn overview(scene: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::Hardware);
        r
    }

    /// What was asked for: (group, to whom).
    fn moved(r: &Run) -> Vec<(String, String)> {
        r.sent().into_iter().filter_map(|o| if let Op::HandoverAssign { item, owner } = o { Some((item, owner)) } else { None }).collect()
    }

    fn of(r: &Run, id: &str) -> Vec<String> {
        r.app.model.handover.as_ref().unwrap().assoc.iter().filter(|(_, o)| *o == id).map(|x| x.0.clone()).collect()
    }

    #[test]
    fn a_tap_gives_what_nobody_uses_and_takes_it_back() {
        let mut r = vm("3", "pixelos");
        r.tap(tile_act("bluetooth"));
        assert!(!r.sheet(), "nobody uses it: no question");
        r.pass(1.0);
        r.tap(tile_act("bluetooth"));
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).len() == 1 && r.says("PixelOS is using it"), "it runs: a question");
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert_eq!(moved(&r), [("bluetooth".into(), "pixelos".into()), ("bluetooth".into(), "host".into())]);
        targets(&r, "a VM's hardware");
    }

    #[test]
    fn the_phone_is_taken_from_a_running_vm_only_after_a_question() {
        let mut r = vm("3", "pixelos");
        r.tap(PHONE);
        r.pass(8.0);
        let before = moved(&r).len();
        r.tap(PHONE);
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).len() == before && r.says("Take the phone from"), "{:?}", r.texts());
        r.tap(Act::Page("yes"));
        r.pass(8.0);
        assert!(moved(&r).len() > before && of(&r, "pixelos").is_empty(), "{:?}", of(&r, "pixelos"));
    }

    #[test]
    fn giving_the_wifi_away_says_that_ssh_over_it_stops() {
        let mut r = vm("3", "pixelos");
        for g in ["wifi-5g", "wifi-2g"] {
            r.tap(tile_act(g));
            r.pass(1.0);
            r.tap(Act::Page("yes"));
            r.pass(1.5);
        }
        let before = moved(&r).len();
        assert!(of(&r, "pixelos").iter().all(|g| !g.starts_with("wifi-")));
        let open = r.app.model.host.as_ref().is_some_and(|h| h.wifi.state == "connected" && h.ssh.enabled && h.ssh.listen == "all");
        assert!(open, "the scene has SSH open on a Wi-Fi it is connected to");
        r.tap(tile_act("wifi-5g"));
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).len() == before && r.says("SSH is reachable"), "{:?}", r.texts());
        r.key(crate::input::Key::Back);
        r.pass(1.0);
        r.tap(PHONE);
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).len() == before && r.says("SSH is reachable"), "{:?}", r.texts());
        r.key(crate::input::Key::Back);
        r.pass(1.0);
        r.tap(tile_act("internet"));
        r.pass(1.0);
        assert!(!r.sheet() && moved(&r).len() == before + 1, "the shared internet cuts nobody");
    }

    #[test]
    fn a_question_answered_when_nothing_is_missing_any_more_leaves_the_switch_alive() {
        let mut r = vm("3", "pixelos");
        r.tap(PHONE);
        r.pass(8.0);
        let before = moved(&r).len();
        r.act(Act::Page("phone-yes"));
        r.pass(1.0);
        assert_eq!(moved(&r).len(), before);
        r.tap(PHONE);
        r.pass(1.0);
        assert!(r.sheet(), "it can still be switched off");
    }

    /// Three taps at one place, `gap` s from one to the next.
    fn three(r: &mut Run, p: Vec2, gap: f64) {
        for _ in 0..3 {
            r.app.input(crate::input::Input::Down(p), r.now);
            r.pass(0.03);
            r.app.input(crate::input::Input::Up(p), r.now);
            r.pass(gap - 0.03);
        }
        r.pass(1.5);
    }

    const GAPS: [f64; 5] = [0.05, 0.1, 0.2, 0.3, 0.5];

    #[test]
    fn taps_that_open_the_page_move_nothing_on_it() {
        for a in [tile_act("internet"), PHONE] {
            for gap in GAPS {
                let mut r = vm("3", "sailfish");
                // as it lies when the page opens
                let Some(p) = r.find(&a).map(|h| h.rect.center()) else { panic!("{a:?}") };
                r.key(crate::input::Key::Back);
                r.pass(1.5);
                r.act(Act::Go(Place::VmHardware("sailfish".into())));
                r.frame();
                three(&mut r, p, gap);
                assert!(moved(&r).is_empty(), "{a:?}, every {gap} s: {:?}", moved(&r));
                assert!(!r.sheet(), "{a:?}, every {gap} s: {:?}", r.texts());
            }
        }
    }

    #[test]
    fn three_taps_on_a_tile_are_one_and_another_tile_may_be_touched_right_behind_it() {
        for gap in GAPS {
            let mut r = vm("3", "sailfish");
            let p = r.at(&tile_act("internet")).center();
            r.pass(1.0);
            three(&mut r, p, gap);
            assert_eq!(moved(&r), [("internet".to_string(), "sailfish".to_string())], "every {gap} s");
        }
        let mut r = vm("3", "sailfish");
        let a = r.at(&tile_act("usb")).center();
        r.pass(1.0);
        let b = r.find(&tile_act("internet")).unwrap().rect.center();
        for p in [a, b] {
            r.app.input(crate::input::Input::Down(p), r.now);
            r.pass(0.03);
            r.app.input(crate::input::Input::Up(p), r.now);
            r.pass(0.15);
        }
        r.pass(1.0);
        assert_eq!(moved(&r).len(), 2);
    }

    #[test]
    fn taps_on_what_asks_first_take_nothing() {
        for gap in GAPS {
            let mut r = overview("3");
            let p = r.at(&EVERYTHING).center();
            r.pass(1.0);
            three(&mut r, p, gap);
            assert!(moved(&r).is_empty(), "everything, every {gap} s");
            for a in [PHONE, tile_act("speaker")] {
                let mut r = vm("3", "sailfish");
                let p = r.at(&a).center();
                r.pass(1.0);
                three(&mut r, p, gap);
                assert!(moved(&r).is_empty(), "{a:?}, every {gap} s");
            }
        }
    }

    #[test]
    fn what_was_begun_goes_on_when_the_page_is_left_and_shows_when_it_is_opened_again() {
        let mut r = overview("slow");
        r.pass(4.0);
        let all = of(&r, "pixelos").len();
        r.tap(EVERYTHING);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        r.key(crate::input::Key::Back);
        r.pass(1.0);
        assert!(r.place().is_none() && moved(&r).len() < all);
        r.go(Place::Hardware);
        assert!(r.says("Taking it back"), "{:?}", r.texts());
        r.key(crate::input::Key::Back);
        r.pass(60.0);
        assert!(moved(&r).len() == all && of(&r, "pixelos").is_empty() && r.app.toast.is_none());
    }

    #[test]
    fn a_vm_that_was_made_the_phone_gets_all_of_it_also_when_the_page_was_left_at_once() {
        let given = |leave: bool| {
            let mut r = vm("3", "sailfish");
            r.act(Act::Page("phone-yes"));
            r.frame();
            if leave {
                r.key(crate::input::Key::Back);
            }
            r.pass(20.0);
            assert_eq!(r.place().is_none(), leave);
            (moved(&r), of(&r, "sailfish"))
        };
        let (sent, has) = given(true);
        assert!(sent.len() > 2 && sent.iter().all(|m| has.contains(&m.0)), "{sent:?}, it has {has:?}");
        assert_eq!((sent, has), given(false));
    }

    #[test]
    fn what_another_vm_uses_now_is_asked_for_first() {
        let mut r = vm("3", "sailfish");
        r.tap(tile_act("speaker"));
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).is_empty() && r.says("PixelOS is using it"), "{:?}", r.texts());
        r.key(crate::input::Key::Back);
        r.pass(1.0);
        assert!(!r.sheet() && moved(&r).is_empty());
        r.tap(tile_act("speaker"));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.5);
        assert_eq!(moved(&r), [("speaker".to_string(), "sailfish".to_string())]);
        assert!(of(&r, "sailfish").contains(&"speaker".into()), "{:?} {:?}", of(&r, "sailfish"), r.texts());
    }

    #[test]
    fn being_the_phone_gives_all_but_the_external_display_and_the_internet_and_takes_only_that_back() {
        let mut r = vm("3", "sailfish");
        for g in NOT_PHONE {
            r.tap(tile_act(g));
            r.pass(1.5);
        }
        let extra = |r: &Run| of(r, "sailfish").iter().filter(|g| NOT_PHONE.contains(&g.as_str())).count();
        assert_eq!(extra(&r), 2);
        let before = moved(&r).len();
        r.tap(PHONE);
        r.pass(1.0);
        // PixelOS has some of it now
        r.tap(Act::Page("yes"));
        r.pass(8.0);
        let given = moved(&r)[before..].to_vec();
        assert!(!given.is_empty() && given.iter().all(|(g, o)| o == "sailfish" && !NOT_PHONE.contains(&g.as_str())), "{given:?}");
        assert!(r.says("it has all it can use"), "{:?}", r.texts());
        let before = moved(&r).len();
        r.tap(PHONE);
        r.pass(8.0);
        let back = moved(&r)[before..].to_vec();
        assert!(!back.is_empty() && back.iter().all(|(g, o)| o == "host" && !NOT_PHONE.contains(&g.as_str())), "{back:?}");
        assert_eq!((extra(&r), of(&r, "sailfish").len()), (2, 2), "what it had besides stays");
    }

    #[test]
    fn it_says_it_is_the_phone_only_when_every_answer_is_here() {
        let mut r = vm("slow", "pixelos");
        r.pass(4.0);
        r.tap(PHONE);
        r.pass(0.5);
        assert!(r.says("gets it, 1 of ") && !r.says("it has all"), "{:?}", r.texts());
        assert_eq!(moved(&r).len(), 1, "one after the other");
        r.tap(PHONE);
        r.pass(40.0);
        assert!(r.says("it has all it can use"), "{:?}", r.texts());
        assert!(moved(&r).iter().all(|m| m.1 == "pixelos"), "a second tap while it moves is none");
    }

    #[test]
    fn being_the_phone_asks_first_when_another_vm_uses_some_of_it() {
        let mut r = vm("3", "sailfish");
        r.tap(PHONE);
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).is_empty() && r.says("Make Sailfish OS the phone?"), "{:?}", r.texts());
    }

    #[test]
    fn a_refusal_is_told_by_the_tile_in_words_and_leaves_it_where_it_was() {
        let mut r = vm("errors", "pixelos");
        r.act(tile_act("bluetooth"));
        r.pass(1.0);
        r.at(&tile_act("bluetooth"));
        assert!(r.says("refused") && r.says("Bluetooth wasn't moved") && r.app.toast.is_none(), "{:?}", r.texts());
        assert!(!r.says("can't go to") && !of(&r, "pixelos").contains(&"bluetooth".into()));
    }

    #[test]
    fn reasons_are_said_for_people() {
        assert_eq!(plain("NFC can't go to pixelos: the VM has no place for it (no nfc slot in its vm.json)"), "the VM has no place for it");
        assert_eq!(plain("the chip doesn't answer."), "the chip doesn't answer");
        assert_eq!((and(&[]), and(&["a", "b"]), and(&["a", "b", "c"])), (String::new(), "a and b".into(), "a, b and c".into()));
    }

    #[test]
    fn what_a_vm_has_no_driver_for_has_no_tile_and_is_named_once() {
        let mut r = vm("3", "ubuntu");
        assert!(!r.has(tile_act("speaker")) && r.has(tile_act("cameras")) && r.has(tile_act("display-ext")));
        r.at(&tile_act("display-ext"));
        assert!(r.says("Not for Ubuntu") && r.says("It has no driver for"), "{:?}", r.texts());
    }

    #[test]
    fn a_group_nobody_heard_of_is_shown_with_its_own_label() {
        let mut laser = Run::new("3").app.model.handles.as_ref().unwrap().groups[0].clone();
        (laser.name, laser.label) = ("laser".into(), "Laser pointer".into());
        let groups = vec![laser];
        assert_eq!(of_part(&groups, &[]).len(), 1);
        assert_eq!((short(&groups[0]), symbol("laser")), ("Laser pointer", "hardware"));
    }

    #[test]
    fn the_overview_has_every_owner_and_the_way_to_it() {
        let mut r = overview("3");
        assert!(r.says("PixelOS") && r.says("mothershipOS"));
        targets(&r, "overview");
        r.tap(Act::Go(Place::VmHardware("pixelos".into())));
        r.pass(1.0);
        assert_eq!(r.place(), Some(Place::VmHardware("pixelos".into())));
    }

    #[test]
    fn taking_everything_back_is_asked_and_takes_every_group() {
        let mut r = overview("3");
        let all = of(&r, "pixelos").len();
        r.tap(EVERYTHING);
        r.pass(1.0);
        assert!(r.sheet() && moved(&r).is_empty());
        r.tap(Act::Page("yes"));
        r.pass(8.0);
        assert_eq!(moved(&r).len(), all);
        assert!(moved(&r).iter().all(|m| m.1 == "host") && of(&r, "pixelos").is_empty());
        assert!(!r.has(EVERYTHING), "nothing is left to take");
    }

    #[test]
    fn without_mothershipd_or_hardware_or_a_vm_it_says_so_and_moves_nothing() {
        let mut r = vm("down", "pixelos");
        assert!(r.says("mothershipOS's service") && moved(&r).is_empty());
        for mut r in [vm("bare", "pixelos"), vm("3", "nobody"), overview("bare"), overview("down")] {
            r.act(PHONE);
            r.act(tile_act("nothing"));
            r.pass(1.0);
            assert!(moved(&r).iter().all(|m| m.0 != "nothing"));
        }
    }

    #[test]
    fn an_answer_after_the_page_was_left_hurts_nobody_and_the_page_rests() {
        let mut r = vm("slow", "pixelos");
        r.pass(4.0);
        r.tap(tile_act("bluetooth"));
        r.key(crate::input::Key::Back);
        r.pass(6.0);
        assert!(r.place().is_none() && r.app.toast.is_none());
        let mut r = vm("3", "pixelos");
        let f = r.pass(4.0);
        assert!(matches!(f.next, mship_liquid::scene::Next::At(t) if t - r.now > 9.0), "{:?}", f.next);
        r.app.feed.topic(mship_core::api::Topic::Handover, json!({"holders": {}, "assoc": {"wat": "gone"}}));
        r.app.dirty = true;
        r.pass(1.0);
    }
}
