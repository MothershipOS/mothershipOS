//! mship.alarm: docs/contracts/mship.alarm-1.md
//!
//! The guest sets its clock's alarm and suspends itself, as Android does; nobody wakes it from outside. The phone itself is
//! kept awake: whether its own clock ends its suspend is measured by hand (Manual).

use std::time::{Duration, Instant};

use mship_core::api::{Op, VoteState, WakeReason};
use serde_json::{Value, json};

use super::power::{Res, api, keep_awake, state, until};
use super::touch::rig::fail;
use crate::{Case, Ctx, Level, Outcome};

/// s from the setting to the alarm: longer than the lead with which the VM is resumed
const IN_S: u64 = 8;

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("clock", "alarms come late or never while the phone sleeps", Host, clock),
        c("phone", "alarms come late or never while the phone sleeps", Host, phone),
        c("asleep", "an alarm of a sleeping VM rings late or never", Data, asleep),
        c("past", "a VM that falls asleep just as its alarm is due sleeps through it", Data, past),
        c("knocked", "a VM that was sent something while it slept is deaf after it wakes", Data, knocked),
        c("killed", "a stopped VM's alarm goes on waking the phone", Lifecycle, killed),
    ]
}

fn clock(ctx: &mut dyn Ctx) -> Outcome {
    let Some(h) = ctx.handles("alarm").into_iter().find(|h| h["id"] == "alarm:0") else { return ctx.unpublished("alarm") };
    match (&h["present"], &h["wake"]["works"]) {
        (Value::Bool(true), Value::Bool(true)) => Outcome::Pass { evidence: format!("alarm:0 is offered, its clock can wake the phone, {}", h["caps"]) },
        (Value::Bool(true), _) => Outcome::NotHere { why: format!("the phone stays awake for alarms: {}", h["wake"]["why"].as_str().unwrap_or("device.json says nothing")) },
        _ => Outcome::NotHere { why: h["why"].as_str().unwrap_or("not offered").into() },
    }
}

fn phone(_: &mut dyn Ctx) -> Outcome {
    Outcome::Manual { todo: "An alarm in a VM, 3 minutes ahead; screen off, and an RTC wake of the phone set beforehand (rtcwake -m no -s 300). It rings on time; `mship power` counts a wake by alarm, `journalctl -u mothershipd` says how long the phone was suspended.".into() }
}

fn wakes(vm: &str, why: WakeReason) -> Res<u64> {
    Ok(state()?.slept.get(vm).and_then(|s| s.wakes.get(&why)).copied().unwrap_or(0) as u64)
}

/// What the guest measured: `slept_ms` of its suspend, `late_ms` its alarm against the time it was set for.
fn judge(g: &Value, least_ms: i64) -> Res<String> {
    let n = |k: &str| g[k].as_i64().ok_or(format!("the guest didn't say {k}: {g}"));
    let (slept, late) = (n("slept_ms")?, n("late_ms")?);
    if slept < least_ms {
        return Err(format!("the guest was suspended for {slept} ms only, expected at least {least_ms}"));
    }
    // the clock counts whole seconds
    if !(-1000..=1500).contains(&late) {
        return Err(format!("the alarm came {late} ms after its time (expected -1000 to 1500)"));
    }
    Ok(format!("suspended itself for {slept} ms, its alarm came {late} ms after its time"))
}

fn asleep(ctx: &mut dyn Ctx) -> Outcome {
    let vm = ctx.vm().name;
    let r = (|| {
        keep_awake()?;
        let before = wakes(&vm, WakeReason::Alarm)?;
        ctx.guest("alarm.sleep", json!({"in_s": IN_S, "after_ms": 300}))?;
        let s = until(|s| s.participants.get(&vm).is_some_and(|v| v.state == VoteState::Suspended)).map_err(|e| format!("the guest set an alarm and suspended; it never counted as asleep: {e}"))?;
        if s.slept.get(&vm).is_none_or(|s| s.alarm_ms.is_none()) {
            return Err("the guest is asleep, but mothershipd knows of no alarm".into());
        }
        let (t, max) = (Instant::now(), Duration::from_secs(IN_S + 5));
        while state()?.participants.get(&vm).is_some_and(|v| v.state == VoteState::Suspended) {
            if t.elapsed() > max {
                return Err(format!("still asleep {} s after its alarm was set", max.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if wakes(&vm, WakeReason::Alarm)? != before + 1 {
            return Err(format!("it woke, but not by its alarm: {:?}", state()?.slept.get(&vm)));
        }
        judge(&ctx.guest("alarm.slept", json!({"ms": 8000}))?, 3000)
    })();
    match r {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => {
            let _ = api(Op::VmWake { vm, reason: Default::default() });
            fail(e, "crosvm patch 0015 (pl031.rs); mothershipd alarm.rs, power.rs alarm_loop; the guest's rtc-pl031")
        }
    }
}

/// The alarm is due while the guest is on its way down.
fn past(ctx: &mut dyn Ctx) -> Outcome {
    let vm = ctx.vm().name;
    let r = (|| {
        keep_awake()?;
        ctx.guest("alarm.sleep", json!({"in_s": 1, "after_ms": 0}))?;
        std::thread::sleep(Duration::from_secs(4));
        judge(&ctx.guest("alarm.slept", json!({"ms": 5000})).map_err(|e| format!("4 s after an alarm 1 s ahead the guest doesn't answer: {e}"))?, 0)
    })();
    match r {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => {
            let _ = api(Op::VmWake { vm, reason: Default::default() });
            fail(e, "crosvm patch 0015: an alarm that is already due when the guest parks")
        }
    }
}

/// Someone connects to the guest while it is suspended. Its interrupt controller takes nothing then; the devices have to
/// signal again after the wake, or the guest never hears from them any more.
fn knocked(ctx: &mut dyn Ctx) -> Outcome {
    let vm = ctx.vm().name;
    let r = (|| {
        keep_awake()?;
        ctx.guest("alarm.sleep", json!({"in_s": IN_S + 4, "after_ms": 300}))?;
        until(|s| s.participants.get(&vm).is_some_and(|v| v.state == VoteState::Suspended)).map_err(|e| format!("the guest set an alarm and suspended; it never counted as asleep: {e}"))?;
        if ctx.guest("guest.hello", Value::Null).is_ok() {
            return Err("the guest answered while it counted as asleep: nothing was tried".into());
        }
        let t = Instant::now();
        while state()?.participants.get(&vm).is_some_and(|v| v.state == VoteState::Suspended) {
            if t.elapsed() > Duration::from_secs(IN_S + 9) {
                return Err("it didn't wake for its alarm".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let (t, mut last) = (Instant::now(), String::new());
        while t.elapsed() < Duration::from_secs(12) {
            match ctx.guest("guest.hello", Value::Null) {
                Ok(_) => return Ok(format!("a connection came while the guest was suspended; {:.1} s after its wake it answers", t.elapsed().as_secs_f32())),
                Err(e) => last = e,
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!("a connection came while the guest was suspended; awake again, it is deaf: {last}"))
    })();
    match r {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => {
            let _ = api(Op::VmWake { vm, reason: Default::default() });
            fail(e, "crosvm patch 0017 (virtio_pci_device.rs handle_pm_status_change): interrupts of the time the guest was suspended")
        }
    }
}

fn killed(ctx: &mut dyn Ctx) -> Outcome {
    let vm = ctx.vm().name;
    let r = (|| {
        keep_awake()?;
        ctx.guest("alarm.sleep", json!({"in_s": 600, "after_ms": 300}))?;
        until(|s| s.slept.get(&vm).is_some_and(|s| s.alarm_ms.is_some())).map_err(|e| format!("mothershipd knows of no alarm: {e}"))?;
        ctx.kill_vm()?;
        until(|s| s.slept.get(&vm).is_none_or(|s| s.alarm_ms.is_none())).map(|_| ()).map_err(|e| format!("the VM is gone, its alarm is still set: {e}"))
    })();
    let back = ctx.start_vm();
    match r.and(back) {
        Ok(()) => Outcome::Pass { evidence: "killed asleep with an alarm 600 s ahead: mothershipd dropped it".into() },
        Err(e) => fail(e, "power.rs table: frozen, clock.set"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_guest_measured() {
        assert!(judge(&json!({"slept_ms": 5900, "late_ms": -300}), 3000).is_ok());
        assert!(judge(&json!({"slept_ms": 5900, "late_ms": 2500}), 3000).unwrap_err().contains("2500 ms after"));
        assert!(judge(&json!({"slept_ms": 10, "late_ms": 0}), 3000).unwrap_err().contains("only"));
        assert!(judge(&json!({}), 0).is_err());
    }
}
