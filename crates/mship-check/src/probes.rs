//! The checks that are more than "is this file there".

use mship_core::check::{Item, State};
use mship_core::programs;
use serde_json::Value;

use crate::ctx::{ASSIGNED, USER};
use crate::{Ctx, Found};

fn yes(found: Option<impl Into<String>>, none: &str) -> Found {
    found.map_or_else(|| Found::missing(none), Found::ok)
}

/// Hardware: not found is an error only when the port says the phone has it.
fn part(c: &Ctx, hardware: &str, found: Option<impl Into<String>>, what: &str) -> Found {
    match found {
        Some(d) => Found::ok(d),
        None if c.declared(hardware) => Found::missing(format!("no {what} found")),
        None => Found::unknown(format!("no {what} found, and the port doesn't say whether the phone has one (device.json hardware.{hardware})")),
    }
}

pub fn node(c: &Ctx, p: &str) -> Found {
    match std::fs::metadata(c.at(p)) {
        Err(_) => Found::missing(format!("{p} is not there")),
        Ok(m) if !c.usable(&m) => Found::missing(format!("{p} is there, but the user {USER} may not use it")),
        Ok(_) => Found::ok(p),
    }
}

pub fn group(c: &Ctx, g: &str) -> Found {
    if c.uid().is_none() {
        return Found::missing(format!("there is no user {USER}"));
    }
    if c.in_group(g) { Found::ok(format!("{USER} is in {g}")) } else { Found::missing(format!("{USER} is not in the group {g}")) }
}

pub fn unit(c: &Ctx, name: &str) -> Found {
    let Some(units) = &c.units else { return Found::unknown("systemd didn't answer") };
    let Some(u) = units.get(name).filter(|u| u.load != "not-found") else { return Found::missing(format!("{name} is not installed")) };
    match (u.load.as_str(), u.active.as_str(), u.sub.as_str()) {
        ("masked", ..) => Found::missing(format!("{name} is masked")),
        (_, "active" | "reloading", _) => Found::ok("running"),
        (_, "activating", "auto-restart") => Found::missing(format!("{name} keeps failing and restarting ({})", u.result)),
        (_, "activating", _) => Found::unknown("still starting"),
        (_, "failed", _) => Found::missing(format!("{name} failed ({})", u.result)),
        _ if !u.condition => Found::missing(format!("{name} didn't start: its condition isn't met (systemctl status {name})")),
        // a one-shot that did its work
        (_, "inactive", _) if u.ran && u.oneshot && u.result == "success" => Found::ok("done"),
        _ => Found::missing(format!("{name} is not running")),
    }
}

/// Every other failed unit of mothershipOS and the port: a port's own services (modem link, sensor link, ...) can't be
/// in the list, their failures are still told.
pub fn failed_units(c: &Ctx, have: &[Item]) -> Vec<Item> {
    c.failed
        .iter()
        .filter(|u| !have.iter().any(|i| i.need.contains(u.as_str())))
        .map(|u| Item {
            id: format!("unit.{u}"),
            area: "phone".into(),
            title: format!("The service {}", u.trim_end_matches(".service")),
            stops: "What it does for the phone doesn't work.".into(),
            need: format!("the service {u} without a failure"),
            state: State::Missing,
            detail: format!("{u} failed"),
            fix: format!("its log: journalctl -u {u}"),
            ..Item::default()
        })
        .collect()
}

// ---------------------------------------------------------------- installing

pub fn clock(c: &Ctx) -> Found {
    if !c.live {
        return Found::unknown("not the running phone");
    }
    let days = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86400);
    // 2026-01-01, the first release's year
    if days >= 20454 { Found::ok("the date is set") } else { Found::missing("the phone's date is before 2026") }
}

pub fn internet(c: &Ctx) -> Found {
    let route = c.text("/proc/net/route").unwrap_or_default().lines().skip(1).any(|l| l.split_whitespace().nth(1) == Some("00000000"));
    let dns = c.text("/etc/resolv.conf").is_some_and(|t| t.lines().any(|l| l.trim_start().starts_with("nameserver")));
    match (route, dns) {
        (true, true) => Found::ok("connected"),
        (false, _) => Found::missing("the phone is not connected"),
        (_, false) => Found::missing("no DNS server in /etc/resolv.conf"),
    }
}

pub fn space(c: &Ctx) -> Found {
    use std::os::unix::ffi::OsStrExt;
    let Ok(p) = std::ffi::CString::new(c.at("/var/lib/mothership").as_os_str().as_bytes()) else { return Found::unknown("can't be read") };
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(p.as_ptr(), &mut s) } != 0 {
        return Found::unknown("can't be read");
    }
    let gb = s.f_bavail as f64 * s.f_frsize as f64 / 1e9;
    let d = format!("{gb:.1} GB free");
    if gb >= 10.0 { Found::ok(d) } else { Found::missing(d) }
}

pub const BASIC: &[&str] = &["sh", "cat", "chmod", "cp", "chown", "cut", "du", "mkdir", "mktemp", "rm", "sha256sum", "sync", "truncate", "id", "awk", "grep", "sed"];

fn all_of(c: &Ctx, programs: &[&str]) -> Found {
    let gone: Vec<&str> = programs.iter().copied().filter(|p| programs::find_in(c.root(), p).is_none()).collect();
    if gone.is_empty() { Found::ok("all there") } else { Found::missing(format!("not installed: {}", gone.join(", "))) }
}

pub fn basic_tools(c: &Ctx) -> Found {
    all_of(c, BASIC)
}

pub fn ext4_tools(c: &Ctx) -> Found {
    all_of(c, &["resize2fs", "e2fsck", "debugfs"])
}

pub fn user(c: &Ctx) -> Found {
    match c.uid() {
        None => Found::missing(format!("there is no user {USER}")),
        Some(_) if !c.at("/home/mship").is_dir() => Found::missing("/home/mship is not there"),
        Some(u) => Found::ok(format!("{USER} ({u})")),
    }
}

/// A settings file: none is fine, a broken one isn't.
fn readable(c: &Ctx, p: &str, none: &str) -> Found {
    match std::fs::read_to_string(c.at(p)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::ok(none),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Found::unknown(format!("{p}: only root can look")),
        Err(e) => Found::missing(format!("{p}: {e}")),
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(_) => Found::ok(p),
            Err(e) => Found::missing(format!("{p} is damaged: {e}")),
        },
    }
}

pub fn store_conf(c: &Ctx) -> Found {
    readable(c, "/etc/mothership/store.json", "the usual store")
}

pub fn assignments(c: &Ctx) -> Found {
    readable(c, ASSIGNED, "nothing given yet")
}

pub fn device_conf(c: &Ctx) -> Found {
    let p = mship_core::device::CONF;
    if c.at(p).exists() { readable(c, p, "") } else { Found::missing(format!("{p} is not there")) }
}

// ---------------------------------------------------------------- running

pub fn gpu(c: &Ctx) -> Found {
    let n = c.names("/dev/dri");
    let Some(render) = n.iter().find(|n| n.starts_with("renderD")) else { return Found::missing("no render device in /dev/dri") };
    if !n.iter().any(|n| n.starts_with("card")) {
        return Found::missing("no screen device in /dev/dri");
    }
    node(c, &format!("/dev/dri/{render}"))
}

pub fn swap(c: &Ctx) -> Found {
    yes(c.text("/proc/swaps").and_then(|t| t.lines().nth(1).and_then(|l| l.split_whitespace().next()).map(String::from)), "no swap in use")
}

pub fn huge_pages(c: &Ctx) -> Found {
    match c.text("/sys/kernel/mm/transparent_hugepage/shmem_enabled") {
        None => Found::missing("the kernel has no large pages for shared memory"),
        Some(t) if ["[advise]", "[always]", "[within_size]", "[force]"].iter().any(|v| t.contains(v)) => Found::ok("on"),
        Some(t) => Found::missing(format!("off: {}", t.trim())),
    }
}

pub fn ip_forward(c: &Ctx) -> Found {
    match c.text("/proc/sys/net/ipv4/ip_forward").as_deref().map(str::trim) {
        Some("1") => Found::ok("on"),
        Some(_) => Found::missing("off"),
        None => Found::unknown("can't be read"),
    }
}

pub fn modules(c: &Ctx) -> Found {
    let Some(r) = c.text("/proc/sys/kernel/osrelease") else { return Found::unknown("can't be read") };
    let r = r.trim();
    if c.at(&format!("/lib/modules/{r}/modules.dep")).is_file() { Found::ok(r) } else { Found::missing(format!("no modules for the running kernel {r}")) }
}

// ---------------------------------------------------------------- the phone's parts

pub fn panel(c: &Ctx) -> Found {
    yes(c.parts.panel.clone(), "no built-in screen found")
}

pub fn touch(c: &Ctx) -> Found {
    yes(c.parts.touchscreen.clone(), "no touchscreen found")
}

pub fn backlight(c: &Ctx) -> Found {
    yes(c.parts.backlight.clone(), "no backlight found")
}

pub fn volume(c: &Ctx) -> Found {
    yes(c.parts.volume_keys.then_some("there"), "no volume keys found")
}

pub fn power(c: &Ctx) -> Found {
    yes(c.parts.power_key.then_some("there"), "no power key found")
}

pub fn home(c: &Ctx) -> Found {
    yes(c.parts.home_key.clone().map(|k| format!("hold the {k}")), "no home key and no volume keys found")
}

pub fn decoder(c: &Ctx) -> Found {
    let named = c.device["video"]["decoder"].as_str();
    let found = c.names("/sys/class/video4linux").into_iter().find_map(|n| {
        let name = c.text(&format!("/sys/class/video4linux/{n}/name"))?.trim().to_string();
        (named == Some(name.as_str()) || named.is_none() && name.ends_with("-decoder")).then_some(name)
    });
    part(c, "video", found, "video decoder")
}

pub fn battery(c: &Ctx) -> Found {
    part(c, "battery", c.parts.battery.clone(), "battery")
}

pub fn usb_host(c: &Ctx) -> Found {
    part(c, "usb", c.names("/sys/bus/usb/devices").into_iter().find(|n| n.starts_with("usb")), "USB host")
}

pub fn external(c: &Ctx) -> Found {
    let found = c.names("/sys/class/drm").into_iter().find(|n| {
        n.split_once('-').is_some_and(|(_, o)| !["DSI", "eDP", "DPI", "LVDS", "Writeback"].iter().any(|t| o.starts_with(t)))
    });
    part(c, "display-ext", found, "connector for a monitor")
}

pub fn wifi(c: &Ctx) -> Found {
    part(c, "wifi", c.parts.wifi.clone(), "Wi-Fi interface")
}

pub fn bluetooth(c: &Ctx) -> Found {
    part(c, "bluetooth", c.names("/sys/class/bluetooth").into_iter().find(|n| n.starts_with("hci") && !n.contains(':')), "Bluetooth controller")
}

pub fn sound_card(c: &Ctx) -> Found {
    let t = c.text("/proc/asound/cards").unwrap_or_default();
    part(c, "audio", t.lines().find(|l| l.contains('[')).map(|l| l.trim().to_string()), "sound card")
}

/// mship-camera (root) uses it, not the session user.
pub fn vcam(c: &Ctx) -> Found {
    part(c, "cameras", c.at("/dev/mship-vcam").exists().then_some("/dev/mship-vcam"), "/dev/mship-vcam")
}

pub fn pipewire(c: &Ctx) -> Found {
    let Some(uid) = c.uid() else { return Found::missing(format!("there is no user {USER}")) };
    let dir = format!("/run/user/{uid}");
    match std::fs::metadata(c.at(&format!("{dir}/pipewire-0"))) {
        Ok(_) => Found::ok(format!("{dir}/pipewire-0")),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Found::unknown(format!("{dir}: only root can look")),
        Err(_) if !c.at(&dir).is_dir() => Found::missing(format!("{USER} has no session of its own ({dir} is not there: loginctl enable-linger {USER})")),
        Err(_) => Found::missing(format!("PipeWire isn't running ({dir}/pipewire-0 is not there)")),
    }
}

/// What a device service says about its hardware.
fn says(c: &Ctx, service: &str, hardware: &str, f: impl Fn(&Value) -> Option<String>, what: &str) -> Found {
    match c.status.get(service) {
        None => Found::unknown(format!("mship-{service} didn't answer")),
        Some(v) => part(c, hardware, f(v), what),
    }
}

pub fn modem(c: &Ctx) -> Found {
    says(c, "modem", "cellular", |v| v["modem"].as_str().map(String::from), "modem")
}

pub fn at_port(c: &Ctx) -> Found {
    says(c, "modem", "cellular", |v| v["at_port"].as_bool().filter(|b| *b).map(|_| "open".into()), "command port")
}

pub fn gnss(c: &Ctx) -> Found {
    says(c, "gnss", "location", |v| v["engine"].as_str().map(String::from), "location engine")
}

pub fn cameras(c: &Ctx) -> Found {
    says(c, "camera", "cameras", |v| {
        let n: Vec<&str> = v["cameras"].as_array()?.iter().filter_map(|x| x["name"].as_str()).collect();
        (!n.is_empty()).then(|| n.join(", "))
    }, "camera")
}

pub fn sensors(c: &Ctx) -> Found {
    says(c, "sensors", "sensors", |v| {
        let s = &v["sensor_service"];
        (!s.is_null() && *s != Value::Bool(false)).then(|| "answering".into())
    }, "answering sensor processor")
}
