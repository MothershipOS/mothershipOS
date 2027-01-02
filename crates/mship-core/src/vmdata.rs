//! Everything the phone keeps for one VM, by its id (its folder's name): what goes when the VM is removed
//! (`mship-system vm-remove`), so that one installed later under the same id starts clean. A place that is not listed here
//! fails mship-check's guard test.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

pub const VMS: &str = "/var/lib/mothership/vms";
/// VMs whose removal has begun: their folders, moved here whole. Beside [`VMS`], where nothing looks for a VM
pub const REMOVING: &str = "/var/lib/mothership/removing";
/// the locks ([`lock`]) of VMs that are being changed
const LOCKS: &str = "/run/mothership/changing";

/// Files, and folders (ending in /), of the VM `{vm}` outside its folder. The sockets the device services make for each
/// folder in [`VMS`] are not here: the services remove them once the folder is gone.
pub const PLACES: &[&str] = &[
    "/var/lib/mothership/installed/{vm}.json",
    "/var/lib/mothership/installed/{vm}.tmp",
    // the user's settings for it: its memory limit (its name: USER_NAMES)
    "/var/lib/mothership/config/vms/{vm}.json",
    "/var/lib/mothership/config/vms/{vm}.json.tmp",
    "/var/lib/mothership/config/vms/{vm}.tmp",
    // its fingerprints, and its credential for enrolling them
    "/var/lib/mothership/fingerprint/{vm}/",
    // a download from the store that was cut off
    "/var/lib/mothership/build/store-{vm}.tar",
    "/var/lib/mothership/build/store-{vm}.tar.gz",
    "/var/lib/mothership/build/store-{vm}.tgz",
    "/var/lib/mothership/build/store-{vm}.tar.xz",
    "/var/lib/mothership/build/store-{vm}.txz",
    "/var/lib/mothership/build/store-{vm}.tar.zst",
    "/run/mothership/net-{vm}.leases",
    "/run/mothership/net-{vm}.dnsmasq.pid",
    "/run/mothership/net-{vm}.dnsmasq.log",
    "/run/mothership/gnss/{vm}.want",
    "/run/mothership/nfc/{vm}.state",
    "/run/mothership/sensors/{vm}.state",
];

/// Which hardware is whose: {group: VM}
pub const HARDWARE: &str = "/var/lib/mothership/config/hardware.json";
/// The names the user gave VMs: {VM: name}. Not in a VM's settings file: an older mothershipd writes that one anew with
/// the memory limit alone.
pub const USER_NAMES: &str = "/var/lib/mothership/config/vm-names.json";
/// JSON files with entries for several VMs, and whether an entry's value (else its key) names the VM.
pub const MAPS: &[(&str, bool)] = &[(HARDWARE, true), (crate::check::VM_TESTS, false), (USER_NAMES, false)];

/// A phone path under `root` (the phone's is /, a test has its own).
pub fn at(root: &Path, p: &str) -> PathBuf {
    root.join(p.trim_start_matches('/'))
}

/// A folder's name that can be a VM's: one path component, nothing hidden. (Wider than what a package may call itself: a
/// folder that came another way can be removed too.)
pub fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && !id.starts_with(['.', '-']) && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

/// Those of the VM's [`PLACES`] that are there.
pub fn places(root: &Path, id: &str) -> Vec<PathBuf> {
    PLACES.iter().filter_map(|p| {
        let path = at(root, &p.replace("{vm}", id));
        let m = std::fs::symlink_metadata(&path).ok()?;
        // a folder is one, a file isn't: "fingerprint/{vm}/" is no VM's when it is a file of the service
        (m.is_dir() == p.ends_with('/')).then_some(path)
    }).collect()
}

/// The space that comes free when the VM is removed: the blocks its files have on the disk (its disks are sparse).
pub fn size(root: &Path, id: &str) -> u64 {
    // (device, inode) -> links seen, links there are, bytes: a file that also has a name elsewhere stays
    let mut files = HashMap::new();
    for p in [at(root, VMS).join(id), at(root, REMOVING).join(id)].into_iter().chain(places(root, id)) {
        blocks(&p, &mut files);
    }
    files.values().filter(|(seen, links, _)| seen >= links).map(|(.., b)| b).sum()
}

/// Bytes as the user reads them.
pub fn size_text(b: u64) -> String {
    if b >= 1 << 30 { format!("{:.1} GB", b as f64 / (1u64 << 30) as f64) } else { format!("{} MB", (b >> 20).max(1)) }
}

fn blocks(p: &Path, files: &mut HashMap<(u64, u64), (u64, u64, u64)>) {
    let Ok(m) = std::fs::symlink_metadata(p) else { return };
    let links = if m.is_dir() { 1 } else { m.nlink() };
    files.entry((m.dev(), m.ino())).or_insert((0, links, m.blocks() * 512)).0 += 1;
    if m.is_dir() {
        std::fs::read_dir(p).into_iter().flatten().flatten().for_each(|e| blocks(&e.path(), files));
    }
}

/// Held while a VM is installed, updated, repaired or removed: one of them at a time. Gone with its process.
pub struct Lock {
    path: PathBuf,
    _file: File,
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn lock(root: &Path, id: &str) -> Result<Lock, String> {
    if !valid(id) {
        return Err(format!("{id:?} is not a VM's id"));
    }
    let dir = at(root, LOCKS);
    let path = dir.join(id);
    let e = |e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir_all(&dir).map_err(e)?;
    loop {
        let f = File::options().create(true).truncate(false).write(true).open(&path).map_err(e)?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(format!("{id} is being installed, updated, repaired or removed: try again when that is done"));
        }
        // still the file of that name, not one its last holder just removed
        if std::fs::metadata(&path).is_ok_and(|m| f.metadata().is_ok_and(|n| m.ino() == n.ino())) {
            return Ok(Lock { path, _file: f });
        }
    }
}

/// Change a JSON file of entries: whole or not at all, one process at a time (mothershipd assigns hardware while
/// mship-system removes a VM). `owner`: whose it is afterwards (None: as before). An unreadable one counts as empty.
pub fn change<V>(file: &Path, owner: Option<(u32, u32)>, f: impl FnOnce(&mut BTreeMap<String, V>)) -> std::io::Result<()>
where
    V: Serialize + DeserializeOwned + Clone + PartialEq,
{
    let dir = File::open(file.parent().unwrap_or(Path::new("/")))?;
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let old: BTreeMap<String, V> = std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let mut new = old.clone();
    f(&mut new);
    if new == old {
        return Ok(());
    }
    let before = std::fs::metadata(file).ok();
    let tmp = file.with_extension("json.tmp");
    let mut t = File::create(&tmp)?;
    std::io::Write::write_all(&mut t, serde_json::to_string_pretty(&new)?.as_bytes())?;
    if let Some(m) = &before {
        t.set_permissions(m.permissions())?;
    }
    if let Some((uid, gid)) = owner.or(before.map(|m| (m.uid(), m.gid()))) {
        std::os::unix::fs::chown(&tmp, Some(uid), Some(gid))?;
    }
    t.sync_all()?;
    std::fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_one_folder() {
        assert!(valid("pixelos-17") && valid("ubuntu_26.04"));
        for bad in ["", ".", "..", "../x", "a/b", "/etc", ".hidden", "-rf", "a b", "a\n", "ä"] {
            assert!(!valid(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_size_is_what_comes_free() {
        let t = tempfile::tempdir().unwrap();
        let d = at(t.path(), VMS).join("a");
        std::fs::create_dir_all(&d).unwrap();
        let empty = size(t.path(), "a");
        // a sparse disk
        File::create(d.join("disk.img")).unwrap().set_len(64 << 30).unwrap();
        assert!(size(t.path(), "a") < 1 << 20);
        std::fs::write(d.join("data"), vec![1; 1 << 20]).unwrap();
        File::open(d.join("data")).unwrap().sync_all().unwrap();
        let one = size(t.path(), "a");
        assert!(one >= empty + (1 << 20) && one < empty + (2 << 20), "{one}");
        // twice the same file is once its blocks; with a name outside the VM it stays
        std::fs::hard_link(d.join("data"), d.join("again")).unwrap();
        assert_eq!(size(t.path(), "a"), one);
        std::fs::hard_link(d.join("data"), t.path().join("outside")).unwrap();
        assert!(size(t.path(), "a") < 1 << 20);
        // nothing behind a link counts
        std::fs::write(t.path().join("big"), vec![1; 1 << 20]).unwrap();
        std::os::unix::fs::symlink(t.path(), d.join("link")).unwrap();
        assert!(size(t.path(), "a") < 1 << 20);
    }

    #[test]
    fn one_change_at_a_time() {
        let t = tempfile::tempdir().unwrap();
        let l = lock(t.path(), "a").unwrap();
        assert!(lock(t.path(), "a").is_err_and(|e| e.contains("a is being installed")));
        lock(t.path(), "b").unwrap();
        drop(l);
        lock(t.path(), "a").unwrap();
        assert!(lock(t.path(), "../a").is_err());
        assert_eq!(std::fs::read_dir(at(t.path(), LOCKS)).unwrap().count(), 0);
    }
}
