//! mship.display-power, the guest side of its tests: the power lines in the kernel log, and Cuttlefish's lights
//! server on vsock port 6900.

use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::sync::{Condvar, Mutex};

use serde_json::{Value, json};

const LIGHTS_PORT: u32 = 6900;

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "mode" => mode(args["mode"].as_str().ok_or("mode?")?),
        "light" => light(args["level"].as_u64().filter(|l| *l <= 0xffff).ok_or("level 0..65535?")? as u32),
        _ => Err(format!("display-power.{command}: not a command")),
    }
}

fn mode(mode: &str) -> Result<Value, String> {
    // level 4, as the contract says: it reaches the console whatever its level
    let line = format!("<4>VIRTUAL_DEVICE_DISPLAY_POWER_MODE_CHANGED display=0 mode={mode}\n");
    File::options().write(true).open("/dev/kmsg").and_then(|mut f| f.write_all(line.as_bytes())).map_err(|e| format!("/dev/kmsg: {e}"))?;
    Ok(json!({}))
}

/// (updates so far, the newest level, a server runs, hosts connected)
static LIGHT: Mutex<(u64, u32, bool, u32)> = Mutex::new((0, 0, false, 0));
static CHANGED: Condvar = Condvar::new();

fn message(level: u32) -> Vec<u8> {
    let b = json!({"event": "VIRTUAL_DEVICE_LIGHTS_UPDATE", "lights": [{"id": 0, "color": 0x0100_0000 | level, "light_type": 0}]}).to_string();
    [&(b.len() as u32).to_le_bytes()[..], b.as_bytes()].concat()
}

/// The backlight at `level` of 65535. The host connects by itself (it retries every few seconds) and gets the newest.
fn light(level: u32) -> Result<Value, String> {
    let mut l = LIGHT.lock().unwrap();
    if !l.2 {
        serve()?;
        l.2 = true;
    }
    (l.0, l.1) = (l.0 + 1, level);
    CHANGED.notify_all();
    Ok(json!({"connected": l.3}))
}

fn serve() -> Result<(), String> {
    let err = |what: &str| format!("vsock port {LIGHTS_PORT}: {what}: {}", std::io::Error::last_os_error());
    let s = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if s < 0 {
        return Err(err("socket"));
    }
    let mut a: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    (a.svm_family, a.svm_port, a.svm_cid) = (libc::AF_VSOCK as _, LIGHTS_PORT, libc::VMADDR_CID_ANY);
    if unsafe { libc::bind(s, (&raw const a).cast(), size_of_val(&a) as u32) < 0 || libc::listen(s, 4) < 0 } {
        let e = err("bind");
        unsafe { libc::close(s) };
        return Err(e);
    }
    std::thread::spawn(move || loop {
        let c = unsafe { libc::accept(s, std::ptr::null_mut(), std::ptr::null_mut()) };
        if c < 0 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        let mut c = unsafe { File::from_raw_fd(c) };
        std::thread::spawn(move || {
            let mut seen = 0;
            let mut l = LIGHT.lock().unwrap();
            l.3 += 1;
            loop {
                l = CHANGED.wait_while(l, |l| l.0 == seen).unwrap();
                seen = l.0;
                let m = message(l.1);
                drop(l);
                let ok = c.write_all(&m).is_ok();
                l = LIGHT.lock().unwrap();
                if !ok {
                    l.3 -= 1;
                    return;
                }
            }
        });
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn lights_message() {
        let m = super::message(0x1234);
        assert_eq!(u32::from_le_bytes(m[..4].try_into().unwrap()) as usize, m.len() - 4);
        let v: serde_json::Value = serde_json::from_slice(&m[4..]).unwrap();
        assert_eq!((v["lights"][0]["color"].as_u64(), v["lights"][0]["light_type"].as_u64()), (Some(0x0100_1234), Some(0)));
    }
}
