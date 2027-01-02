//! Bluetooth: the radio, this phone's name, my devices and the ones nearby.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use mship_core::api::Op;
use mship_core::status::{BtDevice, BtFound, BtStatus};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::{Face, Layer, Next};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::daemon::Daemon;
use crate::sim::Sim;
use super::wifi::sentence;
use crate::ui::cards::{GAP, Moves, Question, Row, Tail, busy, calm, card, hair, heading, para, row};
use crate::ui::kit::{Act, Cx, Fx, Out, Tone, button};
use crate::ui::layout::{Line, lines};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// the status is asked again after this long (s)
const EVERY: f64 = 4.0;
/// ... and after this long when no answer came
const GIVE_UP: f64 = 20.0;
/// found devices come out one after the other
const ONE: f64 = 0.12;
const FADE_IN: f64 = 0.25;
/// what is done to several devices at a time: the answers are told apart by these names
const SLOTS: [&str; 4] = ["device-0", "device-1", "device-2", "device-3"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Doing {
    Connect,
    Disconnect,
    Forget,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Ask,
    Working,
    Failed(String),
}

/// The pairing that is asked or goes on: the page and the sheet over it see the same one.
#[derive(Debug)]
struct Pairing {
    mac: String,
    name: String,
    phase: Phase,
    /// the sheet is there
    shown: bool,
}

struct Near {
    d: BtFound,
    /// when its row comes out
    from: f64,
}

pub struct Bluetooth {
    st: Option<BtStatus>,
    /// why the status can't be read
    lost: Option<String>,
    next: f64,
    /// what a switch was set to, while that is asked
    power: Option<bool>,
    visible: Option<bool>,
    /// why a switch went back
    refused: Option<String>,
    busy: [Option<(String, Doing)>; 4],
    /// why something with a device didn't work
    failed: HashMap<String, String>,
    /// the next status that says "on" begins a search
    search: bool,
    searching: bool,
    searched: bool,
    unsearched: Option<String>,
    near: Vec<Near>,
    /// a search's result that waits until no row is under the finger
    fresh: Option<Vec<BtFound>>,
    pair: Option<Rc<RefCell<Pairing>>>,
    moves: Moves,
}

impl Bluetooth {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Bluetooth {
        Bluetooth {
            st: None,
            lost: None,
            next: 0.0,
            power: None,
            visible: None,
            refused: None,
            busy: [const { None }; 4],
            failed: HashMap::new(),
            search: true,
            searching: false,
            searched: false,
            unsearched: None,
            near: vec![],
            fresh: None,
            pair: None,
            moves: Moves::default(),
        }
    }

    fn on(&self) -> bool {
        self.st.as_ref().is_some_and(|s| s.present && self.power.unwrap_or(yes(&s.powered)))
    }

    fn scan(&mut self, fx: &mut Fx) {
        if !self.searching {
            (self.searching, self.search, self.unsearched) = (true, false, None);
            fx.ask(Op::BtScan, "scan");
        }
    }

    fn take(&mut self, st: BtStatus, fx: &mut Fx) {
        self.lost = None;
        self.near.retain(|n| !st.paired.iter().any(|p| p.mac == n.d.mac));
        let on = st.present && yes(&st.powered);
        if !on {
            (self.searched, self.fresh) = (false, None);
            self.near.clear();
        }
        // it was lent and is back: look again
        self.search |= !st.present;
        self.st = Some(st);
        if on && self.search {
            self.scan(fx);
        }
    }

    fn doing(&self, mac: &str) -> Option<Doing> {
        self.busy.iter().flatten().find(|(m, _)| m == mac).map(|b| b.1)
    }

    fn pairing(&self) -> Option<String> {
        self.pair.as_ref().map(|p| p.borrow()).filter(|p| p.phase == Phase::Working).map(|p| p.mac.clone())
    }

    fn begin(&mut self, mac: &str, what: Doing, fx: &mut Fx) {
        if self.doing(mac).is_some() {
            return;
        }
        let Some(slot) = self.busy.iter().position(Option::is_none) else { return };
        self.busy[slot] = Some((mac.into(), what));
        self.failed.remove(mac);
        let mac = mac.to_string();
        let op = match what {
            Doing::Connect => Op::BtConnect { mac },
            Doing::Disconnect => Op::BtDisconnect { mac },
            Doing::Forget => Op::BtRemove { mac },
        };
        fx.ask(op, SLOTS[slot]);
    }

    fn name_of(&self, mac: &str) -> String {
        let paired = self.st.iter().flat_map(|s| &s.paired).find(|d| d.mac == mac).map(name);
        let near = self.near.iter().find(|n| n.d.mac == mac).map(|n| found_name(&n.d));
        paired.or(near).unwrap_or_else(|| mac.into())
    }

    /// The radio's switches and who this phone is.
    fn radio(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let st = self.st.clone().unwrap_or_default();
        let (on, there) = (self.on(), st.present);
        let visible = on && self.visible.unwrap_or(yes(&st.discoverable));
        let k = self.moves.flag(cx, out, "power", on);
        let v = self.moves.flag(cx, out, "visible", visible);
        let (power, see) = (Act::Page("power"), Act::Page("visible"));
        let sub = match self.power {
            Some(true) => "turning on…",
            Some(false) => "turning off…",
            None if on => "on",
            None => "off",
        };
        let seen = match self.visible {
            Some(true) => "becoming visible…",
            Some(false) => "hiding…",
            None if !there => "not possible now",
            None if !on => "turn Bluetooth on first",
            None if visible => "others can find and pair with it",
            None => "let others find and pair with it",
        };
        let first_act = (there && self.power.is_none()).then_some(&power);
        let second_act = (on && self.visible.is_none()).then_some(&see);
        let mut h = card(cx, out, at, |out, at| {
            let mut y = at.y;
            let first = Row { symbol: "bluetooth", title: "Bluetooth", sub, tail: Tail::Switch(k), act: first_act, dead: !there, ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "power", &first);
            hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
            let second = Row { symbol: "eye", title: "Visible to others", sub: seen, tail: Tail::Switch(v), act: second_act, dead: !on, ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "visible", &second);
            if there {
                hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                let alias = st.alias.as_deref().or(st.name.as_deref()).unwrap_or("This phone");
                let address = format!("this phone, {}", st.address.as_deref().unwrap_or("address unknown"));
                y += row(cx, out, Rect { y, ..at }, "this", &Row { symbol: "phone", title: alias, sub: &address, calm: true, ..Row::default() });
            }
            y - at.y
        });
        if let Some(why) = &self.refused {
            h += 8.0;
            h += para(cx, out, rect(at.x + 8.0, at.y + h, at.w - 16.0, 0.0), "refused", why, t.text.error, 3);
        }
        h + GAP
    }

    /// Why there is no controller.
    fn absent(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let holder = cx.model.handover.as_ref().and_then(|h| h.holders.get("bluetooth")).filter(|o| *o != "host");
        let id = holder.map(|o| o.rsplit('/').next().unwrap_or(o).to_string());
        let vm = id.as_ref().map(|id| cx.model.vm(id).map_or(id.clone(), |v| v.name.clone()));
        let title = vm.as_ref().map_or("No Bluetooth".to_string(), |vm| format!("Lent to {vm}"));
        let sub = match &vm {
            Some(_) => "It has Bluetooth now. Take it back on its Hardware page to use it here.",
            None => "There is no Bluetooth controller that mothershipOS can use.",
        };
        let act = id.map(|id| Act::Go(Place::VmHardware(id)));
        card(cx, out, at, |out, at| {
            let tail = if act.is_some() { Tail::Go } else { Tail::None };
            row(cx, out, at, "absent", &Row { symbol: "bluetooth", title: &title, sub, sub_lines: 4, tail, act: act.as_ref(), ..Row::default() })
        }) + GAP
    }

    fn mine(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let paired = self.st.as_ref().map(|s| s.paired.clone()).unwrap_or_default();
        let on = self.on();
        let head = heading(cx, out, at, "My devices");
        let h = card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
            let mut y = at.y;
            if paired.is_empty() {
                let r = Row { symbol: "link", title: "No paired devices", sub: "pair one from the list below", calm: true, dead: !on, ..Row::default() };
                return row(cx, out, at, "no-devices", &r);
            }
            for (i, d) in paired.iter().enumerate() {
                if i > 0 {
                    hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                }
                let connected = yes(&d.connected);
                let doing = self.doing(&d.mac);
                let sub = match doing {
                    Some(Doing::Connect) => "connecting…",
                    Some(Doing::Disconnect) => "disconnecting…",
                    Some(Doing::Forget) => "forgetting…",
                    None if !on => "not connected",
                    None if connected => "connected, tap to disconnect",
                    None => "tap to connect",
                };
                let act = Act::Of(if connected { "disconnect" } else { "connect" }, d.mac.clone());
                let forget = Act::Of("forget-ask", d.mac.clone());
                let tail = match doing {
                    Some(_) => Tail::Busy,
                    None if on => Tail::Round("remove", &forget),
                    None => Tail::None,
                };
                // the row connects, the drop at its end forgets: two targets side by side
                if on && doing.is_none() {
                    let p = cx.press(&act).map_or(0.0, |p| p.1);
                    if p > 0.0 {
                        out.solid(rect(at.x - 8.0, y + 2.0, at.w - 40.0, 62.0), 18.0, t.text.bright.alpha(0.12 * p));
                    }
                    out.hit(rect(at.x - 16.0, y, at.w - 30.0, 66.0), false, act);
                }
                let title = name(d);
                let color = connected.then_some(t.text.bright);
                let r = Row { symbol: symbol(d.icon.as_deref()), title: &title, sub, tail, color, dead: !on, ..Row::default() };
                y += row(cx, out, Rect { y, ..at }, &d.mac, &r);
                y += self.why(cx, out, rect(at.x, y, at.w, 0.0), &d.mac);
            }
            y - at.y
        });
        head + h + GAP
    }

    /// What went wrong with a device, below its row.
    fn why(&self, cx: &Cx, out: &mut Out, at: Rect, mac: &str) -> f32 {
        let Some(why) = self.failed.get(mac) else { return 0.0 };
        para(cx, out, rect(at.x + 38.0, at.y - 4.0, at.w - 38.0, 0.0), &format!("why/{mac}"), why, cx.theme.text.error, 3) + 6.0
    }

    /// A search's result: the devices that were there keep their places, new ones come out at the end.
    fn arrive(&mut self, cx: &Cx) {
        if self.near.iter().any(|n| cx.press(&Act::Of("pair", n.d.mac.clone())).is_some()) {
            return;
        }
        let Some(mut fresh) = self.fresh.take() else { return };
        self.near.retain_mut(|n| match fresh.iter().position(|f| f.mac == n.d.mac) {
            Some(i) => {
                n.d = fresh.remove(i);
                true
            }
            None => false,
        });
        let paired = self.st.as_ref().map(|s| &s.paired[..]).unwrap_or_default();
        fresh.retain(|f| !paired.iter().any(|p| p.mac == f.mac));
        // unnamed ones last
        fresh.sort_by_key(|f| !f.named);
        self.near.extend(fresh.into_iter().enumerate().map(|(i, d)| Near { d, from: cx.now + i as f64 * ONE }));
    }

    fn nearby(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let head = heading(cx, out, at, "Nearby");
        self.arrive(cx);
        let on = self.on();
        let pairing = self.pairing();
        let again = Act::Page("scan");
        let order: Vec<&Near> = self.near.iter().filter(|n| n.d.named).chain(self.near.iter().filter(|n| !n.d.named)).collect();
        let h = card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
            if !on {
                let r = Row { symbol: "search", title: "Bluetooth is off", sub: "turn it on to search", calm: true, dead: true, ..Row::default() };
                return row(cx, out, at, "off", &r);
            }
            let mut y = at.y;
            let hint = "put the other one in pairing mode";
            let first = if self.searching {
                Row { symbol: "search", title: "Searching…", sub: hint, tail: Tail::Busy, ..Row::default() }
            } else {
                let sub = if self.searched && order.is_empty() { "nothing found: in pairing mode?" } else { hint };
                Row { symbol: "refresh", title: "Search again", sub, act: Some(&again), ..Row::default() }
            };
            y += row(cx, out, Rect { y, ..at }, "search", &first);
            if let Some(why) = &self.unsearched {
                y += para(cx, out, rect(at.x + 38.0, y - 4.0, at.w - 38.0, 0.0), "unsearched", why, cx.theme.text.error, 3) + 6.0;
            }
            for n in &order {
                if n.from > cx.now {
                    out.due(Next::At(n.from));
                    continue;
                }
                let d = &n.d;
                let at_work = pairing.as_deref() == Some(d.mac.as_str());
                let act = Act::Of("pair", d.mac.clone());
                let title = found_name(d);
                let sub = if at_work { "pairing…".to_string() } else { format!("{}{}", d.mac, d.rssi.map_or("", signal)) };
                let seen = ((cx.now - n.from) / FADE_IN) as f32;
                if seen < 1.0 {
                    out.push(Layer { opacity: seen.max(0.0), ..Layer::default() });
                    out.due(Next::Now);
                }
                hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                let tail = if at_work { Tail::Busy } else { Tail::None };
                // one pairing at a time
                let (act, dead) = (pairing.is_none().then_some(&act), pairing.is_some() && !at_work);
                let r = Row { symbol: "bluetooth", title: &title, sub: &sub, tail, act, dead, calm: true, ..Row::default() };
                y += row(cx, out, Rect { y, ..at }, &d.mac, &r);
                y += self.why(cx, out, rect(at.x, y, at.w, 0.0), &d.mac);
                if seen < 1.0 {
                    out.pop();
                }
            }
            y - at.y
        });
        head + h
    }
}

fn yes(v: &Option<String>) -> bool {
    v.as_deref() == Some("yes")
}

fn name(d: &BtDevice) -> String {
    d.alias.clone().or(d.name.clone()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| d.mac.clone())
}

fn found_name(d: &BtFound) -> String {
    if d.named && !d.name.trim().is_empty() { d.name.clone() } else { "Unnamed device".into() }
}

fn signal(rssi: i32) -> &'static str {
    match rssi {
        -60.. => ", strong",
        -75.. => ", good",
        _ => ", weak",
    }
}

/// What kind of thing BlueZ says it is.
fn symbol(icon: Option<&str>) -> &'static str {
    match icon.unwrap_or_default() {
        i if i.starts_with("audio-head") => "headset",
        i if i.starts_with("audio") => "speaker",
        "input-keyboard" => "keyboard",
        "input-mouse" | "input-tablet" => "touch",
        "phone" => "phone",
        "computer" => "computer",
        "video-display" => "monitor",
        _ => "bluetooth",
    }
}

/// BlueZ's error names said in words; anything else is mothershipd's own.
fn words(e: &str, device: bool) -> String {
    let code = e.strip_prefix("org.bluez.Error.");
    match code.unwrap_or(e) {
        c if c.starts_with("Authentication") => "It refused, or wants a code, which this phone can't type.",
        "ConnectionAttemptFailed" | "connect failed" => "No answer. Is it switched on and near?",
        // of the radio's own switches it says nothing about another device
        "Failed" if device => "No answer. Is it switched on and near?",
        "pairing failed" => "Pairing didn't work. Is it still in pairing mode?",
        "NotReady" => "Bluetooth isn't ready. Try again in a moment.",
        "InProgress" => "It is busy with another try. Wait a moment.",
        _ if code.is_some() => "It didn't work. Try again.",
        _ => return sentence(e),
    }
    .to_string()
}

fn read<T: DeserializeOwned>(r: Result<Value, String>) -> Result<T, String> {
    r.and_then(|v| serde_json::from_value(v).map_err(|e| format!("the answer makes no sense ({e})")))
}

impl Page for Bluetooth {
    fn title(&self, _cx: &Cx) -> String {
        "Bluetooth".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y;
        if let Some(why) = self.lost.clone() {
            y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
                let r = Row { symbol: "warning", title: "Can't read Bluetooth", sub: &why, sub_lines: 4, color: Some(t.text.error), ..Row::default() };
                row(cx, out, at, "lost", &r)
            }) + GAP;
        }
        let Some(present) = self.st.as_ref().map(|s| s.present) else {
            if self.lost.is_none() {
                y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
                    row(cx, out, at, "reading", &Row { symbol: "bluetooth", title: "Reading…", tail: Tail::Busy, ..Row::default() })
                });
            }
            return y - at.y;
        };
        if !present {
            y += self.absent(cx, out, rect(at.x, y, at.w, 0.0));
        }
        y += self.radio(cx, out, rect(at.x, y, at.w, 0.0));
        if present {
            y += self.mine(cx, out, rect(at.x, y, at.w, 0.0));
            y += self.nearby(cx, out, rect(at.x, y, at.w, 0.0));
        }
        y - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        let Some(st) = &self.st else { return };
        let on = self.on();
        match a {
            Act::Page("power") if st.present && self.power.is_none() => {
                (self.refused, self.power) = (None, Some(!on));
                fx.ask(Op::BtPower { on: !on }, "power");
            }
            Act::Page("visible") if on && self.visible.is_none() => {
                let want = !yes(&st.discoverable);
                (self.refused, self.visible) = (None, Some(want));
                fx.ask(Op::BtDiscoverable { on: want }, "visible");
            }
            Act::Page("scan") if on => self.scan(fx),
            Act::Of("connect", mac) if on => self.begin(mac, Doing::Connect, fx),
            Act::Of("disconnect", mac) if on => self.begin(mac, Doing::Disconnect, fx),
            Act::Of("forget-ask", mac) if on => fx.sheet(Question {
                symbol: "remove",
                title: format!("Forget {}?", self.name_of(mac)),
                text: "To use it again you have to pair it anew.".into(),
                verb: "Forget",
                tone: Tone::Danger,
                act: Act::Of("forget", mac.clone()),
            }),
            Act::Of("forget", mac) => self.begin(mac, Doing::Forget, fx),
            Act::Of("pair", mac) if on && self.pairing().is_none() => {
                let pair = Pairing { mac: mac.clone(), name: self.name_of(mac), phase: Phase::Ask, shown: true };
                let pair = Rc::new(RefCell::new(pair));
                self.pair = Some(pair.clone());
                fx.sheet(PairSheet(pair));
            }
            Act::Of("pair-go", mac) if on && self.pairing().is_none() => {
                let Some(p) = self.pair.as_ref().filter(|p| p.borrow().mac == *mac) else { return };
                p.borrow_mut().phase = Phase::Working;
                self.failed.remove(mac);
                fx.ask(Op::BtPair { mac: mac.clone() }, "pair");
            }
            _ => {}
        }
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        if name == "scan" {
            self.searching = false;
            match read::<Vec<BtFound>>(r) {
                // one that ended after Bluetooth went off says nothing
                Ok(found) if self.on() => (self.fresh, self.searched) = (Some(found), true),
                Ok(_) => {}
                Err(e) => self.unsearched = Some(format!("Couldn't search. {}", words(&e, false))),
            }
            return;
        }
        let r = read::<BtStatus>(r);
        match name {
            "status" => {
                self.next = cx.now + EVERY;
                match r {
                    Ok(st) => self.take(st, fx),
                    Err(e) => self.lost = Some(e),
                }
            }
            "power" => {
                let Some(want) = self.power.take() else { return };
                let way = if want { "on" } else { "off" };
                match r {
                    Ok(st) => {
                        if yes(&st.powered) != want {
                            self.refused = Some(format!("Bluetooth didn't turn {way}."));
                        }
                        self.search |= want;
                        self.take(st, fx);
                    }
                    Err(e) => self.refused = Some(format!("Couldn't turn it {way}. {}", words(&e, false))),
                }
            }
            "visible" => {
                let Some(want) = self.visible.take() else { return };
                match r {
                    Ok(st) => {
                        if yes(&st.discoverable) != want {
                            self.refused = Some("Who can see this phone didn't change.".into());
                        }
                        self.take(st, fx);
                    }
                    Err(e) => self.refused = Some(format!("Couldn't change who sees it. {}", words(&e, false))),
                }
            }
            "pair" => {
                let Some(pair) = self.pair.clone() else { return };
                let (mac, who, shown) = {
                    let p = pair.borrow();
                    (p.mac.clone(), p.name.clone(), p.shown)
                };
                let done = r.and_then(|st| {
                    let there = st.paired.iter().any(|d| d.mac == mac);
                    self.take(st, fx);
                    if there { Ok(()) } else { Err("pairing failed".into()) }
                });
                match done {
                    Ok(()) => {
                        fx.say(format!("Paired with {who}"));
                        fx.unsheet = shown;
                        self.pair = None;
                    }
                    Err(e) => {
                        pair.borrow_mut().phase = Phase::Failed(words(&e, true));
                        self.failed.insert(mac, words(&e, true));
                    }
                }
            }
            slot => {
                let Some(i) = SLOTS.iter().position(|s| *s == slot) else { return };
                let Some((mac, what)) = self.busy[i].take() else { return };
                match r {
                    Ok(st) => {
                        let there = st.paired.iter().find(|d| d.mac == mac);
                        let wrong = match what {
                            Doing::Connect if !there.is_some_and(|d| yes(&d.connected)) => Some("It didn't connect."),
                            Doing::Disconnect if there.is_some_and(|d| yes(&d.connected)) => Some("It didn't disconnect."),
                            Doing::Forget if there.is_some() => Some("It couldn't be forgotten."),
                            _ => None,
                        };
                        if let Some(w) = wrong {
                            self.failed.insert(mac.clone(), w.into());
                        }
                        self.take(st, fx);
                    }
                    Err(e) => {
                        self.failed.insert(mac, words(&e, true));
                    }
                }
            }
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if cx.now >= self.next {
            self.next = cx.now + GIVE_UP;
            fx.ask(Op::BtStatus, "status");
        }
        Some(self.next)
    }
}

/// What to do to pair, that it is at work, or why it didn't work.
struct PairSheet(Rc<RefCell<Pairing>>);

impl Page for PairSheet {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let p = self.0.borrow();
        let failed = matches!(p.phase, Phase::Failed(_));
        let (title, text) = match &p.phase {
            Phase::Ask => (format!("Pair with {}?", p.name), "Put it in pairing mode and keep it close. There is no code to type."),
            Phase::Working => (format!("Pairing with {}…", p.name), "This can take half a minute. Keep it close."),
            Phase::Failed(why) => (format!("Couldn't pair with {}", p.name), why.as_str()),
        };
        // as a question looks (cards::Question)
        let mid = |ls: Vec<Line>| ls.into_iter().map(|l| Line { pos: vec2(at.center().x - l.size.x / 2.0, l.pos.y), ..l }).collect::<Vec<_>>();
        let color = if failed { t.text.error } else { t.text.bright };
        let mut y = at.y + 4.0;
        out.solid(rect(at.center().x - 32.0, y, 64.0, 64.0), 20.0, color.alpha(0.12));
        out.symbol("bluetooth", rect(at.center().x - 16.0, y + 16.0, 32.0, 32.0), color, 1.0);
        y += 64.0 + 16.0;
        let title = mid(lines(&cx.m, &title, vec2(0.0, y), Face::Bold, t.text.name_dot, at.w - 16.0, 4));
        y += title.iter().map(|l| l.size.y).sum::<f32>() + 12.0;
        out.lines("pair", "title", &title, cx.ink(t.text.bright));
        let text = mid(lines(&cx.m, text, vec2(0.0, y), Face::Regular, t.text.body_dot, at.w - 16.0, 6));
        y += text.iter().map(|l| l.size.y).sum::<f32>() + 24.0;
        out.lines("pair", "text", &text, calm(if failed { t.text.error } else { t.text.dim }));
        let w = (at.w - 12.0) / 2.0;
        let (left, right) = (rect(at.x, y, w, 56.0), rect(at.x + w + 12.0, y, w, 56.0));
        match p.phase {
            Phase::Ask => {
                button(cx, out, left, "", "Cancel", Tone::Plain, Act::Page("no"));
                button(cx, out, right, "", "Pair", Tone::Main, Act::Page("yes"));
            }
            Phase::Working => {
                busy(cx, out, left.center());
                button(cx, out, right, "", "Hide", Tone::Plain, Act::Page("no"));
            }
            Phase::Failed(_) => {
                button(cx, out, left, "", "Close", Tone::Plain, Act::Page("no"));
                button(cx, out, right, "", "Try again", Tone::Main, Act::Page("yes"));
            }
        }
        y + 56.0 + 4.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("yes") => fx.down(Act::Of("pair-go", self.0.borrow().mac.clone())),
            Act::Page("no") => fx.close = true,
            _ => {}
        }
    }

    fn closed(&mut self, _fx: &mut Fx) {
        self.0.borrow_mut().shown = false;
    }
}

/// the simulation with its Bluetooth lent to PixelOS
fn lent() -> Sim {
    let mut sim = Sim::new("3");
    sim.request(Op::HandoverAssign { item: "bluetooth".into(), owner: "pixelos".into() });
    sim
}

pub fn shots() -> Vec<Shot> {
    let mac = |i: u8| format!("02:00:00:00:00:{i:02X}");
    let open = |name| Shot::new(name, Place::Bluetooth);
    // the search takes 10 s
    let found = |name| open(name).end(15.0);
    let pair = |name, i| found(name).then(13.0, Do::Tap(Act::Of("pair", mac(i))));
    vec![
        found("page-bluetooth"),
        open("bluetooth-searching"),
        pair("bluetooth-pair", 0x20),
        pair("bluetooth-pairing", 0x20).then(15.0, Do::Tap(Act::Page("yes"))).end(16.5),
        found("bluetooth-pair-failed")
            .then(12.5, Do::Swipe(vec2(200.0, 640.0), vec2(0.0, -260.0), 0.4))
            .then(14.0, Do::Tap(Act::Of("pair", mac(0x21))))
            .then(16.0, Do::Tap(Act::Page("yes")))
            .end(24.0),
        open("bluetooth-forget").then(1.5, Do::Tap(Act::Of("forget-ask", mac(0x11)))),
        open("bluetooth-connect-failed").then(1.5, Do::Tap(Act::Of("connect", mac(0x12)))).end(16.0),
        open("bluetooth-many").sim(Sim::new("many")).end(18.0),
        open("bluetooth-lent").sim(lent()),
        open("bluetooth-none").sim(Sim::new("bare")),
        open("bluetooth-errors").sim(Sim::new("errors")).then(1.5, Do::Tap(Act::Page("power"))),
        open("bluetooth-down").sim(Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use mship_liquid::geom::vec2;

    use super::*;
    use crate::input::{Input, Key};
    use crate::ui::tests::{NIO, Run, targets};

    fn mac(i: u8) -> String {
        format!("02:00:00:00:00:{i:02X}")
    }

    fn of(what: &'static str, i: u8) -> Act {
        Act::Of(what, mac(i))
    }

    /// Open, and the search over.
    fn open(scene: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::Bluetooth);
        r.pass(12.0);
        r
    }

    fn polls(r: &Run) -> usize {
        r.asked_for(|o| matches!(o, Op::BtStatus))
    }

    fn scans(r: &Run) -> usize {
        r.asked_for(|o| matches!(o, Op::BtScan))
    }

    #[test]
    fn it_reads_and_searches_once_by_itself_and_again_when_asked() {
        let mut r = Run::open(Place::Bluetooth);
        assert!(r.says("mothershipOS") && r.says("02:00:00:00:00:01") && r.says("Pocket Buds") && r.says("Searching"));
        assert!(!r.has(Act::Page("scan")));
        r.pass(12.0);
        assert_eq!(scans(&r), 1);
        assert!(r.says("Living room speaker") && r.says("Unnamed device") && r.says("Zoë"));
        r.tap(Act::Page("scan"));
        assert_eq!(scans(&r), 2);
        assert!(r.says("Searching") && r.says("Living room speaker"), "what was found stays while it looks again");
    }

    #[test]
    fn found_devices_come_out_one_by_one_and_unnamed_ones_are_last() {
        let mut r = Run::new("3");
        r.go(Place::Bluetooth);
        let rows = |r: &Run| r.app.hits().iter().filter(|h| matches!(h.act, Act::Of("pair", _))).count();
        let mut seen = vec![rows(&r)];
        for _ in 0..720 {
            r.now += 1.0 / 60.0;
            r.frame();
            if seen.last() != Some(&rows(&r)) {
                seen.push(rows(&r));
            }
        }
        assert_eq!(seen, [0, 1, 2, 3, 4, 5, 6, 7]);
        let y = |i| r.find(&of("pair", i)).unwrap().rect.y;
        assert!([0x20, 0x21, 0x22, 0x24, 0x25, 0x26].iter().all(|i| y(*i) < y(0x23)));
    }

    #[test]
    fn the_switches_send_what_they_show() {
        let mut r = open("3");
        r.tap(Act::Page("visible"));
        assert!(r.sent().contains(&Op::BtDiscoverable { on: true }));
        r.pass(1.0);
        r.tap(Act::Page("power"));
        assert!(r.sent().contains(&Op::BtPower { on: false }));
        r.pass(1.0);
        assert!(r.says("Bluetooth is off") && !r.has(Act::Page("visible")) && !r.has(of("connect", 0x11)) && !r.has(of("forget-ask", 0x11)));
        assert!(!r.has(Act::Page("scan")));
        let n = scans(&r);
        r.tap(Act::Page("power"));
        r.pass(1.0);
        assert!(r.sent().contains(&Op::BtPower { on: true }));
        assert_eq!(scans(&r), n + 1, "switched on, it looks around");
    }

    #[test]
    fn a_refused_switch_goes_back_and_says_why() {
        let mut r = open("errors");
        r.tap(Act::Page("power"));
        r.pass(0.5);
        assert!(r.says("Couldn't turn it off") && r.has(Act::Page("visible")) && r.app.toast.is_none(), "{:?}", r.texts());
        r.tap(Act::Page("visible"));
        r.pass(0.5);
        assert!(r.says("Couldn't change who sees it"));
    }

    #[test]
    fn connect_disconnect_and_forget_which_asks_first() {
        let mut r = Run::open(Place::Bluetooth);
        r.tap(of("connect", 0x11));
        assert!(r.sent().contains(&Op::BtConnect { mac: mac(0x11) }) && r.says("connecting") && !r.has(of("connect", 0x11)));
        r.pass(3.0);
        assert!(r.has(of("disconnect", 0x11)));
        r.tap(of("disconnect", 0x10));
        r.pass(1.0);
        assert!(r.sent().contains(&Op::BtDisconnect { mac: mac(0x10) }) && r.has(of("connect", 0x10)));
        r.tap(of("forget-ask", 0x11));
        r.pass(1.0);
        assert!(r.sheet() && r.says("Forget Desk Keyboard?"));
        targets(&r, "forget");
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && !r.sent().contains(&Op::BtRemove { mac: mac(0x11) }));
        r.tap(of("forget-ask", 0x11));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert!(r.sent().contains(&Op::BtRemove { mac: mac(0x11) }) && !r.says("Desk Keyboard"));
    }

    #[test]
    fn a_connect_that_fails_says_why_below_the_device_in_words() {
        let mut r = Run::open(Place::Bluetooth);
        r.tap(of("connect", 0x12));
        r.pass(3.0);
        assert!(r.says("switched on") && !r.says("org.bluez") && r.has(of("connect", 0x12)), "{:?}", r.texts());
        r.tap(of("connect", 0x12));
        r.pass(0.1);
        assert!(!r.says("switched on"), "gone when it is tried again");
    }

    #[test]
    fn pairing_asks_shows_that_it_works_and_closes_when_done() {
        let mut r = open("3");
        r.tap(of("pair", 0x20));
        r.pass(1.0);
        assert!(r.sheet() && r.says("Pair with Living") && r.says("pairing mode"));
        targets(&r, "pair");
        r.tap(Act::Page("yes"));
        r.pass(0.5);
        assert!(r.sent().contains(&Op::BtPair { mac: mac(0x20) }) && r.says("Pairing with") && r.sheet());
        r.pass(4.0);
        assert!(!r.sheet() && r.says("Paired with") && r.has(of("disconnect", 0x20)) && !r.has(of("pair", 0x20)));
    }

    #[test]
    fn a_pairing_that_fails_says_why_and_can_be_tried_again() {
        let mut r = open("3");
        r.tap(of("pair", 0x21));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(7.0);
        assert!(r.sheet() && r.says("Couldn't pair with Car Kit") && r.says("code") && !r.says("org.bluez"));
        targets(&r, "failed");
        r.tap(Act::Page("yes"));
        r.pass(0.5);
        assert_eq!(r.asked_for(|o| matches!(o, Op::BtPair { .. })), 2);
        r.pass(6.0);
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && r.says("can't type"), "and it stays below its row: {:?}", r.texts());
    }

    #[test]
    fn a_hidden_pairing_goes_on_in_its_row_and_only_one_at_a_time() {
        let mut r = open("3");
        r.tap(of("pair", 0x21));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(0.5);
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && r.says("pairing…") && !r.has(of("pair", 0x20)));
        r.pass(6.0);
        assert!(!r.sheet() && r.says("can't type") && r.has(of("pair", 0x20)));
    }

    #[test]
    fn a_new_result_waits_while_a_row_is_under_the_finger_and_the_tap_counts() {
        let mut r = open("3");
        r.tap(Act::Page("scan"));
        r.pass(9.5);
        let p = r.at(&of("pair", 0x22)).center();
        r.app.input(Input::Down(p), r.now);
        r.pass(1.0);
        r.app.input(Input::Up(p), r.now);
        r.pass(1.0);
        assert!(r.sheet() && r.says("Pair with Travel Mouse?"));
    }

    #[test]
    fn lent_or_missing_says_so_and_nothing_else_works() {
        let mut r = Run::with(lent(), NIO);
        r.go(Place::Bluetooth);
        assert!(r.says("Lent to PixelOS") && !r.has(Act::Page("power")) && !r.has(Act::Page("visible")) && !r.has(Act::Page("scan")), "{:?}", r.texts());
        assert!(r.has(Act::Go(Place::VmHardware("pixelos".into()))) && scans(&r) == 0);
        targets(&r, "lent");
        let mut r = open("bare");
        assert!(r.says("No Bluetooth") && !r.says("My devices") && !r.has(Act::Page("power")) && scans(&r) == 0);
    }

    #[test]
    fn an_unreachable_daemon_is_said_on_the_page_not_as_toasts() {
        let mut r = open("down");
        assert!(r.says("Can't read Bluetooth") && r.says("not running") && r.app.toast.is_none());
    }

    #[test]
    fn late_answers_after_the_page_was_left_do_nothing() {
        let mut r = Run::open(Place::Bluetooth);
        r.tap(of("connect", 0x12));
        r.key(Key::Back);
        r.pass(15.0);
        assert!(r.place().is_none() && r.app.toast.is_none() && !r.sheet());
    }

    #[test]
    fn it_asks_every_four_seconds_only_while_seen_and_rests_between() {
        let mut r = open("3");
        let n = polls(&r);
        r.pass(12.0);
        assert!((2..=4).contains(&(polls(&r) - n)), "{}", polls(&r) - n);
        let f = r.pass(0.05);
        assert!(matches!(f.next, Next::At(t) if t - r.now > 0.5), "{:?}", f.next);
        r.act(Act::Show("pixelos".into()));
        r.pass(0.5);
        let n = polls(&r);
        r.pass(2.0);
        assert_eq!(polls(&r), n);
    }

    #[test]
    fn thirty_devices_scroll_and_every_target_is_large_and_alone() {
        let mut r = open("many");
        r.pass(6.0);
        targets(&r, "many");
        assert!(r.app.scroll().max > 500.0);
        r.touch(vec2(200.0, 700.0), vec2(0.0, -400.0));
        r.pass(2.0);
        targets(&r, "scrolled");
    }
}
