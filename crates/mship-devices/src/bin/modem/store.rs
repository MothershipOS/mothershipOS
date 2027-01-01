//! What outlives this process: systemd's file descriptor store (`FileDescriptorStoreMax=` in the unit). It keeps what it is
//! given while the service restarts, after a crash too, and hands it to the next process. Without it, or if it refuses,
//! everything works, but nothing is kept.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

/// the first descriptor systemd passes
const FIRST: RawFd = 3;
/// more than that is a mistake
const MOST: RawFd = 64;

#[derive(Default)]
pub struct Store {
    /// systemd's notification socket; None: there is no store
    socket: Option<SocketAddr>,
}

impl Store {
    /// The store, and what it kept: (name, descriptor). Once, before any thread starts.
    pub fn open() -> (Self, Vec<(String, OwnedFd)>) {
        let var = |n: &str| std::env::var(n).ok();
        let fds = passed(var("LISTEN_PID"), var("LISTEN_FDS"), var("LISTEN_FDNAMES"));
        let kept = fds.into_iter().filter(|(_, fd)| unsafe { libc::fcntl(*fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0)
            .map(|(n, fd)| (n, unsafe { OwnedFd::from_raw_fd(fd) })).collect();
        let on = var("FDSTORE").and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n > 0);
        for n in ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES", "LISTEN_PIDFDID", "FDSTORE"] {
            unsafe { std::env::remove_var(n) }; // not for the programs this service runs
        }
        (Self { socket: var("NOTIFY_SOCKET").filter(|_| on).and_then(|s| address(&s)) }, kept)
    }

    pub fn there(&self) -> bool {
        self.socket.is_some()
    }

    /// Ok(false): later, systemd is busy.
    pub fn keep(&mut self, name: &str, fd: RawFd) -> std::io::Result<bool> {
        self.tell(&format!("FDSTORE=1\nFDNAME={name}"), Some(fd))
    }

    pub fn forget(&mut self, name: &str) -> std::io::Result<bool> {
        self.tell(&format!("FDSTOREREMOVE=1\nFDNAME={name}"), None)
    }

    fn tell(&mut self, text: &str, fd: Option<RawFd>) -> std::io::Result<bool> {
        let Some(to) = &self.socket else { return Ok(true) };
        let r = UnixDatagram::unbound().and_then(|s| {
            s.connect_addr(to)?;
            send(&s, text, fd)
        });
        match r {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => {
                self.socket = None;
                Err(e)
            }
        }
    }
}

fn address(s: &str) -> Option<SocketAddr> {
    match s.strip_prefix('@') {
        Some(n) => SocketAddr::from_abstract_name(n).ok(),
        None if s.starts_with('/') => SocketAddr::from_pathname(s).ok(),
        None => None,
    }
}

/// What systemd says it passed to this process (sd_listen_fds).
fn passed(pid: Option<String>, n: Option<String>, names: Option<String>) -> Vec<(String, RawFd)> {
    if pid.and_then(|p| p.parse::<u32>().ok()) != Some(std::process::id()) {
        return vec![];
    }
    let n = n.and_then(|n| n.parse::<RawFd>().ok()).filter(|n| (1..=MOST).contains(n)).unwrap_or(0);
    let names = names.unwrap_or_default();
    let mut names = names.split(':');
    (FIRST..FIRST + n).map(|fd| (names.next().unwrap_or("").to_string(), fd)).collect()
}

fn send(s: &UnixDatagram, text: &str, fd: Option<RawFd>) -> std::io::Result<()> {
    let mut iov = libc::iovec { iov_base: text.as_ptr() as *mut _, iov_len: text.len() };
    let mut room = [0u64; 4]; // aligned for a cmsghdr
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
    if let Some(fd) = fd {
        let one = size_of::<RawFd>() as u32;
        unsafe {
            m.msg_control = room.as_mut_ptr() as *mut _;
            m.msg_controllen = libc::CMSG_SPACE(one) as _;
            let c = libc::CMSG_FIRSTHDR(&m);
            ((*c).cmsg_level, (*c).cmsg_type, (*c).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(one) as _);
            (libc::CMSG_DATA(c) as *mut RawFd).write_unaligned(fd);
        }
    }
    match unsafe { libc::sendmsg(s.as_raw_fd(), &m, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) } {
        n if n < 0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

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
impl Store {
    pub fn to(path: &std::path::Path) -> Self {
        Self { socket: address(path.to_str().unwrap()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_systemd_passes() {
        let (me, s) = (std::process::id().to_string(), |t: &str| Some(t.to_string()));
        assert_eq!(passed(s(&me), s("2"), s("state:radio-1")), [("state".into(), 3), ("radio-1".into(), 4)]);
        assert_eq!(passed(s(&me), s("2"), None), [("".into(), 3), ("".into(), 4)]);
        // another process's, none, nonsense
        for (pid, n) in [(s("1"), s("2")), (None, s("2")), (s(&me), None), (s(&me), s("x")), (s(&me), s("-1")), (s(&me), s("100000"))] {
            assert!(passed(pid, n, s("state")).is_empty());
        }
        assert!(address("/run/systemd/notify").is_some() && address("@n").is_some());
        assert!(address("").is_none() && address("vsock:2:1234").is_none());
    }

    #[test]
    fn a_broken_store() {
        let null = std::fs::File::open("/dev/null").unwrap();
        let mut none = Store::default();
        assert!(!none.there() && none.keep("radio-1", null.as_raw_fd()).unwrap());
        // nobody listens: said once, then as without a store
        let mut gone = Store::to(std::path::Path::new("/nonexistent/notify"));
        assert!(gone.keep("radio-1", null.as_raw_fd()).is_err());
        assert!(!gone.there() && gone.keep("radio-1", null.as_raw_fd()).unwrap());
        // no vsock connection: a file, no descriptor, another kind of socket
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!((vm_of(null.as_raw_fd()), vm_of(-1), vm_of(a.as_raw_fd()), up(a.as_raw_fd())), (None, None, None, true));
        drop(b);
        assert!(!up(a.as_raw_fd()));
    }
}
