//! mship.fingerprint: docs/contracts/mship.fingerprint-1.md
//!
//! The far end is the reader's matcher in the secure world: a group number only this run uses comes back from it, and
//! its challenges are its own. A touch needs a finger: fingerprint.finger is for a person. No template is made or removed.
//!
//! No case: enrolment and matching (a finger), removing templates (needs one enrolled), a challenge's 10 minutes, `no_space`.

use serde_json::{Value, json};

use super::sensors::phone::{self, Phone, Real, Run, attach, detach, fail, guest, offered, outcome, status, wait_status};
use crate::{Case, Ctx, Level, Outcome};

const CTL: &str = "/run/mothership/fingerprint.sock";
const LOG: &str = "journalctl -u mship-fingerprint";
const CODE: &str = "mship-devices fingerprint/main.rs";
const GROUP: &str = "fingerprint";

pub fn cases() -> Vec<Case> {
    macro_rules! case {
        ($name:literal, $level:ident, $f:ident, $what:literal) => {
            Case { name: $name, what: $what, level: Level::$level, run: |c| outcome($f(c, &mut Real::default())) }
        };
    }
    vec![
        case!("fingerprint.reader", Host, reader, "The fingerprint reader is offered, but does not work"),
        case!("fingerprint.session", Data, session, "The VM cannot use the reader: no enrolling, no unlocking"),
        case!("fingerprint.refuses", Data, refuses, "A VM could enrol a finger without its user's screen lock"),
        case!("fingerprint.waits", Data, waits, "The reader does not start or cannot be stopped"),
        case!("fingerprint.lent", Lifecycle, lent, "A VM keeps using the reader after it was taken back"),
        case!("fingerprint.restart", Lifecycle, restart, "After the reader's service restarts, unlocking by finger stays dead in the VM"),
        case!("fingerprint.killed", Lifecycle, killed, "After a VM crashes the reader stays on, with its templates loaded"),
        case!("fingerprint.finger", Data, finger, "Enrolling or unlocking with a finger does not work"),
    ]
}

/// The handle, with a reader that came up.
fn behind(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Result<Value, Outcome> {
    let h = offered(ctx, p, "fingerprint")?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["hw"] != true {
        return fail(format!("the reader did not come up: {} (the handle says present: {})", s["error"], h["present"]), LOG);
    }
    if h["present"] != true {
        return fail("the reader works, the handle says it is not present", CODE);
    }
    Ok(h)
}

fn reader(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = behind(ctx, p)?;
    let c = &h["caps"];
    let place = &c["location"];
    let panel = ctx.handles("display").iter().find(|d| d["id"] == "display:panel0").map(|d| (d["caps"]["width"].as_f64(), d["caps"]["height"].as_f64()));
    let inside = match (place["x"].as_f64(), place["y"].as_f64(), panel) {
        // a side reader may lie on the very edge
        (Some(x), Some(y), Some((Some(w), Some(h)))) => (0.0..=w).contains(&x) && (0.0..=h).contains(&y),
        (Some(_), Some(_), _) => true,
        _ => place.is_null(),
    };
    if !["rear", "side", "under_display", "other"].iter().any(|t| c["sensor_type"] == *t) || c["max_templates"].as_u64().is_none_or(|n| n == 0) || !c["vendor"].is_string()
        || c["hw_auth_token"] != false || !inside
    {
        return fail(format!("the handle's caps are not the contract's: {c}"), "/etc/mothership/fingerprint.json and fingerprint/main.rs, handle");
    }
    Ok(format!("the matcher is up; {} reader, {} templates per user", c["sensor_type"], c["max_templates"]))
}

fn ask(ctx: &mut dyn Ctx, q: Value) -> Result<Value, Outcome> {
    guest(ctx, "fingerprint.ask", q)
}

/// A request that must be ok.
fn done(ctx: &mut dyn Ctx, q: Value) -> Result<Value, Outcome> {
    let op = q["op"].clone();
    let r = ask(ctx, q)?;
    if r["ok"] != true {
        return fail(format!("{op}: refused: {}", r["error"]), LOG);
    }
    Ok(r)
}

/// A request that must be refused with `why`.
fn refused(ctx: &mut dyn Ctx, q: Value, why: &str) -> Result<(), Outcome> {
    let op = q["op"].clone();
    let r = ask(ctx, q)?;
    if r["ok"] != false || r["error"] != why {
        return fail(format!("{op}: expected the error {why}, got ok: {}, error: {}", r["ok"], r["error"]), CODE);
    }
    Ok(())
}

fn event(ctx: &mut dyn Ctx, name: &str, ms: u64) -> Result<Value, Outcome> {
    guest(ctx, "fingerprint.event", json!({"event": name, "ms": ms}))
}

fn state(ctx: &mut dyn Ctx, attached: bool, when: &str) -> Result<(), Outcome> {
    let e = event(ctx, "state", 3000)?;
    if e["attached"] != attached {
        return fail(format!("{when}: expected the event state with attached {attached}, got {e}"), CODE);
    }
    Ok(())
}

/// Lent and connected.
fn begin(ctx: &mut dyn Ctx) -> Result<(), Outcome> {
    attach(ctx, GROUP)?;
    guest(ctx, "fingerprint.connect", Value::Null)?;
    state(ctx, true, "connected while lent")
}

/// A user group no VM has templates for.
fn gid(p: &mut dyn Phone) -> u32 {
    1_000_000 + p.random(1_000_000)
}

fn session(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = behind(ctx, p)?;
    begin(ctx)?;
    let ours = h["versions"][0].as_str().unwrap_or("1.0");
    let r = done(ctx, json!({"op": "hello", "versions": ["99.0", ours]}))?;
    if r["version"] != ours || r["attached"] != true || r["caps"] != h["caps"] {
        return fail(format!("hello: version {}, attached {}, caps {}; expected {ours}, true and the handle's caps", r["version"], r["attached"], r["caps"]), CODE);
    }
    if !done(ctx, json!({"op": "hello", "versions": ["99.0"]}))?["version"].is_null() {
        return fail("hello with only version 99.0 was not refused with version null", CODE);
    }
    let g = gid(p);
    let id = done(ctx, json!({"op": "set_active_group", "gid": g}))?["authenticator_id"].clone();
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["group"] != g {
        return fail(format!("the guest chose group {g}, the matcher has {}", s["group"]), CODE);
    }
    if done(ctx, json!({"op": "enumerate"}))?["fids"] != json!([]) {
        return fail("a new user group has templates: another group's are visible", "fingerprint/main.rs, load_group");
    }
    if !id.is_u64() || done(ctx, json!({"op": "authenticator_id"}))?["authenticator_id"] != id {
        return fail(format!("authenticator_id is not steady: {id} first"), CODE);
    }
    let a = done(ctx, json!({"op": "challenge"}))?["challenge"].clone();
    let b = done(ctx, json!({"op": "challenge"}))?["challenge"].clone();
    done(ctx, json!({"op": "revoke_challenge", "challenge": b}))?;
    if a.as_u64().unwrap_or(0) == 0 || a == b {
        return fail(format!("the matcher's challenges are not fresh: equal: {}", a == b), "fingerprint/tee.rs, enrol_challenge");
    }
    Ok(format!("version {ours}; group {g} from the guest is the matcher's, empty; two different challenges from the matcher"))
}

fn refuses(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    begin(ctx)?;
    let hat = |c: u64| json!({"op": "enroll", "timeout_s": 10, "hat": {"challenge": c, "user_id": 1, "authenticator_id": 0, "authenticator_type": 1, "timestamp": 0, "mac": ""}});
    refused(ctx, json!({"op": "enumerate"}), "no_group")?;
    refused(ctx, json!({"op": "authenticate"}), "no_group")?;
    refused(ctx, hat(1), "no_group")?;
    done(ctx, json!({"op": "set_active_group", "gid": gid(p)}))?;
    refused(ctx, hat(1), "no_challenge")?;
    let c = done(ctx, json!({"op": "challenge"}))?["challenge"].as_u64().unwrap_or(0);
    refused(ctx, hat(c ^ 1), "bad_token")?;
    let mut nobody = hat(c);
    nobody["hat"]["user_id"] = json!(0);
    refused(ctx, nobody, "bad_token")?;
    done(ctx, json!({"op": "revoke_challenge", "challenge": c}))?;
    refused(ctx, hat(c), "no_challenge")?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if !s["active"].is_null() {
        return fail(format!("after refused enrolments the reader still runs {}", s["active"]), CODE);
    }
    Ok("no enrolment without a group, a challenge, the right challenge, a user, or after the challenge was revoked".into())
}

fn waits(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    begin(ctx)?;
    done(ctx, json!({"op": "set_active_group", "gid": gid(p)}))?;
    for (op, kind) in [("detect", "Detect"), ("authenticate", "Authenticate")] {
        done(ctx, json!({"op": op}))?;
        p.sleep(700); // a sensor that fails to arm gives up after three tries
        let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
        if s["active"] != kind {
            let e = event(ctx, "error", 0)?;
            if e.is_null() && op == "detect" && !event(ctx, "interaction", 0)?.is_null() {
                return Err(Outcome::Manual { todo: "Something touches the fingerprint reader: leave it free and run fingerprint.waits again".into() });
            }
            return fail(format!("{op}: the reader should wait for a finger, it runs {}; its error: {}", s["active"], e["code"]), LOG);
        }
        done(ctx, json!({"op": "cancel"}))?;
        let e = event(ctx, "error", 3000)?;
        if e["code"] != "canceled" {
            return fail(format!("{op}, cancel: expected the event error canceled, got {e}"), CODE);
        }
        let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
        if !s["active"].is_null() {
            return fail(format!("{op}, cancel: the reader still runs {}", s["active"]), CODE);
        }
    }
    Ok("the reader armed and waited for a finger, for a touch and for a match, and ended when canceled".into())
}

fn finger(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    Err(Outcome::Manual { todo: "In an Android VM that has the reader: enrol a finger in Settings, lock, unlock with it, try another finger (refused), \
                                 restart the phone and unlock again".into() })
}

// ---------------------------------------------------------------- lifecycle

fn no_reader(ctx: &mut dyn Ctx, when: &str) -> Result<(), Outcome> {
    for op in ["set_active_group", "enumerate", "challenge", "authenticate", "detect"] {
        refused(ctx, json!({"op": op, "gid": 1}), "not_attached").map_err(|o| match o {
            Outcome::Fail { what, look_at } => Outcome::Fail { what: format!("{when}, {what}"), look_at },
            o => o,
        })?;
    }
    if done(ctx, json!({"op": "hello", "versions": ["1.0"]}))?["attached"] != false {
        return fail(format!("{when}, hello says attached"), CODE);
    }
    Ok(())
}

fn lent(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    detach(ctx, GROUP)?;
    guest(ctx, "fingerprint.connect", Value::Null)?;
    state(ctx, false, "connected while empty")?;
    no_reader(ctx, "before lending")?;
    for round in ["lent", "lent again"] {
        attach(ctx, GROUP)?;
        state(ctx, true, round)?;
        // fresh: the group from before is gone
        refused(ctx, json!({"op": "enumerate"}), "no_group")?;
        done(ctx, json!({"op": "set_active_group", "gid": gid(p)}))?;
        done(ctx, json!({"op": "detect"}))?;
        detach(ctx, GROUP)?;
        let e = event(ctx, "error", 3000)?;
        if e["code"] != "canceled" {
            return fail(format!("taken back while it waited for a finger: expected the event error canceled, got {e}"), "fingerprint/main.rs, release");
        }
        state(ctx, false, "taken back")?;
        no_reader(ctx, "taken back")?;
        asleep(p, "taken back")?;
    }
    Ok("twice: nothing without the handle; lent: attached, no group from before; taken back while waiting: canceled, the group unloaded, the reader asleep".into())
}

fn asleep(p: &mut dyn Phone, when: &str) -> Result<(), Outcome> {
    let (s, ok) = wait_status(p, CTL, 5000, |s| s["lent"].is_null() && s["active"].is_null() && s["group"].is_null());
    if !ok {
        return fail(format!("{when}: lent to {}, running {}, group {}", s["lent"], s["active"], s["group"]), CODE);
    }
    Ok(())
}

fn restart(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    begin(ctx)?;
    phone::restart(ctx, "fingerprint")?;
    if guest(ctx, "fingerprint.closed", json!({"ms": 5000}))? != true {
        return fail("the service restarted, the guest's old connection stays open: its HAL never reconnects", CODE);
    }
    let me = ctx.vm().name;
    let (s, ok) = wait_status(p, CTL, 15_000, |s| s["hw"] == true && s["lent"] == me.as_str());
    if !ok {
        return fail(format!("15 s after the restart: reader up: {} ({}), lent to {}", s["hw"], s["error"], s["lent"]), "journalctl -u mship-fingerprint -u mothershipd");
    }
    guest(ctx, "fingerprint.connect", Value::Null)?;
    state(ctx, true, "connected after the restart")?;
    done(ctx, json!({"op": "set_active_group", "gid": gid(p)}))?;
    done(ctx, json!({"op": "challenge"}))?;
    Ok("after the restart the VM has the reader again and the matcher answers".into())
}

fn killed(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    begin(ctx)?;
    done(ctx, json!({"op": "set_active_group", "gid": gid(p)}))?;
    done(ctx, json!({"op": "detect"}))?;
    phone::killed(ctx, p, |p| {
        asleep(p, "5 s after the VM died")?;
        Ok("a killed VM's reader went to sleep, its group unloaded".into())
    })
}

#[cfg(test)]
mod tests {
    use super::super::sensors::fake::*;
    use super::*;

    #[derive(Clone, Copy, PartialEq)]
    enum Bad {
        None,
        NoHw,
        Group,
        SameChallenge,
        AnyToken,
        NoArm,
        NoCancel,
        KeepsReader,
        KeepsGroup,
    }

    fn world(bad: Bad) -> (FakeCtx, FakePhone) {
        let w = Shared::default();
        let caps = json!({"sensor_type": "side", "location": {"x": 1080, "y": 900, "radius": 40}, "vendor": "fpc", "max_templates": 5, "hw_auth_token": false});
        let h = json!({"id": "fingerprint:0", "versions": ["1.0"], "present": true, "caps": caps});
        let guest = Box::new(move |cmd: &str, a: &Value, w: &mut World| {
            let has = w.attached || bad == Bad::KeepsReader;
            // the handle moved: as the service does on attach and release
            if w.v.insert("was".into(), json!(w.attached)).is_some_and(|x| x != w.attached) {
                w.v.insert("state".into(), json!(1));
                if w.v.remove("active").is_some() {
                    w.v.insert("error".into(), json!(1));
                }
                if bad != Bad::KeepsGroup {
                    w.v.remove("group");
                }
                w.v.remove("challenge");
            }
            let err = |e: &str| Ok(json!({"ok": false, "error": e}));
            Ok(match cmd {
                "fingerprint.connect" => {
                    w.v.insert("state".into(), json!(1));
                    Value::Null
                }
                "fingerprint.closed" => json!(true),
                "fingerprint.event" => match a["event"].as_str().unwrap() {
                    "state" if w.v.remove("state").is_some() => json!({"event": "state", "attached": w.attached}),
                    "error" if w.v.remove("error").is_some() => json!({"event": "error", "code": "canceled"}),
                    _ => Value::Null,
                },
                _ => {
                    let op = a["op"].as_str().unwrap();
                    if op == "hello" {
                        let v = a["versions"].as_array().unwrap().contains(&json!("1.0")).then_some("1.0");
                        return Ok(json!({"ok": true, "version": v, "attached": has, "caps": caps}));
                    }
                    if !has {
                        return err("not_attached");
                    }
                    if ["enumerate", "authenticate", "enroll", "authenticator_id"].contains(&op) && !w.v.contains_key("group") {
                        return err("no_group");
                    }
                    let mut r = json!({"ok": true, "fids": [], "authenticator_id": 9});
                    match op {
                        "set_active_group" => drop(w.v.insert("group".into(), if bad == Bad::Group { json!(0) } else { a["gid"].clone() })),
                        "challenge" => {
                            let n = w.v.get("n").and_then(Value::as_u64).unwrap_or(76) + u64::from(bad != Bad::SameChallenge);
                            w.v.insert("n".into(), json!(n));
                            w.v.insert("challenge".into(), json!(n));
                            r["challenge"] = json!(n);
                        }
                        "revoke_challenge" => drop(w.v.remove("challenge")),
                        "enroll" => match w.v.get("challenge") {
                            None => return err("no_challenge"),
                            Some(c) if bad != Bad::AnyToken && (*c != a["hat"]["challenge"] || a["hat"]["user_id"] == 0) => return err("bad_token"),
                            _ => drop(w.v.insert("active".into(), json!("Enroll"))),
                        },
                        "detect" if bad != Bad::NoArm => drop(w.v.insert("active".into(), json!("Detect"))),
                        "authenticate" => drop(w.v.insert("active".into(), json!("Authenticate"))),
                        "cancel" if bad != Bad::NoCancel => {
                            w.v.remove("active");
                            w.v.insert("error".into(), json!(1));
                        }
                        _ => {}
                    }
                    r
                }
            })
        });
        let c = FakeCtx { w: w.clone(), handles: vec![h], guest, attach_fails: false, ported: true, keeps: false };
        let mut p = FakePhone::new(&w);
        p.control = Box::new(move |_, _, w| {
            let up = w.attached || bad == Bad::KeepsReader;
            Ok(json!({"hw": bad != Bad::NoHw, "error": "sensor init: -5", "lent": up.then_some("handle-test"), "active": w.v.get("active").filter(|_| up),
                      "group": w.v.get("group").filter(|_| up || bad == Bad::KeepsGroup)}).to_string())
        });
        (c, p)
    }

    type Body = fn(&mut dyn Ctx, &mut dyn Phone) -> Run;

    fn run(f: Body, bad: Bad) -> Outcome {
        let (mut c, mut p) = world(bad);
        outcome(f(&mut c, &mut p))
    }

    #[test]
    fn a_good_reader_passes() {
        for f in [reader, session, refuses, waits, lent, restart, killed] as [Body; 7] {
            passes(run(f, Bad::None));
        }
        assert!(matches!(run(finger, Bad::None), Outcome::Manual { .. }));
    }

    #[test]
    fn faults_go_red() {
        fails(run(reader, Bad::NoHw), "sensor init");
        fails(run(session, Bad::Group), "the matcher has 0");
        fails(run(session, Bad::SameChallenge), "not fresh");
        fails(run(refuses, Bad::AnyToken), "bad_token");
        fails(run(waits, Bad::NoArm), "should wait for a finger");
        fails(run(waits, Bad::NoCancel), "expected the event error canceled");
        fails(run(lent, Bad::KeepsReader), "not_attached");
        fails(run(lent, Bad::KeepsGroup), "group");
        fails(run(killed, Bad::KeepsReader), "5 s after the VM died");
    }

    #[test]
    fn no_reader_on_this_phone() {
        let (mut c, mut p) = world(Bad::None);
        c.handles.clear();
        for f in [reader, session, refuses, waits, lent, restart, killed, finger] as [Body; 8] {
            assert!(matches!(outcome(f(&mut c, &mut p)), Outcome::NotHere { .. }));
        }
        p.files.insert("/etc/mothership".into(), vec!["fingerprint.json".into()]);
        fails(outcome(reader(&mut c, &mut p)), "no fingerprint handle is published");
    }
}
