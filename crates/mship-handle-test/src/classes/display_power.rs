//! mship.display-power: the guest's screen off/on lines and its brightness, seen at the panel's CRTC and backlight.

use std::time::Duration;

use serde_json::{Value, json};

use super::display::{Verdict, attach, detach, eye::Eye, eye::PRESENTER, fail, guest, on_panel, show, shown, slot, token};
use crate::{Case, Ctx, Level, Outcome};

macro_rules! case {
    ($level:ident $name:literal, $what:literal, $f:ident) => {
        Case { name: $name, what: $what, level: Level::$level, run: |c| on_panel(c, $f) }
    };
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(Data "display-power: off and on", "a VM's screen doesn't switch off, or stays dark", off_and_on),
        case!(Data "doze counts as on", "a VM's always-on screen is dark", doze_is_on),
        case!(Data "brightness follows the guest and returns", "a VM's brightness slider does nothing, or the phone stays too dark afterwards", brightness),
        case!(Lifecycle "lent while the guest's screen is off", "the panel lights up for a VM that sleeps", attach_while_off),
        case!(Lifecycle "ignored while the host has the display", "a VM in the background switches the phone's screen off", ignored_while_away),
    ]
}

const LOOK: &str = "mship-launch/src/android.rs (the kernel log's follower, SIGUSR1/2 to mship-presenter), mship-presenter's power state";

fn here(c: &dyn Ctx) -> Result<(), Outcome> {
    match slot(c, "mship.display-power") {
        Some(_) => Ok(()),
        None => Err(Outcome::NotHere { why: "this test VM has no display-power slot".into() }),
    }
}

fn mode(c: &mut dyn Ctx, m: &str) -> Result<(), Outcome> {
    guest(c, "display-power.mode", json!({"mode": m})).map(|_| ())
}

/// The panel is dark (its CRTC scans nothing out, no backlight) within 2 s.
fn dark(e: &mut dyn Eye, after: &str) -> Result<(), Outcome> {
    let mut what = String::new();
    for _ in 0..20 {
        let (s, l) = (e.scan().map_err(|x| fail(x, "run as root"))?, e.backlight());
        match (s, l) {
            (None, None | Some((0, _))) => return Ok(()),
            (Some(s), _) => what = format!("the panel still scans out {}'s picture", s.by),
            (None, Some((n, of))) => what = format!("the panel's CRTC is off and its backlight is at {n} of {of}"),
        }
        e.sleep(Duration::from_millis(100));
    }
    Err(fail(format!("2 s after {after} {what}"), LOOK))
}

/// It stays dark for a second.
fn stays_dark(e: &mut dyn Eye, why: &str) -> Result<(), Outcome> {
    for _ in 0..10 {
        if let Some(s) = e.scan().map_err(|x| fail(x, "run as root"))? {
            return Err(fail(format!("{why}, and the panel came on (it scans out {}'s picture)", s.by), LOOK));
        }
        e.sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn lit(e: &mut dyn Eye) -> Result<(), Outcome> {
    match e.backlight() {
        Some((0, _)) => Err(fail("the picture is back and the backlight is off", LOOK)),
        _ => Ok(()),
    }
}

/// Whatever a case ends with, the guest's screen is on again (its state outlives the case).
fn then_on(c: &mut dyn Ctx, v: Verdict) -> Verdict {
    let on = mode(c, "ON");
    let v = v?;
    on?;
    Ok(v)
}

fn off_and_on(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    here(c)?;
    let v = (|| {
        mode(c, "ON")?;
        attach(c)?;
        let t = token();
        let d = show(c, "dumb", t, Value::Null)?;
        shown(c, e, &d, None)?;
        mode(c, "OFF")?;
        dark(e, "the guest's OFF")?;
        // a frame drawn while off: it doesn't wake the panel, and is the one that comes with ON
        let d = show(c, "dumb", t + 1, Value::Null)?;
        stays_dark(e, "the guest drew a frame while its screen is off")?;
        mode(c, "ON")?;
        shown(c, e, &d, Some(t))?;
        lit(e)?;
        Ok("OFF: CRTC and backlight off, a new frame leaves it off; ON: that frame is on the panel".into())
    })();
    then_on(c, v)
}

fn doze_is_on(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    here(c)?;
    let v = (|| {
        attach(c)?;
        let d = show(c, "dumb", token(), Value::Null)?;
        for m in ["DOZE", "DOZE_SUSPEND", "ON_SUSPEND"] {
            mode(c, "OFF")?;
            dark(e, "the guest's OFF")?;
            mode(c, m)?;
            shown(c, e, &d, None).map_err(|o| match o {
                Outcome::Fail { what, .. } => fail(format!("after {m}: {what}"), LOOK),
                o => o,
            })?;
        }
        Ok("DOZE, DOZE_SUSPEND and ON_SUSPEND each switched the panel on".into())
    })();
    then_on(c, v)
}

fn attach_while_off(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    here(c)?;
    let v = (|| {
        let d = show(c, "dumb", token(), Value::Null)?;
        mode(c, "OFF")?;
        e.sleep(Duration::from_millis(500));
        attach(c)?;
        dark(e, "the display was lent to a guest whose screen is off")?;
        stays_dark(e, "the guest's screen is off")?;
        mode(c, "ON")?;
        shown(c, e, &d, None)?;
        lit(e)?;
        Ok("dark until the guest's ON, then its picture".into())
    })();
    then_on(c, v)
}

fn ignored_while_away(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    here(c)?;
    let v = (|| {
        mode(c, "ON")?;
        // lending switches the screen on: the host's panel is lit afterwards
        attach(c)?;
        let d = show(c, "dumb", token(), Value::Null)?;
        shown(c, e, &d, None)?;
        mode(c, "OFF")?;
        dark(e, "the guest's OFF")?;
        detach(c)?;
        let host_on = |e: &mut dyn Eye, when: &str| {
            let mut n = 0;
            for _ in 0..30 {
                n = if matches!(e.scan(), Ok(Some(s)) if s.by != PRESENTER) && !matches!(e.backlight(), Some((0, _))) { n + 1 } else { 0 };
                if n == 10 {
                    return Ok(());
                }
                e.sleep(Duration::from_millis(100));
            }
            Err(fail(format!("{when} the phone's own screen is dark"), "sway-mship's lease end, mothershipd's brightness; who follows the guest's power lines while it has no display"))
        };
        host_on(e, "after the display went back from a guest whose screen is off")?;
        mode(c, "ON")?;
        mode(c, "OFF")?;
        host_on(e, "after an OFF of a guest without the display")?;
        Ok("the host's screen came back lit from a sleeping guest and stayed lit through its OFF".into())
    })();
    then_on(c, v)
}

fn brightness(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    here(c)?;
    let Some((before, max)) = e.backlight() else { return Err(Outcome::NotHere { why: "this panel has no backlight device".into() }) };
    let look = "mothershipd/src/brightness.rs (vsock port 6900 of the guest, vm.json cid)";
    // a level in the middle of the range, away from the host's own
    let share = |n: u32| n as f64 / max as f64;
    let first = 14000 + (token() % 6000) as u32;
    let levels = if (share(before) - first as f64 / 65535.0).abs() < 0.1 { [first + 25000, first] } else { [first, first + 25000] };
    let v = (|| {
        attach(c)?;
        let d = show(c, "dumb", token(), Value::Null)?;
        shown(c, e, &d, None)?;
        let before = e.backlight().map_or(before, |b| b.0);
        let near = |n: u32, l: u32| (share(n) - l as f64 / 65535.0).abs() < 0.04;
        for l in levels {
            guest(c, "display-power.light", json!({"level": l}))?;
            let mut now = 0;
            // the host connects to a new lights server within some seconds
            for _ in 0..80 {
                now = e.backlight().map_or(0, |b| b.0);
                if near(now, l) {
                    break;
                }
                e.sleep(Duration::from_millis(100));
            }
            if !near(now, l) {
                return Err(fail(format!("the guest set its brightness to {:.0}%, the backlight is at {:.0}% ({now} of {max}) 8 s later", l as f64 / 655.35, share(now) * 100.0), look));
            }
        }
        guest(c, "display-power.light", json!({"level": 0}))?;
        e.sleep(Duration::from_millis(500));
        let now = e.backlight().map_or(0, |b| b.0);
        if !near(now, levels[1]) {
            return Err(fail(format!("brightness 0 must be ignored, the backlight went to {now} of {max}"), look));
        }
        detach(c)?;
        let mut now = 0;
        for _ in 0..20 {
            now = e.backlight().map_or(0, |b| b.0);
            if (share(now) - share(before)).abs() < 0.02 {
                return Ok(format!("the backlight followed {:.0}% and {:.0}%, ignored 0, and went back to the host's {now} of {max}", levels[0] as f64 / 655.35, levels[1] as f64 / 655.35));
            }
            e.sleep(Duration::from_millis(100));
        }
        Err(fail(format!("back with the host the backlight is at {now} of {max}, it was {before} before"), look))
    })();
    then_on(c, v)
}

#[cfg(test)]
mod tests {
    use super::super::display::tests::{Fake, Fault, failed};
    use super::*;

    #[test]
    fn a_good_phone_passes() {
        for f in [off_and_on, doze_is_on, attach_while_off, ignored_while_away, brightness] {
            let o = Fake::new(Fault::None).run(f);
            assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
        }
    }

    #[test]
    fn each_fault_is_seen() {
        assert!(failed(&Fake::new(Fault::NeverOff).run(off_and_on), "still scans out"));
        assert!(failed(&Fake::new(Fault::NeverOff).run(attach_while_off), "whose screen is off"));
        assert!(failed(&Fake::new(Fault::OffForgotten).run(attach_while_off), "still scans out"));
        assert!(failed(&Fake::new(Fault::Stale).run(off_and_on), "from before"));
        assert!(failed(&Fake::new(Fault::FixedLight).run(brightness), "8 s later"));
        assert!(failed(&Fake::new(Fault::Stuck).run(ignored_while_away), "own screen is dark"));
    }
}
