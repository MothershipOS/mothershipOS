//! The external programs mothershipOS runs and the Ubuntu packages they come from: the one list behind the self check
//! (mship-check), `mship-system setup`'s packages and the message when a program is missing. A program the sources
//! run and this list lacks fails `cargo xtask check` (crates/mship-check/tests/guard.rs).

use std::path::{Path, PathBuf};

/// Where the phone looks for programs (systemd's PATH and the one VM packages' steps get have the same directories).
pub const PATH: &[&str] = &["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"];

/// (program, package)
pub const PROGRAMS: &[(&str, &str)] = &[
    ("adb", "adb"),
    ("amixer", "alsa-utils"),
    ("aplay", "alsa-utils"),
    ("apt-get", "apt"),
    ("awk", "mawk"),
    ("bluetoothctl", "bluez"),
    ("cam", "libcamera-tools"),
    ("cat", "coreutils"),
    ("chmod", "coreutils"),
    ("chown", "coreutils"),
    ("chpasswd", "passwd"),
    ("cp", "coreutils"),
    ("curl", "curl"),
    ("cut", "coreutils"),
    ("debugfs", "e2fsprogs"),
    ("dnsmasq", "dnsmasq-base"),
    ("dpkg-query", "dpkg"),
    ("du", "coreutils"),
    ("e2fsck", "e2fsprogs"),
    ("ethtool", "ethtool"),
    ("foot", "foot"),
    ("git", "git"),
    ("gst-launch-1.0", "gstreamer1.0-tools"),
    ("gzip", "gzip"),
    ("id", "coreutils"),
    ("ip", "iproute2"),
    ("iptables-legacy", "iptables"),
    ("iw", "iw"),
    ("grep", "grep"),
    ("logger", "bsdutils"),
    ("loginctl", "systemd"),
    ("mkswap", "util-linux"),
    ("mkdir", "coreutils"),
    ("mktemp", "coreutils"),
    ("modprobe", "kmod"),
    ("mount", "mount"),
    ("nmcli", "network-manager"),
    ("pkill", "procps"),
    ("pw-cli", "pipewire-bin"),
    ("pw-dump", "pipewire-bin"),
    ("pw-link", "pipewire-bin"),
    ("pw-loopback", "pipewire-bin"),
    ("python3", "python3"),
    ("resize.f2fs", "f2fs-tools"),
    ("resize2fs", "e2fsprogs"),
    ("resolvectl", "systemd-resolved"),
    ("rm", "coreutils"),
    ("runuser", "util-linux"),
    ("sed", "sed"),
    ("sh", "dash"),
    ("sha256sum", "coreutils"),
    ("ssh-keygen", "openssh-client"),
    ("sshd", "openssh-server"),
    ("swayidle", "swayidle"),
    ("sync", "coreutils"),
    ("sysctl", "procps"),
    ("systemctl", "systemd"),
    ("systemd-run", "systemd"),
    ("tar", "tar"),
    ("tc", "iproute2"),
    ("timedatectl", "systemd"),
    ("timeout", "coreutils"),
    ("truncate", "coreutils"),
    ("udevadm", "udev"),
    ("umount", "mount"),
    ("useradd", "passwd"),
    ("usermod", "passwd"),
    ("wget", "wget"),
    ("wpctl", "wireplumber"),
    ("wpa_supplicant", "wpasupplicant"),
    ("wvkbd-mobintl", "wvkbd"),
    ("xz", "xz-utils"),
    ("zstd", "zstd"),
];

/// The Ubuntu packages mothershipOS needs on every phone (`mship-system setup` installs them; a port that makes its
/// root another way has them in its own list: docs/ports.md).
pub const HOST_PACKAGES: &[&str] = &[
    // the session
    "sway", "swaybg", "swayidle", "seatd", "foot", "fonts-dejavu-core", "xkb-data", "grim", "wvkbd",
    "libgl1-mesa-dri", "libegl1", "libgles2", "libgbm1", "libgtk-4-1", "libadwaita-1-0",
    // network
    "network-manager", "wpasupplicant", "iw", "wireless-regdb", "rfkill", "dnsmasq-base", "iptables", "iproute2", "ethtool", "kmod", "bluez",
    // audio
    "alsa-utils", "alsa-ucm-conf", "pipewire", "pipewire-bin", "pipewire-alsa", "pipewire-pulse", "wireplumber", "libspa-0.2-bluetooth",
    // the VM store and VM packages (docs/vm-packages.md: what a package can count on)
    "curl", "ca-certificates", "xz-utils", "zstd", "git", "python3", "f2fs-tools", "e2fsprogs",
    // stopping an Android VM, settings
    "adb", "openssh-server", "openssh-client", "tzdata", "systemd-resolved",
];

/// In every Ubuntu base root already (essential, or in the base image).
pub const BASE_PACKAGES: &[&str] = &[
    "apt", "bsdutils", "coreutils", "dash", "dpkg", "e2fsprogs", "grep", "gzip", "mawk", "mount", "passwd", "procps", "sed", "tar", "util-linux", "systemd", "udev",
];

/// Installed only on a phone with the hardware: package, the hardware (device.json `hardware`).
pub const HARDWARE_PACKAGES: &[(&str, &str)] = &[("libcamera-tools", "cameras"), ("gstreamer1.0-tools", "cameras")];

/// The package a program comes from.
pub fn package(program: &str) -> Option<&'static str> {
    PROGRAMS.iter().find(|(p, _)| *p == program).map(|(_, k)| *k)
}

/// How to get a program: "apt-get install xz-utils".
pub fn fix(program: &str) -> String {
    match package(program) {
        Some(p) => format!("apt-get install {p}"),
        None if program.starts_with('/') => "install the mothershipOS release again (mship-system install <release>)".into(),
        None => format!("install the package that has {program} (apt-file search bin/{program})"),
    }
}

/// A program by name in `root`'s [`PATH`] (a path: itself), if it is there and executable.
pub fn find_in(root: &Path, program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let ok = |p: PathBuf| std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).then_some(p);
    let at = |p: &str| root.join(p.trim_start_matches('/'));
    if program.contains('/') {
        return ok(at(program));
    }
    PATH.iter().find_map(|d| ok(at(d).join(program)))
}

pub fn find(program: &str) -> Option<PathBuf> {
    find_in(Path::new("/"), program)
}

/// The programs a VM package's steps can count on (docs/vm-packages.md): what is looked at for a package that doesn't
/// list its own (mothership-package.json `host_programs`).
pub const PROMISED: &[&str] = &[
    "sh", "cat", "chmod", "cp", "cut", "du", "mkdir", "mktemp", "rm", "sha256sum", "truncate", "awk", "grep", "sed", "tar", "gzip", "xz", "curl", "git", "python3",
    "resize.f2fs", "e2fsck", "resize2fs", "debugfs",
];

/// A package's or the store's `host_programs`: program names, nothing else (they come from outside).
pub fn listed(v: &serde_json::Value) -> Option<Vec<String>> {
    let ok = |p: &&str| !p.is_empty() && p.len() <= 64 && !p.starts_with('-') && p.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
    Some(v.as_array()?.iter().filter_map(|p| p.as_str()).filter(ok).take(64).map(String::from).collect())
}

/// What unpacks an archive.
pub fn for_archive(file: &str) -> Vec<&'static str> {
    let by = [(".gz", "gzip"), (".tgz", "gzip"), (".xz", "xz"), (".txz", "xz"), (".zst", "zstd")];
    std::iter::once("tar").chain(by.iter().find(|(x, _)| file.ends_with(x)).map(|(_, p)| *p)).collect()
}

/// Those of `programs` the phone doesn't have, each with its fix: "resize.f2fs (apt-get install f2fs-tools)".
pub fn missing<S: AsRef<str>>(programs: &[S]) -> Vec<String> {
    let mut v: Vec<String> = programs.iter().map(AsRef::as_ref).filter(|p| find(p).is_none()).map(|p| format!("{p} ({})", fix(p))).collect();
    v.dedup();
    v
}

/// The message when starting `program` failed: a missing one by name, with what it takes to get it.
pub fn failed(program: &str, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound && find(program).is_none() {
        return format!("{program} is missing on the phone: {}", fix(program));
    }
    format!("{program}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_is_named_with_its_package() {
        let e = std::process::Command::new("resize.f2fs-not-there").output().unwrap_err();
        assert!(failed("resize.f2fs-not-there", &e).starts_with("resize.f2fs-not-there is missing on the phone: "));
        assert_eq!(fix("resize.f2fs"), "apt-get install f2fs-tools");
        assert!(fix("/usr/local/bin/mship-presenter").contains("release"));
        // there, but not startable: the system's own words
        let e = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(failed("tar", &e).starts_with("tar: "));
    }

    #[test]
    fn what_a_package_lists() {
        let v = serde_json::json!(["resize.f2fs", "/bin/sh", "a b", "-x", "", 3, "python3"]);
        assert_eq!(listed(&v).unwrap(), ["resize.f2fs", "python3"]);
        assert!(listed(&serde_json::Value::Null).is_none());
        assert_eq!(for_archive("p/package.tar.xz"), ["tar", "xz"]);
        assert_eq!(for_archive("package.tar"), ["tar"]);
        assert_eq!(missing(&["sh", "no-such-program"]).len(), 1);
    }

    #[test]
    fn every_program_comes_with_a_package_the_phone_gets() {
        for (prog, pkg) in PROGRAMS {
            assert!(
                HOST_PACKAGES.contains(pkg) || BASE_PACKAGES.contains(pkg) || HARDWARE_PACKAGES.iter().any(|(p, _)| p == pkg) || *prog == "wget",
                "{prog}: nothing installs its package {pkg}"
            );
        }
    }
}
