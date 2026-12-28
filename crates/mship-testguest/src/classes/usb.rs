//! mship.usb, the guest side of its tests: the devices its kernel enumerated, and one exchange with the test device through
//! usbfs (its host side: mship-handle-test usb/vhci.rs).

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const SYS: &str = "/sys/bus/usb/devices";

fn attr(dir: &Path, k: &str) -> String {
    std::fs::read_to_string(dir.join(k)).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn devices() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(SYS).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| { let n = n.to_string_lossy(); n.contains('-') && !n.contains(':') })).collect();
    v.sort();
    v
}

#[repr(C)]
struct Bulk {
    ep: u32,
    len: u32,
    timeout_ms: u32,
    data: *mut u8,
}

const fn ioc(dir: u64, nr: u64, size: usize) -> libc::c_ulong {
    (dir << 30 | (size as u64) << 16 | (b'U' as u64) << 8 | nr) as libc::c_ulong
}

fn exchange(serial: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let d = devices().into_iter().find(|d| attr(d, "serial") == serial).ok_or("the device isn't in the guest")?;
    let node = format!("/dev/bus/usb/{:0>3}/{:0>3}", attr(&d, "busnum"), attr(&d, "devnum"));
    let f = std::fs::File::options().read(true).write(true).open(&node).map_err(|e| format!("{node}: {e}"))?;
    let e = |w: &str| format!("{w}: {}", std::io::Error::last_os_error());
    let bulk = |ep: u32, buf: &mut [u8]| {
        let mut b = Bulk { ep, len: buf.len() as u32, timeout_ms: 2000, data: buf.as_mut_ptr() };
        unsafe { libc::ioctl(f.as_raw_fd(), ioc(3, 2, size_of::<Bulk>()) as _, &mut b) }
    };
    let intf = 0u32;
    if unsafe { libc::ioctl(f.as_raw_fd(), ioc(2, 15, 4) as _, &intf) } != 0 {
        return Err(e("claim the interface"));
    }
    if bulk(1, &mut data.to_vec()) != data.len() as i32 {
        return Err(e("bulk out"));
    }
    let mut back = vec![0u8; data.len()];
    let n = bulk(0x81, &mut back);
    if n < 0 {
        return Err(e("bulk in"));
    }
    back.truncate(n as usize);
    Ok(back)
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "list" => {
            if !Path::new(SYS).join("usb1").exists() {
                return Err("no USB controller in the guest (the platform's xHCI; CONFIG_USB_XHCI_PCI)".into());
            }
            Ok(devices().iter().map(|d| json!({"vid": attr(d, "idVendor"), "pid": attr(d, "idProduct"), "serial": attr(d, "serial"), "product": attr(d, "product"), "speed": attr(d, "speed")})).collect())
        }
        "exchange" => {
            let r = exchange(args["serial"].as_str().ok_or("serial?")?, args["data"].as_str().ok_or("data?")?.as_bytes())?;
            Ok(json!({"answer": r.iter().map(|b| format!("{b:02x}")).collect::<String>()}))
        }
        _ => Err(format!("usb.{command}: not a command")),
    }
}
