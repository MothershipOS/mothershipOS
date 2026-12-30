//! mship.nfc: docs/contracts/mship.nfc-1.md
//!
//! The controller that answers the guest is the service's own, chip or no chip: an answer in the guest proves the protocol
//! only. The far end here is the chip: what it says itself when it is asked past the service (/dev/nci0), and the state
//! the service has from the chip's own answers (`state` is polling only after the chip took the command).
//!
//! No case: reading a tag. nfc.tag is for a person who holds one to the phone; of it only the kind goes into the evidence.

use serde_json::{Value, json};

use super::sensors::phone::{self, Phone, Real, Run, attach, detach, fail, guest, offered, outcome, status, wait_status};
use crate::{Case, Ctx, Level, Outcome};

const CTL: &str = "/run/mothership/nfc.sock";
const LOG: &str = "journalctl -u mship-nfc";
const CODE: &str = "mship-devices nfc/nfcc.rs, command";
const GROUP: &str = "nfc";

const RESET: &str = "20000101";
const INIT: &str = "2001020000";
/// ISO-DEP, NFC-DEP and Type 2 tags, in poll mode
const MAP: &str = "21000a03040102050103020101";
/// NFC-A, B, F and V
const DISCOVER: &str = "210309040001010102010601";
const STOP: &str = "21060100";

pub fn cases() -> Vec<Case> {
    macro_rules! case {
        ($name:literal, $level:ident, $f:ident, $what:literal) => {
            Case { name: $name, what: $what, level: Level::$level, run: |c| outcome($f(c, &mut Real::default())) }
        };
    }
    vec![
        case!("nfc.chip", Host, chip, "NFC is offered to VMs, but no reader is behind it: tags are never found"),
        case!("nfc.controller", Data, controller, "NFC in the VM does not start, or its NFC service crashes"),
        case!("nfc.refuses", Data, refuses, "A VM could change the NFC chip for good, or reach its secure element"),
        case!("nfc.polls", Data, polls, "The VM never finds a tag, or the reader stays on: the battery drains"),
        case!("nfc.tag", Data, tag, "The VM does not notice a tag that is held to the phone"),
        case!("nfc.lent", Lifecycle, lent, "NFC does not stop when it is taken from the VM, or does not come back when lent again"),
        case!("nfc.restart", Lifecycle, restart, "After the NFC service restarts, the VM's NFC stays dead until it is switched off and on"),
        case!("nfc.killed", Lifecycle, killed, "After a VM crashes the reader keeps running: the battery drains"),
    ]
}

/// The handle, with a chip behind it.
fn behind(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Result<Value, Outcome> {
    let h = offered(ctx, p, GROUP)?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["chip"].is_null() {
        return fail(format!("the handle is offered, the service has no chip: {}", s["chip_error"].as_str().unwrap_or("it says nothing")), LOG);
    }
    Ok(h)
}

fn send(ctx: &mut dyn Ctx, packets: &[&str]) -> Result<(), Outcome> {
    guest(ctx, "nfc.send", json!({"packets": packets})).map(|_| ())
}

/// The packets that come within `ms`, or up to the first that begins with `until`.
fn take(ctx: &mut dyn Ctx, ms: u64, until: Option<&str>) -> Result<Vec<String>, Outcome> {
    let v = guest(ctx, "nfc.take", json!({"ms": ms, "until": until}))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|x| x[1].as_str().map(String::from)).collect())
}

/// Send one command; its answer. What else comes meanwhile isn't it.
fn ask(ctx: &mut dyn Ctx, packet: &str) -> Result<String, Outcome> {
    let answer = format!("{}{}", if packet.starts_with("20") { "40".to_string() } else { format!("4{}", &packet[1..2]) }, &packet[2..4]);
    send(ctx, &[packet])?;
    let got = take(ctx, 3000, Some(&answer))?;
    match got.iter().find(|p| p.starts_with(&answer)) {
        Some(p) => Ok(p.clone()),
        None => fail(format!("no answer to {packet} in 3 s"), format!("{CODE}; the slot's relay (mship-launch slots.rs)")),
    }
}

/// Send one command that must be taken: status 0.
fn told(ctx: &mut dyn Ctx, packet: &str) -> Result<(), Outcome> {
    let a = ask(ctx, packet)?;
    if a.get(6..8) != Some("00") {
        return fail(format!("{packet} was refused: {a}"), CODE);
    }
    Ok(())
}

/// From nothing to polling, as a stack starts.
fn begin(ctx: &mut dyn Ctx) -> Result<(), Outcome> {
    take(ctx, 100, None)?;
    for c in [RESET, INIT, MAP, DISCOVER] {
        told(ctx, c)?;
    }
    Ok(())
}

fn looks(s: &Value) -> bool {
    s["power"] == true && (s["state"] == "polling" || s["state"] == "tag")
}

fn polling(p: &mut dyn Phone, when: &str) -> Result<(), Outcome> {
    let (s, ok) = wait_status(p, CTL, 5000, looks);
    if !ok {
        return fail(format!("{when}, the chip doesn't look for tags after 5 s: {}, power {}, {}", s["state"], s["power"], s["error"]), LOG);
    }
    Ok(())
}

fn dark(p: &mut dyn Phone, ms: u64, when: &str) -> Result<(), Outcome> {
    let (s, ok) = wait_status(p, CTL, ms, |s| s["power"] == false);
    if !ok {
        return fail(format!("{when}, the chip still has power after {ms} ms: {}", s["state"]), "nfc/main.rs, detach; nfcc.rs, drive");
    }
    Ok(())
}

// ---------------------------------------------------------------- host

fn chip(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = behind(ctx, p)?;
    let has = |k: &str, w: &str| h["caps"][k].as_array().is_some_and(|a| a.iter().any(|x| x == w));
    if !has("technologies", "nfc-a") || !has("modes", "reader") {
        return fail(format!("the handle's caps are not the contract's: {}", h["caps"]), "nfc/main.rs, serve");
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if !s["lent"].is_null() {
        return fail(format!("{} holds the reader with no VM of the tests running", s["lent"]), LOG);
    }
    if s["power"] != false {
        return fail("nobody has the reader, and the chip has power", "nfc/main.rs, detach");
    }
    let look = "the kernel driver mship_nci and the chip's node in the device tree";
    // past the service: a reset, no field
    let got = p.nci(&[0x20, 0, 1, 0], 1000).or_else(|e| fail(format!("/dev/nci0: {e}"), look))?;
    if !got.iter().any(|a| a.starts_with(&[0x40, 0]) && a.get(3) == Some(&0)) {
        return fail(format!("the chip itself doesn't answer a reset ({} packets came)", got.len()), look);
    }
    Ok(format!("{}, answers a reset; off while nobody has it", s["chip"].as_str().unwrap_or("?")))
}

// ---------------------------------------------------------------- data

fn controller(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    // no chip needed: an empty slot answers too
    offered(ctx, p, GROUP)?;
    detach(ctx, GROUP)?;
    let name = ctx.vm().name;
    // the service looks for new VMs every 10 s: a VM that was only just made has its slot connected later
    let (s, ok) = wait_status(p, CTL, 15_000, |s| s["vms"][&name]["connected"] == true);
    if !ok {
        return fail("the VM's slot isn't connected to the service after 15 s", format!("{LOG}; the slot's relay (mship-launch slots.rs)"));
    }
    if s["lent"] == name.as_str() {
        // the attachment itself is under test (lifecycle.rs): an answer would say nothing about the chip
        return Err(Outcome::Manual { todo: "lent for another test: nfc.polls shows whether the chip works".into() });
    }
    take(ctx, 100, None)?;
    send(ctx, &[RESET])?;
    let r = take(ctx, 3000, Some("6000"))?;
    let n = r.iter().find(|x| x.starts_with("6000"));
    if !r.iter().any(|x| x == "40000100") || n.is_none_or(|n| n.get(6..12) != Some("020120")) {
        return fail(format!("a reset in an empty slot: expected its answer and NCI 2.0's notification, got {r:?}"), CODE);
    }
    begin(ctx)?;
    let rest = take(ctx, 1500, None)?;
    if !rest.is_empty() {
        return fail(format!("{} packets from an empty slot that nobody asked for", rest.len()), "nfc/main.rs, on_chip");
    }
    dark(p, 0, "the slot is empty")?;
    told(ctx, STOP)?;
    Ok("the empty slot answers as an NCI 2.0 controller, finds nothing, the chip stays off".into())
}

fn refuses(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    begin(ctx)?;
    polling(p, "lent to a VM that polls")?;
    let name = ctx.vm().name;
    let count = |p: &mut dyn Phone| status(p, CTL).map(|s| s["vms"][&name]["refused"].as_u64().unwrap_or(0)).or_else(|e| fail(e, LOG));
    let before = count(p)?;
    // none of these could harm a chip they reached: a proprietary command nobody has, the secure element's mode off, a
    // logical connection to it
    let bad = ["2f3f00", "2201020100", "2004020300"];
    for c in bad {
        let a = ask(ctx, c)?;
        if a.get(6..8).is_none_or(|s| s == "00") {
            return fail(format!("{c} was accepted: {a}"), CODE);
        }
    }
    let after = count(p)?;
    if after != before + bad.len() as u64 {
        return fail(format!("{} commands refused in the guest, the service counted {}", bad.len(), after - before), CODE);
    }
    // the next good command is answered, the chip never stopped
    polling(p, "after commands that were refused")?;
    told(ctx, STOP)?;
    Ok("proprietary, secure element and connection commands are refused, the reader goes on".into())
}

fn polls(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    take(ctx, 100, None)?;
    told(ctx, RESET)?;
    dark(p, 1000, "the guest's NFC is off")?;
    begin(ctx)?;
    polling(p, "the guest polls")?;
    // screen off, as Android does it: polling off by CON_DISCOVERY_PARAM, discovery goes on
    told(ctx, "20020401020100")?;
    dark(p, 8000, "the guest switched polling off")?;
    told(ctx, "20020401020101")?;
    polling(p, "the guest switched polling on again")?;
    told(ctx, STOP)?;
    dark(p, 8000, "the guest stopped")?;
    Ok("the chip polls while the guest wants it, and is off otherwise".into())
}

/// A technology by its number in RF_INTF_ACTIVATED_NTF.
fn technology(mode: &str) -> &'static str {
    match mode {
        "00" => "NFC-A",
        "01" => "NFC-B",
        "02" => "NFC-F",
        "06" => "NFC-V",
        _ => "of an unknown technology",
    }
}

fn tag(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    begin(ctx)?;
    polling(p, "the guest polls")?;
    let got = take(ctx, 5000, Some("6105"))?;
    let on = got.iter().find(|x| x.starts_with("6105"));
    // several at once are only listed until the guest chooses
    let several = got.iter().any(|x| x.starts_with("6103"));
    send(ctx, &[STOP])?;
    take(ctx, 500, None)?;
    match on {
        // header 3 bytes, RF discovery id, interface, protocol, technology and mode
        Some(a) => Ok(format!("a tag was found, {}; reading it in Android needs a person", technology(a.get(12..14).unwrap_or("")))),
        None if several => Ok("several tags were found; reading one in Android needs a person".into()),
        None => Err(Outcome::Manual { todo: "Hold a tag without personal data (no bank card, no ID) to the phone's back and run nfc.tag again; then read it with an NFC app in the VM".into() }),
    }
}

// ---------------------------------------------------------------- lifecycle

fn lent(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    detach(ctx, GROUP)?;
    begin(ctx)?;
    dark(p, 0, "the slot is empty")?;
    attach(ctx, GROUP)?;
    polling(p, "lent to a guest that polled before")?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["lent"] != ctx.vm().name.as_str() {
        return fail(format!("lent to the test VM, the service says {}", s["lent"]), LOG);
    }
    detach(ctx, GROUP)?;
    dark(p, 500, "taken back while polling")?;
    let (s, _) = wait_status(p, CTL, 0, |_| true);
    if !s["lent"].is_null() {
        return fail(format!("taken back, the service still lends it to {}", s["lent"]), LOG);
    }
    // the guest's stack goes on in the empty slot
    take(ctx, 100, None)?;
    told(ctx, STOP)?;
    told(ctx, DISCOVER)?;
    attach(ctx, GROUP)?;
    polling(p, "lent again")?;
    told(ctx, STOP)?;
    Ok("lent: polls for what the guest asked before; taken: off at once, the guest's commands are still answered; lent again: polls".into())
}

fn restart(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    begin(ctx)?;
    polling(p, "before the restart")?;
    phone::restart(ctx, GROUP)?;
    // the slot reconnects within a second, mothershipd lends the group again
    let (s, ok) = wait_status(p, CTL, 20_000, looks);
    if !ok {
        return fail(format!("20 s after the service restarted the chip doesn't poll: lent to {}, {}, the guest's slot {}", s["lent"], s["state"], s["vms"][ctx.vm().name]),
                    format!("{LOG} -u mothershipd; nfc/main.rs, accept"));
    }
    told(ctx, STOP)?;
    dark(p, 8000, "the guest stopped")?;
    Ok("polls again after the service's restart, the guest asked for nothing anew".into())
}

fn killed(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    begin(ctx)?;
    polling(p, "before the VM was killed")?;
    let vm = ctx.vm().name;
    phone::killed(ctx, p, |p| {
        let (s, ok) = wait_status(p, CTL, 5000, |s| s["lent"].is_null() && s["vms"][&vm]["connected"] != true);
        if !ok {
            return fail(format!("5 s after the VM died: lent to {}, its slot {}", s["lent"], s["vms"][&vm]), "mothershipd's release of a dead VM's groups");
        }
        dark(p, 500, "the VM died")?;
        Ok("a killed VM's reader is nobody's again, and off".into())
    })
}

#[cfg(test)]
mod tests {
    use super::super::sensors::fake::*;
    use super::*;

    /// What goes wrong in this world.
    #[derive(Clone, Copy, PartialEq)]
    enum Bad {
        None,
        NoChip,
        DeadChip,
        Silent,
        OldNci,
        Talks,
        AcceptsAll,
        NeverPolls,
        StaysOn,
        Forgets,
        Tag,
    }

    fn world(bad: Bad) -> (FakeCtx, FakePhone) {
        let w = Shared::default();
        let guest = Box::new(move |cmd: &str, a: &Value, w: &mut World| {
            if cmd == "nfc.take" {
                w.now += 100;
                let mut q = w.v.remove("q").unwrap_or(json!([]));
                if bad == Bad::Talks && a["ms"] == 1500 {
                    q.as_array_mut().unwrap().push(json!([0, "61060103"]));
                }
                if bad == Bad::Tag && a["until"] == "6105" {
                    q.as_array_mut().unwrap().push(json!([0, "61050a010102000000000000"]));
                }
                return Ok(q);
            }
            for c in a["packets"].as_array().unwrap() {
                let c = c.as_str().unwrap();
                let mut answers = vec![];
                let on = |w: &mut World, k: &str, v: bool| w.v.insert(k.into(), json!(v));
                match c {
                    RESET => {
                        on(w, "polls", false);
                        answers = vec!["40000100".to_string(), format!("6000050201{}0000", if bad == Bad::OldNci { "10" } else { "20" })];
                    }
                    DISCOVER => {
                        on(w, "polls", true);
                        answers.push("41030100".into());
                    }
                    STOP => {
                        on(w, "polls", false);
                        answers.push("41060100".into());
                    }
                    "20020401020100" | "20020401020101" => {
                        on(w, "polls", c.ends_with("01"));
                        answers.push("4002020000".into());
                    }
                    INIT | MAP => answers.push(format!("4{}0100", &c[1..4])),
                    _ => {
                        if bad != Bad::AcceptsAll {
                            let n = w.v.get("refused").and_then(Value::as_u64).unwrap_or(0);
                            w.v.insert("refused".into(), json!(n + 1));
                        }
                        answers.push(format!("4{}01{}", &c[1..4], if bad == Bad::AcceptsAll { "00" } else { "05" }));
                    }
                }
                if bad != Bad::Silent {
                    let mut q = w.v.remove("q").unwrap_or(json!([]));
                    q.as_array_mut().unwrap().extend(answers.into_iter().map(|a| json!([0, a])));
                    w.v.insert("q".into(), q);
                }
            }
            Ok(Value::Null)
        });
        let h = json!({"id": "nfc:0", "versions": ["1.0"], "caps": {"technologies": ["nfc-a"], "modes": ["reader"]}});
        let c = FakeCtx { w: w.clone(), handles: vec![h], guest, attach_fails: false, ported: true, keeps: false };
        let mut p = FakePhone::new(&w);
        if bad != Bad::DeadChip {
            p.nci = vec![vec![0x40, 0, 1, 0], vec![0x60, 0, 5, 2, 0, 0x20, 0, 0]];
        }
        p.control = Box::new(move |_, _, w| {
            let wants = w.v.get("polls") == Some(&json!(true)) && !w.killed && !(bad == Bad::Forgets && w.restarted > 0);
            let was = w.v.get("was") == Some(&json!(true));
            let on = wants && w.attached && bad != Bad::NeverPolls || bad == Bad::StaysOn && was;
            w.v.insert("was".into(), json!(on));
            Ok(json!({
                "chip": if bad == Bad::NoChip { Value::Null } else { json!("NCI 2.0") }, "chip_error": "the chip doesn't answer", "power": on,
                "state": if on { "polling" } else { "off" }, "error": null, "lent": w.attached.then_some("handle-test"),
                "vms": {"handle-test": {"connected": !w.killed, "refused": w.v.get("refused").cloned().unwrap_or(json!(0))}},
            }).to_string())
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
        for (i, f) in ([chip, controller, refuses, polls, lent, restart, killed] as [Body; 7]).into_iter().enumerate() {
            eprintln!("case {i}");
            passes(run(f, Bad::None));
        }
        assert!(matches!(run(tag, Bad::None), Outcome::Manual { .. }));
        // while the runner holds the attachment, the empty slot's case says it can't tell
        let (mut c, mut p) = world(Bad::None);
        c.keeps = true;
        c.w.0.borrow_mut().attached = true;
        assert!(matches!(outcome(controller(&mut c, &mut p)), Outcome::Manual { .. }));
        assert!(passes(run(tag, Bad::Tag)).contains("NFC-A"));
    }

    #[test]
    fn faults_go_red() {
        fails(run(chip, Bad::NoChip), "the service has no chip");
        // the service's word isn't enough
        fails(run(chip, Bad::DeadChip), "the chip itself doesn't answer");
        fails(run(controller, Bad::Silent), "a reset in an empty slot");
        fails(run(controller, Bad::OldNci), "NCI 2.0");
        fails(run(controller, Bad::Talks), "nobody asked for");
        fails(run(refuses, Bad::AcceptsAll), "was accepted");
        fails(run(polls, Bad::NeverPolls), "doesn't look for tags");
        fails(run(polls, Bad::StaysOn), "still has power");
        fails(run(lent, Bad::StaysOn), "taken back while polling");
        fails(run(restart, Bad::Forgets), "after the service restarted");
        fails(run(killed, Bad::StaysOn), "the VM died");
        let (mut c, mut p) = world(Bad::None);
        c.handles.clear();
        assert!(matches!(outcome(chip(&mut c, &mut p)), Outcome::NotHere { .. }));
    }
}
