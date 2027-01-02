//! Requests to a running crosvm over its control socket (`<vm dir>/crosvm.sock`): what `crosvm <command> <socket>` does,
//! without starting that program. One SOCK_SEQPACKET packet with the request as JSON (crosvm's vm_control::VmRequest),
//! one with the answer (VmResponse).

use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

fn cvt(r: isize) -> Result<usize> {
    usize::try_from(r).map_err(|_| Error::last_os_error())
}

fn connect(socket: &Path, timeout: Duration) -> Result<OwnedFd> {
    let path = socket.as_os_str().as_bytes();
    unsafe {
        let mut sa: libc::sockaddr_un = std::mem::zeroed();
        if path.len() >= sa.sun_path.len() {
            return Err(Error::new(ErrorKind::InvalidInput, "the socket's path is too long"));
        }
        sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in sa.sun_path.iter_mut().zip(path) {
            *to = *from as libc::c_char;
        }
        let fd = OwnedFd::from_raw_fd(cvt(libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) as isize)? as i32);
        let t = libc::timeval { tv_sec: timeout.as_secs() as _, tv_usec: timeout.subsec_micros() as _ };
        for o in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
            cvt(libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, o, (&t as *const libc::timeval).cast(), size_of_val(&t) as u32) as isize)?;
        }
        cvt(libc::connect(fd.as_raw_fd(), (&sa as *const libc::sockaddr_un).cast(), size_of_val(&sa) as u32) as isize)?;
        Ok(fd)
    }
}

/// One request (VmRequest's JSON), its answer.
pub fn request(socket: &Path, req: &Value, timeout: Duration) -> Result<Value> {
    let fd = connect(socket, timeout)?;
    let msg = serde_json::to_vec(req)?;
    let mut buf = vec![0u8; 65536];
    let n = unsafe {
        cvt(libc::send(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), libc::MSG_NOSIGNAL))?;
        cvt(libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0))?
    };
    if n == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_slice(&buf[..n])?)
}

fn done(socket: &Path, req: Value, timeout: u64) -> Result<()> {
    match request(socket, &req, Duration::from_secs(timeout))? {
        Value::String(s) if s == "Ok" => Ok(()),
        // the battery's answer has a type of its own
        v if v["BatResponse"] == "Ok" => Ok(()),
        v => Err(Error::other(format!("crosvm: {v}"))),
    }
}

/// Freeze the vCPUs.
pub fn suspend(socket: &Path) -> Result<()> {
    done(socket, json!("SuspendVcpus"), 20)
}

pub fn resume(socket: &Path) -> Result<()> {
    done(socket, json!("ResumeVcpus"), 20)
}

/// End crosvm: the guest's plug is pulled.
pub fn stop(socket: &Path) -> Result<()> {
    done(socket, json!("Exit"), 10)
}

/// Press the guest's power button.
pub fn power_button(socket: &Path) -> Result<()> {
    done(socket, json!("Powerbtn"), 10)
}

/// (crosvm spells its battery types in kebab-case, its commands not.)
/// The goldfish battery reads `percent` and off the charger, whatever the phone's does.
pub fn fake_battery(socket: &Path, percent: u32) -> Result<()> {
    done(socket, json!({"BatCommand": ["goldfish", {"SetFakeBatConfig": percent}]}), 10)
}

/// The balloon's new size.
pub fn balloon(socket: &Path, bytes: u64) -> Result<()> {
    done(socket, json!({"BalloonCommand": {"Adjust": {"num_bytes": bytes, "wait_for_success": false}}}), 5)
}

/// `{"stats": {"available_memory", "swap_in", ...}, "balloon_actual"}` in bytes; the guest answers.
pub fn balloon_stats(socket: &Path) -> Result<Value> {
    let mut v = request(socket, &json!({"BalloonCommand": "Stats"}), Duration::from_secs(3))?;
    // (not by index: that panics where the answer is a plain word)
    match v.get_mut("BalloonStats").map(Value::take).unwrap_or_default() {
        Value::Null => Err(Error::other(format!("crosvm: {v}"))),
        s => Ok(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A crosvm that answers one request with `answer`: what it was asked.
    fn crosvm(name: &str, answer: &'static str) -> (std::path::PathBuf, std::thread::JoinHandle<String>) {
        let path = std::env::temp_dir().join(format!("mship-crosvm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let l = unsafe {
            let mut sa: libc::sockaddr_un = std::mem::zeroed();
            sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (to, from) in sa.sun_path.iter_mut().zip(path.as_os_str().as_bytes()) {
                *to = *from as libc::c_char;
            }
            let fd = OwnedFd::from_raw_fd(libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0));
            assert_eq!(libc::bind(fd.as_raw_fd(), (&sa as *const libc::sockaddr_un).cast(), size_of_val(&sa) as u32), 0);
            assert_eq!(libc::listen(fd.as_raw_fd(), 1), 0);
            fd
        };
        let t = std::thread::spawn(move || unsafe {
            let c = OwnedFd::from_raw_fd(libc::accept(l.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut()));
            let mut b = vec![0u8; 4096];
            let n = libc::recv(c.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0);
            libc::send(c.as_raw_fd(), answer.as_ptr().cast(), answer.len(), 0);
            String::from_utf8_lossy(&b[..n as usize]).into_owned()
        });
        (path, t)
    }

    #[test]
    fn speaks_vm_control() {
        let (p, t) = crosvm("stats", r#"{"BalloonStats":{"stats":{"available_memory":5,"swap_in":null},"balloon_actual":7}}"#);
        assert_eq!(balloon_stats(&p).unwrap()["balloon_actual"], 7);
        assert_eq!(t.join().unwrap(), r#"{"BalloonCommand":"Stats"}"#);
        let (p, t) = crosvm("word", r#""Ok""#);
        assert!(balloon_stats(&p).is_err());
        t.join().unwrap();
        let (p, t) = crosvm("adjust", r#""Ok""#);
        balloon(&p, 1 << 20).unwrap();
        assert_eq!(t.join().unwrap(), r#"{"BalloonCommand":{"Adjust":{"num_bytes":1048576,"wait_for_success":false}}}"#);
        let (p, t) = crosvm("battery", r#"{"BatResponse":"Ok"}"#);
        fake_battery(&p, 0).unwrap();
        assert_eq!(t.join().unwrap(), r#"{"BatCommand":["goldfish",{"SetFakeBatConfig":0}]}"#);
        let (p, t) = crosvm("refused", r#"{"Err":95}"#);
        assert!(suspend(&p).is_err());
        assert_eq!(t.join().unwrap(), r#""SuspendVcpus""#);
        std::fs::remove_file(&p).unwrap();
        assert!(resume(&p).is_err(), "no crosvm");
    }
}
