//! The user's settings for a VM: its memory limit in `config/vms/<id>.json`, its name in `config/vm-names.json` (see
//! [`crate::vmdata::USER_NAMES`]). Not in the VM's folder, which is its package's; gone with the VM
//! ([`crate::vmdata::PLACES`], [`crate::vmdata::MAPS`]). `root` is the phone's / (a test has its own).
//!
//! Also the name to show for a VM ([`shown_name`]) and what a new one may be ([`check_name`]).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::vmdata;

const DIR: &str = "/var/lib/mothership/config/vms";

/// The most characters of a VM's name.
pub const NAME_MAX: usize = 40;

/// VMs whose vm.json has no name
const NAMES: &[(&str, &str)] = &[
    ("ubuntu-touch-2004", "Ubuntu Touch 20.04"),
    ("ubuntu-touch-2404", "Ubuntu Touch 24.04"),
    ("ubuntu-touch", "Ubuntu Touch 26.04 (dev)"),
];

pub fn file(root: &Path, vm: &str) -> PathBuf {
    vmdata::at(root, DIR).join(format!("{vm}.json"))
}

fn names(root: &Path) -> PathBuf {
    vmdata::at(root, vmdata::USER_NAMES)
}

fn read(file: &Path) -> BTreeMap<String, Value> {
    std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Whole or not at all, one writer at a time; what else is in the file stays.
fn change(file: &Path, f: impl FnOnce(&mut BTreeMap<String, Value>)) -> io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    vmdata::change(file, None, f)
}

fn set(file: &Path, key: &str, value: Option<Value>) -> io::Result<()> {
    change(file, |m| match value {
        Some(v) => drop(m.insert(key.into(), v)),
        None => drop(m.remove(key)),
    })
}

/// The most RAM the user gives the VM (MB); None: no limit of the user's.
pub fn memory_limit(root: &Path, vm: &str) -> Option<u64> {
    read(&file(root, vm)).get("memory_mb")?.as_u64()
}

pub fn set_memory_limit(root: &Path, vm: &str, mb: Option<u64>) -> io::Result<()> {
    set(&file(root, vm), "memory_mb", mb.map(Value::from))
}

/// The name the user gave the VM ([`clean`]: one stored before, or by hand, may not be). Without an entry of the names
/// it may be `name` in the settings file, where it was kept before; an entry wins, also an empty one.
pub fn user_name(root: &Path, vm: &str) -> Option<String> {
    let name = read(&names(root)).remove(vm).or_else(|| read(&file(root, vm)).remove("name"))?;
    name.as_str().map(clean).filter(|n| !n.is_empty())
}

/// `name` as [`check_name`] made it; None: the package's again (an empty entry, which says so).
pub fn set_name(root: &Path, vm: &str, name: Option<&str>) -> io::Result<()> {
    set(&names(root), vm, Some(Value::from(name.unwrap_or(""))))
}

/// The settings of `from` are `to`'s too (a VM that gets another id).
pub fn copy(root: &Path, from: &str, to: &str) -> io::Result<()> {
    let old = read(&file(root, from));
    if !old.is_empty() {
        change(&file(root, to), |m| m.extend(old))?;
    }
    set(&names(root), to, read(&names(root)).remove(from))
}

/// The settings of `vm` are gone (they are another id's now).
pub fn forget(root: &Path, vm: &str) -> io::Result<()> {
    set(&names(root), vm, None)?;
    match std::fs::remove_file(file(root, vm)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Takes no room, or shows nothing: format characters (soft hyphen, zero width, direction marks, tags), variant
/// selectors and the letters that are blank. As the home screen's font::clean drops them, and more.
fn unseen(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{890}'..='\u{891}' | '\u{8e2}'
        | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}'
        | '\u{110bd}' | '\u{110cd}' | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..='\u{e0fff}')
}

/// A name as it is seen: without what can't be, each run of white space (any of Unicode's) one space, none at the ends.
/// Empty if nothing is left to see (an accent with no letter isn't).
fn clean(name: &str) -> String {
    let seen: String = name.chars().filter(|c| !unseen(*c) && (c.is_whitespace() || !c.is_control())).collect();
    let name = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().all(|c| c == ' ' || ('\u{300}'..='\u{36f}').contains(&c)) { String::new() } else { name }
}

/// What the VM is called without a name of the user's. `package`: its vm.json's "name".
pub fn package_name(vm: &str, package: Option<&str>) -> String {
    let known = || NAMES.iter().find(|(id, _)| *id == vm).map(|(_, n)| n.to_string());
    package.map(clean).filter(|n| !n.is_empty()).or_else(known).unwrap_or_else(|| vm.into())
}

/// The name to show for a VM: the user's, else the package's. (The id is what everything else goes by.)
pub fn shown_name(root: &Path, vm: &str, package: Option<&str>) -> String {
    user_name(root, vm).unwrap_or_else(|| package_name(vm, package))
}

/// A name the user typed, for a VM whose package calls it `package`: what to keep (None: the package's name again), or
/// why not, as a sentence for the user. `others`: what the other VMs are called; two of one name can't be told apart.
pub fn check_name(typed: &str, package: &str, others: &[String]) -> Result<Option<String>, String> {
    if typed.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return Err("A name can't have control characters.".into());
    }
    if typed.trim().is_empty() {
        return Ok(None);
    }
    let name = clean(typed);
    if name.is_empty() {
        return Err("A name needs something that can be seen.".into());
    }
    if name == clean(package) {
        return Ok(None);
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("A name can have {NAME_MAX} characters at most."));
    }
    if others.iter().any(|o| clean(o).to_lowercase() == name.to_lowercase()) {
        return Err(format!("Another VM is called {name} already."));
    }
    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_keeps_the_others() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        set_name(r, "a", None).unwrap();
        assert!(!file(r, "a").exists(), "nothing to say, no file");
        set_memory_limit(r, "a", Some(2048)).unwrap();
        change(&file(r, "a"), |m| drop(m.insert("later".into(), true.into()))).unwrap();
        set_name(r, "a", Some("Work")).unwrap();
        assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (Some(2048), Some("Work")));
        set_memory_limit(r, "a", None).unwrap();
        assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (None, Some("Work")));
        set_name(r, "a", None).unwrap();
        assert_eq!(read(&file(r, "a")), BTreeMap::from([("later".to_string(), Value::from(true))]));
    }

    #[test]
    fn an_older_mothershipd_that_writes_the_memory_limit_keeps_the_name() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        set_name(r, "a", Some("Work")).unwrap();
        set_memory_limit(r, "a", Some(1024)).unwrap();
        // what it writes, byte for byte: the file anew, with the limit or null
        for (written, limit) in [("{\"memory_mb\":2048}\n", Some(2048)), ("{\"memory_mb\":null}\n", None)] {
            std::fs::write(file(r, "a"), written).unwrap();
            assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (limit, Some("Work")));
        }
        set_memory_limit(r, "a", Some(512)).unwrap();
        assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (Some(512), Some("Work")));
    }

    #[test]
    fn a_name_in_the_settings_file_is_read_until_the_names_say_otherwise() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(file(r, "a").parent().unwrap()).unwrap();
        std::fs::write(file(r, "a"), r#"{"memory_mb": 2048, "name": "Old"}"#).unwrap();
        assert_eq!(user_name(r, "a").as_deref(), Some("Old"));
        set_name(r, "a", Some("New")).unwrap();
        assert_eq!(user_name(r, "a").as_deref(), Some("New"));
        // the package's name again: the old field stays in its file and stays unread
        set_name(r, "a", None).unwrap();
        assert_eq!((user_name(r, "a"), memory_limit(r, "a")), (None, Some(2048)));
        assert!(std::fs::read_to_string(file(r, "a")).unwrap().contains("Old"));
    }

    #[test]
    fn two_writers_lose_nothing() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::thread::scope(|s| {
            s.spawn(|| (1..=100).for_each(|i| set_memory_limit(r, "a", Some(i)).unwrap()));
            s.spawn(|| (1..=100).for_each(|i| set_name(r, "a", Some(&i.to_string())).unwrap()));
        });
        assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (Some(100), Some("100")));
    }

    #[test]
    fn a_vm_with_another_id_keeps_them() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        copy(r, "old", "new").unwrap();
        assert!(!file(r, "new").exists());
        set_name(r, "old", Some("Work")).unwrap();
        set_memory_limit(r, "old", Some(1024)).unwrap();
        copy(r, "old", "new").unwrap();
        assert_eq!((memory_limit(r, "new"), user_name(r, "new").as_deref()), (Some(1024), Some("Work")));
        forget(r, "old").unwrap();
        assert_eq!((memory_limit(r, "old"), user_name(r, "old"), file(r, "old").exists()), (None, None, false));
        assert_eq!(user_name(r, "new").as_deref(), Some("Work"));
    }

    #[test]
    fn the_users_name_comes_first() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        assert_eq!(shown_name(r, "pixelos", Some("PixelOS")), "PixelOS");
        assert_eq!(shown_name(r, "ubuntu-touch-2404", None), "Ubuntu Touch 24.04");
        assert_eq!(shown_name(r, "other", None), "other");
        set_name(r, "pixelos", Some("Work")).unwrap();
        assert_eq!(shown_name(r, "pixelos", Some("PixelOS 17")), "Work");
    }

    #[test]
    fn what_cant_be_seen_doesnt_count() {
        let others = ["Ubu\u{ad}ntu".to_string()];
        let check = |s: &str| check_name(s, "Pixel\u{200b}OS", &others);
        for blank in ["\u{200b}", "\u{202e} \u{2066}", "\u{3164}", "\u{301}", "\u{e0041}\u{feff}"] {
            assert!(check(blank).is_err_and(|e| e.contains("seen")), "{blank:?}");
        }
        assert_eq!(check("\u{a0}\u{3000}"), Ok(None));
        assert!(check("Ubuntu\u{200b}").is_err_and(|e| e.contains("Another VM")));
        assert_eq!(check("\u{202e}Wo\u{200d}rk\u{3000}\u{200b} phone"), Ok(Some("Work phone".into())));
        assert_eq!(check("Pixel\u{2060}OS"), Ok(None));
        assert!(check(&format!("{}\u{200b}", "a".repeat(NAME_MAX))).is_ok());
    }

    #[test]
    fn a_stored_name_is_shown_clean() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        set_name(r, "a", Some("\u{202e}Work\u{200b}")).unwrap();
        assert_eq!(shown_name(r, "a", Some("A")), "Work");
        set_name(r, "a", Some("\u{200b}")).unwrap();
        assert_eq!(shown_name(r, "a", Some("A\u{200b}")), "A");
        assert_eq!(shown_name(r, "a", Some("\u{200b}")), "a");
    }

    #[test]
    fn what_a_name_may_be() {
        let others = ["Ubuntu".to_string()];
        let check = |s: &str| check_name(s, "PixelOS", &others);
        assert_eq!(check("  My \t work\n phone "), Ok(Some("My work phone".into())));
        assert_eq!(check("   "), Ok(None));
        assert_eq!(check(" PixelOS "), Ok(None));
        assert_eq!(check("pixelos"), Ok(Some("pixelos".into())));
        assert!(check("a\u{7}b").is_err_and(|e| e.contains("control")));
        assert!(check(&"ä".repeat(NAME_MAX)).is_ok());
        assert!(check(&"ä".repeat(NAME_MAX + 1)).is_err_and(|e| e.contains("40 characters")));
        assert!(check("ubuntu").is_err_and(|e| e.contains("Another VM")));
        // back to the package's name, whatever the others are called
        assert_eq!(check_name("Ubuntu", "Ubuntu", &others), Ok(None));
    }
}
