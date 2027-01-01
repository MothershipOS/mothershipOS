//! A phone call's state, from the modem service to the audio service. mship-modem reads it from QMI VOICE's All Call Status
//! and tells mship-audio in datagrams on its control socket: `call <vm> <state>`, at each change and again every [`REPEAT`]
//! while there is a call. mship-audio takes a call it hears nothing about for [`LOST`] as one it knows nothing of.
//! While another call waits, `call-waiting <vm> yes` follows each of them, and `no` once when it is over: a message of its
//! own, which an older mship-audio doesn't know and ignores; without it nobody waits.

use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

const AUDIO: &str = "/run/mothership/audio.sock";
pub const REPEAT: Duration = Duration::from_secs(4);
pub const LOST: Duration = Duration::from_secs(15);
/// The VM dials or answers, and the network says nothing about it for this long: it didn't happen, or nobody tells us.
const UNHEARD: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Idle,
    /// a call comes in, no other is up
    Ringing,
    /// the VM took it, the network hasn't said so yet
    Answering,
    /// a call of ours is being set up: the network may already say something (an announcement, a tone of its own)
    Dialing,
    /// it rings at the other end: the network's ringback tone is in the speech path
    Alerting,
    Active,
    /// every call is on hold
    Held,
    /// there may be a call, and nobody knows how it is: no speech
    Unknown,
}

const WORDS: [(State, &str); 8] = [(State::Idle, "idle"), (State::Ringing, "ringing"), (State::Answering, "answering"), (State::Dialing, "dialing"),
                                   (State::Alerting, "alerting"), (State::Active, "active"), (State::Held, "held"), (State::Unknown, "unknown")];

impl State {
    pub fn word(self) -> &'static str {
        WORDS.iter().find(|(s, _)| *s == self).map_or("unknown", |(_, w)| w)
    }

    pub fn parse(word: &str) -> Self {
        WORDS.iter().find(|(_, w)| *w == word).map_or(Self::Unknown, |(s, _)| *s)
    }

    /// Does another call come in beside one that is up, in the "Call Information" ([`Self::of`])?
    pub fn waits(info: &[u8]) -> bool {
        let states = states(info).unwrap_or_default();
        let any = |s: &[u8]| states.iter().any(|x| s.contains(x));
        any(&[0x07]) || any(&[0x02, 0x0a, 0x0b]) && any(&[0x01, 0x03, 0x04, 0x05, 0x06])
    }

    /// Is there speech to carry?
    pub fn speech(self) -> bool {
        matches!(self, Self::Dialing | Self::Alerting | Self::Active)
    }

    /// The "Call Information" of All Call Status (TLV 0x01): count, then per call id, state, type, direction, mode,
    /// multipart, ALS (values: libqmi's QmiVoiceCallState, QmiVoiceCallType). Of several calls the one that is heard counts.
    pub fn of(info: &[u8]) -> Self {
        let Some(states) = states(info) else { return Self::Unknown };
        let any = |s: &[u8]| states.iter().any(|x| s.contains(x));
        if states.is_empty() {
            Self::Idle // no call, or disconnecting (8) and ended (9) ones
        } else if any(&[0x03]) {
            Self::Active
        } else if any(&[0x05]) {
            Self::Alerting
        } else if any(&[0x01, 0x04]) {
            Self::Dialing
        } else if any(&[0x06]) {
            Self::Held
        } else if any(&[0x02, 0x07, 0x0a, 0x0b]) {
            Self::Ringing
        } else {
            Self::Unknown
        }
    }
}

/// The states of the calls that are there. None: the list is broken.
fn states(info: &[u8]) -> Option<Vec<u8>> {
    let calls = info.first().and_then(|n| info.get(1..1 + 7 * *n as usize))?;
    // not over-the-air programming (6, 8) and supplementary services (10)
    Some(calls.chunks(7).filter(|c| !matches!(c[2], 0x06 | 0x08 | 0x0a)).map(|c| c[1]).filter(|s| !matches!(s, 0x08 | 0x09)).collect())
}

/// The modem service's side.
#[derive(Default)]
pub struct Teller {
    /// the VM whose call it is, and its state; None: no call
    call: Option<(String, State)>,
    sent: Option<Instant>,
    /// the network's last word, and since when the state is only what the VM asked for
    network: State,
    asked: Option<Instant>,
    /// another call waits, and mship-audio was told so
    waiting: bool,
    /// the VM that was told "unknown": it hears of the end when the network says there is no call
    lost: Option<String>,
}

impl Teller {
    /// A command of the VM that holds the modem, before the modem gets it. The VM may play its side of the call from now on.
    pub fn guest(&mut self, vm: Option<&str>, unit: &[u8]) {
        self.asks(vm, unit, Instant::now(), &send);
    }

    /// All Call Status arrived; `vm` holds the modem.
    pub fn event(&mut self, vm: Option<&str>, info: &[u8]) {
        self.says(vm, State::of(info), &send);
        self.waits(State::waits(info), &send);
    }

    /// Every few seconds: the call goes on.
    pub fn tick(&mut self) {
        self.repeat(Instant::now(), &send);
    }

    /// The modem was taken from the VM, or it is down. The VM may not have noticed yet.
    pub fn over(&mut self) {
        self.forget(&send);
    }

    fn asks(&mut self, vm: Option<&str>, unit: &[u8], now: Instant, send: &dyn Fn(&str)) {
        let c = String::from_utf8_lossy(unit).trim().to_ascii_uppercase();
        let state = match c.strip_prefix("AT") {
            Some("A") if self.network == State::Ringing => State::Answering,
            Some(d) if d.starts_with('D') && !d.starts_with("D*99") && self.network == State::Idle => State::Dialing,
            _ => return,
        };
        if let Some(vm) = vm {
            self.asked = Some(now);
            self.set(vm, state, send);
        }
    }

    /// After the state: the call's VM is known.
    fn waits(&mut self, waiting: bool, send: &dyn Fn(&str)) {
        if let Some((vm, _)) = &self.call
            && waiting != self.waiting
        {
            send(&waits(vm, waiting));
            self.waiting = waiting;
        }
    }

    fn says(&mut self, vm: Option<&str>, s: State, send: &dyn Fn(&str)) {
        if s == State::Idle && let Some(vm) = self.lost.take() {
            send(&message(&vm, s));
        }
        let Some(vm) = vm else { return };
        self.network = s;
        // it still rings while the answer is on its way
        if s == State::Ringing && self.asked.is_some() && self.call.as_ref().is_some_and(|c| c.1 == State::Answering) {
            return;
        }
        self.asked = None;
        self.set(vm, s, send);
    }

    /// The state is lost. Nobody repeats it: the audio service lets the VM's sound back when the VM stopped playing, or when
    /// the network says that there is no call.
    fn forget(&mut self, send: &dyn Fn(&str)) {
        self.waits(false, send);
        if let Some((vm, _)) = self.call.take() {
            send(&message(&vm, State::Unknown));
            self.lost = Some(vm);
        }
        (self.network, self.asked) = (State::Idle, None);
    }

    fn set(&mut self, vm: &str, s: State, send: &dyn Fn(&str)) {
        if self.call.as_ref().map(|(v, s)| (v.as_str(), *s)) == Some((vm, s)) || self.call.is_none() && s == State::Idle {
            return;
        }
        if s == State::Idle || self.call.as_ref().is_some_and(|(v, _)| v != vm) {
            self.waits(false, send);
        }
        self.call = (s != State::Idle).then(|| (vm.to_string(), s));
        self.lost = None;
        self.sent = Some(Instant::now());
        send(&message(vm, s));
    }

    fn repeat(&mut self, now: Instant, send: &dyn Fn(&str)) {
        let Some((vm, s)) = self.call.clone() else { return };
        if self.asked.is_some_and(|t| now.saturating_duration_since(t) >= UNHEARD) {
            // it still rings; or a call was dialed that nobody knows anything of
            self.asked = None;
            return if self.network == State::Ringing { self.set(&vm, State::Ringing, send) } else { self.forget(send) };
        }
        if self.sent.is_none_or(|t| now.saturating_duration_since(t) >= REPEAT) {
            send(&message(&vm, s));
            if self.waiting {
                send(&waits(&vm, true));
            }
            self.sent = Some(now);
        }
    }
}

fn message(vm: &str, s: State) -> String {
    format!("call {vm} {}", s.word())
}

fn waits(vm: &str, yes: bool) -> String {
    format!("call-waiting {vm} {}", if yes { "yes" } else { "no" })
}

/// Never waits: without an audio service (or with a stuck one) the message is lost, and the next repeat says it again.
fn send(m: &str) {
    if let Ok(s) = UnixDatagram::unbound() {
        let _ = s.set_nonblocking(true);
        let _ = s.send_to(m.as_bytes(), AUDIO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// All Call Status with calls in these states.
    fn info(states: &[u8]) -> Vec<u8> {
        let calls = states.iter().enumerate().flat_map(|(i, s)| [i as u8 + 1, *s, 0, 1, 3, 0, 0]);
        [states.len() as u8].into_iter().chain(calls).collect()
    }

    #[test]
    fn of_all_calls_the_one_that_is_heard() {
        for (calls, want) in [
            (&[][..], State::Idle), (&[0x09], State::Idle), (&[0x08], State::Idle), (&[0x01], State::Dialing), (&[0x04], State::Dialing),
            (&[0x05], State::Alerting), (&[0x02], State::Ringing), (&[0x0a], State::Ringing), (&[0x03], State::Active), (&[0x06], State::Held),
            (&[0x03, 0x07], State::Active),   // another one waits
            (&[0x06, 0x03], State::Active),   // swapped
            (&[0x06, 0x05], State::Alerting), // a second one is dialed
            (&[0x06, 0x07], State::Held), (&[0x09, 0x06], State::Held), (&[0x00], State::Unknown), (&[0x55], State::Unknown),
        ] {
            assert_eq!(State::of(&info(calls)), want, "{calls:x?}");
        }
        assert_eq!(State::of(&[1, 1, 3, 0x0a, 1, 3, 0, 0]), State::Idle); // a supplementary service, no call
        assert_eq!(State::of(&[1, 1, 3, 0x09, 1, 3, 0, 0]), State::Active);
        assert_eq!((State::of(&[]), State::of(&info(&[3])[..5])), (State::Unknown, State::Unknown));
        for (s, w) in WORDS {
            assert_eq!((State::parse(w), s.word()), (s, w));
        }
        assert_eq!(State::parse("x"), State::Unknown);
    }

    #[derive(Default)]
    struct Bench(Teller, RefCell<Vec<String>>);
    impl Bench {
        fn did(&mut self, f: impl FnOnce(&mut Teller, &dyn Fn(&str))) -> Vec<String> {
            let said = &self.1;
            f(&mut self.0, &|m: &str| said.borrow_mut().push(m.to_string()));
            self.1.take()
        }
    }

    #[test]
    fn told_at_changes_and_again_while_it_lasts() {
        let mut b = Bench::default();
        let now = Instant::now();
        assert!(b.did(|t, s| { t.says(Some("a"), State::Idle, s); t.repeat(now + REPEAT, s); t.forget(s) }).is_empty());
        assert!(b.did(|t, s| t.says(None, State::Active, s)).is_empty()); // the host has the modem
        assert_eq!(b.did(|t, s| { t.says(Some("a"), State::Ringing, s); t.says(Some("a"), State::Ringing, s); t.says(Some("a"), State::Active, s) }),
                   ["call a ringing", "call a active"]);
        let now = Instant::now();
        assert!(b.did(|t, s| t.repeat(now, s)).is_empty());
        assert_eq!(b.did(|t, s| t.repeat(now + REPEAT, s)), ["call a active"]);
        assert_eq!(b.did(|t, s| { t.says(Some("a"), State::Idle, s); t.repeat(now + REPEAT * 3, s) }), ["call a idle"]);
        assert!(REPEAT * 3 < LOST);
        b.did(|t, s| t.says(Some("a"), State::Active, s));
        assert_eq!(b.did(|t, s| t.forget(s)), ["call a unknown"]); // the modem is gone
        assert!(b.did(|t, s| t.repeat(now + REPEAT * 9, s)).is_empty());
    }

    #[test]
    fn another_call_waits() {
        for (calls, want) in [(&[0x03, 0x07][..], true), (&[0x07, 0x06], true), (&[0x03, 0x02], true), (&[0x05, 0x02], true), (&[0x02], false), (&[0x02, 0x09], false),
                              (&[0x03], false), (&[0x03, 0x06], false), (&[], false)] {
            assert_eq!(State::waits(&info(calls)), want, "{calls:x?}");
        }
        assert!(!State::waits(&info(&[3, 7])[..9]) && !State::waits(&[]));
        let mut b = Bench::default();
        let event = |b: &mut Bench, vm, calls: &[u8]| b.did(|t, s| { t.says(vm, State::of(&info(calls)), s); t.waits(State::waits(&info(calls)), s) });
        assert_eq!(event(&mut b, Some("a"), &[3]), ["call a active"]);
        assert_eq!(event(&mut b, Some("a"), &[3, 7]), ["call-waiting a yes"]);
        assert!(event(&mut b, Some("a"), &[3, 7]).is_empty());
        let now = Instant::now();
        assert_eq!(b.did(|t, s| t.repeat(now + REPEAT, s)), ["call a active", "call-waiting a yes"]);
        assert_eq!(event(&mut b, Some("a"), &[3, 9]), ["call-waiting a no"]);
        assert_eq!(b.did(|t, s| t.repeat(now + REPEAT * 3, s)), ["call a active"]);
        // the first call ends: the second one rings, and waits no more
        event(&mut b, Some("a"), &[3, 7]);
        assert_eq!(event(&mut b, Some("a"), &[2]), ["call a ringing", "call-waiting a no"]);
        event(&mut b, Some("a"), &[3, 7]);
        assert_eq!(event(&mut b, Some("a"), &[]), ["call-waiting a no", "call a idle"]);
        // the modem is gone, or another VM has it
        event(&mut b, Some("a"), &[3, 7]);
        assert_eq!(b.did(|t, s| t.forget(s)), ["call-waiting a no", "call a unknown"]);
        event(&mut b, Some("a"), &[3, 7]);
        assert_eq!(event(&mut b, Some("b"), &[3, 7]), ["call-waiting a no", "call b active", "call-waiting b yes"]);
        assert!(b.did(|t, s| t.waits(true, s)).is_empty());
        // nobody has it
        let mut b = Bench::default();
        assert!(event(&mut b, None, &[3, 7]).is_empty());
    }

    #[test]
    fn a_lost_call_ends_when_the_network_says_so() {
        let mut b = Bench::default();
        let lose = |b: &mut Bench| b.did(|t, s| { t.says(Some("a"), State::Active, s); t.forget(s) });
        assert_eq!(lose(&mut b), ["call a active", "call a unknown"]);
        assert_eq!(b.did(|t, s| { t.says(Some("a"), State::Idle, s); t.says(Some("a"), State::Idle, s) }), ["call a idle"]); // once
        lose(&mut b);
        assert_eq!(b.did(|t, s| t.says(None, State::Idle, s)), ["call a idle"]); // the VM lost the modem meanwhile
        lose(&mut b);
        assert_eq!(b.did(|t, s| { t.says(Some("a"), State::Active, s); t.says(Some("a"), State::Idle, s) }), ["call a active", "call a idle"]); // it went on
        // lost twice in a row: said once, and the end still comes
        lose(&mut b);
        assert_eq!(b.did(|t, s| { t.forget(s); t.says(Some("a"), State::Idle, s) }), ["call a idle"]);
    }

    #[test]
    fn before_the_network_knows() {
        let mut b = Bench::default();
        let now = Instant::now();
        assert!(b.did(|t, s| { t.asks(Some("a"), b"AT+CLCC\r", now, s); t.asks(Some("a"), b"ATD*99***1#\r", now, s); t.asks(Some("a"), b"ATA\r", now, s) }).is_empty());
        assert_eq!(b.did(|t, s| t.asks(Some("a"), b"ATD+15550100;\r", now, s)), ["call a dialing"]);
        assert!(b.did(|t, s| t.says(Some("a"), State::Dialing, s)).is_empty());
        assert_eq!(b.did(|t, s| t.says(Some("a"), State::Idle, s)), ["call a idle"]);
        // answered: it rings a little longer at the network
        b.did(|t, s| t.says(Some("a"), State::Ringing, s));
        assert_eq!(b.did(|t, s| t.asks(Some("a"), b"ATA\r", now, s)), ["call a answering"]);
        assert!(b.did(|t, s| t.says(Some("a"), State::Ringing, s)).is_empty());
        assert_eq!(b.did(|t, s| t.says(Some("a"), State::Active, s)), ["call a active"]);
        b.did(|t, s| t.says(Some("a"), State::Idle, s));
        // the answer came to nothing: it rings again; the dialing too
        b.did(|t, s| { t.says(Some("a"), State::Ringing, s); t.asks(Some("a"), b"ATA\r", now, s) });
        assert_eq!(b.did(|t, s| t.repeat(now + UNHEARD, s)), ["call a ringing"]);
        b.did(|t, s| { t.says(Some("a"), State::Idle, s); t.asks(Some("a"), b"ATD+15550100;\r", now, s) });
        assert_eq!(b.did(|t, s| t.repeat(now + UNHEARD, s)), ["call a unknown"]);
    }
}
