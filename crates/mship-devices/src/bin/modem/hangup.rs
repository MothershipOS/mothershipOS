//! Hanging up, for certain. Android's radio HAL takes a hang-up for done without an answer, and a modem may refuse the
//! command it uses for a call that isn't up yet (`AT+CHLD=1<n>` is for active calls). So each call the VM hangs up is looked
//! for in the modem's own list (QMI VOICE) until it is gone, and ended by its id there meanwhile. That doesn't need the AT
//! port, where a hang-up waits behind other commands. What is known of a call here: its id, state and direction, no number.

use std::time::{Duration, Instant};

/// QMI VOICE: Get All Call Info, End Call
pub const LIST: u16 = 0x002f;
pub const END: u16 = 0x0021;
/// the VM's own command has this long, then each further try
const CHECK: Duration = Duration::from_millis(1000);
/// after TRIES of them it is said, and tried less often
const TRIES: u32 = 4;
const SLOW: Duration = Duration::from_secs(5);
/// "End all calls" asks this often, this far apart
const ROUNDS: u32 = 8;
pub const PAUSE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub id: u8,
    /// QmiVoiceCallState
    pub state: u8,
    /// the VM's own, not one that came in
    pub out: bool,
}

impl Call {
    fn rings(&self) -> bool {
        matches!(self.state, 0x02 | 0x07 | 0x0a)
    }

    /// as `+CLCC` numbers them: active, held, dialing, alerting, incoming, waiting
    fn stat(&self) -> Option<u8> {
        Some(match self.state {
            0x03 => 0,
            0x06 => 1,
            0x01 | 0x04 => 2,
            0x05 => 3,
            0x02 | 0x0a => 4,
            0x07 => 5,
            _ => return None,
        })
    }

    pub fn word(&self) -> &'static str {
        match self.state {
            0x01 | 0x04 => "dialing",
            0x05 => "alerting",
            0x03 => "active",
            0x06 => "held",
            0x02 | 0x0a => "ringing",
            0x07 => "waiting",
            0x08 => "disconnecting",
            _ => "in an unknown state",
        }
    }
}

/// A line of the modem's `+CLCC` list: index, direction, state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed {
    pub index: u8,
    pub out: bool,
    pub stat: u8,
}

impl Listed {
    /// Voice calls only. The number stays out.
    pub fn parse(line: &str) -> Option<Self> {
        let f: Vec<u8> = line.trim().strip_prefix("+CLCC:")?.split(',').take(4).map(|v| v.trim().parse().ok()).collect::<Option<_>>()?;
        let [index, dir, stat, 0] = f[..] else { return None };
        Some(Self { index, out: dir == 0, stat })
    }
}

/// The calls in a "Call Information" (count, then per call: id, state, type, direction, mode, multipart, ALS). None: it is
/// broken, which isn't "no call".
pub fn calls(info: &[u8]) -> Option<Vec<Call>> {
    let all = info.first().and_then(|n| info.get(1..1 + 7 * *n as usize))?;
    // not ended ones, over-the-air programming (6, 8) and supplementary services (10)
    Some(all.chunks(7).filter(|c| c[1] != 0x09 && !matches!(c[2], 0x06 | 0x08 | 0x0a)).map(|c| Call { id: c[0], state: c[1], out: c[3] == 1 }).collect())
}

/// The command without its AT, if it hangs up.
fn order(unit: &[u8]) -> Option<String> {
    let t = String::from_utf8_lossy(unit).trim().to_ascii_uppercase();
    let c = t.strip_prefix("AT")?;
    (c == "H" || c == "H0" || c == "+CHUP" || c == "+CHLD=0" || c.starts_with("+CHLD=1")).then(|| c.to_string())
}

pub fn hangs_up(unit: &[u8]) -> bool {
    order(unit).is_some()
}

/// What the modem knows of the number at the other end of each call ("Remote Party Number": count, then per call: id,
/// presentation, length, the number). The number itself stays out.
pub fn callers(party: &[u8]) -> Vec<(u8, &'static str)> {
    let (mut out, mut b) = (vec![], party.get(1..).unwrap_or_default());
    for _ in 0..party.first().copied().unwrap_or(0) {
        let [id, shown, n, rest @ ..] = b else { break };
        let Some(next) = rest.get(*n as usize..) else { break };
        b = next;
        out.push((*id, match (*shown, *n) {
            (1, _) => "withheld (by the caller, or the operator)",
            (2, _) => "unavailable (the network doesn't know it)",
            (4, _) => "a payphone's",
            (_, 0) => "missing, though it may be shown",
            _ => "there",
        }));
    }
    out
}

/// A notice of the network about a call (QMI VOICE "Supplementary Service": call id, kind), if it is about a diversion.
pub fn diverted(info: &[u8]) -> Option<&'static str> {
    Some(match info.get(1)? {
        1 | 5 => "the call from here is diverted to another number",
        8..=10 => "the call that comes in was diverted to this number",
        11 => "calls to this number are diverted: all",
        12 => "calls to this number are diverted: some",
        _ => return None,
    })
}

/// What to do about a call that is still there.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    /// QMI End Call
    End(u8),
    /// `AT+CHUP`, in its turn: it may end any call, so only when there is no other
    Chup,
    /// It lives on: for the log, and the VM looks at its calls again
    Say(String),
}

struct Target {
    id: u8,
    out: bool,
    tries: u32,
    next: Instant,
}

/// The calls that were hung up and may still be there.
#[derive(Default)]
pub struct Hangups {
    targets: Vec<Target>,
    /// all of them have gone since this was last taken
    gone: bool,
    /// the calls as last heard of
    last: Vec<Call>,
    /// this number was hung up before its call was listed (`at::At::dialing`): the call goes as soon as it shows
    doomed: Option<u32>,
    /// nobody is there for any call, and the modem didn't say which there are
    sweep: bool,
    /// when it is asked again because of these two
    ask: Option<Instant>,
}

impl Hangups {
    /// `AT` for the modem in place of the VM's hang-up. A rejected call that waits beside another: `ATH` would end the other.
    pub fn instead(unit: &[u8], calls: &[Call]) -> Option<&'static [u8]> {
        let plain = matches!(order(unit)?.as_str(), "H" | "H0" | "+CHUP");
        (plain && calls.iter().any(|c| c.rings()) && calls.iter().any(|c| !c.rings() && c.state != 0x08)).then_some(b"AT+CHLD=0\r")
    }

    /// Can this hang-up mean a number whose call isn't listed yet?
    pub fn means_dialed(unit: &[u8], calls: &[Call], listed: &[Listed]) -> bool {
        let Some(c) = order(unit) else { return false };
        match c.strip_prefix("+CHLD=1").filter(|n| !n.is_empty()) {
            Some(n) => calls.is_empty() || listed.iter().any(|l| n.parse() == Ok(l.index) && l.out && matches!(l.stat, 2 | 3)),
            None => c != "+CHLD=0",
        }
    }

    /// The VM hangs up. `listed`: the calls as it was last told them. False: no call there is meant, as far as can be said.
    pub fn asks(&mut self, unit: &[u8], calls: &[Call], listed: &[Listed], now: Instant) -> bool {
        let Some(c) = order(unit) else { return true };
        let of = |f: &dyn Fn(&Call) -> bool| calls.iter().filter(|c| f(c)).copied().collect::<Vec<_>>();
        let rings = of(&|c| c.rings());
        let ids = match c.as_str() {
            "+CHLD=0" if rings.is_empty() => of(&|c| c.state == 0x06),
            "+CHLD=0" => rings,
            "+CHLD=1" => of(&|c| c.state == 0x03),
            "H" | "H0" | "+CHUP" if rings.is_empty() => of(&|c| matches!(c.state, 0x01 | 0x03 | 0x04 | 0x05)),
            "H" | "H0" | "+CHUP" => rings,
            _ => c["+CHLD=1".len()..].parse().ok().and_then(|n| one(n, calls, listed)).into_iter().collect(),
        };
        self.add(&ids, now + CHECK);
        !ids.is_empty()
    }

    fn add(&mut self, calls: &[Call], next: Instant) {
        for c in calls {
            self.targets.retain(|t| t.id != c.id);
            self.targets.push(Target { id: c.id, out: c.out, tries: 0, next });
        }
    }

    /// Every call there is: nobody is there to hang up any more.
    pub fn all(&mut self, calls: &[Call], now: Instant) {
        self.add(calls, now + CHECK);
    }

    /// The call of this number, once it shows.
    pub fn doom(&mut self, dial: u32, now: Instant) {
        (self.doomed, self.ask) = (Some(dial), Some(now + CHECK));
    }

    /// Every call the modem names when it answers again.
    pub fn sweep(&mut self, now: Instant) {
        (self.sweep, self.ask) = (true, Some(now + CHECK));
    }

    /// Calls of the VM's own, and no VM has the modem.
    pub fn orphans(&mut self, calls: &[Call], now: Instant) {
        let new: Vec<Call> = calls.iter().filter(|c| c.out && !self.targets.iter().any(|t| t.id == c.id)).copied().collect();
        self.add(&new, now);
    }

    pub fn last(&self) -> &[Call] {
        &self.last
    }

    /// The modem refused the VM's command: no need to wait for it.
    pub fn refused(&mut self, now: Instant) {
        self.targets.iter_mut().filter(|t| t.tries == 0).for_each(|t| t.next = now);
    }

    pub fn due(&self, now: Instant) -> Option<Duration> {
        let ask = self.ask.filter(|_| self.sweep || self.doomed.is_some());
        self.targets.iter().map(|t| t.next).chain(ask).map(|t| t.saturating_duration_since(now)).min()
    }

    /// The modem's list, on an event or asked for: what is gone is over. Its id may be another call's next. `dialing`: the
    /// number whose call isn't listed yet. True: now it is.
    pub fn seen(&mut self, calls: &[Call], dialing: Option<u32>, now: Instant) -> bool {
        let new = calls.iter().find(|c| c.out && !self.last.iter().any(|l| l.id == c.id && l.out)).copied();
        self.last = calls.to_vec();
        let had = !self.targets.is_empty();
        self.targets.retain(|t| calls.iter().any(|c| c.id == t.id && c.out == t.out));
        self.gone |= had && self.targets.is_empty();
        if std::mem::take(&mut self.sweep) {
            self.add(calls, now);
        }
        // another number since, or none any more: it isn't meant
        self.doomed = self.doomed.filter(|d| dialing == Some(*d));
        if let Some(c) = new.filter(|_| self.doomed.is_some()) {
            self.doomed = None;
            self.add(&[c], now);
        }
        new.is_some()
    }

    /// True once: none is left. A hang-up that still waits for the modem has no call any more.
    pub fn gone(&mut self) -> bool {
        std::mem::take(&mut self.gone)
    }

    /// It can't be asked now.
    pub fn later(&mut self, now: Instant) {
        self.targets.iter_mut().filter(|t| t.next <= now).for_each(|t| t.next = now + CHECK);
        self.ask = Some(now + CHECK);
    }

    /// The modem's list, just asked for and [`Self::seen`]: what to do about those that are still in it.
    pub fn step(&mut self, calls: &[Call], now: Instant) -> Vec<Act> {
        self.ask = Some(now + CHECK);
        let mut acts = vec![];
        for t in self.targets.iter_mut().filter(|t| t.next <= now) {
            t.tries += 1;
            t.next = now + if t.tries < TRIES { CHECK } else { SLOW };
            if t.tries >= TRIES && t.tries % TRIES == 0 {
                let state = calls.iter().find(|c| c.id == t.id).map_or("", Call::word);
                acts.push(Act::Say(format!("a call that was hung up is still there ({state}): tried {} times, and again", t.tries - 1)));
            }
            acts.push(if t.tries.is_multiple_of(2) && calls.len() == 1 { Act::Chup } else { Act::End(t.id) });
        }
        acts
    }
}

/// The call the VM knows by this index. Its index is the AT side's, the id here is QMI's: they needn't be the same.
fn one(index: u8, calls: &[Call], listed: &[Listed]) -> Option<Call> {
    let Some(l) = listed.iter().find(|l| l.index == index) else {
        // it was never told a list (this service was started again)
        return calls.first().filter(|_| listed.is_empty() && calls.len() == 1).copied();
    };
    let near: Vec<&Call> = calls.iter().filter(|c| c.out == l.out).collect();
    let same: Vec<&&Call> = near.iter().filter(|c| c.stat() == Some(l.stat)).collect();
    // its state may have changed since; but not one that another index stands for
    let others = |c: &Call| listed.iter().any(|o| o.index != index && o.out == c.out && c.stat() == Some(o.stat));
    let rest: Vec<&&Call> = near.iter().filter(|c| !others(c)).collect();
    match (&same[..], &rest[..]) {
        ([c], _) if !others(c) => Some(***c),
        (_, [c]) => Some(***c),
        // several that look the same: only if both sides number them alike
        _ => same.iter().find(|c| c.id == index).map(|c| ***c),
    }
}

/// End every call, whoever's it is. Ok(how many there were): the modem was asked afterwards, and has none. `dialing`: a number
/// was dialed and its call isn't listed yet, so an empty list isn't the end.
pub fn end_all(list: &mut dyn FnMut() -> Result<Vec<Call>, String>, dialing: &dyn Fn() -> bool, end: &mut dyn FnMut(u8) -> Result<(), String>, pause: &mut dyn FnMut()) -> Result<usize, String> {
    let (mut ids, mut refused) = (std::collections::BTreeSet::new(), None);
    let mut left = list();
    for n in 0..ROUNDS {
        if let Ok(calls) = &left {
            if calls.is_empty() && !dialing() {
                return Ok(ids.len());
            }
            for c in calls {
                ids.insert(c.id);
                // one that is on its way out gets its time
                if n % 2 == 0 && (c.state != 0x08 || n > 0) {
                    refused = end(c.id).err().or(refused);
                }
            }
        }
        pause();
        left = list();
    }
    match left {
        Ok(calls) if calls.is_empty() && !dialing() => Ok(ids.len()),
        Ok(calls) if calls.is_empty() => Err("a number is being dialed, and the modem doesn't list its call yet".into()),
        Ok(calls) => Err(format!("{} still there ({}){}", calls.len(), calls.iter().map(Call::word).collect::<Vec<_>>().join(", "), refused.map(|e| format!("; the modem said: {e}")).unwrap_or_default())),
        Err(e) => Err(format!("the modem can't be asked whether there are calls: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whose_number() {
        let say = |b: &[u8]| callers(b).into_iter().map(|(i, s)| (i, s.split(' ').next().unwrap().trim_end_matches(','))).collect::<Vec<_>>();
        assert_eq!(say(&[1, 1, 1, 0]), [(1, "withheld")]);
        assert_eq!(say(&[3, 1, 0, 3, b'1', b'2', b'3', 2, 2, 0, 4, 0, 0]), [(1, "there"), (2, "unavailable"), (4, "missing")]);
        // cut short, empty
        assert_eq!(say(&[2, 1, 1, 0, 2, 0, 9, b'1']), [(1, "withheld")]);
        assert!(say(&[]).is_empty() && say(&[0]).is_empty() && say(&[1, 1]).is_empty());
        assert!(diverted(&[1, 1]).unwrap().contains("from here") && diverted(&[0, 8]).unwrap().contains("comes in"));
        assert!(diverted(&[1, 2]).is_none() && diverted(&[1]).is_none());
    }

    const DIALING: u8 = 1;
    const INCOMING: u8 = 2;
    const ACTIVE: u8 = 3;
    const ALERTING: u8 = 5;
    const HELD: u8 = 6;
    const WAITING: u8 = 7;

    fn call(id: u8, state: u8, out: bool) -> Call {
        Call { id, state, out }
    }

    /// A modem with calls. What it does with a command is the test's.
    struct Modem {
        calls: Vec<Call>,
        /// these ways don't work
        refuses_at: bool,
        refuses_end: bool,
        did: Vec<String>,
        said: Vec<String>,
    }
    impl Modem {
        fn new(calls: &[Call]) -> Self {
            Self { calls: calls.to_vec(), refuses_at: false, refuses_end: false, did: vec![], said: vec![] }
        }
        /// `hung`: what the VM's command ends where the modem takes it.
        fn run(&mut self, unit: &[u8], listed: &[Listed], hung: &[u8]) -> bool {
            let (mut h, mut now) = (Hangups::default(), Instant::now());
            assert!(h.asks(unit, &self.calls, listed, now));
            if self.refuses_at {
                h.refused(now);
            } else {
                self.calls.retain(|c| !hung.contains(&c.id));
            }
            for _ in 0..12 {
                let Some(d) = h.due(now) else { return true };
                now += d;
                h.seen(&self.calls, None, now);
                for a in h.step(&self.calls.clone(), now) {
                    match a {
                        Act::End(id) => {
                            self.did.push(format!("end {id}"));
                            if !self.refuses_end {
                                self.calls.retain(|c| c.id != id);
                            }
                        }
                        Act::Chup => {
                            self.did.push("chup".into());
                            assert_eq!(self.calls.len(), 1, "it would end another one too");
                            if !self.refuses_at {
                                self.calls.clear();
                            }
                        }
                        Act::Say(s) => self.said.push(s),
                    }
                }
            }
            h.due(now).is_none()
        }
    }

    /// (the VM's command, the call's state, is it the VM's own, its state in +CLCC)
    const CASES: [(&[u8], u8, bool, u8); 7] = [(b"AT+CHLD=12\r", DIALING, true, 2), (b"AT+CHLD=12\r", 4, true, 2), (b"AT+CHLD=12\r", ALERTING, true, 3), (b"ATH\r", INCOMING, false, 4),
        (b"AT+CHLD=0\r", INCOMING, false, 4), (b"AT+CHLD=1\r", ACTIVE, true, 0), (b"AT+CHLD=0\r", HELD, true, 1)];

    #[test]
    fn a_call_is_gone_or_ended_another_way() {
        for (unit, state, out, stat) in CASES {
            // QMI's id isn't the VM's index
            let (calls, listed) = ([call(5, state, out)], [Listed { index: 2, out, stat }]);
            // the modem accepts
            let mut m = Modem::new(&calls);
            assert!(m.run(unit, &listed, &[5]) && m.did.is_empty() && m.calls.is_empty(), "{state}");
            // it refuses
            let mut m = Modem::new(&calls);
            m.refuses_at = true;
            assert!(m.run(unit, &listed, &[5]) && m.did == ["end 5"] && m.calls.is_empty() && m.said.is_empty(), "{state}");
            // it says yes, and the call is still listed
            let mut m = Modem::new(&calls);
            assert!(m.run(unit, &listed, &[]) && m.did == ["end 5"] && m.calls.is_empty(), "{state}");
            // its End Call doesn't work either: the hang-up command
            let mut m = Modem::new(&calls);
            m.refuses_end = true;
            assert!(m.run(unit, &listed, &[]) && m.did == ["end 5", "chup"], "{state}");
            // nothing works: it is never taken as over, and said
            let mut m = Modem::new(&calls);
            (m.refuses_at, m.refuses_end) = (true, true);
            assert!(!m.run(unit, &listed, &[5]) && m.did.len() == 12 && m.said.len() == 3 && m.said[0].contains(calls[0].word()), "{state} {:?}", m.said);
        }
    }

    #[test]
    fn another_call_is_never_ended() {
        let listed = [Listed { index: 1, out: false, stat: 1 }, Listed { index: 2, out: true, stat: 3 }];
        let held = call(7, HELD, false);
        for fails in [false, true] {
            // one on hold, a second one is dialed and hung up
            let mut m = Modem::new(&[held, call(2, ALERTING, true)]);
            (m.refuses_at, m.refuses_end) = (true, fails);
            m.run(b"AT+CHLD=12\r", &listed, &[2]);
            assert!(m.calls.contains(&held) && m.calls.len() == 1 + fails as usize && m.did.iter().all(|d| d == "end 2"), "{:?}", m.did);
            // a second caller is rejected
            let up = call(3, ACTIVE, true);
            for unit in [&b"AT+CHLD=0\r"[..], b"ATH\r"] {
                let mut m = Modem::new(&[up, call(4, WAITING, false)]);
                (m.refuses_at, m.refuses_end) = (true, fails);
                m.run(unit, &[], &[4]);
                assert!(m.calls.contains(&up) && m.did.iter().all(|d| d == "end 4"), "{:?}", m.did);
                assert_eq!(Hangups::instead(unit, &m.calls), (fails && unit == b"ATH\r").then_some(&b"AT+CHLD=0\r"[..]));
            }
        }
        assert_eq!(Hangups::instead(b"ATH\r", &[call(1, INCOMING, false)]), None);
        // the active one is hung up, the held one stays; and the other way round
        let two = [call(1, ACTIVE, true), call(2, HELD, true)];
        for (unit, gone) in [(&b"AT+CHLD=1\r"[..], 1), (b"AT+CHLD=0\r", 2), (b"AT+CHUP\r", 1)] {
            let mut m = Modem::new(&two);
            m.refuses_at = true;
            assert!(m.run(unit, &[], &[]) && m.did == [format!("end {gone}")] && m.calls.len() == 1);
        }
    }

    #[test]
    fn which_call_an_index_means() {
        let l = |index, out, stat| Listed { index, out, stat };
        let calls = [call(5, ACTIVE, true), call(6, HELD, true), call(1, WAITING, false)];
        let listed = [l(1, true, 0), l(2, true, 1), l(3, false, 5)];
        for (n, id) in [(1, 5), (2, 6), (3, 1)] {
            assert_eq!(one(n, &calls, &listed).unwrap().id, id);
        }
        // not in the list the VM has, or not to be told apart: none, rather than a wrong one
        assert!(one(4, &calls, &listed).is_none() && one(4, &calls[..1], &listed).is_none() && one(1, &calls, &[]).is_none());
        let conference = [call(1, ACTIVE, true), call(2, ACTIVE, true)];
        assert_eq!(one(2, &conference, &[l(1, true, 0), l(2, true, 0)]).unwrap().id, 2);
        assert!(one(3, &conference, &[l(3, true, 0), l(4, true, 0)]).is_none());
        assert_eq!(one(1, &calls[..1], &[]).unwrap().id, 5);
        // one on hold, and the other has just been answered, or isn't listed by the modem yet: never the one on hold
        let second = [l(1, true, 1), l(2, true, 3)];
        assert_eq!(one(2, &calls[..2], &second).unwrap().id, 5);
        assert!(one(2, &calls[1..2], &second).is_none());
        // it was alerting when the VM looked, and has just been answered
        assert_eq!(one(1, &calls[..1], &[l(1, true, 3)]).unwrap().id, 5);
        let mut h = Hangups::default();
        assert!(!h.asks(b"AT+CHLD=14\r", &calls, &listed, Instant::now()) && h.due(Instant::now()).is_none());
        assert!(!h.asks(b"AT+CHLD=14\r", &[], &listed, Instant::now()));
    }

    #[test]
    fn an_id_used_again_is_another_call() {
        let (mut h, now) = (Hangups::default(), Instant::now());
        h.asks(b"AT+CHLD=1\r", &[call(1, ACTIVE, true)], &[], now);
        h.seen(&[call(1, ACTIVE, true)], None, now);
        assert!(!h.gone());
        h.seen(&[call(1, INCOMING, false)], None, now);
        assert!(h.due(now).is_none() && h.gone() && !h.gone());
        h.asks(b"AT+CHLD=1\r", &[call(1, ACTIVE, true)], &[], now);
        h.seen(&[], None, now);
        h.seen(&[call(1, DIALING, true)], None, now);
        assert!(h.due(now).is_none());
        // the modem can't be asked: again, later
        h.all(&[call(1, ACTIVE, true), call(2, HELD, false)], now);
        h.later(now + CHECK);
        assert_eq!(h.due(now + CHECK), Some(CHECK));
        assert_eq!(h.step(&[call(1, ACTIVE, true), call(2, HELD, false)], now + CHECK * 2), [Act::End(1), Act::End(2)]);
    }

    /// Red right after green: the number went to the modem, and its call isn't listed yet.
    #[test]
    fn hung_up_before_it_is_listed() {
        let (held, new) = (call(1, HELD, true), call(2, DIALING, true));
        let now = Instant::now();
        for (before, unit, listed) in [(&[][..], &b"AT+CHLD=11\r"[..], &[][..]), (&[], b"ATH\r", &[]), (&[], b"AT+CHUP\r", &[]), (&[], b"AT+CHLD=1\r", &[]),
                                       (&[held], b"AT+CHLD=12\r", &[Listed { index: 1, out: true, stat: 1 }, Listed { index: 2, out: true, stat: 2 }])] {
            let mut h = Hangups::default();
            h.seen(before, Some(7), now);
            assert!(!h.asks(unit, before, listed, now) && Hangups::means_dialed(unit, before, listed));
            h.doom(7, now);
            // not listed yet: asked again and again
            for n in 1..5 {
                assert_eq!(h.due(now + CHECK * (n - 1)), Some(CHECK));
                assert!(!h.seen(before, Some(7), now + CHECK * n) && h.step(before, now + CHECK * n).is_empty());
            }
            // there it is: ended at once, and only it
            let calls = [before, &[new]].concat();
            let t = now + CHECK * 5;
            assert!(h.seen(&calls, Some(7), t) && h.due(t) == Some(Duration::ZERO));
            assert_eq!(h.step(&calls, t), [Act::End(2)]);
        }
        // the held one alone is meant, or none that was dialed
        let held_is = [Listed { index: 1, out: true, stat: 1 }];
        assert!(!Hangups::means_dialed(b"AT+CHLD=11\r", &[held], &held_is) && !Hangups::means_dialed(b"AT+CHLD=0\r", &[], &[]) && !Hangups::means_dialed(b"AT+CHLD=13\r", &[held], &held_is));
        // it never became a call, or the VM has dialed anew since: that one stays
        for dialing in [None, Some(8)] {
            let mut h = Hangups::default();
            h.doom(7, now);
            h.seen(&[], dialing, now);
            assert!(h.due(now).is_none());
            h.seen(&[new], Some(8), now);
            assert!(h.due(now).is_none() && h.step(&[new], now).is_empty());
        }
        // a call that comes in isn't it
        let mut h = Hangups::default();
        h.doom(7, now);
        assert!(!h.seen(&[call(3, INCOMING, false)], Some(7), now) && h.step(&[call(3, INCOMING, false)], now).is_empty());
    }

    #[test]
    fn nobody_has_the_modem_any_more() {
        let now = Instant::now();
        // the list failed at the release: asked until the modem answers, then every call goes
        let mut h = Hangups::default();
        h.sweep(now);
        assert_eq!(h.due(now), Some(CHECK));
        h.later(now + CHECK);
        assert_eq!(h.due(now + CHECK), Some(CHECK));
        let calls = [call(1, ACTIVE, true), call(2, WAITING, false)];
        h.seen(&calls, None, now + CHECK * 2);
        assert_eq!(h.step(&calls, now + CHECK * 2), [Act::End(1), Act::End(2)]);
        h.seen(&[], None, now);
        assert!(h.due(now).is_none());
        let mut h = Hangups::default();
        h.sweep(now);
        h.seen(&[], None, now);
        h.seen(&calls, None, now);
        assert!(h.due(now).is_none()); // answered once: none was there
        // one that was being dialed shows later; an incoming one is the network's business
        h.orphans(&calls, now);
        h.orphans(&calls, now + CHECK);
        assert_eq!(h.step(&calls, now), [Act::End(1)]);
        assert!(h.step(&calls, now).is_empty());
    }

    #[test]
    fn all_calls_end_with_one_being_dialed() {
        use std::cell::Cell;
        let new = call(1, DIALING, true);
        // it is in the second list
        let (n, ended) = (Cell::new(0), Cell::new(false));
        let r = end_all(&mut || { n.set(n.get() + 1); Ok(if n.get() == 1 || ended.get() { vec![] } else { vec![new] }) }, &|| n.get() < 2, &mut |_| { ended.set(true); Ok(()) }, &mut || {});
        assert!(r == Ok(1) && ended.get(), "{r:?}");
        // it stays unclear
        let n = Cell::new(0);
        let r = end_all(&mut || { n.set(n.get() + 1); Ok(vec![]) }, &|| true, &mut |_| panic!(), &mut || {});
        assert!(r.unwrap_err().contains("being dialed") && n.get() == ROUNDS + 1);
        // the modem refuses the number meanwhile: then there is none
        let n = Cell::new(0);
        assert_eq!(end_all(&mut || { n.set(n.get() + 1); Ok(vec![]) }, &|| n.get() < 4, &mut |_| panic!(), &mut || {}), Ok(0));
    }

    #[test]
    fn all_calls_end() {
        use std::cell::RefCell;
        let run = |calls: &[Call], works: bool, asks: &dyn Fn(u32) -> bool| {
            let (left, n, did) = (RefCell::new(calls.to_vec()), RefCell::new(0), RefCell::new(0));
            let r = end_all(&mut || { *n.borrow_mut() += 1; if asks(*n.borrow()) { Ok(left.borrow().clone()) } else { Err("no response".into()) } },
                            &|| false, &mut |id| { *did.borrow_mut() += 1; if works { left.borrow_mut().retain(|c| c.id != id); Ok(()) } else { Err("error 0x1a".into()) } }, &mut || {});
            (r, did.into_inner(), n.into_inner())
        };
        let calls = [call(1, ACTIVE, true), call(2, HELD, true), call(3, WAITING, false), call(4, DIALING, true)];
        assert_eq!(run(&[], true, &|_| true), (Ok(0), 0, 1));
        // asked again afterwards
        assert_eq!(run(&calls, true, &|_| true), (Ok(4), 4, 2));
        let (r, did, _) = run(&calls[..2], false, &|_| true);
        let e = r.unwrap_err();
        assert!(e.contains("2 still there (active, held)") && e.contains("0x1a") && did == 8, "{e} {did}");
        // never "none" without the modem's word
        assert!(run(&calls, true, &|_| false).0.unwrap_err().contains("can't be asked"));
        assert!(run(&calls, true, &|n| n == 1).0.unwrap_err().contains("can't be asked"));
        assert_eq!(run(&calls, true, &|n| n > 2).0, Ok(4));
    }

    #[test]
    fn what_the_modem_lists() {
        assert_eq!(calls(&[2, 1, 3, 0, 1, 3, 0, 0, 2, 7, 0, 2, 3, 0, 0]).unwrap(), [call(1, ACTIVE, true), call(2, WAITING, false)]);
        assert_eq!(calls(&[2, 1, 9, 0, 1, 3, 0, 0, 2, 3, 0x0a, 2, 3, 0, 0]).unwrap(), []);
        assert_eq!((calls(&[0]), calls(&[]), calls(&[1, 1, 3])), (Some(vec![]), None, None));
        assert_eq!(Listed::parse("+CLCC: 2,1,4,0,0,\"+15550100\",145\r\n"), Some(Listed { index: 2, out: false, stat: 4 }));
        for l in ["+CLCC: 1,1,0,1,0,\"\",128", "+CLCC: x,0,0,0", "OK", "+CLCC: 1,0"] {
            assert_eq!(Listed::parse(l), None, "{l}");
        }
        for (c, is) in [("ATH", true), ("AT+CHUP", true), ("at+chld=1", true), ("AT+CHLD=13", true), ("AT+CHLD=0", true), ("AT+CHLD=2", false), ("AT+CHLD=3", false), ("ATA", false), ("ATD1;", false)] {
            assert_eq!(hangs_up(c.as_bytes()), is, "{c}");
        }
    }
}
