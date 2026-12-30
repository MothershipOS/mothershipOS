//! The NFC controller a guest sees (docs/contracts/mship.nfc-1.md): NCI 2.0, always there, the same on every phone. It
//! answers the guest itself and runs the phone's chip behind it, only while the guest polls and holds the handle.
//!
//! An allowlist: a packet reaches the chip only if this file makes it or names it. No proprietary command, no NFCEE, no
//! HCI (the guest sees a network with nobody else in it, answered here), no listen mode, no configuration id above the poll parameters (an NXP chip keeps 0xA0xx in its EEPROM).
//!
//! No I/O here: packets, events and the time go in, [`Out`]s come out.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const CMD: u8 = 0x20;
const RSP: u8 = 0x40;
const NTF: u8 = 0x60;
const MORE: u8 = 0x10;
const CORE: u8 = 0;
const RF: u8 = 1;
const NFCEE: u8 = 2;
const PROPRIETARY: u8 = 15;

const OK: u8 = 0x00;
const REJECTED: u8 = 0x01;
const FAILED: u8 = 0x03;
const SYNTAX: u8 = 0x05;
const SEMANTIC: u8 = 0x06;
const INVALID_PARAM: u8 = 0x09;
const ACTIVATION_FAILED: u8 = 0xa1;

/// RF_DEACTIVATE types and the reason "RF link loss"
const TO_IDLE: u8 = 0;
const TO_DISCOVERY: u8 = 3;
const LINK_LOSS: u8 = 2;

/// CORE_RESET, configuration kept: the chip was just powered, there is nothing to throw away
pub const CORE_RESET: &[u8] = &[CMD, 0, 1, 0];
const CORE_INIT_1: &[u8] = &[CMD, 1, 0];
const CORE_INIT_2: &[u8] = &[CMD, 1, 2, 0, 0];

const CON_DISCOVERY_PARAM: u8 = 0x02;
const LF_T3T_MAX: u8 = 0x52;
/// from here on listen parameters, then proprietary ones
const POLL_PARAMS_END: u8 = 0x30;
/// poll A, B, F, V (active P2P and Kovio aren't)
const POLL_MODES: &[u8] = &[0x00, 0x01, 0x02, 0x06];

/// The HCI network of ETSI TS 102 622, on a connection that is there from the start (NCI 2.0). Android's stack waits for
/// it without end before NFC is on, so there is one: a host controller and the guest, no secure element, no SIM.
/// CORE_INIT's first feature byte
const HCI_FEATURE: u8 = 0x08;
const HCI_CONN: u8 = 1;
const HCI_ADMIN_PIPE: u8 = 1;
/// "this is the last piece of the message"
const HCI_LAST: u8 = 0x80;
const HCI_RESPONSE: u8 = 0x80;
const HCI_SESSION: u8 = 1;
const HCI_WHITELIST: u8 = 3;
const HCI_HOST_LIST: u8 = 4;
const HCI_OK: u8 = 0;
const HCI_NOT_SUPPORTED: u8 = 7;
const HCI_NO_PARAM: u8 = 5;
const HCI_NEW_SESSION: [u8; 8] = [0xff; 8];

/// how long the chip may take to answer (a guest's stack gives up after 2 s)
const ANSWER: Duration = Duration::from_millis(1000);
/// how long an ISO-DEP presence check may take
const PRESENCE: Duration = Duration::from_millis(500);
/// the chip keeps its power this long after its last use
const LINGER: Duration = Duration::from_secs(5);
const RETRY_MAX: u64 = 30;
/// guest packets waiting for an answer of the chip; a guest sends one command at a time
const QUEUE: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Guest(Vec<u8>),
    Chip(Vec<u8>),
    /// power the chip and say how it went ([`Nfcc::powered`])
    On,
    Off,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    #[default]
    Idle,
    Discovery,
    /// several tags found (or one asleep): the guest chooses
    Select,
    Active,
}

/// What the guest configured and where it is: kept over a restart of the service.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    config: BTreeMap<u8, Vec<u8>>,
    /// (protocol, mode, interface)
    map: Vec<(u8, u8, u8)>,
    /// (technology and mode, every n-th period)
    discover: Vec<(u8, u8)>,
    phase: Phase,
    /// the guest's name for its HCI pipes; None: it has made none
    #[serde(default)]
    hci_session: Option<[u8; 8]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chip {
    Off,
    /// powered, not initialized
    Starting,
    Ready,
    /// polling or with a tag, as the guest's phase says
    Running,
}

struct Pending {
    gid: u8,
    oid: u8,
    /// CORE_RESET of NCI 2.0: answered, its notification is awaited
    ntf: bool,
    /// the guest's command, if it is one
    guest: Option<Vec<u8>>,
    until: Instant,
}

pub struct Nfcc {
    pub guest: Guest,
    attached: bool,
    chip: Chip,
    pending: Option<Pending>,
    queue: VecDeque<Vec<u8>>,
    sent_config: BTreeMap<u8, Vec<u8>>,
    sent_map: Option<Vec<(u8, u8, u8)>>,
    /// proprietary protocol numbers of the tags found, by discovery id
    protocols: BTreeMap<u8, u8>,
    /// an ISO-DEP presence check the chip (NCI 1.0) doesn't have: an empty block is on its way
    presence: Option<Instant>,
    /// its credit isn't the guest's
    own_credit: bool,
    idle_since: Option<Instant>,
    retry_at: Option<Instant>,
    fails: u32,
    // ---- for `status`
    /// NCI version the chip speaks (0x10, 0x20), and what its maker says about it
    pub version: Option<(u8, Vec<u8>)>,
    pub error: String,
    pub tags: u64,
    pub refused: u64,
}

fn msg(mt: u8, gid: u8, oid: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![mt | gid, oid, payload.len() as u8];
    v.extend_from_slice(payload);
    v
}

/// Whole NCI packets from the front of `buf`; Err: this isn't NCI (data and commands are all a guest sends).
pub fn split(buf: &mut Vec<u8>) -> Result<Vec<Vec<u8>>, u8> {
    let mut out = vec![];
    while let Some(&b) = buf.first() {
        if b >> 5 > 1 {
            return Err(b);
        }
        let Some(&len) = buf.get(2) else { break };
        let n = 3 + len as usize;
        if buf.len() < n {
            break;
        }
        out.push(buf.drain(..n).collect());
    }
    Ok(out)
}

impl Nfcc {
    pub fn new(guest: Guest) -> Self {
        Self {
            guest, attached: false, chip: Chip::Off, pending: None, queue: VecDeque::new(), sent_config: BTreeMap::new(), sent_map: None,
            protocols: BTreeMap::new(), presence: None, own_credit: false, idle_since: None, retry_at: None, fails: 0, version: None,
            error: String::new(), tags: 0, refused: 0,
        }
    }

    // ------------------------------------------------ events
    pub fn attach(&mut self, now: Instant) -> Vec<Out> {
        self.attached = true;
        self.fails = 0;
        self.retry_at = None;
        self.error.clear();
        self.drive(vec![], now)
    }

    /// The chip is taken away: its field is off when this returns to the caller, whatever the guest does.
    pub fn detach(&mut self, now: Instant) -> Vec<Out> {
        self.attached = false;
        self.lose(vec![], now)
    }

    /// The guest is another one, or starts over: nothing of the old one stays.
    pub fn restarted(&mut self) -> Vec<Out> {
        let mut out = vec![];
        self.off(&mut out);
        self.queue.clear();
        self.guest = Guest::default();
        out
    }

    /// The service starts again under a running guest: a tag it had is gone.
    pub fn resume(&mut self, now: Instant) -> Vec<Out> {
        self.lose(vec![], now)
    }

    pub fn guest_says(&mut self, p: Vec<u8>, now: Instant) -> Vec<Out> {
        if self.queue.len() < QUEUE {
            self.queue.push_back(p);
        } else {
            self.refused += 1;
        }
        self.drive(vec![], now)
    }

    /// The answer to [`Out::On`].
    pub fn powered(&mut self, r: Result<(), String>, now: Instant) -> Vec<Out> {
        if self.chip != Chip::Starting {
            return vec![];
        }
        let mut out = vec![];
        match r {
            Ok(()) => self.send(&mut out, CORE_RESET.to_vec(), None, now),
            Err(e) => return self.fault(out, e, now),
        }
        out
    }

    /// The chip's file reported an error.
    pub fn chip_gone(&mut self, why: &str, now: Instant) -> Vec<Out> {
        self.fault(vec![], why.into(), now)
    }

    /// The phone slept, which turned the chip off: no fault, on again at once.
    pub fn chip_slept(&mut self, now: Instant) -> Vec<Out> {
        self.lose(vec![], now)
    }

    pub fn chip_says(&mut self, p: &[u8], now: Instant) -> Vec<Out> {
        let mut out = vec![];
        if self.chip == Chip::Off || p.len() < 3 || p.len() != 3 + p[2] as usize {
            return out;
        }
        let bad = match p[0] >> 5 {
            0 => {
                self.data_from_chip(&mut out, p);
                None
            }
            2 => self.response(&mut out, p, now),
            3 => self.notification(&mut out, p, now),
            _ => None,
        };
        match bad {
            Some(why) => self.fault(out, why, now),
            None => self.drive(out, now),
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Out> {
        if let Some(p) = self.pending.as_ref().filter(|p| now >= p.until) {
            let why = format!("the chip didn't answer (command {:02x} {:02x})", p.gid, p.oid);
            return self.fault(vec![], why, now);
        }
        let mut out = vec![];
        if self.presence.is_some_and(|t| now >= t) {
            self.presence_result(&mut out, FAILED);
        }
        if self.chip == Chip::Ready && self.idle_since.is_some_and(|t| now >= t + LINGER) {
            self.off(&mut out);
        }
        self.drive(out, now)
    }

    /// When [`tick`](Self::tick) has something to do.
    pub fn next(&self) -> Option<Instant> {
        let retry = self.retry_at.filter(|_| self.chip == Chip::Off && self.wants_rf());
        let idle = self.idle_since.filter(|_| self.chip == Chip::Ready).map(|t| t + LINGER);
        [self.pending.as_ref().map(|p| p.until), self.presence, idle, retry].into_iter().flatten().min()
    }

    // ------------------------------------------------ for people
    pub fn polls(&self) -> bool {
        self.chip == Chip::Running
    }

    /// The guest polls (or would, with the chip).
    pub fn wants_rf(&self) -> bool {
        let on = self.guest.config.get(&CON_DISCOVERY_PARAM).and_then(|v| v.first()).is_none_or(|v| v & 1 != 0);
        self.guest.phase == Phase::Discovery && on && self.guest.discover.iter().any(|d| POLL_MODES.contains(&d.0))
    }

    pub fn chip_state(&self) -> &'static str {
        match (self.chip, self.guest.phase) {
            (Chip::Off, _) => "off",
            (Chip::Starting, _) => "starting",
            (Chip::Ready, _) => "idle",
            (Chip::Running, Phase::Active) => "tag",
            (Chip::Running, _) => "polling",
        }
    }

    pub fn guest_state(&self) -> &'static str {
        match self.guest.phase {
            Phase::Idle => "off",
            Phase::Discovery if self.wants_rf() => "polling",
            Phase::Discovery => "on, not polling",
            Phase::Select => "choosing a tag",
            Phase::Active => "tag",
        }
    }

    // ------------------------------------------------ the chip
    fn send(&mut self, out: &mut Vec<Out>, p: Vec<u8>, guest: Option<Vec<u8>>, now: Instant) {
        self.pending = Some(Pending { gid: p[0] & 15, oid: p[1] & 63, ntf: false, guest, until: now + ANSWER });
        out.push(Out::Chip(p));
    }

    fn off(&mut self, out: &mut Vec<Out>) {
        if self.chip != Chip::Off {
            out.push(Out::Off);
        }
        self.chip = Chip::Off;
        self.pending = None;
        self.presence = None;
        self.own_credit = false;
        self.idle_since = None;
        self.sent_config.clear();
        self.sent_map = None;
        self.protocols.clear();
    }

    /// The chip is off, for whatever reason; the guest gets the answer it waits for, and its tag is gone.
    fn lose(&mut self, mut out: Vec<Out>, now: Instant) -> Vec<Out> {
        let asked = self.pending.as_mut().and_then(|p| p.guest.take());
        if self.presence.is_some() {
            self.presence_result(&mut out, FAILED);
        }
        self.off(&mut out);
        if let Some(cmd) = asked {
            self.command(&mut out, &cmd, now);
        }
        if self.guest.phase == Phase::Active {
            out.push(Out::Guest(msg(NTF, RF, 6, &[TO_DISCOVERY, LINK_LOSS])));
            self.guest.phase = Phase::Discovery;
        }
        self.drive(out, now)
    }

    fn fault(&mut self, out: Vec<Out>, why: String, now: Instant) -> Vec<Out> {
        self.error = why;
        self.retry_at = Some(now + Duration::from_secs((1 << self.fails.min(5)).min(RETRY_MAX)));
        self.fails += 1;
        self.lose(out, now)
    }

    /// Whatever can go on: the guest's packets first, then what the chip needs for them.
    fn drive(&mut self, mut out: Vec<Out>, now: Instant) -> Vec<Out> {
        while self.pending.is_none()
            && let Some(p) = self.queue.pop_front()
        {
            if p[0] >> 5 == 0 { self.data_from_guest(&mut out, p) } else { self.command(&mut out, &p, now) }
        }
        if self.pending.is_some() {
            return out;
        }
        let wants = self.attached && self.wants_rf();
        match self.chip {
            Chip::Off if wants && self.retry_at.is_none_or(|t| now >= t) => {
                self.chip = Chip::Starting;
                out.push(Out::On);
            }
            Chip::Ready if wants => {
                self.idle_since = None;
                self.start(&mut out, now);
            }
            Chip::Ready if self.idle_since.is_none() => self.idle_since = Some(now),
            // the guest turned polling off without leaving discovery (Android: the screen is off)
            Chip::Running if self.guest.phase == Phase::Discovery && !wants => self.off(&mut out),
            _ => {}
        }
        out
    }

    /// The next step from an idle chip to a polling one.
    fn start(&mut self, out: &mut Vec<Out>, now: Instant) {
        let config: BTreeMap<u8, Vec<u8>> = self.guest.config.iter()
            .filter(|(id, _)| **id < POLL_PARAMS_END && **id != CON_DISCOVERY_PARAM).map(|(i, v)| (*i, v.clone())).collect();
        if config != self.sent_config {
            // as many as fit; the rest in the next round
            let mut p = vec![0];
            let new: Vec<_> = config.iter().filter(|(id, v)| self.sent_config.get(id) != Some(v)).collect();
            for (id, v) in new {
                if p.len() + 2 + v.len() > 255 {
                    break;
                }
                p.extend([*id, v.len() as u8]);
                p.extend(v);
                p[0] += 1;
                self.sent_config.insert(*id, v.clone());
            }
            if p[0] > 0 {
                return self.send(out, msg(CMD, CORE, 2, &p), None, now);
            }
            self.sent_config = config; // one was taken back: a guest does that with a reset, which turns the chip off
        }
        let map: Vec<_> = self.guest.map.iter().filter(|m| (1..=6).contains(&m.0) && m.1 & 1 != 0 && (1..=3).contains(&m.2)).map(|m| (m.0, 1, m.2)).take(20).collect();
        if self.sent_map.as_ref() != Some(&map) {
            self.sent_map = Some(map.clone());
            if !map.is_empty() {
                let mut p = vec![map.len() as u8];
                p.extend(map.iter().flat_map(|m| [m.0, m.1, m.2]));
                return self.send(out, msg(CMD, RF, 0, &p), None, now);
            }
        }
        let polls: Vec<_> = self.guest.discover.iter().filter(|d| POLL_MODES.contains(&d.0)).collect();
        let mut p = vec![polls.len() as u8];
        p.extend(polls.iter().flat_map(|d| [d.0, d.1]));
        self.send(out, msg(CMD, RF, 3, &p), None, now);
    }

    fn response(&mut self, out: &mut Vec<Out>, p: &[u8], now: Instant) -> Option<String> {
        let (gid, oid, status) = (p[0] & 15, p[1] & 63, p.get(3).copied().unwrap_or(FAILED));
        if !self.pending.as_ref().is_some_and(|w| (w.gid, w.oid, w.ntf) == (gid, oid, false)) {
            return None; // nobody asked
        }
        let w = self.pending.take().unwrap();
        if let Some(cmd) = w.guest {
            out.push(Out::Guest(p.to_vec()));
            // from an active tag the notification follows and says where it went
            if (gid, oid, status) == (RF, 6, OK) && self.guest.phase != Phase::Active {
                self.deactivated(cmd[3]);
            }
            return None;
        }
        match (gid, oid) {
            (CORE, 0) if status == OK && p[2] == 1 => {
                // NCI 2.0: the notification says the rest
                self.pending = Some(Pending { gid, oid, ntf: true, guest: None, until: now + ANSWER });
            }
            (CORE, 0) if status == OK => self.init(out, p.get(4).copied().unwrap_or(0x10), vec![], now),
            (CORE, 1) if status == OK => {
                if self.version.as_ref().is_some_and(|v| v.0 < 0x20) {
                    // NCI 1.0: the maker's words are the last four bytes
                    self.version.as_mut().unwrap().1 = p[p.len().saturating_sub(4).max(3)..].to_vec();
                }
                self.chip = Chip::Ready;
            }
            (CORE, 2) if status != OK => self.error = format!("the chip refused a poll parameter (status {status:02x})"),
            (RF, 0) if status != OK => self.error = format!("the chip refused the protocol map (status {status:02x})"),
            (CORE, 2) | (RF, 0) => {}
            (RF, 3) if status == OK => {
                self.chip = Chip::Running;
                self.fails = 0;
            }
            _ => return Some(format!("the chip refused command {gid:02x} {oid:02x} (status {status:02x})")),
        }
        None
    }

    fn init(&mut self, out: &mut Vec<Out>, version: u8, maker: Vec<u8>, now: Instant) {
        self.error.clear();
        self.version = Some((version, maker));
        self.send(out, if version >= 0x20 { CORE_INIT_2 } else { CORE_INIT_1 }.to_vec(), None, now);
    }

    fn deactivated(&mut self, to: u8) {
        self.presence = None;
        self.own_credit = false;
        self.guest.phase = match to {
            TO_IDLE => Phase::Idle,
            TO_DISCOVERY => Phase::Discovery,
            _ => Phase::Select,
        };
        if to == TO_IDLE {
            self.chip = Chip::Ready;
        }
        if to == TO_IDLE || to == TO_DISCOVERY {
            self.protocols.clear();
        }
    }

    /// A tag's protocol as the guest may see it: the chip maker's own numbers mean nothing to it.
    fn protocol(&mut self, id: u8, protocol: u8) -> u8 {
        if protocol < 0x80 {
            return protocol;
        }
        self.protocols.insert(id, protocol);
        0
    }

    fn notification(&mut self, out: &mut Vec<Out>, p: &[u8], now: Instant) -> Option<String> {
        let mut p = p.to_vec();
        let body = p[3..].to_vec();
        let phase = self.guest.phase;
        match (p[0] & 15, p[1] & 63, body.as_slice()) {
            (CORE, 0, [_, _, version, rest @ ..]) if self.pending.as_ref().is_some_and(|w| w.ntf) => {
                self.pending = None;
                // maker, length, its words
                let maker = [rest.get(..1).unwrap_or_default(), rest.get(2..).unwrap_or_default()].concat();
                self.init(out, *version, maker, now);
                return None;
            }
            // the reset a chip reports when it gets its power
            (CORE, 0, _) if self.chip == Chip::Starting => return None,
            (CORE, 0, _) => return Some("the chip reset itself".into()),
            _ if self.chip != Chip::Running => return None,
            (CORE, 6, credits) if self.own_credit => {
                // one of them pays for the empty block of the presence check
                self.own_credit = false;
                if credits != [1, 0, 1] {
                    if let Some(n) = p.get_mut(5) {
                        *n = n.saturating_sub(1);
                    }
                    out.push(Out::Guest(p));
                }
            }
            (CORE, 8, [_, 0, ..]) if self.presence.is_some() => self.presence_result(out, FAILED),
            (CORE, 6..=8, _) if phase != Phase::Idle => out.push(Out::Guest(p)),
            (RF, 3, [id, proto, _, .., last]) if matches!(phase, Phase::Discovery | Phase::Select) => {
                p[4] = self.protocol(*id, *proto);
                // 2: more of them follow
                if *last != 2 {
                    self.guest.phase = Phase::Select;
                }
                out.push(Out::Guest(p));
            }
            (RF, 5, [id, interface @ 1..=3, proto, mode, ..]) if *mode < 0x80 && matches!(phase, Phase::Discovery | Phase::Select) => {
                let _ = interface;
                p[5] = self.protocol(*id, *proto);
                self.guest.phase = Phase::Active;
                self.tags += 1;
                out.push(Out::Guest(p));
            }
            (RF, 5, _) => return Some("the chip activated something nobody asked for".into()),
            (RF, 6, [to, ..]) if phase == Phase::Active => {
                if self.presence.is_some() {
                    self.presence_result(out, FAILED);
                }
                out.push(Out::Guest(p.clone()));
                self.deactivated(*to);
            }
            (RF, 8 | 16, _) if phase == Phase::Active => out.push(Out::Guest(p)),
            _ => {}
        }
        None
    }

    // ------------------------------------------------ data
    fn data_from_chip(&mut self, out: &mut Vec<Out>, p: &[u8]) {
        if self.guest.phase != Phase::Active || p[0] & 15 != 0 {
            return;
        }
        if self.presence.is_some() {
            if p[0] & MORE == 0 {
                self.presence_result(out, OK);
            }
            return;
        }
        out.push(Out::Guest(p.to_vec()));
    }

    fn data_from_guest(&mut self, out: &mut Vec<Out>, p: Vec<u8>) {
        if p[0] & 15 == HCI_CONN {
            return self.hci(out, &p);
        }
        if self.chip == Chip::Running && self.guest.phase == Phase::Active && p[0] & 15 == 0 && self.presence.is_none() {
            out.push(Out::Chip(p));
        } else {
            self.refused += 1;
        }
    }

    /// The HCI network's administration, all of it here.
    fn hci(&mut self, out: &mut Vec<Out>, p: &[u8]) {
        out.push(Out::Guest(msg(NTF, CORE, 6, &[1, HCI_CONN, 1])));
        // one message fits one packet; only commands to the administration are answered
        let [pipe, head, b @ ..] = &p[3..] else { return self.refused += 1 };
        if p[0] & MORE != 0 || *pipe != HCI_LAST | HCI_ADMIN_PIPE || head >> 6 != 0 {
            self.refused += 1;
            return;
        }
        let (status, value) = match (head & 63, b) {
            // ANY_SET_PARAMETER
            (1, [HCI_SESSION, id @ ..]) if id.len() == 8 => {
                self.guest.hci_session = id.try_into().ok();
                (HCI_OK, vec![])
            }
            (1, [HCI_WHITELIST, ..]) => (HCI_OK, vec![]),
            // ANY_GET_PARAMETER
            (2, [HCI_SESSION]) => (HCI_OK, self.guest.hci_session.unwrap_or(HCI_NEW_SESSION).to_vec()),
            // the controller and the guest
            (2, [HCI_HOST_LIST]) => (HCI_OK, vec![0, 1]),
            (1 | 2, _) => (HCI_NO_PARAM, vec![]),
            // ANY_OPEN_PIPE (its other open pipes: none), ANY_CLOSE_PIPE
            (3, []) => (HCI_OK, vec![0]),
            (4, []) => (HCI_OK, vec![]),
            // ADM_CLEAR_ALL_PIPE
            (0x14, _) => {
                self.guest.hci_session = None;
                (HCI_OK, vec![])
            }
            _ => {
                self.refused += 1;
                (HCI_NOT_SUPPORTED, vec![])
            }
        };
        out.push(Out::Guest(msg(0, HCI_CONN, 0, &[&[HCI_LAST | HCI_ADMIN_PIPE, HCI_RESPONSE | status], &value[..]].concat())));
    }

    fn presence_result(&mut self, out: &mut Vec<Out>, status: u8) {
        self.presence = None;
        out.push(Out::Guest(msg(NTF, RF, 16, &[status])));
    }

    // ------------------------------------------------ the guest's commands
    fn command(&mut self, out: &mut Vec<Out>, p: &[u8], now: Instant) {
        if p[0] & MORE != 0 {
            return; // a command longer than one packet: listen mode routing; its last part is answered
        }
        let (gid, oid, b) = (p[0] & 15, p[1] & 63, &p[3..]);
        let phase = self.guest.phase;
        let live = self.chip == Chip::Running;
        let answer = |out: &mut Vec<Out>, payload: &[u8]| out.push(Out::Guest(msg(RSP, gid, oid, payload)));
        match (gid, oid) {
            (CORE, 0) => {
                self.off(out);
                let keep = b.first() == Some(&0);
                let config = std::mem::take(&mut self.guest.config);
                let hci_session = self.guest.hci_session;
                self.guest = Guest { config: if keep { config } else { BTreeMap::new() }, hci_session, ..Default::default() };
                answer(out, &[OK]);
                // by command, configuration kept (0) or not (1), NCI 2.0, no maker, no words of his
                out.push(Out::Guest(msg(NTF, CORE, 0, &[2, !keep as u8, 0x20, 0, 0])));
            }
            // only the HCI network as a feature; 1 connection, a routing table of 512 (Android fills it at every start, whatever it is for),
            // packets of 255, HCI's too and one at a time, NFC-V frames of 256; interfaces frame, ISO-DEP, NFC-DEP without extensions
            (CORE, 1) => answer(out, &[OK, HCI_FEATURE, 0, 0, 0, 1, 0, 2, 255, 255, 1, 0, 1, 3, 1, 0, 2, 0, 3, 0]),
            (CORE, 2) => match tlvs(b) {
                Some(t) => {
                    self.guest.config.extend(t);
                    answer(out, &[OK, 0]);
                }
                None => answer(out, &[SYNTAX, 0]),
            },
            (CORE, 3) => {
                let ids = b.get(1..).unwrap_or_default();
                let get = |id: &u8| self.guest.config.get(id).cloned().or(match *id {
                    CON_DISCOVERY_PARAM => Some(vec![1]),
                    LF_T3T_MAX => Some(vec![0]),
                    _ => None,
                });
                let missing: Vec<&u8> = ids.iter().filter(|i| get(i).is_none()).collect();
                let mut r = vec![if missing.is_empty() { OK } else { INVALID_PARAM }, 0];
                for id in if missing.is_empty() { ids.iter().collect() } else { missing } {
                    let v = get(id).unwrap_or_default();
                    if r.len() + 2 + v.len() > 255 {
                        break;
                    }
                    r[1] += 1;
                    r.extend([*id, v.len() as u8]);
                    r.extend(v);
                }
                answer(out, &r);
            }
            (CORE, 9) => answer(out, &[OK]),
            (RF, 0) => match b.split_first().filter(|(n, r)| r.len() == **n as usize * 3) {
                Some((_, r)) if phase == Phase::Idle => {
                    self.guest.map = r.as_chunks::<3>().0.iter().map(|m| (m[0], m[1], m[2])).collect();
                    answer(out, &[OK]);
                }
                Some(_) => answer(out, &[SEMANTIC]),
                None => answer(out, &[SYNTAX]),
            },
            (RF, 1) => answer(out, &[OK]),
            (RF, 3) => match b.split_first().filter(|(n, r)| **n > 0 && r.len() == **n as usize * 2) {
                Some((_, r)) if phase == Phase::Idle => {
                    self.guest.discover = r.as_chunks::<2>().0.iter().map(|d| (d[0], d[1])).collect();
                    self.guest.phase = Phase::Discovery;
                    answer(out, &[OK]);
                }
                Some(_) => answer(out, &[SEMANTIC]),
                None => answer(out, &[SYNTAX]),
            },
            (RF, 4) if b.len() != 3 || !(1..=3).contains(&b[2]) => answer(out, &[SYNTAX]),
            (RF, 4) if phase != Phase::Select => answer(out, &[SEMANTIC]),
            (RF, 4) if live => {
                let mut c = p.to_vec();
                if let Some(real) = self.protocols.get(&b[0]).filter(|_| b[1] == 0) {
                    c[4] = *real;
                }
                self.send(out, c, Some(p.to_vec()), now);
            }
            (RF, 4) => {
                // the tags went away with the chip
                answer(out, &[OK]);
                out.push(Out::Guest(msg(NTF, CORE, 7, &[ACTIVATION_FAILED])));
            }
            (RF, 6) if b.len() != 1 || b[0] > TO_DISCOVERY => answer(out, &[SYNTAX]),
            (RF, 6) if phase == Phase::Idle || phase != Phase::Active && b[0] != TO_IDLE => answer(out, &[SEMANTIC]),
            (RF, 6) if live => self.send(out, p.to_vec(), Some(p.to_vec()), now),
            (RF, 6) => {
                answer(out, &[OK]);
                if phase == Phase::Active {
                    out.push(Out::Guest(msg(NTF, RF, 6, &[b[0], 0])));
                }
                // without a chip nothing sleeps: it went away
                self.guest.phase = if b[0] == TO_IDLE { Phase::Idle } else { Phase::Discovery };
            }
            // an NCI 1.0 chip has no presence check: an empty block, which the tag has to answer
            (RF, 16) if live && phase == Phase::Active && self.version.as_ref().is_some_and(|v| v.0 < 0x20) => {
                answer(out, &[OK]);
                out.push(Out::Chip(vec![0, 0, 0]));
                self.presence = Some(now + PRESENCE);
                self.own_credit = true;
            }
            (RF, 8 | 11 | 16) if live && phase == Phase::Active => self.send(out, p.to_vec(), Some(p.to_vec()), now),
            (RF, 8 | 11 | 16) => answer(out, &[SEMANTIC]),
            (NFCEE, 0) => answer(out, &[OK, 0]),
            // Android's: GET_CAPS has version 0 and no capabilities; the others are refused by their number
            (PROPRIETARY, 12) if b.first() == Some(&0) => answer(out, &[0, OK, 0, 0, 0]),
            (PROPRIETARY, 12) if !b.is_empty() => answer(out, &[b[0], REJECTED]),
            _ => {
                self.refused += 1;
                answer(out, &[if gid == NFCEE { REJECTED } else { SYNTAX }]);
            }
        }
    }
}

/// CORE_SET_CONFIG's parameters: count, then id, length, value.
fn tlvs(b: &[u8]) -> Option<Vec<(u8, Vec<u8>)>> {
    let (n, mut b) = b.split_first()?;
    let mut out = vec![];
    while let [id, len, rest @ ..] = b {
        out.push((*id, rest.get(..*len as usize)?.to_vec()));
        b = &rest[*len as usize..];
    }
    (b.is_empty() && out.len() == *n as usize).then_some(out)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
