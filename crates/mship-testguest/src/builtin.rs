//! `guest.*`: what the runner itself asks.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

static LEAVE: AtomicBool = AtomicBool::new(false);

/// `guest.reset` answers first, then ends this server (init starts the next one).
pub fn after_reply() {
    if LEAVE.load(Ordering::SeqCst) {
        std::process::exit(0);
    }
}

fn read(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn entries(dir: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

fn name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// What each slot of the test VM's manifest looks like in the guest, attached or empty (a slot always exists:
/// docs/hardware-handles.md §1): {class: {"present", "detail"}}. Slots that are only a vsock port aren't here.
fn slots() -> Value {
    let mut m = Map::new();
    let mut put = |class: &str, found: Option<String>, missing: &str| {
        m.insert(class.into(), json!({"present": found.is_some(), "detail": found.unwrap_or_else(|| missing.into())}));
    };
    let dri = |prefix: &str| {
        entries("/sys/class/drm").into_iter().find(|p| name(p).starts_with(prefix) && !name(p).contains('-')
            // the card's device is the PCI function, bound to virtio-pci
            && std::fs::canonicalize(p.join("device/driver")).is_ok_and(|d| name(&d).starts_with("virtio"))).map(|p| format!("/dev/dri/{}", name(&p)))
    };
    put("display", dri("card"), "no virtio-gpu card in /sys/class/drm");
    put("gpu", dri("renderD"), "no virtio-gpu render node in /sys/class/drm");
    let inputs: Vec<(String, String)> = entries("/sys/class/input").into_iter().filter(|p| name(p).starts_with("input"))
        .map(|p| (read(p.join("name")).unwrap_or_default(), read(p.join("capabilities/key")).unwrap_or_default())).collect();
    let all = inputs.iter().map(|i| i.0.as_str()).collect::<Vec<_>>().join(", ");
    put("touch", inputs.iter().find(|i| i.0.contains("mship-touch")).map(|i| i.0.clone()), &format!("no input device mship-touch (there are: {all})"));
    // KEY_VOLUMEDOWN 114, KEY_VOLUMEUP 115, KEY_POWER 116: bits 50-52 of the second word from the right
    let keys = |c: &str| c.split_whitespace().rev().nth(1).and_then(|w| u64::from_str_radix(w, 16).ok()).is_some_and(|w| w >> 50 & 7 == 7);
    put("keys", inputs.iter().find(|i| keys(&i.1)).map(|i| i.0.clone()), &format!("no input device with the volume and power keys (there are: {all})"));
    let nic = |mark: &str, index: &str| {
        entries("/sys/class/net").into_iter().find(|p| read(p.join("address")).is_some_and(|a| a.starts_with(mark) && a.ends_with(index)))
            .map(|p| format!("{} {}", name(&p), read(p.join("address")).unwrap_or_default()))
    };
    put("modem", nic("02:6d:76", ":00"), "no mobile data card (MAC 02:6d:76:*:00)");
    put("net-shared", nic("02:6d:76", ":02"), "no shared-internet card (MAC 02:6d:76:*:02)");
    put("wifi", nic("02:6d:73", ":03"), "no native Wi-Fi card (MAC 02:6d:73:*:03)");
    for (class, n) in [("bt", 5), ("gnss", 6), ("nfc", 12), ("sensors", 13)] {
        let dev = format!("/dev/hvc{n}");
        // the kernel makes hvc0-7 whether or not a console is behind them: only opening tells
        use std::os::unix::fs::OpenOptionsExt;
        let there = std::fs::File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(&dev);
        put(class, there.as_ref().ok().map(|_| dev.clone()), &format!("no console {dev}: {}", there.as_ref().err().map(|e| e.to_string()).unwrap_or_default()));
    }
    put("battery", entries("/sys/class/power_supply").into_iter().find(|p| read(p.join("type")).as_deref() == Some("Battery")).map(|p| name(&p)),
        "no battery in /sys/class/power_supply");
    put("usb", entries("/sys/bus/usb/devices").into_iter().find(|p| name(p).starts_with("usb")).map(|p| name(&p)), "no USB root hub");
    put("audio", read("/proc/asound/cards").filter(|c| !c.is_empty() && !c.contains("no soundcards")).map(|c| c.lines().next().unwrap_or_default().trim().to_string()),
        "no sound card in /proc/asound/cards");
    Value::Object(m)
}

/// The last `n` lines of the kernel log.
fn dmesg(n: usize) -> Result<Value, String> {
    let size = unsafe { libc::klogctl(10, std::ptr::null_mut(), 0) }.max(1 << 16);
    let mut b = vec![0u8; size as usize];
    let got = unsafe { libc::klogctl(3, b.as_mut_ptr().cast(), size) };
    if got < 0 {
        return Err(format!("kernel log: {}", std::io::Error::last_os_error()));
    }
    let s = String::from_utf8_lossy(&b[..got as usize]).into_owned();
    let l: Vec<&str> = s.lines().collect();
    Ok(json!(l[l.len().saturating_sub(n)..]))
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let path = || args["path"].as_str().ok_or("needs \"path\"".to_string());
    match command {
        // "server": a new number after a reset; "boot": a new one after every boot
        "hello" => Ok(json!({
            "server": std::process::id(),
            "boot": read("/proc/sys/kernel/random/boot_id"),
            "kernel": read("/proc/sys/kernel/osrelease"),
            "uptime": read("/proc/uptime").and_then(|u| u.split_whitespace().next().and_then(|s| s.parse::<f64>().ok())),
        })),
        "slots" => Ok(slots()),
        "dmesg" => dmesg(args["lines"].as_u64().unwrap_or(40) as usize),
        "ls" => path().map(|p| json!(entries(p).iter().map(|p| name(p)).collect::<Vec<_>>())),
        "read" => {
            let p = path()?;
            std::fs::read(p).map(|b| json!(String::from_utf8_lossy(&b[..b.len().min(1 << 20)]))).map_err(|e| format!("{p}: {e}"))
        }
        "reset" => {
            LEAVE.store(true, Ordering::SeqCst);
            Ok(json!({}))
        }
        // only as process 1's child: by hand on a PC it must not switch the PC off
        "poweroff" if unsafe { libc::getppid() } == 1 && Path::new("/init").exists() => {
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200)); // the answer first
                crate::init::power_off()
            });
            Ok(json!({}))
        }
        "panic" => panic!("asked to"),
        _ => Err(format!("guest.{command}: not a command")),
    }
}
