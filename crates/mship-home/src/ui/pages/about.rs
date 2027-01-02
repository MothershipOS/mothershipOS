//! What this is: the release, the phone it runs on, and the way to the self check and the power votes.
//!
//! All of it is the phone's own to read (no mothershipd op), once, when the page opens.

use mship_core::device;
use mship_liquid::geom::{Rect, rect};

use crate::sample::parse_meminfo;
use crate::ui::cards::{GAP, Row, Tail, card, hero, rows};
use crate::ui::kit::{Act, Cx, Fx, Out};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

#[derive(Debug, Clone, Default, PartialEq)]
struct Facts {
    /// the device tree's model, "unknown" without one
    model: String,
    /// its release and machine
    kernel: Option<(String, String)>,
    kvm: bool,
    /// MB free, of so many
    memory: Option<(u64, u64)>,
    /// GB free, of so many
    storage: Option<(u64, u64)>,
    uptime_s: Option<u64>,
}

fn kernel() -> Option<(String, String)> {
    // SAFETY: `utsname` is letters only; uname fills it, each field ends with a 0
    let mut un: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut un) } != 0 {
        return None;
    }
    let text = |b: &[libc::c_char]| unsafe { std::ffi::CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned();
    Some((text(&un.release), text(&un.machine)))
}

fn storage() -> Option<(u64, u64)> {
    // SAFETY: `statvfs` is numbers only, filled by the call
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c"/".as_ptr(), &mut st) } != 0 {
        return None;
    }
    let gb = |blocks: u64| (blocks * st.f_frsize as u64) >> 30;
    Some((gb(st.f_bavail as u64), gb(st.f_blocks as u64)))
}

impl Facts {
    fn read() -> Facts {
        let text = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        let m = parse_meminfo(&text("/proc/meminfo"));
        Facts {
            model: device::model(),
            kernel: kernel(),
            kvm: device::has_kvm(),
            memory: (m.total_kb > 0).then_some((m.available_kb / 1024, m.total_kb / 1024)),
            storage: storage(),
            uptime_s: text("/proc/uptime").split_whitespace().next().and_then(|u| u.parse::<f64>().ok()).map(|u| u as u64),
        }
    }

    /// For pictures and tests: the same on every machine, and nothing of the one they are made on.
    fn invented() -> Facts {
        Facts {
            model: "Example Phone 5G".into(),
            kernel: Some(("7.1.0-mothership".into(), "aarch64".into())),
            kvm: true,
            memory: Some((3412, 7620)),
            storage: Some((71, 112)),
            uptime_s: Some(2 * 86400 + 3 * 3600 + 25 * 60),
        }
    }
}

pub struct About {
    facts: Facts,
}

impl About {
    #[allow(clippy::new_without_default)]
    pub fn new() -> About {
        About { facts: Facts::read() }
    }
}

impl Page for About {
    fn title(&self, _cx: &Cx) -> String {
        "About".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let f = &self.facts;
        let mut y = at.y;
        y += card(cx, out, at, |out, at| hero(cx, out, rect(at.x + 4.0, at.y + 14.0, at.w - 8.0, 0.0), "release", mship_core::RELEASE, "mothershipOS") + 30.0) + GAP;

        let kernel = f.kernel.as_ref().map_or("unknown".to_string(), |(release, machine)| format!("{release} ({machine})"));
        let kvm = if f.kvm { "KVM at EL2" } else { "no KVM (EL1): no VMs" };
        let memory = f.memory.map_or("unknown".to_string(), |(free, total)| format!("{free} MB free of {total} MB"));
        let storage = f.storage.map_or("unknown".to_string(), |(free, total)| format!("{free} GB free of {total} GB"));
        let uptime = f.uptime_s.map_or("unknown".to_string(), |s| format!("{} h {} min", s / 3600, s % 3600 / 60));
        let fact = |symbol, title, sub| Row { symbol, title, sub, calm: true, sub_lines: 4, ..Row::default() };
        y += rows(cx, out, Rect { y, ..at }, "This phone", &[
            ("device", fact("phone", "Device", &f.model)),
            ("kernel", fact("cpu", "Kernel", &kernel)),
            ("kvm", Row { color: (!f.kvm).then_some(t.text.warn), ..fact("computer", "Virtual machines", kvm) }),
            ("memory", fact("memory", "Memory", &memory)),
            ("storage", fact("disk", "Storage", &storage)),
            ("uptime", fact("clock", "Running since it started", &uptime)),
        ]);

        let (check, votes) = (Act::Go(Place::Check), Act::Go(Place::Votes));
        let go = |symbol, title, sub, act| Row { symbol, title, sub, tail: Tail::Go, act: Some(act), sub_lines: 3, ..Row::default() };
        y += rows(cx, out, Rect { y, ..at }, "Diagnosis", &[
            ("check", go("check-up", "Self check", "Is everything there to run VMs?", &check)),
            ("votes", go("sleep", "Power votes", "Who keeps it awake, and how fast.", &votes)),
        ]);
        y - GAP - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, _fx: &mut Fx) {
        // no touch makes this one: pictures and tests ask for it
        if *a == Act::Page("invented") {
            self.facts = Facts::invented();
        }
    }
}

pub fn shots() -> Vec<Shot> {
    let shot = |name| Shot::new(name, Place::About).then(1.0, Do::Act(Act::Page("invented")));
    let lower = Do::Swipe(mship_liquid::geom::vec2(200.0, 600.0), mship_liquid::geom::vec2(0.0, -400.0), 0.25);
    vec![shot("page-about"), shot("page-about-lower").then(1.5, lower)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::{Run, targets};

    fn open() -> Run {
        let mut r = Run::open(Place::About);
        r.act(Act::Page("invented"));
        r.pass(0.5);
        r
    }

    #[test]
    fn it_says_what_runs_and_on_what() {
        let mut r = open();
        let all = r.texts().join(" ");
        for s in [mship_core::RELEASE, "Example Phone 5G", "7.1.0-mothership (aarch64)", "KVM at EL2", "3412 MB free of 7620 MB", "71 GB free of 112 GB", "51 h 25 min"] {
            assert!(all.contains(s), "{s}: {all}");
        }
        targets(&r, "about");
    }

    #[test]
    fn the_self_check_and_the_power_votes_are_a_tap_away() {
        for place in [Place::Check, Place::Votes] {
            let mut r = open();
            r.tap(Act::Go(place.clone()));
            r.pass(1.0);
            assert_eq!(r.place(), Some(place));
            r.tap(Act::Back);
            r.pass(1.0);
            assert_eq!(r.place(), Some(Place::About));
        }
    }

    #[test]
    fn without_kvm_and_with_nothing_to_read_it_still_says_something() {
        let mut r = open();
        r.app.serial += 1;
        let page = About { facts: Facts { model: "unknown".into(), ..Facts::default() } };
        r.app.pages = vec![crate::ui::page::Full::new(Box::new(page), Place::About, r.app.serial, None)];
        r.app.dirty = true;
        r.pass(1.5);
        let all = r.texts().join(" ");
        assert!(all.contains("no KVM (EL1): no VMs") && all.contains("unknown"), "{all}");
    }

    #[test]
    fn the_phones_own_files_are_read_without_a_panic() {
        let f = Facts::read();
        assert!(!f.model.is_empty() && f.kernel.is_some());
    }
}
