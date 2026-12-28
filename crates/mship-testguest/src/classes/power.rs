//! mship.power, the guest side of its tests: a client of the host's vsock channel (CID 2, port 7720).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PORT: u32 = 7720;
static CONNS: Mutex<BTreeMap<String, File>> = Mutex::new(BTreeMap::new());
/// what the sleep request got: its result, "resumed", the ticks in between
static SLEPT: Mutex<Option<Result<Value, String>>> = Mutex::new(None);

fn connect(timeout_s: i64) -> Result<File, String> {
    let e = |w: &str| format!("{w}: {}", std::io::Error::last_os_error());
    unsafe {
        let fd = libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(e("vsock"));
        }
        let f = File::from_raw_fd(fd);
        let mut a: libc::sockaddr_vm = std::mem::zeroed();
        a.svm_family = libc::AF_VSOCK as _;
        a.svm_cid = libc::VMADDR_CID_HOST;
        a.svm_port = PORT;
        if libc::connect(f.as_raw_fd(), (&raw const a).cast(), size_of::<libc::sockaddr_vm>() as _) != 0 {
            return Err(e("vsock host:7720"));
        }
        let t = libc::timeval { tv_sec: timeout_s, tv_usec: 0 };
        libc::setsockopt(f.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const t).cast(), size_of::<libc::timeval>() as _);
        Ok(f)
    }
}

/// 4-byte big-endian length, UTF-8 JSON.
fn send(f: &mut File, v: &Value) -> Result<(), String> {
    let b = v.to_string();
    f.write_all(&[&(b.len() as u32).to_be_bytes(), b.as_bytes()].concat()).map_err(|e| format!("send: {e}"))
}

fn recv(f: &mut File) -> Result<Value, String> {
    let mut n = [0u8; 4];
    f.read_exact(&mut n).map_err(|e| format!("the host closed or didn't answer: {e}"))?;
    let mut b = vec![0u8; u32::from_be_bytes(n).min(65536) as usize];
    f.read_exact(&mut b).map_err(|e| format!("half an answer: {e}"))?;
    serde_json::from_slice(&b).map_err(|e| format!("not JSON: {e}"))
}

fn sleep_now() -> Result<Value, String> {
    static TICKS: AtomicU32 = AtomicU32::new(0);
    let mut f = connect(60)?;
    send(&mut f, &json!({"op": "hello", "id": 1, "contract": "mship.power", "versions": ["1.0"]}))?;
    recv(&mut f)?;
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(10));
        TICKS.fetch_add(1, Ordering::Relaxed);
    });
    let t0 = TICKS.load(Ordering::Relaxed);
    send(&mut f, &json!({"op": "sleep", "id": 2}))?;
    let (mut result, mut resumed) = (Value::Null, Value::Null);
    while result.is_null() || resumed.is_null() {
        let m = recv(&mut f)?;
        if m["op"] == "resumed" {
            resumed = m;
        } else {
            let failed = m["status"] != 0;
            result = m;
            if failed {
                break;
            }
        }
    }
    Ok(json!({"result": result, "resumed": resumed, "ticks": TICKS.load(Ordering::Relaxed) - t0}))
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        // each message, then its reply; the connection ending is an empty rest
        "talk" => {
            let name = args["conn"].as_str().ok_or("conn?")?;
            let mut c = CONNS.lock().unwrap();
            if !c.contains_key(name) {
                c.insert(name.into(), connect(3)?);
            }
            let f = c.get_mut(name).unwrap();
            let mut replies = vec![];
            for m in args["send"].as_array().ok_or("send?")? {
                match send(f, m).and_then(|_| recv(f)) {
                    Ok(r) => replies.push(r),
                    Err(_) => break,
                }
            }
            Ok(json!({"replies": replies}))
        }
        "close" => {
            CONNS.lock().unwrap().remove(args["conn"].as_str().ok_or("conn?")?);
            Ok(Value::Null)
        }
        // on a thread: the answer to this command is out before the VM freezes
        "sleep" => {
            let wait = Duration::from_millis(args["after_ms"].as_u64().unwrap_or(500));
            *SLEPT.lock().unwrap() = None;
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                let r = sleep_now();
                *SLEPT.lock().unwrap() = Some(r);
            });
            Ok(Value::Null)
        }
        "slept" => {
            let (t, max) = (Instant::now(), Duration::from_millis(args["ms"].as_u64().unwrap_or(5000).min(9000)));
            loop {
                if let Some(r) = SLEPT.lock().unwrap().take() {
                    return r;
                }
                if t.elapsed() > max {
                    return Err("no \"resumed\" from the host yet".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        _ => Err(format!("power.{command}: not a command")),
    }
}
