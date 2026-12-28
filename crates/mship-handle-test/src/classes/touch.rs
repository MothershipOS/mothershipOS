//! mship.touch: docs/contracts/mship.touch-1.md
//!
//! Every scenario injects at the touchscreen (its event node, or a stand-in for it) and reads the guest's side: the
//! exact pixel, slot by slot. "bridge": mship-inputd alone, read as crosvm reads it; the others end in the test guest.

pub mod evdev;
pub mod rig;

use evdev::*;
use mship_core::device;
use rig::{Bridge, INPUTD, Rig, caps, fail, on_bridge, on_phone};
use serde_json::json;

use crate::{Case, Ctx, Level, Outcome};

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("touch-range", "touches land beside the finger, or fingers are lost", Host, range),
        c("bridge-corners", "touches land in the wrong place in the VM", Host, |x| on_bridge(x, |r| corners(r))),
        c("bridge-fingers", "pinch, zoom and games with several fingers go wrong", Host, |x| on_bridge(x, |r| fingers(r))),
        c("bridge-after-host", "the first touch after the VM is shown lands where another one was", Host, |x| on_bridge(x, |r| after_host(r))),
        c("bridge-held", "the finger that opened the VM also presses something in it", Host, |x| on_bridge(x, |r| held(r))),
        c("bridge-cancel", "leaving the VM with a finger down clicks or long-presses in it", Host, |x| on_bridge(x, |r| cancel(r))),
        c("bridge-back", "mothershipOS doesn't react to touch after the VM", Host, |x| on_bridge(x, |r| back(r))),
        c("bridge-rebind", "touch in the VM stays dead after the touchscreen's driver restarts", Host, |x| on_bridge(x, rebind)),
        c("bridge-new-vm", "touch is dead or stuck after a VM was killed", Host, |x| on_bridge(x, new_vm)),
        // the display group's quick proof (the generic lifecycle cases run it again)
        c("display: corners", "touches land in the wrong place in the VM", Data, |x| on_phone(x, |r| corners(r))),
        c("device", "the VM's system doesn't take the device for a touchscreen", Data, guest_device),
        c("fingers", "pinch, zoom and games with several fingers go wrong", Data, |x| on_phone(x, |r| fingers(r))),
        c("after-host", "the first touch after the VM is shown lands where another one was", Lifecycle, |x| on_phone(x, |r| after_host(r))),
        c("held", "the finger that opened the VM also presses something in it", Lifecycle, |x| on_phone(x, |r| held(r))),
        c("cancel", "leaving the VM with a finger down clicks or long-presses in it", Lifecycle, |x| on_phone(x, |r| cancel(r))),
        c("back", "mothershipOS doesn't react to touch after the VM", Lifecycle, |x| on_phone(x, |r| back(r))),
    ]
}

// ---------------------------------------------------------------- judging

/// (start, last) of a contact, in pixels.
type Path2 = ((i32, i32), (i32, i32));

/// The guest saw exactly these contacts, each lifted, in this order.
fn same(want: &[Path2], got: &[Contact], tolerance: i32) -> Result<(), String> {
    let show = |c: &Contact| format!("slot {} {:?}→{:?} {:?}", c.slot, c.start, c.last, c.end);
    let near = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() <= tolerance && (a.1 - b.1).abs() <= tolerance;
    let all = || got.iter().map(show).collect::<Vec<_>>().join(", ");
    if want.len() != got.len() {
        return Err(format!("{} contacts expected ({want:?}), the guest saw {}: {}", want.len(), got.len(), all()));
    }
    for (w, g) in want.iter().zip(got) {
        if !near(w.0, g.start) || !near(w.1, g.last) || g.end != End::Lifted {
            return Err(format!("expected {:?}→{:?} lifted, the guest saw {}", w.0, w.1, show(g)));
        }
    }
    Ok(())
}

fn tap(r: &mut dyn Rig, slot: usize, id: i32, p: (i32, i32)) -> Result<(), String> {
    r.touch(&down(slot, id, p.0, p.1))?;
    r.touch(&up(slot, true))
}

/// Lent, and the guest up to date with the touchscreen's slots and positions, whatever was touched before (that it isn't
/// by itself is `after_host`'s business alone).
fn begin(r: &mut dyn Rig) -> Result<(), String> {
    r.lend("display", true)?;
    let other = usize::from(r.fingers() > 1);
    for (i, slot) in [other, 0, other, 0].into_iter().enumerate() {
        tap(r, slot, 50 + i as i32, (3 + i as i32, 3 + i as i32))?;
    }
    clean(r)
}

fn clean(r: &mut dyn Rig) -> Result<(), String> {
    r.touched()?;
    r.host_saw();
    r.tracker().clear();
    Ok(())
}

/// Judge what arrived since `begin`.
fn arrived(r: &mut dyn Rig, want: &[Path2]) -> Result<(), String> {
    r.touched()?;
    same(want, &r.tracker().contacts.clone(), 0)
}

fn spot(p: (i32, i32)) -> Path2 {
    (p, p)
}

// ---------------------------------------------------------------- the scenarios

/// The four corners and the middle, exact to the pixel at the handle's size; the host's own readers get none of it.
fn corners(r: &mut dyn Rig) -> Result<Outcome, String> {
    let (w, h) = r.size();
    begin(r)?;
    let p = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (w / 2, h / 2)];
    for (i, p) in p.iter().enumerate() {
        tap(r, 0, 100 + i as i32, *p)?;
    }
    if let Err(e) = arrived(r, &p.map(spot)) {
        return Ok(fail(format!("at {w}x{h}: {e}"), "mship-inputd passes the touchscreen's units on unscaled; crosvm's multi-touch size (mship-launch panel_args)"));
    }
    if let Some(e) = r.host_saw().filter(|e| !e.is_empty()) {
        return Ok(fail(format!("while lent, mothershipOS got {} of the touchscreen's events too", e.len()), "mship-inputd Dev::grab"));
    }
    Ok(Outcome::Pass { evidence: format!("5 taps at the corners and the middle of {w}x{h} arrived to the pixel, none reached the host") })
}

/// As many fingers as the handle says, down together, each moved, lifted out of order.
fn fingers(r: &mut dyn Rig) -> Result<Outcome, String> {
    let ((w, h), n) = (r.size(), r.fingers());
    begin(r)?;
    let at = |i: usize| (w * (i as i32 + 1) / (n as i32 + 2), h * (i as i32 + 1) / (n as i32 + 2));
    let to = |i: usize| (at(i).0 + 7, at(i).1 - 5);
    for i in 0..n {
        r.touch(&down(i, 200 + i as i32, at(i).0, at(i).1))?;
    }
    r.touched()?;
    let together = r.tracker().down();
    for i in 0..n {
        r.touch(&motion(i, to(i).0, to(i).1))?;
    }
    let order: Vec<usize> = (0..n).filter(|i| i % 2 == 1).chain((0..n).filter(|i| i % 2 == 0)).collect();
    for (k, i) in order.iter().enumerate() {
        r.touch(&up(*i, k == n - 1))?;
    }
    let want: Vec<Path2> = (0..n).map(|i| (at(i), to(i))).collect();
    if together != n {
        return Ok(fail(format!("{n} fingers down, the guest has {together}"), "crosvm's multi-touch slots; the handle's max_contacts (handles.rs)"));
    }
    if let Err(e) = arrived(r, &want) {
        return Ok(fail(e, INPUTD));
    }
    if r.tracker().touching {
        return Ok(fail("every finger lifted, the guest still has BTN_TOUCH down", INPUTD));
    }
    Ok(Outcome::Pass { evidence: format!("{n} fingers down together, moved and lifted out of order: every start and end to the pixel") })
}

/// The kernel leaves out a value that is the same as the last one, whoever it went to: a touch in mothershipOS between two
/// of the VM's leaves the guest with an old column (or slot) unless the bridge brings it up to date.
fn after_host(r: &mut dyn Rig) -> Result<Outcome, String> {
    let (w, h) = r.size();
    let slot = usize::from(r.fingers() > 1);
    begin(r)?;
    tap(r, slot, 300, (w - 1, h - 1))?;
    r.touched()?;
    r.lend("display", false)?;
    tap(r, slot, 301, (0, 0))?;
    r.lend("display", true)?;
    clean(r)?;
    let p = (0, h / 3);
    tap(r, slot, 302, p)?;
    if let Err(e) = arrived(r, &[spot(p)]) {
        return Ok(fail(
            format!("last in the VM: ({}, {}); then (0, 0) in mothershipOS; then {p:?} in the VM: {e}", w - 1, h - 1),
            "mship-inputd Bridge::apply: after a grab, send the touchscreen's current slot and positions (EVIOCGMTSLOTS)",
        ));
    }
    Ok(Outcome::Pass { evidence: format!("a touch in the column mothershipOS touched last arrived at {p:?}") })
}

/// A finger that is down when the display is lent stays out of the VM until it lifts.
fn held(r: &mut dyn Rig) -> Result<Outcome, String> {
    let (w, h) = r.size();
    r.touched()?;
    r.touch(&down(0, 400, 0, 0))?;
    r.lend("display", true)?;
    clean(r)?;
    r.touch(&motion(0, w / 3, h / 3))?;
    let leaked: Vec<Ev> = r.touched()?.into_iter().filter(|e| matches!((e.0, e.1), (EV_ABS, POS_X | POS_Y)) || *e == (EV_KEY, BTN_TOUCH, 1)).collect();
    r.touch(&up(0, true))?;
    r.touched()?;
    let p = (w / 2, h / 2);
    tap(r, 0, 401, p)?;
    let after = arrived(r, &[spot(p)]);
    if !leaked.is_empty() {
        return Ok(fail(format!("a finger down since before the attach moved: expected nothing in the guest, got {leaked:?}"), "mship-inputd: skip slots that are active at the grab (EVIOCGMTSLOTS) until they lift"));
    }
    if let Err(e) = after {
        return Ok(fail(format!("after the held finger lifted: {e}"), INPUTD));
    }
    Ok(Outcome::Pass { evidence: format!("the finger held at attach never arrived; the next tap did, at {p:?}") })
}

/// Taken back with fingers down: each is cancelled (a palm, then gone), nothing completes; the next attach starts clean.
fn cancel(r: &mut dyn Rig) -> Result<Outcome, String> {
    let (w, h) = r.size();
    let n = r.fingers().min(2);
    begin(r)?;
    for i in 0..n {
        r.touch(&down(i, 500 + i as i32, w / 4 * (i as i32 + 1), h / 2))?;
    }
    r.touched()?;
    if r.tracker().down() != n {
        return Ok(fail(format!("{n} fingers down before the release, the guest has {}", r.tracker().down()), INPUTD));
    }
    r.lend("display", false)?;
    r.touched()?;
    let ends: Vec<End> = r.tracker().contacts.iter().map(|c| c.end).collect();
    let touching = r.tracker().touching;
    for i in 0..n {
        r.touch(&up(i, i == n - 1))?;
    }
    if ends.iter().any(|e| *e != End::Cancelled) || touching {
        return Ok(fail(
            format!("taken back with {n} fingers down: expected each cancelled (MT_TOOL_PALM, SYN, then tracking id -1) and BTN_TOUCH 0; the guest has {ends:?}, BTN_TOUCH {}", touching as u8),
            "mship-inputd Bridge::apply: cancel the active slots when `lent` ends",
        ));
    }
    begin(r)?;
    let p = (w / 2, h / 3);
    tap(r, 0, 510, p)?;
    if let Err(e) = arrived(r, &[spot(p)]) {
        return Ok(fail(format!("attached again: {e}"), INPUTD));
    }
    Ok(Outcome::Pass { evidence: format!("{n} fingers cancelled on release, the next attach's tap at {p:?}") })
}

/// Taken back: touches are mothershipOS' again and the guest gets none; attached again, it does.
fn back(r: &mut dyn Rig) -> Result<Outcome, String> {
    let (w, h) = r.size();
    begin(r)?;
    r.lend("display", false)?;
    r.touched()?;
    r.host_saw();
    r.tracker().clear();
    tap(r, 0, 600, (0, 0))?;
    tap(r, 0, 601, (0, 1))?; // (0, 0) alone may change nothing but the tracking id
    let guest = r.touched()?;
    if !guest.is_empty() {
        return Ok(fail(format!("not lent, the guest got {guest:?}"), INPUTD));
    }
    let mut host = Tracker::default();
    if let Some(e) = r.host_saw() {
        host.feed(&e);
        if host.contacts.len() != 2 {
            return Ok(fail(format!("taken back, a reader on the host saw {} of 2 taps", host.contacts.len()), "mship-inputd Dev::grab(false); who holds the touchscreen (EVIOCGRAB)"));
        }
    }
    begin(r)?;
    let p = (w - 1, h / 2);
    tap(r, 0, 602, p)?;
    if let Err(e) = arrived(r, &[spot(p)]) {
        return Ok(fail(format!("attached again: {e}"), INPUTD));
    }
    Ok(Outcome::Pass { evidence: "taken back: 2 taps reached the host, none the guest; attached again: the tap arrived".into() })
}

fn rebind(b: &mut Bridge) -> Result<Outcome, String> {
    let (w, h) = b.size();
    begin(b)?;
    b.rebind()?;
    let p = (w - 2, h - 2);
    tap(b, 0, 700, p)?;
    if let Err(e) = arrived(b, &[spot(p)]) {
        return Ok(fail(format!("after the touchscreen went away and came back: {e}"), "mship-inputd Dev::reopen"));
    }
    Ok(Outcome::Pass { evidence: format!("the touchscreen came back as a new node, grabbed again, tap at {p:?}") })
}

fn new_vm(b: &mut Bridge) -> Result<Outcome, String> {
    let (w, h) = b.size();
    begin(b)?;
    b.touch(&down(0, 800, w / 2, h / 2))?;
    b.touched()?;
    b.reconnect()?;
    b.touch(&up(0, true))?;
    b.touched()?;
    b.tracker().clear();
    let p = (w / 5, h / 5);
    tap(b, 0, 801, p)?;
    if let Err(e) = arrived(b, &[spot(p)]) {
        return Ok(fail(format!("a new crosvm after one died with a finger down: {e}"), "mship-inputd Bridge::send / accept"));
    }
    Ok(Outcome::Pass { evidence: format!("the new connection got the next tap, at {p:?}, and nothing of the old finger") })
}

// ---------------------------------------------------------------- the devices themselves

/// The touchscreen reports panel pixels, for as many fingers as the handle promises. (A range one more than the last
/// pixel is common in drivers and harmless.)
fn judge_range(size: (i32, i32), fingers: usize, x: (i32, i32), y: (i32, i32), slots: i32) -> Result<String, String> {
    let ok = |r: (i32, i32), n: i32| r.0 == 0 && (r.1 == n - 1 || r.1 == n);
    if !ok(x, size.0) || !ok(y, size.1) {
        return Err(format!("the panel is {}x{}, the touchscreen reports x {}…{}, y {}…{}", size.0, size.1, x.0, x.1, y.0, y.1));
    }
    if (slots as usize) < fingers {
        return Err(format!("the handle says max_contacts {fingers}, the touchscreen has {slots} slots"));
    }
    Ok(format!("x {}…{}, y {}…{} on {}x{}, {slots} slots", x.0, x.1, y.0, y.1, size.0, size.1))
}

fn range(ctx: &mut dyn Ctx) -> Outcome {
    let (w, h, n) = match caps(ctx) {
        Ok(c) => c,
        Err(o) => return o,
    };
    let Some(t) = device::touchscreen() else {
        return fail("the handle touch:panel0 is published but no input device is a touchscreen", "mship_core::device::touchscreen; mothershipd handles.rs publishes it unconditionally");
    };
    let node = match Node::open(&t.node) {
        Ok(n) => n,
        Err(e) => return fail(e, "the touchscreen's driver"),
    };
    let slots = node.range(SLOT).map_or(0, |r| r.1 + 1);
    match judge_range((w, h), n, node.range(POS_X).unwrap_or_default(), node.range(POS_Y).unwrap_or_default(), slots) {
        Ok(e) => Outcome::Pass { evidence: format!("{}: {e}", t.name) },
        Err(e) => fail(format!("{}: {e}", t.name), "mship-inputd (it doesn't scale); handles.rs max_contacts is a constant; the device tree's touchscreen-size"),
    }
}

fn judge_device(size: (i32, i32), fingers: usize, d: &serde_json::Value) -> Result<(), String> {
    let abs = |c: u16| (d["abs"][c.to_string()][0].as_i64().unwrap_or(-1), d["abs"][c.to_string()][1].as_i64().unwrap_or(-1));
    let want = |what: &str, got: (i64, i64), max: i64| (got == (0, max)).then_some(()).ok_or(format!("{what}: expected 0…{max}, the guest has {}…{}", got.0, got.1));
    if d["name"] != "mship-touch" {
        return Err(format!("the name is {}, expected mship-touch", d["name"]));
    }
    want("ABS_MT_POSITION_X", abs(POS_X), size.0 as i64 - 1)?;
    want("ABS_MT_POSITION_Y", abs(POS_Y), size.1 as i64 - 1)?;
    if abs(SLOT).1 < fingers as i64 - 1 {
        return Err(format!("{} slots for {fingers} contacts", abs(SLOT).1 + 1));
    }
    if abs(TRACKING).1 < 1 {
        return Err("no ABS_MT_TRACKING_ID".into());
    }
    if abs(TOOL).1 < PALM as i64 {
        return Err(format!("ABS_MT_TOOL_TYPE must reach MT_TOOL_PALM (2), the guest has a maximum of {}: a release can't be cancelled", abs(TOOL).1));
    }
    if !d["keys"].as_array().is_some_and(|k| k.iter().any(|k| *k == BTN_TOUCH)) {
        return Err("no BTN_TOUCH".into());
    }
    Ok(())
}

fn guest_device(ctx: &mut dyn Ctx) -> Outcome {
    let (w, h, n) = match caps(ctx) {
        Ok(c) => c,
        Err(o) => return o,
    };
    match ctx.guest("touch.start", json!({})).and_then(|d| judge_device((w, h), n, &d)) {
        Ok(()) => Outcome::Pass { evidence: format!("mship-touch in the guest: {w}x{h}, {n} contacts, palms") },
        Err(e) => fail(e, "crosvm's multi-touch config (devices/src/virtio/input/defaults.rs); mship-launch panel_args"),
    }
}

#[cfg(test)]
pub mod fake {
    //! A bridge that keeps the contract, and its faults.
    use super::*;
    use std::collections::BTreeSet;

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum Fault {
        None,
        Scaled,
        Swapped,
        LosesSlot,
        Shared,
        Stale,
        ForwardsHeld,
        Lifts,
        NoRelease,
        NeverUngrabs,
        KeysHeldLeak,
        KeyStuck,
        NoWake,
        PairLeaks,
        PairNeverEnds,
        KeysWhenNotLent,
    }

    pub struct Fake {
        pub fault: Fault,
        pub pair: bool,
        lent: BTreeSet<String>,
        // what the touchscreen has now, and what the guest was told
        cur: usize,
        now: Vec<(i32, i32, i32)>,
        skip: BTreeSet<usize>,
        guest: Vec<(i32, i32, i32)>,
        out: Vec<Ev>,
        host: Vec<Ev>,
        tracker: Tracker,
        keys: BTreeSet<u16>,
        ignore: BTreeSet<u16>,
        told: BTreeSet<u16>,
        taken: bool,
        kout: Vec<(u16, i32)>,
    }

    impl Fake {
        pub fn new(fault: Fault) -> Self {
            Self { fault, pair: true, lent: BTreeSet::new(), cur: 0, now: vec![(-1, 0, 0); 10], skip: BTreeSet::new(), guest: vec![(-1, 0, 0); 10], out: vec![],
                   host: vec![], tracker: Tracker::default(), keys: BTreeSet::new(), ignore: BTreeSet::new(), told: BTreeSet::new(), taken: false, kout: vec![] }
        }
        fn on(&self, g: &str) -> bool {
            self.lent.contains(g)
        }
        fn frame(&mut self) {
            let f = self.fault;
            for i in 0..self.now.len() {
                if self.skip.contains(&i) {
                    if self.now[i].0 < 0 {
                        self.skip.remove(&i);
                    }
                    continue;
                }
                let (id, x, y) = self.now[i];
                let (_, gx, gy) = self.guest[i];
                let (mut x, mut y) = match f {
                    Fault::Scaled => (x / 2, y / 2),
                    Fault::Swapped => (y, x),
                    _ => (x, y),
                };
                if id < 0 {
                    (x, y) = (gx, gy);
                }
                if self.guest[i] == (id, x, y) || (f == Fault::LosesSlot && i == 3) {
                    continue;
                }
                self.out.extend([(EV_ABS, SLOT, i as i32), (EV_ABS, TRACKING, id), (EV_ABS, POS_X, x), (EV_ABS, POS_Y, y)]);
                self.guest[i] = (id, x, y);
            }
            self.out.push((EV_KEY, BTN_TOUCH, self.guest.iter().any(|g| g.0 >= 0) as i32));
            self.out.push(SYN);
        }
    }

    impl Rig for Fake {
        fn size(&self) -> (i32, i32) {
            (1080, 2160)
        }
        fn fingers(&self) -> usize {
            10
        }
        fn touch(&mut self, ev: &[Ev]) -> Result<(), String> {
            let lent = self.on("display");
            if !lent || self.fault == Fault::Shared {
                self.host.extend(ev);
            }
            for &(t, c, v) in ev {
                let at = self.cur;
                match (t, c) {
                    (EV_ABS, SLOT) => self.cur = v as usize,
                    (EV_ABS, TRACKING) => self.now[at].0 = v,
                    // the stale column: the guest never hears of a value the host saw last
                    (EV_ABS, POS_X) if self.fault == Fault::Stale && lent && self.now[at].1 == v => self.now[at].1 = self.guest[at].1,
                    (EV_ABS, POS_X) => self.now[at].1 = v,
                    (EV_ABS, POS_Y) => self.now[at].2 = v,
                    (EV_SYN, 0) if lent => self.frame(),
                    _ => {}
                }
            }
            Ok(())
        }
        fn key(&mut self, code: u16, value: i32) -> Result<(), String> {
            match value {
                0 => { self.keys.remove(&code); }
                1 => { self.keys.insert(code); }
                _ if self.ignore.contains(&code) => return Ok(()),
                _ => {
                    self.kout.push((code, 2));
                    return Ok(());
                }
            }
            let volume = code == 114 || code == 115;
            if !volume && ![116, 143].contains(&code) {
                return Ok(());
            }
            if self.ignore.contains(&code) {
                if value == 0 {
                    self.ignore.remove(&code);
                    self.taken &= self.keys.contains(&114) || self.keys.contains(&115) || self.fault == Fault::PairNeverEnds;
                }
                return Ok(());
            }
            let vols = self.keys.iter().filter(|k| **k == 114 || **k == 115).count();
            if volume && self.pair && self.fault != Fault::PairLeaks {
                if self.taken {
                    self.taken = vols > 0 || self.fault == Fault::PairNeverEnds;
                    return Ok(());
                }
                if vols > 1 {
                    self.taken = true;
                    for k in std::mem::take(&mut self.told) {
                        self.kout.push((k, 0));
                    }
                    return Ok(());
                }
            }
            if self.on(if volume { "buttons" } else { "display" }) || self.fault == Fault::KeysWhenNotLent {
                self.kout.push((code, value));
                if value == 1 { self.told.insert(code); } else { self.told.remove(&code); }
            }
            Ok(())
        }
        fn repeats(&self, _: u16) -> bool {
            true
        }
        fn lend(&mut self, group: &str, on: bool) -> Result<(), String> {
            if on { self.lent.insert(group.into()); } else { self.lent.remove(group); }
            let mine = |k: &u16| (*k == 114 || *k == 115) == (group == "buttons");
            if on && self.fault != Fault::KeysHeldLeak {
                self.ignore.extend(self.keys.iter().filter(|k| mine(k)));
            }
            if !on && self.fault != Fault::KeyStuck {
                for k in self.told.clone().iter().filter(|k| mine(k)) {
                    self.told.remove(k);
                    self.kout.push((*k, 0));
                }
            }
            if group != "display" {
                return Ok(());
            }
            if on {
                if self.fault != Fault::NoWake {
                    self.kout.extend([(143, 1), (143, 0)]);
                }
                if self.fault != Fault::ForwardsHeld {
                    self.skip = (0..10).filter(|i| self.now[*i].0 >= 0).collect();
                }
            } else {
                for i in (0..10).filter(|i| self.guest[*i].0 >= 0).collect::<Vec<_>>() {
                    match self.fault {
                        Fault::NoRelease => continue,
                        Fault::Lifts => {}
                        _ => self.out.extend([(EV_ABS, SLOT, i as i32), (EV_ABS, TOOL, PALM), SYN]),
                    }
                    self.out.extend([(EV_ABS, SLOT, i as i32), (EV_ABS, TRACKING, -1), (EV_ABS, TOOL, 0), (EV_KEY, BTN_TOUCH, 0), SYN]);
                    self.guest[i].0 = -1;
                }
            }
            Ok(())
        }
        fn touched(&mut self) -> Result<Vec<Ev>, String> {
            let e = std::mem::take(&mut self.out);
            self.tracker.feed(&e);
            Ok(e)
        }
        fn tracker(&mut self) -> &mut Tracker {
            &mut self.tracker
        }
        fn keyed(&mut self) -> Result<Vec<(u16, i32)>, String> {
            Ok(std::mem::take(&mut self.kout))
        }
        fn host_saw(&mut self) -> Option<Vec<Ev>> {
            let e = std::mem::take(&mut self.host);
            Some(if self.fault == Fault::NeverUngrabs { vec![] } else { e })
        }
    }

    pub fn passes(f: fn(&mut dyn Rig) -> Result<Outcome, String>, fault: Fault) -> bool {
        matches!(f(&mut Fake::new(fault)), Ok(Outcome::Pass { .. }))
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Fault::*, *};
    use super::*;

    #[test]
    fn a_bridge_that_keeps_the_contract_passes() {
        for f in [corners, fingers, after_host, held, cancel, back] as [fn(&mut dyn Rig) -> Result<Outcome, String>; 6] {
            let o = f(&mut Fake::new(None)).unwrap();
            assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
        }
    }

    #[test]
    fn faults_go_red() {
        assert!(!passes(corners, Scaled) && !passes(corners, Swapped) && !passes(corners, Shared));
        assert!(!passes(fingers, LosesSlot) && !passes(fingers, Scaled));
        assert!(!passes(after_host, Stale));
        assert!(!passes(held, ForwardsHeld));
        assert!(!passes(cancel, Lifts) && !passes(cancel, NoRelease));
        assert!(!passes(back, NeverUngrabs));
    }

    #[test]
    fn devices() {
        assert!(judge_range((1080, 2160), 10, (0, 1079), (0, 2159), 10).is_ok());
        assert!(judge_range((1080, 2160), 10, (0, 1080), (0, 2160), 10).is_ok());
        assert!(judge_range((1080, 2160), 10, (0, 4095), (0, 4095), 10).unwrap_err().contains("4095"));
        assert!(judge_range((1080, 2160), 10, (0, 1079), (0, 2159), 5).unwrap_err().contains("5 slots"));
        let d = |name: &str, tool: i32| json!({"name": name, "keys": [330], "abs": {"47": [0, 9], "53": [0, 1079], "54": [0, 2159], "55": [0, tool], "57": [0, 65535]}});
        assert!(judge_device((1080, 2160), 10, &d("mship-touch", 2)).is_ok());
        assert!(judge_device((1080, 2160), 10, &d("mship-touch", 0)).unwrap_err().contains("PALM"));
        assert!(judge_device((1080, 2160), 10, &d("other", 2)).is_err());
        assert!(judge_device((1440, 2960), 10, &d("mship-touch", 2)).is_err());
        assert_eq!((rig::to_raw(0, 1080, (0, 1080)), rig::to_raw(1079, 1080, (0, 1080)), rig::to_raw(1079, 1080, (0, 4095))), (0, 1079, 4092));
    }
}
