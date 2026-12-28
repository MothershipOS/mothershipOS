//! mship.battery, the guest side of its tests: the power_supply devices as any reader sees them, and the kernel's uevents.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

const PSY: &str = "/sys/class/power_supply";
static UEVENTS: Mutex<Option<OwnedFd>> = Mutex::new(None);

fn prop(name: &str) -> Option<String> {
    let p = if name == "ac_online" { Path::new(PSY).join("ac/online") } else { Path::new(PSY).join("battery").join(name) };
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn read() -> Result<Value, String> {
    if !Path::new(PSY).join("battery").exists() {
        let have: Vec<String> = std::fs::read_dir(PSY).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        return Err(format!("no power supply \"battery\" in the guest (it has {have:?}): is CONFIG_BATTERY_GOLDFISH in its kernel?"));
    }
    let keys = ["ac_online", "present", "status", "capacity", "health", "voltage_now", "current_now", "charge_counter", "charge_full", "temp"];
    Ok(keys.iter().filter_map(|k| Some((k.to_string(), Value::from(prop(k)?)))).collect::<Map<_, _>>().into())
}

fn uevents() -> Result<OwnedFd, String> {
    let e = |w: &str| format!("{w}: {}", std::io::Error::last_os_error());
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT);
        if fd < 0 {
            return Err(e("uevent socket"));
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut a: libc::sockaddr_nl = std::mem::zeroed();
        a.nl_family = libc::AF_NETLINK as _;
        a.nl_groups = 1;
        if libc::bind(fd.as_raw_fd(), (&raw const a).cast(), size_of::<libc::sockaddr_nl>() as _) != 0 {
            return Err(e("uevent bind"));
        }
        Ok(fd)
    }
}

/// A power_supply uevent since the watch began?
fn told(fd: &OwnedFd) -> bool {
    let mut b = [0u8; 8192];
    let mut yes = false;
    loop {
        let n = unsafe { libc::recv(fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0) };
        if n <= 0 {
            return yes;
        }
        yes |= b[..n as usize].split(|c| *c == 0).any(|f| f == b"SUBSYSTEM=power_supply");
    }
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "read" => read(),
        "watch" => {
            *UEVENTS.lock().unwrap() = Some(uevents()?);
            Ok(Value::Null)
        }
        // until the property has the value: {"reached", "now", "temp", "uevent"}
        "wait" => {
            let (name, want) = (args["prop"].as_str().ok_or("prop?")?, args["value"].as_str().ok_or("value?")?);
            let (t, max) = (Instant::now(), Duration::from_millis(args["ms"].as_u64().unwrap_or(3000).min(9000)));
            while prop(name).as_deref() != Some(want) && t.elapsed() < max {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(50)); // the uevent follows the value
            let now = prop(name);
            let uevent = UEVENTS.lock().unwrap().as_ref().is_some_and(told);
            Ok(json!({"reached": now.as_deref() == Some(want), "now": now, "temp": prop("temp"), "uevent": uevent}))
        }
        _ => Err(format!("battery.{command}: not a command")),
    }
}
