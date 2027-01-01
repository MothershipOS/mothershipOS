//! The user's settings for a VM, `config/vms/<id>.json`: its name and its memory limit. Not in the VM's folder, which is
//! its package's; gone with the VM ([`crate::vmdata::PLACES`]). `root` is the phone's / (a test has its own).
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

fn read(root: &Path, vm: &str) -> BTreeMap<String, Value> {
    std::fs::read_to_string(file(root, vm)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// Whole or not at all, one writer at a time; what else is in the file stays.
fn change(root: &Path, vm: &str, f: impl FnOnce(&mut BTreeMap<String, Value>)) -> io::Result<()> {
    std::fs::create_dir_all(vmdata::at(root, DIR))?;
    vmdata::change(&file(root, vm), None, f)
}

fn set(root: &Path, vm: &str, key: &str, value: Option<Value>) -> io::Result<()> {
    change(root, vm, |m| match value {
        Some(v) => drop(m.insert(key.into(), v)),
        None => drop(m.remove(key)),
    })
}

/// The most RAM the user gives the VM (MB); None: no limit of the user's.
pub fn memory_limit(root: &Path, vm: &str) -> Option<u64> {
    read(root, vm).get("memory_mb")?.as_u64()
}

pub fn set_memory_limit(root: &Path, vm: &str, mb: Option<u64>) -> io::Result<()> {
    set(root, vm, "memory_mb", mb.map(Value::from))
}

/// The name the user gave the VM.
pub fn user_name(root: &Path, vm: &str) -> Option<String> {
    read(root, vm).get("name")?.as_str().filter(|n| !n.is_empty()).map(String::from)
}

/// `name` as [`check_name`] made it; None: the package's again.
pub fn set_name(root: &Path, vm: &str, name: Option<&str>) -> io::Result<()> {
    set(root, vm, "name", name.map(Value::from))
}

/// The settings of `from` are `to`'s too (a VM that gets another id).
pub fn copy(root: &Path, from: &str, to: &str) -> io::Result<()> {
    let old = read(root, from);
    if old.is_empty() {
        return Ok(());
    }
    change(root, to, |m| m.extend(old))
}

/// What the VM is called without a name of the user's. `package`: its vm.json's "name".
pub fn package_name(vm: &str, package: Option<&str>) -> String {
    package.or_else(|| NAMES.iter().find(|(id, _)| *id == vm).map(|(_, n)| *n)).unwrap_or(vm).into()
}

/// The name to show for a VM: the user's, else the package's. (The id is what everything else goes by.)
pub fn shown_name(root: &Path, vm: &str, package: Option<&str>) -> String {
    user_name(root, vm).unwrap_or_else(|| package_name(vm, package))
}

/// A name the user typed, for a VM whose package calls it `package`: what to keep (None: the package's name again), or
/// why not, as a sentence for the user. `others`: what the other VMs are called; two of one name can't be told apart.
pub fn check_name(typed: &str, package: &str, others: &[String]) -> Result<Option<String>, String> {
    let name = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().any(char::is_control) {
        return Err("A name can't have control characters.".into());
    }
    if name.is_empty() || name == package {
        return Ok(None);
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("A name can have {NAME_MAX} characters at most."));
    }
    if others.iter().any(|o| o.to_lowercase() == name.to_lowercase()) {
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
        change(r, "a", |m| drop(m.insert("later".into(), true.into()))).unwrap();
        set_name(r, "a", Some("Work")).unwrap();
        assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (Some(2048), Some("Work")));
        set_memory_limit(r, "a", None).unwrap();
        assert_eq!((memory_limit(r, "a"), user_name(r, "a").as_deref()), (None, Some("Work")));
        set_name(r, "a", None).unwrap();
        assert_eq!(read(r, "a"), BTreeMap::from([("later".to_string(), Value::from(true))]));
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
        assert_eq!(read(r, "new"), read(r, "old"));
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
