//! The host's own view of the controller: the kernel's management interface (what BlueZ uses), a raw HCI socket, and
//! BlueZ itself. Nothing here changes a setting.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use crate::classes::net_shared::util::sh;

const AF_BLUETOOTH: i32 = 31;
const BTPROTO_HCI: i32 = 1;
const HCI_DEV_NONE: u16 = 0xffff;
const CHANNEL_RAW: u16 = 0;
const CHANNEL_CONTROL: u16 = 3;
const READ_INFO: u16 = 0x0004;
const GET_CONNECTIONS: u16 = 0x0015;

/// The controller as the kernel has it.
#[derive(Clone, Default, PartialEq)]
pub struct Controller {
    pub address: String,
    pub version: u8,
    pub manufacturer: u16,
    pub powered: bool,
    pub br_edr: bool,
    pub le: bool,
}

/// Without the address: results are kept and passed on, and it identifies the phone.
impl std::fmt::Debug for Controller {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} address, version {}, manufacturer {}, powered {}, br-edr {}, le {}", if no_address(&self.address) { "no" } else { "an" },
               self.version, self.manufacturer, self.powered, self.br_edr, self.le)
    }
}

/// The address of a controller that has none of its own.
pub fn no_address(a: &str) -> bool {
    a.is_empty() || a == "00:00:00:00:00:00" || a == "FF:FF:FF:FF:FF:FF"
}

pub fn address(b: &[u8]) -> String {
    b.iter().rev().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(":")
}

#[repr(C)]
struct Addr {
    family: u16,
    dev: u16,
    channel: u16,
}

fn socket(dev: u16, channel: u16) -> std::io::Result<OwnedFd> {
    unsafe {
        let fd = libc::socket(AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, BTPROTO_HCI);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let a = Addr { family: AF_BLUETOOTH as u16, dev, channel };
        if libc::bind(fd.as_raw_fd(), (&a as *const Addr).cast(), std::mem::size_of::<Addr>() as u32) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// Send, then the first message `hit` takes within `limit`.
fn ask<T>(fd: &OwnedFd, msg: &[u8], limit: Duration, hit: impl Fn(&[u8]) -> Option<T>) -> Result<T, String> {
    if unsafe { libc::write(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len()) } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let end = Instant::now() + limit;
    let mut b = [0u8; 4096];
    loop {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if left <= 0 || unsafe { libc::poll(&mut p, 1, left) } <= 0 {
            return Err("no answer".into());
        }
        let n = unsafe { libc::read(fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) };
        if n < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if let Some(t) = hit(&b[..n as usize]) {
            return Ok(t);
        }
    }
}

/// The parameters of a management command's answer; Err(status) when it was refused.
pub fn mgmt_answer(m: &[u8], op: u16) -> Option<Result<Vec<u8>, u8>> {
    // event, index, length, opcode, status
    let w = |i: usize| m.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    if w(6)? != op {
        return None;
    }
    match (w(0)?, *m.get(8)?) {
        (1, 0) => Some(Ok(m[9..].to_vec())),
        (1 | 2, s) => Some(Err(s)),
        _ => None,
    }
}

fn mgmt(dev: u16, op: u16) -> Result<Vec<u8>, String> {
    let fd = socket(HCI_DEV_NONE, CHANNEL_CONTROL).map_err(|e| format!("Bluetooth management: {e}"))?;
    let m = [op.to_le_bytes(), dev.to_le_bytes(), [0, 0]].concat();
    ask(&fd, &m, Duration::from_secs(2), |m| mgmt_answer(m, op))?.map_err(|s| format!("hci{dev}: management status {s:#04x}"))
}

pub fn controller_of(p: &[u8]) -> Option<Controller> {
    let u32_at = |i: usize| p.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (supported, current) = (u32_at(9)?, u32_at(13)?);
    Some(Controller {
        address: address(&p[..6]),
        version: p[6],
        manufacturer: u16::from_le_bytes([p[7], p[8]]),
        powered: current & 1 != 0,
        br_edr: supported & 1 << 7 != 0,
        le: supported & 1 << 9 != 0,
    })
}

/// Err while a VM has it: the kernel takes the controller off the host's list.
pub fn controller(dev: u16) -> Result<Controller, String> {
    controller_of(&mgmt(dev, READ_INFO)?).ok_or("a short answer".into())
}

/// Devices connected to the host now.
pub fn connected(dev: u16) -> usize {
    mgmt(dev, GET_CONNECTIONS).ok().and_then(|p| p.first().copied()).map_or(0, usize::from)
}

/// The answer event of a harmless command the host sends to the controller itself (it must be powered).
pub fn raw(dev: u16, opcode: u16) -> Result<Vec<u8>, String> {
    let fd = socket(dev, CHANNEL_RAW).map_err(|e| format!("hci{dev}: {e}"))?;
    // struct hci_filter: every event of the type "event"
    let f: [u32; 4] = [1 << 4, u32::MAX, u32::MAX, 0];
    if unsafe { libc::setsockopt(fd.as_raw_fd(), 0, 2, (&f as *const [u32; 4]).cast(), 16) } != 0 {
        return Err(format!("HCI filter: {}", std::io::Error::last_os_error()));
    }
    let o = opcode.to_le_bytes();
    ask(&fd, &[1, o[0], o[1], 0], Duration::from_secs(2), |m| (m.starts_with(&[4, 0x0e]) && m.get(4..6) == Some(&o)).then(|| m.to_vec()))
}

/// BlueZ's default controller: (address, powered).
pub fn bluez() -> Option<(String, bool)> {
    bluez_of(&sh("timeout", &["5", "bluetoothctl", "show"]).ok()?)
}

pub fn bluez_of(show: &str) -> Option<(String, bool)> {
    let a = show.lines().find_map(|l| l.strip_prefix("Controller "))?.split_whitespace().next()?.to_string();
    Some((a, show.lines().any(|l| l.trim() == "Powered: yes")))
}
