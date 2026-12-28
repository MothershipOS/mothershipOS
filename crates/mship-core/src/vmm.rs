//! The VMM's processes. crosvm renames its process to the VM's name (`run --name`), so /proc/<pid>/comm and `pgrep
//! crosvm` don't find it: it is known by the program it runs.

use std::path::Path;

/// Whether `exe` (/proc/<pid>/exe) is crosvm's program, also one replaced since ("... (deleted)") or a second build
/// beside it ("crosvm-android").
fn is_crosvm(exe: &Path) -> bool {
    exe.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("crosvm"))
}

pub fn is_vmm(pid: u32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|e| is_crosvm(&e))
}

/// Whether this command line (/proc/<pid>/cmdline) runs the VM with this control socket (`crosvm stop <socket>` and
/// the other commands name it too, but do not `run`).
fn runs(cmdline: &[u8], socket: &Path) -> bool {
    let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
    args.contains(&b"run".as_slice()) && args.contains(&socket.as_os_str().as_encoded_bytes())
}

/// The crosvm processes running the VM in this directory.
pub fn of(dir: &Path) -> Vec<i32> {
    let socket = dir.join("crosvm.sock");
    std::fs::read_dir("/proc").into_iter().flatten().flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|p| is_vmm(*p) && std::fs::read(format!("/proc/{p}/cmdline")).is_ok_and(|c| runs(&c, &socket)))
        .map(|p| p as i32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_by_program_and_socket() {
        assert!(is_crosvm(Path::new("/opt/mship-gpu/bin/crosvm")));
        assert!(is_crosvm(Path::new("/opt/mship-gpu/bin/crosvm (deleted)")));
        assert!(!is_crosvm(Path::new("/usr/bin/mship-launch")));
        let s = Path::new("/vms/a/crosvm.sock");
        assert!(runs(b"/opt/crosvm\0--log-level=info\0run\0--name\0a\0--socket\0/vms/a/crosvm.sock\0", s));
        assert!(!runs(b"/opt/crosvm\0stop\0/vms/a/crosvm.sock\0", s));
        assert!(!runs(b"/opt/crosvm\0run\0--socket\0/vms/ab/crosvm.sock\0", s));
    }
}
