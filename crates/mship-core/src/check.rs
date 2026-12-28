//! The self check's result (`check.run`): whether everything needed to install and run VMs and to give them hardware is
//! there. The checks themselves: mship-check.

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
