//! mship.bt, the guest side of its tests: H4 packets on the slot's console, as a HAL would exchange them. Which
//! packets, and what their answers mean, is the host side's business.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

type Res<T> = Result<T, String>;

struct Port {
    dev: String,
    file: File,
}

static PORT: Mutex<Option<Port>> = Mutex::new(None);
/// packets from the host not yet fetched
static INBOX: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static ARRIVED: Condvar = Condvar::new();

pub fn run(command: &str, args: &Value) -> Res<Value> {
    let ms = args["ms"].as_u64().unwrap_or(2000);
    match command {
        // idempotent: a virtio console is opened once for the VM's life
        "open" => open(args["dev"].as_str().unwrap_or("/dev/hvc5")).map(|_| json!({})),
        "send" => {
            INBOX.lock().unwrap().clear();
            send(&unhex(args["packet"].as_str().unwrap_or("")))?;
            Ok(json!({}))
        }
        // send a packet, wait for the packet with `prefix` (hex) at `offset`; the ones before it are in "others"
        "ask" => {
            INBOX.lock().unwrap().clear();
            send(&unhex(args["packet"].as_str().unwrap_or("")))?;
            Ok(wait(args, ms))
        }
        "wait" => Ok(wait(args, ms)),
        "clear" => {
            INBOX.lock().unwrap().clear();
            Ok(json!({}))
        }
        _ => Err(format!("bt.{command}: not a command")),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

fn send(p: &[u8]) -> Res<()> {
    let mut g = PORT.lock().unwrap();
    let port = g.as_mut().ok_or("the console is not open (bt.open)")?;
    port.file.write_all(p).map_err(|e| format!("{}: {e}", port.dev))
}

/// {"found": hex or null, "others": [hex]}: the first packet with one of `match` = [[offset, hex], ...] entirely.
fn wait(args: &Value, ms: u64) -> Value {
    let want: Vec<(usize, Vec<u8>)> = args["match"].as_array().into_iter().flatten()
        .map(|m| (m[0].as_u64().unwrap_or(0) as usize, unhex(m[1].as_str().unwrap_or(""))))
        .collect();
    let end = Instant::now() + Duration::from_millis(ms);
    let mut others = vec![];
    let mut inbox = INBOX.lock().unwrap();
    loop {
        while !inbox.is_empty() {
            let p = inbox.remove(0);
            if !want.is_empty() && want.iter().all(|(o, w)| p.get(*o..o + w.len()) == Some(w)) {
                return json!({"found": hex(&p), "others": others});
            }
            others.push(hex(&p));
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return json!({"found": null, "others": others});
        }
        inbox = ARRIVED.wait_timeout(inbox, left).unwrap().0;
    }
}

/// One whole H4 packet from the front of `b`; Err: the stream has lost its framing.
fn packet(b: &mut Vec<u8>) -> Result<Option<Vec<u8>>, u8> {
    let Some(&t) = b.first() else { return Ok(None) };
    let len = match t {
        2 | 5 => b.get(3..5).map(|l| 5 + (usize::from(u16::from_le_bytes([l[0], l[1]])) & if t == 5 { 0x3fff } else { 0xffff })),
        3 => b.get(3).map(|l| 4 + usize::from(*l)),
        4 => b.get(2).map(|l| 3 + usize::from(*l)),
        _ => return Err(t),
    };
    Ok(len.filter(|n| b.len() >= *n).map(|n| b.drain(..n).collect()))
}

fn open(dev: &str) -> Res<()> {
    let mut port = PORT.lock().unwrap();
    if port.as_ref().is_some_and(|p| p.dev == dev) {
        return Ok(());
    }
    let file = File::options().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC).open(dev).map_err(|e| format!("{dev}: {e}"))?;
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(file.as_raw_fd(), &mut t) == 0 {
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, &t);
        }
    }
    let mut r = file.try_clone().map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let (mut buf, mut b) = (vec![], [0u8; 4096]);
        while let Ok(n) = r.read(&mut b) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&b[..n]);
            loop {
                match packet(&mut buf) {
                    Ok(Some(p)) => INBOX.lock().unwrap().push(p),
                    Ok(None) => break,
                    Err(_) => {
                        // shown to the host as it came
                        INBOX.lock().unwrap().push(std::mem::take(&mut buf));
                        break;
                    }
                }
            }
            ARRIVED.notify_all();
        }
    });
    *port = Some(Port { dev: dev.into(), file });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        let mut b = vec![4, 0x10, 1, 0, 2, 1, 0x20, 2, 0, 0xaa, 0xbb, 4, 0x0e];
        assert_eq!(packet(&mut b), Ok(Some(vec![4, 0x10, 1, 0])));
        assert_eq!(packet(&mut b), Ok(Some(vec![2, 1, 0x20, 2, 0, 0xaa, 0xbb])));
        assert_eq!(packet(&mut b), Ok(None));
        assert_eq!(packet(&mut vec![9, 9]), Err(9));
    }
}
