//! Which classes have no Data case, and why. Everything else in docs/contracts must have one: `cargo test` fails for a
//! contract without a class here, a class without cases, and a reason that has become untrue.

/// (class, why no test sends its data through)
const NO_DATA: &[(&str, &str)] = &[];

pub fn no_data(class: &str) -> Option<&'static str> {
    NO_DATA.iter().find(|(c, _)| *c == class).map(|(_, w)| *w)
}

/// What is missing, for `contracts` (the classes docs/contracts has) and `classes` (name, cases, Data cases).
#[cfg(test)]
fn gaps(contracts: &[String], classes: &[(&str, usize, usize)], reason: impl Fn(&str) -> Option<&'static str>) -> Vec<String> {
    let mut out = vec![];
    for c in contracts.iter().filter(|c| !classes.iter().any(|(n, ..)| n == c)) {
        out.push(format!("docs/contracts has mship.{c}, classes/mod.rs doesn't"));
    }
    for (c, cases, data) in classes {
        if !contracts.iter().any(|x| x == c) {
            out.push(format!("{c}: no contract in docs/contracts"));
        }
        match (cases, data, reason(c)) {
            (0, ..) => out.push(format!("{c}: nobody wrote cases (src/classes/)")),
            (_, 0, None) => out.push(format!("{c}: no Data case, and no reason in coverage.rs")),
            (_, 0, Some(w)) if w.len() < 20 => out.push(format!("{c}: {w:?} is no reason")),
            (_, 1.., Some(_)) => out.push(format!("{c}: has a Data case: take it out of NO_DATA")),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Level;

    fn contracts() -> Vec<String> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/contracts");
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten()
            .filter_map(|e| e.file_name().to_str()?.strip_prefix("mship.")?.strip_suffix(".md")?.rsplit_once('-').map(|(c, _)| c.to_string()))
            .collect();
        v.sort();
        v.dedup();
        assert!(v.len() > 10, "{dir}: {v:?}");
        v
    }

    #[test]
    fn every_contract_is_tested() {
        let all = crate::classes::all();
        let classes: Vec<_> = all.iter().map(|(c, v)| (*c, v.len(), v.iter().filter(|c| c.level == Level::Data).count())).collect();
        let g = gaps(&contracts(), &classes, no_data);
        assert!(g.is_empty(), "\n{}", g.join("\n"));
    }

    #[test]
    fn cases_can_be_told_apart() {
        for (class, cases) in crate::classes::all() {
            for (i, c) in cases.iter().enumerate() {
                assert!(!c.name.is_empty() && !c.what.is_empty(), "{class}: a case without a name or without what a user loses");
                assert!(!cases[..i].iter().any(|o| o.name == c.name && o.level == c.level), "{class}: two cases {:?}", c.name);
            }
        }
    }

    #[test]
    fn gaps_are_found() {
        let c = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let why = |_: &str| Some("a reason that is long enough");
        assert!(gaps(&c(&["a"]), &[("a", 2, 1)], |_| None).is_empty());
        assert_eq!(gaps(&c(&["a", "new"]), &[("a", 2, 1)], |_| None).len(), 1);
        assert_eq!(gaps(&c(&["a"]), &[("a", 0, 0)], why).len(), 1);
        assert_eq!(gaps(&c(&["a"]), &[("a", 2, 0)], |_| None).len(), 1);
        assert!(gaps(&c(&["a"]), &[("a", 2, 0)], why).is_empty());
        assert_eq!(gaps(&c(&["a"]), &[("a", 2, 1)], why).len(), 1);
    }
}
