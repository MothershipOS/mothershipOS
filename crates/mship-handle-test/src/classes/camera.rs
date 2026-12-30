//! mship.camera: docs/contracts/mship.camera-1.md
//!
//! The far end is the sensor, and what comes from it can't be chosen from here. So the guest looks at each frame (its
//! side: crates/mship-testguest) and the frames must be a sensor's: no two alike (noise), not one colour, their lines
//! in place, at the rate of the mode, while the host runs exactly that camera in exactly that mode, and none any more
//! once the host has switched it off. A camera that looks into the dark still passes on its noise; the evidence says so.
//! One that stays black at its longest exposure and highest gain is covered: that is for a person.
//!
//! The contract's MUSTs and their cases: one device per camera, names by facing, both formats, sizes and rates,
//! controls, the starting mode (devices); frames within about a second, size, rate, layout, camera off when unused
//! (cameras: ...); another size, XR24, a wider line, the scanlines control, stop and start (modes); autofocus status
//! (focus); empty streams, one black frame on release, streams stay open, camera off (taken and given back). A
//! restarted service and a killed VM: the generic lifecycle cases. No case: DMABUF buffers (they need a virtio-gpu client in the
//! guest), the torch (it would light), what a tap to focus does (needs a target), exclusive between two VMs.

use serde_json::{Value, json};

use super::audio::{ask, conf_file};
use crate::{Case, Ctx, Level, Outcome};

#[cfg(test)]
mod world;

const SOURCE: &str = "crates/mship-devices/src/bin/camera/main.rs";

pub fn cases() -> Vec<Case> {
    vec![
        Case { name: "handle: real cameras behind it", what: "The phone offers cameras that a VM can really be given.", level: Level::Host, run: |c| handle(c, &mut Phone) },
        Case { name: "caps: the cameras the phone has", what: "A VM can know which cameras the phone has.", level: Level::Host, run: |c| caps(c, &mut Phone) },
        Case { name: "cameras: the first one gives live pictures", what: "The camera works in the VM.", level: Level::Data, run: |c| first(c, &mut Phone) },
        Case { name: "cameras: each in turn", what: "Every camera of the phone works in the VM, one after the other.", level: Level::Data, run: |c| turns(c, &mut Phone) },
        Case { name: "devices: one per camera", what: "The VM's camera app finds each camera, with the right side and sizes.", level: Level::Data, run: |c| devices(c, &mut Phone) },
        Case { name: "modes: sizes, formats and line widths", what: "Photos and videos come out in the size asked for, straight and in the right colours.", level: Level::Data, run: |c| modes(c, &mut Phone) },
        Case { name: "focus: the state is reported", what: "The VM's camera app knows when the picture is sharp.", level: Level::Data, run: |c| focus(c, &mut Phone) },
        Case { name: "cameras: taken and given back while one runs", what: "Taking the cameras back blinds the VM at once; giving them back brings the picture back.", level: Level::Lifecycle, run: |c| playing(c, &mut Phone) },
    ]
}

/// The host's side.
trait Rig {
    fn sleep(&mut self, ms: u64);
    /// mship-camera's `status`
    fn status(&mut self) -> Result<Value, String>;
    fn declared(&self) -> Value;
}

struct Phone;

impl Rig for Phone {
    fn sleep(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    fn status(&mut self) -> Result<Value, String> {
        serde_json::from_str(&ask("/run/mothership/camera.sock", "status")?).map_err(|e| format!("mship-camera's status: {e}"))
    }
    fn declared(&self) -> Value {
        conf_file("device.json")["hardware"]["cameras"].clone()
    }
}

type Step<T> = Result<T, Outcome>;

fn fail(what: impl Into<String>, look_at: impl Into<String>) -> Outcome {
    Outcome::Fail { what: what.into(), look_at: look_at.into() }
}

fn not_here(why: impl Into<String>) -> Outcome {
    Outcome::NotHere { why: why.into() }
}

fn end(r: Step<Outcome>) -> Outcome {
    r.unwrap_or_else(|o| o)
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn status(r: &mut dyn Rig) -> Step<Value> {
    r.status().map_err(|e| fail(format!("mship-camera doesn't answer: {e}"), "journalctl -u mship-camera"))
}

fn handle(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let hs = c.handles("camera");
        let Some(h) = hs.first() else {
            return Err(c.unpublished("camera"));
        };
        let st = status(r)?;
        let names: Vec<&str> = list(&st["cameras"]).iter().filter_map(|c| c["name"].as_str()).collect();
        match (h["present"] != false, names.is_empty()) {
            (true, true) => Err(fail("the cameras are offered with nothing behind them: libcamera finds no camera on this phone.", format!("{SOURCE} serve(): .present(...)"))),
            (false, false) => Err(fail(format!("published as not present, but the service has {}", names.join(", ")),
                format!("{SOURCE} serve(): publish_handles() runs once at start; cameras that scan() finds later never set present"))),
            (false, true) if r.declared() == true => Err(fail("the port says the phone has cameras (device.json hardware.cameras), libcamera finds none", "cam -l; the sensors' drivers and the device tree (dmesg)")),
            (false, true) => Err(not_here("no camera found; the handle says so itself (not present)")),
            (true, false) => Ok(Outcome::Pass { evidence: names.join(", ") }),
        }
    })())
}

fn caps(c: &dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let hs = c.handles("camera");
        let Some(h) = hs.first().filter(|h| h["present"] != false) else {
            return Err(not_here("no camera is present"));
        };
        let st = status(r)?;
        let look = format!("{SOURCE} serve(): the handle's .caps(...), which mship.camera-1.md \"Caps\" asks for");
        let said = list(&h["caps"]["cameras"]);
        let real = list(&st["cameras"]);
        let names = |v: &[Value]| -> Vec<String> { v.iter().map(|c| c["name"].as_str().unwrap_or("?").to_string()).collect() };
        if names(said) != names(real) {
            return Err(fail(format!("expected caps.cameras {:?} (what the service runs), found caps {}", names(real), h["caps"]), look));
        }
        if let Some(c) = said.iter().find(|c| !matches!(c["facing"].as_str(), Some("back" | "front" | "external")) || c["width"].is_null() && c["size"].is_null()) {
            return Err(fail(format!("a camera needs its facing (back, front, external) and size in the caps, found {c}"), look));
        }
        Ok(Outcome::Pass { evidence: names(said).join(", ") })
    })())
}

/// The cameras can be tried: the handle is present and the service has some. Its cameras.
fn need(c: &dyn Ctx, r: &mut dyn Rig) -> Step<Vec<Value>> {
    if !c.handles("camera").iter().any(|h| h["present"] != false) {
        return Err(not_here("no camera is offered on this phone"));
    }
    let cams = list(&status(r)?["cameras"]).to_vec();
    if cams.is_empty() {
        return Err(not_here("the phone has no camera (see the case on the handle)"));
    }
    Ok(cams)
}

fn guest(c: &mut dyn Ctx, cmd: &str, args: Value) -> Step<Value> {
    c.guest(cmd, args).map_err(|e| fail(format!("in the VM, {cmd}: {e}"), "the guest kernel's virtio-media, crosvm's --v4l2-proxy arguments (<vm dir>/crosvm.log), /run/mothership/camera/<vm>/"))
}

fn lend(c: &mut dyn Ctx, on: bool) -> Step<()> {
    let r = if on { c.attach("cameras") } else { c.detach("cameras") };
    r.map_err(|e| fail(format!("{} the cameras: {e}", if on { "lending" } else { "taking back" }), "journalctl -u mothershipd -u mship-camera"))
}

/// The guest's camera devices, as many as the host has.
fn guest_cameras(c: &mut dyn Ctx, cams: &[Value]) -> Step<Vec<Value>> {
    let l = guest(c, "camera.list", json!({}))?;
    let l = list(&l).to_vec();
    if l.len() != cams.len() {
        let names: Vec<&str> = l.iter().filter_map(|c| c["name"].as_str()).collect();
        return Err(fail(format!("expected {} cameras in the VM, it has {}: {names:?}", cams.len(), l.len()),
                        "/run/mothership/camera/<vm>/ when the VM started, crates/mship-launch/src/main.rs camera_nodes()"));
    }
    Ok(l)
}

/// "1280x720@30" in numbers.
fn mode(s: &str) -> Option<(u64, u64, f64)> {
    let (wh, fps) = s.split_once('@')?;
    let (w, h) = wh.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, fps.parse().ok()?))
}

fn modes_of(cam: &Value) -> Vec<(u64, u64, f64)> {
    list(&cam["modes"]).iter().filter_map(|m| mode(m.as_str()?)).collect()
}

fn devices(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let cams = need(c, r)?;
        let got = guest_cameras(c, &cams)?;
        let vm = c.vm().name;
        let nodes = status(r)?["vms"][&vm].clone();
        let look = format!("{SOURCE} Node::new(), the kernel's mship-vcam, crosvm's V4L2 proxy");
        let mut told = vec![];
        for (i, (g, h)) in got.iter().zip(&cams).enumerate() {
            let name = h["name"].as_str().unwrap_or("?");
            let bad = |what: String| Err(fail(format!("{name} camera: {what}"), look.clone()));
            // V4L2 card names have 31 characters
            let want: String = format!("{name} camera").chars().take(31).collect();
            if g["name"] != want.as_str() {
                return bad(format!("expected the name {want:?} in place {i}, the VM has {}", g["name"]));
            }
            let formats: Vec<&str> = list(&g["formats"]).iter().filter_map(Value::as_str).collect();
            if !["NV12", "XR24"].iter().all(|f| formats.contains(f)) {
                return bad(format!("expected the formats NV12 and XR24, the VM has {formats:?}"));
            }
            let mut offered: Vec<(u64, u64, u64)> = list(&g["sizes"]).iter().flat_map(|s| {
                let (w, h) = (s["width"].as_u64().unwrap_or(0), s["height"].as_u64().unwrap_or(0));
                list(&s["fps"]).iter().map(move |f| (w, h, f.as_f64().unwrap_or(0.0).round() as u64)).collect::<Vec<_>>()
            }).collect();
            let mut has: Vec<(u64, u64, u64)> = modes_of(h).iter().map(|m| (m.0, m.1, m.2.round() as u64)).collect();
            offered.sort();
            has.sort();
            if offered != has {
                return bad(format!("expected the modes {has:?}, the VM is offered {offered:?}"));
            }
            // the name says the side, the control must too
            let side = &g["controls"]["orientation"]["value"];
            let want = if name.starts_with("front") { Some(0) } else if name.starts_with("back") { Some(1) } else { None };
            if want.is_some_and(|w| *side != w) {
                return bad(format!("expected camera orientation {want:?} (0 front, 1 back), the VM has {side}"));
            }
            let turn = g["controls"]["rotation"]["value"].as_i64().unwrap_or(-1);
            if ![0, 90, 180, 270].contains(&turn) {
                return bad(format!("expected a sensor rotation of 0, 90, 180 or 270 degrees, the VM has {turn}"));
            }
            let (lens, active) = (!h["lens"].is_null(), g["controls"]["focus_auto"]["active"] == true);
            if lens != active {
                return bad(format!("it has {} focus lens, the VM's focus controls are {}", if lens { "a" } else { "no" }, if active { "active" } else { "inactive" }));
            }
            // before anyone set a format: the mode the host starts it in
            let start = nodes[i]["mode"].as_str().and_then(mode);
            if let Some((w, h, _)) = start
                && nodes[i]["streaming"] != true
                && (g["now"]["width"] != w || g["now"]["height"] != h)
            {
                return bad(format!("the host has it in {w}x{h}, the VM in {}x{}", g["now"]["width"], g["now"]["height"]));
            }
            told.push(format!("{name} ({} modes, {turn} degrees{})", offered.len(), if lens { ", focus" } else { "" }));
        }
        Ok(Outcome::Pass { evidence: told.join("; ") })
    })())
}

fn num(f: &Value, k: &str) -> f64 {
    f[k].as_f64().unwrap_or(f64::NAN)
}

/// Luma of one value everywhere, and no colour.
fn black(f: &Value) -> bool {
    let nv12 = !f["u"].is_null();
    let top = if nv12 { 17.0 } else { 1.0 };
    num(f, "max") <= top && (!nv12 || ((num(f, "u") - 128.0).abs() <= 2.0 && (num(f, "v") - 128.0).abs() <= 2.0))
}

/// a picture darker than this (luma) shows little more than the sensor's noise
const DARK: f64 = 24.0;
/// how far a camera's rate may be from what it says
const RATE: f64 = 0.15;

/// Frames a second, by the frames' own times.
fn rate(frames: &[Value]) -> f64 {
    let (Some(first), Some(last)) = (frames.first(), frames.last()) else { return f64::NAN };
    (frames.len() - 1) as f64 * 1000.0 / (num(last, "ts") - num(first, "ts"))
}

/// The rate is further off than allowed (or not known).
fn off(rate: f64, fps: f64) -> bool {
    !((rate / fps - 1.0).abs() <= RATE)
}

/// The frames are a running camera's: Ok(what they show), Err(what is wrong).
fn live(frames: &[Value], fps: f64) -> Result<String, String> {
    if frames.len() < 4 {
        return Err(format!("{} frames came", frames.len()));
    }
    if let Some(b) = frames.iter().find_map(|f| f["bad"].as_str()) {
        return Err(format!("a frame is {b}"));
    }
    if frames.iter().any(|f| f["bytes"] == 0) {
        return Err("a frame has no data".into());
    }
    if frames.iter().all(black) {
        return Err("every frame is black (not even the sensor's noise)".into());
    }
    if frames.iter().all(|f| num(f, "max") - num(f, "min") < 2.0) {
        return Err(format!("every frame is one even colour (luma {})", num(&frames[0], "mean").round()));
    }
    let same = frames.windows(2).filter(|w| w[0]["hash"] == w[1]["hash"]).count();
    if same * 4 >= frames.len() {
        return Err(format!("the picture is frozen: {same} of {} frames are the same as the one before", frames.len()));
    }
    // a camera's pictures are straight: lines shifted against each other mean a wrong stride (one pixel: a slanted edge)
    let skews: Vec<i64> = frames.iter().filter_map(|f| f["skew"].as_i64()).collect();
    let bent: Vec<i64> = skews.iter().copied().filter(|s| s.abs() > 1).collect();
    if bent.len() * 2 > skews.len() {
        let luma = frames.iter().map(|f| num(f, "mean")).sum::<f64>() / frames.len() as f64;
        // a wrong stride shifts every frame's lines alike; noise alone gives no shift at all (the guest's skew())
        let same = bent.iter().map(|b| bent.iter().filter(|o| *o == b).count()).max().unwrap_or(0);
        let why = if same * 2 > bent.len() { format!("each line is shifted by {} pixels against the one before (a wrong stride", bent[bent.len() / 2]) }
            else { "its lines are shifted differently in every frame (no wrong stride: the pixels' bytes are out of step, some were lost or added".to_string() };
        return Err(format!("the picture leans: {why}; luma {luma:.0}, shifts {skews:?})"));
    }
    let mut gaps: Vec<f64> = frames.windows(2).map(|w| (num(&w[1], "ts") - num(&w[0], "ts")) / (num(&w[1], "seq") - num(&w[0], "seq")).max(1.0)).collect();
    gaps.sort_by(f64::total_cmp);
    let rate = rate(frames);
    if gaps[0] <= 0.0 || !rate.is_finite() {
        return Err("the frames' times don't move forward".into());
    }
    if off(rate, fps) {
        return Err(format!("expected {fps:.0} frames a second, measured {rate:.1}"));
    }
    let mean = frames.iter().map(|f| num(f, "mean")).sum::<f64>() / frames.len() as f64;
    let seen = if mean < DARK { "dark, only its noise" } else if skews.is_empty() { "without texture: point it at something to judge the lines" } else { "straight lines" };
    Ok(format!("{rate:.1} fps, luma {mean:.0}, {seen}"))
}

/// Stream a camera for `n` frames after its first: (format, frames, ms to the first frame). `args`: what camera.start takes.
fn shoot(c: &mut dyn Ctx, r: &mut dyn Rig, args: Value, n: usize) -> Step<(Value, Vec<Value>, u64, Value)> {
    let s = guest(c, "camera.start", args)?;
    // "within about a second"; the pipeline's start and a mode change take another
    let mut waited = 0;
    let mut frames = vec![];
    while waited < 4000 + 50 * n {
        let v = guest(c, "camera.frames", json!({"id": s["id"]}))?;
        frames = list(&v["frames"]).to_vec();
        if frames.len() > n || (v["streams"] == false && waited > 0) {
            break;
        }
        r.sleep(100);
        waited += 100;
    }
    // what the host runs meanwhile
    let st = status(r)?;
    let done = guest(c, "camera.stop", json!({"id": s["id"]}))?;
    if let Some(e) = done["error"].as_str() {
        return Err(fail(format!("the VM's stream failed: {e}"), "journalctl -u mship-camera; crosvm's V4L2 proxy (<vm dir>/crosvm.log)"));
    }
    if frames.is_empty() {
        return Err(fail("no frame came within 4 s of streaming (about one is allowed)", "journalctl -u mship-camera (\"camera on\", gst-launch), the camera's status"));
    }
    let first = frames[0]["after_ms"].as_u64().unwrap_or(0);
    // the first frames may still settle (exposure, the mode's change)
    Ok((s["format"].clone(), frames, first, st))
}

/// Frames after which the exposure has settled, from its start to its most.
const EXPOSED: usize = 100;

/// A picture that stays black: covered (nothing to see at the most the sensor exposes), or not exposed at all.
fn dark(name: &str, asked: &str, light: &Value) -> Outcome {
    let share = |k: &str| num(light, k) / num(light, &format!("{k}_max"));
    let (e, g) = (share("exposure"), share("gain"));
    if e >= 0.9 && g >= 0.9 {
        return Outcome::Manual { todo: format!("The {name} camera sees no light (black at its longest exposure and highest gain): it is covered or in the dark. Uncover it \
            (the phone lies on it? turn it over) or repeat it in daylight. If the picture stays black then, the camera is broken.") };
    }
    let how = if e.is_nan() || g.is_nan() { "its exposure isn't known".to_string() } else { format!("exposure at {:.0} %, gain at {:.0} % of the most", e * 100.0, g * 100.0) };
    fail(format!("{name} camera, {asked}: every frame is black, and it isn't for want of light: {how} after {EXPOSED} frames"),
         format!("{SOURCE} light(), RawAe; libcamera's exposure control; the sensor's driver (dmesg)"))
}

/// One camera streams as asked, the host runs it and nothing else, and switches it off after.
fn check(c: &mut dyn Ctx, r: &mut dyn Rig, vm_cam: &Value, name: &str, want: (u64, u64, f64), extra: Value) -> Step<(String, Value)> {
    let mut a = json!({"node": vm_cam["node"], "width": want.0, "height": want.1, "fps": want.2, "fourcc": "NV12"});
    for (k, v) in extra.as_object().into_iter().flatten() {
        a[k] = v.clone();
    }
    let asked = format!("{}x{}@{:.0} {}", want.0, want.1, want.2, a["fourcc"].as_str().unwrap_or("?"));
    let named = |o| match o {
        Outcome::Fail { what, look_at } => fail(format!("{name} camera, {asked}: {what}"), look_at),
        o => o,
    };
    let (format, mut frames, first, mut st) = shoot(c, r, a.clone(), 14).map_err(named)?;
    let bad = |what: String, look: &str| Err(fail(format!("{name} camera, {asked}: {what}"), look));
    if format["width"] != want.0 || format["height"] != want.1 || format["fourcc"] != a["fourcc"] {
        return bad(format!("the VM got {format}"), "the kernel's mship-vcam (S_FMT)");
    }
    if let Some(s) = a["stride"].as_u64()
        && format["stride"] != s
    {
        return bad(format!("asked for {s} bytes a line, got {}", format["stride"]), "the kernel's mship-vcam vcam_fill_cap()");
    }
    if frames.iter().skip(2).all(black) {
        // dark: the exposure takes some seconds to rise
        let (_, more, _, now) = shoot(c, r, a.clone(), EXPOSED).map_err(named)?;
        frames = more[more.len().saturating_sub(14)..].to_vec();
        st = now;
        if frames.iter().all(black) {
            return Err(dark(name, &asked, &st["light"][name]));
        }
    }
    // the service leaves whole frames out to keep the rate: over a dozen frames one more or less, and the first ones'
    // uneven start, are most of the allowed 15 %. Off there: counted over many frames, with the same limit
    let short = rate(&frames[2.min(frames.len() - 1)..]);
    if short.is_finite() && short > 0.0 && off(short, want.2) {
        let (_, more, _, now) = shoot(c, r, a.clone(), EXPOSED).map_err(named)?;
        (frames, st) = (more, now);
    }
    let settled = &frames[2.min(frames.len() - 1)..];
    let shows = match live(settled, want.2) {
        Ok(s) => s,
        Err(e) => return bad(e, &format!("{SOURCE} job(), gpu.rs convert() (layout, stride); the sensor's driver (dmesg)")),
    };
    if first > 2500 {
        return bad(format!("the first frame came after {first} ms (about a second is allowed)"), &format!("{SOURCE} reconcile()"));
    }
    let running: Vec<&str> = list(&st["running"]).iter().filter_map(Value::as_str).collect();
    if running != [name] {
        return bad(format!("the host runs {running:?} while the VM streams from {name}"), &format!("{SOURCE} reconcile()"));
    }
    let vm = c.vm().name;
    let node = list(&st["vms"][&vm]).iter().find(|n| n["camera"] == name).cloned().unwrap_or_default();
    if node["mode"].as_str().and_then(mode).map(|m| (m.0, m.1)) != Some((want.0, want.1)) {
        return bad(format!("the host runs it in {}", node["mode"]), &format!("{SOURCE} events() EVENT_MODE"));
    }
    // off again
    for n in 0.. {
        if list(&status(r)?["running"]).is_empty() {
            break;
        }
        if n == 15 {
            return bad("the camera still runs 1.5 s after the VM stopped streaming".into(), &format!("{SOURCE} reconcile()"));
        }
        r.sleep(100);
    }
    Ok((format!("{name} {asked}: first after {first} ms, {shows}"), settled[settled.len() - 1].clone()))
}

/// The mode a camera starts in.
fn start_mode(cam: &Value, vm_cam: &Value) -> (u64, u64, f64) {
    let (w, h) = (vm_cam["now"]["width"].as_u64().unwrap_or(1280), vm_cam["now"]["height"].as_u64().unwrap_or(720));
    let all = modes_of(cam);
    all.iter().filter(|m| m.0 == w && m.1 == h).copied().min_by(|a, b| (a.2 - 30.0).abs().total_cmp(&(b.2 - 30.0).abs()))
        .or_else(|| all.first().copied()).unwrap_or((w, h, 30.0))
}

fn first(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let cams = need(c, r)?;
        lend(c, true)?;
        let vm = guest_cameras(c, &cams)?;
        let (s, _) = check(c, r, &vm[0], cams[0]["name"].as_str().unwrap_or("?"), start_mode(&cams[0], &vm[0]), json!({}))?;
        Ok(Outcome::Pass { evidence: s })
    })())
}

fn turns(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let cams = need(c, r)?;
        if cams.len() < 2 {
            return Err(not_here("the phone has one camera"));
        }
        lend(c, true)?;
        let vm = guest_cameras(c, &cams)?;
        let (mut told, mut covered) = (vec![], vec![]);
        // the first once more at the end: it has to come back after the others
        for i in (1..cams.len()).chain([0]) {
            match check(c, r, &vm[i], cams[i]["name"].as_str().unwrap_or("?"), start_mode(&cams[i], &vm[i]), json!({})) {
                Ok((s, _)) => told.push(s),
                // a covered one doesn't keep the others from their turn (a phone always lies on one side)
                Err(Outcome::Manual { todo }) => covered.push(todo),
                Err(o) => return Err(o),
            }
        }
        if !covered.is_empty() {
            return Err(Outcome::Manual { todo: format!("{}{}", covered.join(" "), if told.is_empty() { String::new() } else { format!(" The others work: {}", told.join("; ")) }) });
        }
        Ok(Outcome::Pass { evidence: told.join("; ") })
    })())
}

fn modes(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let cams = need(c, r)?;
        lend(c, true)?;
        let vm = guest_cameras(c, &cams)?;
        let (cam, g) = (&cams[0], &vm[0]);
        let name = cam["name"].as_str().unwrap_or("?");
        let base = start_mode(cam, g);
        let all = modes_of(cam);
        let (nv, a) = check(c, r, g, name, base, json!({}))?;
        // stopped and started again, in the other format: the same scene in the same colours
        let (xr, b) = check(c, r, g, name, base, json!({"fourcc": "XR24"}))?;
        let off = (0..3).map(|i| (a["rgb"][i].as_f64().unwrap_or(0.0) - b["rgb"][i].as_f64().unwrap_or(0.0)).abs()).fold(0.0, f64::max);
        if off > 25.0 {
            return Err(fail(format!("{name} camera: NV12 and XR24 show different colours: mean RGB {} against {}", a["rgb"], b["rgb"]), "crates/mship-devices/src/bin/camera/gpu.rs (BT.601, byte order, where the chroma starts)"));
        }
        let mut told = vec![nv, xr];
        // a longer line, and chroma after padded rows
        let wide = (base.0 + 128).next_multiple_of(256);
        told.push(check(c, r, g, name, base, json!({"stride": wide, "scanlines": 32}))?.0);
        // the largest, and one whose lines are not whole 64-byte groups
        let largest = all.iter().copied().max_by_key(|m| m.0 * m.1);
        let odd = all.iter().copied().filter(|m| m.0 % 64 != 0).min_by_key(|m| m.0 * m.1);
        for m in [largest, odd].into_iter().flatten().filter(|m| *m != base) {
            told.push(check(c, r, g, name, m, json!({}))?.0);
        }
        Ok(Outcome::Pass { evidence: told.join("; ") })
    })())
}

fn focus(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let cams = need(c, r)?;
        let Some(i) = cams.iter().position(|c| !c["lens"].is_null()) else {
            return Err(not_here("no camera of the phone has a focus lens"));
        };
        lend(c, true)?;
        let vm = guest_cameras(c, &cams)?;
        let name = cams[i]["name"].as_str().unwrap_or("?").to_string();
        let s = guest(c, "camera.start", json!({"node": vm[i]["node"]}))?;
        // continuous autofocus is on by default: a search starts with the first frames
        let mut seen = vec![];
        for _ in 0..30 {
            r.sleep(100);
            let v = guest(c, "camera.control", json!({"node": vm[i]["node"], "name": "auto_focus_status"}))?["value"].as_i64().unwrap_or(0);
            if v != 0 && !seen.contains(&v) {
                seen.push(v);
            }
        }
        let host = status(r)?["focus"][&name].clone();
        guest(c, "camera.stop", json!({"id": s["id"]}))?;
        if host.is_null() {
            return Err(fail(format!("{name} camera: the host doesn't focus it while it runs"), "crates/mship-devices/src/bin/camera/af.rs; journalctl -u mship-camera"));
        }
        if seen.is_empty() {
            return Err(fail(format!("{name} camera: the host's autofocus works ({host}), but the VM's V4L2_CID_AUTO_FOCUS_STATUS stayed 0 (idle) for 3 s"),
                            format!("{SOURCE} v4l2::CID_AUTO_FOCUS_STATUS (the kernel's is 0x009a091e), report_af()")));
        }
        Ok(Outcome::Pass { evidence: format!("{name}: status {seen:?} (1 busy, 2 reached, 4 failed), host {host}") })
    })())
}

/// One stream over everything: nothing while empty, frames once lent, one black frame and silence once taken, again.
fn playing(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let cams = need(c, r)?;
        lend(c, false)?;
        let vm = guest_cameras(c, &cams)?;
        let name = cams[0]["name"].as_str().unwrap_or("?").to_string();
        let (w, h, fps) = start_mode(&cams[0], &vm[0]);
        let s = guest(c, "camera.start", json!({"node": vm[0]["node"], "width": w, "height": h, "fps": fps, "fourcc": "NV12"}))?;
        let look = format!("{SOURCE} release(), job()");
        let id = s["id"].clone();
        let since = |c: &mut dyn Ctx, from: usize| -> Step<Vec<Value>> {
            let v = guest(c, "camera.frames", json!({"id": id, "from": from}))?;
            if v["streams"] == false {
                return Err(fail("the VM's stream ended by itself; it must stay open whoever holds the cameras", format!("{SOURCE} release(); crosvm's V4L2 proxy")));
            }
            Ok(list(&v["frames"]).to_vec())
        };
        r.sleep(1200);
        let mut n = since(c, 0)?.len();
        if n > 0 {
            return Err(fail(format!("without the handle the VM got {n} frames"), look));
        }
        let mut told = vec![];
        for turn in ["lent", "lent again"] {
            lend(c, true)?;
            let mut got = vec![];
            for _ in 0..30 {
                r.sleep(100);
                got = since(c, n)?;
                if got.len() > 12 {
                    break;
                }
            }
            if got.len() <= 12 {
                return Err(fail(format!("{turn}: {} frames in 3 s for a stream that was already open", got.len()), format!("{SOURCE} control() attach, reconcile()")));
            }
            // a dozen frames with their uneven start don't tell the rate (see check()): off there, counted over many
            for _ in 0..100 {
                if !off(rate(&got[2..]), fps) || got.len() > EXPOSED {
                    break;
                }
                r.sleep(100);
                got = since(c, n)?;
            }
            live(&got[2..], fps).map_err(|e| fail(format!("{turn}: {e}"), look.clone()))?;
            lend(c, false)?;
            // how far it was when the release had returned
            let before = since(c, n)?.len();
            r.sleep(1000);
            let rest = since(c, n)?;
            let last = rest.last().cloned().unwrap_or_default();
            if !black(&last) {
                return Err(fail(format!("taken back: the VM's last picture is still the camera's (luma {:.0}); it must get one black frame", num(&last, "mean")), look));
            }
            // the black ones after the camera's last picture (a sensor's first frames can be black, too)
            let blacks = rest.iter().rev().take_while(|f| black(f)).count();
            let still = rest[before.min(rest.len())..].iter().filter(|f| !black(f)).count();
            if blacks > 1 {
                return Err(fail(format!("taken back: {blacks} black frames came, one is expected and then nothing (black: {:?} of {}, {before} had come when it was taken)", rest.iter().enumerate().filter(|f| black(f.1)).map(|f| f.0).collect::<Vec<_>>(), rest.len()), look));
            }
            // a frame or two were under way
            if still > 3 {
                return Err(fail(format!("taken back: {still} more pictures of the camera came after the release"), look));
            }
            if !list(&status(r)?["running"]).is_empty() {
                return Err(fail(format!("taken back: the host still runs {name}"), format!("{SOURCE} release()")));
            }
            n += rest.len();
            told.push(format!("{turn}: {} pictures, then one black frame and nothing for 1 s", rest.len() - 1));
        }
        let st = status(r)?;
        if !st["lent"].is_null() {
            return Err(fail(format!("after the release the service still lends the cameras to {}", st["lent"]), look));
        }
        guest(c, "camera.stop", json!({"id": id}))?;
        Ok(Outcome::Pass { evidence: format!("nothing while empty; {}; {name} is off", told.join("; ")) })
    })())
}
