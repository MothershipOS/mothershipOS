//! The root made of the read-only images (yocto/): on the data partition of a phone without a partition for it, the folder
//! `mship-images` with `system.erofs` and `port.erofs`. The port lies over the system, both read-only; only the folders
//! of `WRITABLE` keep changes, in `mship-images/state/<folder>/upper`. So /usr is always exactly what was built.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::{cstr, log, mount};

const DIR: &str = "mship-images";
/// the folders that can be written: settings and the machine's identity, state and logs, the session's user, root's
const WRITABLE: [&str; 4] = ["etc", "var", "home", "root"];
/// where the two images are mounted while the overlays are made (in the initramfs)
const LAYERS: &str = "/newlayers";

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

/// The folder of the images on the mounted data partition, if both are there
pub fn find(data: &str) -> Option<PathBuf> {
    let d = Path::new(data).join(DIR);
    ["system.erofs", "port.erofs"].iter().all(|f| d.join(f).is_file()).then_some(d)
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

/// The images of `dir` as the new root. On an error nothing stays mounted.
pub fn mount_root(dir: &Path, root: &str) -> Result<Mounts, String> {
    let layers = [format!("{LAYERS}/port"), format!("{LAYERS}/system")];
    // only needed until the overlays have them
    let mut images = Mounts(vec![]);
    for (l, f) in layers.iter().zip(["port.erofs", "system.erofs"]) {
        mount_image(&dir.join(f), l, &mut images)?;
    }
    let mut mounts = Mounts(vec![]);
    stack(&layers, &dir.join("state"), root, &mut mounts)?;
    log(&format!("IMAGES {} mounted, changes in state/ ({})", dir.display(), WRITABLE.join(", ")));
    Ok(mounts)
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
    fn both_images_or_none() {
        let d = scratch("find");
        let data = d.to_str().unwrap();
        fs::create_dir_all(d.join(DIR)).unwrap();
        fs::write(d.join(DIR).join("system.erofs"), "").unwrap();
        assert_eq!(find(data), None);
        fs::write(d.join(DIR).join("port.erofs"), "").unwrap();
        assert_eq!(find(data), Some(d.join(DIR)));
        fs::remove_dir_all(d).unwrap();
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
