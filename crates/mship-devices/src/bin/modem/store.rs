//! The guests' vsock connections that outlive this process, in systemd's file descriptor store (mship_core::fdstore).

use std::os::fd::RawFd;

pub use mship_core::fdstore::Store;

/// The other end's CID, if this is a vsock connection that is still up.
pub fn vm_of(fd: RawFd) -> Option<u32> {
    if !up(fd) {
        return None;
    }
    let mut a: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::sockaddr_vm>() as libc::socklen_t;
    let r = unsafe { libc::getpeername(fd, &mut a as *mut _ as *mut _, &mut len) };
    (r == 0 && a.svm_family as i32 == libc::AF_VSOCK).then_some(a.svm_cid)
}

/// Is this connection still up?
pub fn up(fd: RawFd) -> bool {
    let over = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL | libc::POLLRDHUP;
    let mut p = libc::pollfd { fd, events: libc::POLLRDHUP, revents: 0 };
    fd >= 0 && unsafe { libc::poll(&mut p, 1, 0) } >= 0 && p.revents & over == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn what_is_no_vsock_connection() {
        // a file, no descriptor, another kind of socket
        let null = std::fs::File::open("/dev/null").unwrap();
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!((vm_of(null.as_raw_fd()), vm_of(-1), vm_of(a.as_raw_fd()), up(a.as_raw_fd())), (None, None, None, true));
        drop(b);
        assert!(!up(a.as_raw_fd()));
    }
}
