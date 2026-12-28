//! mship.wifi, the guest side of its tests: the guest driver's end of the control stream (the wire protocol of
//! guest/drivers/mship_wifi/mship_wifi_proto.h), message by message. The host side builds and judges the messages.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

type Res<T> = Result<T, String>;

const HDR: usize = 12;
const MAX: usize = 64 * 1024;

struct Msg {
    op: u16,
    id: u32,
    body: Vec<u8>,
}

#[derive(Default)]
struct Inbox {
    msgs: Vec<Msg>,
    /// the stream `serial` reads from has ended
    closed: bool,
    serial: u64,
}

static STREAM: Mutex<Option<File>> = Mutex::new(None);
static INBOX: Mutex<Inbox> = Mutex::new(Inbox { msgs: Vec::new(), closed: true, serial: 0 });
static ARRIVED: Condvar = Condvar::new();

pub fn run(command: &str, args: &Value) -> Res<Value> {
    let ms = args["ms"].as_u64().unwrap_or(2000);
    let op = args["op"].as_u64().unwrap_or(0) as u16;
    match command {
        "open" => open(args).map(|_| json!({})),
        "close" => {
            if let Some(s) = STREAM.lock().unwrap().take() {
                unsafe { libc::shutdown(s.as_raw_fd(), libc::SHUT_RDWR) };
            }
            Ok(json!({}))
        }
        // send a request; its answer is the message with the same id
        "request" => {
            let id = args["id"].as_u64().unwrap_or(1) as u32;
            send(op, id, &unhex(args["attrs"].as_str().unwrap_or("")))?;
            wait(ms, |m| m.op >= 64 && m.id == id)
        }
        // the first message `op`, after everything before it
        "wait" => wait(ms, |m| m.op == op),
        "clear" => {
            INBOX.lock().unwrap().msgs.clear();
            Ok(json!({}))
        }
        "state" => Ok(json!({"open": !INBOX.lock().unwrap().closed})),
        _ => Err(format!("wifi.{command}: not a command")),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

/// {"op", "id", "attrs": [[type, hex], ...]}
fn show(m: &Msg) -> Value {
    let (mut attrs, mut o) = (vec![], &m.body[..]);
    while o.len() >= 4 {
        let n = usize::from(u16::from_le_bytes([o[0], o[1]]));
        if n < 4 || n > o.len() {
            break;
        }
        attrs.push(json!([u16::from_le_bytes([o[2], o[3]]) & 0x3fff, hex(&o[4..n])]));
        o = &o[(n.div_ceil(4) * 4).min(o.len())..];
    }
    json!({"op": m.op, "id": m.id, "attrs": attrs})
}

/// {"found": message or null, "others": [the messages before it, dropped], "closed": the stream has ended}. Messages
/// that aren't fetched yet when the answer comes stay for the next wait.
fn wait(ms: u64, hit: impl Fn(&Msg) -> bool) -> Res<Value> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut others = vec![];
    let mut g = INBOX.lock().unwrap();
    loop {
        while !g.msgs.is_empty() {
            let m = g.msgs.remove(0);
            if hit(&m) {
                return Ok(json!({"found": show(&m), "others": others, "closed": g.closed}));
            }
            others.push(show(&m));
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || g.closed {
            return Ok(json!({"found": null, "others": others, "closed": g.closed}));
        }
        g = ARRIVED.wait_timeout(g, left).unwrap().0;
    }
}

fn send(op: u16, id: u32, attrs: &[u8]) -> Res<()> {
    let m = [&((HDR + attrs.len()) as u32).to_le_bytes()[..], &op.to_le_bytes(), &[0, 0], &id.to_le_bytes(), attrs].concat();
    STREAM.lock().unwrap().as_mut().ok_or("no control stream (wifi.open)")?.write_all(&m).map_err(|e| format!("control stream: {e}"))
}

/// `cid` and `port` (vsock); `unix`: a socket path instead (the PC's tests).
fn open(args: &Value) -> Res<()> {
    let _ = run("close", &Value::Null);
    let s = match args["unix"].as_str() {
        Some(p) => File::from(std::os::fd::OwnedFd::from(std::os::unix::net::UnixStream::connect(p).map_err(|e| format!("{p}: {e}"))?)),
        None => {
            let mut sa: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
            sa.svm_family = libc::AF_VSOCK as u16;
            sa.svm_cid = args["cid"].as_u64().unwrap_or(2) as u32;
            sa.svm_port = args["port"].as_u64().unwrap_or(7710) as u32;
            unsafe {
                let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
                if fd < 0 {
                    return Err(format!("vsock: {}", std::io::Error::last_os_error()));
                }
                let f = File::from_raw_fd(fd);
                if libc::connect(fd, (&sa as *const libc::sockaddr_vm).cast(), std::mem::size_of_val(&sa) as u32) != 0 {
                    return Err(format!("vsock {}:{}: {}", sa.svm_cid, sa.svm_port, std::io::Error::last_os_error()));
                }
                f
            }
        }
    };
    let mut r = s.try_clone().map_err(|e| e.to_string())?;
    let serial = {
        let mut g = INBOX.lock().unwrap();
        let serial = g.serial + 1;
        *g = Inbox { serial, ..Default::default() };
        serial
    };
    *STREAM.lock().unwrap() = Some(s);
    std::thread::spawn(move || {
        let mut next = || -> Option<Msg> {
            let mut h = [0u8; HDR];
            r.read_exact(&mut h).ok()?;
            let len = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize;
            if !(HDR..=MAX).contains(&len) {
                return None;
            }
            let mut body = vec![0u8; len - HDR];
            r.read_exact(&mut body).ok()?;
            Some(Msg { op: u16::from_le_bytes([h[4], h[5]]), id: u32::from_le_bytes([h[8], h[9], h[10], h[11]]), body })
        };
        loop {
            let m = next();
            let mut g = INBOX.lock().unwrap();
            if g.serial != serial {
                return; // a newer stream took over
            }
            let end = m.is_none();
            match m {
                Some(m) => g.msgs.push(m),
                None => g.closed = true,
            }
            ARRIVED.notify_all();
            if end {
                return;
            }
        }
    });
    Ok(())
}
