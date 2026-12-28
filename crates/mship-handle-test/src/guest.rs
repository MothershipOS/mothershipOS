//! Asking the test guest (crates/mship-testguest, transport.rs): one JSON line there, one back.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

/// the guest's server (vsock)
pub const PORT: u32 = 7799;

#[derive(Debug, Clone)]
pub enum Addr {
    Vsock(u32),
    /// tests on a PC: `mship-testguest serve <socket>`, or a QEMU console
    Unix(PathBuf),
}

fn vsock(cid: u32, wait: Duration) -> std::io::Result<File> {
    unsafe {
        let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let f = File::from_raw_fd(fd);
        let t = libc::timeval { tv_sec: wait.as_secs().max(1) as _, tv_usec: 0 };
        let len = std::mem::size_of_val(&t) as libc::socklen_t;
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const t).cast(), len);
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDTIMEO, (&raw const t).cast(), len);
        // its own option for connecting: a VM that is starting or frozen doesn't answer
        let c = libc::timeval { tv_sec: 3, tv_usec: 0 };
        libc::setsockopt(fd, libc::AF_VSOCK, 6 /* SO_VM_SOCKETS_CONNECT_TIMEOUT */, (&raw const c).cast(), len);
        let mut a: libc::sockaddr_vm = std::mem::zeroed();
        a.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        a.svm_cid = cid;
        a.svm_port = PORT;
        if libc::connect(fd, (&raw const a).cast(), std::mem::size_of_val(&a) as libc::socklen_t) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(f)
    }
}

fn exchange(r: impl std::io::Read, mut w: impl Write, line: &str) -> std::io::Result<String> {
    w.write_all(line.as_bytes())?;
    w.flush()?;
    let mut s = String::new();
    if BufReader::new(r).read_line(&mut s)? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(s)
}

/// One command; its result, or its error as the guest words it. "the test guest doesn't answer" is the transport's.
pub fn call(addr: &Addr, command: &str, args: Value, wait: Duration) -> Result<Value, String> {
    let line = format!("{}\n", json!({"cmd": command, "args": args}));
    let reply = match addr {
        Addr::Vsock(cid) => vsock(*cid, wait).and_then(|f| exchange(f.try_clone()?, f, &line)),
        Addr::Unix(p) => UnixStream::connect(p).and_then(|s| {
            s.set_read_timeout(Some(wait))?;
            exchange(s.try_clone()?, s, &line)
        }),
    }
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => format!("the test guest doesn't answer {command} within {} s", wait.as_secs()),
        std::io::ErrorKind::UnexpectedEof => format!("the test guest doesn't answer {command}: its server ended while running it (a crash: see kernel.log)"),
        _ => format!("the test guest doesn't answer {command}: {e}"),
    })?;
    let v: Value = serde_json::from_str(&reply).map_err(|e| format!("the test guest's answer to {command}: {e}"))?;
    if v["ok"] == true { Ok(v["result"].clone()) } else { Err(v["error"].as_str().unwrap_or("no reason given").to_string()) }
}
