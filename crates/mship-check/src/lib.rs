//! The self check (`check.run`, `mship check`, the shell's Self check page): whether everything needed to install and
//! run VMs and to give them hardware is on the phone, before anything fails.
//!
//! - [`list`]: the checks, the one list. A program, device node or file the sources use and no check (or reasoned
//!   exception) covers fails `cargo xtask check` (tests/guard.rs).
//! - [`ctx`]: what is looked at, read once: the installed VMs, their hardware, the units, the port's device.json.
//!
//! Read-only: nothing is started, repaired or installed. The only programs run are one `systemctl show` and one
//! `systemctl list-units`; the device services are asked for their status on their control sockets.
//!
//! Hardware the phone doesn't have is not an error: a port says so in device.json `hardware` (docs/ports.md), a
//! device service by publishing its handle as not present.

pub mod ctx;
mod elf;
pub mod list;
mod probes;
mod vms;

use std::time::Instant;

use mship_core::check::{Area, Item, Report, State};
use mship_core::programs;

pub use ctx::Ctx;
use list::{Check, For, Need};

/// What a check found.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub state: State,
    pub detail: String,
}

impl Found {
    pub fn ok(d: impl Into<String>) -> Self {
        Self { state: State::Ok, detail: d.into() }
    }
    pub fn missing(d: impl Into<String>) -> Self {
        Self { state: State::Missing, detail: d.into() }
    }
    pub fn unknown(d: impl Into<String>) -> Self {
        Self { state: State::Unknown, detail: d.into() }
    }
    pub fn absent(d: impl Into<String>) -> Self {
        Self { state: State::NotHere, detail: d.into() }
    }
}

/// The self check of this phone.
pub fn run() -> Report {
    let t = Instant::now();
    let mut r = report(&Ctx::live());
    r.took_ms = t.elapsed().as_millis() as u64;
    r
}

/// The self check in a context (tests: a fixture's).
pub fn report(c: &Ctx) -> Report {
    let mut items: Vec<Item> = list::CHECKS.iter().map(|k| item(c, k)).collect();
    items.extend(vms::items(c));
    items.extend(probes::failed_units(c, &items));
    let areas = list::AREAS.iter().map(|(id, title, icon)| Area { id: (*id).into(), title: (*title).into(), icon: (*icon).into() }).collect();
    let tests = c.text(mship_core::check::HANDLE_TESTS).and_then(|t| serde_json::from_str(&t).ok());
    Report { areas, items, tests, took_ms: 0 }
}

fn item(c: &Ctx, k: &Check) -> Item {
    let vms = c.asking(&k.when);
    let found = k.hardware.and_then(|h| c.not_here(h)).unwrap_or_else(|| look(c, &k.need));
    let fix = match (&k.need, k.fix) {
        (Need::Program(p), "") => programs::fix(p),
        (_, f) => f.into(),
    };
    Item {
        id: k.id.into(),
        area: k.area.into(),
        title: k.title.into(),
        stops: k.stops.into(),
        need: need_text(&k.need),
        blocks: k.blocks && found.state == State::Missing && (matches!(k.when, For::Every) || !vms.is_empty()),
        state: found.state,
        detail: found.detail,
        fix,
        vms,
    }
}

fn need_text(n: &Need) -> String {
    match n {
        Need::Program(p) => match programs::package(p) {
            Some(k) => format!("the program {p} (package {k})"),
            None => format!("the program {p}"),
        },
        Need::Exec(p, _) => format!("the program {p} and the libraries it loads"),
        Need::File(p) => format!("the file {p}"),
        Need::Dir(p) => format!("the folder {p}"),
        Need::Node(p) => format!("the device {p}, usable by the user mship"),
        Need::Group(g) => format!("the user mship in the group {g}"),
        Need::Unit(u) => format!("the service {u} running"),
        Need::Probe(text, _) => (*text).into(),
    }
}

fn look(c: &Ctx, n: &Need) -> Found {
    match n {
        Need::Program(p) => match programs::find_in(c.root(), p) {
            Some(at) => Found::ok(c.shown(&at)),
            None => Found::missing(format!("{p} is not installed")),
        },
        Need::Exec(p, libs) => match programs::find_in(c.root(), p) {
            None => Found::missing(format!("{p} is not there")),
            Some(at) => {
                let gone = elf::missing_libraries(c, &at, libs);
                if gone.is_empty() { Found::ok(*p) } else { Found::missing(format!("{p} can't start: {} not found", gone.join(", "))) }
            }
        },
        Need::File(p) => match std::fs::metadata(c.at(p)) {
            Ok(m) if m.is_file() && m.len() > 0 => Found::ok(*p),
            Ok(m) if m.is_file() => Found::missing(format!("{p} is empty")),
            Ok(_) => Found::missing(format!("{p} is not a file")),
            Err(e) => gone(p, &e),
        },
        Need::Dir(p) => match std::fs::metadata(c.at(p)) {
            Ok(m) if m.is_dir() => Found::ok(*p),
            Ok(_) => Found::missing(format!("{p} is not a folder")),
            Err(e) => gone(p, &e),
        },
        Need::Node(p) => probes::node(c, p),
        Need::Group(g) => probes::group(c, g),
        Need::Unit(u) => probes::unit(c, u),
        Need::Probe(_, f) => f(c),
    }
}

/// Not found, or not to be told (no permission: the check runs as another user than root).
fn gone(p: &str, e: &std::io::Error) -> Found {
    if e.kind() == std::io::ErrorKind::PermissionDenied { Found::unknown(format!("{p}: only root can look")) } else { Found::missing(format!("{p} is not there")) }
}
