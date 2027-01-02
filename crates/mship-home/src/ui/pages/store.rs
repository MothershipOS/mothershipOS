//! The VM store: what it has (Store), one of its VMs (StoreVm), and its address (a sheet).
//!
//! What mothershipd says about the store is in the model ([`crate::model::Model::shop`], [`crate::model::Model::store`]), for both
//! pages and the home screen. While something installs, the app itself asks how far it is. The pages keep only their questions:
//! [`Desk`].

use std::collections::BTreeMap;

use mship_core::api::{Op, StoreJob, StoreList, StoreStatus, StoreVm as Entry};
use mship_core::vmdata::size_text;
use mship_liquid::geom::{Color, Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Fill, Glass, Ink, Item, Layer, Material, Next, Picture, Shape};
use serde_json::Value;

use crate::icons;
use crate::input::{Input, Key};
use crate::sample::{Reading, Want};
use crate::ui::{Kind, Wish};
use crate::ui::cards::{GAP, Moves, PAD, Question, RADIUS, Row, Tail, busy, calm, card, card_glass, entry, hair, heading, para, rows};
use crate::ui::field::Field;
use crate::ui::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, round_button, scaled, smooth};
use crate::ui::layout::{Line, lines};
use crate::ui::page::Page;
use crate::ui::pages::check::Notice;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};
use crate::ui::vmpage;

const SEARCH: Act = Act::Page("search");
const CLEAR_SEARCH: Act = Act::Page("clear");
const RELOAD: Act = Act::Page("reload");
const ADDRESS: Act = Act::Page("address");
const STOP: Act = Act::Page("stop");

fn install(id: &str) -> Act {
    Act::Of("install", id.into())
}

fn show(id: &str) -> Act {
    Act::Of("show", id.into())
}

// ------------------------------------------------ words

/// What went wrong, as a sentence. curl's numbers are its exit codes.
fn plain(e: &str) -> String {
    let e = e.trim();
    let e = e.strip_prefix("download failed: ").unwrap_or(e);
    let code = e.lines().find_map(|l| l.strip_prefix('(')?.split_once(')')?.0.parse::<u32>().ok());
    let known = match code {
        Some(6) => "There is no server by that name, or the phone is offline",
        Some(7) => "The server doesn't take the connection",
        Some(18 | 52 | 55 | 56) => "The connection broke off",
        Some(22) if e.contains("404") => "The server doesn't have it",
        Some(22) => "The server had an error",
        Some(28) => "The server took too long",
        Some(35 | 60) => "The server can't prove who it is: its certificate is wrong",
        _ if e.starts_with("the store's index.json") => "What answers there is no VM store",
        _ if e.is_empty() => "It didn't work, and nobody said why",
        Some(_) => e.split_once(") ").map_or(e, |x| x.1),
        None => e,
    };
    let mut c = known.chars();
    let first = c.next().map(|f| f.to_uppercase().to_string()).unwrap_or_default();
    format!("{first}{}{}", c.as_str(), if known.ends_with(['.', '!', '?']) { "" } else { "." })
}

/// ... with the VM's name where mothershipd says its id.
fn about(e: &str, id: &str, name: &str) -> String {
    plain(&e.split(' ').map(|w| if w == id { name } else { w }).collect::<Vec<_>>().join(" "))
}

fn amount(done: u64, total: u64) -> String {
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    if total >= 1 << 30 { format!("{:.1} of {:.1} GB", gb(done), gb(total)) } else { format!("{} of {} MB", done >> 20, total >> 20) }
}

/// A store's size of 0 means that it doesn't say.
fn size(v: &Entry) -> String {
    if v.size == 0 { String::new() } else { size_text(v.size) }
}

fn list(parts: &[&str]) -> String {
    parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(", ")
}

/// An address as it is read: its host and path.
fn short(url: &str) -> &str {
    url.split_once("://").map_or(url, |u| u.1)
}

fn matches(v: &Entry, query: &str) -> bool {
    query.is_empty() || [&v.name, &v.id, &v.summary, &v.description].iter().any(|t| t.to_lowercase().contains(query))
}

fn ago(s: f64) -> String {
    match (s / 60.0).max(0.0) as u64 {
        0 => "just now".into(),
        1 => "a minute ago".into(),
        m @ 2..60 => format!("{m} minutes ago"),
        60..120 => "an hour ago".into(),
        m @ 120..2880 => format!("{} hours ago", m / 60),
        m => format!("{} days ago", m / 1440),
    }
}

// ------------------------------------------------ what can be done with a VM

enum What<'a> {
    /// mothershipd was asked to install it and hasn't answered
    Asked,
    Loading(&'a StoreJob),
    Installing(&'a str),
    /// its last install
    Failed(&'a str),
    /// the phone doesn't have what its install needs
    Lacks,
    New,
    /// there is something newer than this version ("": nobody knows which)
    Update(&'a str),
    Has(&'a str),
}

impl What<'_> {
    fn at_work(&self) -> bool {
        matches!(self, What::Asked | What::Loading(_) | What::Installing(_))
    }

    /// It is at work, or was, and didn't get through.
    fn job(&self) -> bool {
        self.at_work() || matches!(self, What::Failed(_))
    }
}

/// What is asked of mothershipd by a page, and what came of it.
#[derive(Default)]
struct Desk {
    /// what was asked when the page opened, or mothershipd came back
    begun: bool,
    loading: bool,
    /// the list didn't come at all
    failed: Option<String>,
    /// why an install didn't begin
    refused: BTreeMap<String, String>,
    url: Option<String>,
    /// s since 1970 when the page's clock was 0
    epoch: Option<f64>,
}

impl Desk {
    fn load(&mut self, fx: &mut Fx) {
        if !self.loading {
            self.loading = true;
            self.refused.clear();
            fx.ask(Op::StoreList, "list");
        }
    }

    fn install(&mut self, id: &str, fx: &mut Fx) {
        self.refused.remove(id);
        fx.work(LINE, id, Op::StoreInstall { vm: id.into() });
    }

    /// True: it is shown here.
    fn worked(&mut self, line: &str, id: &str, r: &Result<Value, String>) -> bool {
        if let (LINE, Err(e)) = (line, r) {
            self.refused.insert(id.into(), e.clone());
        }
        line == LINE
    }

    /// `always`: also when the list is here already.
    fn tick(&mut self, cx: &Cx, always: bool, fx: &mut Fx) {
        if !cx.model.connected {
            self.begun = false;
            return;
        }
        if !self.begun {
            self.begun = true;
            fx.ask(Op::StoreStatus, "status");
            fx.sample = Some(Want::Time);
            if always || cx.model.shop.as_ref().is_none_or(|s| s.error.is_some()) {
                self.load(fx);
            }
        }
        // another address was set, here or elsewhere: once for each
        if let Some(s) = &cx.model.store
            && self.url.replace(s.url.clone()).is_some_and(|u| u != s.url)
        {
            self.load(fx);
        }
    }

    /// True: it was the list.
    fn answer(&mut self, cx: &Cx, name: &str, r: Result<Value, String>, fx: &mut Fx) -> bool {
        match name {
            "list" => {
                self.loading = false;
                // reading it may have found updates
                fx.ask(Op::StoreStatus, "status");
                self.failed = r.and_then(|v| serde_json::from_value::<StoreList>(v).map_err(|e| e.to_string())).err();
                return true;
            }
            "sample" => self.epoch = r.ok().and_then(|v| serde_json::from_value::<Reading>(v).ok()).map(|r| r.unix - cx.now).filter(|t| *t > 0.0),
            _ => {}
        }
        false
    }

    fn what<'a>(&self, cx: &Cx, st: &'a StoreStatus, v: &Entry) -> What<'a> {
        if cx.model.waits(LINE, &v.id) {
            return What::Asked;
        }
        let have = st.installed.get(&v.id).map(String::as_str);
        let update = st.updates.contains(&v.id);
        match st.jobs.get(&v.id) {
            Some(j) if j.phase == "downloading" => What::Loading(j),
            Some(j) if j.phase == "failed" => What::Failed(&j.detail),
            Some(j) => What::Installing(&j.detail),
            None if !v.missing.is_empty() && (update || have.is_none()) => What::Lacks,
            None => match have {
                None => What::New,
                Some(h) if update => What::Update(h),
                Some(h) => What::Has(h),
            },
        }
    }

    /// How a VM is, in a few words, and their colour.
    fn words(&self, cx: &Cx, v: &Entry, w: &What) -> (String, Color) {
        let t = &cx.theme.text;
        if let Some(e) = self.refused.get(&v.id).filter(|_| !w.at_work()) {
            return (about(e, &v.id, &v.name), t.error);
        }
        let runs = cx.model.vm(&v.id).is_some_and(|m| m.running);
        let version = |s: &str| if s.is_empty() { "a new version".to_string() } else { s.to_string() };
        match w {
            What::Asked => ("asking the store…".into(), t.dim),
            What::Loading(j) if j.total > 0 => (format!("{} %, {}", j.done.min(j.total) * 100 / j.total, amount(j.done, j.total)), t.normal),
            What::Loading(_) => ("downloading…".into(), t.normal),
            What::Installing("") => ("installing…".into(), t.normal),
            What::Installing(line) => (format!("installing: {line}"), t.normal),
            What::Failed(why) => (about(why, &v.id, &v.name), t.error),
            What::Lacks => (format!("Needs {}, which this phone doesn't have.", v.missing.join(", ")), t.warn),
            What::New => {
                let s = v.summary.trim().trim_end_matches('.');
                // the size first: a long summary is cut
                (if s.is_empty() { size(v) } else if v.size == 0 { s.into() } else { format!("{}. {s}", size(v)) }, t.dim)
            }
            What::Update(_) if runs => ("It is running: stop it first, then update.".into(), t.warn),
            What::Update("") => (list(&[&format!("to {}", version(&v.version)), &size(v)]), t.dim),
            // another package under the same number
            What::Update(h) if *h == v.version => (list(&[&format!("a newer package of {h}"), &size(v)]), t.dim),
            What::Update(h) => (list(&[&format!("{h} to {}", version(&v.version)), &size(v)]), t.dim),
            // nobody can know before the store was read once
            What::Has(h) if cx.model.store.as_ref().is_none_or(|s| s.checked == 0) => (list(&[h, "the store wasn't read yet"]), t.dim),
            What::Has("") => ("installed".into(), t.dim),
            What::Has(h) => (format!("{h}, up to date"), t.dim),
        }
    }
}

/// The button that gets it on, if there is anything to be done.
fn verb(cx: &Cx, v: &Entry, w: &What, st: &StoreStatus) -> Option<&'static str> {
    let runs = cx.model.vm(&v.id).is_some_and(|m| m.running);
    match w {
        _ if runs || !v.missing.is_empty() => None,
        What::New => Some("Install"),
        What::Update(_) => Some("Update"),
        What::Failed(_) if st.installed.contains_key(&v.id) && !st.updates.contains(&v.id) => None,
        What::Failed(_) => Some("Retry"),
        _ => None,
    }
}

// ------------------------------------------------ pieces

fn picture(out: &mut Out, v: &Entry, r: Rect) {
    let dir = std::path::Path::new(crate::model::VMS).join(&v.id);
    let image = icons::vm(&v.id, None, v.icon.as_deref().map(std::path::Path::new), Some(&dir));
    out.items.push(Item::Picture(Picture { image, rect: r, opacity: 1.0, saturation: 1.0, tint: None }));
}

fn down(ls: Vec<Line>, y: f32) -> Vec<Line> {
    ls.into_iter().map(|l| Line { pos: l.pos + vec2(0.0, y), ..l }).collect()
}

fn tall(ls: &[Line]) -> f32 {
    ls.iter().map(|l| l.size.y).sum()
}

fn word_width(cx: &Cx, word: &str) -> f32 {
    Line::new(&cx.m, word, Vec2::default(), Face::Bold, cx.theme.text.body_dot).size.x + 32.0
}

/// How a VM is drawn: what it is, how it is in words, and its button.
struct Show<'a> {
    v: &'a Entry,
    w: &'a What<'a>,
    words: String,
    color: Color,
    verb: Option<&'static str>,
}

/// The liquid of an install, as far as it is; None: nothing is at work.
fn liquid(cx: &Cx, out: &mut Out, moves: &mut Moves, s: &Show) -> Option<Fill> {
    let t = cx.theme;
    let k = match s.w {
        What::Loading(j) if j.total > 0 => j.done as f32 / j.total as f32,
        What::Loading(_) => 0.5,
        What::Installing(_) => 1.0,
        What::Asked => 0.0,
        _ => return None,
    };
    let phase = (cx.now * t.motion.wave_speed as f64 % std::f64::consts::TAU) as f32;
    out.due(Next::At(cx.now + 1.0 / 30.0));
    let level = moves.to(cx, out, &format!("level/{}", s.v.id), k.clamp(0.0, 1.0));
    Some(Fill { level, color: t.text.normal.alpha(0.30), phase, wave: t.motion.wave_height })
}

/// A body of glass the liquid rises in from the left while its VM comes: what is at work, large.
fn work(cx: &Cx, out: &mut Out, moves: &mut Moves, at: Rect, s: &Show, act: Option<Act>) -> f32 {
    let (t, v) = (cx.theme, s.v);
    let b = s.verb.map_or(0.0, |w| word_width(cx, w) + 10.0);
    let waits = matches!(s.w, What::Asked | What::Installing(_));
    let (x, icon) = (at.x + PAD + 64.0 + 16.0, 64.0);
    let wide = at.right() - PAD - x - b.max(if waits { 36.0 } else { 0.0 });
    let name = lines(&cx.m, &v.name, vec2(x, 0.0), Face::Bold, t.text.name_dot, wide, 2);
    let failed = !s.w.at_work();
    let (face, dot) = if failed { (Face::Small, t.text.small_dot) } else { (Face::Regular, t.text.body_dot) };
    let sub = lines(&cx.m, &s.words, vec2(x, 0.0), face, dot, wide, if failed { 6 } else { 2 });
    let high = tall(&name) + 4.0 + tall(&sub);
    let h = (high + 2.0 * PAD).max(104.0);
    let r = rect(at.x, at.y, at.w, h);
    if !out.sees(r) {
        return h;
    }
    let r = act.as_ref().map_or(r, |a| scaled(r, cx.give(a)));
    let lit = moves.flag(cx, out, &format!("lit/{}", v.id), !failed);
    let fill = liquid(cx, out, moves, s);
    let material = Material { bevel: 16.0, ..card_glass(cx).mix(t.glass.on, lit * 0.8) };
    let tint = if failed { t.text.error.alpha(0.07) } else { CLEAR };
    let press = act.as_ref().and_then(|a| cx.press(a));
    out.items.push(Item::Glass(Glass { shapes: vec![Shape { rect: r, radius: RADIUS, tint }], melt: 0.0, material, press, fill }));
    if let Some(a) = act {
        out.hit(rect(at.x, at.y, at.w - if b > 0.0 { b + PAD } else { 0.0 }, h), false, a);
    }
    let mid = r.center().y;
    picture(out, v, rect(at.x + PAD, mid - icon / 2.0, icon, icon));
    let y = mid - high / 2.0;
    let below = y + tall(&name) + 4.0;
    out.lines("store-name", &v.id, &down(name, y), cx.ink(t.text.bright));
    let ink = if failed { calm(s.color) } else { Ink { glow: 0.2, ..cx.ink(t.text.bright) } };
    out.lines("store-words", &v.id, &down(sub, below), ink);
    if let Some(word) = s.verb {
        out.sure(&install(&v.id));
        button(cx, out, rect(at.right() - PAD - b + 10.0, mid - 20.0, b - 10.0, 40.0), "", word, Tone::Main, install(&v.id));
    } else if waits {
        busy(cx, out, vec2(at.right() - PAD - 14.0, mid));
    }
    h
}

/// A VM in a card: its picture, its name, how it is, and the button; liquid behind it while it comes. Only what is seen is
/// drawn.
fn item(cx: &Cx, out: &mut Out, moves: &mut Moves, at: Rect, s: &Show) -> f32 {
    let (t, v) = (cx.theme, s.v);
    let b = s.verb.map_or(0.0, |w| word_width(cx, w) + 10.0);
    let (x, wide) = (at.x + 66.0, at.w - 66.0 - b.max(26.0));
    // what isn't as usual is said in full
    let max = if s.color == t.text.dim { 2 } else { 5 };
    let words = |x: f32| lines(&cx.m, &s.words, vec2(x, 0.0), Face::Small, t.text.small_dot, wide, max);
    let h = if max > 2 { (tall(&words(x)) + 46.0).max(76.0) } else { 76.0 };
    let r = rect(at.x - PAD, at.y, at.w + 2.0 * PAD, h);
    if !out.sees(r) {
        return h;
    }
    let act = show(&v.id);
    if let Some(fill) = liquid(cx, out, moves, s) {
        let body = Shape { rect: rect(at.x - 8.0, at.y + 4.0, at.w + 16.0, h - 8.0), radius: 20.0, tint: CLEAR };
        out.items.push(Item::Glass(Glass { shapes: vec![body], melt: 0.0, material: card_glass(cx), press: None, fill: Some(fill) }));
    }
    if let Some((_, p)) = cx.press(&act).filter(|p| p.1 > 0.0) {
        out.solid(rect(at.x - 8.0, at.y + 2.0, at.w + 16.0, h - 4.0), 18.0, t.text.bright.alpha(0.12 * p));
    }
    out.hit(Rect { w: r.w - if b > 0.0 { b + PAD } else { 0.0 }, ..r }, false, act);
    let (name, sub) = (lines(&cx.m, &v.name, vec2(x, 0.0), Face::Bold, t.text.body_dot, wide, 1), words(x));
    let (mid, high) = (r.center().y, tall(&name) + 3.0 + tall(&sub));
    picture(out, v, rect(at.x, mid - 26.0, 52.0, 52.0));
    let y = mid - high / 2.0;
    let below = y + tall(&name) + 3.0;
    out.lines("store-name", &v.id, &down(name, y), cx.ink(t.text.bright));
    out.lines("store-words", &v.id, &down(sub, below), calm(s.color));
    match s.verb {
        Some(word) => {
            out.sure(&install(&v.id));
            button(cx, out, rect(at.right() - b + 10.0, mid - 20.0, b - 10.0, 40.0), "", word, Tone::Main, install(&v.id));
        }
        None if s.w.at_work() => busy(cx, out, vec2(at.right() - 12.0, mid)),
        None => out.symbol("go", rect(at.right() - 16.0, mid - 8.0, 16.0, 16.0), t.text.dim, 0.9),
    }
    h
}

/// Something that stands in the way, or is waited for, in a card of its own. Returns its height with the gap.
pub(super) fn notice(cx: &Cx, out: &mut Out, at: Rect, title: &str, sub: &str, tail: Tail, bad: bool) -> f32 {
    let color = bad.then_some(cx.theme.text.warn);
    let symbol = if bad { "warning" } else { "store" };
    rows(cx, out, at, "", &[("notice", Row { symbol, title, sub, tail, color, sub_lines: 5, ..Row::default() })])
}

/// mothershipd is gone, or the list isn't here: why, and what helps. Returns its height.
fn trouble(cx: &Cx, out: &mut Out, at: Rect, desk: &Desk) -> f32 {
    if !cx.model.connected {
        return notice(cx, out, at, "mothershipOS's service doesn't answer", "Nothing can be installed until it does.", Tail::None, true);
    }
    let retry = if desk.loading { Tail::Busy } else { Tail::Button("Retry", Tone::Main, &RELOAD) };
    if let Some(e) = &desk.failed {
        return notice(cx, out, at, "The store wasn't asked", &plain(e), retry, true);
    }
    let Some(s) = &cx.model.shop else {
        return if desk.loading || !desk.begun { notice(cx, out, at, "Asking the store…", "", Tail::Busy, false) } else { 0.0 };
    };
    let Some(e) = &s.error else { return 0.0 };
    if s.url.is_empty() {
        return notice(cx, out, at, "No store is set", "Set the address of one.", Tail::Button("Set", Tone::Main, &ADDRESS), true);
    }
    let old = if s.vms.is_empty() { "" } else { " What is below was there before." };
    notice(cx, out, at, "Can't reach the store", &format!("{}: {}{old}", short(&s.url), plain(e)), retry, true)
}

// ------------------------------------------------ the store

/// Where a VM stands in the list. It stays there until the list is read again: nothing jumps away under the finger because its
/// install began or ended.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Work,
    Update,
    New,
    Has,
}

/// how long the self check's notice grows, s
const GROWS_S: f64 = 0.4;
/// The App's list of installs to ask for: it goes on when the page is left.
const LINE: &str = "store";
/// letters in the search
const LONG: usize = 60;

pub struct Store {
    search: Field,
    typing: bool,
    desk: Desk,
    parts: BTreeMap<String, Part>,
    /// what of the phone stands in the way of an install
    check: Notice,
    /// when that came
    told: f64,
    moves: Moves,
}

impl Store {
    pub fn new(search: &str) -> Store {
        Store { search: Field::new(search, LONG), typing: false, desk: Desk::default(), parts: BTreeMap::new(), check: Notice::of_install(), told: 0.0, moves: Moves::default() }
    }

    fn stop_typing(&mut self, fx: &mut Fx) {
        if std::mem::take(&mut self.typing) {
            fx.wish(Wish::Keyboard(None));
        }
    }

    fn search(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let some = !self.search.text().is_empty();
        let w = at.w - if some { 58.0 } else { 0.0 };
        let h = entry(cx, out, rect(at.x, at.y, w, 0.0), "search", &self.search, "store-search", "search", self.typing, SEARCH);
        if some {
            round_button(cx, out, rect(at.right() - 48.0, at.y + (h - 48.0) / 2.0, 48.0, 48.0), "close", CLEAR_SEARCH);
        } else if self.desk.loading && cx.model.shop.as_ref().is_some_and(|s| s.error.is_none()) {
            busy(cx, out, vec2(at.right() - 34.0, at.y + h / 2.0));
        }
        h + GAP
    }

    fn vms(&mut self, cx: &Cx, out: &mut Out, at: Rect, shop: &StoreList, st: &StoreStatus) -> f32 {
        let query = self.search.text().trim().to_lowercase();
        // what is at work, or was, but isn't in the list (any more)
        let unknown = cx.model.installs.iter().filter(|i| !shop.vms.iter().any(|v| v.id == i.id));
        let strange: Vec<Entry> = unknown.map(|i| Entry { id: i.id.clone(), name: i.name.clone(), ..Entry::default() }).collect();
        let (desk, parts, moves) = (&self.desk, &mut self.parts, &mut self.moves);
        let all: Vec<(&Entry, What, Part)> = strange
            .iter()
            .chain(&shop.vms)
            .map(|v| {
                let w = desk.what(cx, st, v);
                let now = match w {
                    _ if w.job() => Part::Work,
                    What::Update(_) => Part::Update,
                    What::Has(_) => Part::Has,
                    What::Lacks if st.updates.contains(&v.id) => Part::Update,
                    _ => Part::New,
                };
                let part = *parts.entry(v.id.clone()).or_insert(now);
                (v, w, part)
            })
            .filter(|(v, ..)| matches(v, &query))
            .collect();
        let look = |v, w| {
            let (words, color) = desk.words(cx, v, w);
            Show { v, w, words, color, verb: verb(cx, v, w, st) }
        };
        let mut y = at.y;
        for (v, w, _) in all.iter().filter(|x| x.2 == Part::Work) {
            y += work(cx, out, moves, Rect { y, ..at }, &look(v, w), Some(show(&v.id))) + GAP;
        }
        for (part, title) in [(Part::Update, "Updates"), (Part::New, "New"), (Part::Has, "Installed")] {
            let of: Vec<_> = all.iter().filter(|x| x.2 == part).collect();
            if of.is_empty() {
                continue;
            }
            y += heading(cx, out, Rect { y, ..at }, title);
            y += card(cx, out, Rect { y, ..at }, |out, at| {
                let mut y = at.y;
                for (i, (v, w, _)) in of.iter().enumerate() {
                    if i > 0 {
                        hair(cx, out, rect(at.x + 66.0, y, at.w - 66.0, 0.0));
                    }
                    y += item(cx, out, moves, Rect { y, ..at }, &look(v, w));
                }
                y - at.y
            }) + GAP;
        }
        if all.is_empty() && shop.error.is_none() {
            let text = if query.is_empty() { "The store has no VMs.".to_string() } else { format!("Nothing found for \"{}\".", self.search.text().trim()) };
            y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "none", &text, cx.theme.text.dim, 3) + GAP;
        }
        y - at.y
    }

    /// What the self check says comes a moment after the list: it grows in above it, no leap under the finger.
    fn attention(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let k = smooth(((cx.now - self.told) / GROWS_S).clamp(0.0, 1.0) as f32);
        if k >= 1.0 {
            return self.check.draw(cx, out, at);
        }
        let h = self.check.draw(cx, &mut Out::default(), at) * k;
        if h > 0.0 {
            out.due(Next::Now);
            out.push(Layer { clip: Some(rect(0.0, at.y, cx.m.size.x, h)), feather: 12.0, opacity: k, ..Layer::default() });
            self.check.draw(cx, out, at);
            out.pop();
        }
        h
    }

    fn foot(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let st = cx.model.store.as_ref();
        let url = st.map(|s| s.url.as_str()).or(cx.model.shop.as_ref().map(|s| s.url.as_str()));
        let sub = match url {
            None if !cx.model.connected => return 0.0,
            None => "…",
            Some("") => "not set",
            Some(u) => short(u),
        };
        let act = cx.model.connected.then_some(&ADDRESS);
        let mut h = rows(cx, out, at, "", &[("server", Row { symbol: "server", title: "Store address", sub, tail: Tail::Go, act, ..Row::default() })]);
        if let (Some(c), Some(e)) = (st.map(|s| s.checked).filter(|c| *c > 0), self.desk.epoch) {
            let text = format!("Looked for updates {}.", ago(e + cx.now - c as f64));
            h += para(cx, out, rect(at.x + 6.0, at.y + h, at.w - 12.0, 0.0), "checked", &text, cx.theme.text.dim, 2);
        }
        h
    }
}

impl Page for Store {
    fn title(&self, _cx: &Cx) -> String {
        "VM store".into()
    }

    fn action(&self, cx: &Cx) -> Option<(&'static str, Act)> {
        cx.model.connected.then_some(("refresh", RELOAD))
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let mut y = at.y;
        y += self.search(cx, out, at);
        y += trouble(cx, out, Rect { y, ..at }, &self.desk);
        if self.search.text().trim().is_empty() {
            y += self.attention(cx, out, Rect { y, ..at });
        }
        // without a list there may still be something at work
        let none = StoreList { error: Some(String::new()), ..StoreList::default() };
        if let Some(st) = &cx.model.store {
            y += self.vms(cx, out, Rect { y, ..at }, cx.model.shop.as_ref().unwrap_or(&none), st);
        }
        y += self.foot(cx, out, Rect { y, ..at });
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == SEARCH {
            self.typing = true;
            return fx.wish(Wish::Keyboard(Some(Kind::Text)));
        }
        if *a == CLEAR_SEARCH {
            self.search = Field::new("", LONG);
            return;
        }
        self.stop_typing(fx);
        match a {
            a if *a == RELOAD => self.desk.load(fx),
            a if *a == ADDRESS => fx.sheet(Address::new(cx.model.store.as_ref().map_or("", |s| &s.url))),
            Act::Of("install", id) => self.desk.install(id, fx),
            Act::Of("show", id) => fx.go(Place::StoreVm(id.clone())),
            _ => {}
        }
    }

    fn typed(&mut self, _cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if !self.typing {
            return false;
        }
        if *i == Input::Key(Key::Enter) {
            self.stop_typing(fx);
            return true;
        }
        self.search.input(i)
    }

    fn back(&mut self, _cx: &Cx, fx: &mut Fx) -> bool {
        let typing = self.typing;
        self.stop_typing(fx);
        typing
    }

    fn worked(&mut self, _cx: &Cx, line: &str, key: &str, r: &Result<Value, String>, _fx: &mut Fx) -> bool {
        self.desk.worked(line, key, r)
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        if self.check.answer(name, &r) {
            self.told = cx.now;
        } else if self.desk.answer(cx, name, r, fx) {
            self.parts.clear();
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        self.desk.tick(cx, true, fx);
        if cx.model.connected {
            self.check.ask(fx);
        }
        None
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.stop_typing(fx);
    }
}

// ------------------------------------------------ one VM

pub struct StoreVm {
    id: String,
    desk: Desk,
    moves: Moves,
}

impl StoreVm {
    pub fn new(id: &str) -> StoreVm {
        StoreVm { id: id.into(), desk: Desk::default(), moves: Moves::default() }
    }

    fn find<'a>(&self, cx: &'a Cx) -> Option<&'a Entry> {
        cx.model.shop.as_ref()?.vms.iter().find(|v| v.id == self.id)
    }

    /// Its picture, which version and how large it is.
    fn head(&self, cx: &Cx, out: &mut Out, at: Rect, v: &Entry, w: &What, st: &StoreStatus) -> f32 {
        let t = cx.theme;
        card(cx, out, at, |out, at| {
            let h = 112.0;
            picture(out, v, rect(at.x, at.y + 16.0, 80.0, 80.0));
            let (x, wide) = (at.x + 96.0, at.w - 96.0);
            let version = match w {
                What::Update(h) if *h == v.version && !h.is_empty() => format!("{h}, a newer package"),
                What::Update(h) if !h.is_empty() && !v.version.is_empty() => format!("{h} to {}", v.version),
                What::Has(h) if !h.is_empty() => h.to_string(),
                _ if v.version.is_empty() => "version unknown".into(),
                _ => v.version.clone(),
            };
            let size = size(v);
            let how = match w {
                What::Has(_) if st.checked == 0 => "installed, the store wasn't read yet".to_string(),
                What::Has(_) => "installed, up to date".into(),
                _ if size.is_empty() => "the store doesn't say how large it is".into(),
                _ => format!("{size} to download"),
            };
            let first = lines(&cx.m, &version, vec2(x, 0.0), Face::Bold, t.text.name_dot, wide, 2);
            let second = lines(&cx.m, &how, vec2(x, 0.0), Face::Regular, t.text.body_dot, wide, 2);
            let y = at.y + (h - tall(&first) - 4.0 - tall(&second)) / 2.0;
            let below = y + tall(&first) + 4.0;
            out.lines("store-version", &v.id, &down(first, y), cx.ink(t.text.bright));
            out.lines("store-size", &v.id, &down(second, below), Ink { color: t.text.dim, glow: 0.0, wet: 0.6 });
            h
        }) + GAP
    }

    /// Its description, as long as it is: only the lines that are seen are drawn.
    fn text(&self, cx: &Cx, out: &mut Out, at: Rect, v: &Entry) -> f32 {
        let t = cx.theme;
        let text = if v.description.trim().is_empty() { &v.summary } else { &v.description };
        let mut y = at.y;
        for (i, p) in text.trim().split('\n').enumerate() {
            if p.trim().is_empty() {
                y += 10.0;
                continue;
            }
            let ls = lines(&cx.m, p, vec2(at.x + 6.0, y), Face::Regular, t.text.body_dot, at.w - 12.0, 400);
            y += tall(&ls);
            for (j, l) in ls.iter().enumerate() {
                if out.sees(l.rect()) {
                    out.line("store-text", &format!("{i}/{j}"), l, calm(t.text.dim));
                }
            }
        }
        if text.trim().is_empty() { 0.0 } else { y - at.y + GAP }
    }
}

impl Page for StoreVm {
    fn title(&self, cx: &Cx) -> String {
        let install = || cx.model.installs.iter().find(|i| i.id == self.id).map(|i| i.name.clone());
        self.find(cx).map(|v| v.name.clone()).or_else(install).unwrap_or_else(|| "VM store".into())
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y;
        y += trouble(cx, out, at, &self.desk);
        let empty = StoreStatus::default();
        let st = cx.model.store.as_ref().unwrap_or(&empty);
        let Some(v) = self.find(cx) else {
            if let Some(s) = cx.model.shop.as_ref().filter(|s| s.error.is_none() && !self.desk.loading) {
                let text = format!("{} doesn't have this VM any more.", short(&s.url));
                y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "gone", &text, t.text.dim, 3);
            }
            return y - at.y;
        };
        let w = self.desk.what(cx, st, v);
        y += self.head(cx, out, Rect { y, ..at }, v, &w, st);
        let here = cx.model.vm(&self.id);
        let runs = here.is_some_and(|m| m.running);
        let (words, color) = self.desk.words(cx, v, &w);
        let verb = verb(cx, v, &w, st);
        if w.job() {
            y += work(cx, out, &mut self.moves, Rect { y, ..at }, &Show { v, w: &w, words, color, verb: None }, None) + GAP;
        } else if matches!(w, What::Lacks) || (matches!(w, What::Update(_)) && runs) || self.desk.refused.contains_key(&v.id) {
            // the head doesn't say this
            y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "why", &words, color, 6) + GAP;
        }
        // what gets it on first, then the way to the VM itself
        let mut all: Vec<(&str, &str, Tone, Act)> = vec![];
        if let Some(word) = verb {
            out.sure(&install(&v.id));
            all.push((if word == "Retry" { "refresh" } else { "download" }, word, Tone::Main, install(&v.id)));
        }
        if let Some(m) = here {
            if runs && matches!(w, What::Update(_) | What::Failed(_)) {
                all.push(("stop", "Stop it", Tone::Danger, STOP));
            }
            all.push(("show", "Open", if all.is_empty() { Tone::Main } else { Tone::Plain }, Act::Edit(m.id.clone())));
        }
        if !all.is_empty() {
            let gap = 12.0;
            let wide = (at.w - gap * (all.len() - 1) as f32) / all.len() as f32;
            for (i, (symbol, word, tone, act)) in all.into_iter().enumerate() {
                button(cx, out, rect(at.x + i as f32 * (wide + gap), y, wide, 56.0), symbol, word, tone, act);
            }
            y += 56.0 + GAP + 4.0;
        }
        y += self.text(cx, out, Rect { y, ..at }, v);
        if !v.missing.is_empty() && !matches!(w, What::Has(_)) {
            let fix = "belongs to mothershipOS: update the phone's mothershipOS";
            let row = |m| Row { symbol: "warning", title: m, sub: fix, color: Some(t.text.warn), ..Row::default() };
            let all: Vec<(&str, Row)> = v.missing.iter().map(|m| (m.as_str(), row(m))).collect();
            y += rows(cx, out, Rect { y, ..at }, "Missing on this phone", &all);
        }
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            a if *a == RELOAD => self.desk.load(fx),
            a if *a == ADDRESS => fx.sheet(Address::new(cx.model.store.as_ref().map_or("", |s| &s.url))),
            Act::Of("install", id) => self.desk.install(id, fx),
            a if *a == STOP => {
                let name = self.title(cx);
                fx.sheet(Question {
                    symbol: "stop",
                    title: format!("Stop {name}?"),
                    text: "Everything that is open in it is closed. Then it can be updated.".into(),
                    verb: "Stop",
                    tone: Tone::Danger,
                    act: Act::Page("stop-yes"),
                });
            }
            Act::Page("stop-yes") => fx.acts.push(Act::Stop(self.id.clone())),
            _ => {}
        }
    }

    fn worked(&mut self, _cx: &Cx, line: &str, key: &str, r: &Result<Value, String>, _fx: &mut Fx) -> bool {
        key == self.id && self.desk.worked(line, key, r)
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        self.desk.answer(cx, name, r, fx);
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        self.desk.tick(cx, false, fx);
        None
    }
}

// ------------------------------------------------ its address

/// letters in an address, as mothershipd takes it
const URL_MAX: usize = 263;

struct Address {
    was: String,
    url: Field,
    typing: bool,
    busy: bool,
    refused: Option<String>,
}

/// By mothershipd's rules; None: fine.
fn wrong(url: &str) -> Option<&'static str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    match rest {
        _ if url.is_empty() => None,
        None => Some("It has to begin with https:// or http://."),
        Some(r) if r.is_empty() || r.starts_with('/') => Some("The server's name is missing."),
        Some(r) if r.len() >= 256 => Some("It is too long."),
        Some(r) if !r.chars().all(|c| c.is_ascii_alphanumeric() || "-._~:/[]%".contains(c)) => Some("There is a character in it that no address has."),
        Some(_) => None,
    }
}

impl Address {
    fn new(url: &str) -> Address {
        Address { was: url.into(), url: Field::new(url, URL_MAX), typing: false, busy: false, refused: None }
    }

    fn text(&self) -> String {
        self.url.text().trim().trim_end_matches('/').to_string()
    }

    fn save(&mut self, fx: &mut Fx) {
        let url = self.text();
        if self.busy {
            return;
        }
        if url == self.was {
            fx.close = true;
            return;
        }
        self.refused = wrong(&url).map(String::from);
        if self.refused.is_none() {
            self.busy = true;
            fx.ask(Op::StoreSet { url }, "set");
        }
    }

    fn stop_typing(&mut self, fx: &mut Fx) {
        if std::mem::take(&mut self.typing) {
            fx.wish(Wish::Keyboard(None));
        }
    }
}

impl Page for Address {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y + 4.0;
        y += vmpage::heading(cx, out, "store-address", "Store address", Rect { y, ..at }) + 14.0;
        let some = !self.url.text().is_empty();
        let w = at.w - if some { 58.0 } else { 0.0 };
        let h = entry(cx, out, rect(at.x, y, w, 0.0), "", &self.url, "store-url", "mothershipOS's own store", self.typing, Act::Page("field"));
        if some {
            round_button(cx, out, rect(at.right() - 48.0, y + (h - 48.0) / 2.0, 48.0, 48.0), "close", Act::Page("empty"));
        }
        y += h + 10.0;
        let (text, color) = match &self.refused {
            Some(e) => (e.as_str(), t.text.error),
            None if self.text().starts_with("http://") => ("With http:// anybody on the way can change what you install. Use https:// if the server has it.", t.text.warn),
            None => ("The server of a VM store. Left empty, it is mothershipOS's own.", t.text.dim),
        };
        y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "address-hint", text, color, 4) + 18.0;
        let wide = (at.w - 12.0) / 2.0;
        button(cx, out, rect(at.x, y, wide, 56.0), "", "Cancel", Tone::Plain, Act::Page("cancel"));
        let save = rect(at.x + wide + 12.0, y, wide, 56.0);
        if self.busy {
            busy(cx, out, save.center());
        } else {
            button(cx, out, save, "", "Save", Tone::Main, Act::Page("save"));
        }
        y + 56.0 + 4.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("field") => {
                self.typing = true;
                fx.wish(Wish::Keyboard(Some(Kind::Url)));
            }
            Act::Page("empty") => {
                self.url = Field::new("", URL_MAX);
                self.refused = None;
            }
            Act::Page("cancel") => fx.close = true,
            Act::Page("save") => self.save(fx),
            _ => {}
        }
    }

    fn typed(&mut self, _cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if !self.typing {
            return false;
        }
        if *i == Input::Key(Key::Enter) {
            self.save(fx);
            return true;
        }
        self.refused = None;
        self.url.input(i)
    }

    fn back(&mut self, _cx: &Cx, fx: &mut Fx) -> bool {
        let typing = self.typing;
        self.stop_typing(fx);
        typing
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        if name == "set" {
            self.busy = false;
            match r {
                // the page below sees the new address and reads the list again
                Ok(_) => fx.close = true,
                Err(e) => self.refused = Some(plain(&e)),
            }
        }
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.stop_typing(fx);
    }
}

pub fn shots() -> Vec<Shot> {
    let sim = |s: &str| crate::sim::Sim::new(s);
    let store = |name, scene: &str| Shot::new(name, Place::Store).sim(sim(scene));
    let vm = |name, id: &str| Shot::new(name, Place::StoreVm(id.into()));
    vec![
        store("page-store", "states"),
        store("page-store-work", "3").then(1.6, Do::Act(install("debian"))).end(6.0),
        store("page-store-many", "many"),
        store("page-store-errors", "errors").then(1.6, Do::Act(install("debian"))),
        store("page-store-offline", "offline"),
        store("page-store-down", "down"),
        store("page-store-slow", "slow").end(2.5),
        Shot::new("page-store-search", Place::StoreSearch("phone".into())),
        Shot::new("page-store-nothing", Place::StoreSearch("windows".into())),
        store("page-store-failed", "3").then(1.6, Do::Act(install("alpine"))).then(8.0, Do::Act(RELOAD)),
        store("page-store-address", "3").then(1.6, Do::Act(ADDRESS)),
        store("page-store-address-wrong", "3").then(1.6, Do::Act(ADDRESS)).then(2.4, Do::Act(Act::Page("empty"))).then(2.5, Do::Act(Act::Page("field")))
            .then(2.6, Do::Type("store.example.org")).then(5.0, Do::Act(Act::Page("save"))).end(6.0),
        vm("page-store-vm", "debian"),
        vm("page-store-vm-lacks", "postmarket"),
        vm("page-store-vm-work", "sailfish").then(1.6, Do::Act(install("sailfish"))).end(6.0),
        vm("page-store-vm-installed", "pixelos"),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ui::tests::{Run, targets};

    fn open(scene: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::Store);
        r
    }

    fn vm(scene: &str, id: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::StoreVm(id.into()));
        r
    }

    fn installs(r: &Run) -> Vec<String> {
        r.sent().into_iter().filter_map(|o| if let Op::StoreInstall { vm } = o { Some(vm) } else { None }).collect()
    }

    fn lists(r: &Run) -> usize {
        r.asked_for(|o| *o == Op::StoreList)
    }

    #[test]
    fn it_shows_what_is_new_what_has_an_update_and_what_is_here() {
        let mut r = open("states");
        for s in ["Updates", "5.0 to 5.1", "New", "Alpine", "Installed", "16.0, up to date", "store.example"] {
            assert!(r.says(s), "{s} {:?}", r.texts());
        }
        assert!(r.has(install("sailfish")) && !r.has(install("pixelos")) && r.has(install("alpine")));
        assert!(!r.has(install("postmarket")) && r.says("Needs qemu-img"), "what can't be installed has no button");
        assert_eq!(lists(&r), 1);
        targets(&r, "store");
    }

    #[test]
    fn an_install_fills_up_says_how_far_it_is_and_ends_where_it_was() {
        let mut r = open("3");
        r.tap(install("debian"));
        assert_eq!(installs(&r), ["debian"]);
        assert!(!r.has(install("debian")));
        let f = r.pass(4.0);
        assert!(r.says("%, ") && r.says("of 700 MB"), "{:?}", r.texts());
        let levels: Vec<f32> = f.scene.unwrap().items.iter().filter_map(|i| if let Item::Glass(g) = i { g.fill.as_ref().map(|f| f.level) } else { None }).collect();
        assert!(levels.len() == 1 && levels[0] > 0.1 && levels[0] < 0.9, "{levels:?}");
        r.pass(5.5);
        assert!(r.says("installing: "), "{:?}", r.texts());
        r.pass(5.0);
        assert!(r.says("13.1, up to date") && r.has(show("debian")), "{:?}", r.texts());
        let at = |r: &mut Run, s: &str| r.texts().iter().position(|t| t == s).unwrap();
        assert!(at(&mut r, "New") < at(&mut r, "Debian") && at(&mut r, "Debian") < at(&mut r, "Installed"), "it didn't jump away");
        r.tap(RELOAD);
        r.pass(1.0);
        assert!(at(&mut r, "Debian") > at(&mut r, "Installed"), "until the list is read again");
    }

    #[test]
    fn a_broken_download_says_why_in_words_and_can_be_tried_again() {
        let mut r = open("3");
        r.tap(install("alpine"));
        r.pass(7.0);
        assert!(r.says("The connection broke off.") && !r.says("(18)"), "{:?}", r.texts());
        r.tap(install("alpine"));
        assert_eq!(installs(&r), ["alpine", "alpine"]);
    }

    #[test]
    fn what_is_refused_is_said_in_its_row_by_name_and_not_as_a_toast() {
        let mut r = open("many");
        r.act(install("workstation"));
        r.pass(1.0);
        r.at(&show("workstation"));
        assert!(r.says("Not enough space") && r.app.toast.is_none(), "{:?}", r.texts());
        assert!(r.has(install("workstation")), "it can be tried again");
        assert_eq!(about("pixelos is running: stop it first", "pixelos", "PixelOS"), "PixelOS is running: stop it first.");
    }

    /// Three taps at one place, `gap` s from one to the next.
    fn three(r: &mut Run, p: Vec2, gap: f64) {
        for _ in 0..3 {
            r.app.input(Input::Down(p), r.now);
            r.pass(0.03);
            r.app.input(Input::Up(p), r.now);
            r.pass(gap - 0.03);
        }
        r.pass(1.5);
    }

    const GAPS: [f64; 5] = [0.05, 0.1, 0.2, 0.3, 0.5];

    #[test]
    fn taps_that_open_a_page_install_nothing_on_it() {
        for place in [Place::Store, Place::StoreVm("debian".into())] {
            for gap in GAPS {
                let mut r = Run::new("3");
                r.go(place.clone());
                let p = r.at(&install("debian")).center();
                r.key(Key::Back);
                r.pass(1.5);
                // the button lies where the finger opened the page
                r.act(Act::Go(place.clone()));
                r.frame();
                three(&mut r, p, gap);
                assert!(installs(&r).is_empty(), "{place:?}, every {gap} s");
                r.tap(install("debian"));
                assert_eq!(installs(&r), ["debian"], "a tap that is meant counts: {place:?}, {gap} s, {:?}", r.place());
            }
        }
    }

    #[test]
    fn three_taps_on_install_update_or_retry_are_one() {
        for gap in GAPS {
            for (scene, id, wait) in [("3", "debian", 0.0), ("states", "sailfish", 0.0), ("3", "alpine", 8.0)] {
                let mut r = open(scene);
                if wait > 0.0 {
                    r.tap(install(id));
                    r.pass(wait);
                    assert!(r.says("Retry"), "{:?}", r.texts());
                }
                let before = installs(&r).len();
                let p = r.at(&install(id)).center();
                r.pass(1.0);
                three(&mut r, p, gap);
                assert_eq!(installs(&r).len(), before + 1, "{id}, every {gap} s");
            }
        }
    }

    #[test]
    fn taps_on_stop_it_only_open_its_question() {
        for gap in GAPS {
            let mut r = vm("states", "pixelos");
            let mut st = r.app.model.store.clone().unwrap();
            st.updates.push("pixelos".into());
            r.app.feed.store(st);
            r.app.dirty = true;
            r.pass(1.0);
            let p = r.at(&STOP).center();
            r.pass(1.0);
            three(&mut r, p, gap);
            assert!(!r.sent().iter().any(|o| matches!(o, Op::VmStop { .. })), "every {gap} s");
        }
    }

    #[test]
    fn two_installs_are_asked_one_after_the_other() {
        let mut r = open("slow");
        r.pass(4.0);
        r.act(install("debian"));
        r.act(install("alpine"));
        r.act(install("debian"));
        r.pass(1.0);
        assert_eq!(installs(&r), ["debian"]);
        r.pass(3.0);
        assert_eq!(installs(&r), ["debian", "alpine"]);
    }

    #[test]
    fn an_install_that_waits_its_turn_is_asked_for_also_when_the_page_was_left() {
        let mut r = open("slow");
        r.pass(4.0);
        r.act(install("debian"));
        r.act(install("alpine"));
        r.pass(0.5);
        r.key(Key::Back);
        r.pass(8.0);
        assert!(r.place().is_none());
        assert_eq!(installs(&r), ["debian", "alpine"]);
    }

    #[test]
    fn an_update_of_a_running_vm_says_it_has_to_be_stopped_and_how() {
        let mut r = vm("states", "pixelos");
        let mut st = r.app.model.store.clone().unwrap();
        st.updates.push("pixelos".into());
        st.installed.insert("pixelos".into(), "15.2".into());
        r.app.feed.store(st);
        r.app.dirty = true;
        r.pass(0.5);
        assert!(r.says("stop it first") && !r.has(install("pixelos")), "{:?}", r.texts());
        targets(&r, "a VM with an update that runs");
        r.tap(STOP);
        r.pass(1.0);
        assert!(r.sheet() && !r.sent().contains(&Op::VmStop { vm: "pixelos".into() }), "a question first");
        r.tap(Act::Page("yes"));
        assert!(r.sent().contains(&Op::VmStop { vm: "pixelos".into() }));
        r.pass(4.0);
        assert!(r.has(Act::Edit("pixelos".into())));
    }

    #[test]
    fn what_blocks_an_install_grows_in_above_the_list_and_leads_to_the_self_check() {
        let mut r = Run::new("3");
        r.act(Act::Go(Place::Store));
        let (mut last, mut way) = (None::<f32>, 0.0);
        for _ in 0..300 {
            r.now += 1.0 / 60.0;
            r.frame();
            let y = r.find(&SEARCH).map(|h| h.rect.y).and_then(|top| Some(r.find(&install("debian"))?.rect.y - top));
            if let (Some(y), Some(l)) = (y, last) {
                assert!((y - l).abs() < 16.0, "a leap from {l} to {y}");
                way += y - l;
            }
            last = y.or(last);
        }
        assert!(r.says("Needs attention") && r.says("can't be") && way > 40.0, "{way} {:?}", r.texts());
        assert!(!r.says("Running VMs") && !r.says("can't start"), "only what concerns installs");
        r.tap(SEARCH);
        r.write("deb");
        r.pass(0.5);
        assert!(!r.says("Needs attention"), "not in the way of what was searched for");
        r.tap(CLEAR_SEARCH);
        r.key(Key::Back);
        r.pass(0.5);
        r.tap(Act::Go(Place::Check));
        r.pass(1.0);
        assert_eq!(r.place(), Some(Place::Check));
    }

    #[test]
    fn the_search_filters_everywhere_and_opens_filled_in() {
        let mut r = Run::new("3");
        r.go(Place::StoreSearch("  GNOME ".into()));
        assert!(r.says("Ubuntu") && !r.says("Debian") && r.app.wishes().is_empty(), "no keyboard by itself");
        r.tap(CLEAR_SEARCH);
        assert!(r.says("Debian"));
        r.tap(SEARCH);
        r.write("nothing like it");
        assert!(r.says("Nothing found for"));
        r.key(Key::Back);
        assert!(r.place().is_some(), "only the keyboard goes");
        r.key(Key::Back);
        r.pass(1.0);
        assert!(r.place().is_none());
    }

    #[test]
    fn a_store_out_of_reach_none_set_and_no_answer_are_three_things() {
        let mut r = open("offline");
        assert!(r.says("Can't reach the store") && r.says("offline") && !r.says("(6)"), "{:?}", r.texts());
        r.tap(RELOAD);
        assert_eq!(lists(&r), 2);
        r.app.feed.shop(StoreList { error: Some("no store set".into()), ..StoreList::default() });
        r.app.dirty = true;
        r.pass(0.5);
        assert!(r.says("No store is set") && r.has(ADDRESS), "{:?}", r.texts());
        let mut r = open("down");
        assert!(r.says("mothershipOS's service") && !r.has(RELOAD) && !r.says("No store"), "{:?}", r.texts());
        assert_eq!(lists(&r), 0);
        let mut desk = Desk::default();
        let r = open("3");
        let cx = Cx { model: &r.app.model, theme: &r.app.theme, m: r.app.metrics, now: 1.0, dt: 0.0, presses: &[], touch: Default::default() };
        desk.answer(&cx, "list", Err("mothershipd restarted".into()), &mut Fx::default());
        let mut out = Out::default();
        trouble(&cx, &mut out, rect(0.0, 0.0, 360.0, 0.0), &desk);
        assert!(out.items.iter().any(|i| matches!(i, Item::Text(t) if t.text == "The store wasn't asked")));
    }

    #[test]
    fn a_wrong_address_is_refused_in_the_sheet_and_a_new_one_reads_the_list_again() {
        let mut r = open("3");
        r.tap(ADDRESS);
        r.pass(1.0);
        assert!(r.sheet());
        targets(&r, "address");
        let typed = |r: &mut Run, s: &str| {
            r.tap(Act::Page("empty"));
            r.tap(Act::Page("field"));
            r.write(s);
            r.key(Key::Enter);
        };
        typed(&mut r, "ftp://store.example.org");
        assert!(r.says("It has to begin with") && r.app.toast.is_none());
        assert_eq!(r.asked_for(|o| matches!(o, Op::StoreSet { .. })), 0);
        typed(&mut r, "http://store.example.org/");
        r.pass(1.0);
        assert!(r.sent().contains(&Op::StoreSet { url: "http://store.example.org".into() }));
        assert!(!r.sheet() && lists(&r) == 2 && r.says("store.example.org"), "{:?}", r.texts());
        r.tap(ADDRESS);
        r.pass(1.0);
        r.tap(Act::Page("empty"));
        r.tap(Act::Page("save"));
        assert!(r.sent().contains(&Op::StoreSet { url: String::new() }), "empty: mothershipOS's own");
    }

    #[test]
    fn before_the_store_was_read_nothing_is_called_up_to_date() {
        let mut r = open("3");
        let mut st = r.app.model.store.clone().unwrap();
        st.checked = 0;
        r.app.feed.store(st);
        r.app.dirty = true;
        r.pass(0.5);
        assert!(r.says("the store wasn't read yet") && !r.says("up to date") && !r.says("Looked for updates"), "{:?}", r.texts());
    }

    #[test]
    fn addresses_by_mothershipds_rules() {
        for ok in ["", "http://192.0.2.1:8080", "https://vms.example.org/store"] {
            assert_eq!(wrong(ok), None, "{ok}");
        }
        for bad in ["file:///etc/passwd", "http://", "http://a b", "http:///x", "store.example.org"] {
            assert!(wrong(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn a_size_nobody_knows_is_not_said() {
        let v = Entry { name: "X".into(), summary: "A thing.".into(), ..Entry::default() };
        let mut r = open("many");
        let cx = Cx { model: &r.app.model, theme: &r.app.theme, m: r.app.metrics, now: 1.0, dt: 0.0, presses: &[], touch: Default::default() };
        assert_eq!(Desk::default().words(&cx, &v, &What::New).0, "A thing");
        assert!(!r.says("1 MB"));
        assert_eq!((amount(430 << 20, 700 << 20), amount(1 << 30, 3 << 30)), ("430 of 700 MB".into(), "1.0 of 3.0 GB".into()));
    }

    #[test]
    fn a_long_list_draws_what_is_seen_and_rests() {
        let mut r = open("many");
        let f = r.pass(3.0);
        assert!(matches!(f.next, Next::At(t) if t - r.now > 9.0), "{:?}", f.next);
        let rows = |r: &mut Run| r.texts().iter().filter(|t| t.starts_with("Lab system")).count();
        assert!(rows(&mut r) < 14, "{}", rows(&mut r));
        r.at(&ADDRESS);
        assert!(r.says("Lab system 40"));
    }

    #[test]
    fn progress_is_asked_every_two_seconds_only_while_something_is_at_work_and_seen() {
        let mut r = open("3");
        let asked = |r: &Run| r.asked_for(|o| *o == Op::StoreStatus);
        let before = asked(&r);
        r.pass(8.0);
        assert!(asked(&r) <= before + 1, "the minute's at most");
        r.act(install("debian"));
        let before = asked(&r);
        r.pass(6.0);
        assert!((2..=4).contains(&(asked(&r) - before)));
        r.app.feed.topic(mship_core::api::Topic::Handover, json!({"holders": {"display": "/x/pixelos"}, "assoc": {}}));
        r.app.dirty = true;
        r.frame();
        let before = asked(&r);
        r.pass(5.0);
        assert_eq!(asked(&r), before);
    }

    #[test]
    fn a_page_of_a_vm_has_its_description_and_the_way_to_it() {
        let mut r = vm("3", "debian");
        assert!(r.says("13.1") && r.says("700 MB to download") && r.says("A plain Debian"), "{:?}", r.texts());
        targets(&r, "debian");
        r.tap(install("debian"));
        assert_eq!(installs(&r), ["debian"]);
        let mut r = vm("3", "postmarket");
        assert!(r.says("qemu-img") && r.says("belongs to mothershipOS") && !r.has(install("postmarket")), "{:?}", r.texts());
        let mut r = vm("3", "pixelos");
        r.tap(Act::Edit("pixelos".into()));
        r.pass(1.0);
        assert!(r.sheet());
        let mut r = vm("3", "gone");
        assert!(r.says("doesn't have this VM"), "{:?}", r.texts());
    }

    #[test]
    fn an_answer_that_comes_after_the_page_was_left_hurts_nobody() {
        let mut r = Run::new("slow");
        r.act(Act::Go(Place::Store));
        r.pass(1.0);
        r.key(Key::Back);
        r.pass(6.0);
        assert!(r.place().is_none() && r.app.toast.is_none());
        r.go(Place::StoreVm("debian".into()));
        assert!(r.says("700 MB"), "what it brought is there for the next page");
    }
}
