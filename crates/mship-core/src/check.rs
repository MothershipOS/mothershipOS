//! The self check's result (`check.run`): whether everything needed to install and run VMs and to give them hardware is
//! there. The checks themselves: mship-check.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ok,
    Missing,
    /// the phone (its port) doesn't have the hardware: not an error
    NotHere,
    /// only a try, root or the running system can tell
    #[default]
    #[serde(other)]
    Unknown,
}

/// One check's result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// a stable name ("install.resize-f2fs")
    pub id: String,
    /// what the user wants to do ([`Area::id`])
    pub area: String,
    pub title: String,
    /// what doesn't work without it
    pub stops: String,
    /// exactly what must be there
    pub need: String,
    pub state: State,
    /// what was found
    pub detail: String,
    /// what gets it (text: nothing installs it by itself)
    pub fix: String,
    /// missing, and something the user can start or give fails because of it (else it only works less well, or no
    /// installed VM asks for it)
    pub blocks: bool,
    /// the installed VMs it matters to
    pub vms: Vec<String>,
}

/// What the user wants to do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Area {
    pub id: String,
    pub title: String,
    pub icon: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    pub areas: Vec<Area>,
    pub items: Vec<Item>,
    /// the last hardware tests, if they were ever run
    pub tests: Option<HandleTests>,
    pub took_ms: u64,
}

/// Where the hardware tests (mship-handle-test) leave their result.
pub const HANDLE_TESTS: &str = "/var/lib/mothership/handle-tests.json";

/// The hardware tests' result: `{"time": <unix seconds>, "classes": [{"class": "display", "result": "fail", "text": "..."}]}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HandleTests {
    /// when they ran (unix seconds)
    pub time: u64,
    pub classes: Vec<ClassTest>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClassTest {
    /// the contract's class: "display", "wifi", ...
    pub class: String,
    pub result: TestResult,
    /// what failed, why it isn't here, what a person has to do
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestResult {
    Pass,
    Fail,
    NotHere,
    /// a person or equipment is needed
    Manual,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Where `mship-handle-test --vm` leaves its results: VM (directory name) -> [`VmTests`].
pub const VM_TESTS: &str = "/var/lib/mothership/vm-tests.json";

/// One VM's hardware test on this phone. It holds for the package and the release it was made with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VmTests {
    pub time: u64,
    /// mothershipOS's
    pub release: String,
    /// the VM's package (crate::installed::Record)
    pub version: String,
    pub digest: String,
    /// hardware group (or a thing only a person can try) -> result
    pub groups: BTreeMap<String, VmTest>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VmTest {
    pub result: TestResult,
    pub text: String,
    /// when a person tried what `text` asks for, and it worked (unix time; 0: nobody has)
    pub confirmed: u64,
}

pub fn vm_tests_from(p: &Path) -> BTreeMap<String, VmTests> {
    std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

impl VmTests {
    /// For the VM's page, the store and `mship handles`: what is known of this package on this phone.
    pub fn label(tests: Option<&VmTests>, digest: &str, release: &str) -> String {
        let Some(t) = tests.filter(|t| t.time != 0 && t.digest == digest && t.release == release) else {
            return "not tested on this phone".into();
        };
        let names = |f: &dyn Fn(&VmTest) -> bool| t.groups.iter().filter(|(_, g)| f(g)).map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ");
        let failed = names(&|g| g.result == TestResult::Fail);
        let open = names(&|g| g.result == TestResult::Unknown || g.result == TestResult::Manual && g.confirmed == 0);
        match (failed.is_empty(), open.is_empty()) {
            (false, _) => format!("tested on this phone, doesn't work: {failed}"),
            (_, false) => format!("tested on this phone, not tried by a person yet: {open}"),
            _ => "tested on this phone".into(),
        }
    }
}

/// [`VmTests::label`] of an installed VM.
pub fn vm_label(vm: &str) -> String {
    let digest = crate::installed::load(vm).map(|r| r.digest).unwrap_or_default();
    VmTests::label(vm_tests_from(Path::new(VM_TESTS)).get(vm), &digest, crate::RELEASE)
}

impl Report {
    pub fn count(&self, s: State) -> usize {
        self.items.iter().filter(|i| i.state == s).count()
    }

    /// Hardware tests that failed.
    pub fn failed_tests(&self) -> impl Iterator<Item = &ClassTest> {
        self.tests.iter().flat_map(|t| &t.classes).filter(|c| c.result == TestResult::Fail)
    }

    pub fn blocking(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| i.blocks)
    }

    /// The problems of an area, what blocks first.
    pub fn problems(&self, area: &str) -> Vec<&Item> {
        let mut v: Vec<&Item> = self.items.iter().filter(|i| i.area == area && i.state == State::Missing).collect();
        v.sort_by_key(|i| !i.blocks);
        v
    }

    /// What is missing for an installed VM (to start it and to give it the hardware it asks for).
    pub fn for_vm(&self, vm: &str) -> Vec<&Item> {
        let mut v: Vec<&Item> = self.items.iter().filter(|i| i.state == State::Missing && i.vms.iter().any(|x| x == vm)).collect();
        v.sort_by_key(|i| !i.blocks);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_is_for_one_package_and_release() {
        let t = |result, confirmed| VmTest { result, confirmed, ..VmTest::default() };
        let mut v = VmTests { time: 5, release: "1".into(), digest: "a".into(), groups: BTreeMap::from([("wifi-2g".into(), t(TestResult::Pass, 0)), ("location".into(), t(TestResult::NotHere, 0))]), ..VmTests::default() };
        let label = |v: &VmTests, d: &str, r: &str| VmTests::label(Some(v), d, r);
        assert_eq!(label(&v, "a", "1"), "tested on this phone");
        for l in [label(&v, "b", "1"), label(&v, "a", "2"), VmTests::label(None, "a", "1")] {
            assert_eq!(l, "not tested on this phone");
        }
        v.groups.insert("wifi-join".into(), t(TestResult::Manual, 0));
        assert!(label(&v, "a", "1").ends_with("wifi-join"));
        v.groups.insert("wifi-join".into(), t(TestResult::Manual, 9));
        assert_eq!(label(&v, "a", "1"), "tested on this phone");
        v.groups.insert("usb".into(), t(TestResult::Fail, 0));
        assert!(label(&v, "a", "1").contains("doesn't work: usb"));
    }
}
