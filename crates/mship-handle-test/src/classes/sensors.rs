//! mship.sensors: docs/contracts/mship.sensors-1.md
//!
//! The far end is the sensor DSP, read here on its own (QMI, `phone`), and the guest's console. The contract's events
//! carry no time (the guest stamps them on arrival), so the times checked are arrival times on the guest's clock.
//!
//! No case: the DSP restarting while the guest streams (Linux can't restart it on every phone; the gap is the same as
//! in `restart`).

#[cfg(test)]
pub mod fake;
pub mod phone;

use serde_json::{Value, json};

use crate::{Case, Ctx, Level, Outcome};
use phone::{Phone, Real, Run, fail, guest, offered, outcome, status, wait_status};

const CTL: &str = "/run/mothership/sensors.sock";
const LOG: &str = "journalctl -u mship-sensors";

/// One of the slot's sensors: the name in the handle's caps, the DSP's data type, the guest's name to enable it by, the
/// event's name, its bit in the mask, streaming (or on change).
struct Kind(&'static str, &'static str, &'static str, &'static str, u32, bool);

const KINDS: [Kind; 8] = [
    Kind("accelerometer", "accel", "acceleration", "acceleration", 0, true),
    Kind("gyroscope", "gyro", "gyroscope", "gyroscope", 1, true),
    Kind("magnetometer", "mag", "magnetic-field", "magnetic", 2, true),
    Kind("proximity", "proximity", "proximity", "proximity", 5, false),
    Kind("light", "ambient_light", "light", "light", 6, false),
    Kind("magnetometer", "mag", "magnetic-field-uncalibrated", "magnetic-uncalibrated", 9, true),
    Kind("gyroscope", "gyro", "gyroscope-uncalibrated", "gyroscope-uncalibrated", 10, true),
    Kind("accelerometer", "accel", "acceleration-uncalibrated", "acceleration-uncalibrated", 17, true),
];

/// The kinds the handle offers.
fn kinds(h: &Value) -> Vec<&'static Kind> {
    let caps: Vec<&str> = h["caps"]["sensors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    KINDS.iter().filter(|k| caps.contains(&k.0)).collect()
}

/// The kinds the handle offers and the DSP has, and the offered ones it doesn't have.
fn real_kinds(h: &Value, p: &mut dyn Phone) -> Result<(Vec<&'static Kind>, Vec<&'static str>), Outcome> {
    let (mut have, mut missing) = (vec![], vec![]);
    for k in kinds(h) {
        match p.dsp_has(k.1) {
            Ok(true) => have.push(k),
            Ok(false) => missing.push(k.0),
            Err(e) => return fail(e, "the sensor DSP: `status` on /run/mothership/sensors.sock, dmesg"),
        }
    }
    missing.dedup();
    Ok((have, missing))
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

fn axes(v: &Value) -> Vec<f64> {
    v.as_array().into_iter().flatten().map(num).collect()
}

fn length(v: &[f64]) -> f64 {
    v.iter().map(|x| x * x).sum::<f64>().sqrt()
}

fn show(v: &[f64]) -> String {
    format!("({})", v.iter().map(|x| format!("{x:.3}")).collect::<Vec<_>>().join(", "))
}

/// The test VM's name in the service's status, found by a rate only the test guest asks for.
fn slot(p: &mut dyn Phone, delay: u64) -> Result<(String, Value), Outcome> {
    let mine = |s: &Value| s["serving"]["vms"].as_object().into_iter().flatten()
        .find(|(_, v)| v["connected"] == true && v["delay_ms"] == delay).map(|(n, v)| (n.clone(), v.clone()));
    let (s, _) = wait_status(p, CTL, 3000, |s| mine(s).is_some());
    mine(&s).map_or_else(|| fail(format!("the guest asked for {delay} ms, no VM's slot in the service has it: {}", s["serving"]["vms"]), LOG), Ok)
}

pub fn cases() -> Vec<Case> {
    fn real(f: fn(&mut dyn Ctx, &mut dyn Phone) -> Run, ctx: &mut dyn Ctx) -> Outcome {
        let r = outcome(f(ctx, &mut Real::default()));
        let _ = ctx.guest("sensors.stop", Value::Null); // the DSP rests after every case (no guest at Level::Host: ignored)
        r
    }
    macro_rules! case {
        ($name:literal, $level:ident, $f:ident, $what:literal) => {
            Case { name: $name, what: $what, level: Level::$level, run: |c| real($f, c) }
        };
    }
    vec![
        Case { name: "sensors.offered", what: "A sensor VMs are offered does not exist on this phone: apps wait for it forever", level: Level::Host,
               run: |c| outcome(exist(c, &mut Real::default())) },
        Case { name: "sensors.dsp", what: "The phone's sensors give nothing, whatever the VM does", level: Level::Host,
               run: |c| outcome(dsp(c, &mut Real::default())) },
        case!("sensors.arrive", Data, arrive, "A sensor stays silent in the VM: no rotation, no compass, no auto brightness"),
        case!("sensors.gravity", Data, gravity, "The accelerometer's values are wrong: the screen turns the wrong way or not at all"),
        case!("sensors.match", Data, matches, "The VM gets other values than the phone's sensors measure"),
        case!("sensors.calibrated", Data, calibrated, "The gyroscope or compass drifts: the DSP's calibration does not reach the VM"),
        case!("sensors.rates", Data, rates, "Sensors are too slow (games, video stabilisation) or too fast (battery) in the VM"),
        case!("sensors.two_rates", Data, two_rates, "One VM's sensor rate changes another's"),
        case!("sensors.off", Data, off, "Sensors keep running when no app uses them: the battery drains"),
        case!("sensors.restart", Lifecycle, restart, "After the sensor service restarts, the VM's sensors stay dead until the VM restarts"),
        case!("sensors.killed", Lifecycle, killed, "After a VM crashes its sensors keep running: the battery drains"),
        case!("sensors.soak", Lifecycle, soak, "The sensors stop after some minutes"),
        Case { name: "sensors.turn", what: "The axes are swapped or mirrored; the light or proximity sensor does not react", level: Level::Data,
               run: |c| outcome(offered(c, &Real::default(), "sensors").and(Err(Outcome::Manual {
                   todo: "In a VM with a sensor app: lay the phone on its back (z about +9.8), stand it upright (y about +9.8), on its left edge \
                          (x about +9.8: Android's axes), then cover the top of the screen (light falls, proximity 0)".into(),
               }))) },
    ]
}

// ---------------------------------------------------------------- no VM

fn exist(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    if kinds(&h).is_empty() || num(&h["caps"]["max_rate_hz"]).is_nan() {
        return fail(format!("the handle's caps name no known sensor or no max_rate_hz: {}", h["caps"]), "mship-devices sensors/main.rs, publish_handles");
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["sensor_service"] != true || s["file_server"].is_null() {
        return fail(format!("the handle is offered, but the DSP's sensor service: {}, its file server: {}, last problem: {}", s["sensor_service"], s["file_server"], s["last_problem"]), LOG);
    }
    let (have, missing) = real_kinds(&h, p)?;
    if !missing.is_empty() {
        return fail(format!("the handle offers {}, which the DSP does not have", missing.join(", ")),
                    "mship-devices sensors/main.rs (publish_handles) and goldfish.rs (mask): both lists are fixed, not the DSP's");
    }
    let mut names: Vec<&str> = have.iter().map(|k| k.0).collect();
    names.sort();
    names.dedup();
    Ok(format!("the DSP itself lists every sensor the handle offers: {}", names.join(", ")))
}

fn dsp(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    let (have, _) = real_kinds(&h, p)?;
    let mut types: Vec<&str> = have.iter().filter(|k| k.5).map(|k| k.1).collect();
    types.sort();
    types.dedup();
    let look = "the sensor DSP (dmesg, journalctl -u mship-sensor-files -u mship-sensors); a prestarted DSP needs a restart of the phone";
    p.record(&types, 50.0).or_else(|e| fail(e, look))?;
    p.sleep(1500);
    let rec = p.record_stop().or_else(|e| fail(e, look))?;
    let mut out = vec![];
    for t in types {
        let v = rec.get(t).map_or(&[][..], |v| v);
        if v.len() < 20 {
            return fail(format!("{t}: {} samples from the DSP in 1.5 s at 50 Hz", v.len()), look);
        }
        if v.iter().all(|x| x == &v[0]) {
            return fail(format!("{t}: the DSP repeats one value, {:?}: the part is stuck", v[0]), look);
        }
        out.push(format!("{t} {}", v.len()));
    }
    Ok(format!("samples straight from the DSP in 1.5 s: {}", out.join(", ")))
}

// ---------------------------------------------------------------- data

fn start(ctx: &mut dyn Ctx, console: &str, on: &[&str], delay_ms: u64) -> Result<Value, Outcome> {
    guest(ctx, "sensors.start", json!({"console": console, "on": on, "delay_ms": delay_ms}))
}

fn collect(ctx: &mut dyn Ctx, ms: u64, keep: bool) -> Result<Value, Outcome> {
    guest(ctx, "sensors.collect", json!({"ms": ms, "keep": keep}))
}

fn arrive(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    let (have, missing) = real_kinds(&h, p)?;
    let delay = 20 + p.random(20) as u64;
    let r = start(ctx, "one", &have.iter().map(|k| k.2).collect::<Vec<_>>(), delay)?;
    let want = kinds(&h).iter().fold(0u64, |m, k| m | 1 << k.4);
    if r["mask"] != want {
        return fail(format!("list-sensors answered {}, the handle's sensors are {want}", r["mask"]), "mship-devices sensors/goldfish.rs, mask");
    }
    if r["before"] != json!([]) {
        return fail(format!("events before anything was enabled: {}", r["before"]), LOG);
    }
    let (vm, _) = slot(p, delay)?;
    let c = collect(ctx, 3000, true)?["one"].take();
    if c["odd"] != json!([]) {
        return fail(format!("events that are not the protocol's: {}", c["odd"]), "mship-devices sensors/goldfish.rs");
    }
    let mut out = vec![];
    for k in &have {
        let e = &c["events"][k.3];
        let n = e["n"].as_u64().unwrap_or(0);
        if n == 0 {
            return fail(format!("{}: enabled, no event in 3 s (the DSP has the sensor)", k.3), LOG);
        }
        if e["backwards"] != 0 {
            return fail(format!("{}: {} events older than the one before on the guest's clock", k.3, e["backwards"]), "the guest's clock");
        }
        if k.5 {
            if e["different"].as_u64() < Some(2) {
                return fail(format!("{}: {n} events, all {}", k.3, e["mean"]), "the DSP's stream (case sensors.dsp)");
            }
            if e["bunched"].as_u64().unwrap_or(0) * 4 > n {
                return fail(format!("{}: {} of {n} events came right behind another: the guest stamps them on arrival, so their times are wrong", k.3, e["bunched"]),
                            "the slot's relay (mship-launch slots.rs) and the host's load");
            }
        }
        out.push(format!("{} {n}", k.3));
    }
    if let Some((k, _)) = c["events"].as_object().into_iter().flatten().find(|(k, _)| !have.iter().any(|h| h.3 == *k)) {
        return fail(format!("{k} arrived, nobody enabled it"), LOG);
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    if s["serving"]["vms"][&vm]["dropped"] != 0 {
        return fail(format!("the service dropped {} events for the guest", s["serving"]["vms"][&vm]["dropped"]), LOG);
    }
    let left = if missing.is_empty() { String::new() } else { format!("; not asked for: {} (not in the DSP, see sensors.offered)", missing.join(", ")) };
    Ok(format!("in 3 s: {}{left}", out.join(", ")))
}

/// Lies the phone still? From the gyroscope and the accelerometer's spread.
fn still(events: &Value) -> bool {
    let a = &events["acceleration"];
    let spread = axes(&a["max"]).iter().zip(axes(&a["min"])).map(|(x, n)| x - n).fold(0.0, f64::max);
    spread < 1.5
}

fn gravity(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    if !kinds(&h).iter().any(|k| k.0 == "accelerometer") {
        return Err(Outcome::NotHere { why: "the handle has no accelerometer".into() });
    }
    start(ctx, "one", &["acceleration"], 20)?;
    let mut e = Value::Null;
    for _ in 0..3 {
        e = collect(ctx, 1000, false)?["one"]["events"].take();
        if still(&e) {
            break;
        }
    }
    let a = &e["acceleration"];
    if a["n"].as_u64().unwrap_or(0) < 10 {
        return fail(format!("{} accelerometer events in 1 s at 50 Hz", a["n"].as_u64().unwrap_or(0)), LOG);
    }
    if !still(&e) {
        return Err(Outcome::Manual { todo: "Lay the phone down and don't touch it, then run sensors.gravity again: it was moving".into() });
    }
    let g = length(&axes(&a["mean"]));
    // the parts' zero offset is up to about 0.05 g
    if !(9.3..=10.3).contains(&g) {
        return fail(format!("at rest {g:.2} m/s² in total, {}; expected 9.8", show(&axes(&a["mean"]))), "the DSP's units and calibration: sensors/see.rs");
    }
    Ok(format!("at rest {g:.2} m/s², {}", show(&axes(&a["mean"]))))
}

fn matches(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    let (have, _) = real_kinds(&h, p)?;
    // (the raw stream, how far the means may be apart: the two windows differ by some 100 ms)
    let raw: Vec<(&Kind, f64)> = have.iter().copied().filter_map(|k| match k.3 {
        "acceleration-uncalibrated" => Some((k, 0.3)),
        "gyroscope-uncalibrated" => Some((k, 0.05)),
        "magnetic-uncalibrated" => Some((k, 3.0)),
        _ => None,
    }).collect();
    if raw.is_empty() {
        return Err(Outcome::NotHere { why: "the handle has no motion sensor".into() });
    }
    start(ctx, "one", &raw.iter().map(|r| r.0.2).collect::<Vec<_>>(), 20)?;
    collect(ctx, 300, false)?;
    p.record(&raw.iter().map(|r| r.0.1).collect::<Vec<_>>(), 50.0).or_else(|e| fail(e, LOG))?;
    let c = collect(ctx, 2500, false);
    let rec = p.record_stop().or_else(|e| fail(e, LOG))?;
    let c = c?["one"]["events"].take();
    let mut out = vec![];
    for (Kind(_, dsp, _, ev, ..), tol) in raw {
        let host = rec.get(*dsp).map_or(&[][..], |v| v);
        let e = &c[*ev];
        if host.len() < 20 || e["n"].as_u64().unwrap_or(0) < 20 {
            return fail(format!("{ev}: {} samples in the guest, {} from the DSP in 2.5 s at 50 Hz", e["n"].as_u64().unwrap_or(0), host.len()), LOG);
        }
        let mean: Vec<f64> = (0..3).map(|a| host.iter().filter_map(|v| v.get(a)).map(|x| *x as f64).sum::<f64>() / host.len() as f64).collect();
        let got = axes(&e["mean"]);
        let apart = length(&mean.iter().zip(&got).map(|(a, b)| a - b).collect::<Vec<_>>());
        if got.len() != 3 || apart.is_nan() || apart > tol {
            return fail(format!("{ev}: {} in the guest, {} from the DSP at the same time (may differ by {tol})", show(&got), show(&mean)), "sensors/main.rs, on_stream; the axes in see.rs");
        }
        let same = e["samples"].as_array().into_iter().flatten()
            .filter(|s| host.iter().any(|h| h.len() == 3 && axes(s).iter().zip(h).all(|(a, b)| *a as f32 == *b))).count();
        out.push(format!("{dsp} {} against {}, {same} samples equal to the last bit", show(&got), show(&mean)));
    }
    Ok(format!("guest against DSP: {}", out.join("; ")))
}

fn calibrated(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    let (have, _) = real_kinds(&h, p)?;
    let pairs: Vec<(&str, &str, &str, f64)> = [("gyroscope", "gyroscope-uncalibrated", "gyro_bias", 0.01), ("magnetic", "magnetic-uncalibrated", "mag_bias", 1.0)]
        .into_iter().filter(|x| have.iter().any(|k| k.3 == x.0)).collect();
    if pairs.is_empty() {
        return Err(Outcome::NotHere { why: "the handle has no gyroscope and no magnetometer".into() });
    }
    let on: Vec<&str> = have.iter().filter(|k| pairs.iter().any(|x| x.0 == k.3 || x.1 == k.3)).map(|k| k.2).collect();
    start(ctx, "one", &on, 20)?;
    collect(ctx, 500, false)?;
    let c = collect(ctx, 1500, false)?["one"]["events"].take();
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    let mut out = vec![];
    for (cal, raw, bias, tol) in pairs {
        let (a, b, bias) = (axes(&c[cal]["mean"]), axes(&c[raw]["mean"]), axes(&s["serving"][bias]));
        if a.len() != 3 || b.len() != 3 || bias.len() != 3 {
            return fail(format!("{cal}: {} events, {raw}: {}", c[cal]["n"], c[raw]["n"]), LOG);
        }
        let off = length(&(0..3).map(|i| b[i] - a[i] - bias[i]).collect::<Vec<_>>());
        if off > tol {
            return fail(format!("{cal} {} is not {raw} {} minus the DSP's bias {}", show(&a), show(&b), show(&bias)), "sensors/main.rs, on_stream");
        }
        out.push(format!("{cal}: bias {}{}", show(&bias), if length(&bias) == 0.0 { " (the DSP has none yet)" } else { " removed" }));
    }
    Ok(out.join("; "))
}

/// Events per second from the times on the guest's clock.
fn hz(e: &Value) -> f64 {
    let span = (num(&e["last_ns"]) - num(&e["first_ns"])) / 1e9;
    if span > 0.0 { (num(&e["n"]) - 1.0) / span } else { 0.0 }
}

/// The rate must be what was asked, on average: whatever rates the DSP has (a stream at the asked rate may run a few % slow).
fn at_rate(e: &Value, name: &str, delay: u64) -> Result<f64, Outcome> {
    let (got, asked) = (hz(e), 1000.0 / delay as f64);
    if !(asked * 0.9..=asked * 1.15).contains(&got) {
        return fail(format!("{name}: {got:.1} Hz, asked for {asked:.1} ({delay} ms)"), "sensors/main.rs: update (the DSP's rate) and Peer::sample (each guest's)");
    }
    Ok(got)
}

const STREAMING: [&str; 3] = ["acceleration", "gyroscope", "magnetic"];

fn rates(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    let (have, _) = real_kinds(&h, p)?;
    let have: Vec<_> = have.into_iter().filter(|k| STREAMING.contains(&k.3)).collect();
    let on: Vec<&str> = have.iter().map(|k| k.2).collect();
    let fastest = (1000.0 / num(&h["caps"]["max_rate_hz"])).ceil().max(1.0) as u64;
    let mut out = vec![];
    start(ctx, "one", &on, fastest)?;
    // the fastest the handle promises, then Android's rates for games and for the interface
    for delay in [fastest, 20, 66] {
        guest(ctx, "sensors.set", json!({"console": "one", "delay_ms": delay}))?;
        collect(ctx, 400, false)?;
        let c = collect(ctx, 2000, false)?["one"]["events"].take();
        let mut r = vec![];
        for k in &have {
            r.push(format!("{:.0}", at_rate(&c[k.3], k.3, delay)?));
        }
        out.push(format!("{delay} ms: {} Hz", r.join("/")));
    }
    Ok(format!("{}: {}", have.iter().map(|k| k.3).collect::<Vec<_>>().join("/"), out.join(", ")))
}

fn two_rates(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    if !kinds(&h).iter().any(|k| k.0 == "accelerometer") {
        return Err(Outcome::NotHere { why: "the handle has no accelerometer".into() });
    }
    // the two console layouts are two guests to the service: each has its own rate and its own sensors
    start(ctx, "one", &["acceleration"], 100)?;
    collect(ctx, 300, false)?;
    start(ctx, "split", &["acceleration", "gyroscope"], 20)?;
    collect(ctx, 400, false)?;
    let c = collect(ctx, 3000, false)?;
    let slow = at_rate(&c["one"]["events"]["acceleration"], "the slow guest's accelerometer, while another wants 50 Hz", 100)?;
    let fast = at_rate(&c["split"]["events"]["acceleration"], "the fast guest's accelerometer, while another wants 10 Hz", 20)?;
    if !c["one"]["events"]["gyroscope"].is_null() {
        return fail("the gyroscope one guest enabled reached the other", "sensors/main.rs, Peer::sample");
    }
    Ok(format!("at the same time: {slow:.1} Hz on hvc13, {fast:.1} Hz on hvc18/19"))
}

fn off(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    offered(ctx, p, "sensors")?;
    let delay = 20 + p.random(20) as u64;
    start(ctx, "one", &["acceleration"], delay)?;
    let (vm, _) = slot(p, delay)?;
    let n = collect(ctx, 1000, false)?["one"]["events"]["acceleration"]["n"].as_u64().unwrap_or(0);
    if n == 0 {
        return fail("no accelerometer events to switch off", LOG);
    }
    guest(ctx, "sensors.set", json!({"console": "one", "off": ["acceleration"]}))?;
    collect(ctx, 300, false)?;
    let c = collect(ctx, 1000, false)?;
    if c["one"]["events"] != json!({}) {
        return fail(format!("events after everything was switched off: {}", c["one"]["events"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default()), LOG);
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    let others: Vec<&String> = s["serving"]["vms"].as_object().into_iter().flatten()
        .filter(|(n, v)| **n != vm && v["enabled"].as_array().is_some_and(|e| !e.is_empty())).map(|(n, _)| n).collect();
    let streams = s["serving"]["streams"].as_object().map_or(0, |o| o.len());
    if others.is_empty() && streams > 0 {
        return fail(format!("nobody wants a sensor, the DSP still streams {}", s["serving"]["streams"]), "sensors/main.rs, update");
    }
    Ok(format!("{n} events in 1 s, 0 after switching off; {}", if others.is_empty() { "no DSP stream runs".to_string() } else { format!("{} still use the DSP", others.len()) }))
}

// ---------------------------------------------------------------- lifecycle

fn restart(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    offered(ctx, p, "sensors")?;
    let delay = 20 + p.random(20) as u64;
    start(ctx, "one", &["acceleration"], delay)?;
    collect(ctx, 500, false)?;
    let before = collect(ctx, 1000, false)?["one"]["events"].take();
    at_rate(&before["acceleration"], "before the restart: acceleration", delay)?;
    phone::restart(ctx, "sensors")?;
    // where the service has to restart the DSP too (not a prestarted one) this takes a while
    let mut back = Value::Null;
    for i in 0..40 {
        back = collect(ctx, 1000, false)?["one"]["events"].take();
        if back["acceleration"]["n"].as_u64().unwrap_or(0) > 5 {
            // a whole second of the resumed stream
            back = collect(ctx, 1000, false)?["one"]["events"].take();
            let r = at_rate(&back["acceleration"], "after the restart: acceleration", delay)?;
            slot(p, delay)?;
            return Ok(format!("{r:.1} Hz again within {} s of the service's restart, the guest asked for nothing anew", i + 1));
        }
    }
    let s = status(p, CTL).unwrap_or(Value::Null);
    fail(format!("no events in 40 s after the service restarted (last: {}); its streams: {}, last problem: {}", back, s["serving"]["streams"], s["last_problem"]),
         format!("{LOG}; the slot's relay in the launcher's log"))
}

fn killed(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    offered(ctx, p, "sensors")?;
    let delay = 20 + p.random(20) as u64;
    start(ctx, "one", &["acceleration"], delay)?;
    let (vm, _) = slot(p, delay)?;
    phone::killed(ctx, p, |p| {
        let (s, ok) = wait_status(p, CTL, 5000, |s| s["serving"]["vms"][&vm]["connected"] == false);
        if !ok {
            return fail(format!("5 s after the VM died the service still has {vm} as {}", s["serving"]["vms"][&vm]), "the slot's relay (mship-launch slots.rs) outlives the VM");
        }
        let used = s["serving"]["vms"].as_object().into_iter().flatten().any(|(_, v)| v["enabled"].as_array().is_some_and(|e| !e.is_empty()));
        if !used && s["serving"]["streams"].as_object().is_some_and(|o| !o.is_empty()) {
            return fail(format!("the VM is dead, the DSP still streams {} for nobody", s["serving"]["streams"]), "sensors/main.rs, on_guest");
        }
        Ok("a killed VM's slot closed and its DSP streams ended".into())
    })
}

fn soak(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "sensors")?;
    let Some(minutes) = p.asked("soak").and_then(|m| m.parse::<f64>().ok()).filter(|m| *m > 0.0) else {
        return Err(Outcome::Manual { todo: "Run it with MSHIP_TEST_SOAK=15 (minutes) in the environment: the stream once stopped after minutes".into() });
    };
    let (have, _) = real_kinds(&h, p)?;
    let have: Vec<_> = have.into_iter().filter(|k| STREAMING.contains(&k.3)).collect();
    start(ctx, "one", &have.iter().map(|k| k.2).collect::<Vec<_>>(), 20)?;
    collect(ctx, 500, false)?;
    let (mut gap, windows) = (0.0f64, (minutes * 6.0).ceil() as u32);
    for w in 0..windows {
        let c = collect(ctx, 10_000, true)?["one"]["events"].take();
        for k in &have {
            let e = &c[k.3];
            let at = format!("{}: after {:.1} min", k.3, w as f64 / 6.0);
            if e["n"].as_u64().unwrap_or(0) == 0 {
                let s = status(p, CTL).unwrap_or(Value::Null);
                return fail(format!("{at} the stream stopped; sensor service {}, file server {}, last problem {}", s["sensor_service"], s["file_server"], s["last_problem"]),
                            "journalctl -u mship-sensor-files -u mship-sensors; the DSP's sensor process");
            }
            at_rate(e, &at, 20)?;
            gap = gap.max(num(&e["max_gap_ms"]));
        }
    }
    Ok(format!("{minutes} min of {} at 50 Hz, longest gap {gap:.0} ms", have.iter().map(|k| k.3).collect::<Vec<_>>().join(", ")))
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::classes::sensors::phone::Recording;

    fn handle() -> Value {
        json!({"id": "sensors:0", "caps": {"sensors": ["accelerometer", "gyroscope", "magnetometer", "proximity", "light"], "max_rate_hz": 100}})
    }

    fn vector(name: &str) -> [f64; 3] {
        match name {
            n if n.starts_with("acc") => [0.5, 0.25, 9.75],
            "gyroscope" => [0.0, 0.0, 0.0],
            "gyroscope-uncalibrated" => [0.25, 0.0, 0.0],
            "magnetic" => [10.0, 0.0, -40.0],
            _ => [30.0, 0.0, -40.0],
        }
    }

    /// `n` events at `delay` ms
    fn events(name: &str, ms: u64, delay: f64) -> Value {
        let n = (ms as f64 / delay) as u64;
        let v = vector(name);
        json!({"n": n, "first_ns": 0, "last_ns": (n.max(1) - 1) as f64 * delay * 1e6, "backwards": 0, "bunched": 0, "max_gap_ms": delay, "different": n,
               "mean": v, "min": v.map(|x| x - 0.1), "max": v.map(|x| x + 0.1), "samples": [v]})
    }

    /// A good phone and guest, `break_it` changing the summaries the guest gives: (console, ms, summary).
    fn world(break_it: impl Fn(&World, &str, &mut Value) + 'static) -> (FakeCtx, FakePhone) {
        let w = Shared::default();
        let guest = Box::new(move |cmd: &str, a: &Value, w: &mut World| {
            let con = a["console"].as_str().unwrap_or("one").to_string();
            match cmd {
                "sensors.start" | "sensors.set" => {
                    let old = w.v.remove(&con).filter(|_| cmd == "sensors.set").unwrap_or(json!({"on": [], "delay_ms": 200}));
                    let mut on: Vec<Value> = old["on"].as_array().unwrap().clone();
                    on.retain(|x| !a["off"].as_array().is_some_and(|o| o.contains(x)));
                    on.extend(a["on"].as_array().cloned().unwrap_or_default());
                    let d = a["delay_ms"].as_u64().or(old["delay_ms"].as_u64());
                    w.v.insert(con, json!({"on": on, "delay_ms": d}));
                    Ok(json!({"mask": 132711, "before": []}))
                }
                "sensors.collect" => {
                    let ms = a["ms"].as_u64().unwrap();
                    let mut out = json!({});
                    for (c, s) in w.v.iter().filter(|(k, _)| ["one", "split"].contains(&k.as_str())) {
                        out[c] = json!({"odd": [], "events": {}});
                        for on in s["on"].as_array().unwrap() {
                            let k = KINDS.iter().find(|k| k.2 == on).unwrap();
                            out[c]["events"][k.3] = events(k.3, ms, s["delay_ms"].as_f64().unwrap());
                        }
                        break_it(w, c, &mut out[c]);
                    }
                    w.now += ms;
                    Ok(out)
                }
                _ => Ok(Value::Null),
            }
        });
        let c = FakeCtx { w: w.clone(), handles: vec![handle()], guest, attach_fails: false, ported: true, keeps: false };
        let mut p = FakePhone::new(&w);
        p.dsp = vec!["accel", "gyro", "mag", "proximity", "ambient_light"];
        p.recording = Recording::from([
            ("accel".into(), (0..60).map(|i| vec![0.5, 0.25, 9.75 + (i % 2) as f32 * 0.01]).collect()),
            ("gyro".into(), (0..60).map(|i| vec![0.25, (i % 2) as f32 * 0.001, 0.0]).collect()),
            ("mag".into(), (0..60).map(|i| vec![30.0, (i % 2) as f32 * 0.1, -40.0]).collect()),
        ]);
        p.control = Box::new(|_, _, w| {
            let one = w.v.get("one").cloned().unwrap_or(json!({"on": [], "delay_ms": 0}));
            let streams = if one["on"] == json!([]) || w.killed && w.v.get("leak").is_none() { json!({}) } else { json!({"accel": 50.0}) };
            Ok(json!({"sensor_service": true, "file_server": 7, "last_problem": null, "serving": {"streams": streams, "gyro_bias": [0.25, 0.0, 0.0], "mag_bias": [20.0, 0.0, 0.0],
                "vms": {"test": {"connected": !w.killed, "delay_ms": one["delay_ms"], "enabled": if w.killed { Value::Null } else { one["on"].clone() }, "dropped": 0}}}}).to_string())
        });
        (c, p)
    }

    type Body = fn(&mut dyn Ctx, &mut dyn Phone) -> Run;

    fn run(f: Body, (mut c, mut p): (FakeCtx, FakePhone)) -> Outcome {
        outcome(f(&mut c, &mut p))
    }

    #[test]
    fn a_good_phone_passes() {
        for f in [exist, dsp, arrive, gravity, matches, calibrated, rates, two_rates, off, restart, killed] as [Body; 11] {
            passes(run(f, world(|_, _, _| {})));
        }
    }

    #[test]
    fn a_sensor_the_dsp_lacks() {
        let mut w = world(|_, _, _| {});
        w.1.dsp.retain(|d| *d != "proximity"); // polaris
        fails(run(exist, w), "proximity");
        let mut w = world(|_, _, _| {});
        w.1.dsp.retain(|d| *d != "proximity");
        assert!(passes(run(arrive, w)).contains("not asked for: proximity"));
        let mut w = world(|_, _, _| {});
        w.0.handles.clear();
        assert!(matches!(run(exist, w), Outcome::NotHere { .. }));
        let mut w = world(|_, _, _| {});
        w.0.handles.clear();
        w.1.files.insert("/etc/mothership".into(), vec!["sensors.json".into()]);
        fails(run(exist, w), "no sensors handle is published");
    }

    #[test]
    fn a_dead_or_stuck_dsp() {
        let mut w = world(|_, _, _| {});
        w.1.recording.remove("gyro");
        fails(run(dsp, w), "gyro: 0 samples");
        let mut w = world(|_, _, _| {});
        w.1.recording.insert("mag".into(), vec![vec![1.0, 2.0, 3.0]; 60]);
        fails(run(dsp, w), "repeats one value");
    }

    #[test]
    fn faults_in_the_stream() {
        fails(run(arrive, world(|_, _, s| { s["events"].as_object_mut().unwrap().remove("light"); })), "light: enabled, no event");
        fails(run(arrive, world(|_, _, s| s["events"]["gyroscope"]["different"] = json!(1))), "gyroscope");
        fails(run(arrive, world(|_, _, s| s["events"]["gyroscope"]["bunched"] = json!(100))), "right behind another");
        fails(run(arrive, world(|_, _, s| s["events"]["acceleration"]["backwards"] = json!(1))), "older than");
        fails(run(gravity, world(|_, _, s| s["events"]["acceleration"]["mean"] = json!([0.0, 0.0, 1.0]))), "1.00 m/s²"); // in g
        assert!(matches!(run(gravity, world(|_, _, s| s["events"]["acceleration"]["max"] = json!([9.0, 9.0, 19.0]))), Outcome::Manual { .. }));
        // axes swapped on the way
        fails(run(matches, world(|_, _, s| s["events"]["acceleration-uncalibrated"]["mean"] = json!([0.25, 0.5, -9.75]))), "acceleration-uncalibrated");
        // calibrated is the raw stream
        fails(run(calibrated, world(|_, _, s| s["events"]["gyroscope"]["mean"] = json!([0.25, 0.0, 0.0]))), "minus the DSP's bias");
    }

    #[test]
    fn faults_in_the_rate() {
        // 13 Hz steps of the DSP thinned to 6.5 Hz
        fails(run(rates, world(|_, _, s| { s["events"]["magnetic"]["last_ns"] = json!(1e10); })), "magnetic");
        // everybody gets the fastest rate
        fails(run(two_rates, world(|_, c, s| if c == "one" { s["events"]["acceleration"] = events("acceleration", 3000, 20.0) })), "slow guest");
        fails(run(two_rates, world(|_, c, s| if c == "one" { s["events"]["gyroscope"] = events("gyroscope", 3000, 100.0) })), "reached the other");
        fails(run(off, world(|_, _, s| s["events"]["acceleration"] = events("acceleration", 1000, 20.0))), "after everything was switched off");
    }

    #[test]
    fn a_stream_that_dies() {
        fails(run(restart, world(|w, _, s| if w.restarted > 0 { s["events"] = json!({}) })), "no events in 40 s");
        let w = world(|_, _, _| {});
        w.0.w.0.borrow_mut().v.insert("leak".into(), json!(true));
        fails(run(killed, w), "for nobody");
        assert!(matches!(run(soak, world(|_, _, _| {})), Outcome::Manual { .. }));
        let soaking = |minutes: &str, stop: u64| {
            let mut w = world(move |w, _, s| if w.now > stop { s["events"] = json!({}) });
            w.1.asked.insert("soak".into(), minutes.into());
            run(soak, w)
        };
        passes(soaking("5", u64::MAX));
        fails(soaking("5", 150_000), "after 2.5 min the stream stopped");
    }
}
