//! Before the home screen starts: the graphics nodes have their group, so that it, which isn't root, can open them.

use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::Res;

/// The graphics nodes udev isn't done with. It gives a node its group first and writes its record after, so a node
/// with a record is one that the session's user can open.
fn unready(dri: &Path, udev: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dri)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_char_device()))
        .filter(|e| e.metadata().is_ok_and(|m| !udev.join(record(m.rdev())).exists()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// The name of a character device's record in /run/udev/data.
fn record(rdev: u64) -> String {
    format!("c{}:{}", libc::major(rdev), libc::minor(rdev))
}

/// Without this it can come before the group is on the GPU's node, and would draw without the GPU.
pub fn setup() -> Res<()> {
    let start = Instant::now();
    let left = || unready(Path::new("/dev/dri"), Path::new("/run/udev/data"));
    while !left().is_empty() {
        if start.elapsed() > Duration::from_secs(30) {
            eprintln!("session: udev isn't done with {:?} after 30 s, going on", left());
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node without a record counts until udev wrote one; what isn't a device (by-path) never does.
    #[test]
    fn waits_for_udevs_record() {
        let d = std::env::temp_dir().join(format!("mship-session-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(record(libc::makedev(226, 1)), "c226:1");
        assert!(unready(Path::new("/dev/null"), &d).is_empty()); // no folder
        let dev = Path::new("/dev/net"); // tun: a character device of its own on every Linux
        if let Ok(m) = std::fs::metadata("/dev/net/tun") {
            assert_eq!(unready(dev, &d), [dev.join("tun")]);
            std::fs::write(d.join(record(m.rdev())), "").unwrap();
            assert!(unready(dev, &d).is_empty());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
