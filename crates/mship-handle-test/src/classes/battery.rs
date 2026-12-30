//! mship.battery: docs/contracts/mship.battery-1.md
//!
//! The guest's power_supply values against the line mship-battery sent, that line against the phone's own sysfs. A change
//! is made without touching the charger: the service reads a copy of the gauge's uevent file with another level and
//! temperature for a second (a bind mount, undone also when this process dies). "bridge": the service alone, on a made-up
//! battery in a mount namespace of its own.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::touch::rig::fail;
use crate::{Case, Ctx, Level, Outcome};

const SERVICE: &str = "crates/mship-devices/src/bin/battery.rs";
const SOCK: &str = "/run/mothership/battery.sock";
const PSY: &str = "/sys/class/power_supply";

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("caps", "a VM's settings can't say what battery the phone has", Host, caps),
        c("service", "VMs are told a wrong battery level", Host, service),
        c("bridge-changes", "plugging in or an empty battery reaches the VM late or never", Host, changes),
        c("values", "the VM shows another battery level than the phone", Data, values),
        c("change", "the VM's battery level stands still", Data, |x| change(x, false)),
        c("restart", "the VM's battery level stands still after the service restarted", Lifecycle, |x| change(x, true)),
    ]
}

type Map = BTreeMap<String, String>;

fn here(ctx: &dyn Ctx) -> Result<Value, Outcome> {
    ctx.handles("battery").into_iter().next().ok_or(Outcome::NotHere { why: "no battery handle (mship-battery isn't running)".into() })
}

// ---------------------------------------------------------------- reading both sides

/// "KEY=value" words (the service's line) or lines (sysfs uevent).
fn pairs(s: &str, sep: char) -> Map {
    s.split(sep).filter_map(|w| w.trim().split_once('=')).map(|(k, v)| (k.trim_start_matches("POWER_SUPPLY_").to_lowercase(), v.to_string())).collect()
}

/// A new reader's first line: the last one the service sent to everyone.
fn line(sock: &str) -> Result<Map, String> {
    let s = UnixStream::connect(sock).map_err(|e| format!("{sock}: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
    let mut l = String::new();
    BufReader::new(s).read_line(&mut l).map_err(|e| format!("{sock}: no line for a new reader: {e}"))?;
    Ok(pairs(&l, ' '))
}

/// The phone's gauge: its directory and values; and is a charger there.
fn sysfs() -> Result<(PathBuf, Map, bool), String> {
    let mut all: Vec<(PathBuf, Map)> = std::fs::read_dir(PSY).map_err(|e| format!("{PSY}: {e}"))?.flatten()
        .map(|e| (e.path(), pairs(&std::fs::read_to_string(e.path().join("uevent")).unwrap_or_default(), '\n'))).collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let ac = all.iter().any(|(_, m)| m.get("type").is_some_and(|t| t != "Battery") && m.get("online").is_some_and(|o| o == "1"));
    let (p, m) = all.into_iter().find(|(_, m)| m.get("type").is_some_and(|t| t == "Battery") && m.get("scope").is_none_or(|s| s != "Device")).ok_or("no battery in sysfs")?;
    Ok((p, m, ac))
}

fn num(m: &Map, k: &str) -> Option<i64> {
    m.get(k)?.trim().parse().ok()
}

/// "Not charging" and "not-charging" are the same.
fn word(s: &str) -> String {
    s.trim().to_lowercase().replace(' ', "-")
}

// ---------------------------------------------------------------- judging

fn judge_caps(c: &Value) -> Result<String, String> {
    let missing: Vec<&str> = ["present", "technology", "charge_full_design_uah", "model"].into_iter().filter(|k| c[*k].is_null()).collect();
    if missing.is_empty() { Ok(c.to_string()) } else { Err(format!("the handle's caps lack {} (it has {c})", missing.join(", "))) }
}

/// The service's line against sysfs read right after it. Voltage, current and charge may be a minute old.
fn judge_line(l: &Map, s: &Map, ac: bool) -> Result<String, String> {
    let have = |k: &str| num(l, k).ok_or(format!("the line has no {k}: {l:?}"));
    let near = |what: &str, got: i64, want: Option<i64>, by: i64| match want {
        Some(w) if (w - got).abs() > by => Err(format!("{what}: sysfs has {w}, the service sent {got}")),
        _ => Ok(()),
    };
    if have("ac")? != ac as i64 {
        return Err(format!("ac: a charger is {}, the service sent ac={}", if ac { "online" } else { "not online" }, have("ac")?));
    }
    if have("present")? != num(s, "present").unwrap_or(1) {
        return Err(format!("present: sysfs {:?}, the service sent {:?}", s.get("present"), l.get("present")));
    }
    near("capacity", have("percent")?, num(s, "capacity"), 1)?;
    near("temp (0.1 °C)", have("temp")?, num(s, "temp"), 15)?;
    near("voltage_now (µV)", have("voltage")?, num(s, "voltage_now"), 400_000)?;
    let (got, want) = (l.get("status").cloned().unwrap_or_default(), word(s.get("status").map_or("", |s| s)));
    if got != want {
        return Err(format!("status: sysfs {want}, the service sent {got}"));
    }
    // the units a guest relies on
    let unit = |k: &str, range: std::ops::RangeInclusive<i64>, unit: &str| {
        let v = have(k)?;
        range.contains(&v).then_some(v).ok_or(format!("{k}={v} is no phone battery's value in {unit}"))
    };
    let volts = unit("voltage", 2_500_000..=10_000_000, "µV")?;
    let full = unit("charge_full", 500_000..=30_000_000, "µAh")?;
    unit("charge_counter", 0..=full * 11 / 10, "µAh")?;
    let current = unit("current", -20_000_000..=20_000_000, "µA")?;
    if got == "discharging" && current > 20_000 {
        return Err(format!("discharging with current={current} µA: positive must mean into the battery"));
    }
    Ok(format!("{}% {got}, {volts} µV, {current} µA, {} × 0.1 °C, ac={}", have("percent")?, have("temp")?, ac as u8))
}

const SAME: &[(&str, &str)] = &[
    ("ac", "ac_online"), ("present", "present"), ("status", "status"), ("percent", "capacity"), ("health", "health"), ("voltage", "voltage_now"),
    ("current", "current_now"), ("charge_counter", "charge_counter"), ("charge_full", "charge_full"), ("temp", "temp"),
];

/// Every value in the guest is the one the service sent.
fn judge_guest(l: &Map, g: &Value) -> Result<(), String> {
    let wrong: Vec<String> = SAME.iter().filter_map(|(k, p)| {
        let (want, got) = (l.get(*k)?, g[*p].as_str().unwrap_or("missing"));
        (word(got) != *want).then(|| format!("{p}: the host sent {want}, the guest has {got}"))
    }).collect();
    if wrong.is_empty() { Ok(()) } else { Err(wrong.join("; ")) }
}

// ---------------------------------------------------------------- the phone's service

fn caps(ctx: &mut dyn Ctx) -> Outcome {
    let h = match here(ctx) {
        Ok(h) => h,
        Err(o) => return o,
    };
    match judge_caps(&h["caps"]) {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => fail(e, "battery.rs publish_handles: no caps are published"),
    }
}

fn service(ctx: &mut dyn Ctx) -> Outcome {
    if let Err(o) = here(ctx) {
        return o;
    }
    match line(SOCK).and_then(|l| sysfs().and_then(|(_, s, ac)| judge_line(&l, &s, ac))) {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => fail(e, SERVICE),
    }
}

fn values(ctx: &mut dyn Ctx) -> Outcome {
    if let Err(o) = here(ctx) {
        return o;
    }
    let mut last = String::new();
    for _ in 0..4 {
        let r = line(SOCK).and_then(|a| {
            let g = ctx.guest("battery.read", json!({}))?;
            Ok((judge_guest(&a, &g), a.clone(), line(SOCK)? == a))
        });
        match r {
            Err(e) => return fail(e, "crosvm --battery type=goldfish; the guest's goldfish_battery driver; MSHIP_BATTERY_SOCK"),
            Ok((Ok(()), a, _)) => return Outcome::Pass { evidence: format!("all {} values equal: {}% {} {} µV", SAME.len(), a["percent"], a["status"], a["voltage"]) },
            // a line came in between, or is still on its way
            Ok((Err(e), ..)) => last = e,
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    fail(last, "host/gpu/patches/crosvm/0003-mship-battery.patch (power_monitor/src/mship.rs, devices/src/bat.rs)")
}

/// Tell the service to look again: any uevent does (nothing listens to /dev/null's).
fn nudge() {
    let _ = std::fs::write("/sys/devices/virtual/mem/null/uevent", "change");
}

/// `c` runs in the mount namespace of process `pid`.
fn in_mounts_of(mut c: Command, pid: u32) -> Result<Command, String> {
    let ns = format!("/proc/{pid}/ns/mnt");
    let ns = std::fs::File::open(&ns).map_err(|e| format!("{ns}: {e}"))?;
    unsafe {
        c.pre_exec(move || if libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNS) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) });
    }
    Ok(c)
}

/// Another file in place of `target` as process `pid` sees it, until dropped or this process ends (its end closes the
/// pipe).
struct Instead(Child);

impl Instead {
    fn new(pid: u32, target: &Path, file: &Path) -> Result<Self, String> {
        let script = r#"mount --bind "$1" "$2" || exit 1; echo ok; read x; umount "$2""#;
        let mut c = Command::new("sh");
        c.args(["-c", script, "sh"]).arg(file).arg(target).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut c = in_mounts_of(c, pid)?.spawn().map_err(|e| format!("sh in the service's mounts: {e}"))?;
        let mut b = [0u8; 2];
        let ok = c.stdout.as_mut().is_some_and(|o| o.read_exact(&mut b).is_ok());
        if ok { Ok(Self(c)) } else { Err(format!("could not mount over {}", target.display())) }
    }
}

impl Drop for Instead {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

fn service_pid() -> Option<u32> {
    let o = Command::new("systemctl").args(["show", "-P", "MainPID", "mship-battery"]).output().ok()?;
    String::from_utf8_lossy(&o.stdout).trim().parse().ok().filter(|p| *p > 0)
}

/// Another level and a temperature 2 °C up, in the gauge's own format.
fn altered(uevent: &str) -> (String, i64, Option<i64>) {
    let m = pairs(uevent, '\n');
    let cap = num(&m, "capacity").unwrap_or(50);
    let cap = if cap > 50 { cap - 1 } else { cap + 1 };
    let temp = num(&m, "temp").map(|t| t + 20);
    let out = uevent.lines().map(|l| match l.split_once('=') {
        Some((k @ "POWER_SUPPLY_CAPACITY", _)) => format!("{k}={cap}\n"),
        Some((k @ "POWER_SUPPLY_TEMP", _)) => format!("{k}={}\n", temp.unwrap_or(0)),
        _ => format!("{l}\n"),
    }).collect();
    (out, cap, temp)
}

fn change(ctx: &mut dyn Ctx, restart: bool) -> Outcome {
    if let Err(o) = here(ctx) {
        return o;
    }
    changed(ctx, restart).unwrap_or_else(|e| fail(e, "mship-battery (journalctl -u mship-battery); crosvm's reader, 0003-mship-battery.patch"))
}

fn changed(ctx: &mut dyn Ctx, restart: bool) -> Result<Outcome, String> {
    let before = ctx.guest("battery.read", json!({}))?;
    if restart {
        let ok = Command::new("systemctl").args(["restart", "mship-battery"]).status().is_ok_and(|s| s.success());
        if !ok {
            return Err("systemctl restart mship-battery failed".into());
        }
        let now = ctx.guest("battery.read", json!({}))?;
        if now["status"] != before["status"] || now["capacity"].as_str().unwrap_or("0") == "0" {
            return Ok(fail(format!("while the service restarted: expected the last values ({} {}), the guest has {} {}", before["capacity"], before["status"], now["capacity"], now["status"]),
                           "0003-mship-battery.patch: the reader thread"));
        }
        std::thread::sleep(Duration::from_millis(2500)); // crosvm connects again every 2 s
    }
    let pid = service_pid().ok_or("mship-battery.service has no process")?;
    let (gauge, ..) = sysfs()?;
    let target = gauge.join("uevent");
    let real = std::fs::read_to_string(&target).map_err(|e| e.to_string())?;
    let (text, cap, temp) = altered(&real);
    let file = PathBuf::from(format!("/run/mship-handle-test-uevent-{}", std::process::id()));
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    ctx.guest("battery.watch", json!({}))?;
    let held = Instead::new(pid, &target, &file);
    let _ = std::fs::remove_file(&file); // the mount keeps it
    let held = held?;
    let t = Instant::now();
    nudge();
    let got = ctx.guest("battery.wait", json!({"prop": "capacity", "value": cap.to_string(), "ms": 3000}))?;
    let took = t.elapsed();
    drop(held);
    nudge();
    // the real values go on changing: the guest has to have what the service says now, and that not the made-up level
    let t = Instant::now();
    let after = loop {
        let now = line(SOCK)?;
        let of = |k: &str| now.get(k).cloned().unwrap_or_default();
        let mut r = ctx.guest("battery.wait", json!({"prop": "temp", "value": of("temp"), "ms": 300}))?;
        let back = r["reached"] == true && !of("percent").is_empty() && of("percent") != cap.to_string();
        r["reached"] = json!(back);
        if back || t.elapsed() > Duration::from_secs(5) {
            break r;
        }
    };
    if got["reached"] != true {
        return Ok(fail(format!("the host's level became {cap}%: 3 s later the guest has {}%", got["now"]), SERVICE));
    }
    if let Some(t) = temp.filter(|t| got["temp"] != t.to_string()) {
        return Ok(fail(format!("temperature: the host has {t} × 0.1 °C, the guest {}", got["temp"]), "crosvm devices/src/bat.rs set_temperature"));
    }
    if got["uevent"] != true {
        return Ok(fail("the guest's value changed but no power_supply uevent came: its system isn't told", "goldfish battery interrupt (devices/src/bat.rs)"));
    }
    if after["reached"] != true {
        return Ok(fail(format!("back to the real values: the guest still has {}", after["now"]), SERVICE));
    }
    Ok(Outcome::Pass { evidence: format!("{}{cap}% and {temp:?} × 0.1 °C arrived {:.1} s after the change, with a uevent, and the real values again", if restart { "after a restart: " } else { "" }, took.as_secs_f32()) })
}

// ---------------------------------------------------------------- the service on a made-up battery

struct Lab {
    dir: PathBuf,
    child: Option<Child>,
    sock: String,
    text: BTreeMap<&'static str, String>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Lab {
    fn new() -> Result<Self, String> {
        let bin = std::env::var("MSHIP_BATTERY").unwrap_or_else(|_| "/usr/local/sbin/mship-battery".into());
        let dir = PathBuf::from(format!("/run/mship-handle-test-psy-{}", std::process::id()));
        let io = |e: std::io::Error| format!("{}: {e}", dir.display());
        for d in ["battery", "usb"] {
            std::fs::create_dir_all(dir.join(d)).map_err(io)?;
        }
        std::fs::create_dir_all("/run/mothership").map_err(io)?;
        let text = BTreeMap::from([
            ("type", "Battery".to_string()), ("status", "Discharging".into()), ("present", "1".into()), ("capacity", "55".into()), ("health", "Good".into()),
            ("voltage_now", "3800000".into()), ("current_now", "-300000".into()), ("charge_counter", "1870000".into()), ("charge_full", "3400000".into()), ("temp", "300".into()),
        ]);
        let mut lab = Self { child: None, sock: String::new(), dir: dir.clone(), text };
        lab.write("usb", "POWER_SUPPLY_TYPE=USB\nPOWER_SUPPLY_ONLINE=0\n")?;
        lab.set(&[])?;
        let c = |s: &str| std::ffi::CString::new(s).unwrap();
        let (from, psy, run, tmpfs, root) = (c(&dir.to_string_lossy()), c(PSY), c("/run/mothership"), c("tmpfs"), c("/"));
        let mut cmd = Command::new(&bin);
        cmd.stdout(Stdio::null());
        // its own mounts: the made-up battery for /sys/class/power_supply, an empty /run/mothership (its socket and its
        // handle file stay in there)
        unsafe {
            cmd.pre_exec(move || {
                let no = std::ptr::null();
                let ok = libc::unshare(libc::CLONE_NEWNS) == 0
                    && libc::mount(no, root.as_ptr(), no, libc::MS_REC | libc::MS_PRIVATE, no.cast()) == 0
                    && libc::mount(from.as_ptr(), psy.as_ptr(), no, libc::MS_BIND, no.cast()) == 0
                    && libc::mount(tmpfs.as_ptr(), run.as_ptr(), tmpfs.as_ptr(), 0, no.cast()) == 0;
                if ok { Ok(()) } else { Err(std::io::Error::last_os_error()) }
            });
        }
        let child = cmd.spawn().map_err(|e| format!("{bin} in a mount namespace of its own: {e}"))?;
        lab.sock = format!("/proc/{}/root{SOCK}", child.id());
        lab.child = Some(child);
        Ok(lab)
    }

    fn write(&self, supply: &str, text: &str) -> Result<(), String> {
        // never half written: the service may be reading
        let (p, t) = (self.dir.join(supply).join("uevent"), self.dir.join("tmp"));
        std::fs::write(&t, text).and_then(|_| std::fs::rename(&t, &p)).map_err(|e| format!("{}: {e}", p.display()))
    }

    fn set(&mut self, kv: &[(&'static str, &str)]) -> Result<(), String> {
        for (k, v) in kv {
            self.text.insert(k, v.to_string());
        }
        let t: String = self.text.iter().map(|(k, v)| format!("POWER_SUPPLY_{}={v}\n", k.to_uppercase())).collect();
        self.write("battery", &t)
    }
}

struct Lines(BufReader<UnixStream>);

impl Lines {
    fn open(sock: &str) -> Result<Self, String> {
        let t = Instant::now();
        loop {
            match UnixStream::connect(sock) {
                Ok(s) => return Ok(Self(BufReader::new(s))),
                Err(e) if t.elapsed() > Duration::from_secs(3) => return Err(format!("{sock}: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(30)),
            }
        }
    }
    /// The next line within `ms`.
    fn next(&mut self, ms: u64) -> Option<Map> {
        self.0.get_ref().set_read_timeout(Some(Duration::from_millis(ms))).ok()?;
        let mut l = String::new();
        self.0.read_line(&mut l).ok().filter(|n| *n > 0).map(|_| pairs(&l, ' '))
    }
}

fn changes(ctx: &mut dyn Ctx) -> Outcome {
    if let Err(o) = here(ctx) {
        return o;
    }
    let r = Lab::new().and_then(|mut lab| {
        let mut two = [Lines::open(&lab.sock)?, Lines::open(&lab.sock)?];
        let first = two.each_mut().map(|l| l.next(2000));
        if first[0].is_none() || first[0] != first[1] {
            return Err(format!("two readers must get the same first line at once: {first:?}"));
        }
        // each at once (contract: about a second); every reader gets it
        let steps: &[(&'static str, &str, &str, &str)] = &[
            ("capacity", "54", "percent", "54"), ("status", "Not charging", "status", "not-charging"), ("status", "Full", "status", "full"),
            ("health", "Overheat", "health", "overheat"), ("temp", "310", "temp", "310"), ("temp", "-50", "temp", "-50"), ("present", "0", "present", "0"), ("present", "1", "present", "1"),
        ];
        let expect = |two: &mut [Lines; 2], what: &str, key: &str, value: &str| {
            nudge();
            for (i, l) in two.iter_mut().enumerate() {
                let got = l.next(1500).ok_or(format!("{what}: nothing reached reader {i} within 1.5 s"))?;
                if got.get(key).is_none_or(|v| v != value) {
                    return Err(format!("{what}: expected {key}={value}, reader {i} got {got:?}"));
                }
            }
            Ok(())
        };
        for (k, v, key, value) in steps {
            lab.set(&[(k, v)])?;
            expect(&mut two, &format!("{k} became {v}"), key, value)?;
        }
        lab.write("usb", "POWER_SUPPLY_TYPE=USB\nPOWER_SUPPLY_ONLINE=1\n")?;
        expect(&mut two, "a charger was plugged in", "ac", "1")?;
        // and these alone not: an idle VM must not be woken for them
        lab.set(&[("voltage_now", "3805000"), ("current_now", "-310000"), ("temp", "-45")])?;
        nudge();
        if let Some(l) = two[0].next(1500) {
            return Err(format!("voltage, current and 0.5 °C alone must wait up to a minute, but went out at once: {l:?}"));
        }
        Ok(steps.len() + 1)
    });
    match r {
        Ok(n) => Outcome::Pass { evidence: format!("{n} changes (level, status, health, temperature, battery out and in, charger) each reached both readers within 1.5 s; voltage alone waited") },
        Err(e) => fail(e, SERVICE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent() -> Map {
        pairs("ac=1 present=1 status=not-charging percent=80 voltage=4000000 current=-5000 charge_counter=2700000 charge_full=3400000 temp=312 health=good", ' ')
    }

    fn gauge() -> Map {
        pairs("POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_STATUS=Not charging\nPOWER_SUPPLY_CAPACITY=80\nPOWER_SUPPLY_VOLTAGE_NOW=4010000\nPOWER_SUPPLY_TEMP=315\n", '\n')
    }

    #[test]
    fn the_line_against_sysfs() {
        assert!(judge_line(&sent(), &gauge(), true).is_ok());
        assert!(judge_line(&sent(), &gauge(), false).unwrap_err().starts_with("ac"));
        let with = |k: &str, v: &str| { let mut l = sent(); l.insert(k.into(), v.into()); judge_line(&l, &gauge(), true) };
        assert!(with("percent", "50").unwrap_err().contains("80"));
        assert!(with("status", "charging").is_err());
        assert!(with("voltage", "4000").is_err()); // mV
        assert!(with("charge_full", "3400").is_err()); // mAh
        assert!(with("temp", "31").is_err()); // °C
        let mut l = sent();
        l.extend([("status".to_string(), "discharging".to_string()), ("current".into(), "350000".into())]);
        let mut g = gauge();
        g.insert("status".into(), "Discharging".into());
        assert!(judge_line(&l, &g, true).unwrap_err().contains("positive"));
    }

    #[test]
    fn the_guest_against_the_line() {
        let mut g = json!({"ac_online": "1", "present": "1", "status": "Not charging", "capacity": "80", "health": "Good", "voltage_now": "4000000",
                           "current_now": "-5000", "charge_counter": "2700000", "charge_full": "3400000", "temp": "312"});
        assert!(judge_guest(&sent(), &g).is_ok());
        g["capacity"] = "50".into(); // crosvm's value before the first line
        g["status"] = "Unknown".into();
        let e = judge_guest(&sent(), &g).unwrap_err();
        assert!(e.contains("capacity") && e.contains("status") && !e.contains("temp"));
        assert!(judge_guest(&sent(), &json!({})).is_err());
    }

    #[test]
    fn a_process_that_ended_has_no_mounts() {
        let mut c = Command::new("true").spawn().unwrap();
        c.wait().unwrap();
        assert!(in_mounts_of(Command::new("true"), c.id()).unwrap_err().starts_with(&format!("/proc/{}/ns/mnt: ", c.id())));
    }

    #[test]
    fn caps_and_the_altered_gauge() {
        assert!(judge_caps(&json!({"present": true, "technology": "Li-ion", "charge_full_design_uah": 3400000, "model": "BM3B"})).is_ok());
        assert!(judge_caps(&Value::Null).unwrap_err().contains("technology"));
        let (t, cap, temp) = altered("POWER_SUPPLY_NAME=b\nPOWER_SUPPLY_CAPACITY=80\nPOWER_SUPPLY_TEMP=312\n");
        assert_eq!((t.as_str(), cap, temp), ("POWER_SUPPLY_NAME=b\nPOWER_SUPPLY_CAPACITY=79\nPOWER_SUPPLY_TEMP=332\n", 79, Some(332)));
    }
}
