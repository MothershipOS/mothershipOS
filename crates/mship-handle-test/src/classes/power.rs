//! mship.power: docs/contracts/mship.power-1.md
//!
//! Votes from a host agent (the API) and from the guest (vsock port 7720), and what the host does with them: read from the
//! kernel's frequency floors and mothershipd's table. The phone is never suspended: before anything agrees to sleep, a
//! vote of our own blocks it (it counts for 150 s, longer than any case).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mship_core::api::{Level as Want, Op, PowerState, Resource, VoteRequest, VoteState};
use mship_core::client::Client;
use mship_core::device;
use serde_json::{Value, json};

use super::touch::rig::fail;
use crate::{Case, Ctx, Level, Outcome};

const AT: &str = "crates/mothershipd/src/power.rs";
const HOST: &str = "mothershipOS";
/// our host-side agents: one asks for floors, one keeps the phone awake
const AGENT: &str = "handle-test-floors";
const AWAKE: &str = "handle-test-awake";
/// mothershipd looks every 2 s
const PASS: Duration = Duration::from_millis(4500);

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("table", "the phone sleeps while something needs it, or never sleeps", Host, table),
        c("floors", "work that asked for speed runs at the lowest clock", Host, floors),
        c("suspend", "the battery drains with the screen off, or the phone doesn't come back", Host, suspend),
        c("channel", "a VM can't tell the phone what it needs", Data, channel),
        c("guest-floors", "a game or a call in the VM runs at the lowest clock", Data, guest_floors),
        c("blocks", "the phone would sleep while the VM works", Data, blocks),
        c("sleep", "a sleeping VM keeps running and drains the battery, or never wakes", Lifecycle, sleep),
        // last: where it fails, mothershipd keeps the dead session, and this VM's vote with it, until it restarts
        c("reason", "one odd message ends a VM's say in the phone's power", Lifecycle, reason),
    ]
}

pub(super) type Res<T> = Result<T, String>;

// ---------------------------------------------------------------- mothershipd

pub(super) fn api(op: Op) -> Res<Value> {
    let mut c = Client::connect().map_err(|e| e.to_string())?;
    let _ = c.set_timeout(Some(Duration::from_secs(30)));
    c.call(op).map_err(|e| e.to_string())
}

pub(super) fn state() -> Res<PowerState> {
    serde_json::from_value(api(Op::PowerGet)?).map_err(|e| format!("power.get: {e}"))
}

fn vote(who: &str, state: VoteState, may_sleep: bool, demand: &[(Resource, Want)]) -> Res<()> {
    let vote = VoteRequest { state, may_sleep, demand: demand.iter().copied().collect(), reason: "handle test".into(), seq: 0 };
    api(Op::SetVote { participant: who.into(), vote }).map(|_| ())
}

/// The phone can't suspend for 150 s, whatever the others say.
pub(super) fn keep_awake() -> Res<()> {
    vote(AWAKE, VoteState::Active, false, &[])?;
    until(|s| s.sleep.blockers.iter().any(|b| b.starts_with(AWAKE))).map(|_| ()).map_err(|e| format!("our own vote doesn't block sleep, so nothing is tried that allows it: {e}"))
}

/// The table once `ok` holds, within two passes.
pub(super) fn until(ok: impl Fn(&PowerState) -> bool) -> Res<PowerState> {
    let t = Instant::now();
    loop {
        let s = state()?;
        if ok(&s) {
            return Ok(s);
        }
        if t.elapsed() > PASS {
            return Err(format!("after {:.1} s: blockers {:?}, floors {:?}", PASS.as_secs_f32(), s.sleep.blockers, s.floors));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

// ---------------------------------------------------------------- floors

/// The contract's levels on a frequency table: the lowest step, a third up, the cap.
fn level(freqs: &[u64], cap: u64, l: Want) -> u64 {
    let t: Vec<u64> = freqs.iter().copied().filter(|f| *f <= cap).collect();
    let t = if t.is_empty() { &freqs[..1] } else { &t };
    match l {
        Want::Low => t[0],
        Want::Balanced => t[t.len() / 3],
        Want::High => t[t.len() - 1],
    }
}

struct Clock {
    name: String,
    freqs: Vec<u64>,
    min: PathBuf,
    max: PathBuf,
    resource: Resource,
}

fn numbers(p: &Path) -> Vec<u64> {
    let mut v: Vec<u64> = std::fs::read_to_string(p).unwrap_or_default().split_whitespace().filter_map(|f| f.parse().ok()).collect();
    v.sort();
    v
}

fn clocks() -> Vec<Clock> {
    let mut v: Vec<Clock> = device::clusters().into_iter().map(|c| {
        let d = Path::new(device::CPUFREQ).join(&c.policy);
        Clock { name: format!("cpu.{}", c.policy), freqs: numbers(&d.join("scaling_available_frequencies")), min: d.join("scaling_min_freq"), max: d.join("scaling_max_freq"), resource: Resource::Cpu }
    }).collect();
    if let Some(d) = device::gpu_devfreq() {
        v.push(Clock { name: "gpu".into(), freqs: numbers(&d.join("available_frequencies")), min: d.join("min_freq"), max: d.join("max_freq"), resource: Resource::Gpu });
    }
    v.retain(|c| !c.freqs.is_empty());
    v
}

/// Every clock's floor in the kernel against what these demands mean here.
fn wrong_floors(clocks: &[Clock], floors: &BTreeMap<Resource, Want>) -> Vec<String> {
    clocks.iter().filter_map(|c| {
        let one = |p: &Path| numbers(p).first().copied().unwrap_or(0);
        let cap = one(&c.max);
        let l = floors.get(&c.resource).copied().unwrap_or(Want::Low);
        let (want, got) = (level(&c.freqs, cap, l), one(&c.min));
        (want != got).then(|| format!("{} at {l:?}: expected a floor of {want} (cap {cap}), the kernel has {got}", c.name))
    }).collect()
}

/// The kernel's floors follow the table's within two passes.
fn follow(clocks: &[Clock], ok: impl Fn(&BTreeMap<Resource, Want>) -> bool) -> Res<String> {
    let t = Instant::now();
    loop {
        let s = state()?;
        let wrong = wrong_floors(clocks, &s.floors);
        if ok(&s.floors) && wrong.is_empty() {
            let v: Vec<String> = clocks.iter().map(|c| format!("{} {}", c.name, numbers(&c.min).first().copied().unwrap_or(0))).collect();
            return Ok(v.join(", "));
        }
        if t.elapsed() > PASS {
            return Err(if ok(&s.floors) { wrong.join("; ") } else { format!("the vote isn't in the floors: {:?}", s.floors) });
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn floors(_: &mut dyn Ctx) -> Outcome {
    let clocks = clocks();
    if clocks.is_empty() {
        return Outcome::NotHere { why: "no CPU or GPU frequency table in sysfs".into() };
    }
    // it sleeps, so it changes nothing but the clocks
    let ask = |l: Want| vote(AGENT, VoteState::Suspended, true, &[(Resource::Cpu, l), (Resource::Gpu, l), (Resource::Codec, l)]);
    let run = || {
        let mut out = vec![];
        for l in [Want::Balanced, Want::High] {
            ask(l)?;
            // (another participant may ask for more)
            let e = follow(&clocks, |f| [Resource::Cpu, Resource::Gpu, Resource::Codec].iter().all(|r| f.get(r).is_some_and(|x| *x >= l)))?;
            out.push(format!("{l:?}: {e}"));
        }
        Ok(out)
    };
    let r: Res<Vec<String>> = run();
    let back = vote(AGENT, VoteState::Suspended, true, &[]).and_then(|_| follow(&clocks, |f| !f.contains_key(&Resource::Codec)));
    match r.and_then(|o| back.map(|b| (o, b))) {
        Ok((o, b)) => Outcome::Pass { evidence: format!("{}; without the vote {b}", o.join("; ")) },
        Err(e) => fail(e, "power.rs apply_floors, freq_floor; who else writes scaling_min_freq"),
    }
}

// ---------------------------------------------------------------- the table

/// The contract's rule, from the raw answer.
fn agrees(v: &Value) -> bool {
    let s = v["state"].as_str().unwrap_or("unknown");
    matches!(s, "sleeping" | "suspended") || (matches!(s, "idle" | "screen_off") && v["may_sleep"] == true)
}

fn judge_table(s: &Value) -> Res<String> {
    if s["contract"] != "mship.power" || s["version"] != "1.1" {
        return Err(format!("expected mship.power 1.1, power.get says {} {}", s["contract"], s["version"]));
    }
    let who = s["participants"].as_object().filter(|p| p.contains_key(HOST)).ok_or("mothershipOS itself is not a participant")?;
    let awake: Vec<&String> = who.iter().filter(|(_, v)| !agrees(v)).map(|(n, _)| n).collect();
    let blockers = s["sleep"]["blockers"].as_array().map_or(0, Vec::len);
    if awake.len() != blockers || s["sleep"]["allowed"] != awake.is_empty() {
        return Err(format!("{awake:?} don't agree to sleep, but sleep is {}", s["sleep"]));
    }
    Ok(format!("{} participants, {} of them keep the phone awake", who.len(), awake.len()))
}

fn table(_: &mut dyn Ctx) -> Outcome {
    let clocks = clocks();
    match api(Op::PowerGet).and_then(|s| judge_table(&s)).and_then(|e| follow(&clocks, |_| true).map(|f| format!("{e}; floors {f}"))) {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => fail(e, AT),
    }
}

fn suspend(_: &mut dyn Ctx) -> Outcome {
    if !std::fs::read_to_string("/sys/power/state").unwrap_or_default().split_whitespace().any(|s| s == "freeze" || s == "mem") {
        return Outcome::NotHere { why: "this kernel can't suspend (/sys/power/state)".into() };
    }
    Outcome::Manual { todo: "Never suspended by a test: a phone whose suspend is broken (the Mi MIX 2S) doesn't come back. Where it works: VMs stopped or asleep, USB unplugged, screen off; after the sleep delay `journalctl -u mothershipd` says suspend, and the power key brings it back.".into() }
}

// ---------------------------------------------------------------- the guest's channel

/// Messages on one of the guest's connections (opened at the first use); its replies.
fn talk(ctx: &mut dyn Ctx, conn: &str, send: Value) -> Res<Vec<Value>> {
    ctx.guest("power.talk", json!({"conn": conn, "send": send}))?["replies"].as_array().cloned().ok_or("no replies".into())
}

fn close(ctx: &mut dyn Ctx, conn: &str) {
    let _ = ctx.guest("power.close", json!({"conn": conn}));
}

fn hello() -> Value {
    json!({"op": "hello", "id": 1, "contract": "mship.power", "versions": ["1.0"]})
}

fn status(r: &[Value], i: usize, what: &str, want: impl Fn(i64) -> bool, text: &str) -> Res<()> {
    let got = r.get(i).ok_or(format!("{what}: no reply"))?;
    let s = got["status"].as_i64().filter(|_| got["op"] == "result").ok_or(format!("{what}: not a result: {got}"))?;
    want(s).then_some(()).ok_or(format!("{what}: expected {text}, got {s}"))
}

fn judge_channel(early: &[Value], old: &[Value], r: &[Value]) -> Res<()> {
    status(early, 0, "a set before hello", |s| s < 0, "an error")?;
    status(old, 0, "hello with version 9.9 only", |s| s < 0, "an error")?;
    status(r, 0, "hello", |s| s == 0, "0")?;
    let h = &r[0];
    for (k, want) in [("version", json!("1.0")), ("heartbeat_s", json!(60)), ("stale_s", json!(150))] {
        if h[k].as_f64() != want.as_f64() || h[k].as_str() != want.as_str() {
            return Err(format!("hello's {k}: expected {want}, got {}", h[k]));
        }
    }
    for (k, want) in [("states", &["active", "idle", "screen_off", "sleeping", "suspended"][..]), ("levels", &["low", "balanced", "high"]), ("resources", &["cpu", "gpu", "codec"])] {
        if want.iter().any(|w| !h[k].as_array().is_some_and(|a| a.iter().any(|v| v == w))) {
            return Err(format!("hello's {k}: expected {want:?}, got {}", h[k]));
        }
    }
    if let Some((i, v)) = r.iter().enumerate().find(|(i, v)| v["id"] != *i as i64 + 1) {
        return Err(format!("reply {} has id {}", i + 1, v["id"]));
    }
    status(r, 1, "set, seq 10", |s| s == 0, "0")?;
    status(r, 2, "set with an unknown state", |s| s == -22, "-22")?;
    status(r, 3, "set, seq 9 after 10", |s| s == -116, "-116")?;
    status(r, 4, "get_state", |s| s == 0, "0")?;
    if !r[4]["sleep_allowed"].is_boolean() || !r[4]["floors"].is_object() {
        return Err(format!("get_state: expected sleep_allowed and floors, got {}", r[4]));
    }
    status(r, 5, "an unknown op", |s| s < 0, "an error")
}

fn channel(ctx: &mut dyn Ctx) -> Outcome {
    let set = |id: u32, state: &str, seq: u32| json!({"op": "set", "id": id, "state": state, "seq": seq, "reason": "handle test"});
    let r = (|| {
        let early = talk(ctx, "early", json!([set(1, "active", 1)]))?;
        close(ctx, "early");
        let old = talk(ctx, "old", json!([{"op": "hello", "id": 1, "contract": "mship.power", "versions": ["9.9"]}]))?;
        close(ctx, "old");
        let all = talk(ctx, "a", json!([hello(), set(2, "active", 10), set(3, "dancing", 11), set(4, "idle", 9), {"op": "get_state", "id": 5}, {"op": "no_such", "id": 6}]))?;
        judge_channel(&early, &old, &all)?;
        // the host knows whose vote it is, by the CID
        let name = ctx.vm().name;
        let s = until(|s| s.participants.get(&name).is_some_and(|v| v.source == "guest"))?;
        let v = &s.participants[&name];
        if v.state != VoteState::Active || v.seq != 10 || v.reason != "handle test" {
            return Err(format!("the table has {v:?}, the guest voted active, seq 10"));
        }
        close(ctx, "a");
        until(|s| s.participants.get(&name).is_some_and(|v| v.source != "guest")).map_err(|e| format!("the guest closed its connection, its vote stayed: {e}"))
    })();
    close(ctx, "a");
    match r {
        Ok(_) => Outcome::Pass { evidence: "hello, set, get_state and their errors answer as the contract says; the vote was in the table under this VM and went with its connection".into() },
        Err(e) => fail(e, "power.rs guest_session, vsock_loop; vm.json's cid; vhost-vsock"),
    }
}

/// A reason is text up to 200, in any language.
fn reason(ctx: &mut dyn Ctx) -> Outcome {
    let long = format!("a{}", "é".repeat(150));
    let r = talk(ctx, "r", json!([hello(), {"op": "set", "id": 2, "state": "active", "seq": 1, "reason": long}, {"op": "get_state", "id": 3}]));
    close(ctx, "r");
    let r = r.and_then(|r| {
        status(&r, 1, "set with a reason of 301 bytes, é across byte 200", |s| s == 0 || s == -22, "0 (cut) or -22")?;
        status(&r, 2, "get_state after it", |s| s == 0, "0")
    });
    match r {
        Ok(()) => Outcome::Pass { evidence: "a long reason with multi-byte letters is answered and the channel lives on".into() },
        Err(e) => fail(format!("{e} (the host's side of the channel ended)"), "power.rs vote_from: String::truncate(200) panics inside a multi-byte character"),
    }
}

fn guest_floors(ctx: &mut dyn Ctx) -> Outcome {
    let clocks = clocks();
    if clocks.is_empty() {
        return Outcome::NotHere { why: "no CPU or GPU frequency table in sysfs".into() };
    }
    let r = (|| {
        let r = talk(ctx, "f", json!([hello(), {"op": "set", "id": 2, "state": "active", "seq": 1, "demand": {"cpu": "high", "gpu": "balanced", "codec": "low"}}]))?;
        status(&r, 1, "set with demands", |s| s == 0, "0")?;
        let up = follow(&clocks, |f| f.get(&Resource::Cpu) == Some(&Want::High) && f.get(&Resource::Gpu).is_some_and(|l| *l >= Want::Balanced))?;
        let g = talk(ctx, "f", json!([{"op": "get_state", "id": 3}]))?;
        if g[0]["floors"]["cpu"] != "high" {
            return Err(format!("get_state tells the guest floors {}, it asked for cpu high", g[0]["floors"]));
        }
        close(ctx, "f");
        let down = follow(&clocks, |f| !f.contains_key(&Resource::Codec)).map_err(|e| format!("after the guest's connection closed: {e}"))?;
        Ok((up, down))
    })();
    close(ctx, "f");
    match r {
        Ok((up, down)) => Outcome::Pass { evidence: format!("cpu high, gpu balanced from the guest: {up}; its connection closed: {down}") },
        Err(e) => fail(e, "power.rs decide, apply_floors"),
    }
}

/// Which votes keep the phone awake.
const VOTES: &[(&str, bool, bool)] = &[("active", true, true), ("screen_off", false, true), ("screen_off", true, false), ("idle", true, false), ("sleeping", false, false)];

fn blocks(ctx: &mut dyn Ctx) -> Outcome {
    let vm = ctx.vm().name;
    let r = (|| {
        keep_awake()?;
        talk(ctx, "b", json!([hello()]))?;
        for (i, (st, may, blocks)) in VOTES.iter().enumerate() {
            let r = talk(ctx, "b", json!([{"op": "set", "id": 2, "state": st, "may_sleep": may, "seq": i + 1, "reason": "handle test"}]))?;
            status(&r, 0, "set", |s| s == 0, "0")?;
            let s = until(|s| s.participants.get(&vm).is_some_and(|v| v.seq == i as u64 + 1))?;
            let label = s.participants[&vm].name.clone().unwrap_or(vm.clone());
            let blocked = s.sleep.blockers.iter().any(|b| b.starts_with(&format!("{label}: ")));
            if blocked != *blocks {
                return Err(format!("the guest is {st}, may_sleep {may}: expected it to {}, blockers are {:?}", if *blocks { "block sleep" } else { "allow sleep" }, s.sleep.blockers));
            }
        }
        // one connection of two closes: the vote stays; the last one: a running VM without a vote doesn't agree silently
        talk(ctx, "b2", json!([hello()]))?;
        close(ctx, "b2");
        std::thread::sleep(Duration::from_millis(2500));
        if state()?.participants.get(&vm).is_none_or(|v| v.source != "guest") {
            return Err("one of the guest's two connections closed and its vote was dropped".into());
        }
        close(ctx, "b");
        let s = until(|s| s.participants.get(&vm).is_some_and(|v| v.source != "guest"))?;
        let v = &s.participants[&vm];
        if v.source == "none" && (v.state != VoteState::Unknown || !s.sleep.blockers.iter().any(|b| b.ends_with("unknown"))) {
            return Err(format!("the VM has no vote: expected unknown and blocking, the table has {v:?}"));
        }
        Ok(format!("{:?} from {}", v.state, v.source))
    })();
    close(ctx, "b2");
    close(ctx, "b");
    match r {
        Ok(e) => Outcome::Pass { evidence: format!("active and a busy screen-off block sleep; screen-off, idle and sleeping that agree don't; without its last connection the VM is {e}") },
        Err(e) => fail(e, "power.rs asleep, table, guest_session"),
    }
}

/// `ticks`: 10 ms sleeps the guest counted between its request and "resumed".
fn judge_sleep(frozen_s: f64, g: &Value) -> Res<String> {
    if g["result"]["status"] != 0 {
        return Err(format!("the guest's sleep request was answered {}", g["result"]));
    }
    if g["resumed"]["op"] != "resumed" || !g["resumed"]["reason"].is_string() {
        return Err(format!("after the wake the guest expected {{\"op\": \"resumed\", \"reason\"}}, it has {}", g["resumed"]));
    }
    let ticks = g["ticks"].as_f64().ok_or("no ticks")?;
    if ticks > frozen_s * 50.0 {
        return Err(format!("asleep for {frozen_s:.1} s, but the guest counted {ticks} ticks of 10 ms: it kept running"));
    }
    Ok(format!("frozen {frozen_s:.1} s ({ticks} ticks of 10 ms in the guest), then \"resumed\" ({})", g["resumed"]["reason"].as_str().unwrap_or("")))
}

fn sleep(ctx: &mut dyn Ctx) -> Outcome {
    let vm = ctx.vm().name;
    let wake = || api(Op::VmWake { vm: vm.clone(), reason: Default::default() });
    let r = (|| {
        keep_awake()?;
        ctx.guest("power.sleep", json!({"after_ms": 500}))?;
        // only the host is asked while the guest can't answer
        let slept = until(|s| s.participants.get(&vm).is_some_and(|v| v.state == VoteState::Suspended));
        let t = Instant::now();
        std::thread::sleep(Duration::from_secs(3));
        let still = state().map(|s| s.participants.get(&vm).map(|v| v.state));
        let woke = wake();
        let frozen = t.elapsed().as_secs_f64();
        if let Err(e) = slept {
            let told = ctx.guest("power.slept", json!({"ms": 1000})).map_or_else(|e| e, |g| g["result"].to_string());
            return Err(format!("the guest asked to sleep and was told {told}; it never counted as suspended: {e}"));
        }
        woke.map_err(|e| format!("vm.wake: {e}"))?;
        if still? != Some(VoteState::Suspended) {
            return Err("the VM woke by itself".into());
        }
        let g = ctx.guest("power.slept", json!({"ms": 5000})).map_err(|e| format!("after the wake the guest doesn't answer: {e}"))?;
        judge_sleep(frozen, &g)
    })();
    match r {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => {
            let _ = wake();
            fail(e, "power.rs freeze, thaw; crosvm suspend/resume")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        let t = [300, 600, 900, 1200, 1500, 1800];
        assert_eq!([Want::Low, Want::Balanced, Want::High].map(|l| level(&t, 1800, l)), [300, 900, 1800]);
        assert_eq!([Want::Low, Want::Balanced, Want::High].map(|l| level(&t, 1000, l)), [300, 600, 900]); // never above the cap
    }

    #[test]
    fn a_floor_that_was_not_set() {
        let d = std::env::temp_dir().join(format!("mship-floor-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let c = [Clock { name: "cpu.policy0".into(), freqs: vec![300, 600, 900], min: d.join("min"), max: d.join("max"), resource: Resource::Cpu }];
        std::fs::write(&c[0].max, "900\n").unwrap();
        std::fs::write(&c[0].min, "300\n").unwrap();
        assert!(wrong_floors(&c, &BTreeMap::new()).is_empty());
        let high = BTreeMap::from([(Resource::Cpu, Want::High)]);
        assert!(wrong_floors(&c, &high)[0].contains("900"));
        std::fs::write(&c[0].min, "900\n").unwrap();
        assert!(wrong_floors(&c, &high).is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    fn table_of(vm: Value, blockers: Value) -> Value {
        json!({"contract": "mship.power", "version": "1.1", "sleep": {"allowed": blockers == json!([]), "blockers": blockers},
               "participants": {"mothershipOS": {"state": "screen_off", "may_sleep": true}, "vm": vm}})
    }

    #[test]
    fn who_blocks() {
        assert!(judge_table(&table_of(json!({"state": "suspended", "may_sleep": true}), json!([]))).is_ok());
        assert!(judge_table(&table_of(json!({"state": "unknown", "may_sleep": false}), json!(["VM: unknown"]))).is_ok());
        assert!(judge_table(&table_of(json!({"state": "unknown", "may_sleep": true}), json!([]))).is_err());
        assert!(judge_table(&table_of(json!({"state": "active", "may_sleep": true}), json!([]))).is_err());
        assert!(judge_table(&table_of(json!({"state": "idle", "may_sleep": true}), json!(["VM: idle"]))).is_err());
        for (s, m, blocks) in VOTES {
            assert_eq!(!agrees(&json!({"state": s, "may_sleep": m})), *blocks, "{s} {m}");
        }
    }

    #[test]
    fn the_channel() {
        let ok = |id: i64, s: i64| json!({"op": "result", "id": id, "status": s});
        let mut h = ok(1, 0);
        h.as_object_mut().unwrap().extend(json!({"version": "1.0", "states": ["active", "idle", "screen_off", "sleeping", "suspended"], "levels": ["low", "balanced", "high"],
                                                  "resources": ["cpu", "gpu", "codec"], "heartbeat_s": 60, "stale_s": 150.0}).as_object().unwrap().clone());
        let mut g = ok(5, 0);
        g["sleep_allowed"] = false.into();
        g["floors"] = json!({});
        let good = vec![h, ok(2, 0), ok(3, -22), ok(4, -116), g, ok(6, -95)];
        assert_eq!(judge_channel(&[ok(1, -71)], &[ok(1, -71)], &good), Ok(()));
        assert!(judge_channel(&[ok(1, 0)], &[ok(1, -71)], &good).is_err());
        let mut b = good.clone();
        b[3] = ok(4, 0); // an old vote overwrote a newer one
        assert!(judge_channel(&[ok(1, -71)], &[ok(1, -71)], &b).unwrap_err().contains("-116"));
        assert!(judge_channel(&[ok(1, -71)], &[ok(1, -71)], &good[..2]).unwrap_err().contains("no reply"));
    }

    #[test]
    fn asleep_or_not() {
        let g = |ticks: u32| json!({"result": {"op": "result", "status": 0}, "resumed": {"op": "resumed", "reason": "api"}, "ticks": ticks});
        assert!(judge_sleep(3.0, &g(12)).is_ok());
        assert!(judge_sleep(3.0, &g(290)).unwrap_err().contains("kept running"));
        assert!(judge_sleep(3.0, &json!({"result": {"status": 0}, "ticks": 3})).is_err());
        assert!(judge_sleep(3.0, &json!({"result": {"status": -16}})).is_err());
    }
}
