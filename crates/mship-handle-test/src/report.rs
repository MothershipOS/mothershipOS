//! What a run leaves behind, and prints.
//!
//! - `/var/lib/mothership/handle-tests.json` (mship_core::check::HandleTests): one entry per contract class, for the Self
//!   check page.
//! - `/var/lib/mothership/handle-tests-detail.json` ([`Detail`]): every case. A run replaces the results of the cases it
//!   ran and keeps the others with their own time, so testing one class doesn't forget the rest.
//!
//! ```json
//! {"schema": 1, "release": "2026.1", "phone": "Xiaomi Mi MIX 2S", "time": 1798480000, "took_ms": 61234,
//!  "stopped": "",
//!  "cases": [{"class": "display", "level": "data", "case": "a pattern reaches the panel", "loses": "the VM's picture",
//!             "result": "pass | fail | not_here | manual | not_run", "text": "...", "look_at": "...",
//!             "at": 1798479990, "ms": 2100, "own": true}]}
//! ```

use std::collections::BTreeSet;
use std::path::Path;

use mship_core::check::{ClassTest, HandleTests, TestResult};
use serde::{Deserialize, Serialize};

use crate::{Level, Outcome};

pub const SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    NotHere,
    Manual,
    /// not tried, or not in this run
    #[default]
    #[serde(other)]
    NotRun,
}

/// One case's latest result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub class: String,
    pub level: String,
    pub case: String,
    /// what a user loses when it fails
    pub loses: String,
    pub result: Verdict,
    /// the evidence, expected against measured, why it isn't here, what to do, why it didn't run
    pub text: String,
    /// where to look (failures)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub look_at: String,
    /// unix time; 0: not in this run
    pub at: u64,
    pub ms: u64,
    /// one of the class's own cases (else one every handle gets)
    pub own: bool,
}

impl Row {
    pub fn same(&self, o: &Row) -> bool {
        self.class == o.class && self.level == o.level && self.case == o.case
    }

    pub fn set(&mut self, o: Outcome) {
        self.look_at.clear();
        (self.result, self.text) = match o {
            Outcome::Pass { evidence } => (Verdict::Pass, evidence),
            Outcome::Fail { what, look_at } => {
                self.look_at = look_at;
                (Verdict::Fail, what)
            }
            Outcome::NotHere { why } => (Verdict::NotHere, why),
            Outcome::Manual { todo } => (Verdict::Manual, todo),
        };
    }

    pub fn not_run(&mut self, why: &str) {
        (self.result, self.text) = (Verdict::NotRun, why.into());
        self.look_at.clear();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Detail {
    pub schema: u32,
    pub release: String,
    pub phone: String,
    pub time: u64,
    pub took_ms: u64,
    /// why the run ended early or left a level out ("" = it did everything asked)
    pub stopped: String,
    pub cases: Vec<Row>,
}

pub fn level(l: Level) -> &'static str {
    match l {
        Level::Host => "host",
        Level::Data => "data",
        Level::Lifecycle => "lifecycle",
    }
}

/// A class's one result: its worst case. Passing takes data that went through (one of the class's own Data cases): the
/// host side alone, or a case that didn't run, never reads as a pass.
pub fn class_result(class: &str, rows: &[Row], no_data: Option<&str>) -> ClassTest {
    let mine: Vec<&Row> = rows.iter().filter(|r| r.class == class).collect();
    let of = |v: Verdict| mine.iter().copied().filter(move |r| r.result == v).collect::<Vec<_>>();
    let entry = |result, text: String| ClassTest { class: class.into(), result, text };
    let many = |v: &[&Row], text: String| if v.len() > 1 { format!("{text} (and {} more)", v.len() - 1) } else { text };
    let fail = of(Verdict::Fail);
    if let Some(r) = fail.first() {
        return entry(TestResult::Fail, many(&fail, format!("{}: {}", r.case, r.text)));
    }
    let data: Vec<&Row> = mine.iter().copied().filter(|r| r.own && r.level == "data").collect();
    if !data.is_empty() && data.iter().all(|r| r.result == Verdict::NotHere) {
        return entry(TestResult::NotHere, data[0].text.clone());
    }
    let left = of(Verdict::NotRun);
    if let Some(r) = left.first() {
        return entry(TestResult::Unknown, many(&left, format!("not tested: {}: {}", r.case, r.text)));
    }
    let manual = of(Verdict::Manual);
    if let Some(r) = manual.first() {
        return entry(TestResult::Manual, many(&manual, r.text.clone()));
    }
    if let Some(r) = data.iter().find(|r| r.result == Verdict::Pass) {
        return entry(TestResult::Pass, r.text.clone());
    }
    match (of(Verdict::Pass).is_empty(), of(Verdict::NotHere).first(), no_data) {
        (true, Some(r), _) => entry(TestResult::NotHere, r.text.clone()),
        (_, _, Some(why)) => entry(TestResult::Unknown, format!("its data isn't tested: {why}")),
        _ => entry(TestResult::Unknown, "its data isn't tested".into()),
    }
}

pub fn summary(time: u64, rows: &[Row]) -> HandleTests {
    let classes = crate::classes::all();
    HandleTests { time, classes: classes.iter().map(|(c, _)| class_result(c, rows, crate::coverage::no_data(c))).collect() }
}

pub fn load(p: &Path) -> Detail {
    std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// `now`'s rows, those not in this run (`at` 0) with their earlier result if they have one. Cases that no longer exist go.
pub fn merge(now: Vec<Row>, before: &Detail) -> Vec<Row> {
    now.into_iter()
        .map(|r| match before.cases.iter().find(|o| o.same(&r)) {
            Some(o) if r.at == 0 && o.result != Verdict::NotRun => o.clone(),
            _ => r,
        })
        .collect()
}

pub fn save(p: &Path, v: &impl Serialize) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?; // the shell reads it
    std::fs::rename(tmp, p)
}

/// For people: problems first, then what needs a person, what didn't run, what isn't here, what works.
pub fn print(d: &Detail) -> String {
    use std::fmt::Write;
    let mut o = String::new();
    let of = |v: Verdict| d.cases.iter().filter(move |r| r.result == v);
    for r in of(Verdict::Fail) {
        let _ = writeln!(o, "FAIL  {} › {} [{}]\n      {}", r.class, r.case, r.level, r.text.replace('\n', "\n      "));
        if !r.loses.is_empty() {
            let _ = writeln!(o, "      without it: {}", r.loses);
        }
        if !r.look_at.is_empty() {
            let _ = writeln!(o, "      look at: {}", r.look_at);
        }
    }
    for r in of(Verdict::Manual) {
        let _ = writeln!(o, "TO DO {} › {}: {}", r.class, r.case, r.text);
    }
    // the same reason once
    let whys: BTreeSet<&str> = of(Verdict::NotRun).map(|r| r.text.as_str()).collect();
    for w in whys {
        let n: Vec<&Row> = of(Verdict::NotRun).filter(|r| r.text == w).collect();
        let classes: BTreeSet<&str> = n.iter().map(|r| r.class.as_str()).collect();
        let _ = writeln!(o, "NOT RUN {} of {}: {w}", if n.len() == 1 { "1 case".into() } else { format!("{} cases", n.len()) },
            classes.into_iter().collect::<Vec<_>>().join(", "));
    }
    for r in of(Verdict::NotHere) {
        let _ = writeln!(o, "none  {} › {}: {}", r.class, r.case, r.text);
    }
    for r in of(Verdict::Pass) {
        let _ = writeln!(o, "ok    {} › {} [{}]: {}", r.class, r.case, r.level, r.text);
    }
    let n = |v| of(v).count();
    let _ = writeln!(o, "\n{} failed, {} for a person, {} not run, {} not on this phone, {} ok ({} s)", n(Verdict::Fail), n(Verdict::Manual),
        n(Verdict::NotRun), n(Verdict::NotHere), n(Verdict::Pass), d.took_ms / 1000);
    if !d.stopped.is_empty() {
        let _ = writeln!(o, "{}", d.stopped);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(level: &str, own: bool, result: Verdict) -> Row {
        Row { class: "x".into(), level: level.into(), case: format!("{level} {result:?}"), own, result, text: format!("t-{result:?}"), at: 5, ..Row::default() }
    }

    #[test]
    fn the_worst_case_counts_and_nothing_untested_passes() {
        use Verdict::*;
        let r = |rows: &[Row]| class_result("x", rows, None).result;
        let (pass, slot) = (row("data", true, Pass), row("data", false, Pass));
        assert_eq!(r(&[pass.clone(), row("host", true, Manual), row("lifecycle", false, Fail)]), TestResult::Fail);
        assert_eq!(r(&[pass.clone(), row("host", true, Manual)]), TestResult::Manual);
        assert_eq!(r(&[pass.clone(), row("lifecycle", false, NotRun), row("host", true, Manual)]), TestResult::Unknown);
        assert_eq!(r(&[pass.clone(), row("host", true, NotHere)]), TestResult::Pass);
        assert_eq!(r(&[slot.clone(), row("host", true, Pass)]), TestResult::Unknown); // no data went through
        assert_eq!(r(&[slot, row("data", true, NotHere)]), TestResult::NotHere);
        assert_eq!(r(&[row("host", false, NotHere)]), TestResult::NotHere);
        assert_eq!(r(&[]), TestResult::Unknown);
        assert!(class_result("x", &[row("host", true, Fail), row("data", true, Fail)], None).text.ends_with("(and 1 more)"));
    }

    #[test]
    fn a_partial_run_keeps_the_rest() {
        let old = Detail { cases: vec![row("data", true, Verdict::Pass), Row { case: "gone".into(), ..row("host", true, Verdict::Fail) }], ..Detail::default() };
        let mut left = old.cases[0].clone();
        left.not_run("not asked for");
        left.at = 0;
        assert_eq!(merge(vec![left.clone()], &old), vec![old.cases[0].clone()]);
        left.at = 9; // in this run, and not reached: the old pass doesn't stand
        assert_eq!(merge(vec![left.clone()], &old), vec![left]);
    }

    #[test]
    fn nothing_run_is_unknown() {
        let j = serde_json::to_value(summary(7, &[])).unwrap();
        assert_eq!(j["time"], 7);
        assert!(j["classes"].as_array().unwrap().iter().all(|c| c["result"] == "unknown"));
    }

    #[test]
    fn problems_come_first() {
        let d = Detail { cases: vec![row("data", true, Verdict::Pass), row("data", true, Verdict::NotRun), row("host", true, Verdict::Fail)], ..Detail::default() };
        let s = print(&d);
        assert!(s.starts_with("FAIL  x › host Fail"), "{s}");
        assert!(s.contains("NOT RUN 1 case of x"));
    }
}
