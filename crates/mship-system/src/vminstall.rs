//! `vm-install <source> [--name <id>] [--from <id>] [--sha256 <sum>]`: install a VM, or update an installed one, from its package
//! (docs/vm-packages.md). mothershipOS builds no VM itself: a VM is a repository of its own.
//! `--from`: the same VM, installed until now under another id, becomes this one, its data kept ([`rename`]).
//! `vm-repair <id>`: an installed VM made again what its package says, from the package's files it has.
//!
//! `<source>` is a VM repository (a git URL, or a directory) whose `mothership-build` makes the package, or a
//! prebuilt package: an archive (a URL or a file: .tar, .tar.gz, .tar.xz) or a directory with vm.json. The work
//! happens in /var/lib/mothership/build/<n> as the session user and is removed afterwards, failed or not (or by the
//! next run, if the phone lost power meanwhile).
//!
//! The package's manifest must be runnable on this release. Its files then go into
//! /var/lib/mothership/vms/<id>/ (id from mothership-package.json, or --name), but for the user's (its disks, its
//! `keep` list) where the VM has them; files of the package before it that it no longer has are removed. Then the
//! disks are made what the package declares (mship_disk::converge), the same way whatever was there. A disk made new
//! goes through the package's install step. Before all this the VM's record (mship_core::installed) is marked
//! unfinished, at the end finished: a VM is only started when it is what its record says. The VM must be stopped.
//!
//! A package is not trusted with root: its steps run as the session user, and so does the work on its disks; what it
//! unpacks may hold only files, directories and symlinks (no devices, no setuid), and only regular files and
//! directories go into the VM's directory; vm.json's paths stay inside it (manifest::load).

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mship_core::installed::{self, Record};
use mship_core::manifest::{self, Manifest, inside};
use mship_core::package::{self, Package};
use mship_core::vmdata::{self, HARDWARE, VMS};
use mship_core::{contracts, programs};

use crate::{Res, run};

const BUILD: &str = "/var/lib/mothership/build";
const USER: &str = "mship";
/// the host's key for ssh into VMs (a VM's build can authorize it in the guest)
const VM_KEY: &str = "/root/.ssh/id_ed25519_vm.pub";
const ARCHIVES: &[&str] = &[".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.zst"];

fn user() -> Res<(u32, u32)> {
    let name = std::ffi::CString::new(USER).unwrap();
    let pw = unsafe { libc::getpwnam(name.as_ptr()) };
    if pw.is_null() {
        return Err(format!("no user {USER}"));
    }
    Ok(unsafe { ((*pw).pw_uid, (*pw).pw_gid) })
}

/// Run a step of the VM's (its build, its install step) as the session user, its output on ours.
fn run_as_user(prog: &Path, args: &[&str], dir: &Path) -> Res<()> {
    run_as_user_env(prog, args, dir, &[])
}

fn run_as_user_env(prog: &Path, args: &[&str], dir: &Path, extra: &[(&str, &str)]) -> Res<()> {
    let st = as_user(prog, args, dir, extra)?.status().map_err(|e| if prog.exists() && e.kind() == std::io::ErrorKind::NotFound {
        // there, and still "not found": what runs it is missing (a script's #! interpreter, a program's loader)
        format!("{}: the program that runs it is missing on the phone ({})", prog.display(), interpreter(prog))
    } else {
        format!("{}: {e}", prog.display())
    })?;
    if st.success() { Ok(()) } else { Err(format!("{} {} failed ({st})", prog.display(), args.join(" "))) }
}

fn as_user(prog: &Path, args: &[&str], dir: &Path, extra: &[(&str, &str)]) -> Res<Command> {
    let (uid, gid) = user()?;
    let mut c = Command::new(prog);
    c.args(args).current_dir(dir).env_clear().uid(uid).gid(gid)
        .env("HOME", format!("/home/{USER}")).env("USER", USER).env("LANG", "C.UTF-8")
        .env("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin")
        .env("MSHIP_RELEASE", mship_core::RELEASE);
    if let Ok(key) = std::fs::read_to_string(VM_KEY) {
        c.env("MSHIP_VM_SSH_KEY", key.trim());
    }
    // the caller's MSHIP_* settings (MSHIP_VM_DISK, MSHIP_ASSETS, ...) reach the VM's steps
    for (k, v) in std::env::vars().filter(|(k, _)| k.starts_with("MSHIP_")) {
        c.env(k, v);
    }
    c.envs(extra.iter().copied());
    Ok(c)
}

/// A script's interpreter as its first line names it.
fn interpreter(p: &Path) -> String {
    let b = std::fs::read(p).unwrap_or_default();
    match b.strip_prefix(b"#!") {
        Some(r) => String::from_utf8_lossy(r.split(|c| *c == b'\n').next().unwrap_or_default()).chars().take(100).collect::<String>().trim().into(),
        None => "its loader or a library".into(),
    }
}

/// Before anything is built or changed: the programs the package says its steps need, and what makes its disks. One that
/// doesn't say: what packages may count on (programs::PROMISED) is looked at; what is missing of that only comes back as
/// a hint, as it may not need it.
fn check_programs(pkg: &Package) -> Res<Option<String>> {
    let grows = pkg.disks.iter().any(|d| matches!(&d.kind, mship_disk::Kind::Parts(p) if p.iter().any(|p| p.grow)));
    let mut need = pkg.host_programs.clone().unwrap_or_default();
    need.extend(grows.then(|| "resize.f2fs".to_string()));
    let gone = programs::missing(&need);
    if !gone.is_empty() {
        return Err(format!("{} needs programs that are missing on the phone: {}", pkg.id, gone.join(", ")));
    }
    if pkg.host_programs.is_some() {
        return Ok(None);
    }
    let gone = programs::missing(programs::PROMISED).join(", ");
    if gone.is_empty() {
        return Ok(None);
    }
    println!("missing on the phone, and maybe needed: {gone}");
    Ok(Some(gone))
}

/// A step's failure, with what was missing before it ran.
fn with_hint(r: Res<()>, hint: &Option<String>) -> Res<()> {
    r.map_err(|e| match hint {
        Some(h) => format!("{e}; missing on the phone, perhaps the reason: {h}"),
        None => e,
    })
}

fn chown(p: &Path) -> Res<()> {
    run("chown", &["-R", &format!("{USER}:{USER}"), &p.to_string_lossy()])
}

fn download(url: &str, dest: &Path) -> Res<()> {
    println!("downloading {url}");
    let d = dest.to_string_lossy();
    if run("curl", &["-fsSL", "--retry", "3", "-o", &d, url]).is_ok() {
        return Ok(());
    }
    run("wget", &["-q", "-O", &d, url])
}

/// The source as a directory under `work`: a repository (with mothership-build) or a package (with vm.json); and which
/// one it is (Record::digest), if it isn't a directory. `sum`: the archive's, where the caller knows it.
fn obtain(source: &str, sum: Option<&str>, work: &Path) -> Res<(PathBuf, Option<String>)> {
    let mut digest = None;
    let src = work.join("src");
    let is_archive = |s: &str| ARCHIVES.iter().any(|x| s.ends_with(x));
    let local = Path::new(source);
    if local.is_dir() {
        // a copy: the steps run as the session user and must not change the original
        run("cp", &["-a", &local.to_string_lossy(), &src.to_string_lossy()])?;
    } else if local.is_file() || source.starts_with("http://") || source.starts_with("https://") && is_archive(source) {
        let archive = if local.is_file() {
            local.to_path_buf()
        } else {
            let a = work.join("download");
            download(source, &a)?;
            a
        };
        let gone = programs::missing(&programs::for_archive(source));
        if !gone.is_empty() {
            return Err(format!("{source} can't be unpacked: missing on the phone: {}", gone.join(", ")));
        }
        let have = installed::sha256(&archive)?;
        if sum.is_some_and(|s| s != have) {
            return Err(format!("{source} is not the package it should be, or was damaged on the way (its SHA-256 is {have})"));
        }
        digest = Some(format!("sha256:{have}"));
        std::fs::create_dir_all(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        run("tar", &["-xSf", &archive.to_string_lossy(), "-C", &src.to_string_lossy(), "--no-same-owner", "--no-same-permissions"])?;
    } else {
        let (uid, gid) = user()?;
        chown(work)?; // git clones as the session user
        let st = Command::new("git").args(["clone", "-q", "--depth", "1", source, &src.to_string_lossy()]).uid(uid).gid(gid)
            .env("HOME", format!("/home/{USER}")).status().map_err(|e| programs::failed("git", &e))?;
        if !st.success() {
            return Err(format!("git clone {source} failed"));
        }
        let head = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&src).uid(uid).gid(gid)
            .env("HOME", format!("/home/{USER}")).output().map_err(|e| programs::failed("git", &e))?;
        digest = Some(format!("git:{}", String::from_utf8_lossy(&head.stdout).trim()));
    }
    sanitize(&src)?;
    // an archive of one top directory: that directory
    let top: Vec<PathBuf> = std::fs::read_dir(&src).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).collect();
    if let [only] = top.as_slice()
        && only.is_dir()
        && !src.join("vm.json").exists()
    {
        return Ok((only.clone(), digest));
    }
    Ok((src, digest))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn running(dir: &Path) -> bool {
    mship_core::vmm::launcher(dir).is_some()
}

/// What a source brought: files, directories, symlinks; no device nodes, FIFOs or sockets (refused), no setuid or
/// setgid bits (removed). Before anything of it is handed to the session user.
fn sanitize(dir: &Path) -> Res<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
        let p = e.path();
        let m = std::fs::symlink_metadata(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let t = m.file_type();
        if t.is_block_device() || t.is_char_device() || t.is_fifo() || t.is_socket() {
            return Err(format!("{}: a device, FIFO or socket in the package", p.display()));
        }
        if t.is_dir() {
            sanitize(&p)?;
        } else if t.is_file() && m.permissions().mode() & 0o6000 != 0 {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(m.permissions().mode() & 0o1777))
                .map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    Ok(())
}

/// Move the package's files into the VM's directory; what is the user's (`keep`) stays where the VM already has it. Only
/// regular files and directories: a symlink (out of the VM's directory, onto a disk of the phone) is refused.
fn merge(from: &Path, to: &Path, keep: &dyn Fn(&str) -> bool, rel: &Path) -> Res<()> {
    for e in std::fs::read_dir(from.join(rel)).map_err(|e| e.to_string())?.flatten() {
        let r = rel.join(e.file_name());
        let rs = r.to_string_lossy();
        let dst = to.join(&r);
        if dst.exists() && keep(&rs) {
            println!("kept {rs}");
            continue;
        }
        let t = std::fs::symlink_metadata(e.path()).map_err(|e| e.to_string())?.file_type();
        if std::fs::symlink_metadata(&dst).is_ok_and(|m| m.file_type().is_symlink()) {
            std::fs::remove_file(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        }
        if t.is_dir() {
            std::fs::create_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
            merge(from, to, keep, &r)?;
        } else if !t.is_file() {
            return Err(format!("{rs}: not a regular file or directory (a package installs no symlinks)"));
        } else if std::fs::rename(e.path(), &dst).is_err() {
            // another filesystem: whole, or not there
            let part = dst.with_extension("part");
            std::fs::copy(e.path(), &part).and_then(|_| std::fs::rename(&part, &dst)).map_err(|e| format!("{}: {e}", dst.display()))?;
        }
    }
    Ok(())
}

/// The regular files of a package, relative to it.
fn package_files(dir: &Path, rel: &Path, out: &mut BTreeSet<String>) -> Res<()> {
    for e in std::fs::read_dir(dir.join(rel)).map_err(|e| e.to_string())?.flatten() {
        let r = rel.join(e.file_name());
        let t = e.file_type().map_err(|e| e.to_string())?;
        if t.is_dir() {
            package_files(dir, &r, out)?;
        } else if t.is_file() {
            out.insert(r.to_string_lossy().into_owned());
        } else {
            return Err(format!("{}: not a regular file or directory (a package installs no symlinks)", r.display()));
        }
    }
    Ok(())
}

/// The manifest and the package file of a directory, fit for this release.
fn read(dir: &Path) -> Res<(Manifest, Package)> {
    let pkg = package::load(dir)?;
    let m = manifest::load(dir).map_err(|e| format!("vm.json: {e}"))?;
    let c = manifest::check(&m, contracts::release());
    if !c.runnable {
        return Err(format!("vm.json does not run on this release: {}", c.errors.join("; ")));
    }
    Ok((m, pkg))
}

/// Through no link out of the VM's directory (root removes there, the session user owns it).
fn within(p: &Path, to: &Path) -> bool {
    p.parent().and_then(|d| d.canonicalize().ok()).is_some_and(|d| to.canonicalize().is_ok_and(|to| d.starts_with(to)))
}

/// Files of the package before this one that this one doesn't have: gone, so that no VM depends on which versions it
/// went through.
fn remove_old(to: &Path, old: &Record, files: &BTreeSet<String>, pkg: &Package) {
    for f in old.files.keys().filter(|f| inside(f) && !files.contains(*f) && !pkg.users(f)) {
        let p = to.join(f);
        if within(&p, to) && std::fs::remove_file(&p).is_ok() {
            println!("removed {f} (not in this package)");
        }
    }
}

/// Does it have a disk already? (One that isn't there of several is made or missed by converge.)
fn has_disk(dir: &Path, pkg: &Package) -> bool {
    pkg.disks.iter().any(|d| dir.join(&d.file).is_file())
}

/// The disks as declared, the install step for a new one, the record finished. The files are in place; `rec` says what
/// they are, and what the disks hold already.
fn finish(to: &Path, pkg: &Package, mut rec: Record, hint: &Option<String>) -> Res<()> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let o = as_user(&me, &["vm-disks", &rec.id], to, &[])?.stderr(Stdio::piped()).spawn().and_then(|c| c.wait_with_output()).map_err(|e| format!("{}: {e}", me.display()))?;
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr);
        return Err(format!("its disks could not be made: {}", e.trim().trim_start_matches("mship-system: ")));
    }
    if let Some(step) = pkg.install.as_ref().filter(|_| rec.new_disk) {
        with_hint(run_as_user(&to.join(step), &["install"], to), hint)?;
    }
    rec.finish(to, pkg)?;
    installed::save(&rec)?;
    installed::verify(to)
}

/// `vm-disks <id>`: [`finish`]'s work on the disks, as the session user in the VM's directory (what it reads comes from
/// the package and from the guest).
pub fn disks(id: &str) -> Res<()> {
    let to = Path::new(VMS).join(id);
    let (pkg, rec) = (package::load(&to)?, installed::load(id).ok_or(format!("{id}: no record"))?);
    // the size of the user's part of a new disk, in GiB ("64", "64G")
    let gib = std::env::var("MSHIP_VM_DISK").ok().and_then(|g| g.trim_end_matches('G').parse().ok()).filter(|g| (1..=16384).contains(g));
    let want = installed::images(&pkg, &rec.files);
    for d in &pkg.disks {
        let has = |part: &str| {
            let k = format!("{}/{part}", d.file);
            rec.written.get(&k).is_some_and(|s| want.get(&k) == Some(s))
        };
        mship_disk::converge(&to, d, gib, &has).map_err(|e| format!("{e:#}"))?;
    }
    Ok(())
}

/// The VM's directory, when nothing speaks against changing it.
fn vm_dir(id: &str) -> Res<PathBuf> {
    if !valid_id(id) {
        return Err(format!("VM id {id:?}: lowercase letters, digits and '-' (mothership-package.json \"id\", or --name)"));
    }
    let to = Path::new(VMS).join(id);
    if running(&to) {
        return Err(format!("{id} is running; stop it first"));
    }
    // the session user owns the VMs: never install as root through a link it planted
    if std::fs::symlink_metadata(&to).is_ok_and(|m| !m.is_dir()) {
        return Err(format!("{}: not a directory", to.display()));
    }
    Ok(to)
}

/// The VM `from` under the id `to`: its directory, its record, its memory limit and the hardware assigned to it. A run
/// that was cut off is finished by the next one: the directory goes last, and a VM that is `to` already stays.
fn rename(from: &str, to: &str) -> Res<()> {
    let (old, new) = (vm_dir(from)?, vm_dir(to)?);
    if from == to || !old.exists() && new.exists() {
        return Ok(());
    }
    if !old.exists() {
        return Err(format!("--from {from}: no such VM"));
    }
    if new.exists() {
        return Err(format!("--from {from}: {to} is installed too; both are left as they are"));
    }
    if let Some(r) = installed::load(from) {
        installed::save(&Record { id: to.into(), ..r })?;
    }
    if let Some(mb) = mship_core::pool::memory_limit(from) {
        mship_core::pool::set_memory_limit(to, Some(mb)).map_err(|e| format!("its memory limit: {e}"))?;
    }
    let hardware = Path::new(HARDWARE);
    if hardware.exists() {
        vmdata::change(hardware, None, |a: &mut BTreeMap<String, String>| a.values_mut().filter(|v| *v == from).for_each(|v| *v = to.into()))
            .map_err(|e| format!("{HARDWARE}: {e}"))?;
    }
    std::fs::rename(&old, &new).map_err(|e| format!("{}: {e}", new.display()))?;
    installed::forget(Path::new(installed::RECORDS), from);
    let _ = std::fs::remove_file(mship_core::pool::settings(from));
    println!("{from} is {to} now");
    Ok(())
}

fn install_in(source: &str, name: Option<&str>, from: Option<&str>, sum: Option<&str>, work: &Path) -> Res<()> {
    let (src, digest) = obtain(source, sum, work)?;
    // a repository's package file is the package's; one without fails below, by name
    let early = src.join(package::FILE).exists().then(|| package::load(&src)).transpose()?;
    let hint = early.as_ref().map(check_programs).transpose()?.flatten();
    let dir = if src.join("mothership-build").is_file() {
        let out = work.join("out");
        std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        chown(work)?;
        // a VM that has its disks already: the build may leave out what the package keeps (MSHIP_UPDATE=1)
        let update = early.as_ref().is_some_and(|p| {
            let id = from.filter(|f| Path::new(VMS).join(f).exists()).or(name).unwrap_or(&p.id);
            valid_id(id) && has_disk(&Path::new(VMS).join(id), p) && !installed::load(id).is_some_and(|r| r.new_disk)
        });
        println!("building ({source}){}", if update { ", an update" } else { "" });
        with_hint(run_as_user_env(&src.join("mothership-build"), &[&out.to_string_lossy()], &src, if update { &[("MSHIP_UPDATE", "1")] } else { &[] }), &hint)?;
        out
    } else {
        src
    };
    if !dir.join("vm.json").is_file() {
        return Err(format!("{source}: neither a VM repository (mothership-build) nor a package (vm.json)"));
    }
    let (m, pkg) = read(&dir)?;
    let id = name.unwrap_or(&pkg.id).to_string();
    let to = vm_dir(&id)?;
    let _lock = vmdata::lock(Path::new("/"), &id)?;
    let _from = from.filter(|f| *f != id).map(|f| vmdata::lock(Path::new("/"), f)).transpose()?;
    crate::vmremove::finish(Path::new("/"), &id)?; // nothing of a VM of this id that was removed
    let mut files = BTreeSet::new();
    package_files(&dir, Path::new(""), &mut files)?;
    files.retain(|f| !pkg.users(f));
    if let Some(gone) = pkg.files(&m).difference(&files).next() {
        return Err(format!("the package has no {gone}, which it says the VM needs"));
    }
    if let Some(from) = from {
        rename(from, &id)?;
    }

    let old = installed::load(&id);
    // no disk, or one an install that was cut off never finished
    let new_disk = old.as_ref().is_some_and(|r| r.new_disk) || !has_disk(&to, &pkg);
    let sums = installed::sums(&dir, &files)?;
    let want = installed::images(&pkg, &sums);
    let rec = Record {
        id: id.clone(),
        version: pkg.version.clone(),
        source: source.into(),
        digest: digest.unwrap_or_else(|| installed::tree(&sums)),
        finished: false,
        new_disk,
        files: sums,
        // what the disks hold and will still hold: an image about to be replaced is not counted on from here on
        written: old.iter().flat_map(|r| &r.written).filter(|(k, s)| want.get(*k) == Some(s)).map(|(k, s)| (k.clone(), s.clone())).collect(),
    };
    std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    installed::save(&rec)?;
    if new_disk {
        // what the package keeps goes with the disk (a seed is used up by the first start of one)
        for k in pkg.keep.iter().map(|k| to.join(k)).filter(|k| within(k, &to)) {
            let _ = std::fs::remove_dir_all(&k).or_else(|_| std::fs::remove_file(&k));
        }
    }
    merge(&dir, &to, &|f| pkg.users(f), Path::new(""))?;
    if let Some(old) = &old {
        remove_old(&to, old, &files, &pkg);
    }
    chown(&to)?;
    finish(&to, &pkg, rec, &hint)?;
    println!("{id}: {} {} ({})", if new_disk { "installed" } else { "updated to" }, pkg.version, to.display());
    Ok(())
}

/// `vm-repair <id>`: the disks made again what the package says and its images written again, from the package's files
/// in the VM's directory. Those must be the package's: they are read whole and compared with the record.
pub fn repair(id: &str) -> Res<()> {
    let to = vm_dir(id)?;
    let _lock = vmdata::lock(Path::new("/"), id)?;
    let (m, pkg) = read(&to)?;
    let again = "install its package again (mship-system vm-install <package>, or the VM store); its data stays";
    let hint = check_programs(&pkg)?;
    let mut rec = match installed::load(id) {
        Some(r) => {
            let now = installed::sums(&to, &r.files.keys().cloned().collect()).map_err(|e| format!("{e}: {again}"))?;
            if let Some((f, _)) = r.files.iter().find(|(f, s)| now[*f].sha256 != s.sha256) {
                return Err(format!("{f} is not what the package brought: {again}"));
            }
            r
        }
        // no record (the VM's folder came another way): what is there is taken for the package
        None => {
            let files = installed::sums(&to, &pkg.files(&m)).map_err(|e| format!("{e}: {again}"))?;
            Record { id: id.into(), version: pkg.version.clone(), source: "repaired in place".into(), digest: installed::tree(&files), files, ..Record::default() }
        }
    };
    (rec.finished, rec.new_disk) = (false, rec.new_disk || !has_disk(&to, &pkg));
    rec.written.clear();
    installed::save(&rec)?;
    finish(&to, &pkg, rec, &hint)?;
    println!("{id}: repaired, its data kept");
    Ok(())
}

/// Builds of earlier runs that never finished (the phone lost power, the process was killed): `<time>-<pid>` of a
/// process that is gone.
fn remove_stale_builds() {
    for e in std::fs::read_dir(BUILD).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let pid = name.split_once('-').filter(|(t, _)| t.parse::<u64>().is_ok()).and_then(|(_, p)| p.parse::<i32>().ok());
        if let Some(pid) = pid
            && unsafe { libc::kill(pid, 0) } != 0
        {
            println!("removing an unfinished build ({name})");
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

pub fn install(source: &str, name: Option<&str>, from: Option<&str>, sum: Option<&str>) -> Res<()> {
    remove_stale_builds();
    let work = Path::new(BUILD).join(format!("{}-{}", crate::now(), std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let r = install_in(source, name, from, sum, &work);
    // the build is not kept, failed or not
    let _ = std::fs::remove_dir_all(&work);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_brings_no_links_devices_or_setuid() {
        use std::os::unix::fs::PermissionsExt;
        let t = std::env::temp_dir().join(format!("vminstall-safe-{}", std::process::id()));
        let (from, to) = (t.join("from"), t.join("to"));
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("tool"), "x").unwrap();
        std::fs::set_permissions(from.join("tool"), std::fs::Permissions::from_mode(0o4755)).unwrap();
        sanitize(&from).unwrap();
        assert_eq!(std::fs::metadata(from.join("tool")).unwrap().permissions().mode() & 0o7777, 0o755);
        // a symlink out of the VM's directory is refused
        std::os::unix::fs::symlink("/etc", from.join("sub/etc")).unwrap();
        assert!(merge(&from, &to, &|_| false, Path::new("")).is_err());
        assert!(!to.join("sub/etc").exists());
        // a FIFO is refused before anything else happens
        let fifo = std::ffi::CString::new(from.join("pipe").to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        assert!(sanitize(&from).is_err());
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn missing_programs_stop_an_install_before_it_starts() {
        let t = std::env::temp_dir().join(format!("vminstall-programs-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        let pkg = |s: &str| {
            std::fs::write(t.join("mothership-package.json"), s).unwrap();
            package::load(&t).unwrap()
        };
        assert_eq!(check_programs(&pkg(r#"{"id": "a", "version": "1", "disks": {"d": {}}, "host_programs": ["sh", "tar"]}"#)), Ok(None));
        let e = check_programs(&pkg(r#"{"id": "pixelos", "version": "1", "disks": {"d": {}}, "host_programs": ["sh", "resize.f2fs-gone"]}"#)).unwrap_err();
        assert!(e.contains("pixelos") && e.contains("resize.f2fs-gone"), "{e}");
        // a package that doesn't say is never refused for it
        assert!(check_programs(&pkg(r#"{"id": "quiet", "version": "1", "disks": {"d": {}}}"#)).is_ok());
        assert_eq!(with_hint(Err("step failed".into()), &Some("x (apt-get install y)".into())).unwrap_err(),
                   "step failed; missing on the phone, perhaps the reason: x (apt-get install y)");
        std::fs::write(t.join("step"), "#!/usr/bin/no-such-shell\n").unwrap();
        assert_eq!(interpreter(&t.join("step")), "/usr/bin/no-such-shell");
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn ids_and_paths() {
        assert!(valid_id("pixelos") && valid_id("ubuntu-desktop"));
        assert!(!valid_id("") && !valid_id("../x") && !valid_id("Pixel OS"));
        assert!(inside("disk.img") && inside("seed/user-data"));
        assert!(!inside("/etc/passwd") && !inside("../x") && !inside("a/../../b"));
    }

    #[test]
    fn an_update_keeps_what_the_package_keeps() {
        let base = std::env::temp_dir().join(format!("mship-vminstall-{}", std::process::id()));
        let (from, to) = (base.join("pkg"), base.join("vm"));
        for d in [&from.join("seed"), &to.join("seed")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(from.join("vm.json"), "new").unwrap();
        std::fs::write(from.join("hdd.raw"), "fresh disk").unwrap();
        std::fs::write(from.join("seed/user-data"), "fresh seed").unwrap();
        std::fs::write(to.join("vm.json"), "old").unwrap();
        std::fs::write(to.join("hdd.raw"), "the user's disk").unwrap();
        std::fs::write(to.join("seed/used"), "").unwrap();
        std::fs::write(to.join("qemu.log"), "log").unwrap();
        merge(&from, &to, &|f| ["hdd.raw", "seed"].contains(&f), Path::new("")).unwrap();
        let rd = |p: &str| std::fs::read_to_string(to.join(p)).unwrap();
        assert_eq!(rd("vm.json"), "new");
        assert_eq!(rd("hdd.raw"), "the user's disk");
        assert!(!to.join("seed/user-data").exists(), "the used seed stays as it was");
        assert_eq!(rd("qemu.log"), "log");
        // what the package before it brought and this one doesn't have goes; the user's and the VM's own stay
        std::fs::write(to.join("old.ko"), "old").unwrap();
        let pkg = package::parse(&serde_json::json!({"id": "a", "version": "2", "keep": ["seed"], "disks": {"hdd.raw": {}}})).unwrap();
        let old = Record { files: ["vm.json", "old.ko", "seed/used", "hdd.raw"].map(|f| (f.to_string(), Default::default())).into(), ..Default::default() };
        remove_old(&to, &old, &["vm.json".to_string()].into(), &pkg);
        assert!(!to.join("old.ko").exists() && to.join("vm.json").exists() && to.join("seed/used").exists() && to.join("hdd.raw").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
