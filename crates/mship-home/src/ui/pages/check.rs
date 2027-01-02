//! The self check (`check.run`, mship-check): is everything there to install and run VMs and to give them hardware? The
//! problems first, by what the user wants to do, each with what it stops and its fix; then the hardware tests' results; then,
//! folded, what can't be told, what this phone doesn't have and what is in order. [`Notice`] is what other pages say of it:
//! the problems of one VM, or of installing.

use std::collections::HashSet;

use mship_core::api::Op;
use mship_core::check::{Item, Report, State, TestResult};
use mship_liquid::geom::{Color, Rect, rect, vec2};
use mship_liquid::scene::Face;
use serde_json::Value;

use crate::sample::local_date;
use crate::ui::cards::{GAP, Row, Tail, bar, calm, card, hair, heading, para, row, rows};
use crate::ui::kit::{Act, Cx, Fx, Out, Tone, button};
use crate::ui::layout;
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// How bad it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Good,
    /// all that is needed is there
    Smaller,
    Broken,
}

/// The first line and the one below it.
fn summary(r: &Report) -> (Verdict, String, String) {
    let failed = r.failed_tests().count();
    let (missing, blocking) = (r.count(State::Missing), r.blocking().count() + failed);
    let mut rest = vec![format!("{} in order", r.count(State::Ok))];
    if missing + failed > blocking {
        rest.insert(0, count(missing + failed - blocking, "smaller thing", "smaller things"));
    }
    if r.count(State::NotHere) > 0 {
        rest.push(format!("{} not on this phone", r.count(State::NotHere)));
    }
    let rest = rest.join(" · ");
    match (blocking, missing) {
        (0, 0) => (Verdict::Good, "Everything is there".into(), rest),
        (0, _) => (Verdict::Smaller, "Everything needed is there".into(), rest),
        (b, _) => (Verdict::Broken, count(b, "thing doesn't work", "things don't work"), rest),
    }
}

/// A hardware contract's class as a person says it; else the title of the check's area for it.
fn class_title<'a>(class: &'a str, r: &'a Report) -> &'a str {
    match class {
        "display" => "Screen",
        "touch" => "Touchscreen",
        "display-power" => "Screen on and off",
        "gpu" => "Graphics",
        c => {
            let area = match c {
                "audio" => "sound",
                "bt" => "bluetooth",
                "modem" => "cellular",
                "gnss" => "location",
                "camera" => "cameras",
                "net-shared" => "internet",
                "keys" => "buttons",
                c => c,
            };
            r.areas.iter().find(|a| a.id == area).map_or(c, |a| a.title.as_str())
        }
    }
}

/// The areas with something missing, those where something is blocked first; in each the blocking ones first.
fn problems(r: &Report) -> Vec<(String, Vec<&Item>)> {
    let mut all: Vec<(String, Vec<&Item>)> = r.areas.iter().map(|a| (a.title.clone(), r.problems(&a.id))).collect();
    // an area this version has no name for
    let mut other: Vec<&Item> = r.items.iter().filter(|i| i.state == State::Missing && !r.areas.iter().any(|a| a.id == i.area)).collect();
    other.sort_by_key(|i| !i.blocks);
    all.push(("Other".into(), other));
    all.retain(|(_, p)| !p.is_empty());
    all.sort_by_key(|(_, p)| !p[0].blocks);
    all
}

/// The symbol and the colour of one that is missing.
fn mark(cx: &Cx, blocks: bool) -> (&'static str, Color) {
    if blocks { ("warning", cx.theme.text.error) } else { ("info", cx.theme.text.warn) }
}

/// A word over a text, under an opened row.
fn fact(cx: &Cx, out: &mut Out, at: Rect, who: &str, word: &str, text: &str) -> f32 {
    let t = cx.theme;
    let x = at.x + 38.0;
    let head = layout::Line::new(&cx.m, word, vec2(x, at.y), Face::Bold, t.text.small_dot);
    out.line("fact", who, &head, calm(t.text.normal));
    let ls = layout::lines(&cx.m, text, vec2(x, at.y + head.size.y + 2.0), Face::Small, t.text.small_dot, at.w - 40.0, 12);
    out.lines("fact-text", who, &ls, calm(t.text.bright));
    head.size.y + 2.0 + ls.iter().map(|l| l.size.y).sum::<f32>() + 10.0
}

const FOLDS: [(State, &str, &str, &str); 3] = [
    (State::Unknown, "unknown", "Can't tell", "only trying it shows"),
    (State::NotHere, "not-here", "Not on this phone", "nothing to repair"),
    (State::Ok, "ok", "In order", ""),
];

#[derive(Default)]
enum Run {
    /// not asked yet: the page is new
    #[default]
    Wanted,
    Asked,
    Done(Box<Report>),
    Failed(String),
}

#[derive(Default)]
pub struct Check {
    run: Run,
    /// problems that were opened or closed by hand: what blocks is open at first, the rest closed
    turned: HashSet<String>,
    /// folds of the rest that are open, by their name
    unfolded: HashSet<String>,
}

impl Check {
    pub fn new() -> Check {
        Check::default()
    }

    fn start(&mut self, fx: &mut Fx) {
        self.run = Run::Asked;
        fx.ask(Op::CheckRun, "check");
    }

    fn checking(cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        card(cx, out, at, |out, at| {
            let l = layout::Line::new(&cx.m, "Checking…", vec2(at.x + 2.0, at.y + 14.0), Face::Bold, t.text.name_dot);
            out.line("check-title", "", &l, cx.ink(t.text.bright));
            let y = at.y + 14.0 + l.size.y + 14.0;
            bar(cx, out, rect(at.x, y, at.w, 22.0), None, t.text.normal);
            y + 22.0 + 12.0 - at.y
        }) + GAP
    }

    fn failed(cx: &Cx, out: &mut Out, at: Rect, why: &str) -> f32 {
        let t = cx.theme;
        card(cx, out, at, |out, at| {
            let mut y = at.y;
            let head = Row { symbol: "warning", title: "The check didn't run", color: Some(t.text.error), ..Row::default() };
            y += row(cx, out, rect(at.x, y, at.w, 0.0), "failed", &head);
            y += para(cx, out, rect(at.x + 2.0, y, at.w - 4.0, 0.0), "why", why, t.text.dim, 6) + 12.0;
            button(cx, out, rect(at.x, y, at.w, 48.0), "refresh", "Try again", Tone::Main, Act::Page("again"));
            y + 48.0 + 8.0 - at.y
        }) + GAP
    }

    /// The first line: all good, or how much doesn't work.
    fn verdict(cx: &Cx, out: &mut Out, at: Rect, r: &Report) -> f32 {
        let t = cx.theme;
        let (verdict, title, rest) = summary(r);
        let (symbol, color) = match verdict {
            Verdict::Good => ("check", t.text.bright),
            Verdict::Smaller => ("info", t.text.warn),
            Verdict::Broken => ("warning", t.text.error),
        };
        card(cx, out, at, |out, at| {
            out.symbol(symbol, rect(at.x + 2.0, at.y + 14.0, 34.0, 34.0), color, 1.0);
            let mut ls = layout::lines(&cx.m, &title, vec2(at.x + 48.0, at.y + 12.0), Face::Bold, t.text.name_dot, at.w - 50.0, 3);
            let tall: f32 = ls.iter().map(|l| l.size.y).sum();
            // one line sits beside the middle of the symbol
            ls.iter_mut().for_each(|l| l.pos.y += ((38.0 - tall) / 2.0).max(0.0));
            out.lines("check-title", "", &ls, cx.ink(color));
            let y = at.y + 12.0 + tall.max(38.0) + 8.0;
            let h = para(cx, out, rect(at.x + 2.0, y, at.w - 4.0, 0.0), "check-rest", &rest, t.text.dim, 3);
            y + h + 10.0 - at.y
        }) + GAP
    }

    fn open(&self, i: &Item) -> bool {
        i.blocks != self.turned.contains(&i.id)
    }

    fn area(&self, cx: &Cx, out: &mut Out, at: Rect, title: &str, items: &[&Item]) -> f32 {
        let head = heading(cx, out, at, title);
        let h = card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
            let mut y = at.y;
            for (n, i) in items.iter().enumerate() {
                if n > 0 {
                    hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                }
                let (symbol, color) = mark(cx, i.blocks);
                let open = self.open(i);
                let act = Act::Of("item", i.id.clone());
                let chevron = if open { "chevron-up" } else { "chevron-down" };
                let r = Row {
                    symbol,
                    title: &i.title,
                    sub: &i.stops,
                    tail: Tail::Round(chevron, &act),
                    act: Some(&act),
                    color: Some(color),
                    sub_lines: 4,
                    ..Row::default()
                };
                y += row(cx, out, rect(at.x, y, at.w, 0.0), &i.id, &r);
                if !open {
                    continue;
                }
                let names: Vec<String> = i.vms.iter().map(|v| cx.model.vm(v).map_or(v.clone(), |m| m.name.clone())).collect();
                let names = names.join(", ");
                let facts = [("Found", i.detail.as_str()), ("Needed", i.need.as_str()), ("Fix", i.fix.as_str()), ("Matters to", names.as_str())];
                for (word, text) in facts.into_iter().filter(|(_, text)| !text.is_empty()) {
                    y += fact(cx, out, rect(at.x, y, at.w, 0.0), &format!("{}/{word}", i.id), word, text);
                }
            }
            y - at.y
        });
        head + h + GAP
    }

    fn tests(cx: &Cx, out: &mut Out, at: Rect, r: &Report) -> f32 {
        let t = cx.theme;
        let Some(tests) = &r.tests else {
            let sub = "The checks above only look whether everything is there. These tests send data through each piece of hardware.";
            let row = Row { symbol: "info", title: "Not run yet", sub, sub_lines: 6, ..Row::default() };
            return rows(cx, out, at, "Hardware tests", &[("never", row)]);
        };
        let mut classes: Vec<_> = tests.classes.iter().collect();
        classes.sort_by_key(|c| (c.result != TestResult::Fail, c.result != TestResult::Manual, c.class.clone()));
        let mut y = at.y + heading(cx, out, at, "Hardware tests");
        let when = format!("Run on {}", local_date(tests.time));
        y += para(cx, out, rect(at.x + 6.0, y - 4.0, at.w - 12.0, 0.0), "when", &when, t.text.dim, 2) + 4.0;
        let texts: Vec<(String, &str, Option<Color>)> = classes
            .iter()
            .map(|c| {
                let (symbol, word, color) = match c.result {
                    TestResult::Pass => ("check", "works", None),
                    TestResult::Fail => ("warning", "fails", Some(t.text.error)),
                    TestResult::NotHere => ("close", "not on this phone", Some(t.text.dim)),
                    TestResult::Manual => ("eye", "to be tried by hand", None),
                    TestResult::Unknown => ("info", "no result", Some(t.text.dim)),
                };
                let sub = if c.text.is_empty() { word.to_string() } else { format!("{word}: {}", c.text) };
                (sub, symbol, color)
            })
            .collect();
        let list: Vec<(&str, Row)> = classes
            .iter()
            .zip(&texts)
            .map(|(c, (sub, symbol, color))| {
                let row = Row { symbol, title: class_title(&c.class, r), sub, color: *color, sub_lines: 4, ..Row::default() };
                (c.class.as_str(), row)
            })
            .collect();
        y += rows(cx, out, rect(at.x, y, at.w, 0.0), "", &list);
        y - at.y
    }

    /// What is not a problem, folded.
    fn rest(&self, cx: &Cx, out: &mut Out, at: Rect, r: &Report) -> f32 {
        let folds: Vec<_> = FOLDS.iter().filter(|f| r.count(f.0) > 0).collect();
        if folds.is_empty() {
            return 0.0;
        }
        let head = heading(cx, out, at, "The rest");
        let h = card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
            let mut y = at.y;
            for (n, &&(state, name, word, says)) in folds.iter().enumerate() {
                if n > 0 {
                    hair(cx, out, rect(at.x + 2.0, y, at.w - 2.0, 0.0));
                }
                let open = self.unfolded.contains(name);
                let act = Act::Of("fold", name.into());
                let title = format!("{word} ({})", r.count(state));
                let chevron = if open { "chevron-up" } else { "chevron-down" };
                let fold = Row { title: &title, sub: says, tail: Tail::Round(chevron, &act), act: Some(&act), ..Row::default() };
                y += row(cx, out, rect(at.x, y, at.w, 0.0), name, &fold);
                if !open {
                    continue;
                }
                // by area, as the areas are listed
                let places = r.areas.iter().flat_map(|a| r.items.iter().filter(move |i| i.area == a.id && i.state == state).map(move |i| (a, i)));
                for (a, i) in places {
                    let under = if state == State::Ok || i.detail.is_empty() { a.title.clone() } else { format!("{} · {}", a.title, i.detail) };
                    let line = Row { symbol: "dot", title: &i.title, sub: &under, calm: true, sub_lines: 3, ..Row::default() };
                    y += row(cx, out, rect(at.x, y, at.w, 0.0), &i.id, &line);
                }
            }
            y - at.y
        });
        head + h + GAP
    }
}

impl Page for Check {
    fn title(&self, _cx: &Cx) -> String {
        "Self check".into()
    }

    fn action(&self, _cx: &Cx) -> Option<(&'static str, Act)> {
        Some(("refresh", Act::Page("again")))
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let at_y = |y: f32| rect(at.x, y, at.w, 0.0);
        let r = match &self.run {
            Run::Wanted | Run::Asked => return Check::checking(cx, out, at),
            Run::Failed(why) => return Check::failed(cx, out, at, why),
            Run::Done(r) => r,
        };
        let mut y = at.y;
        y += Check::verdict(cx, out, at_y(y), r);
        for (title, items) in problems(r) {
            y += self.area(cx, out, at_y(y), &title, &items);
        }
        y += Check::tests(cx, out, at_y(y), r);
        y += self.rest(cx, out, at_y(y), r);
        y - at.y
    }

    fn tick(&mut self, _cx: &Cx, fx: &mut Fx) -> Option<f64> {
        // runs on opening, and only then by itself
        if matches!(self.run, Run::Wanted) {
            self.start(fx);
        }
        None
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("again") if !matches!(self.run, Run::Asked) => self.start(fx),
            Act::Of("item", id) => flip(&mut self.turned, id),
            Act::Of("fold", name) => flip(&mut self.unfolded, name),
            _ => {}
        }
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, _fx: &mut Fx) {
        if name != "check" {
            return;
        }
        self.run = match r.and_then(|v| serde_json::from_value::<Report>(v).map_err(|_| "mothershipd's answer can't be read".into())) {
            Ok(r) => Run::Done(Box::new(r)),
            Err(e) => Run::Failed(e),
        };
    }
}

fn flip(set: &mut HashSet<String>, name: &str) {
    if !set.remove(name) {
        set.insert(name.into());
    }
}

/// What the self check says about one VM (its pages) or about installing (the store): a card with a row for each problem,
/// nothing when there is none; a tap opens the self check. Asked once for the page that holds it: call [`Notice::ask`] from
/// its `tick`, give it the page's answers ([`Notice::answer`]) and draw it.
pub struct Notice {
    /// None: installing
    vm: Option<String>,
    asked: bool,
    found: Vec<Item>,
}

impl Notice {
    /// For a VM's pages: what no VM can run without, and what this one misses.
    pub fn of_vm(id: &str) -> Notice {
        Notice { vm: Some(id.into()), asked: false, found: vec![] }
    }

    /// For the store: what blocks an install.
    pub fn of_install() -> Notice {
        Notice { vm: None, asked: false, found: vec![] }
    }

    pub fn ask(&mut self, fx: &mut Fx) {
        if !std::mem::replace(&mut self.asked, true) {
            fx.ask(Op::CheckRun, "notice");
        }
    }

    /// True: the answer was the notice's. Without a report there is nothing to say.
    pub fn answer(&mut self, name: &str, r: &Result<Value, String>) -> bool {
        if name != "notice" {
            return false;
        }
        let Some(r) = r.as_ref().ok().and_then(|v| serde_json::from_value::<Report>(v.clone()).ok()) else { return true };
        let found: Vec<&Item> = match &self.vm {
            Some(id) => r.blocking().filter(|i| i.area == "run" && i.vms.is_empty()).chain(r.for_vm(id)).collect(),
            None => r.blocking().filter(|i| i.area == "install").collect(),
        };
        self.found = found.into_iter().cloned().collect();
        true
    }

    /// At x, y, w. Returns its height with the gap below it.
    pub fn draw(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let act = Act::Go(Place::Check);
        let list: Vec<(&str, Row)> = self
            .found
            .iter()
            .map(|i| {
                let (symbol, color) = mark(cx, i.blocks);
                let row = Row { symbol, title: &i.title, sub: &i.stops, tail: Tail::Go, act: Some(&act), color: Some(color), sub_lines: 4, ..Row::default() };
                (i.id.as_str(), row)
            })
            .collect();
        rows(cx, out, at, "Needs attention", &list)
    }
}

pub fn shots() -> Vec<Shot> {
    use crate::sim::Sim;
    let up = || Do::Swipe(vec2(150.0, 640.0), vec2(0.0, -600.0), 0.1);
    let check = |name| Shot::new(name, Place::Check).end(4.0);
    vec![
        check("page-check"),
        Shot::new("page-check-running", Place::Check).end(1.3),
        check("page-check-more").then(2.5, Do::Swipe(vec2(150.0, 640.0), vec2(0.0, -430.0), 0.4)).end(5.0),
        check("page-check-rest")
            .then(2.5, Do::Act(Act::Of("fold", "unknown".into())))
            .then(3.0, up())
            .then(3.5, up())
            .then(4.0, up())
            .end(6.0),
        check("page-check-bare").sim(Sim::new("bare")),
        check("page-check-down").sim(Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use mship_core::check::{Area, ClassTest, HandleTests};
    use mship_liquid::scene::Next;

    use super::*;
    use crate::sim::Sim;
    use crate::ui::tests::{NIO, Run as Ui};

    fn runs(r: &Ui) -> usize {
        r.asked_for(|o| *o == Op::CheckRun)
    }

    fn opened(scene: &str) -> Ui {
        let mut r = Ui::with(Sim::new(scene), NIO);
        r.go(Place::Check);
        r.pass(1.0);
        r
    }

    fn item(id: &str, area: &str, state: State, blocks: bool) -> Item {
        Item { id: id.into(), area: area.into(), title: id.into(), state, blocks, ..Item::default() }
    }

    fn report(items: Vec<Item>) -> Report {
        let area = |id: &str| Area { id: id.into(), title: id.to_uppercase(), icon: String::new() };
        Report { areas: vec![area("install"), area("run")], items, ..Report::default() }
    }

    #[test]
    fn the_first_line_says_how_bad_it_is() {
        let ok = item("a", "run", State::Ok, false);
        assert_eq!(summary(&report(vec![ok.clone()])), (Verdict::Good, "Everything is there".into(), "1 in order".into()));
        let small = item("b", "run", State::Missing, false);
        let (v, title, rest) = summary(&report(vec![ok, small.clone(), item("n", "run", State::NotHere, false)]));
        assert_eq!((v, title.as_str()), (Verdict::Smaller, "Everything needed is there"));
        assert_eq!(rest, "1 smaller thing · 1 in order · 1 not on this phone");
        let bad = item("c", "run", State::Missing, true);
        assert_eq!(summary(&report(vec![bad.clone(), small])).1, "1 thing doesn't work");
        let mut r = report(vec![bad]);
        r.tests = Some(HandleTests { time: 0, classes: vec![ClassTest { class: "audio".into(), result: TestResult::Fail, ..Default::default() }] });
        assert_eq!(summary(&r).1, "2 things don't work", "a failed test counts");
    }

    #[test]
    fn what_blocks_comes_first_and_an_unknown_area_is_not_lost() {
        let r = report(vec![
            item("i.small", "install", State::Missing, false),
            item("r.small", "run", State::Missing, false),
            item("r.bad", "run", State::Missing, true),
            item("x", "new-area", State::Missing, false),
        ]);
        let p = problems(&r);
        let all: Vec<(&str, Vec<&str>)> = p.iter().map(|(t, i)| (t.as_str(), i.iter().map(|i| i.id.as_str()).collect())).collect();
        assert_eq!(all, [("RUN", vec!["r.bad", "r.small"]), ("INSTALL", vec!["i.small"]), ("Other", vec!["x"])]);
    }

    #[test]
    fn it_runs_once_on_opening_and_again_when_asked() {
        let mut r = Ui::new("3");
        r.act(Act::Go(Place::Check));
        r.pass(0.5);
        assert!(r.says("Checking") && runs(&r) == 1);
        r.tap(Act::Page("again"));
        assert_eq!(runs(&r), 1, "not while it runs");
        r.pass(8.0);
        assert!(r.says("don't work") && r.says("In order") && runs(&r) == 1, "never by itself again");
        r.tap(Act::Page("again"));
        assert_eq!(runs(&r), 2);
        assert!(r.says("Checking"));
        r.pass(2.0);
        assert!(r.says("don't work"));
        assert!(!matches!(r.pass(3.0).next, Next::Now), "at rest nothing is drawn");
    }

    #[test]
    fn what_blocks_is_open_and_the_rest_opens_by_a_tap() {
        let mut r = opened("3");
        assert!(r.says("Finding cameras") && r.says("Needed") && r.says("cam is not installed"));
        assert!(r.says("Free space") && !r.says("7.2 GB free"), "a smaller thing is folded");
        r.tap(Act::Of("item", "install.space".into()));
        r.pass(0.5);
        assert!(r.says("7.2 GB free") && r.says("remove a VM"));
        r.tap(Act::Of("item", "install.space".into()));
        r.pass(0.5);
        assert!(!r.says("7.2 GB free"));
    }

    #[test]
    fn the_tests_and_the_rest() {
        let mut r = opened("3");
        assert!(r.says("Run on ") && r.says("January") && r.says("Touchscreen") && r.says("to be tried"));
        assert!(r.says("Can't tell (2)") && !r.says("No changes besides"));
        r.tap(Act::Of("fold", "unknown".into()));
        r.pass(0.5);
        assert!(r.says("No changes besides"));
        let bare = opened("bare").texts().join(" ");
        assert!(bare.contains("Not on this phone ("), "{bare}");
    }

    #[test]
    fn a_check_that_did_not_run_can_be_tried_again() {
        let mut r = opened("down");
        assert!(r.says("The check didn't run"));
        r.tap(Act::Page("again"));
        r.pass(1.0);
        assert_eq!(runs(&r), 2);
    }

    #[test]
    fn an_answer_that_comes_after_the_page_was_left_is_dropped() {
        let mut r = Ui::new("3");
        r.act(Act::Go(Place::Check));
        r.pass(0.3);
        r.tap(Act::Back);
        r.pass(3.0);
        assert_eq!((runs(&r), r.place()), (1, None));
    }

    #[test]
    fn a_notice_has_the_problems_of_a_vm_or_of_installing() {
        let bad = item("run.disk", "run", State::Missing, true);
        let mut mine = item("sound.own", "sound", State::Missing, false);
        mine.vms = vec!["pixelos".into()];
        let mut other = item("sound.other", "sound", State::Missing, true);
        other.vms = vec!["ubuntu".into()];
        let r = report(vec![bad, mine, other, item("install.tool", "install", State::Missing, true), item("install.nice", "install", State::Missing, false)]);
        let answer = Ok(serde_json::to_value(&r).unwrap());
        let ids = |mut n: Notice| {
            assert!(!n.answer("else", &answer) && n.answer("notice", &answer));
            n.found.iter().map(|i| i.id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(Notice::of_vm("pixelos")), ["run.disk", "sound.own"]);
        assert_eq!(ids(Notice::of_install()), ["install.tool"]);
        let mut n = Notice::of_install();
        let mut fx = Fx::default();
        n.ask(&mut fx);
        n.ask(&mut fx);
        assert_eq!(fx.asks.len(), 1, "once");
        n.answer("notice", &Err("gone".into()));
        assert!(n.found.is_empty());
    }

    #[test]
    fn a_class_is_named_as_a_person_says_it() {
        let mut r = report(vec![]);
        r.areas.push(Area { id: "sound".into(), title: "Sound".into(), icon: String::new() });
        // by the check's area for it, and as it is when there is none
        let names = (class_title("display", &r), class_title("audio", &r), class_title("run", &r), class_title("nfc", &r));
        assert_eq!(names, ("Screen", "Sound", "RUN", "nfc"));
    }
}
