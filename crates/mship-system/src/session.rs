//! The host session's phone-specific settings, written before sway starts (mship-sway.service ExecStartPre), so the
//! sway config itself names no phone's parts: the panel's connector and scale, the touchscreen mapped to it, the gap
//! over a camera cutout, every other connector disabled (lent to VMs), and the KMS device for wlroots. Found with
//! mship_core::device; device.json panel.scale / panel.top_inset (px) refine them.

use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mship_core::device;

use crate::Res;

pub const SWAY_CONF: &str = "/run/mothership/sway/device.conf";
pub const SWAY_ENV: &str = "/run/mothership/sway/env";

/// The sway lines for this panel and these other connectors.
pub fn sway_conf(p: &device::Panel, others: &[String], top_inset: u64) -> String {
    let mut s = format!(
        "# written by mship-system session-setup (mship_core::device)\n\
         output {o} scale {scale} bg #242424 solid_color\n\
         input type:touch map_to_output {o}\n",
        o = p.output,
        scale = p.scale,
    );
    if top_inset > 0 {
        s += &format!("workspace terminal gaps top {top_inset}\n");
    }
    for o in others {
        s += &format!("output {o} disable\n");
    }
    s
}

/// Every connector but the panel's (an external display is lent to VMs, never sway's).
fn other_connectors(panel: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let (card, out) = n.split_once('-')?;
            (card.starts_with("card") && out != panel && !out.starts_with("Writeback")).then(|| out.to_string())
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The graphics nodes udev isn't done with. It gives a node its group first and writes its record after, so a node
/// with a record is one that sway, which isn't root, can open.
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

/// Without this sway can come before the group is on the card: it then runs without the GPU and never offers the
/// panel, so no VM has a picture until the next start.
fn wait_for_udev(start: Instant) {
    let left = || unready(Path::new("/dev/dri"), Path::new("/run/udev/data"));
    while !left().is_empty() {
        if start.elapsed() > Duration::from_secs(30) {
            eprintln!("session: udev isn't done with {:?} after 30 s, going on", left());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn setup() -> Res<()> {
    // the display controller registers seconds into the boot (after the GPU)
    let start = Instant::now();
    let panel = loop {
        if let Some(p) = device::panel() {
            break p;
        }
        if start.elapsed() > Duration::from_secs(30) {
            return Err("no built-in panel (DSI/eDP connector) after 30 s".into());
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    wait_for_udev(start);
    let inset = device::conf()["panel"]["top_inset"].as_u64().unwrap_or(0);
    std::fs::create_dir_all("/run/mothership/sway").map_err(|e| e.to_string())?;
    std::fs::write(SWAY_CONF, sway_conf(&panel, &other_connectors(&panel.output), inset)).map_err(|e| format!("{SWAY_CONF}: {e}"))?;
    std::fs::write(SWAY_ENV, format!("WLR_DRM_DEVICES={}\n", panel.card)).map_err(|e| format!("{SWAY_ENV}: {e}"))?;
    println!("session: panel {} ({}x{}, {}), scale {}", panel.output, panel.width, panel.height, panel.card, panel.scale);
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

    /// The example has every line this can write; the images' check runs sway on it (yocto screen.py).
    #[test]
    fn the_example_the_build_checks() {
        let p = device::Panel { output: "DSI-1".into(), card: "/dev/dri/card1".into(), width: 1080, height: 2520, refresh_hz: 90, dpi: 420, scale: 2.0 };
        assert_eq!(sway_conf(&p, &["DP-1".into()], 60), include_str!("device.conf.example"));
    }
}
