//! mship.keys: docs/contracts/mship.keys-1.md
//!
//! Keys are pressed on the phone's own event nodes (or on stand-ins, "bridge") and read in the guest.
//! KEY_POWER is only ever pressed while the VM has the display: otherwise it would switch the phone's screen off. The
//! wake gesture (KEY_WAKEUP) goes the same way and stands in for it.

use std::time::{Duration, Instant};

use mship_core::device::{self, KEY_POWER as POWER, KEY_VOLUMEDOWN as DOWN, KEY_VOLUMEUP as UP, KEY_WAKEUP as WAKE};
use serde_json::{Value, json};

use super::touch::rig::{INPUTD, Phone, Rig, fail, on_bridge, on_phone};
use crate::{Case, Ctx, Level, Outcome};

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("bridge-keys", "the volume and power keys do nothing in the VM", Host, |x| on_bridge(x, |r| keys(r))),
        c("bridge-wake", "the VM stays dark when it is shown", Host, |x| on_bridge(x, |r| wake(r))),
        c("bridge-not-lent", "the VM reacts to keys that aren't its own", Host, |x| on_bridge(x, |r| not_lent(r))),
        c("bridge-held", "a key held while the VM opens acts in it", Host, |x| on_bridge(x, |r| held(r))),
        c("bridge-release", "a key taken away while pressed repeats for ever in the VM", Host, |x| on_bridge(x, |r| release(r))),
        c("bridge-pair", "going home with the volume keys also changes something in the VM", Host, |x| on_bridge(x, |r| pair_and_across(r))),
        // both groups' quick proof (the generic lifecycle cases run it again)
        c("buttons and display: keys", "the volume and power keys do nothing in the VM", Data, |x| on_phone(x, |r| keys(r))),
        c("state", "the VM's page doesn't say whether its buttons work", Data, |x| on_phone(x, state)),
        c("device", "the VM doesn't know the phone's buttons", Data, guest_device),
        c("wake", "the VM stays dark when it is shown", Lifecycle, |x| on_phone(x, |r| wake(r))),
        c("held", "a key held while the VM opens acts in it", Lifecycle, |x| on_phone(x, |r| held(r))),
        c("release", "a key taken away while pressed repeats for ever in the VM", Lifecycle, |x| on_phone(x, |r| release(r))),
        c("pair", "going home with the volume keys also changes something in the VM", Data, |x| on_phone(x, |r| pair(r))),
        c("home", "no way back from a VM to mothershipOS", Lifecycle, |x| on_phone(x, home)),
    ]
}

type Keys = Vec<(u16, i32)>;

fn name(k: u16) -> String {
    match k {
        UP => "VOLUMEUP".into(),
        DOWN => "VOLUMEDOWN".into(),
        POWER => "POWER".into(),
        WAKE => "WAKEUP".into(),
        k => format!("key {k}"),
    }
}

fn show(k: &[(u16, i32)]) -> String {
    if k.is_empty() {
        return "nothing".into();
    }
    k.iter().map(|(k, v)| format!("{} {}", name(*k), ["up", "down", "repeat"].get(*v as usize).unwrap_or(&"?"))).collect::<Vec<_>>().join(", ")
}

fn want(what: &str, want: &[(u16, i32)], got: &[(u16, i32)]) -> Result<(), Outcome> {
    // the guest's own kernel repeats a held key
    let got: Keys = got.iter().copied().filter(|k| k.1 != 2).collect();
    if got == want { Ok(()) } else { Err(fail(format!("{what}: expected {}, the guest saw {}", show(want), show(&got)), INPUTD)) }
}

/// `want`, returning from the scenario when it is wrong.
macro_rules! want {
    ($($a:expr),* $(,)?) => {
        if let Err(o) = want($($a),*) {
            return Ok(o);
        }
    };
}

fn press(r: &mut dyn Rig, k: u16) -> Result<(), String> {
    r.key(k, 1)?;
    r.key(k, 0)
}

/// Both groups lent, the wake-up press read away.
fn begin(r: &mut dyn Rig) -> Result<(), String> {
    r.lend("display", true)?;
    r.lend("buttons", true)?;
    r.keyed().map(|_| ())
}

/// Each key arrives, pressed and released, once; the home key doesn't.
fn keys(r: &mut dyn Rig) -> Result<Outcome, String> {
    begin(r)?;
    for k in [UP, DOWN, POWER] {
        press(r, k)?;
        want!(&format!("{} pressed", name(k)), &[(k, 1), (k, 0)], &r.keyed()?);
    }
    let mut spare = String::new();
    if let [k] = device::home_keys()[..] {
        // a short press: it is home only when held
        press(r, k)?;
        want!("the home key pressed", &[], &r.keyed()?);
        spare = "; the home key stayed here".into();
    }
    Ok(Outcome::Pass { evidence: format!("volume up, volume down, power: each one press and one release{spare}") })
}

/// mothershipd says that the buttons work once the VM got one, and not before.
fn state(r: &mut Phone) -> Result<Outcome, String> {
    use mship_core::handle::Progress::{Ready, Working};
    begin(r)?;
    for (when, want) in [("lent, and none pressed,", Ready), ("after a press", Working)] {
        if want == Working {
            press(r, UP)?;
            want!("volume up pressed", &[(UP, 1), (UP, 0)], &r.keyed()?);
        }
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let s = r.state("buttons")?;
            if s.state == want {
                break;
            }
            if Instant::now() > end {
                return Ok(fail(format!("{when} the buttons' state is {:?} {:?}, not {want:?}", s.state, s.why), "<vm dir>/input.state, mothershipd/src/handover.rs seen()"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(Outcome::Pass { evidence: "connected when lent, working after a press".into() })
}

fn judge_wake(got: &[(u16, i32)]) -> Result<bool, Outcome> {
    let power = got.strip_prefix(&[(WAKE, 1), (WAKE, 0)][..]).unwrap_or(&[(0, 9)]);
    match power {
        [] => Ok(false),
        [(POWER, 1), (POWER, 0)] => Ok(true),
        _ => Err(fail(format!("display lent: expected WAKEUP down, up (and one POWER press if the guest stays blanked 2 s), the guest saw {}", show(got)),
                      "mship-inputd Bridge::apply; mothershipd main.rs wake_shown")),
    }
}

/// Lending the display presses KEY_WAKEUP once; each time.
fn wake(r: &mut dyn Rig) -> Result<Outcome, String> {
    r.keyed()?;
    let mut power = false;
    for _ in 0..2 {
        r.lend("display", true)?;
        match judge_wake(&r.keyed()?) {
            Ok(p) => power |= p,
            Err(o) => return Ok(o),
        }
        r.lend("display", false)?;
        want!("display taken back", &[], &r.keyed()?);
    }
    Ok(Outcome::Pass { evidence: format!("WAKEUP pressed and released once at each of 2 attaches{}", if power { ", then POWER for the blanked guest" } else { "" }) })
}

/// Each group's keys only while that group is lent.
fn not_lent(r: &mut dyn Rig) -> Result<Outcome, String> {
    r.keyed()?;
    press(r, UP)?;
    press(r, WAKE)?;
    want!("nothing lent, volume up and the wake gesture", &[], &r.keyed()?);
    r.lend("display", true)?;
    r.keyed()?;
    press(r, UP)?;
    want!("only the display lent, volume up", &[], &r.keyed()?);
    r.lend("display", false)?;
    r.lend("buttons", true)?;
    r.keyed()?;
    press(r, WAKE)?;
    want!("only the buttons lent, the wake gesture", &[], &r.keyed()?);
    press(r, DOWN)?;
    want!("only the buttons lent, volume down", &[(DOWN, 1), (DOWN, 0)], &r.keyed()?);
    Ok(Outcome::Pass { evidence: "volume keys only with the buttons group, the power key's device only with the display".into() })
}

/// Keys down before the attach stay out until they are up; the next press arrives.
fn held(r: &mut dyn Rig) -> Result<Outcome, String> {
    // on the phone the buttons go to the VM that is shown: shown first, or its wake-up press comes with them
    r.lend("display", true)?;
    r.keyed()?;
    r.key(UP, 1)?;
    r.lend("buttons", true)?;
    if r.repeats(UP) {
        r.key(UP, 2)?;
    }
    let early = r.keyed()?;
    r.key(UP, 0)?;
    let late = r.keyed()?;
    press(r, UP)?;
    let next = r.keyed()?;
    if !early.is_empty() {
        return Ok(fail(format!("volume up held at attach: expected nothing until it is released, the guest saw {}", show(&early)), INPUTD));
    }
    want!("volume up held at attach, then released", &[], &late);
    want!("the next press", &[(UP, 1), (UP, 0)], &next);
    Ok(Outcome::Pass { evidence: "volume up held at attach never arrived, the next press did".into() })
}

/// Taken away while pressed: released in the guest, and the real release doesn't follow.
fn release(r: &mut dyn Rig) -> Result<Outcome, String> {
    begin(r)?;
    r.key(UP, 1)?;
    want!("volume up down", &[(UP, 1)], &r.keyed()?);
    r.lend("buttons", false)?;
    let let_go = r.keyed()?;
    r.key(UP, 0)?;
    want!("the buttons taken back with volume up down", &[(UP, 0)], &let_go);
    want!("volume up released afterwards", &[], &r.keyed()?);
    // its release goes to mothershipd, which ignores one without a press
    r.key(POWER, 1)?;
    want!("power down", &[(POWER, 1)], &r.keyed()?);
    r.lend("display", false)?;
    let let_go = r.keyed()?;
    r.key(POWER, 0)?;
    want!("the display taken back with the power key down", &[(POWER, 0)], &let_go);
    Ok(Outcome::Pass { evidence: "volume up and power, taken away while down, were released in the guest at once".into() })
}

/// The keys the pair means here: with a home key, nothing special happens to the volume keys.
fn pair(r: &mut dyn Rig) -> Result<Outcome, String> {
    pair_as(r, device::home_keys().len() > 1)
}

fn pair_as(r: &mut dyn Rig, home: bool) -> Result<Outcome, String> {
    begin(r)?;
    for (a, b) in [(UP, DOWN), (DOWN, UP)] {
        r.key(a, 1)?;
        want!(&format!("{} down", name(a)), &[(a, 1)], &r.keyed()?);
        r.key(b, 1)?;
        let both = r.keyed()?;
        r.key(a, 0)?;
        let one = r.keyed()?;
        r.key(a, 1)?;
        r.key(a, 0)?;
        let again = r.keyed()?;
        r.key(b, 0)?;
        let none = r.keyed()?;
        if home {
            want!(&format!("{} joins {}", name(b), name(a)), &[(a, 0)], &both);
            want!("one of the pair up", &[], &one);
            want!("it goes down again while the other is still held", &[], &again);
            want!("both up", &[], &none);
        } else {
            want!(&format!("{} joins {} (this phone has a home key)", name(b), name(a)), &[(b, 1)], &both);
            want!("one up", &[(a, 0)], &one);
            want!("again", &[(a, 1), (a, 0)], &again);
            want!("the other up", &[(b, 0)], &none);
        }
        press(r, a)?;
        want!("the next press", &[(a, 1), (a, 0)], &r.keyed()?);
    }
    if !home {
        return Ok(Outcome::Pass { evidence: "this phone has a home key: both volume keys together reach the guest as pressed".into() });
    }
    Ok(Outcome::Pass { evidence: "both volume keys, in either order: the first one released in the guest, nothing until both are up, then keys work again".into() })
}

/// The bridge alone also across a hand-over with the pair held. (On the phone's own keys that may take as long as going
/// home does.)
fn pair_and_across(r: &mut dyn Rig) -> Result<Outcome, String> {
    let home = device::home_keys().len() > 1;
    let o = pair_as(r, home)?;
    if home && matches!(o, Outcome::Pass { .. }) { across(r) } else { Ok(o) }
}

fn across(r: &mut dyn Rig) -> Result<Outcome, String> {
    begin(r)?;
    r.key(UP, 1)?;
    r.key(DOWN, 1)?;
    r.keyed()?;
    r.lend("buttons", false)?;
    r.lend("buttons", true)?;
    r.key(UP, 0)?;
    r.key(DOWN, 0)?;
    // a second release of a key that is up already changes nothing in a guest
    let got: Keys = r.keyed()?.into_iter().filter(|k| k.1 != 0).collect();
    want!("the pair held across a hand-over", &[], &got);
    press(r, DOWN)?;
    want!("the next press", &[(DOWN, 1), (DOWN, 0)], &r.keyed()?);
    Ok(Outcome::Pass { evidence: "both volume keys, in either order: the first one released in the guest, nothing until both are up, also across a hand-over, then keys work again".into() })
}

/// Seconds until mothershipOS has the display.
fn until_home(p: &mut Phone, max: Duration) -> Result<Option<f32>, String> {
    let t = Instant::now();
    while t.elapsed() < max {
        if p.holder("display")? == "host" {
            return Ok(Some(t.elapsed().as_secs_f32()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(None)
}

/// `hold`: how long the keys are held to go home. `short`: less was enough. `held`: when it worked.
fn judge_home(hold: f32, short: bool, held: Option<f32>, saw: &[(u16, i32)], keys: &[u16]) -> Result<f32, Outcome> {
    const AT: &str = "crates/mothershipd/src/homekey.rs";
    if short {
        return Err(fail(format!("the home keys held {:.1} s already took the screen back (expected {hold} s)", hold * SHORT), AT));
    }
    let Some(s) = held else {
        return Err(fail(format!("the home keys held {} s: expected the screen back with mothershipOS after {hold} s, the VM still has it", hold + SWITCH), AT));
    };
    // (switching the session back to the panel takes a moment, up to 3 s where a lease is revoked)
    if s < hold - 0.1 || s > hold + SWITCH {
        return Err(fail(format!("the screen came back after {s:.1} s, expected {hold} s and a moment for the switch"), AT));
    }
    // held twice (too short, then long enough): the pair's first key pressed and released each time, or nothing with a
    // home key
    let one = [(keys[0], 1), (keys[0], 0)];
    let expect: Keys = if keys.len() > 1 { [one, one].concat() } else { vec![] };
    want("going home", &expect, saw)?;
    Ok(s)
}

/// Clearly less than the hold, as a part of it.
const SHORT: f32 = 0.6;
/// Seconds the switch back may take.
const SWITCH: f32 = 4.0;

/// The way home, on the phone's own keys: held for less than the phone's time nothing, held that long the screen is
/// mothershipOS' again.
fn home(r: &mut Phone) -> Result<Outcome, String> {
    let (keys, hold) = (device::home_keys(), device::home_hold_s() as f32);
    begin(r)?;
    if r.holder("display")? == "host" {
        return Err("the display was lent, but mothershipd says the host has it".into());
    }
    // mothershipd ignores the home keys for 1.5 s after a hand-over (handover.rs DEBOUNCE): without this wait a hold that
    // is too short to count and one that was ignored look the same
    std::thread::sleep(Duration::from_secs(2));
    let press = |r: &mut Phone, on: i32| keys.iter().try_for_each(|k| r.key(*k, on));
    press(r, 1)?;
    std::thread::sleep(Duration::from_secs_f32(hold * SHORT));
    press(r, 0)?;
    std::thread::sleep(Duration::from_secs_f32(hold * SHORT)); // a hold that wasn't ended would be due now
    let short = r.holder("display")? == "host";
    press(r, 1)?;
    let held = if short { None } else { until_home(r, Duration::from_secs_f32(hold + SWITCH))? };
    let _ = press(r, 0);
    let saw = r.keyed()?;
    let _ = r.lend("display", false);
    match judge_home(hold, short, held, &saw, &keys) {
        Ok(s) => Ok(Outcome::Pass { evidence: format!("{} held: the screen back after {s:.1} s (the hold is {hold} s), not after {:.1} s", device::home_key_name().unwrap_or_default(), hold * SHORT) }),
        Err(o) => Ok(o),
    }
}

fn judge_device(d: &Value) -> Result<(), String> {
    let mut got: Vec<u64> = d["keys"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    got.sort();
    let want = [DOWN, UP, POWER, WAKE].map(u64::from);
    let missing: Vec<_> = want.iter().filter(|k| !got.contains(k)).collect();
    if !missing.is_empty() {
        return Err(format!("the guest's buttons device lacks keys {missing:?}"));
    }
    if got.len() != want.len() {
        return Err(format!("the guest's buttons device has {} keys, expected only {want:?} (a system takes it for a keyboard and hides its on-screen one)", got.len()));
    }
    if d["name"] != "mship-keys" {
        return Err(format!("the name is {}, expected mship-keys", d["name"]));
    }
    Ok(())
}

fn guest_device(ctx: &mut dyn Ctx) -> Outcome {
    if ctx.handles("keys").is_empty() {
        return Outcome::NotHere { why: "no keys handle".into() };
    }
    match ctx.guest("keys.start", json!({})).and_then(|d| judge_device(&d)) {
        Ok(()) => Outcome::Pass { evidence: "mship-keys in the guest: volume up, volume down, power, wake-up, nothing else".into() },
        Err(e) => fail(e, "the launcher's --input for keys.sock (mship-launch android.rs: keyboard, linux.rs: custom)"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::touch::fake::{Fault::*, *};
    use super::*;

    fn yes(r: &mut dyn Rig) -> Result<Outcome, String> {
        pair_as(r, true)
    }

    #[test]
    fn a_bridge_that_keeps_the_contract_passes() {
        for f in [keys, wake, not_lent, held, release, yes, across] as [fn(&mut dyn Rig) -> Result<Outcome, String>; 7] {
            let o = f(&mut Fake::new(None)).unwrap();
            assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
        }
        let mut f = Fake::new(None);
        f.pair = false;
        assert!(matches!(pair_as(&mut f, false), Ok(Outcome::Pass { .. })));
    }

    #[test]
    fn faults_go_red() {
        assert!(!passes(wake, NoWake));
        assert!(!passes(not_lent, KeysWhenNotLent));
        assert!(!passes(held, KeysHeldLeak));
        assert!(!passes(release, KeyStuck));
        assert!(!passes(yes, PairLeaks) && !passes(yes, PairNeverEnds) && !passes(across, PairNeverEnds));
    }

    #[test]
    fn going_home() {
        let one = [(UP, 1), (UP, 0), (UP, 1), (UP, 0)];
        let pair = [UP, DOWN];
        assert!(judge_home(1.0, false, Some(1.1), &one, &pair).is_ok());
        assert!(judge_home(3.0, false, Some(3.1), &[], &[217]).is_ok());
        assert!(judge_home(1.0, true, Option::None, &one, &pair).is_err());
        assert!(judge_home(1.0, false, Option::None, &one, &pair).is_err());
        assert!(judge_home(3.0, false, Some(1.0), &[], &[217]).is_err()); // the pair's time for a single key
        assert!(judge_home(1.0, false, Some(5.5), &one, &pair).is_err());
        assert!(judge_home(1.0, false, Some(1.1), &[(UP, 1), (DOWN, 1)], &pair).is_err());
    }

    #[test]
    fn devices() {
        assert!(judge_device(&json!({"name": "mship-keys", "keys": [114, 115, 116, 143]})).is_ok());
        assert!(judge_device(&json!({"name": "mship-keys", "keys": [114, 115, 116]})).unwrap_err().contains("143"));
        assert!(judge_device(&json!({"name": "mship-keys", "keys": [1, 2, 114, 115, 116, 143]})).unwrap_err().contains("only"));
        assert!(judge_device(&json!({"name": "Crosvm Virtio Keyboard", "keys": [114, 115, 116, 143]})).is_err());
    }
}
