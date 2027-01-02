//! mship.display: what the guest draws is what the panel scans out. The guest puts a test picture with a random token on
//! its screen (crates/mship-testguest/src/classes/display/pattern.rs); this side reads the panel's framebuffer back
//! from the kernel (`eye`) and compares it pixel by pixel. No verdict rests on a log: crosvm's and the presenter's lines
//! are only quoted when a picture is wrong.

pub mod eye;
#[path = "../../../mship-testguest/src/classes/display/drm.rs"]
pub mod drm;
#[path = "../../../mship-testguest/src/classes/display/pattern.rs"]
pub mod pattern;

use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Case, Ctx, Level, Outcome};
use eye::{Drawn, Eye, OWNER, PRESENTER, Panel, Scan, compare};

/// Ok: the evidence. Err: any other outcome.
pub type Verdict = Result<String, Outcome>;

const GROUP: &str = "display";
/// The lease's handshake (mship-screen takes the home screen's lease back and lends the presenter one): the contract's "within one refresh of
/// attach" counts from there, and this side can only see the whole.
const HANDSHAKE: Duration = Duration::from_millis(500);

pub fn fail(what: impl Into<String>, look_at: impl Into<String>) -> Outcome {
    Outcome::Fail { what: what.into(), look_at: look_at.into() }
}

pub fn done(v: Verdict) -> Outcome {
    v.map_or_else(|o| o, |evidence| Outcome::Pass { evidence })
}

/// Run a case with the eye on the built-in panel.
pub fn on_panel(c: &mut dyn Ctx, f: fn(&mut dyn Ctx, &mut dyn Eye) -> Verdict) -> Outcome {
    let Some(p) = mship_core::device::panel() else { return Outcome::NotHere { why: "this phone has no built-in panel".into() } };
    match Panel::open(&p.output) {
        Ok(mut e) => done(f(c, &mut e)),
        Err(e) => fail(e, "run as root; /sys/class/drm"),
    }
}

macro_rules! case {
    ($level:ident $name:literal, $what:literal, $f:ident) => {
        Case { name: $name, what: $what, level: Level::$level, run: |c| on_panel(c, $f) }
    };
}

pub fn cases() -> Vec<Case> {
    vec![
        case!(Host "handle's size and refresh rate are the panel's", "a VM's picture has the wrong size or speed", caps_match_panel),
        case!(Host "whoever holds the display is on the panel", "the display is lent and the VM's screen stays dark", lent_now),
        case!(Data "display: lent means the panel shows the guest's buffer", "the display is lent and the VM's screen stays dark", lent_means_shown),
        case!(Data "guest's screen has the handle's mode, attached or not", "a VM's picture has the wrong size, or changes when it is shown", mode_stays),
        case!(Data "a 2D resource", "boot screens and consoles of a VM are dark or garbled", resource_2d),
        case!(Data "a native context's buffer, every row length", "Android's or a desktop's picture is skewed or missing", native_strides),
        case!(Data "a native context's buffer shown by the process that made it", "a full-screen program in a VM is dark", native_same_fd),
        case!(Data "a buffer of the host's gralloc", "Android's picture is skewed or missing", cross_domain),
        case!(Data "a buffer in guest memory", "a VM without GPU drawing has no picture", guest_blob),
        case!(Data "a picture the GPU drew", "what a VM's GPU draws doesn't reach the screen", gpu_drawn),
        case!(Data "a width that isn't 64 aligned", "a VM with its own screen size has a skewed picture", uneven_size),
        case!(Data "every pixel format the guest is offered", "wrong colours in some programs", formats),
        case!(Data "the display engine's own checksum", "the panel shows something else than the buffer in memory", same_crc),
        case!(Data "frame pacing", "stutter, or a VM that draws frames nobody sees and drains the battery", pacing),
        case!(Lifecycle "newest frame on attach", "switching to a VM shows an old picture or a dark screen first", newest_on_attach),
        case!(Lifecycle "back to the host and to the VM again", "after leaving a VM the phone's own screen doesn't return", back_to_host),
        case!(Lifecycle "frames are paced while the host has the display", "a VM in the background draws without limit and drains the battery", paced_while_away),
        case!(Lifecycle "mothershipd restarted while a VM is shown", "after mothershipd stops or crashes the phone stays dark, or its VMs don't start", daemon_restart),
        Case { name: "external display", what: "a monitor on USB-C stays dark", level: Level::Lifecycle, run: external },
        case!(Lifecycle "VM killed while it is shown", "a crashed VM leaves the phone with a dead screen", vm_killed),
    ]
}

/// A random token; + 1 and + 2 stay exact in JSON.
pub fn token() -> u64 {
    std::hash::RandomState::new().build_hasher().finish() >> 16
}

#[derive(Debug, Clone, Copy)]
pub struct Mode {
    pub w: u32,
    pub h: u32,
    pub hz: f64,
}

/// The panel's handle: its caps.
pub fn caps(c: &dyn Ctx) -> Result<Mode, Outcome> {
    let h = c.handles("display").into_iter().find(|h| h["group"] == GROUP)
        .ok_or_else(|| fail("no handle display:panel0 is published, though the phone has a panel", "mothershipd/src/handles.rs builtins(); is mothershipd running?"))?;
    let n = |k: &str| h["caps"][k].as_u64().filter(|v| *v > 0).ok_or_else(|| fail(format!("the handle's caps have no {k}: {}", h["caps"]), "mothershipd/src/handles.rs builtins(), device.json panel"));
    n("dpi")?;
    Ok(Mode { w: n("width")? as u32, h: n("height")? as u32, hz: n("refresh_hz")? as f64 })
}

pub fn guest(c: &mut dyn Ctx, command: &str, args: Value) -> Result<Value, Outcome> {
    c.guest(command, args.clone()).map_err(|e| fail(format!("in the guest, {command} {args}: {e}"), format!("{} and kernel.log beside it", c.vm().dir.join("qemu.log").display())))
}

pub fn attach(c: &mut dyn Ctx) -> Result<(), Outcome> {
    c.attach(GROUP).map_err(|e| fail(format!("lending the display: {e}"), "journalctl -u mothershipd"))
}

pub fn detach(c: &mut dyn Ctx) -> Result<(), Outcome> {
    c.detach(GROUP).map_err(|e| fail(format!("taking the display back: {e}"), "journalctl -u mothershipd"))
}

/// The test VM's slot of a contract (vm.json), if it has one.
pub fn slot(c: &dyn Ctx, contract: &str) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(c.vm().dir.join("vm.json")).ok()?).ok()?;
    v["slots"].as_object()?.values().find(|s| s["contract"] == contract).cloned()
}

/// Draw the test picture in the guest and show it there.
pub fn show(c: &mut dyn Ctx, path: &str, token: u64, more: Value) -> Result<Drawn, Outcome> {
    let mut a = json!({"path": path, "token": token});
    if let (Some(a), Some(m)) = (a.as_object_mut(), more.as_object()) {
        a.extend(m.clone());
    }
    let r = guest(c, "display.show", a)?;
    let n = |k: &str| r[k].as_u64().unwrap_or(0) as u32;
    Ok(Drawn { w: n("w"), h: n("h"), stride: n("stride"), token })
}

/// What the logs say about pictures that didn't get through, for a failed verdict only.
fn hints(c: &dyn Ctx) -> String {
    let dir = c.vm().dir;
    let last = |f: &str, words: &[&str]| {
        let s = String::from_utf8_lossy(&std::fs::read(dir.join(f)).unwrap_or_default()).into_owned();
        s.lines().rev().take(400).find(|l| words.iter().any(|w| l.contains(w))).map(|l| format!("; {f} says: {}", l.trim().chars().take(160).collect::<String>()))
    };
    [last("display.log", &["not shown", "error", "failed"]), last("qemu.log", &["wl_buffer", "scanout", "ComponentError"])].into_iter().flatten().collect()
}

/// One look: the panel shows `d`, made by the presenter.
fn look(e: &mut dyn Eye, d: &Drawn, older: Option<u64>) -> Result<(String, Scan), String> {
    let Some(s) = e.scan()? else { return Err("the panel is off (its CRTC scans nothing out)".into()) };
    if s.by != PRESENTER {
        return Err(format!("the handle says lent, the panel scans out a buffer of {}: the VM's display has no lease", s.by));
    }
    let whole = [0, 0, s.mode.0, s.mode.1];
    if s.src != [0, 0, s.w, s.h] || ((d.w, d.h) == s.mode && s.dst != whole) || s.dst[0] + s.dst[2] > s.mode.0 || s.dst[1] + s.dst[3] > s.mode.1 {
        return Err(format!("the picture is cut or moved: {:?} of {}x{} goes to {:?} of the {}x{} panel", s.src, s.w, s.h, s.dst, s.mode.0, s.mode.1));
    }
    let data = e.pixels(&s)?;
    compare(&s, &data, d, older).map(|t| (t, s))
}

/// The panel shows `d` within a second or so.
pub fn shown(c: &mut dyn Ctx, e: &mut dyn Eye, d: &Drawn, older: Option<u64>) -> Verdict {
    let mut last = String::new();
    for _ in 0..12 {
        match look(e, d, older) {
            Ok((t, _)) => return Ok(t),
            Err(x) => last = x,
        }
        e.sleep(Duration::from_millis(100));
    }
    let dir = c.vm().dir;
    let at = if last.contains("no lease") {
        format!("mothershipd/src/handover.rs leased() and the VM's vm.json display_mode; {}: is a lease requested and granted?", dir.join("display.log").display())
    } else if last.contains("is off") {
        "mothershipd: the screen's state; mship-presenter's power state (SIGUSR1/2)".into()
    } else {
        format!("the guest's buffer {}x{} stride {}: mship-presenter's import (zc.rs, kms.rs) and crosvm's export of it; {}", d.w, d.h, d.stride, dir.join("display.log").display())
    };
    Err(fail(format!("{last}{}", hints(c)), at))
}

/// The buffer kind for the cases that aren't about one: what this VM's guests draw into. (The kernel's own dumb buffers
/// have a case of their own, "a 2D resource"; with them here one fault hid what all the others look for.)
pub fn usual(c: &mut dyn Ctx) -> Result<&'static str, Outcome> {
    Ok(if super::gpu::offered(c)?.iter().any(|t| t == "drm") { "native" } else { "dumb" })
}

/// The guest draws, as an OS does when it starts.
pub fn first_picture(c: &mut dyn Ctx) -> Result<(), Outcome> {
    let path = usual(c)?;
    show(c, path, token(), Value::Null).map(|_| ())
}

/// Lend, draw through `path`, read back.
fn through(c: &mut dyn Ctx, e: &mut dyn Eye, path: &str, more: Value) -> Verdict {
    attach(c)?;
    let t = token();
    // something else first: a picture left from before can't pass
    let d = show(c, path, t, more)?;
    shown(c, e, &d, None).map_err(|o| named(o, path))
}

/// A failure with what it was about in front.
fn named(o: Outcome, name: &str) -> Outcome {
    match o {
        Outcome::Fail { what, look_at } => Outcome::Fail { what: format!("{name}: {what}"), look_at },
        o => o,
    }
}

// ------------------------------------------------------------------ no VM needed

fn caps_match_panel(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let m = caps(c)?;
    let (w, h, hz) = e.native_mode().map_err(|x| fail(x, "/sys/class/drm"))?;
    if (m.w, m.h) != (w, h) || (m.hz - hz).abs() > 1.5 {
        return Err(fail(format!("the handle says {}x{} at {} Hz, the panel's mode is {w}x{h} at {hz:.1} Hz", m.w, m.h, m.hz), "device.json panel (refresh_hz), mship_core::device::panel()"));
    }
    Ok(format!("{w}x{h} at {hz:.1} Hz, as the handle says"))
}

/// Holds for every VM, also one that is running now with compressed buffers: who made what the panel scans out.
fn lent_now(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let who = c.holder(GROUP).map_err(|x| fail(x, "mothershipd's handover.status"))?;
    // a handover in progress settles
    let mut last = None;
    for _ in 0..20 {
        let s = e.scan().map_err(|x| fail(x, "run as root"))?;
        let ok = match &s {
            None => false,
            Some(s) => (s.by == PRESENTER) == (who != "host") && s.by != OWNER,
        };
        if ok {
            let s = s.unwrap();
            return Ok(format!("{who} holds the display and the panel scans out {}'s {}x{} picture", s.by, s.w, s.h));
        }
        last = s;
        e.sleep(Duration::from_millis(100));
    }
    match last {
        None => Err(Outcome::Manual { todo: "Switch the screen on and run it again: nothing is on the panel now.".into() }),
        Some(s) => Err(fail(format!("{who} holds the display, the panel scans out a picture of {}", s.by), "mothershipd/src/handover.rs leased(); the VM's vm.json display_mode; its display.log")),
    }
}

// ------------------------------------------------------------------ data

/// The fault of 2026-12: a vm.json without "display_mode" got no lease, and the handle said lent.
fn lent_means_shown(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let conf: Value = std::fs::read(c.vm().dir.join("vm.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if !conf["display_mode"].is_null() {
        return Err(fail("the test VM's vm.json sets display_mode: this case is about a VM that doesn't", "the test VM's package"));
    }
    let path = usual(c)?;
    let r = through(c, e, path, Value::Null)?;
    lit(e).map_err(|_| fail("the guest's picture is scanned out, and the panel's backlight stays off", "mothershipd/src/brightness.rs; the presenter's power state"))?;
    Ok(format!("a VM without display_mode, drawing into a {path} buffer: {r}"))
}

/// The backlight's level (None: this panel has none), once it is on. The picture is in the display engine's state before
/// the panel has gone through its power-up, and only then does the driver switch the backlight on: 2 s for that.
pub fn lit(e: &mut dyn Eye) -> Result<Option<u32>, Outcome> {
    for _ in 0..20 {
        match e.backlight() {
            Some((0, _)) => e.sleep(Duration::from_millis(100)),
            l => return Ok(l.map(|l| l.0)),
        }
    }
    Err(fail("the picture is there and the backlight stays off for 2 s", "the panel's driver; mothershipd/src/brightness.rs"))
}

fn mode_stays(c: &mut dyn Ctx, _: &mut dyn Eye) -> Verdict {
    let m = caps(c)?;
    for when in ["before it is lent", "while it is lent", "after it went back"] {
        match when {
            "while it is lent" => attach(c)?,
            "after it went back" => detach(c)?,
            _ => {}
        }
        let i = guest(c, "display.info", json!({}))?;
        let hz = i["hz"].as_f64().unwrap_or(0.0);
        if (i["w"].as_u64(), i["h"].as_u64()) != (Some(m.w as u64), Some(m.h as u64)) || (hz - m.hz).abs() > 1.5 {
            return Err(fail(format!("{when} the guest's screen is {}x{} at {hz:.1} Hz, the handle says {}x{} at {} Hz", i["w"], i["h"], m.w, m.h, m.hz),
                "mship-launch: the display= argument (linux.rs has refresh-rate=60 fixed), follow_display"));
        }
    }
    Ok(format!("{}x{} at {} Hz before, while and after", m.w, m.h, m.hz))
}

/// Every guest's kernel has them, whatever contexts its GPU offers: the console, a boot splash, programs without a GPU
/// driver. With virgl also a texture of the host's GL.
fn resource_2d(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let mut r = format!("the kernel's: {}", through(c, e, "dumb", Value::Null)?);
    if super::gpu::offered(c)?.contains(&"virgl".to_string()) {
        r += &format!("; the host's GL's: {}", through(c, e, "resource", Value::Null)?);
    }
    Ok(r)
}

fn native_strides(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let tight = caps(c)?.w * 4;
    // a tight row (the kernel's and SurfaceFlinger's choice), the Adreno's alignment, one more than needed
    let mut strides = vec![tight, tight.next_multiple_of(64), tight.next_multiple_of(256), tight.next_multiple_of(256) + 256];
    strides.dedup();
    let mut bad = vec![];
    for s in &strides {
        if let Err(o) = through(c, e, "native", json!({"stride": s})) {
            match o {
                Outcome::Fail { what, look_at } => bad.push((format!("stride {s}: {what}"), look_at)),
                o => return Err(o),
            }
        }
    }
    all(bad, format!("rows of {strides:?} bytes: every pixel right"))
}

/// The whole of a case with several parts: every failure named.
fn all(bad: Vec<(String, String)>, good: String) -> Verdict {
    match bad.first() {
        None => Ok(good),
        Some((_, at)) => Err(fail(bad.iter().map(|b| b.0.as_str()).collect::<Vec<_>>().join(" | "), at.clone())),
    }
}

fn native_same_fd(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    through(c, e, "native-same-fd", Value::Null)
}

fn cross_domain(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    through(c, e, "cross-domain", Value::Null)
}

fn guest_blob(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    through(c, e, "guest-blob", Value::Null)
}

fn gpu_drawn(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let stride = (caps(c)?.w * 4).next_multiple_of(256);
    through(c, e, "native-gpu", json!({"stride": stride}))
}

fn uneven_size(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let m = caps(c)?;
    // even (some display engines need it), a row of w * 4 bytes no multiple of 64
    let (w, h) = ((m.w - 6) & !1, (m.h - 6) & !1);
    let r = through(c, e, "native", json!({"w": w, "h": h}))?;
    Ok(format!("{w}x{h}: {r}"))
}

fn formats(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let i = guest(c, "display.info", json!({}))?;
    let list: Vec<String> = i["formats"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect();
    let (can, cannot): (Vec<_>, Vec<_>) = list.into_iter().partition(|f| <&[u8; 4]>::try_from(f.as_bytes()).is_ok_and(|b| pattern::bpp(pattern::fourcc(b)).is_some()));
    if can.is_empty() {
        return Err(fail(format!("the guest's screen takes none of the packed RGB formats, only {cannot:?}"), "the guest kernel's virtio-gpu plane"));
    }
    let mut bad = vec![];
    for f in &can {
        match through(c, e, "native", json!({"format": f})) {
            Err(Outcome::Fail { what, look_at }) => bad.push((format!("{f}: {what}"), look_at)),
            Err(o) => return Err(o),
            Ok(_) => {}
        }
    }
    all(bad, format!("{} right{}", can.join(", "), if cannot.is_empty() { String::new() } else { format!("; not tested: {}", cannot.join(", ")) }))
}

/// The same picture through two paths has one checksum at the display engine's output, another picture another: what is
/// read back from memory is what the engine really fetches.
fn same_crc(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    attach(c)?;
    let t = token();
    let mut sums = vec![];
    let types = super::gpu::offered(c)?;
    let has = |t: &str| types.iter().any(|x| x == t);
    let (a, b) = (if has("drm") { "native" } else { "dumb" }, if has("cross-domain") { "cross-domain" } else { "guest-blob" });
    for (path, t) in [(a, t), (b, t), (a, t + 1)] {
        let d = show(c, path, t, Value::Null)?;
        shown(c, e, &d, None).map_err(|o| named(o, path))?;
        match e.crc() {
            Ok(s) if s.is_empty() || s.iter().all(|v| *v == 0) => return Err(Outcome::NotHere { why: "the display engine's checksums are empty".into() }),
            Ok(s) => sums.push(s),
            Err(x) => return Err(Outcome::NotHere { why: format!("no checksums from this display engine: {x}") }),
        }
    }
    if sums[0] != sums[1] {
        return Err(fail(format!("one picture, two checksums at the display engine's output: {:x?} from a {a} buffer, {:x?} from a {b} one, though both are right in memory", sums[0], sums[1]),
            "the plane's stride, format and modifier in mship-presenter's kms.rs; CPU caches not flushed"));
    }
    if sums[0] == sums[2] {
        return Err(Outcome::NotHere { why: "the display engine's checksum doesn't change with the picture".into() });
    }
    Ok(format!("{:x?} for one picture through two paths, {:x?} for another", sums[0], sums[2]))
}

/// The rate of events at these times (s).
fn rate(t: &[f64]) -> f64 {
    match (t.first(), t.last()) {
        (Some(a), Some(b)) if b > a => (t.len() - 1) as f64 / (b - a),
        (Some(_), Some(_)) if t.len() > 1 => f64::INFINITY,
        _ => 0.0,
    }
}

/// more than this times the panel's rate: nothing paces the guest
const TOO_FAST: f64 = 1.03;

/// Guest flips against the panel's rate; `on_panel`: how often the panel's buffer changed.
fn paced(hz: f64, flips: &[f64], on_panel: Option<&[f64]>) -> Verdict {
    let g = rate(flips);
    if g > hz * TOO_FAST {
        return Err(fail(format!("the guest's frames complete at {g:.0} per second, the panel has {hz} Hz: nothing holds the guest back"),
            "mship-presenter's frame callbacks (main.rs), crosvm's flush, the guest kernel's fence on a flush (PixelOS: guest/drivers/virtio_gpu/0001; Linux guests: linux/patches/0002 of the Ubuntu VM)"));
    }
    if g < hz * 0.9 {
        return Err(fail(format!("the guest gets {g:.1} frames per second through, the panel has {hz} Hz"), "display.log's stats lines (MSHIP_VM_STATS), mship-presenter's zc.rs"));
    }
    let slow = flips.windows(2).filter(|w| w[1] - w[0] > 1.5 / hz).count();
    let Some(p) = on_panel else { return Ok(format!("{g:.1} frames per second, {slow} of {} late", flips.len())) };
    let p = rate(p);
    if p < hz * 0.9 {
        return Err(fail(format!("the guest showed {g:.1} frames per second, the panel only {p:.1}"), "mship-presenter drops frames: display.log's stats lines"));
    }
    Ok(format!("the guest showed {g:.1} frames per second, the panel {p:.1}, at {hz} Hz; {slow} of {} late", flips.len()))
}

/// [`paced`]; of frames that complete faster than the panel shows them also: does the guest's kernel wait for its
/// flushes at all? If not, the host has nothing to hold back (a stock kernel fences only dumb and imported guest blobs).
fn paced_guest(c: &mut dyn Ctx, hz: f64, flips: &[f64], on_panel: Option<&[f64]>) -> Verdict {
    paced(hz, flips, on_panel).map_err(|o| {
        if rate(flips) > hz * TOO_FAST && guest(c, "display.info", json!({})).is_ok_and(|i| i["flush_fence"] != true) {
            return named(o, "the guest's kernel doesn't fence its flushes (no virtio_gpu.flush_fence)");
        }
        o
    })
}

fn times(v: &Value) -> Vec<f64> {
    v["times"].as_array().into_iter().flatten().filter_map(|t| t.as_f64()).collect()
}

fn pacing(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let m = caps(c)?;
    let path = usual(c)?;
    attach(c)?;
    let d = show(c, path, token(), Value::Null)?;
    shown(c, e, &d, None).map_err(|o| named(o, path))?;
    let stop = AtomicBool::new(false);
    let (r, seen) = std::thread::scope(|s| {
        let watch = s.spawn(|| {
            let (t0, mut last, mut seen) = (Instant::now(), 0, vec![]);
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Some(s)) = e.scan()
                    && s.fb != last
                {
                    last = s.fb;
                    seen.push(t0.elapsed().as_secs_f64());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            seen
        });
        let r = guest(c, "display.flip", json!({"path": path, "token": token(), "n": m.hz as u64 * 2}));
        stop.store(true, Ordering::Relaxed);
        (r, watch.join().unwrap_or_default())
    });
    let r = r?;
    let t = times(&r);
    // the first two changes are the case's own pictures
    let v = paced_guest(c, m.hz, &t, Some(seen.get(2..).unwrap_or(&[])))?;
    let last = Drawn { token: r["last"].as_u64().unwrap_or(0), ..d };
    shown(c, e, &last, None)?;
    Ok(format!("{v}; the last one stayed on the panel"))
}

// ------------------------------------------------------------------ lifecycle

fn newest_on_attach(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let m = caps(c)?;
    let t = token();
    show(c, "native", t, Value::Null)?;
    let d = show(c, "native", t + 1, Value::Null)?;
    let stop = AtomicBool::new(false);
    type First = Option<(Instant, Result<String, String>)>;
    let (lent, first): (Result<Instant, Outcome>, First) = std::thread::scope(|s| {
        let watch = s.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Some(s)) = e.scan()
                    && s.by == PRESENTER
                {
                    let at = Instant::now();
                    return Some((at, e.pixels(&s).and_then(|p| compare(&s, &p, &d, Some(t)))));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            None
        });
        let lent = attach(c).map(|_| Instant::now());
        let end = Instant::now() + Duration::from_secs(2);
        while lent.is_ok() && !watch.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Relaxed);
        (lent, watch.join().unwrap_or(None))
    });
    let lent = lent?;
    let Some((at, picture)) = first else {
        // the same question with the full diagnosis
        return shown(c, e, &d, Some(t)).and(Err(fail("the VM's picture came more than 2 s after the display was lent", "mship-presenter's lease handling (display.log)")));
    };
    picture.map_err(|x| fail(format!("the first picture after attach: {x}"), "mship-presenter main.rs: `early` (the newest frame from before the lease)"))?;
    let (took, limit) = (at.saturating_duration_since(lent), Duration::from_secs_f64(1.0 / m.hz) + HANDSHAKE);
    if took > limit {
        return Err(fail(format!("the guest's newest frame was on the panel {} ms after the handle said lent (at most {} ms: one refresh and the lease's handshake)", took.as_millis(), limit.as_millis()),
            "display.log: the time from `requesting lease` to `lease granted`"));
    }
    Ok(format!("the newest of two frames drawn before was the first on the panel, {} ms after the handle said lent", took.as_millis()))
}

const HOST_AGAIN: &str = "journalctl -u mship-screen -u mship-home; mship-presenter's release (display.log `lease finished`); mothershipd/src/handover.rs";

/// The presenter's picture is gone from the panel, and the home screen's is there.
fn host_again(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let mut by = String::new();
    for _ in 0..10 {
        match e.scan() {
            Ok(Some(s)) if s.by != PRESENTER && s.by != OWNER => return c.host_default(GROUP).map(|t| format!("{} drives the panel again; {t}", s.by)).map_err(|x| fail(x, HOST_AGAIN)),
            Ok(Some(s)) => by = format!("the panel still scans out {}'s picture", s.by),
            Ok(None) => by = "the panel is off".into(),
            Err(x) => by = x,
        }
        e.sleep(Duration::from_millis(50));
    }
    Err(fail(format!("half a second after the display went back to the host {by}"), HOST_AGAIN))
}

fn back_to_host(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    let t = token();
    attach(c)?;
    let d = show(c, "native", t, Value::Null)?;
    shown(c, e, &d, None)?;
    detach(c)?;
    let host = host_again(c, e)?;
    // the guest isn't told, and goes on
    let d = show(c, "native", t + 1, Value::Null)?;
    if let Ok(Some(s)) = e.scan()
        && s.by == PRESENTER
    {
        return Err(fail("a frame the guest drew after the display went back is on the panel", "mship-presenter: frames without a lease"));
    }
    attach(c)?;
    shown(c, e, &d, Some(t)).map_err(|o| named(o, "lent again"))?;
    Ok(format!("{host}; lent again it showed the frame drawn meanwhile"))
}

fn paced_while_away(c: &mut dyn Ctx, _: &mut dyn Eye) -> Verdict {
    let m = caps(c)?;
    let path = usual(c)?;
    let r = guest(c, "display.flip", json!({"path": path, "token": token(), "n": m.hz as u64}))?;
    paced_guest(c, m.hz, &times(&r), None).map(|t| format!("while the host has the display: {t}"))
}

/// mothershipd's unit ends its VMs with it (they are its children, in its cgroup), so the VM isn't expected to live: the
/// phone's own screen must be back, nothing may still be lent to a VM that is gone, and the VM starts and shows again.
fn daemon_restart(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    attach(c)?;
    let path = usual(c)?;
    let d = show(c, path, token(), Value::Null)?;
    shown(c, e, &d, None)?;
    e.restart_mothershipd().map_err(|x| fail(x, "journalctl -u mothershipd"))?;
    // the home screen comes back once mship-screen notices that the lease's holder is gone
    let mut host = host_again(c, e);
    for _ in 0..10 {
        if host.is_ok() {
            break;
        }
        e.sleep(Duration::from_millis(500));
        host = host_again(c, e);
    }
    let host = host.map_err(|o| named(o, "after mothershipd's restart"))?;
    let who = c.holder(GROUP).map_err(|x| fail(x, "journalctl -u mothershipd"))?;
    if who != "host" {
        return Err(fail(format!("the VM ended with mothershipd, and the restarted mothershipd says {who} holds the display"), "mothershipd/src/handover.rs: what it recovers"));
    }
    c.start_vm().map_err(|x| fail(format!("the VM doesn't start after mothershipd's restart: {x}"), "journalctl -u mothershipd; the VM's qemu.log and launch.log"))?;
    attach(c)?;
    let t = token();
    let d = show(c, path, t, Value::Null)?;
    shown(c, e, &d, None).map_err(|o| named(o, "started again after mothershipd's restart"))?;
    detach(c)?;
    Ok(format!("the VM ended with mothershipd and {host}; started again it was on the panel"))
}

fn vm_killed(c: &mut dyn Ctx, e: &mut dyn Eye) -> Verdict {
    attach(c)?;
    let d = show(c, "native", token(), Value::Null)?;
    shown(c, e, &d, None)?;
    c.kill_vm().map_err(|x| fail(x, "mothershipd's view of the VM"))?;
    host_again(c, e).map(|h| format!("the VM died and {h}"))
}

fn external(c: &mut dyn Ctx) -> Outcome {
    let Some(h) = c.handles("display").into_iter().find(|h| h["group"] == "display-ext") else {
        return Outcome::NotHere { why: "no external display handle".into() };
    };
    let outputs: Vec<String> = std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().filter_map(|e| Some(e.file_name().to_str()?.split_once('-')?.1.to_string())).collect();
    if !outputs.iter().any(|o| o.starts_with("DP-") || o.starts_with("HDMI-")) {
        return Outcome::NotHere { why: format!("{} is published, and this phone's display engine has no external connector", h["id"]) };
    }
    let Some(o) = mship_core::device::external_output() else {
        return Outcome::Manual { todo: "Connect a monitor to the USB-C port and run it again.".into() };
    };
    let mut e = match Panel::open(&o) {
        Ok(e) => e,
        Err(x) => return fail(x, "/sys/class/drm"),
    };
    done((|| {
        c.attach("display-ext").map_err(|x| fail(format!("lending the external display: {x}"), "journalctl -u mothershipd"))?;
        let d = show(c, "native", token(), Value::Null)?;
        let r = shown(c, &mut e, &d, None).map_err(|x| named(x, &o))?;
        c.detach("display-ext").map_err(|x| fail(format!("taking the external display back: {x}"), "journalctl -u mothershipd"))?;
        Ok(format!("{o}: {r}"))
    })())
}

#[cfg(test)]
pub mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::TestVm;

    /// What goes wrong on the fake phone.
    #[derive(Debug, Clone, Copy, PartialEq, Default)]
    pub enum Fault {
        #[default]
        None,
        /// lent, and the home screen keeps the panel (2026-12: no display_mode)
        NoLease,
        /// the host reads rows of another length
        Skew,
        Dark,
        Swapped,
        /// frames after the first stay out
        Stale,
        /// the VM's picture stays when the display goes back
        Stuck,
        /// the home screen doesn't draw when the display goes back: mship-screen's black stays
        NoHome,
        /// a power OFF is not followed
        NeverOff,
        /// an OFF from before attach is forgotten
        OffForgotten,
        /// the guest's brightness goes nowhere
        FixedLight,
        /// the display's state stays "working"
        StateLies,
        /// the checksum differs though the memory is right
        BadFetch,
        CapsLie,
        /// the test VM package sets display_mode
        DisplayMode,
        /// the guest's kernel doesn't fence its flushes
        Unfenced,
    }

    #[derive(Default)]
    pub struct World {
        pub fault: Fault,
        pub lent: bool,
        pub guest_off: bool,
        pub light: Option<u32>,
        pub pictures: Vec<Drawn>,
        pub format: String,
        pub killed: bool,
        /// answers to the gpu cases' guest commands (a string: an error)
        pub gpu: std::collections::BTreeMap<String, Value>,
        pub dir: Dir,
    }

    /// The fake VM's directory.
    #[derive(Default)]
    pub struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub const W: u32 = 216;
    pub const H: u32 = 432;

    #[derive(Clone)]
    pub struct Fake(pub Arc<Mutex<World>>);

    impl Fake {
        pub fn new(fault: Fault) -> Fake {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("mship-ht-display-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            let mut conf = json!({"cid": 77, "slots": {"power": {"contract": "mship.display-power"}, "gpu": {"contract": "mship.gpu", "params": {"context_types": ["drm", "cross-domain"]}}}});
            if fault == Fault::DisplayMode {
                conf["display_mode"] = json!("lease");
            }
            std::fs::write(dir.join("vm.json"), conf.to_string()).unwrap();
            Fake(Arc::new(Mutex::new(World { fault, dir: Dir(dir), ..Default::default() })))
        }
        pub fn run(&self, f: fn(&mut dyn Ctx, &mut dyn Eye) -> Verdict) -> Outcome {
            done(f(&mut self.clone(), &mut self.clone()))
        }
    }

    impl World {
        fn vm_on_panel(&self) -> bool {
            (self.lent || (self.fault == Fault::Stuck && !self.pictures.is_empty())) && self.fault != Fault::NoLease
        }
        fn off(&self) -> bool {
            self.lent && self.guest_off && self.fault != Fault::NeverOff
        }
        fn picture(&self) -> Option<&Drawn> {
            if self.fault == Fault::Stale { self.pictures.first() } else { self.pictures.last() }
        }
    }

    impl Ctx for Fake {
        fn handles(&self, class: &str) -> Vec<Value> {
            let w = if self.0.lock().unwrap().fault == Fault::CapsLie { W + 8 } else { W };
            match class {
                "display" => vec![json!({"id": "display:panel0", "group": "display", "caps": {"width": w, "height": H, "refresh_hz": 60, "dpi": 400}})],
                "display-power" => vec![json!({"id": "display-power:panel0", "group": "display"})],
                "gpu" => vec![json!({"id": "gpu:0", "caps": {"context_types": ["drm", "cross-domain", "virgl"]}})],
                _ => vec![],
            }
        }
        fn guest(&mut self, command: &str, a: Value) -> Result<Value, String> {
            let mut w = self.0.lock().unwrap();
            match command {
                "display.info" => Ok(json!({"w": W, "h": H, "hz": 60.0, "formats": ["XR24", "NV12"], "flush_fence": w.fault != Fault::Unfenced})),
                "display.show" => {
                    let (pw, ph) = (a["w"].as_u64().unwrap_or(W as u64) as u32, a["h"].as_u64().unwrap_or(H as u64) as u32);
                    let d = Drawn { w: pw, h: ph, stride: a["stride"].as_u64().unwrap_or(pw as u64 * 4) as u32, token: a["token"].as_u64().unwrap() };
                    w.pictures.push(d);
                    Ok(json!({"w": pw, "h": ph, "stride": d.stride}))
                }
                "display-power.mode" => {
                    if w.lent || w.fault != Fault::OffForgotten {
                        w.guest_off = a["mode"] == "OFF";
                    }
                    Ok(json!({}))
                }
                "display-power.light" => {
                    if a["level"] != 0 && w.fault != Fault::FixedLight {
                        w.light = Some(a["level"].as_u64().unwrap() as u32);
                    }
                    Ok(json!({"connected": 1}))
                }
                c => match w.gpu.get(&format!("{c} {a}")).or(w.gpu.get(c)) {
                    Some(Value::String(e)) => Err(e.clone()),
                    Some(v) => Ok(v.clone()),
                    None if c == "gpu.offered" => Ok(json!({"capsets": [5, 6]})),
                    None => Err(format!("{c}: not in the fake")),
                },
            }
        }
        fn attach(&mut self, _: &str) -> Result<(), String> {
            self.0.lock().unwrap().lent = true;
            Ok(())
        }
        fn detach(&mut self, _: &str) -> Result<(), String> {
            self.0.lock().unwrap().lent = false;
            Ok(())
        }
        fn vm(&self) -> TestVm {
            TestVm { dir: self.0.lock().unwrap().dir.0.clone(), ..Default::default() }
        }
        fn holder(&mut self, _: &str) -> Result<String, String> {
            Ok(if self.0.lock().unwrap().lent { "handle-test" } else { "host" }.into())
        }
        fn state(&mut self, _: &str) -> Result<mship_core::handle::Report, String> {
            let w = self.0.lock().unwrap();
            let off = w.off() && w.fault != Fault::StateLies;
            Ok(mship_core::handle::Report::new(mship_core::handle::Progress::Working, if off { "the VM's screen is off" } else { "" }))
        }
        fn host_default(&mut self, _: &str) -> Result<String, String> {
            Ok("the host has it".into())
        }
        fn kill_vm(&mut self) -> Result<(), String> {
            let mut w = self.0.lock().unwrap();
            (w.lent, w.killed) = (false, true);
            Ok(())
        }
        fn start_vm(&mut self) -> Result<(), String> {
            self.0.lock().unwrap().killed = false;
            Ok(())
        }
    }

    impl Eye for Fake {
        fn scan(&mut self) -> Result<Option<Scan>, String> {
            let w = self.0.lock().unwrap();
            if w.off() {
                return Ok(None);
            }
            let mut s = eye::tests::scan(W, H, W * 4);
            match w.picture() {
                Some(d) if w.vm_on_panel() => {
                    (s.w, s.h, s.stride, s.fb) = (d.w, d.h, if w.fault == Fault::Skew { d.stride + 64 } else { d.stride }, 100 + w.pictures.len() as u32);
                    s.src = [0, 0, d.w, d.h];
                    s.dst = [(W - d.w) / 2, (H - d.h) / 2, d.w, d.h];
                }
                _ => s.by = if w.fault == Fault::NoHome && !w.pictures.is_empty() { OWNER } else { "mship-home" }.into(),
            }
            Ok(Some(s))
        }
        fn native_mode(&mut self) -> Result<(u32, u32, f64), String> {
            Ok((W, H, 60.03))
        }
        fn pixels(&mut self, s: &Scan) -> Result<Vec<u8>, String> {
            let w = self.0.lock().unwrap();
            let d = w.picture().unwrap();
            let mut v = vec![0; (s.stride.max(d.stride) * d.h) as usize];
            match w.fault {
                Fault::Dark => {}
                Fault::Swapped => pattern::draw(&mut v, d.w, d.h, d.stride as usize, pattern::fourcc(b"XB24"), d.token),
                _ => pattern::draw(&mut v, d.w, d.h, d.stride as usize, s.format, d.token),
            }
            Ok(v)
        }
        fn crc(&mut self) -> Result<Vec<u32>, String> {
            let w = self.0.lock().unwrap();
            Ok(vec![w.picture().unwrap().token as u32 | 1 << 31, if w.fault == Fault::BadFetch { w.pictures.len() as u32 } else { 1 }])
        }
        fn backlight(&mut self) -> Option<(u32, u32)> {
            let w = self.0.lock().unwrap();
            Some((if w.off() { 0 } else { w.light.filter(|_| w.lent).map_or(300, |l| l * 1023 / 65535) }, 1023))
        }
        fn restart_mothershipd(&mut self) -> Result<(), String> {
            self.kill_vm()
        }
        fn sleep(&mut self, _: Duration) {}
    }

    pub fn failed(o: &Outcome, word: &str) -> bool {
        matches!(o, Outcome::Fail { what, .. } if what.contains(word))
    }

    type Test = fn(&mut dyn Ctx, &mut dyn Eye) -> Verdict;

    #[test]
    fn a_good_phone_passes() {
        let all: [(&str, Test); 16] = [
            ("caps", caps_match_panel), ("lent now", lent_now), ("shown", lent_means_shown), ("mode", mode_stays), ("strides", native_strides), ("same fd", native_same_fd),
            ("cross-domain", cross_domain), ("guest blob", guest_blob), ("gpu", gpu_drawn), ("uneven", uneven_size), ("formats", formats), ("crc", same_crc),
            ("2d", resource_2d), ("newest", newest_on_attach), ("back", back_to_host), ("killed", vm_killed),
        ];
        for (n, f) in all {
            let o = Fake::new(Fault::None).run(f);
            assert!(matches!(o, Outcome::Pass { .. }), "{n}: {o:?}");
        }
        assert!(matches!(Fake::new(Fault::None).run(daemon_restart), Outcome::Pass { .. }));
    }

    #[test]
    fn each_fault_is_seen() {
        let all: [(Fault, Test, &str); 18] = [
            (Fault::NoLease, lent_means_shown, "no lease"),
            (Fault::NoLease, newest_on_attach, "no lease"),
            (Fault::DisplayMode, lent_means_shown, "sets display_mode"),
            (Fault::Skew, native_strides, "skewed"),
            (Fault::Skew, uneven_size, "skewed"),
            (Fault::Dark, lent_means_shown, "one colour (#000000)"),
            (Fault::Dark, guest_blob, "one colour"),
            (Fault::Swapped, formats, "red and blue are swapped"),
            (Fault::Swapped, cross_domain, "swapped"),
            (Fault::Stale, newest_on_attach, "from before"),
            (Fault::Stuck, daemon_restart, "still scans out"),
            (Fault::Stuck, back_to_host, "still scans out"),
            (Fault::Stuck, vm_killed, "still scans out"),
            (Fault::NoHome, back_to_host, "mship-screen's picture"),
            (Fault::NoHome, vm_killed, "mship-screen's picture"),
            (Fault::BadFetch, same_crc, "two checksums"),
            (Fault::CapsLie, caps_match_panel, "the handle says 224x432"),
            (Fault::CapsLie, mode_stays, "before it is lent"),
        ];
        for (fault, f, word) in all {
            let o = Fake::new(fault).run(f);
            assert!(failed(&o, word), "{fault:?} wants {word}: {o:?}");
        }
        // a VM that holds the display and isn't on it, whichever it is
        let f = Fake::new(Fault::NoLease);
        f.0.lock().unwrap().lent = true;
        assert!(failed(&f.run(lent_now), "mship-home"));
    }

    #[test]
    fn pacing_verdicts() {
        let t = |hz: f64| (0..120).map(|i| i as f64 / hz).collect::<Vec<_>>();
        assert!(paced(60.0, &t(60.0), Some(&t(59.8))).is_ok());
        assert!(failed(&done(paced(60.0, &t(900.0), None)), "nothing holds the guest back"));
        assert!(failed(&done(paced(60.0, &[1.0; 20], None)), "nothing holds the guest back"));
        assert!(failed(&done(paced(90.0, &t(60.0), None)), "the panel has 90 Hz"));
        assert!(failed(&done(paced(60.0, &t(60.0), Some(&t(30.0)))), "the panel only 30"));
        assert!(paced(60.0, &[], None).is_err());
    }

    #[test]
    fn pacing_names_a_guest_that_does_not_wait() {
        let run = |fault, hz: f64| {
            let f = Fake::new(fault);
            f.0.lock().unwrap().gpu.insert("display.flip".into(), json!({"times": (0..60).map(|i| i as f64 / hz).collect::<Vec<_>>(), "last": 1}));
            f.run(paced_while_away)
        };
        assert!(matches!(run(Fault::None, 60.0), Outcome::Pass { .. }));
        assert!(matches!(run(Fault::Unfenced, 60.0), Outcome::Pass { .. }), "a guest with a timer of its own is paced, too");
        assert!(failed(&run(Fault::Unfenced, 15000.0), "kernel doesn't fence"));
        let o = run(Fault::None, 15000.0);
        assert!(failed(&o, "nothing holds the guest back") && !failed(&o, "kernel"), "{o:?}");
        assert!(!failed(&run(Fault::Unfenced, 30.0), "kernel"));
    }
}
