//! evdev and uinput: injecting input without a person, on the phone's own nodes or on stand-in devices.
//! Writing an input_event to an event node goes through the kernel's input core like the driver's own events, also
//! while another process has the node grabbed.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// type, code, value
pub type Ev = (u16, u16, i32);

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
pub const SYN: Ev = (EV_SYN, 0, 0);
pub const BTN_TOUCH: u16 = 0x14a;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const SLOT: u16 = 0x2f;
pub const POS_X: u16 = 0x35;
pub const POS_Y: u16 = 0x36;
pub const TOOL: u16 = 0x37;
pub const TRACKING: u16 = 0x39;
pub const PALM: i32 = 2;
pub const EV_FF: u16 = 0x15;
pub const FF_RUMBLE: u16 = 0x50;

/// struct input_event on 64-bit: timeval (16), type, code, value
const EV_SIZE: usize = 24;
const EVIOCGRAB: libc::c_ulong = 0x4004_4590;

pub fn ioc(dir: u64, ty: u8, nr: u64, size: usize) -> libc::c_ulong {
    (dir << 30 | (size as u64) << 16 | (ty as u64) << 8 | nr) as libc::c_ulong
}

fn os(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

pub fn encode(events: &[Ev]) -> Vec<u8> {
    let mut b = vec![];
    for (t, c, v) in events {
        b.extend([0u8; 16]);
        b.extend(t.to_ne_bytes());
        b.extend(c.to_ne_bytes());
        b.extend(v.to_ne_bytes());
    }
    b
}

/// An event node, read and written; it never grabs for longer than a probe.
pub struct Node {
    f: File,
    pub path: String,
}

impl Node {
    pub fn open(path: &str) -> Result<Self, String> {
        let f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path).map_err(|e| format!("{path}: {e}"))?;
        Ok(Self { f, path: path.into() })
    }

    pub fn inject(&mut self, events: &[Ev]) -> Result<(), String> {
        self.f.write_all(&encode(events)).map_err(|e| format!("{}: {e}", self.path))
    }

    /// What a client that is not the VM's bridge gets (the session): nothing while the node is lent.
    pub fn read(&mut self) -> Vec<Ev> {
        let mut out = vec![];
        let mut b = [0u8; EV_SIZE * 64];
        while let Ok(n) = self.f.read(&mut b) {
            if n == 0 {
                break;
            }
            for e in b[..n].chunks_exact(EV_SIZE) {
                out.push((u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]])));
            }
        }
        out
    }

    /// An axis' range, None when it has none.
    pub fn range(&self, code: u16) -> Option<(i32, i32)> {
        let mut a = [0i32; 6]; // value, minimum, maximum, fuzz, flat, resolution
        let r = unsafe { libc::ioctl(self.f.as_raw_fd(), ioc(2, b'E', 0x40 + code as u64, 24) as _, a.as_mut_ptr()) };
        (r >= 0 && a[2] > a[1]).then_some((a[1], a[2]))
    }

    /// The kernel repeats its held keys (EVIOCGREP answers only then).
    pub fn repeats(&self) -> bool {
        let mut r = [0u32; 2];
        unsafe { libc::ioctl(self.f.as_raw_fd(), ioc(2, b'E', 0x03, 8) as _, r.as_mut_ptr()) >= 0 }
    }

    /// Another process holds the grab: the node is lent.
    pub fn taken(&self) -> bool {
        let fd = self.f.as_raw_fd();
        if unsafe { libc::ioctl(fd, EVIOCGRAB as _, 1) } == 0 {
            unsafe { libc::ioctl(fd, EVIOCGRAB as _, 0) };
            return false;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY)
    }

    pub fn wait_taken(&self, want: bool, max: Duration) -> bool {
        let t = Instant::now();
        while self.taken() != want {
            if t.elapsed() > max {
                return false;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        true
    }
}

/// A stand-in device; gone when dropped.
pub struct Virtual {
    f: File,
    pub node: String,
    pub name: String,
}

impl Virtual {
    /// `abs`: (code, maximum); every minimum is 0. `direct`: a touchscreen.
    pub fn new(name: &str, keys: &[u16], abs: &[(u16, i32)], direct: bool) -> Result<Self, String> {
        Self::with(name, keys, abs, direct, false)
    }

    /// A vibration motor: FF_RUMBLE and nothing else. Its owner has to answer the uploads (`file`).
    pub fn motor(name: &str) -> Result<Self, String> {
        Self::with(name, &[], &[], false, true)
    }

    pub fn file(&self) -> &File {
        &self.f
    }

    fn with(name: &str, keys: &[u16], abs: &[(u16, i32)], direct: bool, motor: bool) -> Result<Self, String> {
        let mut f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput").map_err(|e| format!("/dev/uinput: {e}"))?;
        let fd = f.as_raw_fd();
        let set = |nr: u64, v: u16| match unsafe { libc::ioctl(fd, ioc(1, b'U', nr, 4) as _, v as libc::c_int) } {
            0.. => Ok(()),
            _ => Err(os("uinput set bit")),
        };
        if !keys.is_empty() {
            set(100, EV_KEY)?;
        }
        for k in keys {
            set(101, *k)?;
        }
        if motor {
            set(100, EV_FF)?;
            set(107, FF_RUMBLE)?;
        }
        if !abs.is_empty() {
            set(100, EV_ABS)?;
        }
        if direct {
            set(110, 1)?; // INPUT_PROP_DIRECT
        }
        // struct uinput_user_dev: name[80], input_id (4 u16), ff_effects_max u32, absmax/min/fuzz/flat [64] i32
        let mut d = vec![0u8; 80 + 8 + 4 + 4 * 64 * 4];
        let n = name.len().min(79);
        d[..n].copy_from_slice(&name.as_bytes()[..n]);
        d[80..82].copy_from_slice(&6u16.to_ne_bytes()); // BUS_VIRTUAL
        d[88..92].copy_from_slice(&(if motor { 16u32 } else { 0 }).to_ne_bytes()); // effects at once
        for (code, max) in abs {
            set(103, *code)?;
            let at = 92 + *code as usize * 4;
            d[at..at + 4].copy_from_slice(&max.to_ne_bytes());
        }
        f.write_all(&d).map_err(|e| format!("uinput device: {e}"))?;
        if unsafe { libc::ioctl(fd, ioc(0, b'U', 1, 0) as _) } != 0 {
            return Err(os("UI_DEV_CREATE"));
        }
        let mut sys = [0u8; 64];
        if unsafe { libc::ioctl(fd, ioc(2, b'U', 44, 64) as _, sys.as_mut_ptr()) } < 0 {
            return Err(os("UI_GET_SYSNAME"));
        }
        let sys = String::from_utf8_lossy(sys.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
        let dir = Path::new("/sys/devices/virtual/input").join(&sys);
        for _ in 0..100 {
            let ev = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| n.starts_with("event"));
            if let Some(node) = ev.map(|e| format!("/dev/input/{e}")).filter(|n| Path::new(n).exists()) {
                return Ok(Self { f, node, name: name.into() });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(format!("{name}: no event node appeared for {sys}"))
    }
}

impl Drop for Virtual {
    fn drop(&mut self) {
        unsafe { libc::ioctl(self.f.as_raw_fd(), ioc(0, b'U', 2, 0) as _) };
    }
}

// ---------------------------------------------------------------- multi-touch type B, as a guest reads it

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Down,
    Lifted,
    /// marked as a palm in a frame of its own before it ended
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub slot: usize,
    pub start: (i32, i32),
    pub last: (i32, i32),
    pub end: End,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    id: i32,
    x: i32,
    y: i32,
    /// marked as a palm in an earlier frame
    palm: bool,
    /// marked in this frame
    marking: bool,
    /// index in `contacts` of the contact that is down
    at: Option<usize>,
}

/// Follows a slot protocol stream frame by frame. The kernel leaves out values that didn't change, so the state is kept
/// from one contact to the next.
#[derive(Debug, Clone)]
pub struct Tracker {
    slots: Vec<Slot>,
    cur: usize,
    pub contacts: Vec<Contact>,
    /// BTN_TOUCH
    pub touching: bool,
}

impl Default for Tracker {
    fn default() -> Self {
        Self { slots: vec![Slot { id: -1, x: 0, y: 0, palm: false, marking: false, at: None }; 32], cur: 0, contacts: vec![], touching: false }
    }
}

impl Tracker {
    /// The device's state when the reader opened it: the current slot and each slot's (x, y).
    pub fn at(cur: usize, pos: &[(i32, i32)]) -> Self {
        let mut t = Self { cur: cur.min(31), ..Self::default() };
        for (s, p) in t.slots.iter_mut().zip(pos) {
            (s.x, s.y) = *p;
        }
        t
    }

    pub fn feed(&mut self, events: &[Ev]) {
        for &(t, c, v) in events {
            let s = &mut self.slots[self.cur];
            match (t, c) {
                (EV_ABS, SLOT) => self.cur = (v.max(0) as usize).min(31),
                (EV_ABS, TRACKING) if v < 0 => {
                    if let Some(i) = s.at.take() {
                        self.contacts[i].end = if s.palm { End::Cancelled } else { End::Lifted };
                    }
                    s.id = -1;
                    s.palm = false; // the slot's tool stays: a next contact that isn't said to be a finger is a palm too
                }
                (EV_ABS, TRACKING) => s.id = v,
                (EV_ABS, POS_X) => s.x = v,
                (EV_ABS, POS_Y) => s.y = v,
                (EV_ABS, TOOL) => s.marking = v == PALM,
                (EV_KEY, BTN_TOUCH) => self.touching = v != 0,
                (EV_SYN, 0) => {
                    for (n, s) in self.slots.iter_mut().enumerate().filter(|(_, s)| s.id >= 0) {
                        let at = *s.at.get_or_insert_with(|| {
                            self.contacts.push(Contact { slot: n, start: (s.x, s.y), last: (s.x, s.y), end: End::Down });
                            self.contacts.len() - 1
                        });
                        self.contacts[at].last = (s.x, s.y);
                        s.palm = s.marking;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn down(&self) -> usize {
        self.contacts.iter().filter(|c| c.end == End::Down).count()
    }

    /// Forget the contacts that ended.
    pub fn clear(&mut self) {
        let down: Vec<Contact> = self.contacts.iter().filter(|c| c.end == End::Down).cloned().collect();
        for s in &mut self.slots {
            s.at = None;
        }
        for (i, c) in down.iter().enumerate() {
            self.slots[c.slot].at = Some(i);
        }
        self.contacts = down;
    }
}

/// One frame: a contact comes down.
pub fn down(slot: usize, id: i32, x: i32, y: i32) -> Vec<Ev> {
    vec![(EV_ABS, SLOT, slot as i32), (EV_ABS, TRACKING, id), (EV_ABS, POS_X, x), (EV_ABS, POS_Y, y), (EV_KEY, BTN_TOUCH, 1), SYN]
}

pub fn motion(slot: usize, x: i32, y: i32) -> Vec<Ev> {
    vec![(EV_ABS, SLOT, slot as i32), (EV_ABS, POS_X, x), (EV_ABS, POS_Y, y), SYN]
}

/// One frame: a contact lifts; `last`: no other one is down.
pub fn up(slot: usize, last: bool) -> Vec<Ev> {
    let mut v = vec![(EV_ABS, SLOT, slot as i32), (EV_ABS, TRACKING, -1)];
    if last {
        v.push((EV_KEY, BTN_TOUCH, 0));
    }
    v.push(SYN);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_slots() {
        let mut t = Tracker::default();
        t.feed(&down(0, 5, 10, 20));
        t.feed(&down(1, 6, 30, 40));
        t.feed(&motion(0, 11, 20));
        t.feed(&up(0, false));
        // the same column again: the kernel leaves X out
        t.feed(&[(EV_ABS, TRACKING, 7), (EV_ABS, POS_Y, 99), SYN]);
        assert_eq!(t.contacts, [
            Contact { slot: 0, start: (10, 20), last: (11, 20), end: End::Lifted },
            Contact { slot: 1, start: (30, 40), last: (30, 40), end: End::Down },
            Contact { slot: 0, start: (11, 99), last: (11, 99), end: End::Down },
        ]);
        t.clear();
        t.feed(&up(1, false));
        assert_eq!((t.contacts[0].slot, t.contacts[0].end, t.down()), (1, End::Lifted, 1));
    }

    #[test]
    fn a_palm_needs_its_own_frame() {
        let mut t = Tracker::default();
        t.feed(&down(0, 1, 5, 5));
        t.feed(&[(EV_ABS, TOOL, PALM), SYN, (EV_ABS, TRACKING, -1), (EV_KEY, BTN_TOUCH, 0), SYN]);
        t.feed(&[(EV_ABS, TOOL, 0), (EV_ABS, TRACKING, 2), SYN]);
        t.feed(&[(EV_ABS, TOOL, PALM), (EV_ABS, TRACKING, -1), SYN]); // marked and ended at once: Android sees a lift
        t.feed(&down(0, 3, 6, 6)); // the tool never went back to a finger
        t.feed(&up(0, true));
        assert_eq!(t.contacts.iter().map(|c| c.end).collect::<Vec<_>>(), [End::Cancelled, End::Lifted, End::Cancelled]);
    }
}
