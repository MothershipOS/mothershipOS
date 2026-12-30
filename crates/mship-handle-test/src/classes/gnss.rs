//! mship.gnss: docs/contracts/mship.gnss-1.md
//!
//! An epoch in the guest proves the protocol only: the service makes epochs by its own clock as long as a session runs,
//! whatever the engine reports. The far end here is the engine: its QMI service on QRTR, the state it reports itself
//! (`engine_on`) and the satellites it lists.
//!
//! No case: a position (gnss.fix is for a person under open sky; it checks one that is there). Coordinates never go into
//! the evidence.

use serde_json::{Value, json};

use super::sensors::phone::{self, LOC, Phone, Real, Run, attach, detach, fail, guest, offered, outcome, status, wait_status};
use crate::{Case, Ctx, Level, Outcome};

const CTL: &str = "/run/mothership/gnss.sock";
const HOST: &str = "/run/mothership/gnss/host.sock";
const LOG: &str = "journalctl -u mship-gnss";
const NMEA: &str = "mship-devices gnss/nmea.rs, epoch";
const GROUP: &str = "location";

pub fn cases() -> Vec<Case> {
    macro_rules! case {
        ($name:literal, $level:ident, $f:ident, $what:literal) => {
            Case { name: $name, what: $what, level: Level::$level, run: |c| outcome($f(c, &mut Real::default())) }
        };
    }
    vec![
        case!("gnss.engine", Host, engine, "Location is offered to VMs, but no receiver is behind it: maps wait forever"),
        case!("gnss.epochs", Data, epochs, "The VM never hears from the receiver: no satellites, no position"),
        case!("gnss.hello", Data, hello, "A VM image with a newer or older location driver cannot talk to the receiver"),
        case!("gnss.start_stop", Data, start_stop, "The receiver does not start when an app needs it, or never stops: the battery drains"),
        case!("gnss.fix", Data, fix, "The position or its accuracy is wrong"),
        case!("gnss.lent", Lifecycle, lent, "Location does not stop when it is taken from the VM, or does not come back when lent again"),
        case!("gnss.restart", Lifecycle, restart, "After the location service restarts, the VM's location stays dead until the VM restarts"),
        case!("gnss.killed", Lifecycle, killed, "After a VM crashes the receiver keeps running: the battery drains"),
    ]
}

// ---------------------------------------------------------------- NMEA

/// A sentence's fields; Err: no sentence, or a wrong checksum.
fn sentence(line: &str) -> Result<Vec<String>, String> {
    let bad = |why: &str| format!("{why}: {}", line.trim_end().chars().take(12).collect::<String>());
    let body = line.strip_suffix("\r\n").ok_or_else(|| bad("a line without \\r\\n"))?;
    let (body, sum) = body.strip_prefix('$').and_then(|b| b.rsplit_once('*')).ok_or_else(|| bad("not an NMEA sentence"))?;
    if u8::from_str_radix(sum, 16).ok() != Some(body.bytes().fold(0, |a, b| a ^ b)) {
        return Err(bad("wrong checksum"));
    }
    Ok(body.split(',').map(String::from).collect())
}

#[derive(Debug, Default)]
struct Epoch {
    /// arrival of its RMC, ms on the guest's clock
    at: u64,
    in_view: u32,
    fix: bool,
    /// UTC ms of the day
    utc: i64,
    has_gst: bool,
}

/// What arrived: control sentences and epochs in their order. Err: not what the contract says.
#[derive(Debug)]
enum Item {
    Control(String),
    Epoch(Epoch),
}

fn items(lines: &Value) -> Result<Vec<Item>, String> {
    let (mut out, mut e, mut last) = (vec![], Epoch::default(), 0);
    for l in lines.as_array().into_iter().flatten() {
        let f = sentence(l[1].as_str().unwrap_or(""))?;
        if f[0] == "PMSHG" {
            out.push(Item::Control(f[1..].join(",")));
            continue;
        }
        let kind = f[0].get(2..).unwrap_or("");
        let rank = ["", "GSV", "GSA", "GGA", "GST", "RMC"].iter().position(|k| *k == kind).filter(|r| *r > 0).ok_or(format!("{}: not a sentence of the contract", f[0]))?;
        if rank < last {
            return Err(format!("{} after {}: the order is GSV, GSA, GGA, GST, RMC", f[0], ["", "GSV", "GSA", "GGA", "GST", "RMC"][last]));
        }
        last = rank;
        match kind {
            // the first of a talker's sentences counts its satellites
            "GSV" if f.get(2).is_some_and(|n| n == "1") => e.in_view += f.get(3).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0),
            "GGA" => e.fix = f.get(6).is_some_and(|q| q != "0"),
            "GST" => e.has_gst = true,
            "RMC" => {
                if (f.get(2).map(String::as_str) == Some("A")) != e.fix {
                    return Err("GGA and RMC disagree on whether there is a fix".into());
                }
                let t: f64 = f.get(1).and_then(|t| t.parse().ok()).ok_or("RMC without a time")?;
                let (h, m, s) = ((t / 10000.0).floor(), (t / 100.0).floor() % 100.0, t % 100.0);
                e.utc = ((h * 3600.0 + m * 60.0 + s) * 1000.0) as i64;
                e.at = l[0].as_u64().unwrap_or(0);
                out.push(Item::Epoch(std::mem::take(&mut e)));
                last = 0;
            }
            _ => {}
        }
    }
    Ok(out)
}

fn take(ctx: &mut dyn Ctx, ms: u64, until: Option<&str>) -> Result<Vec<Item>, Outcome> {
    let l = guest(ctx, "gnss.take", json!({"ms": ms, "until": until}))?;
    items(&l).or_else(|e| fail(e, NMEA))
}

fn say(ctx: &mut dyn Ctx, lines: &[String]) -> Result<(), Outcome> {
    guest(ctx, "gnss.send", json!({"lines": lines})).map(|_| ())
}

fn has(items: &[Item], control: &str) -> bool {
    items.iter().any(|i| matches!(i, Item::Control(c) if c == control))
}

fn count(items: &[Item]) -> usize {
    items.iter().filter(|i| matches!(i, Item::Epoch(_))).count()
}

// ---------------------------------------------------------------- the engine

/// Something the engine itself said since it was started: it is on, or it lists satellites.
fn alive(s: &Value) -> bool {
    s["receiver"]["engine_on"] == true || s["satellites"]["in_view"].as_u64() > Some(0)
}

/// The handle, with an engine behind it.
fn behind(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Result<Value, Outcome> {
    let h = offered(ctx, p, "gnss")?;
    let look = "a port without a GNSS engine must not offer gnss:0; mship-gnss publishes it at every start (gnss/main.rs, serve)";
    let at = p.qmi(LOC).or_else(|e| fail(format!("the handle is offered, but there is no QRTR to an engine: {e}"), look))?;
    if at.is_empty() {
        return fail("the handle is offered, but nothing is behind it: no QMI LOC service (0x10) on QRTR", look);
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["engine"].is_null() || !s["engine_error"].is_null() {
        return fail(format!("an engine is on QRTR node {}, the service has none: {}", at[0].0, s["engine_error"]), LOG);
    }
    Ok(h)
}

fn engine(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = behind(ctx, p)?;
    let known = ["gps", "glonass", "galileo", "beidou", "qzss", "sbas"];
    let c: Vec<&str> = h["caps"]["constellations"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if c.is_empty() || c.iter().any(|x| !known.contains(x)) || h["caps"]["min_interval_ms"].as_u64().is_none() || !h["caps"]["assistance"].is_array() {
        return fail(format!("the handle's caps are not the contract's: {}", h["caps"]), "gnss/main.rs, publish_handles");
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if !s["lent"].is_null() {
        return fail(format!("{} holds the receiver with no VM of the tests running", s["lent"]), LOG);
    }
    p.open(HOST).or_else(|e| fail(e, LOG))?;
    let r = (|| {
        p.send(b"$PMSHG,START,1000\r\n").or_else(|e| fail(e, LOG))?;
        let (s, ok) = wait_status(p, CTL, 8000, alive);
        if !ok {
            return fail(format!("started for the host, the engine said nothing in 8 s: receiver {}, satellites {}", s["receiver"], s["satellites"]), LOG);
        }
        Ok(format!("the engine at {} reports on, {} satellites in view", s["engine"].as_str().unwrap_or("?"), s["satellites"]["in_view"]))
    })();
    let _ = p.send(b"$PMSHG,STOP\r\n");
    p.close();
    let evidence = r?;
    idle(p, "the host's client stopped")?;
    Ok(evidence + "; off again when nobody wants it")
}

/// The receiver is off. The host's own clients may want it: then there is nothing to see here.
fn idle(p: &mut dyn Phone, after: &str) -> Result<(), Outcome> {
    let (s, ok) = wait_status(p, CTL, 5000, |s| s["receiver"].is_null());
    if !ok && s["lent"].is_null() && s["host_clients"].as_u64() > Some(0) {
        return Ok(());
    }
    if !ok {
        return fail(format!("{after}, the receiver still runs: {}", s["receiver"]), "gnss/main.rs, update");
    }
    Ok(())
}

// ---------------------------------------------------------------- data

/// An interval no one else asks for.
fn interval(p: &mut dyn Phone) -> u64 {
    1000 + p.random(400) as u64
}

fn start(ms: u64) -> Vec<String> {
    vec![format!("PMSHG,START,{ms}")]
}

fn epochs(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    let ms = interval(p);
    say(ctx, &start(ms))?;
    let first = take(ctx, 10_000, Some("RMC"))?;
    if count(&first) == 0 {
        let s = status(p, CTL).unwrap_or(Value::Null);
        return fail(format!("no epoch within 10 s of START,{ms}: receiver {}, lent to {}, the guest's slot {}", s["receiver"], s["lent"], s["vms"][ctx.vm().name]), LOG);
    }
    let more = take(ctx, 3500, None)?;
    let (s, ok) = wait_status(p, CTL, 5000, alive);
    let now = p.utc_ms();
    say(ctx, &["PMSHG,STOP".into()])?;
    if s["receiver"]["interval_ms"] != ms {
        return fail(format!("the guest asked for {ms} ms, the receiver runs at {}", s["receiver"]["interval_ms"]), "gnss/main.rs, update");
    }
    if !ok {
        return fail("epochs come, but only from the service's clock: the engine reports neither its state nor a satellite", LOG);
    }
    let e: Vec<&Epoch> = first.iter().chain(&more).filter_map(|i| if let Item::Epoch(e) = i { Some(e) } else { None }).collect();
    let gap = e.windows(2).map(|w| w[1].at.saturating_sub(w[0].at)).max().unwrap_or(u64::MAX);
    if e.len() < 3 || gap > ms + 700 {
        return fail(format!("{} epochs, the longest gap {gap} ms; asked for one at least every {ms} ms", e.len()), "gnss/main.rs, epoch and its GRACE");
    }
    let last = e[e.len() - 1];
    let day = 86_400_000;
    let apart = (now - last.utc).rem_euclid(day);
    let apart = apart.min(day - apart);
    if apart > 10_000 {
        return fail(format!("the last epoch's time is {} s from the phone's clock", apart / 1000), NMEA);
    }
    let in_view = s["satellites"]["in_view"].as_u64().unwrap_or(0) as u32;
    if last.in_view.abs_diff(in_view) > 5 {
        return fail(format!("the guest sees {} satellites, the engine lists {in_view}", last.in_view), NMEA);
    }
    Ok(format!("{} epochs, at most {gap} ms apart (asked for {ms}); satellites: {} in the guest, {in_view} from the engine", e.len(), last.in_view))
}

fn hello(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    // no engine needed: the contract answers on an empty slot too
    let h = offered(ctx, p, "gnss")?;
    let ours = h["versions"][0].as_str().unwrap_or("1.0").to_string();
    take(ctx, 100, None)?;
    for (said, want) in [(format!("PMSHG,HELLO,99.0,{ours}"), format!("HELLO,{ours}")), ("PMSHG,HELLO,99.0".into(), "HELLO,UNSUPPORTED".into())] {
        say(ctx, std::slice::from_ref(&said))?;
        let r = take(ctx, 5000, Some("HELLO"))?;
        if !has(&r, &want) {
            return fail(format!("{said}: expected {want}, got {r:?}"), "gnss/main.rs, Peer::on");
        }
    }
    // a wrong checksum and an unknown sentence are ignored; the next good one is answered
    guest(ctx, "gnss.send", json!({"raw": true, "lines": [format!("$PMSHG,HELLO,{ours}*00\r\n"), "$PMSHG,NEWER,1\r\n", "$GPGGA,,,\r\n"]}))?;
    let r = take(ctx, 700, None)?;
    if r.iter().any(|i| matches!(i, Item::Control(c) if c.starts_with("HELLO"))) {
        return fail("a sentence with a wrong checksum was answered", "gnss/nmea.rs, command");
    }
    say(ctx, &[format!("PMSHG,HELLO,{ours}")])?;
    if !has(&take(ctx, 5000, Some("HELLO"))?, &format!("HELLO,{ours}")) {
        return fail("no answer after sentences the receiver does not know", "gnss/main.rs, Peer::read");
    }
    Ok(format!("speaks {ours}, refuses 99.0, ignores broken and unknown sentences"))
}

fn start_stop(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = behind(ctx, p)?;
    attach(ctx, GROUP)?;
    let fastest = h["caps"]["min_interval_ms"].as_u64().unwrap_or(1000);
    let ms = interval(p);
    // a new START changes the interval; the bounds are the contract's
    for (ask, want) in [(ms, ms), (1, fastest), (999_999, 60_000), (ms, ms)] {
        say(ctx, &start(ask))?;
        let (s, ok) = wait_status(p, CTL, 3000, |s| s["receiver"]["interval_ms"] == want);
        if !ok {
            return fail(format!("START,{ask}: the receiver should run at {want} ms, it is {}", s["receiver"]), "gnss/main.rs, Peer::on and update");
        }
    }
    let (s, ok) = wait_status(p, CTL, 8000, alive);
    if !ok {
        return fail(format!("the engine does not report itself on: {}", s["receiver"]), LOG);
    }
    say(ctx, &["PMSHG,STOP".into()])?;
    let (s, ok) = wait_status(p, CTL, 3000, |s| s["receiver"].is_null());
    if !ok {
        return fail(format!("STOP: the receiver still runs: {}", s["receiver"]), "gnss/main.rs, update");
    }
    take(ctx, 200, None)?;
    let n = count(&take(ctx, 2500, None)?);
    if n > 0 {
        return fail(format!("{n} epochs after STOP"), "gnss/main.rs, epoch");
    }
    Ok(format!("the engine ran at {ms} ms as asked, within {fastest} to 60000 ms, and stopped"))
}

fn fix(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    say(ctx, &start(1000))?;
    let i = take(ctx, 5000, None)?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG));
    say(ctx, &["PMSHG,STOP".into()])?;
    let s = s?;
    let Some(e) = i.iter().rev().find_map(|i| if let Item::Epoch(e) = i { e.fix.then_some(e) } else { None }) else {
        return Err(Outcome::Manual { todo: "Take the phone under open sky for a few minutes with a map open in the VM, compare the place, then run gnss.fix again".into() });
    };
    if s["fix"].is_null() {
        return fail("the guest has a fix the engine did not report", LOG);
    }
    if !s["fix"]["accuracy_m"].is_null() && !e.has_gst {
        return fail("a fix with an accuracy, but no GST sentence: the guest cannot know it", NMEA);
    }
    Ok(format!("a fix in the guest, accuracy {} m; whether the place is right needs a person", s["fix"]["accuracy_m"]))
}

// ---------------------------------------------------------------- lifecycle

/// Lent: told so, then epochs from after it, for what the guest asked for before.
fn comes(ctx: &mut dyn Ctx, when: &str) -> Result<(), Outcome> {
    let mut i = take(ctx, 3000, Some("STATE,ATTACHED"))?;
    let epoch_first = count(&i) > 0;
    if !has(&i, "STATE,ATTACHED") || epoch_first {
        return fail(format!("{when}: expected STATE,ATTACHED within 3 s and before any epoch, got {i:?}"), "gnss/main.rs, attach");
    }
    i = take(ctx, 6000, Some("RMC"))?;
    if count(&i) == 0 {
        return fail(format!("{when}: no epoch in 6 s; the guest's START from before must count"), "gnss/main.rs, attach and update");
    }
    Ok(())
}

fn lent(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    detach(ctx, GROUP)?;
    say(ctx, &start(interval(p)))?;
    take(ctx, 300, None)?;
    let n = count(&take(ctx, 2000, None)?);
    if n > 0 {
        return fail(format!("{n} epochs in an empty slot"), "gnss/main.rs, epoch");
    }
    attach(ctx, GROUP)?;
    comes(ctx, "lent")?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["lent"] != ctx.vm().name.as_str() {
        return fail(format!("lent to the test VM, the service says {}", s["lent"]), LOG);
    }
    detach(ctx, GROUP)?;
    let i = take(ctx, 2500, None)?;
    let Some(at) = i.iter().position(|i| matches!(i, Item::Control(c) if c == "STATE,EMPTY,USER")) else {
        return fail(format!("taken back: expected STATE,EMPTY,USER, got {i:?}"), "gnss/main.rs, release");
    };
    if count(&i[at..]) > 0 {
        return fail(format!("{} epochs after the slot was empty", count(&i[at..])), "gnss/main.rs, release");
    }
    let (s, ok) = wait_status(p, CTL, 1000, |s| s["lent"].is_null());
    if !ok {
        return fail(format!("taken back, the service still lends it to {}", s["lent"]), LOG);
    }
    idle(p, "taken back from the VM")?;
    attach(ctx, GROUP)?;
    comes(ctx, "lent again")?;
    say(ctx, &["PMSHG,STOP".into()])?;
    Ok("empty: silent; lent: ATTACHED then epochs, without a new START; taken: EMPTY,USER and silence, the receiver is the host's; lent again: epochs".into())
}

fn restart(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    say(ctx, &start(interval(p)))?;
    if count(&take(ctx, 10_000, Some("RMC"))?) == 0 {
        return fail("no epoch before the restart", LOG);
    }
    phone::restart(ctx, "gnss")?;
    take(ctx, 100, None)?; // what was on its way
    // the slot reconnects within a second, mothershipd lends the group again
    let mut i = take(ctx, 20_000, Some("RMC"))?;
    if count(&i) == 0 {
        let s = status(p, CTL).unwrap_or(Value::Null);
        return fail(format!("no epoch in 20 s after the service restarted: lent to {}, engine {}, the guest's slot {}", s["lent"], s["engine"], s["vms"][ctx.vm().name]),
                    format!("{LOG} -u mothershipd; the slot's relay (mship-launch slots.rs)"));
    }
    i = take(ctx, 3000, None)?;
    say(ctx, &["PMSHG,STOP".into()])?;
    if count(&i) == 0 {
        return fail("one epoch after the restart, then none in 3 s", LOG);
    }
    Ok("epochs again after the service's restart, the guest asked for nothing anew".into())
}

fn killed(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    attach(ctx, GROUP)?;
    say(ctx, &start(1000))?;
    if count(&take(ctx, 10_000, Some("RMC"))?) == 0 {
        return fail("no epoch before the VM was killed", LOG);
    }
    let vm = ctx.vm().name;
    phone::killed(ctx, p, |p| {
        let (s, ok) = wait_status(p, CTL, 5000, |s| s["lent"].is_null() && s["vms"][&vm]["connected"] != true);
        if !ok {
            return fail(format!("5 s after the VM died: lent to {}, its slot {}", s["lent"], s["vms"][&vm]), "mothershipd's release of a dead VM's groups");
        }
        idle(p, "the VM died")?;
        Ok("a killed VM's receiver is the host's again, and off".into())
    })
}

#[cfg(test)]
mod tests {
    use super::super::sensors::fake::*;
    use super::*;

    fn line(body: &str) -> String {
        format!("${body}*{:02X}\r\n", body.bytes().fold(0, |a, b| a ^ b))
    }

    fn epoch(fix: bool) -> Vec<String> {
        let q = if fix { ("1", "A") } else { ("0", "V") };
        [&["GPGSV,1,1,02,05,45,120,39,07,10,20,,1", "GAGSV,1,1,01,11,60,10,41,7", "GNGSA,A,1,,,,,,,,,,,,,,,,1"].map(String::from)[..],
         &[format!("GNGGA,000000.00,,,,,{},00,,,,,,,", q.0)], &if fix { vec!["GNGST,000000.00,,,,,3.5,3.5,8.0".to_string()] } else { vec![] },
         &[format!("GNRMC,000000.00,{},,,,,,,010170,,,N,V", q.1)]].concat().iter().map(|b| line(b)).collect()
    }

    /// What goes wrong in this world.
    #[derive(Clone, Copy, PartialEq)]
    enum Bad {
        None,
        NoEngine,
        DeadEngine,
        NoEpochs,
        IgnoresStop,
        TalksWhenEmpty,
        NoEmpty,
        Forgets,
        KeepsRunning,
        AnswersAll,
        Fix,
        FixNoAccuracy,
    }

    fn world(bad: Bad) -> (FakeCtx, FakePhone) {
        let w = Shared::default();
        let guest = Box::new(move |cmd: &str, a: &Value, w: &mut World| {
            let q = |w: &mut World, l: String| {
                let mut v = w.v.remove("q").unwrap_or(json!([]));
                v.as_array_mut().unwrap().push(json!([w.now, l]));
                w.v.insert("q".into(), v);
            };
            if cmd == "gnss.send" {
                for l in a["lines"].as_array().unwrap() {
                    let l = l.as_str().unwrap().trim_start_matches('$').trim_end().to_string();
                    if let Some(ms) = l.strip_prefix("PMSHG,START,") {
                        w.v.insert("want".into(), json!(ms.parse::<u64>().unwrap().clamp(1000, 60_000)));
                    } else if l == "PMSHG,STOP" && bad != Bad::IgnoresStop {
                        w.v.remove("want");
                    } else if l.starts_with("PMSHG,HELLO") && (!l.contains('*') || bad == Bad::AnswersAll) {
                        q(w, line(&format!("PMSHG,HELLO,{}", if l.contains("1.0") { "1.0" } else { "UNSUPPORTED" })));
                    }
                }
                return Ok(Value::Null);
            }
            let was = w.v.insert("was".into(), json!(w.attached)).unwrap_or(json!(false));
            if was != w.attached && !(bad == Bad::NoEmpty && !w.attached) {
                q(w, line(if w.attached { "PMSHG,STATE,ATTACHED" } else { "PMSHG,STATE,EMPTY,USER" }));
            }
            let (ms, until) = (a["ms"].as_u64().unwrap(), a["until"].as_str());
            let mut out = w.v.remove("q").unwrap_or(json!([]));
            let found = |o: &Value| until.is_some_and(|u| o.as_array().unwrap().iter().any(|l| l[1].as_str().unwrap().contains(u)));
            let end = w.now + ms;
            let runs = (w.attached || bad == Bad::TalksWhenEmpty) && w.v.contains_key("want") && bad != Bad::NoEpochs && !(bad == Bad::Forgets && w.restarted > 0);
            while w.now < end && !found(&out) {
                w.now += 1000.min(end - w.now);
                if runs && end - w.now < ms.saturating_sub(999) {
                    for l in epoch(matches!(bad, Bad::Fix | Bad::FixNoAccuracy)) {
                        if !(bad == Bad::FixNoAccuracy && l.contains("GST")) {
                            out.as_array_mut().unwrap().push(json!([w.now, l]));
                        }
                    }
                }
            }
            Ok(out)
        });
        let h = json!({"id": "gnss:0", "versions": ["1.0"], "caps": {"constellations": ["gps", "sbas"], "min_interval_ms": 1000, "assistance": ["xtra"]}});
        let c = FakeCtx { w: w.clone(), handles: vec![h], guest, attach_fails: false, ported: true, keeps: false };
        let mut p = FakePhone::new(&w);
        if bad != Bad::NoEngine {
            p.qmi.insert(LOC, vec![(3, 7)]);
        }
        p.control = Box::new(move |_, _, w| {
            let host = w.v.get("sent").is_some_and(|s| s.as_str().unwrap().contains("START"));
            let want = if host { json!(1000) } else { w.v.get("want").cloned().filter(|_| w.attached || bad == Bad::KeepsRunning).unwrap_or(Value::Null) };
            let on = bad != Bad::DeadEngine;
            Ok(json!({
                "engine": if bad == Bad::NoEngine { Value::Null } else { json!("qrtr node 3") }, "engine_error": null, "lent": w.attached.then_some("handle-test"),
                "receiver": if want.is_null() { Value::Null } else { json!({"interval_ms": want, "engine_on": on}) }, "satellites": {"in_view": if on { 3 } else { 0 }},
                "fix": if matches!(bad, Bad::Fix | Bad::FixNoAccuracy) { json!({"accuracy_m": 5.0}) } else { Value::Null }, "host_clients": 0,
                "vms": {"handle-test": {"connected": !w.killed}},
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
    fn a_good_receiver_passes() {
        for (i, f) in ([engine, epochs, hello, start_stop, lent, restart, killed] as [Body; 7]).into_iter().enumerate() {
            eprintln!("case {i}");
            passes(run(f, Bad::None));
        }
        assert!(matches!(run(fix, Bad::None), Outcome::Manual { .. }));
        passes(run(fix, Bad::Fix));
    }

    #[test]
    fn faults_go_red() {
        // published, nothing behind it
        fails(run(engine, Bad::NoEngine), "nothing is behind it");
        fails(run(engine, Bad::DeadEngine), "the engine said nothing");
        // the service's own epochs are not taken for the engine's
        fails(run(epochs, Bad::DeadEngine), "only from the service's clock");
        fails(run(epochs, Bad::NoEpochs), "no epoch within 10 s");
        fails(run(hello, Bad::AnswersAll), "wrong checksum");
        fails(run(start_stop, Bad::IgnoresStop), "still runs");
        fails(run(fix, Bad::FixNoAccuracy), "no GST");
        fails(run(lent, Bad::TalksWhenEmpty), "empty slot");
        fails(run(lent, Bad::NoEmpty), "expected STATE,EMPTY,USER");
        fails(run(restart, Bad::Forgets), "after the service restarted");
        fails(run(killed, Bad::KeepsRunning), "still runs");
        let (mut c, mut p) = world(Bad::None);
        c.handles.clear();
        assert!(matches!(outcome(engine(&mut c, &mut p)), Outcome::NotHere { .. }));
    }

    #[test]
    fn sentences() {
        let j = |l: Vec<String>| json!(l.into_iter().map(|l| (0, l)).collect::<Vec<_>>());
        assert!(matches!(items(&j(epoch(false))).unwrap()[..], [Item::Epoch(Epoch { in_view: 3, fix: false, .. })]));
        let mut e = epoch(false);
        e.swap(0, 3);
        assert!(items(&j(e)).unwrap_err().contains("the order"));
        let mut e = epoch(true);
        *e.last_mut().unwrap() = epoch(false).pop().unwrap();
        assert!(items(&j(e)).unwrap_err().contains("disagree"));
        assert!(sentence("$PMSHG,STOP*00\r\n").unwrap_err().contains("checksum"));
    }
}
