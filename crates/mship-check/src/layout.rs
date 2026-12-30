//! Is the running phone laid out like every other one (host-layout.json)? A VM that works on one phone works on the next
//! because these hold: the images as built are /, the partition and its folders are in their places, and nothing but
//! settings was changed on top.

use std::path::Path;

use serde_json::Value;

use crate::{Ctx, Found};

const IMAGES: &str = "/persist/mship-images";

fn layout() -> Value {
    serde_json::from_str(include_str!("../../../host-layout.json")).unwrap_or_default()
}

fn list(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

/// A line of /proc/self/mountinfo
struct Mount {
    dev: String,
    /// the folder of the file system that is mounted
    root: String,
    at: String,
    fs: String,
    source: String,
}

fn mounts(c: &Ctx) -> Vec<Mount> {
    let text = c.text("/proc/self/mountinfo").unwrap_or_default();
    text.lines().filter_map(|l| {
        let (a, b) = l.split_once(" - ")?;
        let (a, b): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
        Some(Mount { dev: a.get(2)?.to_string(), root: a.get(3)?.to_string(), at: a.get(4)?.to_string(), fs: b.first()?.to_string(), source: b.get(1)?.to_string() })
    }).collect()
}

/// What is mounted at `p`: the last one covers the others
fn at<'a>(m: &'a [Mount], p: &str) -> Option<&'a Mount> {
    m.iter().rfind(|m| m.at == p)
}

pub fn root(c: &Ctx) -> Found {
    match at(&mounts(c), "/") {
        Some(m) if m.fs == "overlay" && m.source == "mship-system" => Found::ok("the images"),
        Some(m) => Found::missing(format!("/ is {} ({}), not the images", m.source, m.fs)),
        None => Found::unknown("the mounts can't be read"),
    }
}

pub fn folders(c: &Ctx) -> Found {
    let (l, m) = (layout(), mounts(c));
    let data = l["data"]["at"].as_str().unwrap_or_default();
    let Some(part) = at(&m, data).filter(|p| p.root == "/" && p.fs == l["data"]["fs"]) else {
        return Found::missing(format!("the partition {} is not at {data}", l["data"]["label"]));
    };
    for (f, to) in l["folders"].as_object().into_iter().flatten() {
        let to = to.as_str().unwrap_or_default();
        match at(&m, to) {
            Some(x) if x.dev == part.dev && x.root == format!("/{f}") => {}
            Some(x) if x.dev == part.dev && x.root == "/" => return Found::missing(format!("{to} is still the whole partition: the move to the images isn't finished")),
            _ => return Found::missing(format!("{to} is not the partition's folder {f}")),
        }
    }
    Found::ok("in their places")
}

pub fn user(c: &Ctx) -> Found {
    let want = &layout()["user"];
    match (c.uid(), c.gid()) {
        (Some(u), Some(g)) if want["uid"] == u && want["gid"] == g => Found::ok(format!("{u}:{g}")),
        (Some(u), Some(g)) => Found::missing(format!("the user mship is {u}:{g}, not {}:{}", want["uid"], want["gid"])),
        _ => Found::missing("there is no user mship"),
    }
}

/// `*` is any text, also with a /
fn fits(p: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        None => p == pattern,
        Some((a, b)) => p.strip_prefix(a).is_some_and(|r| b.is_empty() || r.char_indices().any(|(i, _)| fits(&r[i..], b)) || fits("", b)),
    }
}

fn changed(dir: &Path, at: &str, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = format!("{at}/{}", e.file_name().to_string_lossy());
        if e.file_type().is_ok_and(|t| t.is_dir()) { changed(&e.path(), &p, out) } else { out.push(p) }
    }
}

/// Files in /etc other than the settings: they hide the image's, also after an update
pub fn changes(c: &Ctx) -> Found {
    let upper = c.at(IMAGES).join("state/etc/upper");
    if let Err(e) = std::fs::read_dir(&upper) {
        return Found::unknown(format!("{IMAGES}/state/etc/upper: {e}"));
    }
    let (l, mut v) = (layout(), vec![]);
    changed(&upper, "/etc", &mut v);
    v.retain(|p| !list(&l["phone_files"]).any(|g| fits(p, g)));
    v.sort();
    if v.is_empty() { Found::ok("only settings") } else { Found::missing(format!("changed by hand: {}", v.join(", "))) }
}

/// What the port keeps on the partition and no image has (device.json `data`): lost, it only comes back from a backup
pub fn own_data(c: &Ctx) -> Found {
    let all: Vec<_> = c.device["data"].as_object().into_iter().flatten().collect();
    let gone: Vec<String> = all.iter().filter(|(p, _)| !c.at("/persist").join(p).exists()).map(|(p, what)| format!("{p} ({})", what.as_str().unwrap_or_default())).collect();
    if gone.is_empty() { Found::ok(format!("{} of {}", all.len(), all.len())) } else { Found::missing(format!("not in /persist: {}", gone.join(", "))) }
}

/// Programs laid over the images' (`mship-dev try`)
pub fn tried(c: &Ctx) -> Found {
    let m = mounts(c);
    let v: Vec<&str> = m.iter().map(|m| m.at.as_str()).filter(|p| (p.starts_with("/usr/") || p.starts_with("/opt/")) && *p != "/usr/lib/modules").collect();
    if v.is_empty() { Found::ok("the images' own") } else { Found::missing(format!("something else is laid over {}", v.join(", "))) }
}

pub fn update(c: &Ctx) -> Found {
    if c.at(IMAGES).join("failed").exists() { Found::missing("the last update didn't start: the images from before it run") } else { Found::ok("no update failed") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_core::check::State;

    const GOOD: &str = "20 1 0:30 / / rw,relatime - overlay mship-system rw,lowerdir=/x\n21 20 8:3 / /persist rw - ext4 /dev/sda3 rw\n\
        22 20 8:3 /mothership /var/lib/mothership rw - ext4 /dev/sda3 rw\n23 20 8:3 /bluetooth /var/lib/bluetooth rw - ext4 /dev/sda3 rw\n\
        24 20 0:31 / /usr/lib/modules ro - tmpfs mship-modules ro\n";

    fn phone(mounts: &str) -> (tempfile::TempDir, Ctx) {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("proc/self")).unwrap();
        std::fs::write(t.path().join("proc/self/mountinfo"), mounts).unwrap();
        std::fs::create_dir_all(t.path().join("persist/mship-images/state/etc/upper/mothership")).unwrap();
        let c = Ctx::at_root(t.path());
        (t, c)
    }

    #[test]
    fn a_phone_as_it_should_be_and_others() {
        let (t, c) = phone(GOOD);
        for f in [root, folders, changes, tried, update] {
            assert_eq!(f(&c).state, State::Ok, "{:?}", f(&c));
        }
        let up = t.path().join("persist/mship-images/state/etc/upper");
        std::fs::write(up.join("mothership/power.json"), "").unwrap();
        assert_eq!(changes(&c).state, State::Ok);
        std::fs::write(up.join("mothership/device.json"), "").unwrap();
        assert!(changes(&c).detail.ends_with("by hand: /etc/mothership/device.json"));
        std::fs::create_dir(t.path().join("persist/mship-images/failed")).unwrap();
        assert_eq!(update(&c).state, State::Missing);

        std::fs::create_dir_all(t.path().join("etc/mothership")).unwrap();
        std::fs::write(t.path().join("etc/mothership/device.json"), r#"{"data": {"wifi/mac": "its address", "mship-images": "x"}}"#).unwrap();
        assert!(own_data(&c).state == State::Ok && own_data(&Ctx::at_root(t.path())).detail.ends_with("/persist: wifi/mac (its address)"));

        let bad = |from: &str, to: &str, f: fn(&Ctx) -> Found| {
            assert!(GOOD.contains(from));
            f(&phone(&GOOD.replace(from, to)).1)
        };
        assert_eq!(bad("overlay mship-system", "ext4 /dev/sde25", root).state, State::Missing);
        assert!(bad("/mothership /var", "/ /var", folders).detail.contains("isn't finished"));
        assert_eq!(bad("8:3 /bluetooth", "8:4 /bluetooth", folders).state, State::Missing);
        assert_eq!(bad("/persist", "/data", folders).state, State::Missing);
        assert!(bad("/usr/lib/modules", "/usr/local/sbin/mothershipd", tried).detail.contains("mothershipd"));
    }

    #[test]
    fn patterns() {
        assert!(fits("/etc/passwd-", "/etc/passwd*") && fits("/etc/passwd", "/etc/passwd*") && fits("/etc/a/b/c.conf", "/etc/a/*.conf"));
        assert!(!fits("/etc/a.conf.d", "/etc/*.conf") && !fits("/etc/x", "/etc/y*"));
    }
}
