//! The phone's one layout (host-layout.json): the data partition, found by its label, holds everything but the boot image.
//!
//! - `mship-images/current/` has `system.erofs` and `port.erofs`. The port lies over the system, both read-only; only the
//!   folders of `WRITABLE` keep changes, in `mship-images/state/<folder>/upper`. So /usr is always exactly what was built.
//! - `mship-images/previous/` is the set before: it takes over when `current` can't be mounted or doesn't come up.
//! - `FOLDERS` are mounted where the programs look for them; the partition itself is at `AT`.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::{cstr, log, mount};

// host-layout.json; a test compares them
const LABEL: &str = "mship-data";
const AT: &str = "/persist";
const DIR: &str = "mship-images";
const FILES: [&str; 2] = ["system.erofs", "port.erofs"];
/// the folders that can be written: settings and the machine's identity, state and logs, the session's user, root's
const WRITABLE: [&str; 4] = ["etc", "var", "home", "root"];
const FOLDERS: [(&str, &str); 2] = [("mothership", "/var/lib/mothership"), ("bluetooth", "/var/lib/bluetooth")];
/// where the two images are mounted while the overlays are made (in the initramfs)
const LAYERS: &str = "/newlayers";
/// starts that didn't come up, counted here and reset by `mship-system boot-ok` (/var/lib/mship-boot/attempts)
const ATTEMPTS: &str = "state/var/upper/lib/mship-boot/attempts";
const MAX_ATTEMPTS: u32 = 3;

// include/uapi/linux/loop.h
const LOOP_CTL_GET_FREE: libc::c_ulong = 0x4C82;
const LOOP_CONFIGURE: libc::c_ulong = 0x4C0A;
const LO_FLAGS_READ_ONLY: u32 = 1;
const LO_FLAGS_AUTOCLEAR: u32 = 4;

#[repr(C)]
struct LoopInfo64 {
    device: u64,
    inode: u64,
    rdevice: u64,
    offset: u64,
    sizelimit: u64,
    number: u32,
    encrypt_type: u32,
    encrypt_key_size: u32,
    flags: u32,
    file_name: [u8; 64],
    crypt_name: [u8; 64],
    encrypt_key: [u8; 32],
    init: [u64; 2],
}

#[repr(C)]
struct LoopConfig {
    fd: u32,
    block_size: u32,
    info: LoopInfo64,
    reserved: [u64; 8],
}

fn is_data(start: &[u8]) -> bool {
    let (magic, label) = (start.get(1024 + 56..1024 + 58), start.get(1024 + 120..1024 + 136));
    magic == Some(&[0x53, 0xef]) && label.is_some_and(|l| l.split(|b| *b == 0).next() == Some(LABEL.as_bytes()))
}

/// The phone's data partition: the one internal ext4 with the label. Two of them: neither, it isn't clear whose data is meant.
pub fn data_partition() -> Result<String, String> {
    let mut found = vec![];
    for e in fs::read_dir("/sys/class/block").into_iter().flatten().flatten() {
        let on_usb = fs::canonicalize(e.path()).is_ok_and(|p| p.to_string_lossy().contains("/usb"));
        if on_usb || !e.path().join("partition").exists() {
            continue;
        }
        let dev = format!("/dev/{}", e.file_name().to_string_lossy());
        let mut start = [0u8; 2048];
        if fs::File::open(&dev).and_then(|f| f.read_exact_at(&mut start, 0)).is_ok() && is_data(&start) {
            found.push(dev);
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!("no partition labelled {LABEL}")),
        _ => Err(format!("{} partitions labelled {LABEL}: {}", found.len(), found.join(", "))),
    }
}

fn complete(set: &Path) -> bool {
    FILES.iter().all(|f| set.join(f).is_file())
}

/// Images that lie directly in `mship-images` (as before there were sets) become `current`. Hard links: the boot image from
/// before finds them too, until `mship-dev install` removes them.
fn adopt(images: &Path) -> io::Result<()> {
    if !complete(images) || images.join("current").exists() || images.join("previous").exists() {
        return Ok(());
    }
    let new = images.join("adopt");
    let _ = fs::remove_dir_all(&new);
    fs::create_dir(&new)?;
    for f in FILES {
        fs::hard_link(images.join(f), new.join(f))?;
    }
    fs::rename(&new, images.join("current"))
}

/// `previous` becomes `current` (which is kept as `failed`), if there is one.
fn back(images: &Path) -> bool {
    let at = |n: &str| images.join(n);
    if !complete(&at("previous")) {
        return false;
    }
    if at("current").exists() {
        let _ = fs::remove_dir_all(at("failed"));
        if fs::rename(at("current"), at("failed")).is_err() {
            return false;
        }
    }
    fs::rename(at("previous"), at("current")).is_ok()
}

/// The set to start, after 3 starts that didn't come up the one before it: (its folder, unfinished starts). The partition is
/// mounted at `data`, the overlays aren't yet.
fn choose(data: &Path) -> Result<(PathBuf, u32), String> {
    let images = data.join(DIR);
    adopt(&images).map_err(|e| format!("{}: {e}", images.display()))?;
    let mut n = fs::read_to_string(images.join(ATTEMPTS)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    if n >= MAX_ATTEMPTS {
        let _ = fs::write(images.join(ATTEMPTS), "0\n");
        unsafe { libc::sync() };
        if !back(&images) {
            return Err(format!("{n} starts didn't come up, and there are no images from before"));
        }
        log(&format!("IMAGES_BACK {n} starts didn't come up: the images from before"));
        n = 0;
    } else if !complete(&images.join("current")) {
        // an update that was cut off between its two renames, or no images at all
        if !back(&images) {
            return Err(format!("no images in {DIR}/current"));
        }
        log("IMAGES_BACK current is not complete: the images from before");
    }
    Ok((images.join("current"), n))
}

/// The mounts made so far; undone, the last one first, unless `keep` is called.
pub struct Mounts(Vec<String>);

impl Mounts {
    fn add(&mut self, src: &str, at: &str, fstype: &str, flags: libc::c_ulong, options: Option<&str>) -> Result<(), String> {
        mount(src, at, fstype, flags, options).map_err(|e| format!("{fstype} on {at}: {e}"))?;
        self.0.push(at.into());
        Ok(())
    }

    pub fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for Mounts {
    fn drop(&mut self) {
        for m in self.0.iter().rev() {
            unsafe { libc::umount2(cstr(m).as_ptr(), libc::MNT_DETACH) };
        }
    }
}

/// Mount an image read-only at `at`, on a loop device that frees itself when it is unmounted.
fn mount_image(file: &Path, at: &str, mounts: &mut Mounts) -> Result<(), String> {
    let e = |what: &str, e: io::Error| format!("{}: {what}: {e}", file.display());
    let image = fs::File::open(file).map_err(|x| e("open", x))?;
    let control = fs::OpenOptions::new().read(true).write(true).open("/dev/loop-control").map_err(|x| e("/dev/loop-control", x))?;
    let n = unsafe { libc::ioctl(control.as_raw_fd(), LOOP_CTL_GET_FREE as _) };
    if n < 0 {
        return Err(e("no free loop device", io::Error::last_os_error()));
    }
    let dev = format!("/dev/loop{n}");
    // open until it is mounted: AUTOCLEAR frees it with its last user
    let l = fs::File::open(&dev).map_err(|x| e(&dev, x))?;
    let mut c: LoopConfig = unsafe { std::mem::zeroed() };
    c.fd = image.as_raw_fd() as u32;
    c.info.flags = LO_FLAGS_READ_ONLY | LO_FLAGS_AUTOCLEAR;
    if unsafe { libc::ioctl(l.as_raw_fd(), LOOP_CONFIGURE as _, &c) } < 0 {
        return Err(e(&dev, io::Error::last_os_error()));
    }
    fs::create_dir_all(at).map_err(|x| e(at, x))?;
    mounts.add(&dev, at, "erofs", libc::MS_RDONLY, None)
}

/// overlayfs's lowerdir: the layers (the upper one first) that have the folder
fn lower(layers: &[String], folder: &str) -> String {
    layers.iter().map(|l| format!("{l}/{folder}")).filter(|d| Path::new(d).is_dir()).collect::<Vec<_>>().join(":").replace("/:", ":").trim_end_matches('/').into()
}

/// The layers as one root at `root`: read-only, with the WRITABLE folders kept in `state`.
fn stack(layers: &[String], state: &Path, root: &str, mounts: &mut Mounts) -> Result<(), String> {
    mounts.add("mship-system", root, "overlay", libc::MS_RDONLY, Some(&format!("lowerdir={}", lower(layers, ""))))?;
    for f in WRITABLE {
        let at = format!("{root}/{f}");
        let (upper, work) = (state.join(f).join("upper"), state.join(f).join("work"));
        let e = |x: io::Error| format!("{}: {x}", upper.display());
        fs::DirBuilder::new().recursive(true).mode(0o755).create(state.join(f)).map_err(e)?;
        if !upper.is_dir() {
            // the merged folder shows the upper one's owner and mode: as in the images
            let m = fs::metadata(&at).map_err(|x| format!("{at}: {x}"))?;
            fs::create_dir(&upper).map_err(e)?;
            std::os::unix::fs::chown(&upper, Some(m.uid()), Some(m.gid())).map_err(e)?;
            fs::set_permissions(&upper, fs::Permissions::from_mode(m.mode() & 0o7777)).map_err(e)?;
        }
        fs::create_dir_all(&work).map_err(e)?;
        let options = format!("lowerdir={},upperdir={},workdir={}", lower(layers, f), upper.display(), work.display());
        mounts.add(&format!("mship-{f}"), &at, "overlay", 0, Some(&options))?;
    }
    Ok(())
}

/// The images of `set` as the new root.
fn mount_set(set: &Path, state: &Path, root: &str) -> Result<Mounts, String> {
    let layers = [format!("{LAYERS}/port"), format!("{LAYERS}/system")];
    // only needed until the overlays have them
    let mut images = Mounts(vec![]);
    for (l, f) in layers.iter().zip(["port.erofs", "system.erofs"]) {
        mount_image(&set.join(f), l, &mut images)?;
    }
    let mut mounts = Mounts(vec![]);
    stack(&layers, state, root, &mut mounts)?;
    Ok(mounts)
}

/// The partition (mounted at `data`) at its place in the root too, and its folders at theirs.
fn place(data: &str, root: &str, mounts: &mut Mounts) -> Result<(), String> {
    let at = format!("{root}{AT}");
    for (f, _) in FOLDERS {
        let d = Path::new(data).join(f);
        if !d.is_dir() {
            fs::DirBuilder::new().mode(if f == "bluetooth" { 0o700 } else { 0o755 }).create(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
    }
    let flags = libc::MS_NOATIME | libc::MS_NOSUID | libc::MS_NODEV;
    mounts.add(data, &at, "", libc::MS_BIND, None)?;
    mount("none", &at, "", libc::MS_REMOUNT | libc::MS_BIND | flags, None).map_err(|e| format!("{at}: {e}"))?;
    for (f, to) in FOLDERS {
        mounts.add(&format!("{at}/{f}"), &format!("{root}{to}"), "", libc::MS_BIND, None)?;
    }
    Ok(())
}

/// The whole phone at `root`, from its partition mounted at `data`: (the mounts, this start's number). On an error nothing
/// stays mounted.
pub fn mount_root(data: &str, root: &str) -> Result<(Mounts, u32), String> {
    let images = Path::new(data).join(DIR);
    let (set, n) = choose(Path::new(data))?;
    let mut mounts = mount_set(&set, &images.join("state"), root).or_else(|e| {
        log(&format!("IMAGES_FAIL {e}"));
        if !back(&images) {
            return Err(e);
        }
        log("IMAGES_BACK they can't be mounted: the images from before");
        mount_set(&set, &images.join("state"), root)
    })?;
    if !Path::new(root).join("usr/lib/systemd/systemd").exists() {
        return Err("no systemd in the images".into());
    }
    place(data, root, &mut mounts)?;
    let attempts = Path::new(root).join("var/lib/mship-boot");
    let _ = fs::create_dir_all(&attempts);
    let _ = fs::write(attempts.join("attempts"), format!("{}\n", n + 1));
    unsafe { libc::sync() };
    log(&format!("IMAGES {} mounted, changes in {DIR}/state ({})", set.display(), WRITABLE.join(", ")));
    Ok((mounts, n + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn loop_structs_as_in_the_kernel() {
        assert_eq!((size_of::<LoopInfo64>(), size_of::<LoopConfig>()), (232, 304));
        assert_eq!((offset_of!(LoopInfo64, flags), offset_of!(LoopInfo64, file_name), offset_of!(LoopConfig, info)), (52, 56, 8));
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mship-init-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn as_in_host_layout_json() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../../host-layout.json")).unwrap();
        assert_eq!((&v["data"]["label"], &v["data"]["at"], &v["images"]["folder"]), (&LABEL.into(), &AT.into(), &DIR.into()));
        assert_eq!((&v["images"]["files"], &v["images"]["writable"]), (&FILES.to_vec().into(), &WRITABLE.to_vec().into()));
        let folders: Vec<_> = v["folders"].as_object().unwrap().iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap())).collect();
        assert_eq!(folders, FOLDERS);
    }

    #[test]
    fn the_partition_is_known_by_its_label() {
        let mut b = vec![0u8; 2048];
        assert!(!is_data(&b) && !is_data(&[]));
        b[1080..1082].copy_from_slice(&[0x53, 0xef]);
        b[1144..1154].copy_from_slice(b"mship-data");
        assert!(is_data(&b));
        b[1154] = b'2';
        assert!(!is_data(&b), "another label that starts the same");
    }

    fn set(d: &Path, name: &str, text: &str) {
        fs::create_dir_all(d.join(DIR).join(name)).unwrap();
        FILES.iter().for_each(|f| fs::write(d.join(DIR).join(name).join(f), text).unwrap());
    }

    fn started(d: &Path) -> Result<(String, u32), String> {
        choose(d).map(|(s, n)| (fs::read_to_string(s.join(FILES[0])).unwrap(), n))
    }

    #[test]
    fn which_images_start() {
        let d = scratch("choose");
        let fails = |n: &str| {
            let f = d.join(DIR).join(ATTEMPTS);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, n).unwrap();
        };
        assert!(started(&d).is_err(), "nothing there");
        // as before there were sets: they start, and the boot image from before still finds them
        set(&d, "", "flat");
        assert_eq!(started(&d), Ok(("flat".into(), 0)));
        assert!(complete(&d.join(DIR)) && complete(&d.join(DIR).join("current")));
        FILES.iter().for_each(|f| fs::remove_file(d.join(DIR).join(f)).unwrap());
        // two starts that didn't come up are fine, three aren't; without images from before: the RAM host, and then again
        fails("2\n");
        assert_eq!(started(&d), Ok(("flat".into(), 2)));
        fails("3\n");
        assert!(started(&d).is_err());
        assert_eq!(started(&d), Ok(("flat".into(), 0)));
        // with them: they are current from then on
        set(&d, "previous", "before");
        fails("3\n");
        assert_eq!(started(&d), Ok(("before".into(), 0)));
        assert_eq!(started(&d), Ok(("before".into(), 0)));
        assert!(!d.join(DIR).join("previous").exists() && complete(&d.join(DIR).join("failed")));
        // an update cut off between its renames
        fs::rename(d.join(DIR).join("current"), d.join(DIR).join("previous")).unwrap();
        set(&d, "next", "new");
        assert_eq!(started(&d), Ok(("before".into(), 0)));
        // half a set is none
        fs::remove_file(d.join(DIR).join("current").join(FILES[1])).unwrap();
        assert!(started(&d).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    /// As the_stack: the partition and its folders in their places, with the VMs in their folder and with a link in its place
    #[test]
    #[ignore = "needs a mount namespace"]
    fn the_places() {
        // the VMs in their folder; a link in its place; nothing but the images, as on a new phone
        for (link, vms) in [(false, true), (true, true), (false, false)] {
            let d = scratch("place");
            let (data, root) = (d.join("data"), d.join("root"));
            for x in ["persist", "var/lib/mothership", "var/lib/bluetooth"] {
                fs::create_dir_all(root.join(x)).unwrap();
            }
            fs::create_dir_all(data.join(DIR)).unwrap();
            if vms {
                fs::create_dir_all(data.join(if link { "vms/a" } else { "mothership/vms/a" })).unwrap();
            }
            if link {
                std::os::unix::fs::symlink(".", data.join("mothership")).unwrap();
            }
            let mut m = Mounts(vec![]);
            place(data.to_str().unwrap(), root.to_str().unwrap(), &mut m).unwrap();
            assert_eq!(root.join("var/lib/mothership/vms/a").is_dir(), vms);
            fs::write(root.join("var/lib/mothership/y"), "").unwrap();
            assert!(root.join("persist/mothership/y").exists());
            assert_eq!(fs::metadata(data.join("bluetooth")).unwrap().mode() & 0o777, 0o700);
            fs::write(root.join("var/lib/bluetooth/x"), "").unwrap();
            assert!(root.join("persist/bluetooth/x").exists());
            drop(m);
            assert_eq!(fs::read_dir(root.join("persist")).unwrap().count(), 0);
            fs::remove_dir_all(d).unwrap();
        }
    }

    /// unshare -Urm <test binary> --ignored: mounts for real, folders in the place of the images
    #[test]
    #[ignore = "needs a mount namespace"]
    fn the_stack() {
        let d = scratch("stack");
        let p = |x: &str| d.join(x);
        for (f, t) in [("system/etc/a", "system"), ("system/etc/b", "system"), ("port/etc/b", "port"), ("system/usr/x", "x"), ("system/var/v", "v"), ("system/home/h", ""), ("system/root/r", "")] {
            fs::create_dir_all(p(f).parent().unwrap()).unwrap();
            fs::write(p(f), t).unwrap();
        }
        fs::set_permissions(p("system/root"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir_all(p("new")).unwrap();
        let layers = [p("port"), p("system")].map(|x| x.to_str().unwrap().to_string());
        let root = p("new").to_str().unwrap().to_string();
        let read = |f: &str| fs::read_to_string(p("new").join(f)).unwrap();
        for round in 0..2 {
            let mut m = Mounts(vec![]);
            stack(&layers, &p("state"), &root, &mut m).unwrap();
            assert_eq!((read("etc/b"), read("usr/x")), ("port".into(), "x".into()));
            assert_eq!(read("etc/a"), if round == 0 { "system" } else { "changed" });
            fs::write(p("new/etc/a"), "changed").unwrap();
            assert!(fs::write(p("new/usr/x"), "").is_err(), "the system is read-only");
            assert_eq!(fs::metadata(p("new/root")).unwrap().mode() & 0o777, 0o700);
            drop(m);
            assert_eq!(fs::read_dir(p("new")).unwrap().count(), 0, "nothing stays mounted");
        }
        assert_eq!(fs::read_to_string(p("system/etc/a")).unwrap(), "system");
        // a folder that is missing in the images: an error, and all of it undone
        fs::remove_dir_all(p("system/home")).unwrap();
        let mut m = Mounts(vec![]);
        assert!(stack(&layers, &p("state2"), &root, &mut m).is_err());
        drop(m);
        assert_eq!(fs::read_dir(p("new")).unwrap().count(), 0);
    }
}
