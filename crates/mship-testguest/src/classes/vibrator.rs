//! mship.vibrator, the guest side of its tests: `vibrator.device` finds the device and writes a stop to it. Nothing here
//! makes the phone vibrate.

use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;

use serde_json::{Value, json};

const EV_SND: u16 = 0x12;
/// the contract's order
const CODE: u16 = 7;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;

pub fn run(command: &str, _: &Value) -> Result<Value, String> {
    match command {
        "device" => device(),
        _ => Err(format!("vibrator.{command}: not a command")),
    }
}

/// EVIOCGBIT of an event type: whether the device has a code.
fn has(f: &File, kind: u16, code: u16) -> bool {
    let mut b = [0u8; 16];
    let get = 2u64 << 30 | (b.len() as u64) << 16 | (b'E' as u64) << 8 | (0x20 + kind as u64);
    unsafe { libc::ioctl(f.as_raw_fd(), get as _, b.as_mut_ptr()) >= 0 && b[code as usize / 8] >> (code % 8) & 1 == 1 }
}

fn device() -> Result<Value, String> {
    let mut seen = vec![];
    for e in std::fs::read_dir("/dev/input").map_err(|e| format!("/dev/input: {e}"))?.flatten() {
        let path = e.path();
        let Ok(mut f) = File::options().read(true).write(true).open(&path) else { continue };
        let mut name = [0u8; 128];
        if unsafe { libc::ioctl(f.as_raw_fd(), (2u64 << 30 | 128 << 16 | (b'E' as u64) << 8 | 6) as _, name.as_mut_ptr()) } < 0 {
            continue;
        }
        let name = String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
        // by what it takes, so that a wrong name is one failure of its own
        if !has(&f, EV_SND, CODE) {
            seen.push(name);
            continue;
        }
        let mut ev = [0u8; 48]; // two input_events: an order of 0 (stop), SYN_REPORT
        ev[16..18].copy_from_slice(&EV_SND.to_ne_bytes());
        ev[18..20].copy_from_slice(&CODE.to_ne_bytes());
        f.write_all(&ev).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(json!({"name": name, "rumble": has(&f, EV_FF, FF_RUMBLE)}));
    }
    Err(format!("no vibration device among the guest's input devices: {seen:?}"))
}
