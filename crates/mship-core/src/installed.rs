//! What is installed: for each VM the package it came from, the sums of that package's files and what was written into
//! its disks. Root's, outside the VM's directory (which the session user owns).
//!
//! [`verify`] compares a VM with its record; mothershipOS starts none that differs. So a VM either is what its package
//! makes of it on every phone, or says what isn't.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::manifest;
use crate::package::{self, Package};

pub const RECORDS: &str = "/var/lib/mothership/installed";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub version: String,
    /// where the package came from: a URL, a file, a directory
    pub source: String,
    /// which package it was: `sha256:` of its archive, `git:` and its commit, or `tree:` and the sum of its files
    pub digest: String,
    /// the install, update or repair ran to its end
    pub finished: bool,
    /// a disk was made new and the package's install step hasn't finished with it
    #[serde(default)]
    pub new_disk: bool,
    pub files: BTreeMap<String, Sum>,
    /// "<disk>/<partition>" -> the sum of the image it was written from
    #[serde(default)]
    pub written: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sum {
    pub sha256: String,
    pub size: u64,
    /// its time of change, nanoseconds: a file with another one was written since
    pub mtime: i64,
}

pub fn id_of(dir: &Path) -> String {
    dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn path(records: &Path, id: &str) -> PathBuf {
    records.join(format!("{id}.json"))
}

pub fn load(id: &str) -> Option<Record> {
    load_from(Path::new(RECORDS), id)
}

pub fn load_from(records: &Path, id: &str) -> Option<Record> {
    serde_json::from_str(&std::fs::read_to_string(path(records, id)).ok()?).ok()
}

pub fn save(r: &Record) -> Result<(), String> {
    save_to(Path::new(RECORDS), r)
}

pub fn save_to(records: &Path, r: &Record) -> Result<(), String> {
    let p = path(records, &r.id);
    let e = |e: std::io::Error| format!("{}: {e}", p.display());
    std::fs::create_dir_all(records).map_err(e)?;
    let tmp = p.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).map_err(e)?;
    // the launcher, the session user's, reads it too
    f.set_permissions(std::fs::Permissions::from_mode(0o644)).map_err(e)?;
    std::io::Write::write_all(&mut f, (serde_json::to_string_pretty(r).unwrap_or_default() + "\n").as_bytes()).map_err(e)?;
    // on the disk before what it is about changes
    f.sync_all().map_err(e)?;
    std::fs::rename(tmp, &p).map_err(e)
}

pub fn sha256(p: &Path) -> Result<String, String> {
    let e = |e: std::io::Error| format!("{}: {e}", p.display());
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(p).map_err(e)?, &mut h).map_err(e)?;
    Ok(hex(h))
}

fn hex(h: sha2::Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The sums of these files of `dir`.
pub fn sums(dir: &Path, files: &BTreeSet<String>) -> Result<BTreeMap<String, Sum>, String> {
    files.iter().map(|f| {
        let p = dir.join(f);
        let m = std::fs::metadata(&p).ok().filter(|m| m.is_file()).ok_or(format!("{f} is not there"))?;
        Ok((f.clone(), Sum { sha256: sha256(&p)?, size: m.len(), mtime: mtime(&m) }))
    }).collect()
}

fn mtime(m: &std::fs::Metadata) -> i64 {
    m.mtime() * 1_000_000_000 + m.mtime_nsec()
}

/// One sum for all files: a package that is a directory.
pub fn tree(files: &BTreeMap<String, Sum>) -> String {
    let mut h = sha2::Sha256::new();
    for (f, s) in files {
        h.update(format!("{}  {f}\n", s.sha256));
    }
    format!("tree:{}", hex(h))
}

impl Record {
    /// Everything is in place: the files' times as they are now, the images its disks hold.
    pub fn finish(&mut self, dir: &Path, pkg: &Package) -> Result<(), String> {
        for (f, s) in &mut self.files {
            let m = std::fs::metadata(dir.join(f)).map_err(|e| format!("{f}: {e}"))?;
            (s.size, s.mtime) = (m.len(), mtime(&m));
        }
        self.written = images(pkg, &self.files);
        (self.finished, self.new_disk) = (true, false);
        Ok(())
    }
}

/// What the disks hold once the package's images are written: as [`Record::written`].
pub fn images(pkg: &Package, files: &BTreeMap<String, Sum>) -> BTreeMap<String, String> {
    pkg.disks.iter().flat_map(|d| d.system_images().into_iter().filter_map(|(part, img)| Some((format!("{}/{part}", d.file), files.get(img)?.sha256.clone())))).collect()
}

/// Is the VM in `dir` what was installed? Err: what isn't, and what helps. Cheap (file sizes and times, the disks'
/// tables): done before every start.
pub fn verify(dir: &Path) -> Result<(), String> {
    verify_in(Path::new(RECORDS), dir)
}

pub fn verify_in(records: &Path, dir: &Path) -> Result<(), String> {
    let id = id_of(dir);
    let repair = format!("Repair it (on its page, or mship-system vm-repair {id}); its data stays");
    let again = "install its package again (mship-system vm-install <package>, or the VM store); its data stays";
    let r = load_from(records, &id).ok_or(format!("nothing says which package it came from: {again}"))?;
    if !r.finished {
        return Err(format!("its install or update was cut off: {again}"));
    }
    for (f, s) in &r.files {
        match std::fs::metadata(dir.join(f)) {
            Ok(m) if m.is_file() && m.len() == s.size && mtime(&m) == s.mtime => {}
            Ok(_) => return Err(format!("{f} was changed since the install: {again}")),
            Err(_) => return Err(format!("{f} is not there: {again}")),
        }
    }
    let pkg = package::load(dir)?;
    pkg.disks.iter().try_for_each(|d| mship_disk::check(dir, d)).map_err(|e| format!("{e:#}: {repair}"))
}

/// Record the VM in `dir` as it is there: its files are taken for its package's (the hardware tests' VM, made by
/// themselves).
pub fn adopt(records: &Path, dir: &Path, source: &str) -> Result<(), String> {
    let (m, pkg) = (manifest::load(dir).map_err(|e| e.0)?, package::load(dir)?);
    let files = sums(dir, &pkg.files(&m))?;
    let mut r = Record { id: id_of(dir), version: pkg.version.clone(), source: source.into(), digest: tree(&files), files, ..Record::default() };
    r.finish(dir, &pkg)?;
    save_to(records, &r)
}

/// Its record goes with a VM that is removed.
pub fn forget(records: &Path, id: &str) {
    let _ = std::fs::remove_file(path(records, id));
}

#[cfg(test)]
mod tests {
    use super::*;

    const VM: &str = r#"{"schema": 1, "name": "T", "platform": {"id": "efi-virt-arm64", "version": "1.0"}, "boot": {"kernel": "Image", "disk": "disk.img"}}"#;
    const PKG: &str = r#"{"id": "t", "version": "1", "keep": ["seed"], "disks": {"disk.img": {"partitions": [{"name": "frp", "mib": 1}]}}}"#;

    #[test]
    fn a_vm_that_differs_from_its_record_is_named() {
        let t = tempfile::tempdir().unwrap();
        let (records, dir) = (t.path().join("installed"), t.path().join("vms/t"));
        std::fs::create_dir_all(&dir).unwrap();
        for (f, s) in [("vm.json", VM), (package::FILE, PKG), ("Image", "kernel")] {
            std::fs::write(dir.join(f), s).unwrap();
        }
        let no = |want: &str| {
            let e = verify_in(&records, &dir).unwrap_err();
            assert!(e.contains(want), "{e}");
        };
        no("nothing says which package");

        let (m, pkg) = (manifest::load(&dir).unwrap(), package::load(&dir).unwrap());
        assert_eq!(pkg.files(&m).into_iter().collect::<Vec<_>>(), ["Image", package::FILE, "vm.json"]);
        mship_disk::converge(&dir, &pkg.disks[0], None, &|_| false).unwrap();
        let mut r = Record { id: "t".into(), files: sums(&dir, &pkg.files(&m)).unwrap(), ..Record::default() };
        save_to(&records, &r).unwrap();
        no("cut off");
        r.finish(&dir, &pkg).unwrap();
        save_to(&records, &r).unwrap();
        verify_in(&records, &dir).unwrap();
        // the VM's own files don't matter
        std::fs::write(dir.join("qemu.log"), "x").unwrap();
        verify_in(&records, &dir).unwrap();

        std::fs::write(dir.join("vm.json"), VM.replace("\"T\"", "\"U\"")).unwrap();
        no("vm.json was changed");
        std::fs::remove_file(dir.join("vm.json")).unwrap();
        no("vm.json is not there");
        r.files.remove("vm.json");
        save_to(&records, &r).unwrap();
        std::fs::write(dir.join("disk.img"), vec![0; 4096]).unwrap();
        no("disk.img: ");
        std::fs::remove_file(dir.join("disk.img")).unwrap();
        no("Repair");
    }

    #[test]
    fn a_package_that_does_not_declare_its_disks_is_too_old() {
        let e = package::parse(&serde_json::json!({"id": "pixelos", "version": "16.0.0"})).unwrap_err();
        assert!(e.contains("too old"), "{e}");
        assert!(package::parse(&serde_json::json!({"id": "a", "version": "1", "keep": ["../x"], "disks": {"d": {}}})).is_err());
    }
}
