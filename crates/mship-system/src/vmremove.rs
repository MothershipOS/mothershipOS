//! `vm-remove <id>`: a VM gone for good: its folder and everything else the phone keeps for it
//! (mship_core::vmdata). `vm-remove`: the removals finished that were cut off (mothershipd, at its start).
//!
//! First the VM's folder is moved out of the VMs' (one rename: before it the VM is whole, after it there is none). Then
//! the rest of it is removed, its files last, so what is still in vmdata::REMOVING is what a power loss left to do. An
//! install of the same VM finishes that first, too.
//!
//! The session user owns the folder, root removes it: no link in it is followed (std's remove_dir_all), and nothing
//! that is mounted in it is entered.

use std::path::Path;

use mship_core::vmdata::{self, MAPS, REMOVING, VMS, at};
use mship_core::vmm;
use serde_json::Value;

use crate::Res;

/// Its launcher runs, or a crosvm it left behind.
fn running(dir: &Path) -> bool {
    vmm::launcher(dir).is_some() || !vmm::of(dir).is_empty()
}

pub fn remove(id: &str) -> Res<()> {
    let freed = remove_in(Path::new("/"), id, &running)?;
    println!("{id}: removed, {} came free", vmdata::size_text(freed));
    Ok(())
}

fn remove_in(root: &Path, id: &str, running: &dyn Fn(&Path) -> bool) -> Res<u64> {
    let _lock = vmdata::lock(root, id)?;
    let (dir, gone) = (at(root, VMS).join(id), at(root, REMOVING).join(id));
    let there = std::fs::symlink_metadata(&dir).ok();
    if there.as_ref().is_some_and(|m| !m.is_dir()) {
        return Err(format!("{}: not a folder", dir.display()));
    }
    if there.is_none() && !gone.exists() && vmdata::places(root, id).is_empty() {
        return Err(format!("there is no VM {id}"));
    }
    if running(&dir) {
        return Err(format!("{id} is running; stop it first"));
    }
    not_mounted(&dir)?;
    let freed = vmdata::size(root, id);
    finish(root, id)?; // an earlier one of this id
    let e = |e: std::io::Error| format!("{}: {e}", gone.display());
    std::fs::create_dir_all(at(root, REMOVING)).map_err(e)?;
    if there.is_some() { std::fs::rename(&dir, &gone) } else { std::fs::create_dir(&gone) }.map_err(e)?;
    // on the disk before anything of it goes
    for d in [REMOVING, VMS] {
        let _ = std::fs::File::open(at(root, d)).and_then(|d| d.sync_all());
    }
    finish(root, id).map_err(|e| format!("{e}. {id} is no longer a VM; the rest of it is removed at the next start"))?;
    Ok(freed)
}

/// The rest of a removal that has begun, if one has. The caller holds the VM's lock.
pub fn finish(root: &Path, id: &str) -> Res<()> {
    let gone = at(root, REMOVING).join(id);
    if !gone.exists() {
        return Ok(());
    }
    not_mounted(&gone)?;
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    for p in vmdata::places(root, id) {
        if p.is_dir() && !p.is_symlink() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }.map_err(|x| e(&p, x))?;
    }
    for (file, by_value) in MAPS {
        let file = at(root, file);
        if file.exists() {
            vmdata::change(&file, None, |m| m.retain(|k, v: &mut Value| if *by_value { !names(v, id) } else { k != id })).map_err(|x| e(&file, x))?;
        }
    }
    std::fs::remove_dir_all(&gone).map_err(|x| e(&gone, x))
}

/// Does this value of vmdata::HARDWARE name the VM (its id, or its folder's path)?
fn names(v: &Value, id: &str) -> bool {
    v.as_str().is_some_and(|v| v == id || v.strip_prefix(VMS).and_then(|r| r.strip_prefix('/')) == Some(id))
}

/// Removals that were cut off, all of them.
pub fn finish_all() -> Res<()> {
    finish_all_in(Path::new("/"))
}

fn finish_all_in(root: &Path) -> Res<()> {
    let mut wrong = vec![];
    for id in std::fs::read_dir(at(root, REMOVING)).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()) {
        match vmdata::lock(root, &id).and_then(|_lock| finish(root, &id)) {
            Ok(()) => println!("{id}: its removal is finished"),
            Err(e) => wrong.push(e),
        }
    }
    if wrong.is_empty() { Ok(()) } else { Err(wrong.join("; ")) }
}

/// Something mounted in a VM's folder (a developer's chroot) would be emptied with it.
fn not_mounted(dir: &Path) -> Res<()> {
    let dir = dir.canonicalize().unwrap_or(dir.to_path_buf());
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").map_err(|e| format!("/proc/self/mountinfo: {e}"))?;
    match mounted(&mounts, &dir) {
        Some(m) => Err(format!("{m} is mounted: unmount it first")),
        None => Ok(()),
    }
}

fn mounted<'a>(mountinfo: &'a str, dir: &Path) -> Option<&'a str> {
    mountinfo.lines().filter_map(|l| l.split(' ').nth(4)).find(|m| Path::new(m).starts_with(dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_core::vmconf::user_name;
    use mship_core::vmdata::{HARDWARE, PLACES, USER_NAMES};
    use std::path::PathBuf;

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// A phone with the VMs `a` and `a-2`, each with something in every place there is.
    fn phone(name: &str) -> Tmp {
        let t = std::env::temp_dir().join(format!("vmremove-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        for vm in ["a", "a-2"] {
            put(&at(&t, VMS).join(vm).join("vm.json"), "{}");
            put(&at(&t, VMS).join(vm).join("sub/disk.img"), "data");
            for p in PLACES {
                let p = p.replace("{vm}", vm);
                put(&at(&t, &if p.ends_with('/') { format!("{p}0.db") } else { p }), "x");
            }
        }
        put(&at(&t, HARDWARE), &format!(r#"{{"cameras": "a", "usb": "{VMS}/a", "location": "a-2", "speaker": "host"}}"#));
        put(&at(&t, mship_core::check::VM_TESTS), r#"{"a": {"time": 1}, "a-2": {"time": 2}}"#);
        put(&at(&t, USER_NAMES), r#"{"a": "Work", "a-2": "Play"}"#);
        put(&at(&t, "/var/lib/mothership/fingerprint/tz-store.bin"), "every VM's");
        Tmp(t)
    }

    fn tree(d: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() { tree(&e.path(), out) } else { out.push(format!("{} {}", e.path().display(), std::fs::read_to_string(e.path()).unwrap_or_default())) }
        }
        out.sort();
    }

    /// Nothing of `a` is left, everything else is as it was.
    fn check(t: &Path) {
        assert!(!at(t, VMS).join("a").exists() && !at(t, REMOVING).join("a").exists());
        assert_eq!(vmdata::places(t, "a"), Vec::<PathBuf>::new());
        assert_eq!(vmdata::places(t, "a-2").len(), PLACES.len());
        assert_eq!(std::fs::read_to_string(at(t, VMS).join("a-2/sub/disk.img")).unwrap(), "data");
        let json = |f: &str| serde_json::from_str::<Value>(&std::fs::read_to_string(at(t, f)).unwrap()).unwrap();
        assert_eq!(json(HARDWARE), serde_json::json!({"location": "a-2", "speaker": "host"}));
        assert_eq!(json(mship_core::check::VM_TESTS), serde_json::json!({"a-2": {"time": 2}}));
        assert_eq!(json(USER_NAMES), serde_json::json!({"a-2": "Play"}));
        assert!(at(t, "/var/lib/mothership/fingerprint/tz-store.bin").exists());
    }

    #[test]
    fn a_new_vm_of_a_removed_ones_id_has_not_its_name() {
        let t = phone("names");
        put(&at(&t.0, "/var/lib/mothership/config/vms/a.json"), r#"{"name": "Older"}"#);
        assert_eq!(user_name(&t.0, "a").as_deref(), Some("Work"));
        remove_in(&t.0, "a", &|_| false).unwrap();
        put(&at(&t.0, VMS).join("a/vm.json"), "{}");
        assert_eq!((user_name(&t.0, "a"), user_name(&t.0, "a-2").as_deref()), (None, Some("Play")));
    }

    #[test]
    fn everything_of_it_goes_and_nothing_else() {
        let t = phone("all");
        assert!(remove_in(&t.0, "a", &|_| false).unwrap() > 0);
        check(&t.0);
        assert!(remove_in(&t.0, "a", &|_| false).unwrap_err().contains("no VM a"));
        // a service's own file with the name of a VM is not that VM's
        std::fs::create_dir_all(at(&t.0, VMS).join("tz-store.bin")).unwrap();
        remove_in(&t.0, "tz-store.bin", &|_| false).unwrap();
        check(&t.0);
    }

    #[test]
    fn a_refusal_changes_nothing() {
        let t = phone("refused");
        let (mut before, mut after) = (vec![], vec![]);
        tree(&t.0, &mut before);
        assert!(remove_in(&t.0, "a", &|_| true).unwrap_err().contains("running"));
        for bad in ["", "..", "../config", "/etc", "a/sub", "."] {
            assert!(remove_in(&t.0, bad, &|_| false).is_err(), "{bad:?}");
        }
        let l = vmdata::lock(&t.0, "a").unwrap(); // an install of it runs
        assert!(remove_in(&t.0, "a", &|_| false).unwrap_err().contains("being installed"));
        drop(l);
        tree(&t.0, &mut after);
        assert_eq!(before, after);
    }

    #[test]
    fn a_broken_vm_goes_too() {
        let t = phone("broken");
        // no vm.json; no folder at all, only what was left of it
        std::fs::remove_file(at(&t.0, VMS).join("a/vm.json")).unwrap();
        remove_in(&t.0, "a", &|_| false).unwrap();
        check(&t.0);
        std::fs::remove_dir_all(at(&t.0, VMS).join("a-2")).unwrap();
        remove_in(&t.0, "a-2", &|_| false).unwrap();
        assert!(vmdata::places(&t.0, "a-2").is_empty());
        // settings nobody can read hold nothing up, and stay
        std::fs::create_dir_all(at(&t.0, VMS).join("b")).unwrap();
        put(&at(&t.0, HARDWARE), "{ broken");
        remove_in(&t.0, "b", &|_| false).unwrap();
        assert_eq!(std::fs::read_to_string(at(&t.0, HARDWARE)).unwrap(), "{ broken");
    }

    #[test]
    fn no_link_is_followed() {
        let t = phone("links");
        let out = t.0.join("outside");
        put(&out.join("keep"), "x");
        let vm = at(&t.0, VMS).join("a");
        std::os::unix::fs::symlink(&out, vm.join("sub/dir")).unwrap();
        std::os::unix::fs::symlink(out.join("keep"), vm.join("file")).unwrap();
        std::os::unix::fs::symlink(at(&t.0, VMS).join("a-2"), at(&t.0, VMS).join("link")).unwrap();
        assert!(remove_in(&t.0, "link", &|_| false).unwrap_err().contains("not a folder"));
        remove_in(&t.0, "a", &|_| false).unwrap();
        assert!(out.join("keep").exists());
        check(&t.0);
    }

    #[test]
    fn a_removal_that_was_cut_off_is_finished() {
        // right after the rename; with some of it gone already
        for step in 0..=PLACES.len() {
            let t = phone(&format!("cut-{step}"));
            std::fs::create_dir_all(at(&t.0, REMOVING)).unwrap();
            std::fs::rename(at(&t.0, VMS).join("a"), at(&t.0, REMOVING).join("a")).unwrap();
            for p in vmdata::places(&t.0, "a").into_iter().take(step) {
                if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }.unwrap();
            }
            match step % 3 {
                0 => finish_all_in(&t.0).unwrap(),
                1 => finish(&t.0, "a").unwrap(), // as an install does
                _ => drop(remove_in(&t.0, "a", &|_| false).unwrap()),
            }
            check(&t.0);
        }
        finish_all_in(Path::new("/nowhere")).unwrap();
    }

    #[test]
    fn a_mount_in_it_is_seen() {
        let m = "30 1 8:1 / / rw - ext4 /dev/a rw\n31 30 0:5 / /vms/a/root/dev rw - devtmpfs dev rw\n";
        assert_eq!(mounted(m, Path::new("/vms/a")), Some("/vms/a/root/dev"));
        assert_eq!(mounted(m, Path::new("/vms/a-2")), None);
        assert_eq!(mounted(m, Path::new("/vms/a/root/de")), None);
    }
}
