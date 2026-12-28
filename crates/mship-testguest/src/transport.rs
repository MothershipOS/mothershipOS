//! One request per line: `{"cmd": "<class>.<command>", "args": {...}}` -> `{"ok": true, "result": ...}` or
//! `{"ok": false, "error": "..."}`. Every connection has its own thread: a command that hangs holds up no other. State
//! a class keeps (open devices) lives until `guest.reset` starts the server afresh.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixListener;

use serde_json::{Value, json};

use crate::{builtin, classes};

/// the vsock port the server listens on (mship-handle-test: `guest::PORT`)
pub const PORT: u32 = 7799;

pub fn answer(command: &str, args: &Value) -> Value {
    let run = || match command.strip_prefix("guest.") {
        Some(c) => builtin::run(c, args),
        None => classes::run(command, args),
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(Ok(v)) => json!({"ok": true, "result": v}),
        Ok(Err(e)) => json!({"ok": false, "error": e}),
        Err(p) => {
            let why = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            json!({"ok": false, "error": format!("{command} panicked in the guest: {why}")})
        }
    }
}

fn client(r: impl std::io::Read, mut w: impl Write) {
    for line in BufReader::new(r).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(q) => answer(q["cmd"].as_str().unwrap_or_default(), &q["args"]),
            Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
        };
        if w.write_all(format!("{reply}\n").as_bytes()).and_then(|()| w.flush()).is_err() {
            return;
        }
        builtin::after_reply();
    }
}

pub fn serve_unix(path: &str) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    for c in UnixListener::bind(path)?.incoming().flatten() {
        std::thread::spawn(move || {
            if let Ok(r) = c.try_clone() {
                client(r, c);
            }
        });
    }
    Ok(())
}

/// Also on a console (kernel parameter `mshiptest.console=hvc1`): a VMM without vsock, e.g. QEMU on a PC.
pub fn serve_console() {
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let Some(dev) = cmdline.split_whitespace().find_map(|p| p.strip_prefix("mshiptest.console=")).map(|d| format!("/dev/{d}")) else { return };
    std::thread::spawn(move || {
        loop {
            if let Ok(f) = File::options().read(true).write(true).open(&dev)
                && let Ok(r) = f.try_clone()
            {
                unsafe {
                    use std::os::fd::AsRawFd;
                    let mut t: libc::termios = std::mem::zeroed();
                    libc::tcgetattr(f.as_raw_fd(), &mut t);
                    libc::cfmakeraw(&mut t);
                    libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t);
                }
                client(r, f);
            }
            std::thread::sleep(std::time::Duration::from_millis(200)); // no console yet, or the other side left
        }
    });
}

pub fn serve_vsock() -> std::io::Result<()> {
    let last = std::io::Error::last_os_error;
    unsafe {
        let l = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if l < 0 {
            return Err(last());
        }
        let mut a: libc::sockaddr_vm = std::mem::zeroed();
        a.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        a.svm_cid = libc::VMADDR_CID_ANY;
        a.svm_port = PORT;
        let len = std::mem::size_of_val(&a) as libc::socklen_t;
        if libc::bind(l, (&raw const a).cast(), len) != 0 || libc::listen(l, 16) != 0 {
            return Err(last());
        }
        loop {
            let c = libc::accept4(l, std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC);
            if c < 0 {
                if last().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(last());
            }
            let f = File::from_raw_fd(c);
            std::thread::spawn(move || {
                if let Ok(r) = f.try_clone() {
                    client(r, f);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_in_lines_out() {
        let mut out = vec![];
        client("{\"cmd\": \"guest.hello\"}\n\nnonsense\n{\"cmd\": \"nope.x\"}\n".as_bytes(), &mut out);
        let r: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(r.len(), 3);
        assert_eq!(r[0]["ok"], true, "{}", r[0]);
        assert!(r[0]["result"]["server"].as_u64().is_some());
        assert!(r[1]["error"].as_str().unwrap().starts_with("bad request"));
        assert_eq!(r[2], json!({"ok": false, "error": "nope.x: no such class"}));
    }

    #[test]
    fn a_panic_is_an_answer() {
        assert!(answer("guest.panic", &Value::Null)["error"].as_str().unwrap().contains("panicked in the guest: asked to"));
    }
}
