//! The power key and the home key while mothershipd isn't there: the screen off and on, and back from a VM. Nothing more: no
//! menu, no lending. A VM that has the display goes on having its power key (its input bridge grabs it).

use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use mship_core::device::{self, KEY_POWER};
use mship_core::hold::Hold;

const EV_KEY: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Press {
    Power,
    Home,
}

pub struct Keys {
    files: Vec<File>,
    hold: Hold,
}

impl Keys {
    pub fn open() -> Keys {
        let home = device::home_keys();
        let mut nodes: Vec<String> = device::inputs().into_iter().filter(|i| i.is_keys() && home.iter().any(|k| i.has_key(*k))).map(|i| i.node).collect();
        nodes.extend(device::power_keys().into_iter().filter(|i| i.has_key(KEY_POWER)).map(|i| i.node));
        nodes.sort();
        nodes.dedup();
        println!("mothershipd isn't there: the power key and the home key are ours ({})", nodes.join(", "));
        Keys { files: nodes.iter().filter_map(|n| open(n)).collect(), hold: Hold::new(home, Duration::from_secs(device::home_hold_s())) }
    }

    pub fn fds(&self) -> Vec<RawFd> {
        self.files.iter().map(|f| f.as_raw_fd()).collect()
    }

    /// Time until a held key counts.
    pub fn left(&self) -> Option<Duration> {
        self.hold.left(Instant::now())
    }

    pub fn read(&mut self) -> Vec<Press> {
        let (now, mut out, hold) = (Instant::now(), vec![], &mut self.hold);
        self.files.retain_mut(|f| {
            let mut b = [0u8; 24]; // struct input_event (64-bit): timeval, type u16, code u16, value i32
            loop {
                match f.read(&mut b) {
                    Ok(24) => out.extend(event(hold, now, &b)),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                    _ => return false, // unplugged
                }
            }
        });
        out.extend(self.hold.fired(now).then_some(Press::Home));
        out
    }
}

fn event(hold: &mut Hold, now: Instant, b: &[u8; 24]) -> Option<Press> {
    let (kind, code) = (u16::from_ne_bytes([b[16], b[17]]), u16::from_ne_bytes([b[18], b[19]]));
    let value = i32::from_ne_bytes([b[20], b[21], b[22], b[23]]);
    if kind != EV_KEY {
        return None;
    }
    hold.event(now, code, value);
    (code == KEY_POWER && value == 1).then_some(Press::Power)
}

fn open(node: &str) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(node).map_err(|e| println!("{node}: {e}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_is_a_press_and_home_a_hold() {
        let mut h = Hold::new(vec![217], Duration::from_secs(3));
        let ev = |code: u16, v: i32| {
            let mut b = [0u8; 24];
            b[16..18].copy_from_slice(&1u16.to_ne_bytes());
            b[18..20].copy_from_slice(&code.to_ne_bytes());
            b[20..].copy_from_slice(&v.to_ne_bytes());
            b
        };
        let t = Instant::now();
        assert_eq!([1, 2, 0].map(|v| event(&mut h, t, &ev(KEY_POWER, v))), [Some(Press::Power), None, None]);
        assert_eq!(event(&mut h, t, &ev(217, 1)), None);
        assert!(!h.fired(t + Duration::from_secs(2)) && h.fired(t + Duration::from_secs(3)));
    }
}
