//! `--vm <name>`: one of the user's VMs instead of the test VM. Nothing runs in it: how far each group got is what the
//! phone's services saw ([`mship_core::handle::Progress`]), after lending it, taking it back and lending it again.
//!
//! The result ([`VmTests`]) is for this VM's package on this phone; without one, the VM is "not tested on this phone".

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use mship_core::api::{GroupInfo, Op};
use mship_core::check::{self, TestResult, VmTest, VmTests};
use mship_core::handle::{GroupState, Lend, Progress, Report, can_lend};
use serde_json::Value;

use crate::phone::Phone;

/// a guest's driver connects and finds something (Android scans within half a minute)
const USE: Duration = Duration::from_secs(60);

/// What must work by itself. The others need someone to use them: connected is as far as a test gets.
fn by_itself(group: &str) -> bool {
    group.starts_with("wifi") || group == "internet"
}

/// The one thing a person tries for Wi-Fi: it needs a network's password.
pub const JOIN: &str = "wifi-join";

/// What a group that got this far in both rounds says.
fn judge(group: &str, r: &Report) -> (TestResult, String) {
    let why = |s: &str| if r.why.is_empty() { s.to_string() } else { r.why.clone() };
    match r.state {
        Progress::Working => (TestResult::Pass, "used by the VM".into()),
        Progress::Ready if !by_itself(group) => (TestResult::Manual, format!("connected ({}): use it in the VM, then --confirm {group}", why("not used yet"))),
        Progress::Unchecked => (TestResult::Manual, format!("lent, and nothing on the phone can tell more: try it in the VM, then --confirm {group}")),
        _ => (TestResult::Fail, GroupState { vm: String::new(), report: r.clone(), trouble: false }.text()),
    }
}

struct Run<'a> {
    p: &'a Phone,
    vm: &'a str,
    stopped: &'a dyn Fn() -> bool,
}

impl Run<'_> {
    fn assign(&self, g: &str, owner: &str) -> Result<(), String> {
        self.p.op(Op::HandoverAssign { item: g.into(), owner: owner.into() }).map(|_| ())
    }

    fn state(&self, g: &str) -> Result<Report, String> {
        let mut all: BTreeMap<String, GroupState> = serde_json::from_value(self.p.op(Op::HandoverStates)?).map_err(|e| e.to_string())?;
        all.remove(g).filter(|s| s.vm == self.vm).map(|s| s.report).ok_or(format!("mothershipd doesn't have {g} with {}", self.vm))
    }

    /// Until it works, or can't, at the latest after [`USE`].
    fn follow(&self, state: impl Fn() -> Result<Report, String>) -> Result<Report, String> {
        let t = Instant::now();
        loop {
            let r = state()?;
            if matches!(r.state, Progress::Working | Progress::Refused | Progress::Unchecked) || t.elapsed() > USE {
                return Ok(r);
            }
            if (self.stopped)() {
                return Err("the run was stopped".into());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Lend it; how far it got.
    fn lend(&self, g: &GroupInfo) -> Result<Report, String> {
        self.assign(&g.name, self.vm)?;
        if g.lend == Lend::WhileShown {
            self.p.op(Op::ScreenSet { on: true })?;
            self.p.op(Op::VmShow { vm: self.vm.into() })?;
        }
        self.follow(|| self.state(&g.name))
    }

    /// A handle every VM gets: nothing to lend, its service knows.
    fn shared(&self, socket: &str) -> Result<Report, String> {
        self.follow(|| {
            mship_core::ctl::request(self.p.paths.at(socket), &format!("state {}", self.vm), Duration::from_secs(5)).map(|r| Report::parse(&r)).map_err(|e| e.to_string())
        })
    }

    fn group(&self, g: &GroupInfo) -> Result<Report, String> {
        let first = self.lend(g)?;
        self.assign(&g.name, "host")?;
        if self.p.holders()?.get(&g.name).is_some_and(|h| h != "host") {
            return Err("taken back, and the VM still has it".into());
        }
        let again = self.lend(g)?;
        self.assign(&g.name, "host")?;
        Ok(if again.state < first.state { Report::new(again.state, format!("the second time it was lent: {}", again.why)) } else { first })
    }
}

/// Every group of the phone with a running VM. The caller puts the assignments back.
pub fn run(p: &Phone, vm: &str, conf: &Value, stopped: &dyn Fn() -> bool, say: &dyn Fn(&str)) -> Result<BTreeMap<String, VmTest>, String> {
    let l = p.list()?;
    let r = Run { p, vm, stopped };
    let mut out = BTreeMap::new();
    for g in &l.groups {
        if stopped() {
            return Err("the run was stopped".into());
        }
        let (result, text) = match can_lend(g, l.handles.iter().map(|i| &i.handle), conf) {
            Err(why) => (TestResult::NotHere, why),
            Ok(_) => r.group(g).map_or_else(|e| (TestResult::Fail, e), |r| judge(&g.name, &r)),
        };
        say(&format!("{:12} {result:?}: {text}", g.name));
        out.insert(g.name.clone(), VmTest { result, text, confirmed: 0 });
    }
    // those every VM gets, whose service can tell (sensors)
    for h in l.handles.iter().map(|i| &i.handle).filter(|h| h.lend == Lend::EveryVm) {
        let Some(c) = &h.control else { continue };
        let slot = conf["slots"].as_object().is_some_and(|s| s.values().any(|s| s["contract"] == h.contract.as_str()));
        let (result, text) = match (h.present, slot) {
            (false, _) => (TestResult::NotHere, h.why.clone().unwrap_or_else(|| "not there now".into())),
            (_, false) => (TestResult::NotHere, format!("the VM has no place for it (no {} slot in its vm.json)", h.contract)),
            _ => r.shared(&c.socket).map_or_else(|e| (TestResult::Fail, e), |r| judge(h.class(), &r)),
        };
        say(&format!("{:12} {result:?}: {text}", h.class()));
        out.insert(h.class().into(), VmTest { result, text, confirmed: 0 });
    }
    if out.iter().any(|(g, t)| g.starts_with("wifi") && t.result == TestResult::Pass) {
        let text = format!("join a network in the VM and open a page, then --confirm {JOIN}");
        say(&format!("{JOIN:12} Manual: {text}"));
        out.insert(JOIN.into(), VmTest { result: TestResult::Manual, text, confirmed: 0 });
    }
    Ok(out)
}

/// A person did what `what` asks for, and it worked.
pub fn confirm(t: &mut VmTests, what: &str, now: u64) -> Result<(), String> {
    match t.groups.get_mut(what) {
        Some(g) if g.result == TestResult::Manual => {
            g.confirmed = now;
            Ok(())
        }
        _ => Err(format!("{what:?} doesn't wait for a person (these do: {})",
                         t.groups.iter().filter(|(_, g)| g.result == TestResult::Manual).map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

/// The results so far, by VM.
pub fn load(p: &Phone) -> BTreeMap<String, VmTests> {
    check::vm_tests_from(&p.paths.at(check::VM_TESTS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_used_passes() {
        let j = |g: &str, s: Progress| judge(g, &Report::new(s, "")).0;
        assert_eq!(j("wifi-2g", Progress::Working), TestResult::Pass);
        assert_eq!(j("wifi-2g", Progress::Ready), TestResult::Fail); // connected, and no scan reached it
        assert_eq!(j("cameras", Progress::Ready), TestResult::Manual);
        assert_eq!(j("display", Progress::Unchecked), TestResult::Manual);
        for s in [Progress::Refused, Progress::Assigned, Progress::Lent] {
            assert_eq!(j("cameras", s), TestResult::Fail);
        }
    }

    #[test]
    fn a_person_confirms_only_what_is_asked() {
        let t = |result| VmTest { result, ..VmTest::default() };
        let mut v = VmTests { groups: BTreeMap::from([(JOIN.into(), t(TestResult::Manual)), ("wifi-2g".into(), t(TestResult::Fail))]), ..VmTests::default() };
        assert!(confirm(&mut v, "wifi-2g", 5).is_err());
        confirm(&mut v, JOIN, 5).unwrap();
        assert_eq!(v.groups[JOIN].confirmed, 5);
    }
}
