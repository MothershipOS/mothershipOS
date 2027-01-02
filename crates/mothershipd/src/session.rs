//! The session (user mship) as seen from the root daemon: its environment, and running things in it (VM launchers).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

pub const UI_USER: &str = "mship";
const HOME: &str = "/home/mship";

pub fn user() -> (u32, u32) {
    let name = std::ffi::CString::new(UI_USER).unwrap();
    let pw = unsafe { libc::getpwnam(name.as_ptr()) };
    if pw.is_null() { (1000, 1000) } else { unsafe { ((*pw).pw_uid, (*pw).pw_gid) } }
}

/// Its folder for sockets.
pub const RUN: &str = "/run/mship-session";
/// where its sound server is, and whatever else an image wants in it (KEY=value lines)
const ENV: &str = "/usr/share/mothership/session.env";

/// The session's folder, its user's alone. Before anything is started in it.
pub fn prepare() {
    use std::os::unix::fs::PermissionsExt;
    let (uid, gid) = user();
    let r = std::fs::create_dir_all(RUN)
        .and_then(|()| std::fs::set_permissions(RUN, std::fs::Permissions::from_mode(0o700)))
        .and_then(|()| std::os::unix::fs::chown(RUN, Some(uid), Some(gid)));
    if let Err(e) = r {
        println!("{RUN}: {e}");
    }
}

/// The environment of what runs as the session's user.
pub fn env() -> BTreeMap<String, String> {
    env_with(&std::fs::read_to_string(ENV).unwrap_or_default())
}

fn env_with(file: &str) -> BTreeMap<String, String> {
    let base = [
        ("XDG_RUNTIME_DIR", RUN), ("HOME", HOME), ("USER", UI_USER), ("LOGNAME", UI_USER),
        ("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin"),
    ];
    let lines = file.lines().map(str::trim).filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('='));
    base.into_iter().chain(lines).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// A cgroup's list of processes, to write to.
fn procs_of(cgroup: &Path) -> std::io::Result<std::fs::File> {
    let p = cgroup.join("cgroup.procs");
    std::fs::OpenOptions::new().write(true).open(&p).map_err(|e| std::io::Error::other(format!("its cgroup, {}: {e}", p.display())))
}

/// A command that runs `cmd` as the session user in the session's environment, in `cgroup` if given (a cgroup
/// directory: the child moves itself there before it drops root, so everything it starts is in it too).
fn command(cmd: &[&str], extra: &[(&str, &str)], cgroup: Option<&Path>) -> std::io::Result<Command> {
    let (uid, gid) = user();
    // opened here, not after the fork: an error there reads as if the program were missing
    let procs = cgroup.map(procs_of).transpose()?;
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..]).env_clear().envs(env()).envs(extra.iter().copied());
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let groups = supplementary_groups(uid, gid);
    // here, not with Command::uid/gid: std drops root before pre_exec runs, and setgroups needs root
    unsafe {
        c.pre_exec(move || {
            // after fork: raw calls only ("0" moves the writer)
            if let Some(procs) = &procs
                && libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1
            {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    c.current_dir("/");
    Ok(c)
}

fn supplementary_groups(uid: u32, gid: u32) -> Vec<libc::gid_t> {
    let name = std::ffi::CString::new(UI_USER).unwrap();
    let mut n: libc::c_int = 64;
    let mut groups = vec![0 as libc::gid_t; n as usize];
    let r = unsafe { libc::getgrouplist(name.as_ptr(), gid, groups.as_mut_ptr(), &mut n) };
    if r < 0 {
        return vec![gid];
    }
    groups.truncate(n as usize);
    let _ = uid;
    groups
}

/// Start detached (its own session) as the session user, output to `log` (owned by the user) or nowhere, in `cgroup`.
pub fn spawn_in(cmd: &[&str], extra: &[(&str, &str)], log: Option<&Path>, cgroup: Option<&Path>) -> std::io::Result<u32> {
    let mut c = command(cmd, extra, cgroup)?;
    match log {
        Some(path) => {
            // not through a symlink: the log is in a directory the session user owns
            use std::os::unix::fs::OpenOptionsExt;
            let f = std::fs::OpenOptions::new().write(true).create(true).truncate(true)
                .custom_flags(libc::O_NOFOLLOW).mode(0o644).open(path)?;
            if !f.metadata()?.is_file() {
                return Err(std::io::Error::other(format!("{}: not a regular file", path.display())));
            }
            let (uid, gid) = user();
            std::os::unix::fs::fchown(&f, Some(uid), Some(gid))?;
            c.stdout(f.try_clone()?).stderr(f);
        }
        None => {
            c.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    c.stdin(Stdio::null());
    use std::os::unix::process::CommandExt;
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = c.spawn()?;
    let pid = child.id();
    // reaped by a thread so it does not linger as a zombie when it exits
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_says_where_the_sound_is() {
        let e = env_with("# sound\nPULSE_SERVER=unix:/run/user/1000/pulse/native\n\nPATH=/bin\n");
        assert_eq!((e["PULSE_SERVER"].as_str(), e["PATH"].as_str(), e["XDG_RUNTIME_DIR"].as_str()), ("unix:/run/user/1000/pulse/native", "/bin", RUN));
    }

    #[test]
    fn a_missing_cgroup_is_named_not_the_program() {
        let e = procs_of(Path::new("/nowhere/vm-a")).unwrap_err();
        assert!(e.to_string().starts_with("its cgroup, /nowhere/vm-a/cgroup.procs: "), "{e}");
        assert_ne!(e.kind(), std::io::ErrorKind::NotFound); // that kind reads as a missing program
    }
}
