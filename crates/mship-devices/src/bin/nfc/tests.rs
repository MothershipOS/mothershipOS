use super::*;
use crate::sim::{Sim, State, found, ntf};

/// A guest, the controller and a simulated chip; the time is ours.
struct Rig {
    n: Nfcc,
    chip: Sim,
    /// what the guest got
    got: Vec<Vec<u8>>,
    now: Instant,
    /// opening the chip fails
    broken: bool,
}

const RESET: &[u8] = &[0x20, 0, 1, 1];
const INIT: &[u8] = &[0x20, 1, 2, 0, 0];
/// T2T frame, ISO-DEP in both modes, and a proprietary mapping
const MAP: &[u8] = &[0x21, 0, 10, 3, 2, 1, 1, 4, 3, 2, 0x80, 1, 0x80];
/// poll A, B, F, V, active A, listen A, B
const DISCOVER: &[u8] = &[0x21, 3, 15, 7, 0, 1, 1, 1, 2, 1, 6, 1, 3, 1, 0x80, 1, 0x81, 1];
const STOP: &[u8] = &[0x21, 6, 1, 0];

impl Rig {
    fn new(version: u8) -> Self {
        Self { n: Nfcc::new(Guest::default()), chip: Sim::new(version), got: vec![], now: Instant::now(), broken: false }
    }

    fn run(&mut self, out: Vec<Out>) {
        let mut todo: VecDeque<Out> = out.into();
        loop {
            while let Some(o) = todo.pop_front() {
                let more = match o {
                    Out::Guest(p) => {
                        assert_eq!(p.len(), 3 + p[2] as usize);
                        self.got.push(p);
                        vec![]
                    }
                    Out::Chip(p) => {
                        self.chip.packet(&p);
                        vec![]
                    }
                    Out::On => {
                        self.chip.power(!self.broken);
                        self.n.powered(if self.broken { Err("no chip".into()) } else { Ok(()) }, self.now)
                    }
                    Out::Off => {
                        self.chip.power(false);
                        vec![]
                    }
                };
                todo.extend(more);
            }
            let Some(p) = self.chip.out.pop_front() else { return };
            todo.extend(self.n.chip_says(&p, self.now));
        }
    }

    /// What the guest gets for it.
    fn say(&mut self, p: &[u8]) -> Vec<Vec<u8>> {
        self.got.clear();
        let o = self.n.guest_says(p.to_vec(), self.now);
        self.run(o);
        std::mem::take(&mut self.got)
    }

    fn wait(&mut self, d: Duration) -> Vec<Vec<u8>> {
        self.got.clear();
        self.now += d;
        let o = self.n.tick(self.now);
        self.run(o);
        std::mem::take(&mut self.got)
    }

    fn attach(&mut self) {
        let o = self.n.attach(self.now);
        self.run(o);
    }

    fn detach(&mut self) -> Vec<Vec<u8>> {
        self.got.clear();
        let o = self.n.detach(self.now);
        self.run(o);
        std::mem::take(&mut self.got)
    }

    /// As Android starts.
    fn start(&mut self) {
        assert_eq!(self.say(RESET), [vec![0x40, 0, 1, 0], vec![0x60, 0, 5, 2, 1, 0x20, 0, 0]]);
        let init = self.say(INIT);
        assert_eq!((init[0][3], &init[0][16..]), (0, &[3, 1, 0, 2, 0, 3, 0][..]));
        assert_eq!(self.say(MAP), [[0x41, 0, 1, 0]]);
        assert_eq!(self.say(DISCOVER), [[0x41, 3, 1, 0]]);
    }

    fn tag(&mut self, interface: u8, protocol: u8) -> Vec<Vec<u8>> {
        self.got.clear();
        self.chip.tag(interface, protocol);
        self.run(vec![]);
        std::mem::take(&mut self.got)
    }

    fn chip_says(&mut self, p: Vec<u8>) -> Vec<Vec<u8>> {
        self.got.clear();
        self.chip.out.push_back(p);
        self.run(vec![]);
        std::mem::take(&mut self.got)
    }
}

#[test]
fn an_empty_slot_answers_and_the_chip_stays_off() {
    let mut r = Rig::new(0x20);
    r.start();
    assert_eq!((r.chip.state, r.chip.seen.len()), (State::Off, 0));
    assert_eq!(r.n.guest_state(), "polling");
    // no NFCEE, no capabilities, and stopping works
    assert_eq!(r.say(&[0x22, 0, 0]), [vec![0x42, 0, 2, 0, 0]]);
    assert_eq!(r.say(&[0x2f, 12, 1, 0]), [vec![0x4f, 12, 5, 0, 0, 0, 0, 0]]);
    assert_eq!(r.say(STOP), [[0x41, 6, 1, 0]]);
    assert_eq!(r.n.guest_state(), "off");
    assert_eq!(r.n.next(), None, "an empty slot wakes nobody");
}

/// Android's NFC start waits for each of these answers, the first time and with a session it knows.
#[test]
fn the_hci_network_is_there_and_empty() {
    let mut r = Rig::new(0x20);
    r.attach();
    r.say(RESET);
    let init = r.say(INIT);
    assert_eq!((init[0][4] & 8, &init[0][12..14]), (8, &[255, 1][..]), "a network, packets of 255, one at a time");
    let mut hci = |p: &[u8], want: &[u8]| {
        let got = r.say(&[&[1, 0, p.len() as u8], p].concat());
        assert_eq!(got, [vec![0x60, 6, 3, 1, 1, 1], [&[1, 0, want.len() as u8], want].concat()], "{p:02x?}");
    };
    let id = [1, 2, 3, 4, 5, 6, 7, 8];
    hci(&[0x81, 3], &[0x81, 0x80, 0]);
    hci(&[0x81, 2, 1], &[&[0x81, 0x80][..], &[0xff; 8]].concat());
    hci(&[0x81, 0x14, 0, 0], &[0x81, 0x80]);
    hci(&[0x81, 3], &[0x81, 0x80, 0]);
    hci(&[&[0x81, 1, 1][..], &id].concat(), &[0x81, 0x80]);
    hci(&[0x81, 1, 3, 2, 0xc0, 3], &[0x81, 0x80]);
    hci(&[0x81, 2, 4], &[0x81, 0x80, 0, 1]);
    // no pipe to anybody: there is nobody
    hci(&[0x81, 0x10, 0x41, 2, 0x41], &[0x81, 0x87]);
    // the next start of its NFC finds the session again, a new guest doesn't
    r.say(RESET);
    let get: &[u8] = &[1, 0, 3, 0x81, 2, 1];
    assert_eq!(r.say(get)[1][5..], id);
    let o = r.n.restarted();
    r.run(o);
    assert_eq!(r.say(get)[1][5..], [0xff; 8]);
    assert_eq!((r.chip.state, r.chip.seen.len()), (State::Off, 0), "none of it is the chip's");
}

#[test]
fn only_what_is_allowed_reaches_the_chip() {
    for version in [0x10, 0x20] {
        let mut r = Rig::new(version);
        r.attach();
        assert_eq!(r.chip.state, State::Off, "nobody polls yet");
        r.say(RESET);
        r.say(INIT);
        // TOTAL_DURATION and a poll parameter, a listen one, NXP's own in the EEPROM (A0 0E: supply settings)
        assert_eq!(r.say(&[0x20, 2, 16, 4, 0, 2, 0xe8, 3, 0x21, 1, 0, 0x32, 1, 0x60, 0xa0, 3, 0x0e, 1, 1]), [vec![0x40, 2, 2, 0, 0]]);
        r.say(MAP);
        r.say(DISCOVER);
        assert_eq!(r.chip.state, State::Polling);
        assert_eq!(r.chip.told(0, 2), [&[2, 0, 2, 0xe8, 3, 0x21, 1, 0]]);
        assert_eq!(r.chip.told(1, 0), [&[2, 2, 1, 1, 4, 1, 2]], "poll mode, standard protocols");
        assert_eq!(r.chip.told(1, 3), [&[4, 0, 1, 1, 1, 2, 1, 6, 1]], "no listen mode");
        let before = r.chip.seen.len();
        // firmware download, NXP and Android commands, NFCEE, connections, HCI and other data, routing, unknown ones
        for p in [&[0x2f, 0, 1, 1][..], &[0x2f, 2, 0], &[0x2f, 12, 2, 2, 1], &[0x22, 1, 2, 0x81, 1], &[0x20, 4, 2, 3, 0], &[0x20, 5, 1, 1],
                  &[1, 0, 2, 0x81, 3], &[0, 0, 1, 0x30], &[0x21, 1, 3, 0, 0, 0], &[0x21, 9, 0], &[0x23, 0, 0], &[0x20, 9, 1, 1], &[0x30, 2, 1, 0]] {
            for g in r.say(p) {
                let hci = p[0] == 1 && (g[0] == 1 || g[..2] == [0x60, 6]);
                assert!(hci || g[0] >> 5 == 2 && g[1] == p[1], "{p:02x?} -> {g:02x?}");
            }
        }
        assert_eq!(r.chip.seen.len(), before);
        assert_eq!(r.chip.state, State::Polling);
    }
}

#[test]
fn every_command_gets_one_answer() {
    // Android takes a missing one for a crash; too short ones, too
    let mut r = Rig::new(0x20);
    r.attach();
    for gid in 0..16u8 {
        for oid in 0..64u8 {
            for b in [&[][..], &[0], &[0xff], &[1, 0], &[2, 3, 4], &[9; 200]] {
                let p = [&[0x20 | gid, oid, b.len() as u8], b].concat();
                let got = r.say(&p);
                let answers: Vec<_> = got.iter().filter(|g| g[0] >> 5 == 2).collect();
                assert_eq!(answers.len(), 1, "{p:02x?} -> {got:02x?}");
                assert_eq!((answers[0][0] & 15, answers[0][1]), (gid, oid));
            }
        }
    }
}

#[test]
fn a_tag_is_read_and_leaves() {
    for version in [0x10, 0x20] {
        let mut r = Rig::new(version);
        r.start();
        r.attach();
        assert_eq!(r.chip.state, State::Polling, "attached while the guest polls: it isn't restarted");
        assert!(r.got.iter().all(|p| p[0] >> 5 != 3), "{:02x?}", r.got);
        let t = r.tag(1, 2);
        assert_eq!((t.len(), &t[0][..6]), (1, &[0x61, 5, 20, 1, 1, 2][..]));
        assert_eq!(r.n.chip_state(), "tag");
        assert_eq!(r.say(&[0, 0, 2, 0x30, 0]), [vec![0x60, 6, 3, 1, 0, 1], vec![0, 0, 2, 0x30, 0]]);
        // to discovery; then it is taken away by itself
        assert_eq!(r.say(&[0x21, 6, 1, 3]), [vec![0x41, 6, 1, 0], vec![0x61, 6, 2, 3, 0]]);
        r.tag(1, 2);
        r.chip.state = State::Polling;
        assert_eq!(r.chip_says(ntf(1, 6, &[3, 2])), [[0x61, 6, 2, 3, 2]]);
        assert_eq!(r.n.chip_state(), "polling");
        assert_eq!(r.say(STOP), [[0x41, 6, 1, 0]]);
        assert_eq!(r.n.tags, 2);
        // power goes a little later
        assert_eq!(r.chip.state, State::Idle);
        r.wait(LINGER);
        assert_eq!((r.chip.state, r.n.next()), (State::Off, None));
    }
}

#[test]
fn presence_check_with_and_without_one_in_the_chip() {
    for version in [0x10, 0x20] {
        let mut r = Rig::new(version);
        r.start();
        r.attach();
        r.tag(2, 4);
        let r1 = r.say(&[0x21, 16, 0]);
        assert_eq!(r1, [vec![0x41, 16, 1, 0], vec![0x61, 16, 1, 0]], "NCI {version:02x}");
        // the guest's credits still count
        assert_eq!(r.say(&[0, 0, 1, 0xaa]).len(), 2);
    }
    // the tag is gone and says nothing
    let mut r = Rig::new(0x10);
    r.start();
    r.attach();
    r.tag(2, 4);
    r.chip.dead = true;
    assert_eq!(r.say(&[0x21, 16, 0]), [[0x41, 16, 1, 0]]);
    assert_eq!(r.wait(PRESENCE), [[0x61, 16, 1, FAILED]]);
}

#[test]
fn several_tags_and_the_makers_own_protocols() {
    let mut r = Rig::new(0x10);
    r.start();
    r.attach();
    r.chip.state = State::Select;
    assert_eq!(r.chip_says(found(1, 0x80, 2))[0][4], 0, "MIFARE Classic is undetermined for the guest");
    assert_eq!(r.chip_says(found(2, 4, 0))[0][4], 4);
    // a proprietary interface isn't there to choose
    assert_eq!(r.say(&[0x21, 4, 3, 1, 0, 0x80]), [[0x41, 4, 1, SYNTAX]]);
    let g = r.say(&[0x21, 4, 3, 1, 0, 1]);
    assert_eq!(r.chip.told(1, 4), [[1, 0x80, 1]], "the chip knows it by its own number");
    assert_eq!((g[0].as_slice(), g[1][5]), (&[0x41, 4, 1, 0][..], 0));
}

#[test]
fn released_at_once_in_every_state() {
    // with a tag: for the guest it was taken away
    let mut r = Rig::new(0x20);
    r.start();
    r.attach();
    r.tag(1, 2);
    assert_eq!(r.detach(), [[0x61, 6, 2, 3, LINK_LOSS]]);
    assert_eq!((r.chip.state, r.n.guest_state()), (State::Off, "polling"));
    assert_eq!(r.say(&[0, 0, 1, 1]), Vec::<Vec<u8>>::new());
    // lent again: it polls again, without the guest
    r.attach();
    assert_eq!(r.chip.state, State::Polling);
    // polling: the guest notices nothing
    assert!(r.detach().is_empty());
    assert_eq!(r.say(STOP), [[0x41, 6, 1, 0]]);
    r.attach();
    assert_eq!(r.chip.state, State::Off);
    // while the guest waits for the chip's answer: it gets one
    r.say(DISCOVER);
    r.tag(1, 2);
    r.chip.dead = true;
    assert!(r.say(STOP).is_empty());
    assert_eq!(r.detach(), [vec![0x41, 6, 1, 0], vec![0x61, 6, 2, 0, 0]]);
    assert_eq!(r.n.guest_state(), "off");
    // while it chooses
    let mut r = Rig::new(0x20);
    r.start();
    r.attach();
    r.chip.state = State::Select;
    r.chip_says(found(1, 4, 0));
    assert!(r.detach().is_empty());
    assert_eq!(r.say(&[0x21, 4, 3, 1, 4, 2]), [vec![0x41, 4, 1, 0], vec![0x60, 7, 1, ACTIVATION_FAILED]]);
    assert_eq!(r.say(STOP), [[0x41, 6, 1, 0]]);
}

#[test]
fn polls_only_while_the_guest_wants_it() {
    let mut r = Rig::new(0x20);
    r.start();
    r.attach();
    // the screen goes off: Android leaves discovery on and turns polling off in CON_DISCOVERY_PARAM
    assert_eq!(r.say(&[0x20, 9, 1, 1]), [[0x40, 9, 1, 0]]);
    assert_eq!(r.say(&[0x20, 2, 4, 1, 2, 1, 2]), [vec![0x40, 2, 2, 0, 0]]);
    assert_eq!((r.chip.state, r.n.guest_state()), (State::Off, "on, not polling"));
    assert_eq!(r.n.next(), None);
    assert_eq!(r.say(&[0x20, 3, 2, 1, 2]), [vec![0x40, 3, 5, 0, 1, 2, 1, 2]]);
    r.say(&[0x20, 2, 4, 1, 2, 1, 3]);
    assert_eq!(r.chip.state, State::Polling);
    // only listening (host card emulation): nothing to do for the chip
    r.say(STOP);
    r.wait(LINGER);
    assert_eq!(r.say(&[0x21, 3, 5, 2, 0x80, 1, 0x81, 1]), [[0x41, 3, 1, 0]]);
    assert_eq!(r.chip.state, State::Off);
}

#[test]
fn a_chip_that_fails_is_tried_again() {
    let mut r = Rig::new(0x20);
    r.start();
    r.chip.dead = true;
    r.attach();
    assert_eq!(r.n.chip_state(), "starting");
    r.wait(ANSWER);
    assert_eq!((r.n.chip_state(), r.chip.state), ("off", State::Off));
    assert!(r.n.error.contains("didn't answer"), "{}", r.n.error);
    // the guest is still served
    assert_eq!(r.say(STOP), [[0x41, 6, 1, 0]]);
    r.say(DISCOVER);
    assert_eq!(r.n.chip_state(), "off", "not before its time");
    r.chip.dead = false;
    r.wait(Duration::from_secs(1));
    assert_eq!((r.n.chip_state(), r.n.error.as_str()), ("polling", ""));
    // it resets itself with a tag on it
    r.tag(1, 2);
    assert_eq!(r.chip_says(ntf(0, 0, &[0, 0, 0x20, 4, 0])), [[0x61, 6, 2, 3, LINK_LOSS]]);
    assert_eq!(r.n.chip_state(), "off");
    r.wait(Duration::from_secs(1));
    assert_eq!(r.n.chip_state(), "polling");
    // not there at all; longer and longer, never more than half a minute
    r.broken = true;
    let o = r.n.chip_gone("read error", r.now);
    r.run(o);
    for _ in 0..8 {
        let t = r.n.next().unwrap().duration_since(r.now);
        assert!(t <= Duration::from_secs(RETRY_MAX));
        r.wait(t);
    }
    assert_eq!(r.n.error, "no chip");
    // refuses to poll
    r.broken = false;
    r.chip.refuses = Some((1, 3));
    r.wait(Duration::from_secs(RETRY_MAX));
    assert!(r.n.error.contains("refused command 01 03"), "{}", r.n.error);
    assert_eq!(r.chip.state, State::Off);
}

#[test]
fn a_reset_ends_everything_and_a_service_restart_nothing() {
    let mut r = Rig::new(0x20);
    r.start();
    r.say(&[0x20, 2, 5, 1, 0, 2, 0xe8, 3]);
    r.attach();
    r.tag(1, 2);
    // the service comes back under the running guest
    let saved = serde_json::to_string(&r.n.guest).unwrap();
    let mut s = Rig::new(0x20);
    s.n = Nfcc::new(serde_json::from_str(&saved).unwrap());
    let o = s.n.resume(s.now);
    s.run(o);
    assert_eq!(s.got, [[0x61, 6, 2, 3, LINK_LOSS]]);
    s.attach();
    assert_eq!(s.chip.state, State::Polling);
    assert_eq!(s.chip.told(0, 2), [[1, 0, 2, 0xe8, 3]]);
    // the guest's own reset, with a tag
    assert_eq!(r.say(&[0x20, 0, 1, 0])[1], [0x60, 0, 5, 2, 0, 0x20, 0, 0]);
    assert_eq!((r.chip.state, r.n.guest_state()), (State::Off, "off"));
    assert_eq!(r.say(&[0x20, 3, 2, 1, 0]), [vec![0x40, 3, 6, 0, 1, 0, 2, 0xe8, 3]]);
    r.say(RESET);
    assert_eq!(r.say(&[0x20, 3, 2, 1, 0]), [vec![0x40, 3, 4, 9, 1, 0, 0]]);
}

#[test]
fn the_chips_words_about_itself() {
    for (version, maker) in [(0x20, vec![4, 0x61, 1, 0x11, 2]), (0x10, vec![0x51, 0x11, 2])] {
        let mut r = Rig::new(version);
        r.start();
        r.attach();
        let v = r.n.version.clone().unwrap();
        assert_eq!(v.0, version);
        assert!(v.1.ends_with(&maker), "{v:02x?}");
    }
}

#[test]
fn packets_from_a_stream() {
    let mut b = [RESET, &[0, 0, 2, 1, 2], &[0x20, 1]].concat();
    assert_eq!(split(&mut b).unwrap(), [RESET.to_vec(), vec![0, 0, 2, 1, 2]]);
    assert_eq!(b, [0x20, 1]);
    assert_eq!(split(&mut vec![0x60, 0, 0]), Err(0x60), "a guest sends no notification");
}

#[test]
fn a_sleep_of_the_phone_is_no_fault() {
    let mut r = Rig::new(0x10);
    r.start();
    r.attach();
    r.tag(1, 2);
    assert_eq!(r.n.chip_state(), "tag");
    r.got.clear();
    // the driver turned it off
    r.chip.power(false);
    let o = r.n.chip_slept(r.now);
    r.run(o);
    assert_eq!(r.got, [[0x61, 6, 2, 3, LINK_LOSS]]);
    assert_eq!((r.n.chip_state(), r.chip.state, r.n.error.as_str()), ("polling", State::Polling, ""));
}
