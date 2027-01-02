use super::*;

const P: &str = "DSI-1";
const X: &str = "DP-1";
const HOME: Peer = Peer { root: false, home: true };
const VM: Peer = Peer { root: false, home: false };
const ROOT: Peer = Peer { root: true, home: false };

/// What a display has on it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Shows {
    #[default]
    Nothing,
    Black,
    Note,
    /// of this lease's holder
    Theirs(u32),
}

#[derive(Default)]
struct Fake {
    monitor: bool,
    leases: BTreeMap<u32, String>,
    next: u32,
    lit: BTreeMap<String, bool>,
    shows: BTreeMap<String, Shows>,
    refuse_lease: bool,
    refuse_mode: bool,
}

impl Pipes for Fake {
    fn outputs(&mut self) -> Vec<(String, bool)> {
        vec![(P.into(), true), (X.into(), self.monitor)]
    }
    fn lease(&mut self, output: &str) -> Result<(u32, OwnedFd), String> {
        if self.refuse_lease {
            return Err("busy".into());
        }
        assert!(!self.leases.values().any(|o| o == output), "{output} is lent twice");
        self.next += 1;
        self.leases.insert(self.next, output.into());
        Ok((self.next, std::fs::File::open("/dev/null").unwrap().into()))
    }
    fn revoke(&mut self, id: u32) {
        self.leases.remove(&id);
    }
    fn alive(&mut self, id: u32) -> bool {
        self.leases.contains_key(&id)
    }
    fn own(&mut self, output: &str, note: Option<&str>) -> Result<(), String> {
        if self.refuse_mode {
            return Err("EBUSY".into());
        }
        self.lit.insert(output.into(), true);
        self.shows.insert(output.into(), if note.is_some() { Shows::Note } else { Shows::Black });
        Ok(())
    }
    fn off(&mut self, output: &str) -> Result<(), String> {
        self.lit.insert(output.into(), false);
        self.shows.insert(output.into(), Shows::Nothing);
        Ok(())
    }
    fn light(&mut self, output: &str, on: bool) -> Result<(), String> {
        self.lit.insert(output.into(), on);
        Ok(())
    }
    fn lit(&mut self, output: &str) -> bool {
        self.lit.get(output).copied().unwrap_or(false)
    }
}

/// The owner, its clock, and the programs at the other end.
struct Phone {
    o: Owner<Fake>,
    t: f64,
    /// each connection's leases, as it was told
    has: BTreeMap<Conn, BTreeMap<String, u32>>,
    killed: Vec<Conn>,
    answers: Vec<(Conn, Say)>,
    dark: Vec<String>,
    /// so often the backlight was asked for
    lights: u32,
}

impl Phone {
    fn new() -> Phone {
        let mut p = Phone { o: Owner::new(Fake { monitor: true, ..Fake::default() }, P, None, 0.0), t: 0.0, has: BTreeMap::new(), killed: vec![], answers: vec![], dark: vec![], lights: 0 };
        p.done();
        p
    }

    /// Hears what was decided, as the programs would.
    fn done(&mut self) {
        for o in self.o.take() {
            match o {
                Out::Say(c, Say::Lease { output, id, .. }, fd) => {
                    assert!(fd.is_some());
                    self.has.entry(c).or_default().insert(output, id);
                }
                Out::Say(c, Say::Gone { output }, _) => {
                    self.has.entry(c).or_default().remove(&output);
                }
                Out::Say(c, say, _) => self.answers.push((c, say)),
                // as main.rs does it
                Out::Dark(o) => {
                    self.o.hear(0, Ask::Power { output: o.clone(), on: false }, None, ROOT, self.t);
                    self.dark.push(o);
                }
                Out::Light => self.lights += 1,
                Out::Kill(c) => {
                    self.killed.push(c);
                    self.has.remove(&c);
                }
            }
        }
    }

    fn say(&mut self, c: Conn, ask: Ask, peer: Peer) {
        self.o.hear(c, ask, None, peer, self.t);
        self.done();
    }

    fn want(&mut self, c: Conn, who: &str, output: &str) {
        self.say(c, Ask::Want { who: who.into(), output: output.into(), have: None }, if who == UI { HOME } else { VM });
    }

    /// Its first picture.
    fn show(&mut self, c: Conn, output: &str) {
        if let Some(id) = self.has.get(&c).and_then(|h| h.get(output)).copied() {
            self.o.pipes.shows.insert(output.into(), Shows::Theirs(id));
            self.say(c, Ask::Shown { output: output.into() }, VM);
        }
    }

    fn front(&mut self, output: &str, who: Option<&str>) {
        self.say(99, Ask::Front { output: output.into(), who: who.map(Into::into) }, ROOT);
    }

    fn power(&mut self, on: bool) -> Option<String> {
        self.say(99, Ask::Power { output: P.into(), on }, ROOT);
        match self.answers.pop() {
            Some((99, Say::Done { error })) => error,
            a => panic!("{a:?}"),
        }
    }

    /// Killed, crashed or ended: all the same.
    fn dies(&mut self, c: Conn) {
        self.has.remove(&c);
        self.o.gone(c, self.t);
        self.done();
    }

    fn later(&mut self, s: f64) {
        let end = self.t + s;
        while let Some(t) = self.o.due().filter(|t| *t <= end) {
            self.t = t.max(self.t);
            self.o.tick(self.t);
            self.done();
        }
        self.t = end;
        self.o.tick(self.t);
        self.done();
    }

    /// The owner itself: systemd kept the card, the connections are gone.
    fn owner_dies(&mut self) {
        let text = self.o.save();
        let pipes = std::mem::take(&mut self.o.pipes);
        self.o = Owner::new(pipes, P, Some(&text), self.t);
        self.done();
    }

    /// A program notices that, and says what it has.
    fn back(&mut self, c: Conn, who: &str, output: &str) {
        let have = self.has.get(&c).and_then(|h| h.get(output)).copied();
        self.say(c, Ask::Want { who: who.into(), output: output.into(), have }, if who == UI { HOME } else { VM });
    }

    fn lent(&mut self, output: &str) -> Option<String> {
        self.o.state().output(output).unwrap().lent.clone()
    }

    fn shows(&self, output: &str) -> Shows {
        self.o.pipes.shows.get(output).copied().unwrap_or_default()
    }

    /// What has to be true whatever happened.
    fn sane(&mut self) {
        let s = self.o.state();
        for o in &s.outputs {
            let leases = self.o.pipes.leases.iter().filter(|(_, x)| **x == o.name).count();
            assert_eq!(leases, o.lent.is_some() as usize, "{s:?}");
            assert!(o.lent.is_none() || o.lent == o.front, "{s:?}");
            let held: Vec<_> = self.has.iter().filter(|(_, h)| h.contains_key(&o.name)).collect();
            assert!(held.len() <= 1, "two believe they have {}: {held:?}", o.name);
            if let Shows::Theirs(id) = self.shows(&o.name) {
                assert!(self.o.pipes.leases.contains_key(&id), "{}: a picture of somebody who is gone", o.name);
            }
        }
    }
}

/// UI on 1, VM "a" on 2, VM "b" on 3.
fn phone() -> Phone {
    let mut p = Phone::new();
    p.want(1, UI, P);
    p.show(1, P);
    p.want(2, "a", P);
    p.want(3, "b", P);
    p
}

#[test]
fn the_panel_goes_to_a_vm_and_back() {
    let mut p = phone();
    assert_eq!(p.lent(P).as_deref(), Some(UI));
    p.front(P, Some("a"));
    assert_eq!((p.lent(P).as_deref(), p.shows(P)), (Some("a"), Shows::Black));
    assert!(p.has[&1].is_empty() && p.has[&2].contains_key(P));
    p.show(2, P);
    // straight to the other one
    p.front(P, Some("b"));
    assert_eq!(p.lent(P).as_deref(), Some("b"));
    p.front(P, None);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
    p.sane();
    // said twice: nothing happens
    let before = p.o.pipes.next;
    p.front(P, None);
    assert_eq!(p.o.pipes.next, before);
}

#[test]
fn only_root_gives_orders_and_only_the_home_screen_is_the_home_screen() {
    let mut p = phone();
    for (ask, peer) in [(Ask::Front { output: P.into(), who: Some("a".into()) }, VM), (Ask::Power { output: P.into(), on: false }, VM), (Ask::Power { output: P.into(), on: true }, HOME)] {
        p.say(2, ask, peer);
        assert_eq!(p.answers.pop().unwrap(), (2, Say::Done { error: Some("only root may do that".into()) }));
    }
    // a presenter that says it is the home screen, or that just asks
    p.say(2, Ask::Want { who: UI.into(), output: P.into(), have: Some(1) }, VM);
    p.say(1, Ask::Want { who: "a".into(), output: P.into(), have: None }, HOME);
    assert!(p.lent(P).as_deref() == Some(UI) && p.has[&1].contains_key(P) && !p.has.get(&2).is_some_and(|h| !h.is_empty()));
    p.sane();
}

#[test]
fn a_vm_whose_presenter_ends_leaves_the_home_screen() {
    let mut p = phone();
    p.front(P, Some("a"));
    p.show(2, P);
    p.dies(2);
    assert_eq!((p.lent(P), p.shows(P), p.o.pipes.lit(P)), (None, Shows::Black, true));
    // one that is started again in time goes on
    p.later(COME - 1.0);
    p.want(4, "a", P);
    assert_eq!(p.lent(P).as_deref(), Some("a"));
    p.dies(4);
    p.later(COME + 0.1);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
    // also when it never had one
    p.dies(3);
    p.front(P, Some("b"));
    p.later(COME + 0.1);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
}

#[test]
fn a_home_screen_that_crashes_comes_back() {
    let mut p = phone();
    for c in 10..20 {
        p.dies(if c == 10 { 1 } else { c - 1 });
        assert!(p.shows(P) == Shows::Black && p.o.pipes.lit(P));
        p.later(2.0);
        p.want(c, UI, P);
        p.show(c, P);
        assert_eq!(p.lent(P).as_deref(), Some(UI));
    }
    // behind a VM nobody notices
    p.front(P, Some("a"));
    p.dies(19);
    p.later(100.0);
    assert!(p.lent(P).as_deref() == Some("a") && p.killed.is_empty());
}

#[test]
fn a_home_screen_that_shows_nothing_is_ended_three_times_and_then_there_is_a_note() {
    let mut p = Phone::new();
    p.want(1, UI, P);
    p.later(SHOW + 1.0);
    assert!(p.killed.is_empty(), "the first start takes longer");
    p.later(FIRST - SHOW);
    assert_eq!(p.killed, [1]);
    for c in 2..=3 {
        p.dies(c - 1);
        p.want(c, UI, P);
        p.later(FIRST + 1.0);
    }
    assert_eq!((p.killed.clone(), p.shows(P)), (vec![1, 2, 3], Shows::Note));
    // the next one waits: no loop
    p.dies(3);
    p.want(4, UI, P);
    p.later(3600.0);
    assert!(p.lent(P).is_none() && p.killed.len() == 3 && p.shows(P) == Shows::Note);
    // a VM can be shown meanwhile, and the note is there again after it
    p.want(5, "a", P);
    p.front(P, Some("a"));
    assert_eq!(p.lent(P).as_deref(), Some("a"));
    p.front(P, None);
    assert_eq!((p.lent(P), p.shows(P)), (None, Shows::Note));
    // off and on: it gets another chance, and this time it works
    p.power(false);
    p.power(true);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
    p.show(4, P);
    p.later(1000.0);
    assert!(p.killed.len() == 3 && p.lent(P).as_deref() == Some(UI));
}

#[test]
fn a_home_screen_that_crashes_before_its_picture_counts_too() {
    let mut p = Phone::new();
    for c in 1..=3 {
        p.want(c, UI, P);
        p.dies(c);
    }
    assert_eq!(p.lights, 1, "none of them lit the panel");
    p.want(4, UI, P);
    p.later(20.0);
    assert_eq!((p.lent(P), p.shows(P), p.lights), (None, Shows::Note, 1));
}

#[test]
fn a_home_screen_that_never_comes_is_told_on_the_panel() {
    let mut p = Phone::new();
    p.later(ABSENT - 1.0);
    assert_eq!((p.shows(P), p.lights), (Shows::Black, 0));
    p.later(2.0);
    assert_eq!((p.shows(P), p.lights), (Shows::Note, 1));
    // off and on, by hand or after it went dark by itself: it is there at once
    for off in [1.0, READ + 1.0] {
        p.later(off);
        p.power(false);
        p.power(true);
        assert_eq!(p.shows(P), Shows::Note);
    }
    // late is better than never
    p.want(1, UI, P);
    p.show(1, P);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
}

#[test]
fn nobody_is_ended_while_the_panel_is_off() {
    let mut p = phone();
    assert_eq!(p.power(false), None);
    assert!(!p.o.pipes.lit(P) && p.lent(P).as_deref() == Some(UI));
    p.later(3600.0);
    assert!(p.killed.is_empty() && p.o.due().is_none());
    p.power(true);
    assert!(p.o.pipes.lit(P) && p.shows(P) == Shows::Theirs(1));
    // on again it has to show something
    p.later(SHOW + 1.0);
    assert_eq!(p.killed, [1]);
}

#[test]
fn a_picture_that_was_on_its_way_leaves_the_panel_dark() {
    let mut p = phone();
    p.power(false);
    p.o.pipes.lit.insert(P.into(), true); // its first commit lights the panel
    assert!(!p.o.state().output(P).unwrap().on, "nobody hears that it is lit");
    p.say(1, Ask::Shown { output: P.into() }, HOME);
    assert!(!p.o.pipes.lit[P] && !p.o.state().output(P).unwrap().shown);
}

#[test]
fn the_home_screen_is_told_before_its_panel_goes_dark() {
    let mut p = phone();
    p.o.going_dark(P);
    p.done();
    assert_eq!(p.answers.pop(), Some((1, Say::Power { output: P.into(), on: false })));
    assert!(p.o.pipes.lit[P]);
}

#[test]
fn the_home_screens_timeout_works_without_mothershipd() {
    let mut p = phone();
    p.say(5, Ask::Power { output: P.into(), on: false }, VM);
    assert!(p.o.pipes.lit[P]);
    p.say(5, Ask::Power { output: P.into(), on: false }, HOME);
    assert!(!p.o.pipes.lit[P]);
    p.say(5, Ask::Power { output: P.into(), on: true }, HOME);
    assert!(!p.o.pipes.lit[P], "lighting it is not its business");
}

#[test]
fn the_note_doesnt_burn_for_ever() {
    let mut p = Phone::new();
    p.later(ABSENT + 1.0);
    assert!(p.shows(P) == Shows::Note && p.dark.is_empty());
    p.later(READ + 1.0);
    assert!(p.dark == [P] && !p.o.pipes.lit[P] && p.o.due().is_none());
    p.later(10.0 * READ);
    assert_eq!(p.dark.len(), 1);
    // who switches it on reads it again, and it goes dark again
    p.power(true);
    assert_eq!(p.shows(P), Shows::Note);
    p.later(READ + 1.0);
    assert_eq!(p.dark.len(), 2);
    // a home screen that waits comes first
    p.want(1, UI, P);
    p.power(true);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
}

#[test]
fn a_home_screen_that_ends_while_the_panel_is_off_leaves_it_off() {
    let mut p = phone();
    p.power(false);
    p.dies(1);
    assert!(!p.o.pipes.lit(P));
    p.want(4, UI, P);
    assert!(!p.o.pipes.lit(P) && p.has[&4].contains_key(P));
    p.power(true);
    assert!(p.o.pipes.lit(P));
    p.sane();
}

#[test]
fn a_shown_vm_switches_its_panel_itself() {
    let mut p = phone();
    p.front(P, Some("a"));
    p.show(2, P);
    assert_eq!(p.power(false).as_deref(), Some("a has the display"));
    assert_eq!(p.power(true), None);
    // it slept with the panel off, and the phone did: the lease is as it was, and a way back lights the panel
    p.o.pipes.light(P, false).unwrap();
    p.later(8.0 * 3600.0);
    assert!(p.lent(P).as_deref() == Some("a") && !p.o.pipes.lit(P) && p.o.due().is_none());
    p.front(P, None);
    assert!(p.o.pipes.lit(P) && p.lent(P).as_deref() == Some(UI));
}

#[test]
fn a_vm_whose_presenter_comes_back_to_a_dark_panel_doesnt_light_it() {
    let mut p = phone();
    p.front(P, Some("a"));
    p.dies(2);
    assert_eq!(p.power(false), None);
    p.say(4, Ask::Want { who: "a".into(), output: P.into(), have: None }, VM);
    let told = |p: &Phone| p.answers.iter().rev().find_map(|a| if let (4, Say::Power { on, .. }) = a { Some(*on) } else { None });
    assert!(p.has[&4].contains_key(P) && !p.o.pipes.lit(P) && told(&p).is_none());
    assert_eq!(p.power(true), None);
    assert!(p.o.pipes.lit(P) && told(&p) == Some(true));
}

#[test]
fn the_power_key_during_a_hand_over() {
    // taken from the VM for the key: the home screen has it, then the panel goes off, then it goes back
    for home_shows in [false, true] {
        let mut p = phone();
        p.front(P, Some("a"));
        p.show(2, P);
        p.front(P, None);
        if home_shows {
            p.show(1, P);
        }
        assert_eq!(p.power(false), None);
        assert!(!p.o.pipes.lit(P));
        p.later(600.0);
        p.power(true);
        p.front(P, Some("a"));
        assert!(p.o.pipes.lit(P) && p.lent(P).as_deref() == Some("a") && p.killed.is_empty());
        p.sane();
    }
    // off, and a VM is to be shown: it is lit
    let mut p = phone();
    p.power(false);
    p.front(P, Some("a"));
    assert!(p.o.pipes.lit(P) && p.lent(P).as_deref() == Some("a"));
}

#[test]
fn the_owner_restarts_and_nobody_sees_it() {
    for shown in [None, Some("a")] {
        let mut p = phone();
        p.front(P, shown);
        let (c, who) = if shown.is_some() { (2, "a") } else { (1, UI) };
        p.show(c, P);
        let before = p.shows(P);
        p.owner_dies();
        assert!(p.shows(P) == before && p.lent(P).as_deref() == Some(who));
        for (c, who) in [(1, UI), (2, "a"), (3, "b")] {
            p.back(c, who, P);
        }
        assert_eq!((p.lent(P).as_deref(), p.shows(P), p.o.pipes.next), (Some(who), before, if shown.is_some() { 2 } else { 1 }));
        p.sane();
        // and then everything works as before
        p.front(P, Some("b"));
        assert_eq!(p.lent(P).as_deref(), Some("b"));
    }
}

#[test]
fn the_owner_and_who_has_the_panel_die_together() {
    // the kernel ended the lease with its holder
    let mut p = phone();
    p.front(P, Some("a"));
    p.show(2, P);
    p.has.remove(&2);
    let id = p.o.pipes.next;
    p.o.pipes.leases.remove(&id);
    p.o.pipes.shows.insert(P.into(), Shows::Nothing);
    p.owner_dies();
    assert_eq!((p.lent(P), p.shows(P)), (None, Shows::Black));
    p.back(1, UI, P);
    p.later(COME + 0.1);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
    // or it holds the descriptor but never comes
    let mut p = phone();
    p.show(1, P);
    p.owner_dies();
    p.later(COME + 0.1);
    assert!(p.lent(P).is_none() && p.shows(P) == Shows::Black);
    p.has.clear();
    p.want(7, UI, P);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
}

#[test]
fn after_any_start_the_display_is_as_the_owner_says() {
    // the first start: lit, whatever was before
    let p = &mut Phone::new();
    assert!(p.o.pipes.lit(P) && p.o.state().output(P).unwrap().on);
    for (flag, lit, ui) in [(false, true, true), (true, false, true), (false, true, false), (true, false, false)] {
        let mut p = phone();
        p.power(flag);
        if !ui {
            p.dies(1);
        }
        // somebody else switched it meanwhile
        p.o.pipes.light(P, lit).unwrap();
        p.owner_dies();
        assert_eq!((p.o.pipes.lit(P), p.o.state().output(P).unwrap().on), (flag, flag));
        // and the home screen hears it with its lease
        p.answers.clear();
        p.has.clear();
        p.say(8, Ask::Want { who: UI.into(), output: P.into(), have: ui.then_some(1) }, HOME);
        let on = p.answers.iter().find_map(|a| if let (8, Say::Kept { on, .. }) = a { Some(*on) } else { None });
        assert_eq!(on, ui.then_some(flag));
    }
}

#[test]
fn a_lease_of_before_that_is_dead_is_not_believed() {
    let mut p = phone();
    p.say(1, Ask::Leave { output: P.into() }, HOME);
    p.say(5, Ask::Want { who: UI.into(), output: P.into(), have: Some(1) }, HOME);
    assert!(p.has[&5][P] == 2 && p.has[&1].is_empty());
}

#[test]
fn the_same_program_started_twice() {
    let mut p = phone();
    p.want(5, UI, P);
    assert!(p.has[&5].contains_key(P) && p.has[&1].is_empty());
    // the old one's end takes nothing away
    p.dies(1);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
    p.sane();
}

#[test]
fn both_displays_at_the_same_time() {
    let mut p = phone();
    p.want(2, "a", X);
    assert_eq!((p.lent(X), p.o.pipes.lit(X)), (None, false));
    p.front(X, Some("a"));
    p.front(P, Some("b"));
    assert_eq!((p.lent(X).as_deref(), p.lent(P).as_deref()), (Some("a"), Some("b")));
    // one's end is not the other's
    p.dies(3);
    p.later(COME + 0.1);
    assert_eq!((p.lent(X).as_deref(), p.lent(P).as_deref()), (Some("a"), Some(UI)));
    // the cable is pulled, and plugged in again
    p.show(2, X);
    p.o.pipes.monitor = false;
    p.o.plugged(p.t);
    p.done();
    assert!(p.lent(X).is_none() && p.has[&2].is_empty() && !p.o.pipes.lit(X));
    p.o.pipes.monitor = true;
    p.o.plugged(p.t);
    p.done();
    assert_eq!(p.lent(X).as_deref(), Some("a"));
    // nobody's: dark
    p.front(X, None);
    assert_eq!((p.lent(X), p.o.pipes.lit(X)), (None, false));
    p.sane();
}

#[test]
fn what_the_kernel_refuses_is_tried_again() {
    let mut p = phone();
    p.o.pipes.refuse_lease = true;
    p.front(P, Some("a"));
    assert!(p.lent(P).is_none() && p.o.pipes.lit(P));
    p.later(2.5);
    p.o.pipes.refuse_lease = false;
    p.later(1.1);
    assert_eq!(p.lent(P).as_deref(), Some("a"));
    // no mode: the lease waits for it, as the next one would fail too
    p.show(2, P);
    p.o.pipes.refuse_mode = true;
    p.front(P, None);
    p.later(3.0);
    assert!(p.lent(P).is_none() || p.lent(P).as_deref() == Some(UI));
    p.o.pipes.refuse_mode = false;
    p.later(1.1);
    assert!(p.lent(P).as_deref() == Some(UI) && p.o.pipes.lit(P));
    // refused for good: the home screen comes as soon as it can, not the VM
    p.o.pipes.refuse_lease = true;
    p.front(P, Some("a"));
    p.later(COME + 1.0);
    p.o.pipes.refuse_lease = false;
    p.later(1.1);
    assert_eq!(p.lent(P).as_deref(), Some(UI));
}

#[test]
fn a_picture_of_the_home_screen() {
    let mut p = phone();
    p.say(50, Ask::Shot, ROOT);
    assert_eq!(p.answers.pop().unwrap(), (1, Say::Shot));
    p.say(2, Ask::Picture { error: None }, VM); // not its business
    assert!(p.answers.is_empty());
    p.say(1, Ask::Picture { error: Some("a password is on it".into()) }, HOME);
    assert_eq!(p.answers.pop().unwrap(), (50, Say::Picture { error: Some("a password is on it".into()) }));
    p.say(50, Ask::Shot, ROOT);
    p.answers.clear();
    p.dies(1);
    assert!(matches!(p.answers.pop(), Some((50, Say::Picture { error: Some(_) }))));
    p.say(50, Ask::Shot, ROOT);
    assert!(matches!(p.answers.pop(), Some((50, Say::Picture { error: Some(_) }))));
}

#[test]
fn who_follows_hears_each_change_once() {
    let mut p = phone();
    p.say(60, Ask::Follow, ROOT);
    p.answers.clear();
    p.front(P, None);
    assert_eq!(p.answers, [(99, Say::Done { error: None })]);
    p.say(1, Ask::Inside { on: true }, HOME);
    assert!(matches!(&p.answers[1..], [(60, Say::State(s))] if s.inside));
    p.dies(1);
    assert!(matches!(p.answers.last(), Some((60, Say::State(s))) if !s.inside && s.output(P).unwrap().lent.is_none()));
}

/// Everything in every order: whatever happened, once it is quiet somebody is on the panel again.
#[test]
fn any_order_of_anything_ends_well() {
    let mut seed = 7u64;
    let mut dice = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    for _ in 0..3000 {
        let mut p = phone();
        p.want(2, "a", X);
        // the connection each has now
        let mut conns = [(1, UI, true), (2, "a", true), (3, "b", true)];
        let mut next = 100;
        for _ in 0..12 {
            let i = dice(3) as usize;
            let (c, who, alive) = conns[i];
            match dice(13) {
                0 => p.front(P, Some("a")),
                1 => p.front(P, Some("b")),
                2 | 3 => p.front(P, None),
                4 => p.front(X, [None, Some("a"), Some("b")][dice(3) as usize]),
                5 => drop(p.power(dice(2) == 0)),
                6 | 7 if alive => {
                    p.dies(c);
                    conns[i].2 = false;
                }
                8 if alive => p.show(c, P),
                9 => p.later(dice(12) as f64),
                10 => {
                    p.owner_dies();
                    for (c, who, alive) in conns {
                        if alive && dice(3) > 0 {
                            p.back(c, who, P);
                        } else if alive {
                            // it ends just now
                            p.dies(c);
                            p.has.remove(&c);
                            conns.iter_mut().filter(|x| x.0 == c).for_each(|x| x.2 = false);
                        }
                    }
                    if conns[1].2 {
                        p.back(conns[1].0, "a", X);
                    }
                    p.later(COME + 0.1); // a lease whose holder ended unheard
                }
                11 => {
                    p.o.pipes.monitor = !p.o.pipes.monitor;
                    p.o.plugged(p.t);
                    p.done();
                }
                _ if !alive => {
                    next += 1;
                    conns[i] = (next, who, true);
                    p.want(next, who, P);
                }
                _ => {}
            }
            p.sane();
            for c in std::mem::take(&mut p.killed) {
                p.dies(c);
                conns.iter_mut().filter(|x| x.0 == c).for_each(|x| x.2 = false);
            }
        }
        // quiet: the home screen is started by systemd, mothershipd wants the screen on
        if !conns[0].2 {
            next += 1;
            conns[0] = (next, UI, true);
            p.want(next, UI, P);
        }
        p.power(false);
        p.power(true);
        p.show(conns[0].0, P);
        p.later(COME + 2.0);
        p.show(conns[0].0, P);
        p.later(1.0);
        p.sane();
        let s = p.o.state();
        let panel = s.output(P).unwrap();
        assert!(panel.on && panel.lent.is_some() && panel.lent == panel.front, "{s:?} {conns:?}");
    }
}
