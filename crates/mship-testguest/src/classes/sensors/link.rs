//! What the radio and sensor classes share in the guest: raw consoles (/dev/hvc<N>) and vsock streams to the host, read
//! by a thread for as long as the guest runs, every chunk stamped with the guest's clock.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// the clock Android stamps sensor events with
pub fn boottime_ns() -> u64 {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[derive(Default)]
struct In {
    chunks: Vec<(u64, Vec<u8>)>,
    closed: bool,
}

pub struct Link {
    out: File,
    input: Arc<Mutex<In>>,
}

/// what a reader that nobody empties keeps at most
const CHUNKS: usize = 200_000;

impl Link {
    fn over(fd: File) -> Result<Self, String> {
        let input = Arc::new(Mutex::new(In::default()));
        let (mut r, i) = (fd.try_clone().map_err(|e| e.to_string())?, input.clone());
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            loop {
                let n = match r.read(&mut b) {
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => 0,
                };
                let mut i = i.lock().unwrap();
                if n == 0 {
                    i.closed = true;
                    return;
                }
                if i.chunks.len() < CHUNKS {
                    i.chunks.push((boottime_ns(), b[..n].to_vec()));
                }
            }
        });
        Ok(Self { out: fd, input })
    }

    /// The console `/dev/hvc<n>`, raw (no echo, no line editing).
    pub fn console(n: u32) -> Result<Self, String> {
        let path = format!("/dev/hvc{n}");
        let f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(&path).map_err(|e| format!("{path}: {e}"))?;
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(f.as_raw_fd(), &mut t) } == 0 {
            unsafe {
                libc::cfmakeraw(&mut t);
                libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t);
            }
        }
        Self::over(f)
    }

    /// A stream to the host (CID 2) port `port`.
    pub fn vsock(port: u32) -> Result<Self, String> {
        let e = |what: &str| format!("vsock host:{port}: {what}: {}", std::io::Error::last_os_error());
        let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(e("socket"));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut a: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        a.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        a.svm_cid = libc::VMADDR_CID_HOST;
        a.svm_port = port;
        if unsafe { libc::connect(fd.as_raw_fd(), (&raw const a).cast(), size_of::<libc::sockaddr_vm>() as libc::socklen_t) } != 0 {
            return Err(e("connect"));
        }
        Self::over(File::from(fd))
    }

    pub fn send(&mut self, b: &[u8]) -> Result<(), String> {
        self.out.write_all(b).map_err(|e| e.to_string())
    }

    /// What arrived since the last call, with its arrival times.
    pub fn take(&self) -> Vec<(u64, Vec<u8>)> {
        std::mem::take(&mut self.input.lock().unwrap().chunks)
    }

    /// The host closed it (everything before that may still wait in [`take`](Self::take)).
    pub fn closed(&self) -> bool {
        self.input.lock().unwrap().closed
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // a socket: end the reader too (a console's reader ends with the guest)
        unsafe { libc::shutdown(self.out.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

/// Call `f` every few milliseconds until it gives something or `ms` are over.
pub fn within<T>(ms: u64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
impl Link {
    /// One end of a socket pair, the other for the test.
    pub fn pair() -> (Self, std::os::unix::net::UnixStream) {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        (Self::over(File::from(OwnedFd::from(a))).unwrap(), b)
    }
}
