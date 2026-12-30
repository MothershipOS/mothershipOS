//! A VM's disks, as its package declares them (mothership-package.json `disks`, docs/vm-packages.md).
//!
//! [`converge`] makes a disk what the declaration says, whatever is there: nothing, the disk of an older package, one
//! made by hand, one half written. [`check`] compares a disk with the same table. There is no other code that makes,
//! updates, repairs or judges a VM's disk, so an installed VM has the same disk on every phone.
//!
//! - [`gpt`]: GUID partition tables, [`sparse`]: Android sparse images

pub mod gpt;
pub mod sparse;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::{Component, Path};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

const MIB: u64 = 1 << 20;
/// sectors in a MiB
const S: u64 = MIB / gpt::SECTOR;

fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

// ---------------------------------------------------------------- the declaration
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    /// the disk's file in the VM's directory
    pub file: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// the package brings the disk itself; it is the user's from then on, at least this large
    Whole { min: u64 },
    Parts(Vec<Part>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub mib: u64,
    /// its (first) contents: a file of the package, raw or an Android sparse image
    pub image: Option<String>,
    /// the user's: carried over by every update and repair
    pub keep: bool,
    /// an f2fs grown to the partition. Only the last partition: its size is the user's choice, every other
    /// partition is at the same place on every phone
    pub grow: bool,
}

/// `disks` of a package: `{"disk.img": {"partitions": [...]}, "hdd.raw": {"min_gib": 32}}`.
pub fn parse(v: &Value) -> Result<Vec<Disk>> {
    let Some(o) = v.as_object().filter(|o| !o.is_empty()) else { bail!("\"disks\" must name at least one disk") };
    o.iter().map(|(file, d)| {
        ensure!(inside(file), "{file:?} is not a path inside the VM's directory");
        let kind = match d.get("partitions") {
            None => Kind::Whole { min: (d["min_gib"].as_u64().unwrap_or(0)) << 30 },
            Some(p) => Kind::Parts(parts(p).with_context(|| file.clone())?),
        };
        Ok(Disk { file: file.clone(), kind })
    }).collect()
}

fn inside(p: &str) -> bool {
    !p.is_empty() && Path::new(p).components().all(|c| matches!(c, Component::Normal(_)))
}

fn parts(v: &Value) -> Result<Vec<Part>> {
    let a = v.as_array().filter(|a| !a.is_empty()).context("\"partitions\" must be a list")?;
    let mut out: Vec<Part> = vec![];
    for (i, p) in a.iter().enumerate() {
        let name = p["name"].as_str().filter(|n| !n.is_empty() && n.len() <= 36 && n.is_ascii()).context("a partition needs a \"name\" (36 letters at most)")?;
        let mib = p["mib"].as_u64().filter(|m| (1..=1 << 24).contains(m)).with_context(|| format!("{name}: needs its size, \"mib\""))?;
        let image = p["image"].as_str().map(String::from);
        ensure!(image.as_deref().is_none_or(inside), "{name}: its image is not a path inside the package");
        let grow = match p.get("grow").map(|g| g.as_str()) {
            None => false,
            Some(Some("f2fs")) => true,
            Some(_) => bail!("{name}: \"grow\" can only be \"f2fs\""),
        };
        let keep = p["keep"].as_bool().unwrap_or(false);
        ensure!(!grow || i + 1 == a.len() && image.is_some() && keep, "{name}: only the last partition can grow, with an image and \"keep\"");
        ensure!(!out.iter().any(|o| o.name == name), "{name}: twice");
        out.push(Part { name: name.into(), mib, image, keep, grow });
    }
    Ok(out)
}

impl Disk {
    /// The files of the package that make up its partitions: (partition, image) that an update replaces.
    pub fn system_images(&self) -> Vec<(&str, &str)> {
        match &self.kind {
            Kind::Whole { .. } => vec![],
            Kind::Parts(p) => p.iter().filter(|p| !p.keep).filter_map(|p| Some((p.name.as_str(), p.image.as_deref()?))).collect(),
        }
    }
}

/// Where the partitions are, one after the other from 1 MiB on. `last`: the size of a last partition that can grow.
fn table(parts: &[Part], last: u64) -> Vec<gpt::Partition> {
    let mut first = S;
    parts.iter().map(|p| {
        let n = if p.grow { last } else { p.mib * S };
        first += n;
        gpt::Partition { name: p.name.clone(), first: first - n, last: first - 1 }
    }).collect()
}

/// The sectors of a disk with this table: 1 MiB after the last partition, for the backup GPT.
fn sectors(t: &[gpt::Partition]) -> u64 {
    t.last().map_or(S, |p| p.last + 1) + S
}

/// The size of the partition that can grow on a disk that has it (whole MiB, as [`table`] places it).
fn grown(parts: &[Part], have: &[gpt::Partition]) -> Option<u64> {
    let p = parts.last().filter(|p| p.grow)?;
    have.iter().find(|h| h.name == p.name).map(|h| (h.last + 1 - h.first).next_multiple_of(S))
}

// ---------------------------------------------------------------- checking
/// Does the disk have the table its package declares? Err: what differs. Reads the table only.
pub fn check(dir: &Path, d: &Disk) -> Result<()> {
    let f = &d.file;
    let path = dir.join(f);
    let len = std::fs::metadata(&path).ok().filter(|m| m.is_file()).with_context(|| format!("{f} is not there"))?.len();
    let parts = match &d.kind {
        Kind::Whole { min } => {
            ensure!(len >= *min, "{f} is smaller than its package says ({} instead of {} GiB)", len >> 30, min >> 30);
            return Ok(());
        }
        Kind::Parts(p) => p,
    };
    let have = gpt::read(&mut File::open(&path).with_context(|| f.clone())?).with_context(|| f.clone())?;
    if let Some(p) = parts.iter().find(|p| !have.iter().any(|h| h.name == p.name)) {
        bail!("{f} has no partition {}", p.name);
    }
    let want = table(parts, grown(parts, &have).unwrap_or(0));
    if let Some(h) = have.iter().find(|h| !want.contains(h)) {
        bail!("{f}: the partition {} is not where its package puts it", h.name);
    }
    ensure!(have == want, "{f}: its partitions are in another order than its package's");
    ensure!(len == sectors(&want) * gpt::SECTOR, "{f} doesn't have the size of its partitions");
    Ok(())
}

// ---------------------------------------------------------------- making
/// Make the disk what its package declares; `keep` partitions and whole disks keep their contents.
///
/// - the table is right already: the images are written into their partitions, but for those that hold theirs (`has`,
///   by partition name)
/// - no disk, or another table: a new disk is made next to the old one, the `keep` partitions copied into it, and
///   takes its place when it is complete. Until then the old one is as it was.
///
/// `gib`: the user's choice of the size, for a new disk only.
pub fn converge(dir: &Path, d: &Disk, gib: Option<u64>, has: &dyn Fn(&str) -> bool) -> Result<()> {
    let path = dir.join(&d.file);
    let parts = match &d.kind {
        Kind::Whole { min } => {
            let f = File::options().write(true).open(&path)
                .with_context(|| format!("the package brings no {}, and the VM has none", d.file))?;
            let want = gib.map_or(*min, |g| (g << 30).max(*min));
            if f.metadata()?.len() < want {
                f.set_len(want)?;
                println!("{}: {} GiB", d.file, want >> 30);
            }
            return Ok(());
        }
        Kind::Parts(p) => p,
    };
    // everything fits, before anything is written
    for p in parts {
        if let Some(i) = &p.image {
            let size = image_size(&dir.join(i))?;
            ensure!(size <= p.mib * MIB, "{i} ({size} B) does not fit its partition {} ({} MiB)", p.name, p.mib);
        }
    }
    let mut old = match File::options().read(true).write(true).open(&path) {
        Ok(f) => Some(f),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context(d.file.clone()),
    };
    let have = match &mut old {
        // what a disk without a readable table holds can't be told: it is not thrown away
        Some(f) => gpt::read(f).with_context(|| format!("{}: its partition table can't be read, so its data can't be carried over; move it away to start with an empty one", d.file))?,
        None => vec![],
    };
    let declared = parts.last().filter(|p| p.grow).map_or(0, |p| gib.map_or(p.mib, |g| (g * 1024).max(p.mib)) * S);
    let want = table(parts, grown(parts, &have).unwrap_or(declared));
    let len = sectors(&want) * gpt::SECTOR;
    if let Some(f) = old.as_mut().filter(|f| have == want && f.metadata().is_ok_and(|m| m.len() == len)) {
        for (p, at) in parts.iter().zip(&want) {
            let Some(img) = p.image.as_deref().filter(|_| !p.keep && !has(&p.name)) else { continue };
            clear(f, at).with_context(|| format!("{}: clearing {}", d.file, p.name))?;
            put(&dir.join(img), f, at.offset())?;
            println!("{} <- {img}", p.name);
        }
        f.sync_all()?;
        return Ok(());
    }
    rebuild(dir, d, parts, &want, old.as_mut().map(|f| (f, have.as_slice())))
}

fn rebuild(dir: &Path, d: &Disk, parts: &[Part], want: &[gpt::Partition], mut old: Option<(&mut File, &[gpt::Partition])>) -> Result<()> {
    let (path, new, tmp) = (dir.join(&d.file), dir.join(format!("{}.new", d.file)), dir.join(format!("{}.part", d.file)));
    // of a run that was cut off: gone before the space is counted
    for f in [&new, &tmp] {
        let _ = std::fs::remove_file(f);
    }
    let kept = |p: &Part, old: &Option<(&mut File, &[gpt::Partition])>| p.keep.then(|| old.as_ref()?.1.iter().find(|h| h.name == p.name).cloned()).flatten();
    let mut need = 64 * MIB; // the filesystem's own
    for (p, at) in parts.iter().zip(want) {
        if let (Some(from), Some((f, _))) = (kept(p, &old), &mut old) {
            ensure!(from.size() <= at.size(), "{}: the partition {} is larger than its package's: its data would not fit", d.file, p.name);
            need += extents(f, &from)?.iter().map(|(_, n)| n).sum::<u64>();
        } else if let Some(i) = &p.image {
            // a growing one is made in a file of its own first
            need += std::fs::metadata(dir.join(i))?.len() * if p.grow { 2 } else { 1 };
        }
    }
    let free = free_bytes(dir)?;
    ensure!(free >= need, "not enough free space to make {}: {} MiB needed, {} MiB free", d.file, need / MIB, free / MIB);
    let r = (|| {
        let mut f = File::options().read(true).write(true).create_new(true).open(&new).with_context(|| new.display().to_string())?;
        f.set_len(sectors(want) * gpt::SECTOR)?;
        gpt::write(&mut f, sectors(want), want)?;
        for (p, at) in parts.iter().zip(want) {
            if let (Some(from), Some((o, _))) = (kept(p, &old), &mut old) {
                copy(o, &extents(o, &from)?, from.offset(), &mut f, at.offset())?;
                println!("{}: kept", p.name);
            } else if let Some(i) = &p.image {
                if p.grow { put_grown(&dir.join(i), &tmp, &mut f, at)? } else { put(&dir.join(i), &mut f, at.offset())? }
                println!("{} <- {i}", p.name);
            } else {
                println!("{}: empty", p.name);
            }
        }
        f.sync_all()?;
        std::fs::rename(&new, &path)?;
        // the new name survives a power cut
        File::open(path.parent().unwrap_or(dir))?.sync_all()?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&tmp);
    if r.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    r
}

fn free_bytes(p: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes())?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    ensure!(unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0, "{}: {}", p.display(), std::io::Error::last_os_error());
    Ok(s.f_bavail as u64 * s.f_frsize as u64)
}

/// Where a partition has data (the rest are holes): (offset in the disk, bytes).
fn extents(f: &File, p: &gpt::Partition) -> Result<Vec<(u64, u64)>> {
    let end = (p.offset() + p.size()).min(f.metadata()?.len());
    let seek = |at: u64, how| unsafe { libc::lseek(f.as_raw_fd(), at as libc::off_t, how) };
    let (mut at, mut out) = (p.offset(), vec![]);
    while at < end {
        let data = seek(at, libc::SEEK_DATA);
        if data < 0 {
            let e = std::io::Error::last_os_error();
            ensure!(e.raw_os_error() == Some(libc::ENXIO), "looking for data: {e}"); // ENXIO: only a hole is left
            break;
        }
        let data = data as u64;
        if data >= end {
            break;
        }
        let hole = seek(data, libc::SEEK_HOLE);
        ensure!(hole >= 0, "looking for holes: {}", std::io::Error::last_os_error());
        at = (hole as u64).min(end);
        out.push((data, at - data));
    }
    Ok(out)
}

/// Copy these extents; `from` in the source is `to` in the destination.
fn copy(src: &mut File, extents: &[(u64, u64)], from: u64, dst: &mut File, to: u64) -> Result<()> {
    for (at, n) in extents {
        src.seek(SeekFrom::Start(*at))?;
        dst.seek(SeekFrom::Start(to + at - from))?;
        copy_sparse(&mut src.take(*n), dst)?;
    }
    Ok(())
}

/// Copy, zeros skipped: the destination reads as zeros there already.
fn copy_sparse(src: &mut impl Read, dst: &mut File) -> Result<()> {
    let mut buf = vec![0u8; MIB as usize];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        if buf[..n].iter().all(|b| *b == 0) {
            dst.seek(SeekFrom::Current(n as i64))?;
        } else {
            dst.write_all(&buf[..n])?;
        }
    }
}

/// A hole over the partition: it reads as zeros, so nothing of the old image is left where the new one has holes
/// (dm-verity hashes those blocks as zeros), and the disk stays sparse.
fn clear(disk: &File, p: &gpt::Partition) -> Result<()> {
    let r = unsafe {
        libc::fallocate(disk.as_raw_fd(), libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE, p.offset() as libc::off_t, p.size() as libc::off_t)
    };
    ensure!(r == 0, "{}", std::io::Error::last_os_error());
    Ok(())
}

/// An image's size once expanded.
pub fn image_size(p: &Path) -> Result<u64> {
    let mut head = vec![];
    let f = File::open(p).with_context(|| p.display().to_string())?;
    let len = f.metadata()?.len();
    f.take(28).read_to_end(&mut head)?;
    Ok(if head.len() == 28 { sparse::expanded_size(&head).unwrap_or(len) } else { len })
}

/// Write an image (raw or Android sparse) into zeros at `at`.
fn put(img: &Path, disk: &mut File, at: u64) -> Result<()> {
    let mut f = File::open(img).with_context(|| img.display().to_string())?;
    let mut head = vec![];
    (&f).take(4).read_to_end(&mut head)?;
    f.rewind()?;
    if sparse::is_sparse(&head) {
        sparse::expand(&mut std::io::BufReader::new(f), disk, at).map(|_| ())
    } else {
        disk.seek(SeekFrom::Start(at))?;
        copy_sparse(&mut f, disk)
    }.with_context(|| img.display().to_string())
}

/// An f2fs image grown to its partition: in a file of its own (`tmp`), as resize.f2fs takes no offset.
fn put_grown(img: &Path, tmp: &Path, disk: &mut File, at: &gpt::Partition) -> Result<()> {
    let mut f = File::options().read(true).write(true).create_new(true).open(tmp).with_context(|| tmp.display().to_string())?;
    f.set_len(at.size())?;
    put(img, &mut f, 0)?;
    let st = std::process::Command::new("resize.f2fs").arg(tmp).stdout(std::process::Stdio::null()).status().context("resize.f2fs (f2fs-tools)")?;
    ensure!(st.success(), "resize.f2fs failed on {}", img.display());
    let all = gpt::Partition { name: String::new(), first: 0, last: at.last - at.first };
    let e = extents(&f, &all)?;
    copy(&mut f, &e, 0, disk, at.offset())
}

#[cfg(test)]
mod tests;
