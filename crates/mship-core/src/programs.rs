//! The external programs mothershipOS runs: the one list behind the images' check (yocto tree.py: a build without one of
//! them fails), the self check (mship-check) and the message when a program is missing. A program the sources run and this
//! list lacks fails `cargo xtask check` (crates/mship-check/tests/guard.rs).

use std::path::{Path, PathBuf};

/// Where the phone looks for programs (systemd's PATH and the one VM packages' steps get have the same directories).
pub const PATH: &[&str] = &["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"];

pub const PROGRAMS: &[&str] = &[
    "amixer", "aplay", "awk", "bluetoothctl", "cat", "chmod", "chown", "chpasswd", "cp", "curl", "cut",
    "debugfs", "dnsmasq", "du", "e2fsck", "ethtool", "foot", "git", "grep", "gzip", "id", "ip", "iptables-legacy", "iw",
    "journalctl", "logger", "loginctl", "mkdir", "mkswap", "mktemp", "modprobe", "mount", "nmcli", "pkill", "pw-cat", "pw-cli", "pw-dump",
    "pw-link", "pw-loopback", "python3", "resize.f2fs", "resize2fs", "resolvectl", "rm", "runuser", "sed", "sh",
    "sha256sum", "ssh-keygen", "sshd", "swayidle", "sync", "sysctl", "systemctl", "systemd-run", "tar", "tc",
    "timedatectl", "timeout", "truncate", "udevadm", "umount", "wget", "wpa_supplicant", "wpctl", "wvkbd-mobintl", "xz",
    "zstd",
];

/// Only a phone with this hardware (device.json `hardware`) needs them.
pub const HARDWARE_PROGRAMS: &[(&str, &str)] = &[("cam", "cameras"), ("gst-launch-1.0", "cameras")];

/// How to get back what belongs to the images: nothing is installed on the phone itself.
pub const FIX: &str = "it belongs to the phone's images: install them again (mship-dev install, docs/dev-workflow.md)";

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

/// Those of `programs` the phone doesn't have.
pub fn missing<S: AsRef<str>>(programs: &[S]) -> Vec<String> {
    let mut v: Vec<String> = programs.iter().map(AsRef::as_ref).filter(|p| find(p).is_none()).map(String::from).collect();
    v.dedup();
    v
}

/// The message when starting `program` failed: a missing one by name.
pub fn failed(program: &str, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound && find(program).is_none() {
        return format!("{program} is missing on the phone: {FIX}");
    }
    format!("{program}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_program_is_named() {
        let e = std::process::Command::new("resize.f2fs-not-there").output().unwrap_err();
        assert!(failed("resize.f2fs-not-there", &e).starts_with("resize.f2fs-not-there is missing on the phone: "));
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
}
