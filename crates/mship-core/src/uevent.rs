//! What the kernel tells without being asked, as file descriptors to wait on: uevents (NETLINK_KOBJECT_UEVENT), changes
//! of files and folders (inotify), of the network's links and addresses (rtnetlink), the end of a process (pidfd).

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

/// A non-blocking netlink socket in these multicast groups.
fn netlink(protocol: i32, groups: u32) -> std::io::Result<OwnedFd> {
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, protocol);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut sa: libc::sockaddr_nl = std::mem::zeroed();
        sa.nl_family = libc::AF_NETLINK as u16;
        sa.nl_groups = groups;
        if libc::bind(fd.as_raw_fd(), (&sa as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// Kernel uevents (NETLINK_KOBJECT_UEVENT, the kernel's multicast group), non-blocking.
pub fn uevents() -> std::io::Result<OwnedFd> {
    netlink(libc::NETLINK_KOBJECT_UEVENT, 1)
}

/// Readable when a network link or an IPv4 address changed ([`drain`] it).
pub fn network() -> std::io::Result<OwnedFd> {
    netlink(libc::NETLINK_ROUTE, (libc::RTMGRP_LINK | libc::RTMGRP_IPV4_IFADDR) as u32)
}

/// Readable when one of these paths changed as its mask says (libc::IN_*); [`drain`] it. Missing ones are left out.
pub fn inotify<P: AsRef<Path>>(paths: &[(P, u32)]) -> std::io::Result<OwnedFd> {
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        for (p, mask) in paths {
            if let Ok(c) = std::ffi::CString::new(p.as_ref().as_os_str().as_bytes()) {
                libc::inotify_add_watch(fd.as_raw_fd(), c.as_ptr(), *mask);
            }
        }
        Ok(fd)
    }
}

/// Readable once this process has ended.
pub fn pidfd(pid: i32) -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) }) }
}

/// Throw away what a non-blocking descriptor has to read.
pub fn drain(fd: RawFd) {
    let mut b = [0u8; 8192];
    while unsafe { libc::read(fd, b.as_mut_ptr().cast(), b.len()) } > 0 {}
}

/// The next pending uevent's text ("KEY=value" fields joined by NULs), if any.
pub fn read_uevent(fd: RawFd) -> Option<Vec<u8>> {
    let mut b = vec![0u8; 8192];
    let n = unsafe { libc::recv(fd, b.as_mut_ptr().cast(), b.len(), 0) };
    (n > 0).then(|| {
        b.truncate(n as usize);
        b
    })
}

/// Wait until one of `fds` is readable (or `timeout`); the readable ones.
pub fn poll(fds: &[RawFd], timeout: Option<Duration>) -> Vec<RawFd> {
    let mut p: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    let t = timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32);
    let n = unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, t) };
    if n <= 0 {
        return vec![];
    }
    p.iter().filter(|x| x.revents != 0).map(|x| x.fd).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_and_processes_say_when_they_change() {
        let d = std::env::temp_dir().join(format!("mship-uevent-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let soon = Some(Duration::from_secs(5));
        let fd = inotify(&[(d.clone(), libc::IN_CLOSE_WRITE), (d.join("missing"), libc::IN_CREATE)]).unwrap();
        assert!(poll(&[fd.as_raw_fd()], Some(Duration::ZERO)).is_empty());
        std::fs::write(d.join("a"), "1").unwrap();
        assert_eq!(poll(&[fd.as_raw_fd()], soon), [fd.as_raw_fd()]);
        drain(fd.as_raw_fd());
        assert!(poll(&[fd.as_raw_fd()], Some(Duration::ZERO)).is_empty());
        let mut c = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let p = pidfd(c.id() as i32).unwrap();
        assert!(poll(&[p.as_raw_fd()], Some(Duration::ZERO)).is_empty());
        c.kill().unwrap();
        assert_eq!(poll(&[p.as_raw_fd()], soon), [p.as_raw_fd()]);
        c.wait().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
