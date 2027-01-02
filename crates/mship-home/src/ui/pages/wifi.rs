//! Wi-Fi: the switch, the network the phone is on, what is in the air, what is saved. A secured network's password is
//! typed on a sheet that stays until it has worked.

use std::cell::RefCell;
use std::rc::Rc;

use mship_core::api::Op;
use mship_core::status::{WifiNetwork, WifiStatus};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::{Face, Material};
use serde_json::Value;

use crate::input::{Input, Key};
use crate::ui::{Kind, Wish};
use crate::ui::cards::{GAP, Moves, Question, Row, Tail, busy, calm, card, entry, hair, heading, para, row};
use crate::ui::field::Field;
use crate::ui::kit::{Act, CLEAR, Cx, Fx, Out, Tone, button, round_button};
use crate::ui::layout::{Line, lines};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// how often the state is asked while the page is seen
const POLL_S: f64 = 4.0;
/// WPA's longest
const PASSWORD_MAX: usize = 64;

const RADIO: Act = Act::Page("radio");
const SCAN: Act = Act::Page("scan");
const LEAVE: Act = Act::Page("leave");
/// agreed to, on the question
const RADIO_OFF: Act = Act::Page("radio-off");
const LEAVE_YES: Act = Act::Page("leave-yes");
/// asked before what cuts the phone's own way in
const CUTS: &str = "SSH is reachable over this Wi-Fi and will stop. The USB cable still works.";
const TAKE: Act = Act::Page("take");
// the password's sheet
const EYE: Act = Act::Page("eye");
const FIELD: Act = Act::Page("field");
const CONNECT: Act = Act::Page("connect");
const CANCEL: Act = Act::Page("cancel");
/// from the sheet to the page: take what was typed and join
const TYPED: Act = Act::Page("typed");

#[derive(Default)]
pub struct Wifi {
    status: Option<WifiStatus>,
    nets: Option<Vec<WifiNetwork>>,
    /// when the state is asked again
    next: Option<f64>,
    polling: bool,
    poll_why: Option<String>,
    /// the radio was on and ours: networks can be looked for
    usable: bool,
    scanning: bool,
    scan_why: Option<String>,
    /// switched a moment ago, until mothershipd has answered
    radio: Option<bool>,
    radio_why: Option<String>,
    joining: Option<String>,
    /// the network that didn't work, and why
    failed: Option<(String, String)>,
    leaving: bool,
    leave_why: Option<String>,
    forgetting: Option<String>,
    forget_why: Option<(String, String)>,
    taking: bool,
    take_why: Option<String>,
    /// what the password's sheet and this page share
    form: Option<Rc<RefCell<Form>>>,
    moves: Moves,
}

// ------------------------------------------------ words

/// mothershipd's (and under it nmcli's) words as a sentence for the user.
pub(super) fn sentence(e: &str) -> String {
    let e = e.strip_prefix("Connection activation failed: ").unwrap_or(e);
    // "(os error 30)" says nothing to anybody
    let e = match e.find(" (os error ") {
        Some(i) => &e[..i],
        None => e,
    };
    let e = e.trim().trim_end_matches('.');
    let stop = if e.ends_with(['?', '!']) { "" } else { "." };
    let mut c = e.chars();
    match c.next() {
        Some(first) if !e.starts_with("mothership") => format!("{}{}{stop}", first.to_uppercase(), c.as_str()),
        _ => format!("{e}{stop}"),
    }
}

fn why(e: &str) -> String {
    let has = |s: &str| e.contains(s);
    if has("Secrets were required") || has("psk: property is invalid") || has("wep-key") {
        "Wrong password?".into()
    } else if has("No network with SSID") {
        "It's out of reach.".into()
    } else if has("interrupted") {
        "It was interrupted.".into()
    } else if has("journalctl") {
        "That didn't work. The saved password may be old.".into()
    } else if has("imeout") {
        "It took too long.".into()
    } else if has("Not authorized") {
        "mothershipOS isn't allowed to change the network.".into()
    } else {
        sentence(e)
    }
}

/// The band of a frequency in MHz.
fn band(mhz: f64) -> &'static str {
    match mhz {
        f if f >= 5925.0 => "6 GHz",
        f if f >= 4900.0 => "5 GHz",
        _ => "2.4 GHz",
    }
}

/// (its symbol, the word) for a signal in %.
fn strength(percent: i32) -> (&'static str, &'static str) {
    match percent {
        76.. => ("wifi-4", "excellent"),
        51..=75 => ("wifi-3", "good"),
        26..=50 => ("wifi-2", "ok"),
        _ => ("wifi-1", "weak"),
    }
}

/// The line under the network the phone is on; what nobody knows isn't said.
fn connected_line(s: &WifiStatus) -> String {
    let mut all = vec!["connected".to_string()];
    all.extend(s.ip.clone());
    all.extend(s.freq.map(|f| band(f).to_string()));
    all.extend(s.signal.map(|d| format!("{d} dBm")));
    all.join(", ")
}

fn state_word(state: &str) -> &str {
    match state.split(" (").next().unwrap_or("") {
        "connecting" => "connecting…",
        // the title above it says that already
        "disconnected" => "",
        "unavailable" => "not available",
        "unmanaged" => "not managed by mothershipOS",
        other => other,
    }
}

/// The shortest password the network's kind can have.
fn shortest(security: &str) -> usize {
    if security.contains("WEP") { 5 } else { 8 }
}

// ------------------------------------------------ pieces the SSH page uses too

/// The keyboard for a password.
fn keyboard(fx: &mut Fx, on: bool) {
    fx.wish(Wish::Keyboard(on.then_some(Kind::Password)));
}

/// A button that can't be pressed now: flat, grey, and no touch.
pub(super) fn dead_button(cx: &Cx, out: &mut Out, r: Rect, word: &str, act: &Act) {
    let t = cx.theme;
    out.glass(r, r.h / 2.0, CLEAR, Material { shadow: 0.0, ..t.glass.off }, None);
    let l = Line::new(&cx.m, word, vec2(0.0, 0.0), Face::Bold, t.text.body_dot);
    let c = r.center();
    out.line("button", &format!("{act:?}"), &Line { pos: vec2(c.x - l.size.x / 2.0, c.y - l.size.y / 2.0), ..l }, calm(t.text.dim));
}

/// A row that draws only when it can be seen; where it is can be touched all the same. Returns its height.
pub(super) fn listed(cx: &Cx, out: &mut Out, at: Rect, who: &str, r: &Row) -> f32 {
    if out.sees(rect(at.x, at.y, at.w, 160.0)) {
        return row(cx, out, at, who, r);
    }
    let mut unseen = Out::default();
    let h = row(cx, &mut unseen, at, who, r);
    for x in unseen.hits {
        out.hit(x.rect, x.round, x.act);
    }
    h
}

/// A sheet's title and the line below it. Returns the height.
pub(super) fn sheet_head(cx: &Cx, out: &mut Out, at: Rect, title: &str, sub: &str) -> f32 {
    let t = cx.theme;
    let ls = lines(&cx.m, title, vec2(at.x + 4.0, at.y), Face::Bold, t.text.name_dot, at.w - 8.0, 2);
    out.lines("sheet-title", "", &ls, cx.ink(t.text.bright));
    let mut y = at.y + ls.iter().map(|l| l.size.y).sum::<f32>() + 4.0;
    if !sub.is_empty() {
        y += para(cx, out, rect(at.x + 4.0, y, at.w - 8.0, 0.0), "sheet-sub", sub, t.text.dim, 6);
    }
    y - at.y
}

/// A password's line with its eye. Returns the height.
#[allow(clippy::too_many_arguments)]
pub(super) fn password(cx: &Cx, out: &mut Out, at: Rect, field: &Field, name: &str, hint: &str, focused: bool, act: Act, eye: Act) -> f32 {
    let h = entry(cx, out, rect(at.x, at.y, at.w - 60.0, 0.0), "", field, name, hint, focused, act);
    out.secret |= !field.masked && !field.text().is_empty();
    let symbol = if field.masked { "eye" } else { "eye-off" };
    round_button(cx, out, rect(at.right() - 48.0, at.y + (h - 48.0) / 2.0, 48.0, 48.0), symbol, eye);
    h
}

// ------------------------------------------------ the password's sheet

/// Shared with the page, which asks and gets the answer. It is never printed: the field holds a password.
struct Form {
    ssid: String,
    security: String,
    field: Field,
    busy: bool,
    why: Option<String>,
    /// the sheet is gone
    closed: bool,
}

fn secret() -> Field {
    let mut f = Field::new("", PASSWORD_MAX);
    f.masked = true;
    f
}

impl Form {
    fn long_enough(&self) -> bool {
        self.field.text().chars().count() >= shortest(&self.security)
    }

    /// What was typed, and none of it is left here.
    fn take(&mut self) -> String {
        let masked = self.field.masked;
        let typed = std::mem::replace(&mut self.field, secret()).text();
        self.field.masked = masked;
        typed
    }
}

struct Join {
    form: Rc<RefCell<Form>>,
    asked_keyboard: bool,
}

impl Join {
    fn go(&self, fx: &mut Fx) {
        let mut f = self.form.borrow_mut();
        if !f.busy && f.long_enough() {
            (f.busy, f.why) = (true, None);
            fx.down(TYPED);
        }
    }
}

impl Page for Join {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let f = self.form.borrow();
        let mut y = at.y + 4.0;
        y += sheet_head(cx, out, rect(at.x, y, at.w, 0.0), &f.ssid, &format!("Password ({})", f.security)) + 12.0;
        y += password(cx, out, rect(at.x, y, at.w, 0.0), &f.field, "wifi-password", "password", !f.busy, FIELD, EYE) + 8.0;
        let (note, color) = match &f.why {
            Some(e) => (e.clone(), t.text.error),
            None if f.busy => (String::new(), t.text.dim),
            None => (format!("At least {} letters.", shortest(&f.security)), t.text.dim),
        };
        y += para(cx, out, rect(at.x + 8.0, y, at.w - 16.0, 0.0), "join-note", &note, color, 4) + 12.0;
        let w = (at.w - 12.0) / 2.0;
        button(cx, out, rect(at.x, y, w, 56.0), "", "Cancel", Tone::Plain, CANCEL);
        let right = rect(at.x + w + 12.0, y, w, 56.0);
        if f.busy {
            dead_button(cx, out, right, "Joining", &CONNECT);
            busy(cx, out, vec2(right.right() - 24.0, right.center().y));
        } else if f.long_enough() {
            button(cx, out, right, "", "Connect", Tone::Main, CONNECT);
        } else {
            dead_button(cx, out, right, "Connect", &CONNECT);
        }
        y + 56.0 + 4.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == EYE {
            let mut f = self.form.borrow_mut();
            f.field.masked = !f.field.masked;
        } else if *a == FIELD {
            keyboard(fx, true);
        } else if *a == CONNECT {
            self.go(fx);
        } else if *a == CANCEL {
            fx.close = true;
        }
    }

    fn typed(&mut self, _cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if *i == Input::Key(Key::Enter) {
            self.go(fx);
            return true;
        }
        let mut f = self.form.borrow_mut();
        let used = !f.busy && f.field.input(i);
        if used {
            f.why = None;
        }
        used
    }

    fn tick(&mut self, _cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !std::mem::replace(&mut self.asked_keyboard, true) {
            keyboard(fx, true);
        }
        None
    }

    fn closed(&mut self, fx: &mut Fx) {
        let mut f = self.form.borrow_mut();
        f.take();
        f.closed = true;
        keyboard(fx, false);
    }
}

// ------------------------------------------------ the page

impl Wifi {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Wifi {
        Wifi::default()
    }

    /// The newest state there is: our own, before that the one of the home screen's topic.
    fn state<'a>(&'a self, cx: &'a Cx) -> Option<&'a WifiStatus> {
        self.status.as_ref().or(cx.model.host.as_ref().map(|h| &h.wifi))
    }

    /// Lent to a VM: its name.
    fn lent<'a>(cx: &'a Cx, s: &'a WifiStatus) -> Option<&'a str> {
        if s.owner == "host" || s.owner.is_empty() {
            return None;
        }
        let dir = s.owner.strip_prefix("vm:").unwrap_or(&s.owner);
        let id = dir.rsplit('/').next().unwrap_or(dir);
        Some(if s.owner_name.is_empty() { cx.model.vm(id).map_or(id, |v| &v.name) } else { &s.owner_name })
    }

    fn connected(s: &WifiStatus) -> Option<&str> {
        s.ssid.as_deref().filter(|_| s.state == "connected")
    }

    /// The phone may be worked on from elsewhere: SSH is open on the Wi-Fi it is connected to.
    fn way_in(cx: &Cx, s: &WifiStatus) -> bool {
        Self::connected(s).is_some() && cx.model.host.as_ref().is_none_or(|h| h.ssh.enabled && h.ssh.listen == "all")
    }

    /// Asked before Wi-Fi goes off, wherever it is switched, if that cuts the phone's own way in.
    pub fn off_question(cx: &Cx, s: &WifiStatus) -> Option<Question> {
        Self::way_in(cx, s).then(|| Question {
            symbol: "wifi-4",
            title: "Switch Wi-Fi off?".into(),
            text: CUTS.into(),
            verb: "Switch off",
            tone: Tone::Main,
            act: RADIO_OFF,
        })
    }

    fn switch(&mut self, on: bool, fx: &mut Fx) {
        if self.radio.is_none() {
            (self.radio, self.radio_why) = (Some(on), None);
            fx.ask(Op::WifiRadio { on }, "radio");
        }
    }

    fn leave(&mut self, fx: &mut Fx) {
        if !self.leaving {
            (self.leaving, self.leave_why) = (true, None);
            fx.ask(Op::WifiDisconnect, "leave");
        }
    }

    fn scan(&mut self, fx: &mut Fx) {
        if !self.scanning {
            (self.scanning, self.scan_why) = (true, None);
            fx.ask(Op::WifiScan, "scan");
        }
    }

    fn join(&mut self, ssid: &str, password: String, fx: &mut Fx) {
        (self.joining, self.failed) = (Some(ssid.into()), None);
        fx.ask(Op::WifiConnect { ssid: ssid.into(), password }, "join");
    }

    /// The networks as listed: the strongest first, one per name, without the one shown above.
    fn listing(&self, s: &WifiStatus) -> Vec<WifiNetwork> {
        let on = Self::connected(s);
        let mut all: Vec<&WifiNetwork> = self.nets.iter().flatten().filter(|n| !n.ssid.is_empty() && Some(n.ssid.as_str()) != on).collect();
        all.sort_by_key(|n| -n.signal);
        let mut seen: Vec<&str> = vec![];
        all.retain(|n| {
            let new = !seen.contains(&n.ssid.as_str());
            seen.push(&n.ssid);
            new
        });
        all.into_iter().cloned().collect()
    }

    fn lent_card(&self, cx: &Cx, out: &mut Out, at: Rect, vm: &str) -> f32 {
        let t = cx.theme;
        card(cx, out, at, |out, at| {
            let mut y = at.y + 10.0;
            let ls = lines(&cx.m, &format!("Wi-Fi is lent to {vm}."), vec2(at.x, y), Face::Bold, t.text.body_dot, at.w, 3);
            out.lines("lent", "", &ls, cx.ink(t.text.warn));
            y += ls.iter().map(|l| l.size.y).sum::<f32>() + 4.0;
            let (note, color) = match &self.take_why {
                Some(e) => (e.as_str(), t.text.error),
                None => ("Take it back to change networks.", t.text.dim),
            };
            y += para(cx, out, rect(at.x, y, at.w, 0.0), "lent-note", note, color, 4) + 12.0;
            let r = rect(at.x, y, at.w, 48.0);
            if self.taking {
                dead_button(cx, out, r, "Taking it back", &TAKE);
                busy(cx, out, vec2(r.right() - 24.0, r.center().y));
            } else {
                button(cx, out, r, "", "Take back", Tone::Main, TAKE);
            }
            y + 48.0 + 10.0 - at.y
        }) + GAP
    }

    /// The switch, and the network the phone is on.
    fn top_card(&mut self, cx: &Cx, out: &mut Out, at: Rect, s: &WifiStatus, lent: bool) -> f32 {
        let on = self.radio.unwrap_or(s.radio);
        let k = self.moves.flag(cx, out, "radio", on);
        let radio_sub = match (&self.radio, &self.radio_why) {
            (Some(true), _) => "turning on…",
            (Some(false), _) => "turning off…",
            (None, Some(e)) => e,
            _ => "",
        };
        let joining = self.joining.as_deref().or(s.ssid.as_deref().filter(|_| s.state.starts_with("connecting")));
        // (symbol, title, line below, what stands at the end)
        let now: Option<(&str, String, String, Tail)> = match (Self::connected(s), joining) {
            _ if !s.radio => None,
            // its row in the list is at work: it isn't shown twice
            (_, Some(j)) if self.nets.iter().flatten().any(|n| n.ssid == j) => {
                Some(("wifi-0", "Connecting…".into(), String::new(), Tail::None))
            }
            (_, Some(j)) => Some(("wifi-0", j.into(), "connecting…".into(), Tail::Busy)),
            (Some(ssid), None) => {
                let sub = match &self.leave_why {
                    _ if self.leaving => "disconnecting…".into(),
                    Some(e) => e.clone(),
                    None => connected_line(s),
                };
                let tail = match () {
                    _ if lent => Tail::None,
                    _ if self.leaving => Tail::Busy,
                    _ => Tail::Round("unlink", &LEAVE),
                };
                Some(("check", ssid.into(), sub, tail))
            }
            (None, None) => {
                // a network that failed and isn't listed (any more) is spoken of here
                let failed = self.failed.as_ref().filter(|f| !self.nets.iter().flatten().any(|n| n.ssid == f.0));
                let sub = failed.map_or_else(|| state_word(&s.state).to_string(), |f| format!("{}: {}", f.0, f.1));
                Some(("wifi-0", "Not connected".into(), sub, Tail::None))
            }
        };
        card(cx, out, at, |out, at| {
            let mut y = at.y;
            let radio = Row {
                symbol: "wifi-4",
                title: "Wi-Fi",
                sub: radio_sub,
                tail: Tail::Switch(k),
                act: (!lent && self.radio.is_none()).then_some(&RADIO),
                dead: lent,
                sub_lines: 3,
                ..Row::default()
            };
            y += row(cx, out, Rect { y, ..at }, "radio", &radio);
            if let Some((symbol, title, sub, tail)) = &now {
                hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                y += row(cx, out, Rect { y, ..at }, "now", &Row { symbol, title, sub, tail: *tail, sub_lines: 3, ..Row::default() });
            }
            y - at.y
        }) + GAP
    }

    /// Under a network's name: how it is, or what became of joining it.
    fn line(&self, s: &WifiStatus, n: &WifiNetwork) -> String {
        if self.joining.as_ref() == Some(&n.ssid) {
            return "connecting…".into();
        }
        if let Some((_, e)) = self.failed.as_ref().filter(|f| f.0 == n.ssid) {
            let tap = if n.security.is_empty() { "" } else { " Tap to enter the password." };
            return format!("{e}{tap}");
        }
        // the one the phone is on is shown above, by the state: a scan's word for it may be old
        let mut all: Vec<&str> = vec![];
        if s.saved.contains(&n.ssid) {
            all.push("saved");
        }
        all.push(&n.band);
        all.push(if n.security.is_empty() { "open, not encrypted" } else { &n.security });
        all.push(strength(n.signal).1);
        all.join(", ")
    }

    fn networks(&self, cx: &Cx, out: &mut Out, at: Rect, s: &WifiStatus, lent: bool) -> f32 {
        let t = cx.theme;
        let list = self.listing(s);
        if lent && list.is_empty() {
            return 0.0;
        }
        let head = heading(cx, out, at, "Networks");
        if self.scanning {
            busy(cx, out, vec2(at.right() - 22.0, at.y + head / 2.0 - 4.0));
        }
        let mut y = at.y + head;
        let note = |y: f32| rect(at.x + 6.0, y, at.w - 12.0, 0.0);
        if let Some(e) = &self.scan_why {
            let text = format!("Couldn't look for networks. {e}");
            y += para(cx, out, note(y), "scan-why", &text, t.text.error, 4) + 8.0;
        }
        if list.is_empty() {
            let text = match &self.nets {
                None if self.scanning => "Looking for networks…",
                None => "",
                Some(_) if Self::connected(s).is_some() => "No other network found.",
                Some(_) => "No network found. Tap the round arrows to look again.",
            };
            y += para(cx, out, note(y), "none", text, t.text.dim, 3) + GAP;
            return y - at.y;
        }
        let texts: Vec<(String, Act)> = list.iter().map(|n| (self.line(s, n), Act::Of("net", n.ssid.clone()))).collect();
        y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
            let mut y = at.y;
            for (i, (n, (sub, act))) in list.iter().zip(&texts).enumerate() {
                if i > 0 {
                    hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                }
                let joining = self.joining.as_ref() == Some(&n.ssid);
                let failed = self.failed.as_ref().is_some_and(|f| f.0 == n.ssid);
                let r = Row {
                    symbol: strength(n.signal).0,
                    title: &n.ssid,
                    sub,
                    tail: if joining { Tail::Busy } else { Tail::Go },
                    act: (!lent && self.joining.is_none()).then_some(act),
                    color: failed.then_some(t.text.warn),
                    calm: true,
                    dead: lent,
                    sub_lines: 3,
                };
                y += listed(cx, out, Rect { y, ..at }, &n.ssid, &r);
            }
            y - at.y
        }) + GAP;
        y - at.y
    }

    /// The saved ones, in reach or not.
    fn saved(&self, cx: &Cx, out: &mut Out, at: Rect, s: &WifiStatus) -> f32 {
        let t = cx.theme;
        let mut y = at.y + heading(cx, out, at, "Saved networks");
        if s.saved.is_empty() {
            y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "no-saved", "No saved networks yet.", t.text.dim, 2) + GAP;
            return y - at.y;
        }
        let acts: Vec<Act> = s.saved.iter().map(|n| Act::Of("forget", n.clone())).collect();
        let on = Self::connected(s);
        y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
            let mut y = at.y;
            for (i, (name, act)) in s.saved.iter().zip(&acts).enumerate() {
                if i > 0 {
                    hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
                }
                let forgetting = self.forgetting.as_ref() == Some(name);
                let why = self.forget_why.as_ref().filter(|f| &f.0 == name).map(|f| f.1.as_str());
                let sub = match why {
                    _ if forgetting => "forgetting…",
                    Some(e) => e,
                    None if on == Some(name.as_str()) => "connected",
                    None => "",
                };
                let tail = if forgetting { Tail::Busy } else { Tail::Round("remove", act) };
                let r = Row {
                    symbol: "key",
                    title: name,
                    sub,
                    tail,
                    calm: true,
                    color: why.map(|_| t.text.error),
                    sub_lines: 3,
                    ..Row::default()
                };
                y += listed(cx, out, Rect { y, ..at }, &format!("saved/{name}"), &r);
            }
            y - at.y
        }) + GAP;
        y - at.y
    }

    /// A network was tapped.
    fn pick(&mut self, cx: &Cx, ssid: &str, fx: &mut Fx) {
        let Some(s) = self.state(cx) else { return };
        if self.joining.is_some() || Self::lent(cx, s).is_some() {
            return;
        }
        let Some(n) = self.nets.iter().flatten().find(|n| n.ssid == ssid) else { return };
        // a saved one that just failed may have an old password
        let failed = self.failed.as_ref().is_some_and(|f| f.0 == ssid);
        let (saved, open) = (s.saved.iter().any(|x| x == ssid), n.security.is_empty());
        if saved && (open || !failed) {
            return self.join(ssid, String::new(), fx);
        }
        if open {
            return fx.sheet(Question {
                symbol: "wifi-4",
                title: ssid.into(),
                text: "Open network: what you send isn't encrypted. Connect?".into(),
                verb: "Connect",
                tone: Tone::Main,
                act: Act::Of("open-yes", ssid.into()),
            });
        }
        let form = Rc::new(RefCell::new(Form {
            ssid: ssid.into(),
            security: n.security.clone(),
            field: secret(),
            busy: false,
            why: None,
            closed: false,
        }));
        self.form = Some(form.clone());
        fx.sheet(Join { form, asked_keyboard: false });
    }

    /// The sheet that is still there for `ssid`.
    fn open_form(&self, ssid: &str) -> Option<&Rc<RefCell<Form>>> {
        self.form.as_ref().filter(|f| {
            let f = f.borrow();
            !f.closed && f.ssid == ssid
        })
    }
}

impl Page for Wifi {
    fn title(&self, _cx: &Cx) -> String {
        "Wi-Fi".into()
    }

    fn action(&self, cx: &Cx) -> Option<(&'static str, Act)> {
        let s = self.state(cx)?;
        (cx.model.connected && s.present && s.radio && Self::lent(cx, s).is_none()).then_some(("refresh", SCAN))
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let top = at.y;
        let mut at = at;
        let note = |x: Rect| rect(x.x + 6.0, x.y, x.w - 12.0, 0.0);
        if !cx.model.connected {
            let text = match self.state(cx) {
                Some(_) => "mothershipOS's service doesn't answer: what you see may be old, and nothing can be changed now.",
                None => "mothershipOS's service doesn't answer.",
            };
            at.y += para(cx, out, note(at), "down", text, t.text.warn, 4) + GAP;
        } else if let Some(e) = &self.poll_why {
            let text = format!("Couldn't read the state of Wi-Fi. {e}");
            at.y += para(cx, out, note(at), "poll-why", &text, t.text.warn, 4) + GAP;
        }
        // a copy: drawing changes what moves
        let Some(s) = self.state(cx).cloned() else {
            if cx.model.connected && self.poll_why.is_none() {
                at.y += para(cx, out, note(at), "looking", "Looking…", t.text.dim, 1);
            }
            return at.y - top;
        };
        if !s.present {
            at.y += para(cx, out, note(at), "none-there", "This phone has no Wi-Fi that mothershipOS can use.", t.text.dim, 4);
            return at.y - top;
        }
        let lent = Self::lent(cx, &s).map(str::to_string);
        if let Some(vm) = &lent {
            at.y += self.lent_card(cx, out, at, vm);
        }
        at.y += self.top_card(cx, out, at, &s, lent.is_some());
        if s.radio {
            at.y += self.networks(cx, out, at, &s, lent.is_some());
        } else {
            at.y += para(cx, out, note(at), "off", "Turn Wi-Fi on to see the networks around you.", t.text.dim, 3) + GAP;
        }
        at.y += self.saved(cx, out, at, &s);
        at.y - top
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == SCAN {
            self.scan(fx);
        } else if *a == RADIO && self.radio.is_none() {
            let Some(s) = self.state(cx) else { return };
            match Self::off_question(cx, s).filter(|_| s.radio) {
                Some(q) => fx.sheet(q),
                None => self.switch(!s.radio, fx),
            }
        } else if *a == RADIO_OFF {
            self.switch(false, fx);
        } else if *a == LEAVE && !self.leaving {
            let Some(s) = self.state(cx) else { return };
            match Self::connected(s).filter(|_| Self::way_in(cx, s)) {
                Some(ssid) => fx.sheet(Question {
                    symbol: "unlink",
                    title: format!("Disconnect from {ssid}?"),
                    text: CUTS.into(),
                    verb: "Disconnect",
                    tone: Tone::Main,
                    act: LEAVE_YES,
                }),
                None => self.leave(fx),
            }
        } else if *a == LEAVE_YES {
            self.leave(fx);
        } else if *a == TAKE && !self.taking {
            (self.taking, self.take_why) = (true, None);
            fx.ask(Op::HandoverTake { items: vec!["internet".into()] }, "take");
        } else if *a == TYPED {
            // from the sheet: the password goes from its field into the request, and stays nowhere
            let Some(form) = self.form.clone() else { return };
            let (ssid, password) = {
                let mut f = form.borrow_mut();
                (f.ssid.clone(), f.take())
            };
            self.join(&ssid, password, fx);
        } else if let Act::Of("net", ssid) = a {
            self.pick(cx, ssid, fx);
        } else if let Act::Of("open-yes", ssid) = a {
            if self.joining.is_none() && self.state(cx).is_some_and(|s| Self::lent(cx, s).is_none()) {
                self.join(ssid, String::new(), fx);
            }
        } else if let Act::Of("forget", ssid) = a {
            if self.forgetting.is_none() {
                fx.sheet(Question {
                    symbol: "remove",
                    title: format!("Forget {ssid}?"),
                    text: "Its password is forgotten. To join it again you have to type it.".into(),
                    verb: "Forget",
                    tone: Tone::Danger,
                    act: Act::Of("forget-yes", ssid.clone()),
                });
            }
        } else if let Act::Of("forget-yes", ssid) = a {
            (self.forgetting, self.forget_why) = (Some(ssid.clone()), None);
            fx.ask(Op::WifiForget { ssid: ssid.clone() }, "forget");
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !cx.model.connected {
            // what was asked is lost with it, and it is all asked again afterwards
            (self.next, self.polling, self.usable, self.scanning) = (None, false, false, false);
            return None;
        }
        if !self.polling && self.next.is_none_or(|t| cx.now >= t) {
            (self.polling, self.next) = (true, Some(cx.now + POLL_S));
            fx.ask(Op::WifiStatus, "status");
        }
        if let Some(s) = self.state(cx) {
            let usable = s.present && s.radio && Self::lent(cx, s).is_none();
            let (off, was) = (!s.radio, self.usable);
            self.usable = usable;
            if off {
                self.nets = None;
            }
            // on opening, when the radio comes on, when it is ours again
            if usable && !was {
                self.scan(fx);
            }
        }
        self.next.filter(|_| !self.polling)
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        let state = |r: Result<Value, String>| {
            r.and_then(|v| serde_json::from_value::<WifiStatus>(v).map_err(|_| "mothershipd's answer makes no sense".to_string()))
        };
        match name {
            "status" => {
                self.polling = false;
                match state(r) {
                    Ok(s) => (self.status, self.poll_why) = (Some(s), None),
                    Err(e) => self.poll_why = Some(why(&e)),
                }
            }
            "scan" => {
                self.scanning = false;
                match r.map(serde_json::from_value::<Vec<WifiNetwork>>) {
                    Ok(Ok(n)) => self.nets = Some(n),
                    Ok(Err(_)) => self.scan_why = Some("mothershipd's answer makes no sense.".into()),
                    Err(e) => self.scan_why = Some(why(&e)),
                }
            }
            "radio" => {
                self.radio = None;
                match state(r) {
                    Ok(s) => self.status = Some(s),
                    Err(e) => self.radio_why = Some(why(&e)),
                }
            }
            "leave" => {
                self.leaving = false;
                match state(r) {
                    Ok(s) => self.status = Some(s),
                    Err(e) => self.leave_why = Some(why(&e)),
                }
            }
            "join" => {
                let Some(ssid) = self.joining.take() else { return };
                match state(r) {
                    Ok(s) => {
                        self.status = Some(s);
                        fx.unsheet = self.open_form(&ssid).is_some();
                        self.form = None;
                        fx.say(format!("Connected to {ssid}"));
                        self.scan(fx);
                    }
                    Err(e) => {
                        let e = why(&e);
                        if let Some(f) = self.open_form(&ssid) {
                            let mut f = f.borrow_mut();
                            (f.busy, f.why) = (false, Some(e.clone()));
                        }
                        self.failed = Some((ssid, e));
                        // an older mothershipd leaves what it tried saved: ask what it knows now
                        self.next = None;
                    }
                }
            }
            "forget" => {
                let Some(ssid) = self.forgetting.take() else { return };
                match state(r) {
                    Ok(s) => {
                        self.status = Some(s);
                        self.failed.take_if(|f| f.0 == ssid);
                    }
                    Err(e) => self.forget_why = Some((ssid, why(&e))),
                }
            }
            "take" => {
                self.taking = false;
                match r {
                    Ok(_) => {
                        // the state is asked at once, and the networks when it says they are ours
                        self.next = None;
                        if let Some(s) = &mut self.status {
                            (s.owner, s.owner_name) = ("host".into(), String::new());
                        }
                        fx.say("Wi-Fi is back with mothershipOS");
                    }
                    Err(e) => self.take_why = Some(why(&e)),
                }
            }
            _ => {}
        }
    }
}

pub fn shots() -> Vec<Shot> {
    use crate::daemon::Daemon;
    use crate::sim::Sim;

    let lent = || {
        let mut sim = Sim::new("3");
        sim.request(Op::HandoverGive { vm: "pixelos".into(), items: vec!["internet".into()], when: None });
        sim
    };
    let shot = |name| Shot::new(name, Place::Wifi).end(5.0);
    let net = |n: &str| Act::Of("net", n.into());
    let up = |y: f32| Do::Swipe(vec2(200.0, 700.0), vec2(0.0, -y), 0.3);
    vec![
        shot("page-wifi"),
        shot("page-wifi-low").then(5.0, up(600.0)),
        shot("page-wifi-many").sim(Sim::new("many")),
        shot("page-wifi-password").then(5.0, Do::Tap(net("Rooftop"))).then(6.5, Do::Type("secret")),
        shot("page-wifi-wrong").then(5.0, Do::Tap(net("Rooftop")))
            .then(6.5, Do::Type("not this one")).then(8.5, Do::Key(Key::Enter)).end(15.0),
        shot("page-wifi-open").then(5.0, Do::Tap(net("Cafe Aurora"))),
        shot("page-wifi-connecting").then(5.0, Do::Tap(net("Cafe Aurora"))).then(6.5, Do::Tap(Act::Page("yes"))).end(7.5),
        shot("page-wifi-forget").then(5.0, up(600.0)).then(6.5, Do::Tap(Act::Of("forget", "Cabin".into()))),
        shot("page-wifi-lent").sim(lent()),
        shot("page-wifi-ask").then(5.0, Do::Tap(RADIO)),
        shot("page-wifi-off").then(5.0, Do::Tap(RADIO)).then(6.5, Do::Tap(Act::Page("yes"))).end(9.0),
        shot("page-wifi-offline").sim(Sim::new("offline")),
        shot("page-wifi-errors").sim(Sim::new("errors")).then(5.0, Do::Tap(RADIO)).then(6.5, Do::Tap(Act::Page("yes"))).end(9.0),
        shot("page-wifi-slow").sim(Sim::new("slow")),
        shot("page-wifi-down").sim(Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;
    use crate::sim::Sim;
    use crate::ui::tests::{NIO, Run, targets};
    use mship_liquid::scene::Next;

    fn net(n: &str) -> Act {
        Act::Of("net", n.into())
    }

    fn forget(n: &str) -> Act {
        Act::Of("forget", n.into())
    }

    /// The page with its first scan done.
    fn open(scene: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::Wifi);
        r.pass(3.0);
        r
    }

    fn scans(r: &Run) -> usize {
        r.asked_for(|o| *o == Op::WifiScan)
    }

    /// (network, how long the password is): the password itself is printed nowhere
    fn connects(r: &Run) -> Vec<(String, usize)> {
        r.sent().iter()
            .filter_map(|o| if let Op::WifiConnect { ssid, password } = o { Some((ssid.clone(), password.len())) } else { None })
            .collect()
    }

    #[test]
    fn the_connected_one_is_on_top_and_the_rest_by_signal() {
        let mut r = open("3");
        assert!(r.says("192.0.2.23") && r.says("5 GHz") && r.says("-55 dBm"), "{:?}", r.texts());
        assert!(!r.has(net("Home")), "it isn't offered again");
        let y = |r: &Run, n: &str| r.find(&net(n)).unwrap().rect.y;
        assert!(y(&r, "Cafe Aurora") < y(&r, "Office 5G") && y(&r, "Office 5G") < y(&r, "Rooftop"));
        assert_eq!(scans(&r), 1);
        targets(&r, "wifi");
        r.tap(SCAN);
        r.pass(3.0);
        assert_eq!(scans(&r), 2);
    }

    #[test]
    fn the_band_and_the_signal_are_said_as_they_are() {
        assert_eq!([2412.0, 5180.0, 5925.0, 5955.0].map(band), ["2.4 GHz", "5 GHz", "6 GHz", "6 GHz"]);
        let s = WifiStatus { state: "connected".into(), freq: Some(6115.0), ..Default::default() };
        assert_eq!(connected_line(&s), "connected, 6 GHz");
        assert_eq!([90, 75, 51, 50, 26, 25].map(|p| strength(p).1), ["excellent", "good", "good", "ok", "ok", "weak"]);
    }

    #[test]
    fn an_open_network_says_it_is_not_encrypted_and_asks_before_it_is_joined() {
        let mut r = open("3");
        assert!(r.says("not encrypted"));
        r.tap(net("Cafe Aurora"));
        r.pass(1.0);
        assert!(r.sheet() && r.says("what you send isn't") && connects(&r).is_empty(), "{:?}", r.texts());
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && connects(&r).is_empty());
        r.tap(net("Cafe Aurora"));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(0.5);
        assert!(r.says("connecting") && !r.sheet());
        assert_eq!(connects(&r), [("Cafe Aurora".to_string(), 0)]);
        assert!(!r.has(net("Library-Guest")), "one at a time");
        r.pass(6.0);
        assert!(!r.says("connecting") && r.says("192.0.2.172"), "{:?}", r.texts());
        assert_eq!(scans(&r), 2, "looked again");
    }

    #[test]
    fn a_saved_open_network_joins_at_once() {
        let mut r = open("3");
        r.tap(net("Cafe Aurora"));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(8.0);
        // left again, it is a saved one now
        r.tap(LEAVE);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(2.0);
        r.tap(net("Cafe Aurora"));
        assert!(!r.sheet());
        assert_eq!(connects(&r), vec![("Cafe Aurora".to_string(), 0); 2]);
    }

    #[test]
    fn a_saved_network_joins_without_a_question() {
        let mut r = open("3");
        r.tap(net("Office 5G"));
        assert!(!r.sheet());
        assert_eq!(connects(&r), [("Office 5G".to_string(), 0)]);
    }

    #[test]
    fn a_password_is_typed_on_a_sheet_which_stays_when_it_was_wrong() {
        let mut r = open("3");
        r.tap(net("Rooftop"));
        r.pass(1.0);
        assert!(r.sheet() && r.app.keyboard() == Some(Kind::Password) && r.says("WPA3"));
        // capitals: the keyboard's own keys are small ones
        r.write("GUESS12");
        assert!(!r.has(CONNECT), "seven letters");
        assert!(!r.texts().iter().any(|t| t == "G"), "dots only");
        r.key(Key::Enter);
        assert!(connects(&r).is_empty());
        r.write("3");
        r.tap(CONNECT);
        assert_eq!(connects(&r), [("Rooftop".to_string(), 8)]);
        r.pass(6.0);
        assert!(r.sheet() && r.says("Wrong password?"), "{:?}", r.texts());
        // nothing of it is left in the field
        assert!(!r.has(CONNECT) && !r.texts().iter().any(|t| t == "•"));
        r.write("password");
        r.key(Key::Enter);
        r.pass(6.0);
        assert!(!r.sheet() && r.says("192.0.2.155"), "{:?}", r.texts());
        assert!(r.app.keyboard().is_none());
    }

    #[test]
    fn the_eye_shows_what_was_typed() {
        let mut r = open("3");
        r.tap(net("Rooftop"));
        r.pass(1.0);
        r.write("QZX");
        assert_eq!(r.texts().iter().filter(|t| *t == "•").count(), 3);
        assert!(!r.texts().iter().any(|t| t == "Z"));
        r.tap(EYE);
        assert!(r.texts().iter().any(|t| t == "Z"));
        r.tap(CANCEL);
        r.pass(1.0);
        assert!(!r.sheet() && connects(&r).is_empty());
    }

    #[test]
    fn a_sheet_put_away_leaves_the_reason_in_the_list_and_asks_again() {
        let mut r = open("3");
        r.tap(net("Rooftop"));
        r.pass(1.0);
        r.write("wrongpass");
        r.key(Key::Enter);
        r.tap(CANCEL);
        r.pass(8.0);
        assert!(!r.sheet() && r.says("Wrong password"), "{:?}", r.texts());
        // NetworkManager kept it as saved: a tap asks for the password all the same
        r.tap(net("Rooftop"));
        r.pass(1.0);
        assert!(r.sheet() && connects(&r).len() == 1);
    }

    #[test]
    fn forgetting_asks_first() {
        let mut r = open("3");
        r.tap(forget("Cabin"));
        r.pass(1.0);
        assert!(r.sheet() && r.says("Forget Cabin?"));
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert_eq!(r.asked_for(|o| matches!(o, Op::WifiForget { .. })), 0);
        r.tap(forget("Cabin"));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.5);
        assert!(r.sent().contains(&Op::WifiForget { ssid: "Cabin".into() }));
        assert!(!r.sheet() && !r.has(forget("Cabin")) && r.has(forget("Home")));
    }

    #[test]
    fn the_switch_and_disconnect_send_their_requests() {
        let mut r = open("3");
        // SSH is open on this Wi-Fi: both ask first
        r.tap(LEAVE);
        r.pass(1.0);
        assert!(r.sheet() && r.says("Disconnect from Home?") && !r.sent().contains(&Op::WifiDisconnect), "{:?}", r.texts());
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && !r.sent().contains(&Op::WifiDisconnect));
        r.tap(RADIO);
        r.pass(1.0);
        assert!(r.says("Switch Wi-Fi off?") && !r.sent().contains(&Op::WifiRadio { on: false }));
        r.tap(Act::Page("no"));
        r.pass(1.0);
        r.tap(LEAVE);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert!(r.sent().contains(&Op::WifiDisconnect) && r.says("Not connected") && r.has(net("Home")), "{:?}", r.texts());
        r.tap(RADIO);
        r.pass(1.0);
        assert!(r.sent().contains(&Op::WifiRadio { on: false }) && r.says("Turn Wi-Fi on") && !r.has(SCAN) && !r.has(net("Home")));
        let before = scans(&r);
        r.tap(RADIO);
        r.pass(9.0);
        assert!(r.sent().contains(&Op::WifiRadio { on: true }));
        assert_eq!(scans(&r), before + 1);
        assert!(r.says("192.0.2.23"), "joined by itself, and the poll saw it: {:?}", r.texts());
    }

    #[test]
    fn lent_to_a_vm_it_says_who_and_takes_it_back() {
        let mut sim = Sim::new("3");
        sim.request(Op::HandoverGive { vm: "pixelos".into(), items: vec!["internet".into()], when: None });
        let mut r = Run::with(sim, NIO);
        r.go(Place::Wifi);
        r.pass(3.0);
        assert!(r.says("lent to PixelOS") && !r.has(RADIO) && !r.has(SCAN) && !r.has(LEAVE), "{:?}", r.texts());
        assert_eq!(scans(&r), 0);
        // saved ones can still be forgotten
        assert!(r.has(forget("Cabin")));
        targets(&r, "lent");
        r.tap(TAKE);
        r.pass(6.0);
        assert!(r.sent().contains(&Op::HandoverTake { items: vec!["internet".into()] }));
        assert!(!r.says("lent to") && r.has(RADIO), "{:?}", r.texts());
        assert_eq!(scans(&r), 1);
    }

    #[test]
    fn refusals_are_said_where_they_were_asked() {
        let mut r = open("errors");
        let reasons = |r: &mut Run| r.texts().iter().filter(|t| t.contains("allowed")).count();
        assert!(r.says("Couldn't look for networks") && reasons(&mut r) == 1, "{:?}", r.texts());
        r.tap(RADIO);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        // and now below the switch too, which is on again
        assert!(!r.says("turning") && reasons(&mut r) == 2 && r.app.toast.is_none(), "{:?}", r.texts());
        r.tap(forget("Cabin"));
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert!(r.has(forget("Cabin")) && r.app.toast.is_none());
    }

    #[test]
    fn errors_become_sentences() {
        assert_eq!(why("Connection activation failed: Secrets were required, but not provided."), "Wrong password?");
        assert_eq!(why("802-11-wireless-security.psk: property is invalid."), "Wrong password?");
        assert_eq!(why("Wrong password?"), "Wrong password?");
        assert_eq!(why("Hint: use 'journalctl -xe x' to get more details."), "That didn't work. The saved password may be old.");
        assert_eq!(why("Read-only file system (os error 30)"), "Read-only file system.");
    }

    #[test]
    fn it_is_asked_only_while_the_page_is_seen_and_rests_between() {
        let mut r = open("3");
        let polls = |r: &Run| r.asked_for(|o| *o == Op::WifiStatus);
        let before = polls(&r);
        r.pass(12.0);
        assert!((2..=4).contains(&(polls(&r) - before)), "{}", polls(&r) - before);
        let f = r.pass(1.0);
        assert!(matches!(f.next, Next::At(t) if t - r.now > 0.1), "{:?}", f.next);
        r.key(Key::Back);
        r.pass(2.0);
        let gone = polls(&r);
        r.pass(20.0);
        assert_eq!(polls(&r), gone);
    }

    #[test]
    fn answers_after_the_page_was_left_do_no_harm() {
        let mut r = Run::new("slow");
        r.pass(8.0);
        r.go(Place::Wifi);
        r.key(Key::Back);
        r.pass(10.0);
        assert!(r.place().is_none());
    }

    #[test]
    fn sixty_networks_and_none_at_all() {
        let mut r = open("many");
        // the weakest are far below the screen, and are reached all the same
        let last = (13..=60).map(|i| net(&format!("Flat {i:02} network"))).filter(|a| r.has(a.clone())).last().unwrap();
        r.tap(last);
        assert!(r.sheet() || !connects(&r).is_empty());
        let mut r = open("offline");
        assert!(r.says("No network found") && r.says("Not connected"), "{:?}", r.texts());
    }

    #[test]
    fn without_mothershipd_nothing_is_asked() {
        let mut r = Run::new("down");
        r.go(Place::Wifi);
        r.pass(10.0);
        assert!(r.says("doesn't answer"));
        assert_eq!(r.asked_for(|o| matches!(o, Op::WifiStatus | Op::WifiScan)), 0);
    }
}
