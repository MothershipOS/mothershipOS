//! The settings' first page: the phone as a panel of tiles that are what they say, and the way to every other page.

use mship_core::api::Op;
use mship_core::status::{BtStatus, PowerStatus, RegionStatus};
use mship_liquid::geom::{Rect, rect};
use serde_json::Value;

use crate::ui::cards::{GAP, Moves, Row, Tail, Tile, card, para, rows, slider, tile};
use crate::ui::kit::{Act, Cx, Fx, Out, Tone, button};
use crate::ui::page::Page;
use crate::ui::pages::wifi::Wifi;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// how often what no topic tells is asked again
const ASK_S: f64 = 8.0;
/// a sliding finger sends no more often than this
const SEND_S: f64 = 0.1;

const RADIO: Act = Act::Page("radio");
/// agreed to, on the question
const RADIO_OFF: Act = Act::Page("radio-off");
const BT: Act = Act::Page("bt");
const LIGHT: Act = Act::Page("light");

#[derive(Default)]
pub struct Phone {
    bt: Option<BtStatus>,
    screen: Option<PowerStatus>,
    region: Option<RegionStatus>,
    asked: Option<f64>,
    /// switched a moment ago, until mothershipd has answered
    radio: Option<bool>,
    bt_on: Option<bool>,
    light: Light,
    /// why a switch went back: on its tile until the next try
    radio_why: Option<String>,
    bt_why: Option<String>,
    moves: Moves,
}

/// The brightness under the finger: what is shown is the finger's, what is sent keeps a distance.
#[derive(Default)]
struct Light {
    /// %; None: as mothershipd says
    want: Option<u32>,
    sent: Option<u32>,
    at: f64,
    held: bool,
}

impl Light {
    /// Send what is due; when to look again.
    fn send(&mut self, now: f64, fx: &mut Fx) -> Option<f64> {
        let w = self.want.filter(|w| self.sent != Some(*w))?;
        if self.held && now < self.at + SEND_S {
            return Some(self.at + SEND_S);
        }
        (self.sent, self.at) = (Some(w), now);
        fx.ask(Op::BrightnessSet { percent: w }, "light");
        None
    }
}

fn of<T: serde::de::DeserializeOwned>(r: Result<Value, String>) -> Option<T> {
    serde_json::from_value(r.ok()?).ok()
}

fn mode(p: Option<&str>) -> &str {
    match p {
        Some("cool") => "Cool",
        Some("balanced") => "Balanced",
        Some("performance") => "Fast",
        Some("custom") | None => "Custom",
        Some(other) => other,
    }
}

fn timeout(s: u64) -> String {
    match s {
        0 => "stays on".into(),
        s if s < 60 => format!("off after {s} s"),
        s if s % 60 == 0 => format!("off after {} min", s / 60),
        s => format!("off after {}:{:02} min", s / 60, s % 60),
    }
}

/// A time zone's place, as people say it.
fn town(zone: &str) -> String {
    zone.rsplit('/').next().unwrap_or(zone).replace('_', " ")
}

impl Phone {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Phone {
        Phone::default()
    }

    fn name<'a>(cx: &'a Cx, vm: &'a str) -> &'a str {
        cx.model.vm(vm).map_or(vm, |v| v.name.as_str())
    }

    /// Which VM has it now, by the group's name.
    fn holder<'a>(cx: &'a Cx, group: &str) -> Option<&'a str> {
        cx.model.handover.as_ref()?.holders.get(group).map(String::as_str).filter(|h| *h != "host")
    }

    fn wifi(&mut self, cx: &Cx, out: &mut Out) -> Look {
        let mut l = Look::new("wifi-4", "Wi-Fi", Place::Wifi);
        let Some(w) = cx.model.host.as_ref().map(|h| &h.wifi) else { return l };
        let on = self.radio.unwrap_or(w.radio);
        // the uplink may be a VM's
        let lent = w.owner.strip_prefix("vm:").or((w.owner != "host" && !w.owner.is_empty()).then_some(w.owner.as_str()));
        l.value = match (lent, &w.ssid) {
            (Some(vm), _) => format!("{} has it", if w.owner_name.is_empty() { Self::name(cx, vm) } else { &w.owner_name }),
            _ if !w.present => "not there".into(),
            _ if self.radio.is_some() => if on { "turning on…" } else { "turning off…" }.into(),
            _ if self.radio_why.is_some() => self.radio_why.clone().unwrap_or_default(),
            _ if !on => "off".into(),
            (_, Some(s)) if w.state == "connected" => s.clone(),
            // a hidden network may have no name
            _ if w.state == "connected" => "connected".into(),
            _ => "not connected".into(),
        };
        if lent.is_none() && w.present {
            l.lit = self.moves.flag(cx, out, "radio", on);
            l.switch = Some((l.lit, RADIO));
            if on {
                l.symbol = ["wifi-0", "wifi-1", "wifi-2", "wifi-3", "wifi-4"][cx.model.status.wifi.unwrap_or(4).min(4) as usize];
            }
        }
        l
    }

    fn bluetooth(&mut self, cx: &Cx, out: &mut Out) -> Look {
        let mut l = Look::new("bluetooth", "Bluetooth", Place::Bluetooth);
        let Some(b) = &self.bt else { return l };
        let yes = |s: &Option<String>| s.as_deref() == Some("yes");
        let on = self.bt_on.unwrap_or(yes(&b.powered));
        let friends: Vec<&str> = b.paired.iter().filter(|d| yes(&d.connected)).map(|d| d.alias.as_deref().or(d.name.as_deref()).unwrap_or(&d.mac)).collect();
        l.value = match Self::holder(cx, "bluetooth") {
            Some(vm) => format!("{} has it", Self::name(cx, vm)),
            _ if !b.present => "not there".into(),
            _ if self.bt_on.is_some() => if on { "turning on…" } else { "turning off…" }.into(),
            _ if self.bt_why.is_some() => self.bt_why.clone().unwrap_or_default(),
            _ if !on => "off".into(),
            _ => match friends[..] {
                [] => "on".into(),
                [one] => one.into(),
                _ => format!("{} connected", friends.len()),
            },
        };
        if b.present {
            l.lit = self.moves.flag(cx, out, "bt", on);
            l.switch = Some((l.lit, BT));
        }
        l
    }

    fn battery(&mut self, cx: &Cx, out: &mut Out) -> Option<Look> {
        let s = &cx.model.status;
        // a phone without one has no tile for it
        let gone = cx.model.host.as_ref().is_some_and(|h| !h.battery.present) && s.battery.is_none();
        if gone {
            return None;
        }
        let mut l = Look::new(if s.charging { "bolt" } else { "battery" }, "Battery", Place::Battery);
        if let Some(b) = s.battery {
            let how = if s.full { ", full" } else if s.charging { ", charging" } else if b <= 15 { ", low" } else { "" };
            l.value = format!("{b} %{how}");
            l.level = Some(self.moves.to(cx, out, "battery", b as f32 / 100.0));
            l.lit = if b <= 15 && !s.charging { 0.3 } else { 0.8 };
        } else if cx.model.host.is_some() {
            l.value = "unknown".into();
        }
        Some(l)
    }

    fn performance(&mut self, cx: &Cx, out: &mut Out) -> Look {
        let mut l = Look::new("performance", "Performance", Place::Performance);
        let Some(c) = cx.model.host.as_ref().map(|h| &h.cpu) else { return l };
        l.value = mode(c.profile.as_deref()).into();
        if let Some(t) = c.hottest {
            l.value += &format!(", {t:.0} °C");
        }
        if c.throttled {
            l.value = format!("slowed down, {:.0} °C", c.hottest.unwrap_or_default());
        }
        let k = match c.profile.as_deref() {
            Some("cool") => 0.25,
            Some("performance") => 1.0,
            _ => 0.6,
        };
        l.lit = self.moves.to(cx, out, "mode", k);
        l
    }

    /// Who has the most of the phone's hardware.
    fn hardware(cx: &Cx) -> String {
        let Some(h) = &cx.model.handover else { return String::new() };
        let mut n: Vec<(&str, usize)> = vec![];
        for o in h.assoc.values().filter(|o| *o != "host") {
            match n.iter_mut().find(|(v, _)| v == o) {
                Some(x) => x.1 += 1,
                None => n.push((o, 1)),
            }
        }
        match n[..] {
            [] => "all here".into(),
            [(vm, k)] => format!("{} has {k}", Self::name(cx, vm)),
            _ => format!("{} VMs share it", n.len()),
        }
    }
}

/// What a tile shows.
struct Look {
    symbol: &'static str,
    title: &'static str,
    value: String,
    level: Option<f32>,
    lit: f32,
    place: Place,
    switch: Option<(f32, Act)>,
}

impl Look {
    /// Nothing is known of it yet.
    fn new(symbol: &'static str, title: &'static str, place: Place) -> Look {
        Look { symbol, title, value: "…".into(), level: None, lit: 0.0, place, switch: None }
    }
}

/// between tiles
const APART: f32 = 12.0;
const TALL: f32 = 118.0;

impl Page for Phone {
    fn title(&self, _cx: &Cx) -> String {
        "Phone".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let top = at.y;
        let mut at = at;
        if !cx.model.connected {
            at.y += para(cx, out, rect(at.x + 6.0, at.y, at.w - 12.0, 0.0), "down", "mothershipOS's service doesn't answer: what you see may be old, and nothing can be changed now.", t.text.warn, 3) + GAP;
        }
        let looks = [Some(self.wifi(cx, out)), Some(self.bluetooth(cx, out)), self.battery(cx, out), Some(self.performance(cx, out))];
        let looks: Vec<Look> = looks.into_iter().flatten().collect();
        let w = (at.w - APART) / 2.0;
        for (i, l) in looks.iter().enumerate() {
            // an odd one gets the whole width
            let wide = if i == looks.len() - 1 && i % 2 == 0 { at.w } else { w };
            let r = rect(at.x + (w + APART) * (i % 2) as f32, at.y + (TALL + APART) * (i / 2) as f32, wide, TALL);
            tile(cx, out, r, &Tile { symbol: l.symbol, title: l.title, value: &l.value, level: l.level, lit: l.lit, act: Act::Go(l.place.clone()), switch: l.switch.clone() });
        }
        at.y += (TALL + APART) * looks.len().div_ceil(2) as f32 + 2.0;

        if let Some(h) = &cx.model.host {
            let now = self.light.want.unwrap_or(h.brightness);
            let k = now as f32 / 100.0;
            let k = if self.light.held { k } else { self.moves.to(cx, out, "light", k) };
            at.y += card(cx, out, at, |out, at| {
                out.symbol("brightness", rect(at.x + 2.0, at.y + 17.0, 22.0, 22.0), t.text.bright, 1.0);
                slider(cx, out, rect(at.x + 40.0, at.y, at.w - 40.0, 56.0), k, &LIGHT);
                56.0
            }) + GAP;
        }

        let screen = self.screen.as_ref().map_or(String::new(), |p| timeout(p.conf.screen_timeout));
        let ssh = cx.model.host.as_ref().map_or("", |h| if h.ssh.active { "on" } else { "off" });
        let region = self.region.as_ref().map_or(String::new(), |r| town(&r.timezone));
        let store = match cx.model.updates {
            0 => String::new(),
            1 => "1 update".into(),
            n => format!("{n} updates"),
        };
        let hardware = Self::hardware(cx);
        let go = |p: Place| Act::Go(p);
        let (a, b) = (
            [go(Place::Display), go(Place::Hardware), go(Place::Ssh), go(Place::Region)],
            [go(Place::Store), go(Place::Check), go(Place::About)],
        );
        fn row<'a>(symbol: &'a str, title: &'a str, value: &'a str, act: &'a Act) -> (&'a str, Row<'a>) {
            (title, Row { symbol, title, tail: if value.is_empty() { Tail::Go } else { Tail::ValueGo(value) }, act: Some(act), ..Row::default() })
        }
        at.y += rows(cx, out, at, "", &[
            row("display", "Display", &screen, &a[0]),
            row("hardware", "Hardware", &hardware, &a[1]),
            row("server", "SSH", ssh, &a[2]),
            row("globe", "Region & time", &region, &a[3]),
        ]);
        at.y += rows(cx, out, at, "", &[row("store", "VM store", &store, &b[0]), row("check-up", "Self check", "", &b[1]), row("info", "About", "", &b[2])]);
        button(cx, out, rect(at.x, at.y, w, 52.0), "terminal", "Terminal", Tone::Plain, Act::Go(Place::Terminal));
        button(cx, out, rect(at.x + w + APART, at.y, w, 52.0), "power", "Power", Tone::Plain, Act::Status);
        at.y + 52.0 - top
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            a if (*a == RADIO || *a == RADIO_OFF) && self.radio.is_none() => {
                let Some(h) = &cx.model.host else { return };
                let on = *a == RADIO && !h.wifi.radio;
                if *a == RADIO && !on && let Some(q) = Wifi::off_question(cx, &h.wifi) {
                    return fx.sheet(q);
                }
                (self.radio, self.radio_why) = (Some(on), None);
                fx.ask(Op::WifiRadio { on }, "radio");
            }
            a if *a == BT && self.bt_on.is_none() => {
                let Some(b) = &self.bt else { return };
                let on = b.powered.as_deref() != Some("yes");
                (self.bt_on, self.bt_why) = (Some(on), None);
                fx.ask(Op::BtPower { on }, "bt-power");
            }
            _ => {}
        }
    }

    fn slide(&mut self, cx: &Cx, a: &Act, k: f32, end: bool, fx: &mut Fx) {
        if *a == LIGHT {
            // never quite dark: nobody would find the slider again
            self.light.want = Some((k * 100.0).round().clamp(1.0, 100.0) as u32);
            self.light.held = !end;
            self.moves.set("light", k);
            self.light.send(cx.now, fx);
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        // mothershipd says it too now
        if !self.light.held && self.light.want.is_some() && cx.model.host.as_ref().map(|h| h.brightness) == self.light.want {
            self.light.want = None;
            self.light.sent = None;
        }
        let light = self.light.send(cx.now, fx);
        if self.asked.is_none_or(|t| cx.now >= t + ASK_S) && cx.model.connected {
            if self.asked.is_none() {
                fx.ask(Op::RegionStatus, "region");
            }
            self.asked = Some(cx.now);
            fx.ask(Op::BtStatus, "bt");
            fx.ask(Op::PowerStatus, "screen");
        }
        let next = self.asked.map(|t| t + ASK_S);
        match (light, next) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        match name {
            "radio" => {
                self.radio = None;
                self.radio_why = r.err();
            }
            "bt-power" => {
                self.bt_on = None;
                match r {
                    Ok(v) => self.bt = serde_json::from_value(v).ok().or(self.bt.take()),
                    Err(e) => self.bt_why = Some(e),
                }
            }
            "light" => {
                if let Err(e) = r {
                    self.light = Light::default();
                    fx.error(e);
                }
            }
            "bt" => self.bt = of(r).or(self.bt.take()),
            "screen" => self.screen = of(r).or(self.screen.take()),
            "region" => self.region = of(r),
            _ => {}
        }
    }
}

pub fn shots() -> Vec<Shot> {
    vec![
        Shot::new("page-phone", Place::Phone),
        Shot::new("page-phone-low", Place::Phone).then(1.6, Do::Swipe(mship_liquid::geom::vec2(200.0, 600.0), mship_liquid::geom::vec2(0.0, -400.0), 0.3)).end(5.0),
        Shot::new("page-phone-bare", Place::Phone).sim(crate::sim::Sim::new("bare")),
        Shot::new("page-phone-errors", Place::Phone).sim(crate::sim::Sim::new("errors")).then(1.6, Do::Tap(RADIO)).then(2.8, Do::Tap(Act::Page("yes"))),
        Shot::new("page-phone-down", Place::Phone).sim(crate::sim::Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn every_page_opens_from_here_and_goes_back_here() {
        let mut r = Run::open(Place::Phone);
        for p in [
            Place::Wifi,
            Place::Bluetooth,
            Place::Battery,
            Place::Performance,
            Place::Display,
            Place::Hardware,
            Place::Ssh,
            Place::Region,
            Place::Store,
            Place::Check,
            Place::About,
            Place::Terminal,
        ] {
            r.tap(Act::Go(p.clone()));
            r.pass(1.5);
            assert_eq!(r.place(), Some(p));
            r.tap(Act::Back);
            r.pass(1.5);
            assert_eq!(r.place(), Some(Place::Phone));
        }
    }

    #[test]
    fn the_tiles_switch_and_say_what_is_at_work() {
        let mut r = Run::new("slow");
        r.pass(8.0);
        r.go(Place::Phone);
        r.pass(8.0);
        r.tap(RADIO);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(0.1);
        assert!(r.sent().contains(&Op::WifiRadio { on: false }) && r.says("turning off"), "{:?}", r.texts());
        // a second tap meanwhile is none
        r.tap(RADIO);
        assert_eq!(r.asked_for(|o| matches!(o, Op::WifiRadio { .. })), 1);
        r.pass(5.0);
        assert!(!r.says("turning off"), "{:?}", r.texts());
        r.tap(BT);
        r.pass(4.0);
        assert_eq!(r.asked_for(|o| matches!(o, Op::BtPower { .. })), 1);
    }

    #[test]
    fn a_refused_switch_goes_back_and_says_why() {
        let mut r = Run::new("errors");
        r.go(Place::Phone);
        r.pass(2.0);
        let was = r.texts();
        r.tap(RADIO);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(4.0);
        let now = r.texts();
        assert!(r.sent().contains(&Op::WifiRadio { on: false }) && !r.says("turning"), "{now:?}");
        // the reason is where the network's name was
        assert!(was != now && now.iter().any(|t| !was.contains(t) && t.len() > 8), "{now:?}");
    }

    #[test]
    fn the_brightness_follows_the_finger_but_is_not_sent_for_every_dot() {
        let mut r = Run::open(Place::Phone);
        r.pass(1.0);
        r.slide(LIGHT, 0.2, 0.9);
        r.pass(1.0);
        let sent: Vec<u32> = r.sent().iter().filter_map(|o| if let Op::BrightnessSet { percent } = o { Some(*percent) } else { None }).collect();
        assert!((1..=12).contains(&sent.len()) && sent.iter().all(|p| (1..=100).contains(p)), "{sent:?}");
        assert!(sent.last().is_some_and(|p| (85..=95).contains(p)), "{sent:?}");
    }

    #[test]
    fn without_mothershipd_it_says_so_and_does_not_ask() {
        let mut r = Run::new("down");
        r.go(Place::Phone);
        r.pass(20.0);
        assert!(r.says("doesn't answer"), "{:?}", r.texts());
        assert_eq!(r.asked_for(|o| matches!(o, Op::BtStatus)), 0);
    }

    #[test]
    fn times_and_places_in_words() {
        assert_eq!([0, 15, 60, 300, 90].map(timeout), ["stays on", "off after 15 s", "off after 1 min", "off after 5 min", "off after 1:30 min"]);
        assert_eq!(town("America/Argentina/Buenos_Aires"), "Buenos Aires");
    }
}
