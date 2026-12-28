//! The VMM's processes. crosvm renames its process to the VM's name (`run --name`), so /proc/<pid>/comm and `pgrep
//! crosvm` don't find it: it is known by the program it runs.

use std::os::unix::ffi::OsStrExt;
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

/// Whether a process with this command line and environment is the launcher of the VM in this directory: mothershipd
/// gives it the directory as MSHIP_VM_DIR (mship-launch, or vm.json's "launcher"), by hand it is mship-launch's argument.
fn launches(cmdline: &[u8], environ: &[u8], dir: &Path) -> bool {
    let is_dir = |a: &[u8]| Path::new(std::ffi::OsStr::from_bytes(a)) == dir;
    if environ.split(|b| *b == 0).filter_map(|v| v.strip_prefix(b"MSHIP_VM_DIR=")).any(is_dir) {
        return true;
    }
    let mut args = cmdline.split(|b| *b == 0);
    args.next().is_some_and(|a| Path::new(std::ffi::OsStr::from_bytes(a)).file_name().is_some_and(|n| n == "mship-launch")) && args.next().is_some_and(is_dir)
}

/// The VM's launcher (its run.pid), if it runs. After a crash or a hard reset the file is still there and its number may
/// be any other process by now, so the process has to be this VM's launcher.
pub fn launcher(dir: &Path) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(dir.join("run.pid")).ok()?.trim().parse().ok()?;
    let read = |f: &str| std::fs::read(format!("/proc/{pid}/{f}")).unwrap_or_default();
    launches(&read("cmdline"), &read("environ"), dir).then_some(pid)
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

    #[test]
    fn a_reused_pid_is_not_the_launcher() {
        let d = Path::new("/vms/a");
        let run = b"/usr/local/bin/mship-launch\0";
        assert!(launches(run, b"HOME=/home/mship\0MSHIP_VM_DIR=/vms/a\0", d));
        assert!(launches(b"/bin/sh\0/home/dev/launch.sh\0", b"MSHIP_VM_DIR=/vms/a\0", d));
        assert!(launches(b"/usr/local/bin/mship-launch\0/vms/a\0", b"", d));
        assert!(!launches(run, b"MSHIP_VM_DIR=/vms/ab\0", d)); // another VM's
        assert!(!launches(b"-bash\0", b"HOME=/root\0", d));
        assert!(!launches(b"", b"", d)); // a kernel thread
        let t = std::env::temp_dir().join(format!("mship-vmm-{}", std::process::id()));
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(t.join("run.pid"), format!("{}\n", std::process::id())).unwrap();
        assert_eq!(launcher(&t), None); // alive, but this test
        std::fs::remove_dir_all(&t).unwrap();
    }
}
