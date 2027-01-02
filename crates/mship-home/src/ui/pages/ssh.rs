//! SSH: the server's switch and options, how to reach the phone, the password for `mship`, its keys, the phone's own
//! fingerprints. The password and a new key are typed on sheets that stay until it has worked.

use std::cell::RefCell;
use std::rc::Rc;

use mship_core::api::Op;
use mship_core::status::{SshStatus, SshSummary};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::Layer;
use serde_json::Value;

use super::wifi::{dead_button, listed, password, sentence, sheet_head};
use crate::input::{Input, Key};
use crate::ui::{Kind, Wish};
use crate::ui::cards::{GAP, Moves, Question, Row, Tail, busy, card, choice, entry, hair, heading, para, row, rows};
use crate::ui::field::Field;
use crate::ui::kit::{Act, Cx, Fx, Out, Tone, button};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// the account the page is about
const USER: &str = "mship";
/// as mothershipd has it
const SHORTEST: usize = 4;
const PASSWORD_MAX: usize = 128;
/// an RSA key of 8192 bits with a long comment still fits
const KEY_MAX: usize = 4096;

const ENABLED: Act = Act::Page("enabled");
/// agreed to, on the question
const OFF: Act = Act::Page("off");
const USB_AGREED: Act = Act::Page("usb-agreed");
const USB: Act = Act::Page("usb");
const ALL: Act = Act::Page("all");
const PASSWORD_AUTH: Act = Act::Page("password-auth");
const ROOT_LOGIN: Act = Act::Page("root-login");
const PASSWORD: Act = Act::Page("password");
const ADD_KEY: Act = Act::Page("add-key");
const AGAIN: Act = Act::Page("again");
// the sheets
const EYE: Act = Act::Page("eye");
const FIRST: Act = Act::Page("first");
const SECOND: Act = Act::Page("second");
const SUBMIT: Act = Act::Page("submit");
const CANCEL: Act = Act::Page("cancel");
/// from a sheet to the page: take what was typed and send it
const SET_PASSWORD: Act = Act::Page("set-password");
const SEND_KEY: Act = Act::Page("send-key");

#[derive(Default)]
pub struct Ssh {
    status: Option<SshStatus>,
    asking: bool,
    why: Option<String>,
    /// what the home screen's topic said last: another means the state is asked again
    host: Option<SshSummary>,
    /// a switch that was touched and isn't answered: (key, value)
    set: Option<(&'static str, &'static str)>,
    /// why one went back: (key, reason)
    refused: Option<(&'static str, String)>,
    /// what the sheets and this page share
    form: Option<Rc<RefCell<Form>>>,
    /// a password or a key is on its way
    sending: bool,
    /// why the last one didn't work, when its sheet is gone
    password_why: Option<String>,
    key_why: Option<String>,
    moves: Moves,
}

// ------------------------------------------------ the sheets

/// What a sheet holds and the page sends. Never printed: one of its fields takes passwords.
struct Form {
    first: Field,
    second: Field,
    /// the field typed into
    on_second: bool,
    busy: bool,
    why: Option<String>,
    closed: bool,
}

impl Form {
    fn shared(first: Field, second: Field) -> Rc<RefCell<Form>> {
        Rc::new(RefCell::new(Form { first, second, on_second: false, busy: false, why: None, closed: false }))
    }

    fn secret() -> Field {
        let mut f = Field::new("", PASSWORD_MAX);
        f.masked = true;
        f
    }

    /// What is wrong with the two passwords; "" when nothing is.
    fn mismatch(&self) -> &'static str {
        let (a, b) = (self.first.text(), self.second.text());
        match () {
            _ if a.chars().count() < SHORTEST => "At least 4 letters.",
            _ if b.is_empty() => "Type it once more.",
            _ if a != b => "The two aren't the same yet.",
            _ => "",
        }
    }

    /// Nothing typed stays.
    fn wipe(&mut self) {
        for f in [&mut self.first, &mut self.second] {
            let masked = f.masked;
            *f = Field::new("", PASSWORD_MAX);
            f.masked = masked;
        }
        self.on_second = false;
    }
}

/// The keyboard. `secret`: for a password; else a key, which must not get a capital by itself.
fn keyboard(fx: &mut Fx, on: bool, secret: bool) {
    fx.wish(Wish::Keyboard(on.then_some(if secret { Kind::Password } else { Kind::Url })));
}

/// Cancel and the verb, dead while it can't be done.
#[allow(clippy::too_many_arguments)]
fn buttons(cx: &Cx, out: &mut Out, at: Rect, verb: &str, working: &str, can: bool, at_work: bool) -> f32 {
    let w = (at.w - 12.0) / 2.0;
    button(cx, out, rect(at.x, at.y, w, 56.0), "", "Cancel", Tone::Plain, CANCEL);
    let right = rect(at.x + w + 12.0, at.y, w, 56.0);
    if at_work {
        dead_button(cx, out, right, working, &SUBMIT);
        busy(cx, out, vec2(right.right() - 22.0, right.center().y));
    } else if can {
        button(cx, out, right, "", verb, Tone::Main, SUBMIT);
    } else {
        dead_button(cx, out, right, verb, &SUBMIT);
    }
    56.0
}

struct Password {
    form: Rc<RefCell<Form>>,
    asked_keyboard: bool,
}

impl Password {
    fn go(&self, fx: &mut Fx) {
        let mut f = self.form.borrow_mut();
        if !f.busy && f.mismatch().is_empty() {
            (f.busy, f.why) = (true, None);
            fx.down(SET_PASSWORD);
        }
    }
}

impl Page for Password {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let f = self.form.borrow();
        let mut y = at.y + 4.0;
        y += sheet_head(cx, out, rect(at.x, y, at.w, 0.0), "Password for mship", "For logging in over SSH.") + 12.0;
        let first = !f.busy && !f.on_second;
        y += password(cx, out, rect(at.x, y, at.w, 0.0), &f.first, "ssh-password", "new password", first, FIRST, EYE) + 8.0;
        let second = !f.busy && f.on_second;
        y += entry(cx, out, rect(at.x, y, at.w - 60.0, 0.0), "", &f.second, "ssh-again", "once more", second, SECOND) + 8.0;
        out.secret |= !f.second.masked && !f.second.text().is_empty();
        let (note, color) = match &f.why {
            Some(e) => (e.as_str(), t.text.error),
            None if f.busy => ("", t.text.dim),
            None => (f.mismatch(), t.text.dim),
        };
        y += para(cx, out, rect(at.x + 8.0, y, at.w - 16.0, 0.0), "password-note", note, color, 4) + 12.0;
        y += buttons(cx, out, rect(at.x, y, at.w, 0.0), "Set", "Setting", f.mismatch().is_empty(), f.busy);
        y + 4.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == EYE {
            let mut f = self.form.borrow_mut();
            let show = f.first.masked;
            (f.first.masked, f.second.masked) = (!show, !show);
        } else if *a == FIRST || *a == SECOND {
            self.form.borrow_mut().on_second = *a == SECOND;
            keyboard(fx, true, true);
        } else if *a == SUBMIT {
            self.go(fx);
        } else if *a == CANCEL {
            fx.close = true;
        }
    }

    fn typed(&mut self, _cx: &Cx, i: &Input, fx: &mut Fx) -> bool {
        if *i == Input::Key(Key::Enter) {
            let on_second = self.form.borrow().on_second;
            if on_second {
                self.go(fx);
            } else {
                self.form.borrow_mut().on_second = true;
            }
            return true;
        }
        let mut f = self.form.borrow_mut();
        if f.busy {
            return false;
        }
        let used = if f.on_second { f.second.input(i) } else { f.first.input(i) };
        if used {
            f.why = None;
        }
        used
    }

    fn tick(&mut self, _cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !std::mem::replace(&mut self.asked_keyboard, true) {
            keyboard(fx, true, true);
        }
        None
    }

    fn closed(&mut self, fx: &mut Fx) {
        let mut f = self.form.borrow_mut();
        f.wipe();
        f.closed = true;
        keyboard(fx, false, true);
    }
}

/// (type, comment) of a line that looks like a public key.
fn key_parts(line: &str) -> Option<(&str, String)> {
    let mut words = line.split_whitespace();
    let (kind, data) = (words.next()?, words.next()?);
    let known = ["ssh-ed25519", "ssh-rsa", "ssh-dss"].contains(&kind) || kind.starts_with("ecdsa-sha2-") || kind.starts_with("sk-");
    (known && data.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))).then(|| (kind, words.collect::<Vec<_>>().join(" ")))
}

struct AddKey {
    form: Rc<RefCell<Form>>,
    asked_keyboard: bool,
}

impl AddKey {
    fn go(&self, fx: &mut Fx) {
        let mut f = self.form.borrow_mut();
        if !f.busy && !f.first.text().trim().is_empty() {
            (f.busy, f.why) = (true, None);
            fx.down(SEND_KEY);
        }
    }
}

impl Page for AddKey {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let f = self.form.borrow();
        let mut y = at.y + 4.0;
        let sub = "The public one, from a .pub file on your computer. It begins with ssh-ed25519 or ssh-rsa.";
        y += sheet_head(cx, out, rect(at.x, y, at.w, 0.0), "Add a key", sub) + 12.0;
        y += entry(cx, out, rect(at.x, y, at.w, 0.0), "key", &f.first, "ssh-key", "ssh-ed25519 AAAA…", !f.busy, FIRST) + 8.0;
        let text = f.first.text();
        // the line shows only its end: say what is in it
        let (note, color) = match (&f.why, key_parts(text.trim())) {
            (Some(e), _) => (e.clone(), t.text.error),
            (None, Some((kind, comment))) if !comment.is_empty() => (format!("{kind}, {comment}"), t.text.normal),
            (None, Some((kind, _))) => (kind.into(), t.text.normal),
            (None, None) if text.trim().is_empty() => (String::new(), t.text.dim),
            (None, None) => ("This doesn't look like a public key yet.".into(), t.text.dim),
        };
        y += para(cx, out, rect(at.x + 8.0, y, at.w - 16.0, 0.0), "key-note", &note, color, 4) + 12.0;
        y += buttons(cx, out, rect(at.x, y, at.w, 0.0), "Add", "Adding", !text.trim().is_empty(), f.busy);
        y + 4.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == FIRST {
            keyboard(fx, true, false);
        } else if *a == SUBMIT {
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
        let used = !f.busy && f.first.input(i);
        if used {
            f.why = None;
        }
        used
    }

    fn tick(&mut self, _cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !std::mem::replace(&mut self.asked_keyboard, true) {
            keyboard(fx, true, false);
        }
        None
    }

    fn closed(&mut self, fx: &mut Fx) {
        self.form.borrow_mut().closed = true;
        keyboard(fx, false, false);
    }
}

// ------------------------------------------------ the page

impl Ssh {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Ssh {
        Ssh::default()
    }

    fn ask(&mut self, fx: &mut Fx) {
        if !self.asking {
            (self.asking, self.why) = (true, None);
            fx.ask(Op::SshStatus, "status");
        }
    }

    /// A switch was touched.
    fn change(&mut self, key: &'static str, value: &'static str, fx: &mut Fx) {
        if self.set.is_none() {
            (self.set, self.refused) = (Some((key, value)), None);
            fx.ask(Op::SshSet { key: key.into(), value: value.into() }, "set");
        }
    }

    /// What is on, with what was just asked for.
    fn shown(&self, key: &'static str, is: bool) -> bool {
        match self.set {
            Some((k, v)) if k == key => v == "on",
            _ => is,
        }
    }

    fn reason(&self, key: &str) -> Option<&str> {
        self.refused.as_ref().filter(|r| r.0 == key).map(|r| r.1.as_str())
    }

    fn server(&mut self, cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        let on = self.shown("enabled", s.conf.enabled);
        let k = self.moves.flag(cx, out, "enabled", on);
        let sub = match (self.set, self.reason("enabled")) {
            (Some(("enabled", v)), _) => if v == "on" { "turning on…" } else { "turning off…" },
            (_, Some(e)) => e,
            _ if s.conf.enabled && !s.active => "on, but not running",
            _ => "OpenSSH, port 22",
        };
        let sw = Row {
            symbol: "server",
            title: "SSH server",
            sub,
            tail: Tail::Switch(k),
            act: self.set.is_none().then_some(&ENABLED),
            sub_lines: 3,
            ..Row::default()
        };
        rows(cx, out, at, "", &[("enabled", sw)])
    }

    /// Open to the network with a password.
    fn warning(cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        if !(s.conf.enabled && s.conf.listen == "all" && s.conf.password_auth) {
            return 0.0;
        }
        let t = cx.theme;
        card(cx, out, at, |out, at| {
            out.symbol("warning", rect(at.x + 2.0, at.y + 14.0, 22.0, 22.0), t.text.warn, 1.0);
            let text = "Anyone on the same Wi-Fi can try passwords on this phone. Safer: add a key and turn password login off.";
            let h = para(cx, out, rect(at.x + 38.0, at.y + 12.0, at.w - 38.0, 0.0), "warning", text, t.text.warn, 6);
            h + 24.0
        }) + GAP
    }

    fn connect(cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        let t = cx.theme;
        let head = heading(cx, out, at, "How to connect");
        let note = |out: &mut Out, text: &str| {
            let h = para(cx, out, rect(at.x + 6.0, at.y + head, at.w - 12.0, 0.0), "no-address", text, t.text.dim, 3);
            head + h + GAP
        };
        if !s.conf.enabled {
            return note(out, "The server is off.");
        }
        if s.addresses.is_empty() {
            return note(out, "No address yet.");
        }
        let lines: Vec<(String, String, &str)> = s
            .addresses
            .iter()
            .map(|a| {
                let (ip, how) = a.split_once(" (").map_or((a.as_str(), ""), |(ip, how)| (ip, how.trim_end_matches(')')));
                let sub = if how.is_empty() { String::new() } else { format!("over {how}") };
                (format!("ssh {USER}@{ip}"), sub, if how == "USB" { "usb" } else { "wifi-4" })
            })
            .collect();
        let rs: Vec<(&str, Row)> =
            lines.iter().map(|(title, sub, symbol)| (title.as_str(), Row { symbol, title, sub, ..Row::default() })).collect();
        // the heading is drawn above, for the notes have it too
        rows(cx, out, rect(at.x, at.y + head, at.w, 0.0), "", &rs) + head
    }

    fn reach(&mut self, cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        let t = cx.theme;
        let mut y = at.y + heading(cx, out, at, "Reachable from");
        let listen = match self.set {
            Some(("listen", v)) => v,
            _ => s.conf.listen.as_str(),
        };
        let chosen = self.moves.to(cx, out, "listen", if listen == "usb" { 0.0 } else { 1.0 });
        let on = s.conf.enabled;
        let hits = out.hits.len();
        if !on {
            out.push(Layer { opacity: 0.45, ..Layer::default() });
        }
        choice(cx, out, rect(at.x, y, at.w, 52.0), &[("USB only", USB), ("USB and Wi-Fi", ALL)], chosen);
        if !on {
            out.pop();
            out.hits.truncate(hits);
        }
        y += 52.0 + 8.0;
        let (note, color) = match (self.set, self.reason("listen")) {
            (Some(("listen", _)), _) => ("changing…", t.text.dim),
            (_, Some(e)) => (e, t.text.error),
            _ => ("", t.text.dim),
        };
        if !note.is_empty() {
            y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "listen-why", note, color, 4);
        }
        y + GAP - 6.0 - at.y
    }

    fn login(&mut self, cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        let on = s.conf.enabled;
        let password = self.shown("password-auth", s.conf.password_auth);
        let root = self.shown("root-login", s.conf.root_login);
        let kp = self.moves.flag(cx, out, "password-auth", password);
        let kr = self.moves.flag(cx, out, "root-login", root);
        let free = self.set.is_none() && on;
        let sub = |key: &str, usual: &'static str| -> String {
            match (self.set, self.reason(key)) {
                (Some((k, _)), _) if k == key => "changing…".into(),
                (_, Some(e)) => e.into(),
                _ => usual.into(),
            }
        };
        let how = if password { "keys or a password" } else { "off: keys only" };
        let (a, b) = (sub("password-auth", how), sub("root-login", "with a key, never with a password"));
        let mine = self.password_why.as_deref().unwrap_or("");
        let switch = Row { sub_lines: 3, dead: !on, ..Row::default() };
        let mut h = rows(cx, out, at, "Login", &[
            ("password-auth", Row { symbol: "lock", title: "Password login", sub: &a,
                tail: Tail::Switch(kp), act: free.then_some(&PASSWORD_AUTH), ..switch }),
            ("root-login", Row { symbol: "user", title: "Root login", sub: &b,
                tail: Tail::Switch(kr), act: free.then_some(&ROOT_LOGIN), ..switch }),
            ("password", Row { symbol: "key", title: "Password for mship", sub: mine,
                tail: Tail::Go, act: Some(&PASSWORD), sub_lines: 3, ..Row::default() }),
        ]);
        if !on {
            let t = cx.theme;
            let y = at.y + h - GAP + 6.0;
            let off = "These switches work while the server is on.";
            h += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "login-off", off, t.text.dim, 3) + 6.0;
        }
        h
    }

    fn keys(&self, cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        let keys = s.keys.get(USER).map_or(&[][..], Vec::as_slice);
        let head = heading(cx, out, at, "Keys that may log in");
        head + card(cx, out, rect(at.x, at.y + head, at.w, 0.0), |out, at| {
            let mut y = at.y;
            for (i, name) in keys.iter().enumerate() {
                let r = Row { symbol: "key", title: name, calm: true, ..Row::default() };
                y += listed(cx, out, Rect { y, ..at }, &format!("key/{i}"), &r);
                hair(cx, out, rect(at.x + 38.0, y, at.w - 38.0, 0.0));
            }
            let sub = match &self.key_why {
                Some(e) => e,
                None if keys.is_empty() => "none yet",
                None => "",
            };
            let add = Row { symbol: "plus", title: "Add a key", sub, tail: Tail::Go, act: Some(&ADD_KEY), sub_lines: 3, ..Row::default() };
            y += row(cx, out, Rect { y, ..at }, "add-key", &add);
            y - at.y
        }) + GAP
    }

    fn fingerprints(cx: &Cx, out: &mut Out, at: Rect, s: &SshStatus) -> f32 {
        if s.hostkeys.is_empty() {
            return 0.0;
        }
        let rs: Vec<(&str, Row)> = s
            .hostkeys
            .iter()
            .map(|k| {
                let (kind, print) = k.split_once(' ').unwrap_or(("", k));
                (k.as_str(), Row { title: kind, sub: print, calm: true, sub_lines: 3, ..Row::default() })
            })
            .collect();
        let h = rows(cx, out, at, "This phone's fingerprints", &rs);
        let text = "ssh shows one when you connect for the first time: it should be one of these.";
        h + para(cx, out, rect(at.x + 6.0, at.y + h - GAP + 6.0, at.w - 12.0, 0.0), "compare", text, cx.theme.text.dim, 3) + 6.0
    }

    fn open_form(&self) -> Option<&Rc<RefCell<Form>>> {
        self.form.as_ref().filter(|f| !f.borrow().closed)
    }

    /// An answer about what a sheet sent: close it, or say why on it.
    fn sent(&mut self, r: &Result<Value, String>, done: &str, fx: &mut Fx) -> Option<String> {
        self.sending = false;
        match r {
            Ok(_) => {
                fx.unsheet = self.open_form().is_some();
                self.form = None;
                fx.say(done);
                None
            }
            Err(e) => {
                let e = if e.contains("OpenSSH public key") { "That isn't an OpenSSH public key.".into() } else { sentence(e) };
                if let Some(f) = self.open_form() {
                    let mut f = f.borrow_mut();
                    (f.busy, f.why) = (false, Some(e.clone()));
                }
                Some(e)
            }
        }
    }
}

impl Page for Ssh {
    fn title(&self, _cx: &Cx) -> String {
        "SSH".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let top = at.y;
        let mut at = at;
        let note = |x: Rect| rect(x.x + 6.0, x.y, x.w - 12.0, 0.0);
        if !cx.model.connected {
            let text = match self.status {
                Some(_) => "mothershipOS's service doesn't answer: what you see may be old, and nothing can be changed now.",
                None => "mothershipOS's service doesn't answer.",
            };
            at.y += para(cx, out, note(at), "down", text, t.text.warn, 4) + GAP;
        }
        if let Some(e) = &self.why {
            let text = format!("Couldn't read the state of SSH. {e}");
            at.y += para(cx, out, note(at), "why", &text, t.text.error, 5) + 8.0;
            button(cx, out, rect(at.x, at.y, at.w, 48.0), "refresh", "Try again", Tone::Plain, AGAIN);
            at.y += 48.0 + GAP;
        }
        // a copy: drawing changes what moves
        let Some(s) = self.status.clone() else {
            if self.asking {
                at.y += para(cx, out, note(at), "looking", "Looking…", t.text.dim, 1);
                busy(cx, out, vec2(at.x + 100.0, at.y - 8.0));
            }
            return at.y - top;
        };
        at.y += self.server(cx, out, at, &s);
        at.y += Self::warning(cx, out, at, &s);
        at.y += Self::connect(cx, out, at, &s);
        at.y += self.reach(cx, out, at, &s);
        at.y += self.login(cx, out, at, &s);
        at.y += self.keys(cx, out, at, &s);
        at.y += Self::fingerprints(cx, out, at, &s);
        at.y - top
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        if *a == AGAIN {
            self.why = None;
            self.ask(fx);
            return;
        }
        if *a == SET_PASSWORD || *a == SEND_KEY {
            // from a sheet: what was typed goes into the request, and a password stays nowhere
            let Some(form) = self.form.clone() else { return };
            let mut f = form.borrow_mut();
            (self.sending, self.password_why, self.key_why) = (true, None, None);
            if *a == SET_PASSWORD {
                let password = f.first.text();
                f.wipe();
                fx.ask(Op::SshPasswd { user: USER.into(), password }, "password");
            } else {
                fx.ask(Op::SshAddKey { user: USER.into(), key: f.first.text().trim().into() }, "key");
            }
            return;
        }
        let Some(c) = self.status.as_ref().map(|s| s.conf.clone()) else { return };
        let flip = |on: bool| if on { "off" } else { "on" };
        if *a == ENABLED && c.enabled {
            // it may be the way this phone is being worked on
            if self.set.is_none() {
                fx.sheet(Question {
                    symbol: "server",
                    title: "Switch SSH off?".into(),
                    text: "Nobody can log in until it is on again, over Wi-Fi or over USB.".into(),
                    verb: "Switch off",
                    tone: Tone::Main,
                    act: OFF,
                });
            }
        } else if *a == ENABLED {
            self.change("enabled", "on", fx);
        } else if *a == OFF {
            self.change("enabled", "off", fx);
        } else if !c.enabled && (*a == USB || *a == ALL || *a == PASSWORD_AUTH || *a == ROOT_LOGIN) {
            // dead while the server is off
        } else if *a == USB && c.listen != "usb" {
            // whoever works on the phone over its Wi-Fi is cut off; without an address there nobody can
            if cx.model.host.as_ref().is_some_and(|h| h.wifi.ip.is_none()) {
                self.change("listen", "usb", fx);
            } else if self.set.is_none() {
                fx.sheet(Question {
                    symbol: "usb",
                    title: "Reachable over USB only?".into(),
                    text: "SSH over Wi-Fi stops. Whoever works that way is cut off until this is changed back.".into(),
                    verb: "USB only",
                    tone: Tone::Main,
                    act: USB_AGREED,
                });
            }
        } else if *a == USB_AGREED {
            self.change("listen", "usb", fx);
        } else if *a == ALL && c.listen != "all" {
            self.change("listen", "all", fx);
        } else if *a == PASSWORD_AUTH {
            self.change("password-auth", flip(c.password_auth), fx);
        } else if *a == ROOT_LOGIN {
            self.change("root-login", flip(c.root_login), fx);
        } else if *a == PASSWORD && !self.sending {
            let form = Form::shared(Form::secret(), Form::secret());
            (self.form, self.password_why) = (Some(form.clone()), None);
            fx.sheet(Password { form, asked_keyboard: false });
        } else if *a == ADD_KEY && !self.sending {
            let form = Form::shared(Field::new("", KEY_MAX), Field::new("", 0));
            (self.form, self.key_why) = (Some(form.clone()), None);
            fx.sheet(AddKey { form, asked_keyboard: false });
        }
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !cx.model.connected {
            // what was asked is lost with it; the next connection is asked anew
            (self.asking, self.set, self.sending, self.host) = (false, None, false, None);
            return None;
        }
        let host = cx.model.host.as_ref().map(|h| &h.ssh);
        // on opening, and when the home screen's topic says something changed
        if (self.status.is_none() && self.why.is_none()) || (host.is_some() && self.host.as_ref() != host) {
            if !self.asking {
                // the first word of the topic is no change
                if self.status.is_none() || self.host.is_some() {
                    self.ask(fx);
                }
                self.host = host.cloned();
            }
        }
        None
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        let state = |r: Result<Value, String>| {
            r.and_then(|v| serde_json::from_value::<SshStatus>(v).map_err(|_| "mothershipd's answer makes no sense".to_string()))
        };
        match name {
            "status" => {
                self.asking = false;
                match state(r) {
                    Ok(s) => self.status = Some(s),
                    Err(e) => self.why = Some(sentence(&e)),
                }
            }
            "set" => {
                let Some((key, _)) = self.set.take() else { return };
                match state(r) {
                    Ok(s) => self.status = Some(s),
                    Err(e) => {
                        self.refused = Some((key, format!("Not changed. {}", sentence(&e))));
                        // it may be half done: look
                        self.ask(fx);
                    }
                }
            }
            "password" => self.password_why = self.sent(&r, "Password set", fx),
            "key" => {
                self.key_why = self.sent(&r, "Key added", fx);
                if let Ok(s) = state(r) {
                    self.status = Some(s);
                }
            }
            _ => {}
        }
    }
}

pub fn shots() -> Vec<Shot> {
    use crate::sim::Sim;

    let shot = |name| Shot::new(name, Place::Ssh).end(4.0);
    let up = |y: f32| Do::Swipe(vec2(200.0, 700.0), vec2(0.0, -y), 0.3);
    vec![
        shot("page-ssh"),
        shot("page-ssh-low").then(4.0, up(380.0)),
        shot("page-ssh-bottom").then(4.0, up(900.0)).then(5.5, up(900.0)),
        shot("page-ssh-open").then(4.0, Do::Tap(PASSWORD_AUTH)),
        shot("page-ssh-ask").then(4.0, Do::Tap(ENABLED)),
        shot("page-ssh-off").then(4.0, Do::Tap(ENABLED)).then(5.5, Do::Tap(Act::Page("yes"))).end(8.0),
        shot("page-ssh-password").then(4.0, up(380.0)).then(5.5, Do::Tap(PASSWORD))
            .then(7.0, Do::Type("tree")).then(8.0, Do::Key(Key::Enter)).then(8.5, Do::Type("tre")),
        shot("page-ssh-key").then(4.0, up(900.0)).then(5.5, Do::Tap(ADD_KEY)).then(7.0, Do::Type("ssh-ed25519 AAAAExample laptop")),
        shot("page-ssh-key-refused").then(4.0, up(900.0))
            .then(5.5, Do::Tap(ADD_KEY)).then(7.0, Do::Type("my key")).then(8.5, Do::Key(Key::Enter)),
        shot("page-ssh-errors").sim(Sim::new("errors")).then(4.0, Do::Tap(ENABLED)).then(5.5, Do::Tap(Act::Page("yes"))).end(8.0),
        shot("page-ssh-slow").sim(Sim::new("slow")),
        shot("page-ssh-down").sim(Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::{Run, targets};
    use mship_liquid::scene::Next;

    const KEY_LINE: &str = "ssh-ed25519 AAAAExample tablet";

    fn open(scene: &str) -> Run {
        let mut r = Run::new(scene);
        r.go(Place::Ssh);
        r.pass(2.0);
        r
    }

    /// (key, value) of every `ssh.set`
    fn sets(r: &Run) -> Vec<(String, String)> {
        r.sent().iter().filter_map(|o| if let Op::SshSet { key, value } = o { Some((key.clone(), value.clone())) } else { None }).collect()
    }

    fn set(key: &str, value: &str) -> (String, String) {
        (key.into(), value.into())
    }

    /// how long each password sent was: they are printed nowhere
    fn passwords(r: &Run) -> Vec<(String, usize)> {
        r.sent().iter()
            .filter_map(|o| if let Op::SshPasswd { user, password } = o { Some((user.clone(), password.len())) } else { None })
            .collect()
    }

    #[test]
    fn it_says_how_to_connect_and_what_the_phone_is() {
        let mut r = open("3");
        for s in ["ssh mship@10.42.0.2", "over USB", "ssh mship@192.0.2.23", "over Wi-Fi",
            "user@laptop", "ED25519", "SHA256:ExampleHostKey2+"] {
            assert!(r.says(s), "{s}: {:?}", r.texts());
        }
        assert!(!r.says("Anyone on the same"));
        assert_eq!(r.asked_for(|o| *o == Op::SshStatus), 1);
        targets(&r, "ssh");
    }

    #[test]
    fn every_switch_sends_its_key_and_value() {
        let mut r = open("3");
        for a in [PASSWORD_AUTH, ROOT_LOGIN, USB] {
            r.tap(a.clone());
            r.pass(0.5);
            if a == USB {
                r.pass(0.5);
                r.tap(Act::Page("yes"));
                r.pass(0.5);
            }
        }
        assert_eq!(sets(&r), [set("password-auth", "on"), set("root-login", "off"), set("listen", "usb")]);
        assert!(!r.says("192.0.2.23"), "USB only: {:?}", r.texts());
        r.tap(ALL);
        r.pass(0.5);
        assert!(r.says("Anyone on the same"), "open to the network with a password");
        // switching it off asks first
        r.tap(ENABLED);
        r.pass(1.0);
        assert!(r.says("Switch SSH off?") && !sets(&r).iter().any(|s| s.0 == "enabled"), "{:?}", r.texts());
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && !sets(&r).iter().any(|s| s.0 == "enabled"));
        r.tap(ENABLED);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert_eq!(sets(&r)[3..], [set("listen", "all"), set("enabled", "off")]);
        assert!(r.says("The server is off.") && !r.says("Anyone on the same"));
        assert!(!r.has(USB) && !r.has(PASSWORD_AUTH) && !r.has(ROOT_LOGIN));
        assert!(r.has(PASSWORD) && r.has(ADD_KEY));
        r.tap(ENABLED);
        r.pass(1.0);
        assert_eq!(sets(&r).last(), Some(&set("enabled", "on")));
    }

    #[test]
    fn usb_only_asks_while_the_phone_has_a_wifi_address() {
        let mut r = open("3");
        r.tap(USB);
        r.pass(1.0);
        assert!(r.sheet() && r.says("SSH over Wi-Fi stops") && sets(&r).is_empty(), "{:?}", r.texts());
        r.tap(Act::Page("no"));
        r.pass(1.0);
        assert!(!r.sheet() && sets(&r).is_empty() && r.says("192.0.2.23"));
        r.tap(USB);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(1.0);
        assert_eq!(sets(&r), [set("listen", "usb")]);
        // without a Wi-Fi there is nobody to cut off
        let mut r = open("offline");
        r.tap(USB);
        r.pass(1.0);
        assert!(!r.sheet() && sets(&r) == [set("listen", "usb")], "{:?}", r.texts());
    }

    #[test]
    fn a_refused_switch_goes_back_and_says_why() {
        let mut r = open("errors");
        let was = r.texts();
        for (a, key) in [(ENABLED, "enabled"), (PASSWORD_AUTH, "password-auth"), (USB, "listen")] {
            r.tap(a.clone());
            r.pass(1.0);
            if a == ENABLED || a == USB {
                r.tap(Act::Page("yes"));
                r.pass(1.0);
            }
            assert!(sets(&r).iter().any(|s| s.0 == key));
            assert!(r.says("Not changed. Read-only") && r.app.toast.is_none() && !r.says("os error"), "{:?}", r.texts());
        }
        // still on, as before
        assert!(r.has(PASSWORD_AUTH) && !r.says("turning") && was.iter().any(|t| t.contains("ssh mship@")) && r.says("ssh mship@"));
    }

    #[test]
    fn the_password_is_typed_twice_and_kept_nowhere() {
        let mut r = open("3");
        r.tap(PASSWORD);
        r.pass(1.0);
        assert!(r.sheet() && r.app.keyboard() == Some(Kind::Password));
        // capitals: the keyboard's own keys are small ones
        r.write("ABC");
        assert!(!r.has(SUBMIT) && r.says("At least 4"));
        r.write("D");
        r.key(Key::Enter);
        r.write("ABCE");
        assert!(!r.has(SUBMIT) && r.says("aren't the same"));
        assert!(!r.texts().iter().any(|t| t == "A" || t == "B"), "dots only");
        r.key(Key::Enter);
        assert!(passwords(&r).is_empty());
        r.key(Key::Backspace);
        r.write("D");
        r.tap(SUBMIT);
        r.pass(1.0);
        assert_eq!(passwords(&r), [("mship".to_string(), 4)]);
        assert!(!r.sheet() && r.says("Password set") && r.app.keyboard().is_none());
    }

    #[test]
    fn a_refused_password_stays_on_its_sheet_emptied() {
        let mut r = open("errors");
        r.tap(PASSWORD);
        r.pass(1.0);
        r.write("abcd");
        r.key(Key::Enter);
        r.write("abcd");
        r.key(Key::Enter);
        r.pass(1.0);
        assert!(r.sheet() && r.says("Password too short.") && !r.has(SUBMIT), "{:?}", r.texts());
        assert!(!r.texts().iter().any(|t| t == "•") && r.app.toast.is_none());
    }

    #[test]
    fn a_pasted_key_is_added_and_a_wrong_one_is_refused_in_place() {
        let mut r = open("3");
        r.tap(ADD_KEY);
        r.pass(1.0);
        r.write("my key");
        assert!(r.says("doesn't look like"));
        r.key(Key::Enter);
        r.pass(1.0);
        assert!(r.sheet() && r.says("That isn't an OpenSSH public key."), "{:?}", r.texts());
        for _ in 0..6 {
            r.key(Key::Backspace);
        }
        r.write(&format!("  {KEY_LINE}\n"));
        assert!(r.says("ssh-ed25519, tablet"));
        r.tap(SUBMIT);
        r.pass(1.0);
        assert!(r.sent().contains(&Op::SshAddKey { user: "mship".into(), key: KEY_LINE.into() }));
        assert!(!r.sheet() && r.says("Key added") && r.says("tablet"));
    }

    #[test]
    fn a_long_key_can_be_pasted() {
        let mut r = open("3");
        r.tap(ADD_KEY);
        r.pass(1.0);
        let long = format!("ssh-rsa {} me@desk", "A".repeat(700));
        r.write(&long);
        assert!(r.says("ssh-rsa, me@desk"));
        r.key(Key::Enter);
        r.pass(1.0);
        assert!(r.sent().contains(&Op::SshAddKey { user: "mship".into(), key: long }));
    }

    #[test]
    fn nothing_is_asked_again_while_nothing_changes() {
        let mut r = open("3");
        r.pass(30.0);
        assert_eq!(r.asked_for(|o| *o == Op::SshStatus), 1);
        let f = r.pass(1.0);
        assert!(matches!(f.next, Next::At(t) if t - r.now > 5.0), "{:?}", f.next);
    }

    #[test]
    fn late_answers_and_no_mothershipd() {
        let mut r = Run::new("slow");
        r.pass(8.0);
        r.go(Place::Ssh);
        assert!(r.says("Looking"));
        r.pass(4.0);
        r.tap(ENABLED);
        r.pass(1.0);
        r.tap(Act::Page("yes"));
        r.pass(0.5);
        // and nothing more can be asked meanwhile
        assert!(r.says("turning off") && !r.has(ENABLED) && sets(&r).len() == 1);
        r.key(Key::Back);
        r.pass(8.0);
        assert!(r.place().is_none());

        let mut r = open("down");
        r.pass(10.0);
        assert!(r.says("doesn't answer"));
        assert_eq!(r.asked_for(|o| *o == Op::SshStatus), 0);
    }

    #[test]
    fn a_public_key_is_told_apart() {
        assert_eq!(key_parts("ssh-ed25519 AAAA+/= me@my laptop"), Some(("ssh-ed25519", "me@my laptop".into())));
        assert_eq!(key_parts("ecdsa-sha2-nistp256 AAAA"), Some(("ecdsa-sha2-nistp256", String::new())));
        assert!(key_parts("ssh-ed25519").is_none() && key_parts("hello world").is_none() && key_parts("ssh-rsa a*b").is_none());
    }
}
