//! The screen: how bright, how large everything on it, when it goes off, what the phone does then.
//!
//! Brightness is topic `host` (always subscribed); the rest is `power.status`, asked every few seconds while the page is seen.
//! The size of text and buttons is the UI's own choice ([`crate::keep`]): it takes the place of the old shell's "interface
//! scale" and needs nobody.

use std::collections::BTreeMap;

use mship_core::api::Op;
use mship_core::status::PowerStatus;
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::{Face, Ink};
use serde_json::Value;

use crate::keep::Size;
use crate::ui::cards::{GAP, Moves, Row, Tail, busy, card, choice, hair, heading, para, row, rows, slider};
use crate::ui::kit::{Act, Cx, Fx, Out, Tone, button};
use crate::ui::layout::Line;
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// s after which the screen goes off; 0: never
const TIMEOUTS: [u64; 6] = [15, 30, 60, 120, 300, 0];
/// a slider under the finger is sent this often at most (s)
const EVERY: f64 = 0.12;
/// how often `power.status` is asked (s)
const POLL: f64 = 4.0;

/// The brightness between the finger, the requests and the topic.
#[derive(Default)]
struct Light {
    /// set here: it counts until the topic says something new
    mine: Option<u32>,
    /// the topic's, as last looked at
    host: Option<u32>,
    dragging: bool,
    /// what this drag has sent last, and when anything was
    sent: Option<u32>,
    at: Option<f64>,
    /// waits for its turn
    queued: Option<u32>,
    /// requests not answered yet
    open: u32,
}

impl Light {
    fn shown(&self) -> Option<u32> {
        self.mine.or(self.host)
    }

    fn learn(&mut self, cx: &Cx) {
        let host = cx.model.host.as_ref().map(|h| h.brightness).filter(|&b| b > 0);
        if host != self.host {
            self.host = host;
            if !self.dragging && self.open == 0 && self.queued.is_none() {
                self.mine = None;
            }
        }
    }

    fn send(&mut self, percent: u32, now: f64, fx: &mut Fx) {
        (self.sent, self.at, self.queued) = (Some(percent), Some(now), None);
        self.open += 1;
        fx.ask(Op::BrightnessSet { percent }, "brightness");
    }

    /// When the next one may go.
    fn turn(&self) -> f64 {
        self.at.map_or(0.0, |t| t + EVERY)
    }
}

#[derive(Default)]
pub struct Display {
    light: Light,
    status: Option<PowerStatus>,
    /// a `power.status` is on its way
    polling: bool,
    next: f64,
    /// why the last one failed
    unread: Option<String>,
    /// switches and the timeout asked for, not answered yet
    pending: BTreeMap<&'static str, u64>,
    turning_off: bool,
    /// which request was refused, and why
    refused: Option<(&'static str, String)>,
    moves: Moves,
}

/// "45 s", "5 min", "never"
fn lasts(s: u64) -> String {
    match s {
        0 => "never".into(),
        s if s.is_multiple_of(3600) => format!("{} h", s / 3600),
        s if s.is_multiple_of(60) => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// mothershipd's last sleep decision in words: what it is about, and who.
fn awake(sleepd: &str) -> (&'static str, String) {
    // "sleep allowed", "sleep blocked: <who>: <why>[; ...]", "suspend", each maybe followed by " · floors {..}"
    let line = sleepd.split(" · ").next().unwrap_or("").trim();
    if line.is_empty() {
        return ("Sleep", "idle".into());
    }
    if line == "suspend" {
        return ("Sleep", "going to sleep".into());
    }
    if line == "sleep allowed" {
        return ("Nothing keeps it awake", "With the screen off, the phone sleeps.".into());
    }
    let Some(blockers) = line.strip_prefix("sleep blocked: ") else { return ("Sleep", line.into()) };
    let (mut all, mut screen) = (vec![], false);
    for b in blockers.split("; ") {
        match b.split_once(": ") {
            // the phone's own reasons
            Some(("mothershipOS", why)) => {
                for w in why.split(", ") {
                    match w {
                        // it is on while this is read: only worth a word when there is nothing else
                        "screen on" => screen = true,
                        "sleep disabled in Settings" => all.push("sleep is switched off".into()),
                        "external display connected" => all.push("a monitor is connected".into()),
                        "charging to the charge limit" => all.push("it charges up to the limit".into()),
                        "USB dev link" => all.push("a PC on USB".into()),
                        other => all.push(other.into()),
                    }
                }
            }
            Some((who, "active" | "idle" | "screen_off")) => all.push(who.to_string()),
            Some((who, "unknown")) => all.push(format!("{who} (hasn't said)")),
            _ => all.push(b.into()),
        }
    }
    match (all.is_empty(), screen) {
        (true, true) => ("Only the screen keeps it awake", "With the screen off, the phone sleeps.".into()),
        (true, false) => ("Nothing keeps it awake", String::new()),
        _ => ("Kept awake by", all.join(", ")),
    }
}

impl Display {
    pub fn new() -> Display {
        Display::default()
    }

    /// Why nothing of `power.status` can be changed now.
    fn dead(&self, cx: &Cx) -> Option<String> {
        match &self.status {
            _ if !cx.model.connected => Some("mothershipd is not running".into()),
            None => Some(self.unread.clone().unwrap_or_else(|| "waiting for mothershipd".into())),
            Some(_) => None,
        }
    }

    /// A setting as it is shown: what was asked for while that is on its way.
    fn value(&self, key: &str) -> u64 {
        let set = self.status.as_ref().map(|s| &s.conf);
        self.pending.get(key).copied().unwrap_or_else(|| {
            set.map_or(0, |c| match key {
                "screen_timeout" => c.screen_timeout,
                "sleep" => c.sleep.into(),
                "stay_awake_usb" => c.stay_awake_usb.into(),
                _ => c.double_tap_wake.into(),
            })
        })
    }

    fn refusal(&self, cx: &Cx, out: &mut Out, at: Rect, whats: &[&str]) -> f32 {
        let Some((what, why)) = self.refused.as_ref().filter(|(w, _)| whats.contains(w)) else { return 0.0 };
        let word = if *what == "screen" { "Not done" } else { "Not changed" };
        para(cx, out, at, what, &format!("{word}: {why}"), cx.theme.text.error, 4) + 8.0
    }

    fn brightness(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        if !cx.model.connected {
            let r = Row { symbol: "brightness", title: "Brightness", sub: "mothershipd is not running", dead: true, ..Row::default() };
            return rows(cx, out, at, "", &[("brightness", r)]);
        }
        let shown = self.light.shown();
        let mut h = card(cx, out, at, |out, at| {
            out.symbol("brightness", rect(at.x + 2.0, at.y + 17.0, 22.0, 22.0), t.text.normal, 1.0);
            let title = Line::new(&cx.m, "Brightness", vec2(at.x + 38.0, 0.0), Face::Bold, t.text.body_dot);
            let y = at.y + 28.0 - title.size.y / 2.0;
            out.line("heading", "brightness", &Line { pos: vec2(title.pos.x, y), ..title }, cx.ink(t.text.normal));
            let value = shown.map_or("–".to_string(), |p| format!("{p} %"));
            let v = Line::new(&cx.m, &value, vec2(0.0, 0.0), Face::Bold, t.text.title_dot * 0.72);
            let pos = vec2(at.right() - v.size.x, at.y + 28.0 - v.size.y / 2.0);
            out.line("hero", "brightness", &Line { pos, ..v }, Ink { color: t.text.bright, glow: t.text.glow, wet: 1.0 });
            let k = shown.map_or(0.5, |p| (p.clamp(1, 100) - 1) as f32 / 99.0);
            slider(cx, out, rect(at.x, at.y + 56.0, at.w, 52.0), k, &Act::Page("brightness"));
            112.0
        });
        h += self.refusal(cx, out, rect(at.x + 6.0, at.y + h + 8.0, at.w - 12.0, 0.0), &["brightness"]);
        h + GAP
    }

    /// The UI's own: how large it draws everything.
    fn size(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let head = heading(cx, out, at, "Size of text and buttons");
        let options = Size::ALL.map(|s| (s.name(), Act::Of("size", s.name().into())));
        let chosen = Size::ALL.iter().position(|&s| s == cx.model.size).unwrap_or(1);
        let k = self.moves.to(cx, out, "size", chosen as f32);
        choice(cx, out, rect(at.x, at.y + head, at.w, 48.0), &options, k);
        head + 48.0 + GAP
    }

    fn timeout(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        const TITLE: &str = "Turn the screen off after";
        if let Some(why) = self.dead(cx) {
            let r = Row { symbol: "clock", title: TITLE, sub: &why, dead: true, sub_lines: 3, ..Row::default() };
            return rows(cx, out, at, "", &[("timeout", r)]);
        }
        let set = self.status.as_ref().map_or(0, |s| s.conf.screen_timeout);
        let shown = self.value("screen_timeout");
        // another value than these is shown where it belongs, as it is
        let mut all = TIMEOUTS.to_vec();
        all.extend([set, shown]);
        all.sort_unstable_by_key(|&s| if s == 0 { u64::MAX } else { s });
        all.dedup();
        let words: Vec<String> = all.iter().map(|&s| lasts(s)).collect();
        let options: Vec<(&str, Act)> = words.iter().zip(&all).map(|(w, s)| (w.as_str(), Act::Of("timeout", s.to_string()))).collect();
        let head = heading(cx, out, at, TITLE);
        if self.pending.contains_key("screen_timeout") {
            busy(cx, out, vec2(at.right() - 20.0, at.y + (head - 8.0) / 2.0));
        }
        let mut y = at.y + head;
        let chosen = all.iter().position(|&s| s == shown).unwrap_or(0);
        let k = self.moves.to(cx, out, "timeout", chosen as f32);
        choice(cx, out, rect(at.x, y, at.w, 48.0), &options, k);
        y += 48.0 + 8.0;
        y += self.refusal(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), &["screen_timeout"]);
        y + GAP - 8.0 - at.y
    }

    fn off_now(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        if !cx.model.connected {
            return 0.0;
        }
        let word = if self.turning_off { "Turning off…" } else { "Turn screen off now" };
        button(cx, out, rect(at.x, at.y, at.w, 52.0), "display", word, Tone::Plain, Act::Page("off"));
        let below = rect(at.x + 6.0, at.y + 60.0, at.w - 12.0, 0.0);
        52.0 + self.refusal(cx, out, below, &["screen"]) + GAP
    }

    /// The switches of what happens while the screen is off.
    fn then(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let Some(s) = &self.status else { return 0.0 };
        if !cx.model.connected {
            return 0.0;
        }
        let gestures = !s.wake_gestures.is_empty();
        let sleeps = self.value("sleep") != 0;
        let mut all = vec![
            ("sleep", "sleep", "Sleep", "Once every VM agrees.", false),
            ("stay_awake_usb", "usb", "Stay awake on a PC", "Keeps the USB link (SSH) alive.", !sleeps),
        ];
        if gestures {
            all.push(("double_tap_wake", "touch", "Double tap to wake", "On mothershipOS's screen; a VM decides for its own.", false));
        }
        let mut knobs = vec![];
        for &(key, ..) in &all {
            let on = self.value(key) != 0;
            knobs.push(self.moves.flag(cx, out, key, on));
        }
        let acts: Vec<Act> = all.iter().map(|&(key, ..)| Act::Page(key)).collect();
        let list: Vec<(&str, Row)> = all
            .iter()
            .enumerate()
            .map(|(i, &(key, symbol, title, sub, dead))| {
                let sub = match () {
                    _ if self.pending.contains_key(key) => "one moment…",
                    _ if dead => "Matters only while sleep is on.",
                    _ => sub,
                };
                (key, Row { symbol, title, sub, tail: Tail::Switch(knobs[i]), act: Some(&acts[i]), dead, sub_lines: 3, ..Row::default() })
            })
            .collect();
        let h = rows(cx, out, at, "When the screen is off", &list);
        let below = rect(at.x + 6.0, at.y + h - GAP + 8.0, at.w - 12.0, 0.0);
        h + self.refusal(cx, out, below, &["sleep", "stay_awake_usb", "double_tap_wake"])
    }

    /// Who keeps it awake.
    fn now(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let Some(s) = &self.status else { return 0.0 };
        if !cx.model.connected {
            return 0.0;
        }
        let (title, who) = awake(&s.sleepd);
        let votes = Act::Go(Place::Votes);
        let r = Row { symbol: "sleep", title, sub: &who, tail: Tail::Go, act: Some(&votes), sub_lines: 5, ..Row::default() };
        let slept = match s.suspends {
            0 => "It hasn't slept since it started.".to_string(),
            1 => "It slept once since it started.".to_string(),
            n => format!("It slept {n} times since it started."),
        };
        let key = "The power key turns the screen off and on. Hold it for the power menu.";
        let head = heading(cx, out, at, "Right now");
        // on glass: the bare background's lights are too bright for quiet text
        let h = card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
            let mut y = at.y + row(cx, out, at, "awake", &r);
            hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
            let inner = |y: f32| rect(at.x + 2.0, y, at.w - 4.0, 0.0);
            y += 10.0;
            if let Some(why) = &self.unread {
                y += para(cx, out, inner(y), "unread", &format!("This may be old: {why}"), t.text.error, 3) + 8.0;
            }
            y += para(cx, out, inner(y), "slept", &slept, t.text.dim, 2) + 8.0;
            y += para(cx, out, inner(y), "power-key", key, t.text.dim, 3) + 8.0;
            y - at.y
        });
        head + h
    }
}

impl Page for Display {
    fn title(&self, _cx: &Cx) -> String {
        "Display".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        self.light.learn(cx);
        let mut y = at.y;
        y += self.brightness(cx, out, at);
        y += self.size(cx, out, Rect { y, ..at });
        y += self.timeout(cx, out, Rect { y, ..at });
        y += self.off_now(cx, out, Rect { y, ..at });
        y += self.then(cx, out, Rect { y, ..at });
        y += self.now(cx, out, Rect { y, ..at });
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        if let Act::Of("size", name) = a {
            fx.size = Size::named(name);
            return;
        }
        if !cx.model.connected {
            return;
        }
        if *a == Act::Page("off") {
            if !std::mem::replace(&mut self.turning_off, true) {
                self.refused = None;
                fx.ask(Op::ScreenSet { on: false }, "screen");
            }
            return;
        }
        if self.status.is_none() {
            return;
        }
        let (key, value, word) = match a {
            Act::Of("timeout", s) => {
                let Ok(s) = s.parse::<u64>() else { return };
                ("screen_timeout", s, s.to_string())
            }
            Act::Page(key @ ("sleep" | "stay_awake_usb" | "double_tap_wake")) => {
                if *key == "stay_awake_usb" && self.value("sleep") == 0 {
                    return;
                }
                let on = self.value(key) == 0;
                (*key, on.into(), if on { "on" } else { "off" }.to_string())
            }
            _ => return,
        };
        if self.pending.contains_key(key) || self.value(key) == value {
            return;
        }
        self.pending.insert(key, value);
        self.refused = None;
        fx.ask(Op::PowerSet { key: key.into(), value: word }, key);
    }

    fn slide(&mut self, cx: &Cx, a: &Act, k: f32, end: bool, fx: &mut Fx) {
        if *a != Act::Page("brightness") || !cx.model.connected {
            return;
        }
        let percent = 1 + (k.clamp(0.0, 1.0) * 99.0).round() as u32;
        if self.refused.as_ref().is_some_and(|r| r.0 == "brightness") {
            self.refused = None;
        }
        self.light.mine = Some(percent);
        self.light.dragging = !end;
        if self.light.sent == Some(percent) {
            self.light.queued = None;
        } else if end || cx.now >= self.light.turn() {
            self.light.send(percent, cx.now, fx);
        } else {
            self.light.queued = Some(percent);
        }
        if end {
            self.light.sent = None;
        }
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, _fx: &mut Fx) {
        if name == "brightness" {
            self.light.open = self.light.open.saturating_sub(1);
            if let Err(e) = r {
                // back to what the phone says
                (self.light.mine, self.light.queued, self.light.sent) = (None, None, None);
                self.refused = Some((name, e));
            }
            return;
        }
        if name == "screen" {
            self.turning_off = false;
            if let Err(e) = r {
                self.refused = Some((name, e));
            }
            return;
        }
        let status = r.and_then(|v| serde_json::from_value::<PowerStatus>(v).map_err(|_| "mothershipd's answer can't be read".into()));
        if name == "status" {
            self.polling = false;
            match status {
                Ok(s) => (self.status, self.unread) = (Some(s), None),
                Err(e) => self.unread = Some(e),
            }
            return;
        }
        self.pending.remove(name);
        match status {
            Ok(s) => self.status = Some(s),
            Err(e) => self.refused = Some((name, e)),
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        self.light.learn(cx);
        if !cx.model.connected {
            (self.polling, self.next) = (false, 0.0);
            return None;
        }
        if !self.polling && cx.now >= self.next {
            (self.polling, self.next) = (true, cx.now + POLL);
            fx.ask(Op::PowerStatus, "status");
        }
        // the slider's last value goes even while the finger rests
        if let Some(percent) = self.light.queued.filter(|_| cx.now >= self.light.turn()) {
            self.light.send(percent, cx.now, fx);
        }
        let poll = (!self.polling).then_some(self.next);
        let slid = self.light.queued.map(|_| self.light.turn());
        [poll, slid].into_iter().flatten().reduce(f64::min)
    }

    fn closed(&mut self, fx: &mut Fx) {
        if let Some(percent) = self.light.queued.take() {
            fx.ask(Op::BrightnessSet { percent }, "");
        }
    }
}

pub fn shots() -> Vec<Shot> {
    use crate::sim::Sim;
    let lower = || Do::Swipe(vec2(200.0, 600.0), vec2(0.0, -500.0), 0.25);
    let slide = || Do::Slide(Act::Page("brightness"), 0.85);
    let shot = |name| Shot::new(name, Place::Display);
    vec![
        shot("page-display"),
        shot("page-display-large").then(1.5, Do::Tap(Act::Of("size", "large".into()))),
        shot("page-display-small").then(1.5, Do::Tap(Act::Of("size", "small".into()))),
        shot("page-display-lower").then(1.5, lower()),
        shot("page-display-bare").sim(Sim::new("bare")).then(1.5, lower()),
        shot("page-display-down").sim(Sim::new("down")),
        shot("page-display-errors").sim(Sim::new("errors")).then(1.5, slide()).then(2.5, Do::Tap(Act::Of("timeout", "300".into()))),
        shot("page-display-slow").sim(Sim::new("slow")).then(5.0, Do::Tap(Act::Of("timeout", "300".into()))).end(6.0),
    ]
}

#[cfg(test)]
mod tests {
    use mship_liquid::scene::Next;

    use super::*;
    use crate::input::Input;
    use crate::keep::Keep;
    use crate::ui::keyboard::Lang;
    use mship_liquid::theme::Theme;
    use crate::sim::Sim;
    use crate::ui::Ask;
    use crate::ui::tests::{NIO, Run, targets};

    fn open(scene: &str) -> Run {
        let mut r = Run::with(Sim::new(scene), NIO);
        r.go(Place::Display);
        r
    }

    fn brightness(r: &Run) -> Vec<u32> {
        r.sent().into_iter().filter_map(|o| if let Op::BrightnessSet { percent } = o { Some(percent) } else { None }).collect()
    }

    fn sets(r: &Run) -> Vec<(String, String)> {
        r.sent().into_iter().filter_map(|o| if let Op::PowerSet { key, value } = o { Some((key, value)) } else { None }).collect()
    }

    fn polls(r: &Run) -> usize {
        r.asked_for(|o| *o == Op::PowerStatus)
    }

    fn timeout(s: &str) -> Act {
        Act::Of("timeout", s.into())
    }

    fn the_slider() -> Act {
        Act::Page("brightness")
    }

    /// A finger on the slider from 0 to `to` in `s` seconds, and left there: where it is.
    fn drag(r: &mut Run, to: f32, s: f64) -> mship_liquid::geom::Vec2 {
        r.at(&the_slider());
        let h = r.find(&the_slider()).unwrap();
        let (t, y) = (h.slide.unwrap(), h.rect.center().y);
        let at = |k: f32| vec2(t.x + t.w * k, y);
        r.app.input(Input::Down(at(0.0)), r.now);
        let n = (s * 60.0) as u32;
        for i in 1..=n {
            r.pass(1.0 / 60.0 - 1e-9);
            r.app.input(Input::Move(at(to * i as f32 / n as f32)), r.now);
        }
        at(to)
    }

    #[test]
    fn brightness_is_sent_while_sliding_but_not_too_often_and_the_last_value_always() {
        let mut r = open("3");
        assert!(r.says("60 %"));
        let end = drag(&mut r, 1.0, 1.0);
        let during = brightness(&r).len();
        assert!((6..=10).contains(&during), "{during} in a second: {:?}", brightness(&r));
        r.app.input(Input::Up(end), r.now);
        r.pass(1.0);
        assert_eq!(brightness(&r).last(), Some(&100));
        assert!(r.says("100 %"));
        assert!(brightness(&r).len() <= during + 2);
    }

    #[test]
    fn a_finger_that_rests_gets_its_value_sent_too() {
        let mut r = open("3");
        drag(&mut r, 0.5, 0.2);
        r.pass(0.5);
        assert_eq!(brightness(&r).last(), Some(&51), "{:?}", brightness(&r));
    }

    #[test]
    fn brightness_set_elsewhere_shows_here() {
        let mut r = open("3");
        r.app.request(Op::BrightnessSet { percent: 23 }, Ask::Quiet);
        r.app.dirty = true;
        r.pass(1.0);
        assert!(r.says("23 %"), "{:?}", r.texts());
        // and after one's own too
        r.slide(the_slider(), 0.22, 1.0);
        r.app.request(Op::BrightnessSet { percent: 40 }, Ask::Quiet);
        r.app.dirty = true;
        r.pass(1.0);
        assert!(r.says("40 %"), "{:?}", r.texts());
    }

    #[test]
    fn every_timeout_is_sent_as_it_is() {
        let mut r = open("3");
        for s in ["15", "30", "120", "300", "0", "60"] {
            r.tap(timeout(s));
            r.pass(1.0);
            assert_eq!(sets(&r).last(), Some(&("screen_timeout".to_string(), s.to_string())));
        }
        assert_eq!(sets(&r).len(), 6);
        r.tap(timeout("60"));
        assert_eq!(sets(&r).len(), 6, "set already");
        targets(&r, "display");
    }

    #[test]
    fn a_timeout_that_is_not_offered_is_shown_as_it_is() {
        let mut r = open("3");
        r.app.request(Op::PowerSet { key: "screen_timeout".into(), value: "45".into() }, Ask::Quiet);
        r.pass(6.0);
        assert!(r.says("45 s") && r.has(timeout("45")), "{:?}", r.texts());
        assert!(["15", "30", "45", "60", "120", "300", "0"].iter().all(|s| r.find(&timeout(s)).is_some_and(|h| h.rect.w >= 48.0)));
        r.tap(timeout("30"));
        r.pass(1.0);
        assert!(!r.has(timeout("45")));
        assert_eq!([lasts(600), lasts(3600), lasts(90), lasts(0)], ["10 min", "1 h", "90 s", "never"]);
    }

    #[test]
    fn the_switches_send_on_and_off() {
        let mut r = open("3");
        for key in ["double_tap_wake", "stay_awake_usb", "sleep"] {
            r.tap(Act::Page(key));
            r.pass(1.0);
        }
        r.tap(Act::Page("sleep"));
        r.pass(1.0);
        let all = [("double_tap_wake", "off"), ("stay_awake_usb", "off"), ("sleep", "off"), ("sleep", "on")];
        assert_eq!(sets(&r), all.map(|(k, v)| (k.to_string(), v.to_string())));
    }

    #[test]
    fn staying_awake_on_a_pc_is_dead_while_sleep_is_off() {
        let mut r = open("3");
        r.tap(Act::Page("sleep"));
        r.pass(1.0);
        assert!(r.says("only while sleep is on") && !r.has(Act::Page("stay_awake_usb")));
        r.act(Act::Page("stay_awake_usb"));
        r.pass(1.0);
        assert_eq!(sets(&r).len(), 1);
    }

    #[test]
    fn a_phone_without_wake_gestures_has_no_double_tap() {
        let mut r = open("bare");
        assert!(r.says("Stay awake on a PC") && !r.says("Double tap") && !r.has(Act::Page("double_tap_wake")), "{:?}", r.texts());
    }

    #[test]
    fn the_screen_can_be_turned_off_at_once() {
        let mut r = open("3");
        r.tap(Act::Page("off"));
        r.pass(1.0);
        assert_eq!(r.asked_for(|o| *o == Op::ScreenSet { on: false }), 1);
    }

    #[test]
    fn refusals_are_said_where_they_were_asked_and_the_old_value_is_back() {
        let mut r = open("errors");
        r.slide(the_slider(), 0.6, 0.9);
        r.pass(1.0);
        assert!(r.says("60 %") && r.says("Not changed") && r.app.toast.is_none(), "{:?}", r.texts());
        r.tap(timeout("300"));
        r.pass(1.0);
        assert!(r.says("Read-only"), "{:?}", r.texts());
        r.tap(Act::Page("off"));
        r.pass(1.0);
        assert!(r.says("Not done") && r.says("Turn screen off now") && r.app.toast.is_none());
    }

    #[test]
    fn sleep_in_words() {
        let line = |s: &str| {
            let (a, b) = awake(s);
            format!("{a}: {b}")
        };
        assert_eq!(line("sleep blocked: mothershipOS: screen on"), "Only the screen keeps it awake: With the screen off, the phone sleeps.");
        assert_eq!(
            line("sleep blocked: PixelOS: active; mothershipOS: screen on, USB dev link; Ubuntu: unknown · floors {\"cpu\":\"high\"}"),
            "Kept awake by: PixelOS, a PC on USB, Ubuntu (hasn't said)"
        );
        assert_eq!(line("sleep blocked: mothershipOS: sleep disabled in Settings"), "Kept awake by: sleep is switched off");
        assert!(line("sleep allowed").starts_with("Nothing keeps it awake"));
        assert_eq!(line(""), "Sleep: idle");
        assert_eq!(line("suspend"), "Sleep: going to sleep");
        assert_eq!(line("something new"), "Sleep: something new");
    }

    #[test]
    fn it_says_who_keeps_the_phone_awake_and_leads_to_the_votes() {
        let mut r = open("3");
        assert!(r.says("Only the screen") && r.says("slept 3 times"), "{:?}", r.texts());
        r.tap(Act::Go(Place::Votes));
        r.pass(1.0);
        assert_eq!(r.place(), Some(Place::Votes));
    }

    #[test]
    fn it_asks_every_few_seconds_only_while_it_is_seen() {
        let mut r = open("3");
        let was = polls(&r);
        r.pass(8.2);
        assert_eq!(polls(&r), was + 2);
        let f = r.pass(1.0);
        assert!(matches!(f.next, Next::At(t) if t > r.now + 0.5), "at rest: {:?}", f.next);
        r.go(Place::Votes);
        let was = polls(&r);
        r.pass(12.0);
        assert_eq!(polls(&r), was, "covered");
        r.tap(Act::Back);
        r.pass(1.0);
        assert_eq!(polls(&r), was + 1);
    }

    #[test]
    fn a_late_answer_after_the_page_was_left_disturbs_nothing() {
        let mut r = open("slow");
        r.pass(4.0);
        r.tap(timeout("300"));
        r.tap(Act::Back);
        r.pass(6.0);
        assert!(r.place().is_none() && r.app.toast.is_none());
    }

    fn size(s: &str) -> Act {
        Act::Of("size", s.into())
    }

    #[test]
    fn the_size_of_text_and_buttons_changes_at_once_with_or_without_mothershipd() {
        for scene in ["3", "down"] {
            let mut r = open(scene);
            for (name, wide) in [("large", 350.0), ("small", 430.0), ("normal", 393.0)] {
                r.tap(size(name));
                r.pass(1.0);
                assert_eq!(r.app.width_dp().round(), wide, "{scene}: {name}");
                targets(&r, name);
            }
        }
    }

    #[test]
    fn a_theme_that_changes_keeps_the_chosen_size() {
        let mut r = open("3");
        r.tap(size("large"));
        r.pass(1.0);
        let mut theme = Theme::default();
        theme.layout.width_dp = 786.0;
        r.app.set_theme(theme);
        r.pass(1.0);
        assert_eq!(r.app.width_dp().round(), 700.0);
    }

    #[test]
    fn the_keyboards_language_is_there_after_a_restart() {
        let file = std::env::temp_dir().join(format!("mship-display-lang-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut r = open("3");
        r.app.set_keep(Keep::open(Some(file.clone())));
        r.pass(0.5);
        assert!(!file.exists(), "nothing was chosen");
        r.app.keyboard.set_lang(Lang::German);
        r.app.dirty = true;
        r.pass(0.5);
        let mut r = open("3");
        r.app.set_keep(Keep::open(Some(file.clone())));
        assert_eq!(r.app.keyboard.lang(), Lang::German);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn the_size_chosen_is_there_after_a_restart() {
        let file = std::env::temp_dir().join(format!("mship-display-size-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut r = open("3");
        r.app.set_keep(Keep::open(Some(file.clone())));
        r.tap(size("large"));
        r.pass(1.0);
        let mut r = open("3");
        r.app.set_keep(Keep::open(Some(file.clone())));
        r.pass(1.0);
        assert_eq!(r.app.width_dp().round(), 350.0);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn without_mothershipd_everything_is_dead_and_says_why() {
        let mut r = open("down");
        assert!(r.says("mothershipd is not") && !r.has(the_slider()) && !r.has(Act::Page("off")) && !r.has(timeout("30")), "{:?}", r.texts());
        assert_eq!(polls(&r), 0);
    }
}
