//! The battery: how full, what it does and why, where it stops charging, the charger and the cell.
//!
//! What it shows is the newest there is: topic `host` (always subscribed), or the answer to `battery.status` and `battery.set`.

use mship_core::api::Op;
use mship_core::status::{BatteryStatus, Charger};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::{Face, Fill, Glass, Ink, Item, Material, Next, Shape};
use serde_json::Value;

use crate::ui::cards::{GAP, Moves, PAD, RADIUS, Row, Tail, busy, card_glass, choice, heading, hero, para, rows};
use crate::ui::kit::{Act, CLEAR, Cx, Fx, Out};
use crate::ui::layout::lines;
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// the charge limits offered, %; another one that is set is shown between them
const LIMITS: [u32; 6] = [60, 70, 80, 85, 90, 100];
/// the big tile's least height
const BIG: f32 = 160.0;
/// one of the small tiles: room for its symbol, its name and two lines
const SMALL: f32 = 116.0;
/// the choice of the limit
const TALL: f32 = 56.0;

#[derive(Default)]
pub struct Battery {
    status: Option<BatteryStatus>,
    /// the topic's, as last looked at: only a change of it is news
    host: Option<BatteryStatus>,
    asked: bool,
    /// why it couldn't be read
    unread: Option<String>,
    /// asked for, not answered yet
    limit: Option<u32>,
    charging: Option<bool>,
    /// which request was refused, and why
    refused: Option<(&'static str, String)>,
    moves: Moves,
}

impl Battery {
    pub fn new() -> Battery {
        Battery::default()
    }

    fn learn(&mut self, cx: &Cx) {
        let Some(h) = cx.model.host.as_ref().map(|h| &h.battery) else { return };
        if self.host.as_ref() != Some(h) {
            (self.host, self.status, self.unread) = (Some(h.clone()), Some(h.clone()), None);
        }
    }

    /// Why charging can't be changed now.
    fn dead(&self, cx: &Cx) -> Option<&'static str> {
        match &self.status {
            _ if !cx.model.connected => Some("mothershipd is not running"),
            None => Some("waiting for the battery"),
            Some(b) if !b.present => Some("battery driver not loaded"),
            // mothershipd refuses both without it
            Some(b) if b.end_threshold.is_none() => Some("this battery's driver can't control charging"),
            Some(_) => None,
        }
    }

    /// The large tile: the charge stands in it, and moves while more comes in.
    fn big(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let b = self.status.as_ref().filter(|b| b.present);
        let percent = b.and_then(|b| b.capacity).map(|c| c.clamp(0, 100));
        let charging = cx.model.connected && b.is_some_and(filling);
        let value = percent.map_or("–".to_string(), |p| format!("{p} %"));
        let mut words = match (b, &self.status) {
            _ if !cx.model.connected => "mothershipd is not running".into(),
            (Some(b), _) => state(b),
            (None, Some(_)) => "battery driver not loaded".into(),
            (None, None) => self.unread.clone().unwrap_or_else(|| "waiting for the battery".into()),
        };
        if cx.model.connected && b.is_some() && percent.is_none() {
            words = format!("charge unknown, {words}");
        }
        let place = out.items.len();
        let symbol = match b {
            _ if charging => "bolt",
            Some(b) if plugged(b) => "charger",
            _ => "battery",
        };
        out.symbol(symbol, rect(at.x + PAD + 4.0, at.y + PAD, 30.0, 30.0), t.text.bright, 1.0);
        let h = hero(cx, out, rect(at.x + PAD + 4.0, at.y + 56.0, at.w - 2.0 * PAD - 8.0, 0.0), "battery", &value, &words);
        let h = (56.0 + h + PAD).max(BIG);
        let r = rect(at.x, at.y, at.w, h);
        // it moves only while charging, and only while it is seen
        let moves = charging && percent.is_some() && out.sees(r);
        let phase = if moves { (cx.now * t.motion.wave_speed as f64 * 0.6 % std::f64::consts::TAU) as f32 } else { 0.6 };
        if moves {
            out.due(Next::At(cx.now + 1.0 / 30.0));
        }
        let fill = percent.map(|p| Fill { level: p as f32 / 100.0, color: t.text.normal.alpha(0.24), phase, wave: t.motion.wave_height });
        let glass = Material { bevel: 16.0, ..card_glass(cx).mix(t.glass.on, 0.7) };
        let g = Glass { shapes: vec![Shape { rect: r, radius: RADIUS, tint: CLEAR }], melt: 0.0, material: glass, press: None, fill };
        out.items.insert(place, Item::Glass(g));
        h
    }

    /// The limit: one of a few, or why not. Returns the height with the gap below it.
    fn limit_part(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        if let Some(why) = self.dead(cx) {
            let r = Row { symbol: "battery", title: "Stop charging at", sub: why, dead: true, ..Row::default() };
            return rows(cx, out, at, "", &[("limit", r)]);
        }
        let Some(b) = &self.status else { return 0.0 };
        let (set, shown) = (b.conf.end_threshold, self.limit.unwrap_or(b.conf.end_threshold));
        let mut all = LIMITS.to_vec();
        all.extend([set, shown]);
        all.sort_unstable();
        all.dedup();
        let words: Vec<String> = all.iter().map(|&p| if p == 100 { "full".into() } else { format!("{p} %") }).collect();
        let options: Vec<(&str, Act)> = words.iter().zip(&all).map(|(w, p)| (w.as_str(), Act::Of("limit", p.to_string()))).collect();
        let mut y = at.y;
        let head = heading(cx, out, at, "Stop charging at");
        if self.limit.is_some() {
            busy(cx, out, vec2(at.right() - 20.0, y + (head - 8.0) / 2.0));
        }
        y += head;
        let chosen = all.iter().position(|&p| p == shown).unwrap_or(0);
        let k = self.moves.to(cx, out, "limit", chosen as f32);
        choice(cx, out, rect(at.x, y, at.w, TALL), &options, k);
        y += TALL + 8.0;
        y += self.refusal(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "limit");
        let why = "A battery kept below full lives longer. The charger also follows its temperature.";
        y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "limit-why", why, t.text.dim, 3);
        y + GAP - at.y
    }

    fn switch_part(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let dead = self.dead(cx);
        let on = self.charging.or(self.status.as_ref().map(|b| b.conf.charging)).unwrap_or(false);
        let k = self.moves.flag(cx, out, "charging", on && dead.is_none());
        let sub = match dead {
            Some(why) => why,
            None if self.charging.is_some() => "one moment…",
            None => "Off: the phone runs from the charger alone.",
        };
        let act = Act::Page("charging");
        let r = Row { symbol: "bolt", title: "Charging", sub, tail: Tail::Switch(k), act: Some(&act), dead: dead.is_some(), sub_lines: 3, ..Row::default() };
        let h = rows(cx, out, at, "", &[("charging", r)]);
        let below = rect(at.x + 6.0, at.y + h - GAP + 8.0, at.w - 12.0, 0.0);
        h + self.refusal(cx, out, below, "charging")
    }

    /// Why `what` wasn't done, where it was asked.
    fn refusal(&self, cx: &Cx, out: &mut Out, at: Rect, what: &str) -> f32 {
        let Some((_, why)) = self.refused.as_ref().filter(|(w, _)| *w == what) else { return 0.0 };
        para(cx, out, at, what, &format!("Not changed: {why}"), cx.theme.text.error, 4) + 8.0
    }

    /// The charger, the current, how warm and how worn; returns the height.
    fn now(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let Some(b) = self.status.as_ref().filter(|b| b.present) else { return 0.0 };
        let mut y = at.y;
        y += heading(cx, out, at, "Now");
        let all = [
            ("charger", "Charger", charger(b.charger.as_ref())),
            ("bolt", "Charging", current(b.charger.as_ref())),
            ("temperature", "Temperature", vec![format!("{:.1} °C", b.temp)]),
            ("battery", "Cell", cell(b)),
        ];
        let w = (at.w - 12.0) / 2.0;
        for (i, (symbol, title, value)) in all.iter().enumerate() {
            let r = rect(at.x + (w + 12.0) * (i % 2) as f32, y + (SMALL + 12.0) * (i / 2) as f32, w, SMALL);
            fact(cx, out, r, symbol, title, value);
        }
        y += 2.0 * SMALL + 12.0 + GAP;
        // `+ 0.0`: no "-0"
        let flow = format!("{:+.0} mA · {:.3} V", b.current + 0.0, b.voltage);
        let watts = format!("{:+.2} W", b.power + 0.0);
        let r = Row { symbol: "battery", title: "Power", sub: &flow, tail: Tail::Value(&watts), ..Row::default() };
        y += rows(cx, out, rect(at.x, y, at.w, 0.0), "", &[("power", r)]);
        y - at.y
    }
}

fn plugged(b: &BatteryStatus) -> bool {
    b.charger.as_ref().is_some_and(|c| c.online)
}

/// More goes in than out.
fn filling(b: &BatteryStatus) -> bool {
    b.status.as_deref() == Some("Charging") && b.current >= 0.0
}

/// What it does, and why when it should charge and doesn't.
fn state(b: &BatteryStatus) -> String {
    let off = plugged(b) && !b.conf.charging;
    match b.status.as_deref() {
        Some("Charging") if b.current < 0.0 => "plugged in, but using more than the charger supplies".into(),
        Some("Charging") if b.power.abs() >= 0.05 => format!("charging with {:.1} W", b.power.abs()),
        Some("Charging") => "charging".into(),
        Some("Full") => "full".into(),
        Some("Discharging" | "Not charging") if off => "plugged in, not charging: switched off".into(),
        Some("Discharging") => "on battery".into(),
        Some("Not charging") => {
            let (limit, there) = (b.conf.end_threshold, b.capacity.unwrap_or(0));
            let what = if b.charger.as_ref().is_some_and(|c| !c.online) { "not charging" } else { "plugged in, not charging" };
            // it starts again 5 % below the limit (mship-host)
            if limit < 100 && there + 5 >= limit.into() { format!("{what}: waits at the limit of {limit} %") } else { what.into() }
        }
        Some(other) => other.to_lowercase(),
        None => "state unknown".into(),
    }
}

/// A tile that only tells: as a hub's, but its name stands at one height whatever is below it, and nothing happens under the
/// finger. Each of `value` begins a line.
fn fact(cx: &Cx, out: &mut Out, r: Rect, symbol: &str, title: &str, value: &[String]) {
    let t = cx.theme;
    out.glass(r, RADIUS, CLEAR, Material { bevel: 16.0, ..card_glass(cx).mix(t.glass.on, 0.25) }, None);
    let (x, w) = (r.x + PAD, r.w - 2.0 * PAD);
    out.symbol(symbol, rect(x, r.y + PAD, 26.0, 26.0), t.text.normal, 1.0);
    let name = lines(&cx.m, title, vec2(x, r.y + PAD + 34.0), Face::Bold, t.text.body_dot, w, 1);
    out.lines("tile", title, &name, cx.ink(t.text.normal));
    let mut y = r.y + PAD + 36.0 + name.iter().map(|l| l.size.y).sum::<f32>();
    for (i, text) in value.iter().enumerate() {
        let ls = lines(&cx.m, text, vec2(x, y), Face::Small, t.text.small_dot, w, 3 - value.len().min(2));
        out.lines("tile-value", &format!("{title}/{i}"), &ls, Ink { color: t.text.bright, glow: 0.0, wet: 0.6 });
        y += ls.iter().map(|l| l.size.y).sum::<f32>();
    }
}

fn charger(c: Option<&Charger>) -> Vec<String> {
    let Some(c) = c else { return vec!["not reported".into()] };
    if !c.online {
        return vec!["not connected".into()];
    }
    let kind = match c.kind.as_deref() {
        Some("SDP") => "USB port (PC)",
        Some("CDP") => "USB charging port",
        Some("DCP") => "wall charger",
        Some("C") => "USB-C charger",
        Some(other) => other,
        None => "unknown",
    };
    vec![kind.into(), format!("{:.2} V, limit {} mA", c.voltage, c.input_limit_ma)]
}

fn current(c: Option<&Charger>) -> Vec<String> {
    match c {
        Some(c) if c.online && c.charge_current_ma == 0 => vec!["paused".into()],
        Some(c) if c.online => {
            let kind = c.charge_type.as_deref().map(str::to_lowercase).filter(|k| k != "n/a" && k != "unknown");
            [Some(format!("{} mA allowed", c.charge_current_ma)), kind].into_iter().flatten().collect()
        }
        _ => vec!["–".into()],
    }
}

fn cell(b: &BatteryStatus) -> Vec<String> {
    let health = b.health.as_ref().map(|h| format!("health {}", h.to_lowercase()));
    let size = (b.full_design_mah > 0).then(|| format!("{} mAh design", b.full_design_mah));
    let all: Vec<String> = [health, size].into_iter().flatten().collect();
    if all.is_empty() { vec!["not reported".into()] } else { all }
}

impl Page for Battery {
    fn title(&self, _cx: &Cx) -> String {
        "Battery".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        self.learn(cx);
        let mut y = at.y;
        y += self.big(cx, out, at) + GAP;
        y += self.limit_part(cx, out, Rect { y, ..at });
        y += self.switch_part(cx, out, Rect { y, ..at });
        y += self.now(cx, out, Rect { y, ..at });
        y - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        if self.dead(cx).is_some() {
            return;
        }
        let Some(conf) = self.status.as_ref().map(|b| b.conf.clone()) else { return };
        match a {
            Act::Of("limit", value) if self.limit.is_none() => {
                let Some(limit) = value.parse().ok().filter(|&l| l != conf.end_threshold) else { return };
                (self.limit, self.refused) = (Some(limit), None);
                fx.ask(Op::BatterySet { key: "end_threshold".into(), value: value.clone() }, "limit");
            }
            Act::Page("charging") if self.charging.is_none() => {
                (self.charging, self.refused) = (Some(!conf.charging), None);
                let value = if conf.charging { "off" } else { "on" };
                fx.ask(Op::BatterySet { key: "charging".into(), value: value.into() }, "charging");
            }
            _ => {}
        }
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, _fx: &mut Fx) {
        match name {
            "limit" => self.limit = None,
            "charging" => self.charging = None,
            _ => {}
        }
        match r.and_then(|v| serde_json::from_value::<BatteryStatus>(v).map_err(|_| "mothershipd's answer can't be read".into())) {
            Ok(b) => (self.status, self.unread) = (Some(b), None),
            Err(e) if name == "status" => self.unread = Some(e),
            Err(e) => self.refused = Some((name, e)),
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        self.learn(cx);
        // once when it opens, and again when mothershipd is back
        if !cx.model.connected {
            self.asked = false;
        } else if !std::mem::replace(&mut self.asked, true) {
            fx.ask(Op::BatteryStatus, "status");
        }
        None
    }
}

pub fn shots() -> Vec<Shot> {
    use crate::sim::Sim;
    let lower = || Do::Swipe(vec2(200.0, 600.0), vec2(0.0, -400.0), 0.25);
    let eighty = || Do::Tap(Act::Of("limit", "80".into()));
    let shot = |name| Shot::new(name, Place::Battery);
    vec![
        shot("page-battery"),
        shot("page-battery-charging").sim(Sim::new("3").battery(48, true)),
        shot("page-battery-low").sim(Sim::new("3").battery(12, false)),
        shot("page-battery-limit").sim(Sim::new("3").battery(79, true)).then(1.5, eighty()),
        shot("page-battery-lower").sim(Sim::new("3").battery(48, true)).then(1.5, lower()),
        shot("page-battery-bare").sim(Sim::new("bare")),
        shot("page-battery-down").sim(Sim::new("down")),
        shot("page-battery-errors").sim(Sim::new("errors").battery(48, true)).then(1.5, eighty()),
    ]
}

#[cfg(test)]
mod tests {
    use mship_core::api::Topic;
    use mship_core::status::{BatteryConf, HostStatus};

    use super::*;
    use crate::sim::{Script, Sim};
    use crate::ui::Ask;
    use crate::ui::tests::{NIO, Run, targets};

    fn open(sim: Sim) -> Run {
        let mut r = Run::with(sim, NIO);
        r.go(Place::Battery);
        r
    }

    fn set(key: &str, value: &str) -> Op {
        Op::BatterySet { key: key.into(), value: value.into() }
    }

    fn sets(r: &Run) -> Vec<Op> {
        r.sent().into_iter().filter(|o| matches!(o, Op::BatterySet { .. })).collect()
    }

    fn limit(percent: &str) -> Act {
        Act::Of("limit", percent.into())
    }

    fn status() -> BatteryStatus {
        BatteryStatus { present: true, capacity: Some(50), status: Some("Discharging".into()), end_threshold: Some(100), ..Default::default() }
    }

    /// mothershipd's next `host`, with this battery.
    fn news(r: &mut Run, battery: BatteryStatus) {
        let host = serde_json::to_value(HostStatus { battery, ..Default::default() }).unwrap();
        r.app.feed.topic(Topic::Host, host);
        r.app.dirty = true;
        r.pass(0.5);
    }

    #[test]
    fn it_says_how_full_it_is_and_what_the_charger_and_the_cell_are() {
        let mut r = open(Sim::new("3").battery(48, true));
        assert_eq!(r.asked_for(|o| *o == Op::BatteryStatus), 1);
        let all = r.texts().join(" ");
        for s in ["48 %", "charging with", "PD", "9.00 V, limit 3000 mA", "3000 mA allowed", "fast", "33.5 °C", "health good", "mAh design", "+1850 mA · 3.984 V", "+7.37 W"] {
            assert!(all.contains(s), "{s}: {all}");
        }
        assert!(!all.contains("4.45"), "no voltage of its own");
        targets(&r, "battery");
    }

    #[test]
    fn every_limit_is_sent_as_it_is_and_a_second_tap_waits_for_the_answer() {
        let mut r = open(Sim::new("slow"));
        r.pass(4.0);
        for (i, l) in ["90", "85", "80", "70", "60", "100"].into_iter().enumerate() {
            r.tap(limit(l));
            r.tap(limit(if l == "90" { "80" } else { "90" }));
            assert_eq!(sets(&r).len(), i + 1);
            assert_eq!(sets(&r)[i], set("end_threshold", l));
            r.pass(4.0);
        }
        // what is set already isn't set again
        r.tap(limit("100"));
        assert_eq!(sets(&r).len(), 6);
    }

    #[test]
    fn a_limit_that_is_not_offered_is_shown_as_it_is() {
        let mut r = open(Sim::new("3"));
        r.app.request(set("end_threshold", "75"), Ask::Quiet);
        r.app.dirty = true;
        r.pass(1.0);
        assert!(r.says("75 %") && r.has(limit("75")), "{:?}", r.texts());
        // seven still fit a finger (targets() is no help: neighbours in a choice touch, which floats may call an overlap)
        assert!(["60", "70", "75", "80", "85", "90", "100"].iter().all(|l| r.find(&limit(l)).is_some_and(|h| h.rect.w >= 48.0)));
        r.tap(limit("80"));
        r.pass(1.0);
        assert!(!r.has(limit("75")));
    }

    #[test]
    fn the_switch_turns_charging_off_and_on() {
        let mut r = open(Sim::new("3").battery(48, true));
        r.tap(Act::Page("charging"));
        r.pass(1.0);
        assert!(r.says("switched off") && r.says("paused"), "{:?}", r.texts());
        r.tap(Act::Page("charging"));
        r.pass(1.0);
        assert!(r.says("charging with"));
        assert_eq!(sets(&r), [set("charging", "off"), set("charging", "on")]);
    }

    #[test]
    fn a_refusal_is_said_where_it_was_asked_and_the_old_value_is_back() {
        let mut r = open(Sim::new("errors").battery(48, true));
        r.tap(limit("80"));
        r.pass(1.0);
        assert!(r.says("Not changed") && r.app.toast.is_none(), "{:?}", r.texts());
        r.tap(Act::Page("charging"));
        r.pass(1.0);
        assert!(r.says("Not changed") && !r.says("switched off"));
        assert_eq!(sets(&r).len(), 2);
    }

    #[test]
    fn an_answer_after_the_page_was_left_disturbs_nothing() {
        let mut r = open(Sim::new("slow"));
        r.pass(4.0);
        r.tap(limit("80"));
        r.tap(Act::Back);
        r.pass(6.0);
        assert!(r.place().is_none() && r.app.toast.is_none());
    }

    #[test]
    fn a_phone_without_the_driver_says_so_and_nothing_can_be_touched() {
        let mut r = open(Sim::new("bare"));
        assert!(r.says("–") && r.says("driver not loaded") && !r.says("%") && !r.says("Temperature"), "{:?}", r.texts());
        assert!(!r.has(Act::Page("charging")) && !r.has(limit("80")));
        r.act(Act::Page("charging"));
        r.act(limit("80"));
        r.pass(1.0);
        assert!(sets(&r).is_empty());
    }

    #[test]
    fn without_mothershipd_it_says_so() {
        let mut r = open(Sim::new("down"));
        assert!(r.says("mothershipd is not") && !r.has(limit("80")), "{:?}", r.texts());
    }

    #[test]
    fn what_is_unknown_is_not_zero() {
        let mut r = open(Sim::new("3"));
        news(&mut r, BatteryStatus { capacity: None, ..status() });
        assert!(r.says("charge unknown") && r.says("–") && !r.texts().iter().any(|t| t == "0 %"), "{:?}", r.texts());
        assert!(r.says("not reported"), "neither charger nor cell");
    }

    #[test]
    fn a_driver_without_charge_control_leaves_both_dead() {
        let mut r = open(Sim::new("3"));
        news(&mut r, BatteryStatus { end_threshold: None, ..status() });
        assert!(r.says("can't control") && !r.has(limit("80")) && !r.has(Act::Page("charging")), "{:?}", r.texts());
    }

    #[test]
    fn why_it_does_not_charge_is_said() {
        let on = Some(Charger { online: true, ..Default::default() });
        let b = BatteryStatus { status: Some("Not charging".into()), charger: on, capacity: Some(80), ..status() };
        assert_eq!(state(&b), "plugged in, not charging");
        let at = BatteryStatus { conf: BatteryConf { end_threshold: 80, charging: true }, ..b.clone() };
        assert_eq!(state(&at), "plugged in, not charging: waits at the limit of 80 %");
        let off = BatteryStatus { conf: BatteryConf { end_threshold: 100, charging: false }, ..b.clone() };
        assert_eq!(state(&off), "plugged in, not charging: switched off");
        let weak = BatteryStatus { status: Some("Charging".into()), current: -200.0, ..b.clone() };
        assert_eq!(state(&weak), "plugged in, but using more than the charger supplies");
        assert_eq!(state(&BatteryStatus { status: Some("Unknown".into()), ..b }), "unknown");
    }

    #[test]
    fn the_liquid_moves_only_while_it_charges_and_is_seen() {
        let fast = |r: &mut Run| {
            let next = r.pass(3.0).next;
            matches!(next, Next::Now) || matches!(next, Next::At(t) if t - r.now < 0.1)
        };
        assert!(!fast(&mut open(Sim::new("3"))));
        let mut sim = Sim::new("3").battery(48, true);
        sim.at(20.0, Script::Charger(false));
        let mut r = open(sim);
        assert!(fast(&mut r));
        // another page covers it
        r.go(Place::Votes);
        assert!(!fast(&mut r));
        r.tap(Act::Back);
        r.pass(1.0);
        assert!(fast(&mut r));
        // the charger is pulled: the topic says so, and it rests
        r.pass(20.0);
        assert!(r.says("on battery") && !fast(&mut r));
    }
}
