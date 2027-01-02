//! Who gets which display when. Nothing here knows the kernel or a socket: [`Pipes`] is the one, the returned [`Out`]s the other,
//! and the time comes from the caller, so every order of deaths can be tested.
//!
//! For each display: whose turn it is (`front`, mothershipd's order; the panel is the home screen's unless a VM's), who has asked
//! for it (`wants`), and who has its lease (`loan`). [`Owner::settle`] brings the third in line with the first two, after
//! whatever happened.

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;

use serde::{Deserialize, Serialize};

use crate::UI;
use crate::proto::{Ask, Output, Say, State};

/// A connection's number.
pub type Conn = u64;

/// The displays, as the kernel has them.
pub trait Pipes {
    /// (connector, is something connected)
    fn outputs(&mut self) -> Vec<(String, bool)>;
    /// The connector, its CRTC and its plane, and nothing else.
    fn lease(&mut self, output: &str) -> Result<(u32, OwnedFd), String>;
    /// The lease is dead at once, whatever its holder does.
    fn revoke(&mut self, id: u32);
    /// Is there still such a lease?
    fn alive(&mut self, id: u32) -> bool;
    /// Lit, with black on it, or with what there is to read: nothing of the last borrower's is used any more.
    fn own(&mut self, output: &str, note: Option<&str>) -> Result<(), String>;
    /// Dark, and its pipe free.
    fn off(&mut self, output: &str) -> Result<(), String>;
    /// Dark, or lit with the picture it has.
    fn light(&mut self, output: &str, on: bool) -> Result<(), String>;
    fn lit(&mut self, output: &str) -> bool;
}

/// What is to be done outside.
#[derive(Debug)]
pub enum Out {
    Say(Conn, Say, Option<OwnedFd>),
    /// its process hangs
    Kill(Conn),
    /// the panel, with its backlight, by an [`Ask::Power`]
    Dark(String),
    /// the note came onto the panel: its backlight, should it be dark (the boot's fade in waits for a home screen)
    Light,
}

/// Who is at the other end of a connection.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Peer {
    pub root: bool,
    /// it is the program mship-home
    pub home: bool,
}

/// a VM whose turn it is but whose presenter is gone, or a borrower after the owner's restart: so long it may take to come (s)
pub const COME: f64 = 5.0;
/// the home screen has to show something so long after its turn began (s), the first time after the phone started or was
/// updated: its shaders are compiled, from a cold disk
pub const SHOW: f64 = 10.0;
pub const FIRST: f64 = 40.0;
/// so often in a row the home screen may fail to show anything; then there is a note in its place
pub const FAILS: u32 = 3;
/// the home screen may take so long to come before the note says what to do (s)
pub const ABSENT: f64 = 60.0;
/// the note goes dark after (s): there is no home screen whose timeout would do it
pub const READ: f64 = 180.0;
/// a lease or a mode the kernel refused is tried again
const AGAIN: f64 = 1.0;

/// What the panel says when there is no home screen.
pub const NOTE: &str = "THE HOME SCREEN DOES NOT START\n\n\
    POWER KEY TWICE: TRY AGAIN\n\n\
    FROM A COMPUTER ON THE USB CABLE:\nTELNET OR SSH TO THE PHONE, THEN\nJOURNALCTL -U MSHIP-HOME\n\n\
    RUNNING VMS GO ON RUNNING";

/// A test machine without a GPU takes so many times longer for its shaders (MSHIP_SCREEN_SLOW).
fn slow() -> f64 {
    static N: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("MSHIP_SCREEN_SLOW").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Loan {
    who: String,
    id: u32,
    /// None: from before a restart, its holder hasn't come yet
    #[serde(skip)]
    conn: Option<Conn>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Display {
    panel: bool,
    #[serde(skip)]
    connected: bool,
    front: Option<String>,
    loan: Option<Loan>,
    /// the host wants it lit
    on: bool,
    /// the home screen showed something here before
    known: bool,
    /// how often in a row it didn't
    fails: u32,
    /// the note is on it
    #[serde(skip)]
    note: bool,
    #[serde(skip)]
    shown: bool,
    /// since when it waits for something: who is to come, or to show
    #[serde(skip)]
    since: f64,
    /// nothing is tried before
    #[serde(skip)]
    again: Option<f64>,
}

#[derive(Debug)]
struct Want {
    conn: Conn,
    who: String,
    output: String,
}

pub struct Owner<P> {
    pub pipes: P,
    displays: BTreeMap<String, Display>,
    wants: Vec<Want>,
    followers: Vec<Conn>,
    /// who waits for a picture of the home screen
    shots: Vec<Conn>,
    inside: bool,
    told: Option<State>,
    out: Vec<Out>,
}

impl<P: Pipes> Owner<P> {
    /// `panel`: the built-in display's connector. `kept`: what [`Owner::save`] gave before a restart.
    pub fn new(pipes: P, panel: &str, kept: Option<&str>, now: f64) -> Self {
        let displays: BTreeMap<String, Display> = kept.and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
        let mut o = Self { pipes, displays, wants: vec![], followers: vec![], shots: vec![], inside: false, told: None, out: vec![] };
        o.displays.entry(panel.into()).or_insert_with(|| Display::new(true));
        for (n, d) in &mut o.displays {
            d.since = now;
            if let Some(l) = d.loan.take_if(|l| !o.pipes.alive(l.id)) {
                println!("{n}: {}'s lease ended meanwhile", l.who);
            }
        }
        o.plugged(now);
        // nobody's picture is left on them, and none comes before somebody asks
        for n in o.displays.iter().filter(|(_, d)| d.connected && d.on && d.front.is_some() && d.loan.is_none()).map(|(n, _)| n.clone()).collect::<Vec<_>>() {
            o.own(&n, false, now);
        }
        // what is remembered and what is so agree from the start (a VM that has a display switches it itself)
        for n in o.names() {
            let d = &o.displays[&n];
            if d.connected && d.loan.as_ref().is_none_or(|l| l.who == UI) && d.front.is_some() && o.pipes.lit(&n) != d.on
                && let Err(e) = o.pipes.light(&n, d.on)
            {
                println!("{n}: {e}");
            }
        }
        o
    }

    /// To be read by the next process.
    pub fn save(&self) -> String {
        serde_json::to_string(&self.displays).unwrap_or_default()
    }

    /// What was decided since the last call.
    pub fn take(&mut self) -> Vec<Out> {
        let now = self.state();
        if self.told.as_ref() != Some(&now) {
            for f in &self.followers {
                self.out.push(Out::Say(*f, Say::State(now.clone()), None));
            }
            self.told = Some(now);
        }
        std::mem::take(&mut self.out)
    }

    pub fn state(&mut self) -> State {
        let outputs = self.displays.iter().map(|(n, d)| Output {
            name: n.clone(),
            connected: d.connected,
            front: d.front.clone(),
            lent: d.loan.as_ref().map(|l| l.who.clone()),
            shown: d.shown && d.loan.is_some(),
            // (the home screen's: not for the moment in which a picture that was on its way lights it)
            on: d.connected && (d.on || d.loan.as_ref().is_some_and(|l| l.who != UI)) && self.pipes.lit(n),
        });
        State { outputs: outputs.collect(), inside: self.inside }
    }

    /// Connectors came, went, or got or lost their monitor.
    pub fn plugged(&mut self, now: f64) {
        let there: BTreeMap<String, bool> = self.pipes.outputs().into_iter().collect();
        for n in there.keys().filter(|n| !self.displays.contains_key(*n)).cloned().collect::<Vec<_>>() {
            self.displays.insert(n, Display::new(false));
        }
        for (n, d) in &mut self.displays {
            let on = there.get(n).copied().unwrap_or(false);
            if on != d.connected {
                println!("{n}: {}", if on { "connected" } else { "nothing is connected" });
                (d.connected, d.since, d.again) = (on, now, None);
            }
        }
        for n in self.names() {
            self.settle(&n, now);
        }
    }

    fn names(&self) -> Vec<String> {
        self.displays.keys().cloned().collect()
    }

    /// A message. `fd`: what came with it.
    pub fn hear(&mut self, c: Conn, ask: Ask, fd: Option<OwnedFd>, peer: Peer, now: f64) {
        match ask {
            // the home screen's turn comes by itself, so its name is the home screen's alone
            Ask::Want { who, output, .. } if (who == UI) != peer.home => {
                println!("{output}: {who} isn't who asks for it");
                if !self.displays.get(&output).and_then(|d| d.loan.as_ref()).is_some_and(|l| l.conn == Some(c)) {
                    self.tell_gone(c, &output);
                }
            }
            Ask::Want { who, output, have } => self.want(c, who, output, have, now),
            Ask::Leave { output } => {
                self.leave(c, Some(&output), now);
                self.tell_gone(c, &output); // now what it has on the display can go
            }
            Ask::Shown { output } => {
                if let Some(d) = self.displays.get_mut(&output)
                    && let Some(l) = d.loan.as_ref().filter(|l| l.conn == Some(c))
                {
                    if l.who == UI && !d.on {
                        // it was on its way when the panel was switched off, and lit it
                        if let Err(e) = self.pipes.light(&output, false) {
                            println!("{output}: {e}");
                        }
                        return;
                    }
                    d.shown = true;
                    if l.who == UI {
                        (d.known, d.fails) = (true, 0);
                    }
                }
            }
            Ask::Inside { on } => {
                if self.ui() == Some(c) {
                    self.inside = on;
                }
            }
            // (the home screen may switch its panel off: its timeout, while mothershipd is away)
            Ask::Front { .. } | Ask::Power { .. } if !peer.root && !(peer.home && matches!(ask, Ask::Power { on: false, .. })) => self.done(c, Err("only root may do that".into())),
            Ask::Front { output, who } => {
                let r = self.front(&output, who, now);
                self.done(c, r);
            }
            Ask::Power { output, on } => {
                let r = self.power(&output, on, now);
                self.done(c, r);
            }
            Ask::Shot => match self.ui() {
                Some(ui) => {
                    self.shots.push(c);
                    self.out.push(Out::Say(ui, Say::Shot, None));
                }
                None => self.out.push(Out::Say(c, Say::Picture { error: Some("the home screen isn't on the display".into()) }, None)),
            },
            Ask::Picture { error } => {
                if self.ui() == Some(c) && !self.shots.is_empty() {
                    let to = self.shots.remove(0);
                    self.out.push(Out::Say(to, Say::Picture { error }, fd));
                }
            }
            Ask::Status | Ask::Follow => {
                if ask == Ask::Follow {
                    self.followers.push(c);
                }
                let s = self.state();
                self.out.push(Out::Say(c, Say::State(s), None));
            }
        }
    }

    /// The connection ended: its process did, or wants to start anew.
    pub fn gone(&mut self, c: Conn, now: f64) {
        self.followers.retain(|f| *f != c);
        self.shots.retain(|f| *f != c);
        self.leave(c, None, now);
    }

    /// When [`Owner::tick`] has something to do.
    pub fn due(&self) -> Option<f64> {
        self.displays.values().filter_map(|d| [d.again, d.waits()].into_iter().flatten().reduce(f64::min)).reduce(f64::min)
    }

    pub fn tick(&mut self, now: f64) {
        for n in self.names() {
            let Some(d) = self.displays.get_mut(&n) else { continue };
            let again = d.again.take_if(|t| *t <= now).is_some();
            let front = d.front.clone().unwrap_or_default();
            if d.waits().is_some_and(|t| t <= now) {
                let waited = now - std::mem::replace(&mut d.since, now);
                match &d.loan {
                    Some(Loan { conn: Some(c), .. }) => {
                        println!("{n}: {front} has shown nothing for {waited:.0} s: it is ended");
                        let c = *c;
                        self.out.push(Out::Kill(c));
                        // its connection may take a while to close: it gets nothing more
                        self.wants.retain(|w| w.conn != c);
                        self.end(&n, now);
                    }
                    Some(l) => {
                        println!("{n}: {} didn't come back for its lease", l.who);
                        self.end(&n, now);
                    }
                    None if front == UI && d.note => {
                        println!("{n}: the note was there for {waited:.0} s: off");
                        self.out.push(Out::Dark(n.clone()));
                    }
                    None if front == UI => {
                        println!("{n}: no home screen for {waited:.0} s");
                        self.own(&n, true, now);
                    }
                    None => {
                        println!("{n}: {front} doesn't come: back to the home screen");
                        d.front = Some(UI.into());
                    }
                }
            } else if again && d.loan.is_none() && d.connected && d.on && d.front.is_some() {
                self.own(&n, false, now);
            }
            self.settle(&n, now);
        }
    }

    /// The home screen's connection, while it has a display.
    fn ui(&self) -> Option<Conn> {
        self.displays.values().filter_map(|d| d.loan.as_ref()).find(|l| l.who == UI).and_then(|l| l.conn)
    }

    fn done(&mut self, c: Conn, r: Result<(), String>) {
        self.out.push(Out::Say(c, Say::Done { error: r.err() }, None));
    }

    fn want(&mut self, c: Conn, who: String, output: String, have: Option<u32>, now: f64) {
        // the same name again: the one before hangs, or is on its way out
        let old: Vec<Conn> = self.wants.iter().filter(|w| w.who == who && w.output == output && w.conn != c).map(|w| w.conn).collect();
        for o in old {
            self.tell_gone(o, &output);
            self.leave(o, Some(&output), now);
        }
        self.wants.retain(|w| !(w.conn == c && w.output == output));
        let mut lost = have.is_some();
        if let Some(d) = self.displays.get_mut(&output)
            && let Some(l) = &mut d.loan
            && l.who == who
            && (l.conn == Some(c) || l.conn.is_none() && have == Some(l.id))
        {
            (l.conn, d.since, lost) = (Some(c), now, false);
            d.shown = true; // what it showed is still there
            self.out.push(Out::Say(c, Say::Kept { output: output.clone(), id: l.id, on: d.on }, None));
        }
        if lost {
            self.tell_gone(c, &output);
        }
        self.wants.push(Want { conn: c, who, output: output.clone() });
        self.settle(&output, now);
    }

    fn tell_gone(&mut self, c: Conn, output: &str) {
        self.out.push(Out::Say(c, Say::Gone { output: output.into() }, None));
    }

    /// What the connection wants and has of this display (None: of all) ends.
    fn leave(&mut self, c: Conn, output: Option<&str>, now: f64) {
        self.wants.retain(|w| !(w.conn == c && output.is_none_or(|o| w.output == o)));
        let had: Vec<String> = self.displays.iter()
            .filter(|(n, d)| output.is_none_or(|o| *n == o) && d.loan.as_ref().is_some_and(|l| l.conn == Some(c)))
            .map(|(n, _)| n.clone()).collect();
        for n in had {
            self.end(&n, now);
            self.settle(&n, now);
        }
    }

    fn front(&mut self, output: &str, who: Option<String>, now: f64) -> Result<(), String> {
        let d = self.displays.get_mut(output).ok_or_else(|| format!("there is no display {output}"))?;
        let who = who.or_else(|| d.panel.then(|| UI.into()));
        if d.front != who {
            println!("{output}: {}'s turn", who.as_deref().unwrap_or("nobody"));
            (d.front, d.since, d.again) = (who, now, None);
            if d.front.as_deref() != Some(UI) {
                d.on = true; // whether it is lit is the VM's own business from now on
            }
            if d.loan.is_none() {
                self.own(output, false, now); // it may have been off
            }
        }
        self.settle(output, now);
        Ok(())
    }

    /// Before [`Ask::Power`] off is heard: who has the display is told first, so that it draws nothing more.
    pub fn going_dark(&mut self, output: &str) {
        if let Some(c) = self.displays.get(output).and_then(|d| d.loan.as_ref()).filter(|l| l.who == UI).and_then(|l| l.conn) {
            self.out.push(Out::Say(c, Say::Power { output: output.into(), on: false }, None));
        }
    }

    fn power(&mut self, output: &str, on: bool, now: f64) -> Result<(), String> {
        let comes = self.wants.iter().any(|w| w.who == UI && w.output == output);
        let d = self.displays.get_mut(output).ok_or_else(|| format!("there is no display {output}"))?;
        // what the note says is still so, until a home screen comes
        let note = d.note && !comes;
        if let Some(l) = d.loan.as_ref().filter(|l| l.who != UI && (!on || d.on)) {
            return if on { Ok(()) } else { Err(format!("{} has the display", l.who)) };
        }
        if d.on != on {
            (d.on, d.since) = (on, now);
            d.shown = false;
            if on {
                (d.fails, d.note) = (0, false); // somebody is there: the home screen gets another chance
            }
        }
        let Some(l) = &d.loan else {
            if on {
                self.own(output, note, now);
                self.settle(output, now);
                return Ok(());
            }
            return self.pipes.light(output, false);
        };
        // off: told before it is done as well ([`Owner::going_dark`])
        let say = l.conn.map(|c| Out::Say(c, Say::Power { output: output.into(), on }, None));
        if !on {
            self.out.extend(say);
            return self.pipes.light(output, false);
        }
        let r = self.pipes.light(output, true);
        self.out.extend(say);
        r
    }

    /// The loan's end, from our side: its holder isn't told.
    fn end(&mut self, output: &str, now: f64) {
        let Some(d) = self.displays.get_mut(output) else { return };
        let Some(l) = d.loan.take() else { return };
        println!("{output}: back from {}", l.who);
        if l.who == UI {
            if d.on && !d.shown && d.front.as_deref() == Some(UI) {
                d.fails += 1;
            }
            self.inside = false;
            for s in std::mem::take(&mut self.shots) {
                self.out.push(Out::Say(s, Say::Picture { error: Some("the home screen ended".into()) }, None));
            }
        }
        (d.shown, d.since) = (false, now);
        self.pipes.revoke(l.id);
        self.own(output, false, now);
    }

    /// A display nobody has: black, the note, or off. `absent`: the home screen has been waited for long enough.
    fn own(&mut self, output: &str, absent: bool, now: f64) {
        let Some(d) = self.displays.get_mut(output) else { return };
        let note = d.front.as_deref() == Some(UI) && (d.fails >= FAILS || d.note || absent);
        let new = note && !std::mem::replace(&mut d.note, note);
        let r = match &d.front {
            Some(_) if d.connected && d.on => {
                if new {
                    self.out.push(Out::Light);
                }
                self.pipes.own(output, note.then_some(NOTE))
            }
            _ => self.pipes.off(output),
        };
        if let Err(e) = r {
            println!("{output}: {e}");
            d.again = Some(now + AGAIN);
        }
    }

    fn settle(&mut self, output: &str, now: f64) {
        let Some(d) = self.displays.get(output) else { return };
        if let Some(l) = d.loan.clone().filter(|l| !d.connected || d.front.as_ref() != Some(&l.who)) {
            if let Some(c) = l.conn {
                self.tell_gone(c, output);
            }
            self.end(output, now);
        }
        let Some(d) = self.displays.get_mut(output) else { return };
        if !d.connected || d.loan.is_some() || d.again.is_some() || d.fails >= FAILS && d.front.as_deref() == Some(UI) {
            return;
        }
        let Some(w) = self.wants.iter().find(|w| w.output == output && Some(&w.who) == d.front.as_ref()) else { return };
        match self.pipes.lease(output) {
            Ok((id, fd)) => {
                println!("{output}: lent to {} (lease {id})", w.who);
                d.loan = Some(Loan { who: w.who.clone(), id, conn: Some(w.conn) });
                (d.shown, d.since, d.note) = (false, now, false);
                self.out.push(Out::Say(w.conn, Say::Lease { output: output.into(), id, on: d.on }, Some(fd)));
            }
            Err(e) => {
                println!("{output}: {e}");
                d.again = Some(now + AGAIN);
            }
        }
    }
}

impl Display {
    fn new(panel: bool) -> Display {
        Display { panel, connected: false, front: panel.then(|| UI.into()), loan: None, on: true, known: false, fails: 0, note: false, shown: false, since: 0.0, again: None }
    }

    /// Until when it is waited for what has to come.
    fn waits(&self) -> Option<f64> {
        let ui = self.front.as_deref() == Some(UI);
        match &self.loan {
            _ if !self.connected => None,
            Some(l) if l.conn.is_none() => Some(self.since + COME),
            // only the home screen can be started again like that; a guest may take minutes to its first picture
            Some(_) => (ui && self.on && !self.shown).then_some(self.since + if self.known { SHOW } else { FIRST } * slow()),
            // systemd starts the home screen again, however long it takes; the note comes once
            None if ui && self.note => self.on.then_some(self.since + READ),
            None if ui => (self.on && self.fails < FAILS).then_some(self.since + ABSENT),
            None => self.panel.then_some(self.since + COME),
        }
    }
}

#[cfg(test)]
mod tests;
