//! One exchange with the test device, from the host's side (the guest does the same: mship-testguest usb.rs).

use std::os::fd::AsRawFd;
use std::path::PathBuf;

const SYS: &str = "/sys/bus/usb/devices";

fn attr(dir: &std::path::Path, k: &str) -> String {
    std::fs::read_to_string(dir.join(k)).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// The device with this serial number: its sysfs directory.
pub fn find(serial: &str) -> Option<PathBuf> {
    std::fs::read_dir(SYS).ok()?.flatten().map(|e| e.path()).find(|p| attr(p, "serial") == serial)
}

/// Its interfaces' drivers.
pub fn drivers(serial: &str) -> Vec<String> {
    let Some(d) = find(serial) else { return vec![] };
    let prefix = format!("{}:", d.file_name().unwrap_or_default().to_string_lossy());
    std::fs::read_dir(SYS).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|e| std::fs::read_link(e.path().join("driver")).ok()?.file_name().map(|n| n.to_string_lossy().into_owned())).collect()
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

/// Send `data` to bulk endpoint 1 and read as much back.
pub fn exchange(serial: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let d = find(serial).ok_or("the device isn't there")?;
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
