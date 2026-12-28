//! mship-inputd: the VM input bridge (user mship). It lends the phone's touchscreen and buttons to a crosvm VM.
//!
//! `mship-inputd <vm dir> <touch evdev> <key evdev>[,<key evdev>...] [<power key evdev>]`
//!
//! The devices come from mship_core::device (the launcher passes them): the volume keys' devices, which may carry
//! other buttons too (e.g. the nio's gpio-keys has volume up and the assist key, volume down is the PMIC's resin).
//! The key devices are never grabbed (grabbing/releasing re-announces key state to sway, which retriggered the home
//! key's binding in a loop): volume keys are read and, while the buttons are lent, forwarded; sway leaves volume
//! keys unbound, so the host does nothing with them.
//!
//! crosvm connects to <vm dir>/touch.sock (`--input multi-touch[path=...]`) and <vm dir>/keys.sock
//! (`--input keyboard[path=...]`); events go out as virtio_input_event (le16 type, le16 code, le32 value). The
//! power key (a device of its own) belongs to the display: while the VM has the display it is grabbed
//! and forwarded, so Android sleeps/wakes itself (its screen state then switches the panel); lending the display
//! also sends KEY_WAKEUP so the VM is awake when it is shown. The touchscreen's wake gesture device (a double tap
//! while the panel is off reports KEY_WAKEUP: the touch driver's gesture mode) goes with the power key.
//!
//! Nothing reaches the VM until mothershipd lends a device, via datagrams on <vm dir>/input.ctl:
//! - `display on|off`: touchscreen grabbed for / released from the VM
//! - `buttons on|off`: volume keys forwarded to / no longer forwarded to the VM
//! - `pause|resume`: screen off: drop touches (no pocket input) without changing ownership
//! - `power`: one power key press (mothershipd: the VM is shown but its guest stayed blanked)
//!
//! A device that goes away (the power key's driver is rebound by mship-pwrkey-rearm; any driver reprobe) is found
//! again by its name (the new event node) and gets its grab back; until then it is left out (a dead fd would wake
//! the loop for ever).
//!
//! The way home (holding the assist key) is mothershipd's, not this bridge's. On a phone without a spare key it is both
//! volume keys held: the VM then sees the first one released and nothing more until both are up (Android has an
//! accessibility shortcut on the same pair).

use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::Path;
use std::time::Instant;


/// _IOW('E', 0x90, int)
const EVIOCGRAB: libc::c_ulong = 0x40044590;
/// struct input_event (64-bit): timeval (16), type u16, code u16, value i32
const EV_SIZE: usize = 24;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const VOLDOWN: u16 = 114;
const VOLUP: u16 = 115;
const KEY_WAKEUP: u16 = 143;
const KEY_POWER: u16 = 116;

type Ev = (u16, u16, i32);

fn log(msg: &str) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    println!("{:02}:{:02}:{:02} {msg}", t / 3600 % 24, t / 60 % 60, t % 60);
}

/// The device name of an event node (sysfs), e.g. "pm8941_pwrkey".
fn dev_name(path: &str) -> Option<String> {
    let node = Path::new(path).file_name()?.to_string_lossy().into_owned();
    Some(std::fs::read_to_string(format!("/sys/class/input/{node}/device/name")).ok()?.trim().to_string())
}

/// The event node of the device called `name`, now.
fn find(name: &str) -> Option<String> {
    let mut found: Vec<String> = std::fs::read_dir("/sys/class/input")
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let dev = std::fs::read_to_string(e.path().join("device/name")).ok()?;
            (n.starts_with("event") && dev.trim() == name).then(|| format!("/dev/input/{n}"))
        })
        .collect();
    found.sort();
    found.into_iter().next()
}

fn open_node(path: &str) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
}

/// An evdev node, grabbed only while it is lent to the VM.
struct Dev {
    /// None while the device is gone
    f: Option<std::fs::File>,
    /// its device name: how it is found again
    name: String,
    grabbed: bool,
}

impl Dev {
    fn open(path: &str) -> std::io::Result<Self> {
        let f = open_node(path)?;
        Ok(Self { f: Some(f), name: dev_name(path).unwrap_or_default(), grabbed: false })
    }

    fn alive(&self) -> bool {
        self.f.is_some()
    }

    /// The device went away (its driver was rebound): drop it until it is back.
    fn lost(&mut self) {
        if self.f.take().is_some() {
            log(&format!("{} went away; waiting for it", self.name));
        }
        self.grabbed = false;
    }

    /// Find it again by name; true once it is open.
    fn reopen(&mut self) -> bool {
        if self.f.is_none()
            && !self.name.is_empty()
            && let Some(path) = find(&self.name)
            && let Ok(f) = open_node(&path)
        {
            log(&format!("{} is back as {path}", self.name));
            self.f = Some(f);
        }
        self.f.is_some()
    }

    /// false while another process (a previous VM's bridge) still holds the device, or while it is gone
    fn grab(&mut self, on: bool) -> bool {
        let Some(f) = self.f.as_ref() else { return !on };
        if on != self.grabbed {
            if unsafe { libc::ioctl(f.as_raw_fd(), EVIOCGRAB, on as libc::c_int) } != 0 {
                log(&format!("grab {on} failed: {}; retrying", std::io::Error::last_os_error()));
                return false;
            }
            self.grabbed = on;
        }
        true
    }

    fn read(&mut self) -> Vec<Ev> {
        let Some(f) = self.f.as_ref() else { return vec![] };
        let mut b = [0u8; EV_SIZE * 64];
        let n = unsafe { libc::read(f.as_raw_fd(), b.as_mut_ptr().cast(), b.len()) };
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENODEV) {
            self.lost();
        }
        if n <= 0 {
            return vec![];
        }
        b[..n as usize]
            .as_chunks::<EV_SIZE>().0.iter()
            .map(|e| (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]])))
            .collect()
    }

    /// -1 while gone (poll skips it)
    fn fd(&self) -> RawFd {
        self.f.as_ref().map_or(-1, |f| f.as_raw_fd())
    }
}

fn listener(d: &Path, name: &str) -> std::io::Result<UnixListener> {
    let p = d.join(name);
    let _ = std::fs::remove_file(&p);
    UnixListener::bind(p)
}

fn encode(events: &[Ev]) -> Vec<u8> {
    events.iter().flat_map(|(t, c, v)| [t.to_le_bytes().as_slice(), &c.to_le_bytes(), &v.to_le_bytes()].concat()).collect()
}

#[derive(Debug, Default)]
struct State {
    display: bool,
    buttons: bool,
    paused: bool,
    retry: bool,
}

/// Both volume keys together are the way home (no spare key): keep the pair from the VM.
#[derive(Debug, Default)]
struct Pair {
    on: bool,
    /// both were down: nothing goes to the VM until both are up
    taken: bool,
}

impl Pair {
    /// A volume key event -> what the VM gets. `held`: the volume keys down after it.
    fn filter(&mut self, held: &BTreeMap<u16, Instant>, ev: Ev) -> Vec<Ev> {
        if !self.on {
            return vec![ev];
        }
        if self.taken {
            self.taken = !held.is_empty();
            return vec![];
        }
        if held.len() > 1 {
            self.taken = true;
            return held.keys().filter(|k| **k != ev.1).map(|k| (EV_KEY, *k, 0)).collect();
        }
        vec![ev]
    }
}

const ABS_SLOT: u16 = 0x2f;
const ABS_TRACKING: u16 = 0x39;
const ABS_TOOL: u16 = 0x37;
const BTN_TOUCH: u16 = 0x14a;
const SLOTS: usize = 32;

/// The touchscreen's slots as the guest was told them. The kernel leaves out what didn't change since the last reader's
/// event, and a contact from before the attach isn't the VM's: both are put right here.
#[derive(Debug, Default)]
struct Slots {
    /// the slot the touchscreen's next events are for / the guest's
    cur: usize,
    guest: usize,
    /// down in the guest
    active: std::collections::BTreeSet<usize>,
    /// down since before the attach: not the VM's until they lift
    skip: std::collections::BTreeSet<usize>,
}

impl Slots {
    /// Just grabbed: the state to start from, sent to the guest without any contact.
    fn begin(&mut self, f: &std::fs::File) -> Vec<Ev> {
        let get = |code: u16| {
            let mut b = [0i32; SLOTS + 1];
            b[0] = code as i32;
            // EVIOCGMTSLOTS(len)
            let req = (2u64 << 30 | (size_of_val(&b) as u64) << 16 | (b'E' as u64) << 8 | 0x0a) as libc::c_ulong;
            (unsafe { libc::ioctl(f.as_raw_fd(), req as _, b.as_mut_ptr()) } >= 0).then(|| b[1..].to_vec())
        };
        let mut a = [0i32; 6];
        unsafe { libc::ioctl(f.as_raw_fd(), (2u64 << 30 | 24u64 << 16 | (b'E' as u64) << 8 | (0x40 + ABS_SLOT as u64)) as _, a.as_mut_ptr()) };
        let (cur, n) = (a[0].max(0) as usize, (a[2].max(0) as usize + 1).min(SLOTS));
        let (Some(id), Some(x), Some(y)) = (get(ABS_TRACKING), get(0x35), get(0x36)) else { return vec![] };
        self.start(cur, &id[..n], &x[..n], &y[..n])
    }

    /// `begin` from the touchscreen's state: its current slot, each slot's tracking id (-1: up) and position.
    fn start(&mut self, cur: usize, id: &[i32], x: &[i32], y: &[i32]) -> Vec<Ev> {
        let n = id.len();
        *self = Self { cur, guest: cur, active: Default::default(), skip: (0..n).filter(|i| id[*i] >= 0).collect() };
        let mut out: Vec<Ev> = (0..n).flat_map(|i| [(EV_ABS, ABS_SLOT, i as i32), (EV_ABS, 0x35, x[i]), (EV_ABS, 0x36, y[i])]).collect();
        out.extend([(EV_ABS, ABS_SLOT, cur as i32), (EV_SYN, 0, 0)]);
        out
    }

    fn filter(&mut self, ev: Vec<Ev>) -> Vec<Ev> {
        let mut out = vec![];
        for e in ev {
            match (e.0, e.1) {
                (EV_ABS, ABS_SLOT) => self.cur = (e.2.max(0) as usize).min(SLOTS - 1),
                (EV_ABS, 0x30..=0x3f) => {
                    if self.skip.contains(&self.cur) {
                        if e.1 == ABS_TRACKING && e.2 < 0 {
                            self.skip.remove(&self.cur);
                        }
                        continue;
                    }
                    if self.guest != self.cur {
                        out.push((EV_ABS, ABS_SLOT, self.cur as i32));
                        self.guest = self.cur;
                    }
                    out.push(e);
                    if e.1 == ABS_TRACKING {
                        if e.2 < 0 {
                            self.active.remove(&self.cur);
                        } else {
                            self.active.insert(self.cur);
                            out.push((EV_ABS, ABS_TOOL, 0));
                        }
                    }
                }
                (EV_KEY, BTN_TOUCH) | (EV_ABS, _) => {} // BTN_TOUCH from the VM's own contacts, below
                (EV_SYN, 0) => out.extend([(EV_KEY, BTN_TOUCH, !self.active.is_empty() as i32), e]),
                _ => out.push(e),
            }
        }
        out
    }

    /// Taken back: every contact cancelled (a palm, then gone).
    fn cancel(&mut self) -> Vec<Ev> {
        let mut out = vec![];
        for s in &self.active {
            out.extend([(EV_ABS, ABS_SLOT, *s as i32), (EV_ABS, ABS_TOOL, 2), (EV_SYN, 0, 0)]);
        }
        for s in &self.active {
            out.extend([(EV_ABS, ABS_SLOT, *s as i32), (EV_ABS, ABS_TRACKING, -1)]);
        }
        if !out.is_empty() {
            out.extend([(EV_KEY, BTN_TOUCH, 0), (EV_SYN, 0, 0)]);
        }
        self.active.clear();
        out
    }
}

struct Bridge {
    slots: Slots,
    /// keys the guest has down, by group (power, volume)
    told: [std::collections::BTreeSet<u16>; 2],
    touch: Dev,
    keys: Vec<Dev>,
    /// the power key and the touchscreen's wake gesture (KEY_WAKEUP on a double tap while the panel is off): they
    /// belong to the display, grabbed and forwarded while the VM has it
    power: Vec<Dev>,
    /// crosvm's connections: touch, keys
    conn: [Option<UnixStream>; 2],
    st: State,
    /// volume key -> pressed at
    held: BTreeMap<u16, Instant>,
    pair: Pair,
    /// the display was lent at the last apply: lending it (not a re-grab) wakes the VM
    shown: bool,
}

const TOUCH: usize = 0;
const KEYS: usize = 1;
const KIND: [&str; 2] = ["touch", "keys"];

impl Bridge {
    fn send(&mut self, kind: usize, events: &[Ev]) {
        let Some(c) = self.conn[kind].as_mut() else { return };
        if events.is_empty() {
            return;
        }
        if c.write_all(&encode(events)).is_err() {
            log(&format!("crosvm {} connection lost", KIND[kind]));
            self.conn[kind] = None;
        }
    }

    /// Key events of a group for the guest: only of presses it sees from the start.
    fn keys(&mut self, group: usize, on: bool, ev: Vec<Ev>) -> Vec<Ev> {
        let told = &mut self.told[group];
        ev.into_iter()
            .filter(|e| {
                e.0 != EV_KEY || match e.2 {
                    0 => told.remove(&e.1),
                    1 => on && { told.insert(e.1); true },
                    _ => told.contains(&e.1),
                }
            })
            .collect()
    }

    fn let_go(&mut self, group: usize) {
        let mut up: Vec<Ev> = std::mem::take(&mut self.told[group]).into_iter().map(|k| (EV_KEY, k, 0)).collect();
        if !up.is_empty() {
            up.push((EV_SYN, 0, 0));
            self.send(KEYS, &up);
        }
    }

    fn apply(&mut self) {
        let mut back = self.touch.reopen();
        for k in &mut self.keys {
            back = k.reopen() && back;
        }
        for p in &mut self.power {
            back = p.reopen() && back;
        }
        let lent = self.st.display && !self.st.paused;
        let had = self.touch.grabbed;
        let mut ok = self.touch.grab(lent) && back;
        if self.touch.grabbed && !had && let Some(f) = self.touch.f.as_ref() {
            let e = self.slots.begin(f);
            self.send(TOUCH, &e);
        }
        if !self.touch.grabbed {
            let e = self.slots.cancel();
            self.send(TOUCH, &e);
        }
        if !self.st.display {
            self.let_go(0);
        }
        let woke = lent && !self.shown && !self.power.is_empty();
        self.shown = self.st.display;
        for p in &mut self.power {
            ok = p.grab(self.st.display) && ok; // also while paused: the VM wakes its own screen
        }
        if woke {
            self.send(KEYS, &[(EV_KEY, KEY_WAKEUP, 1), (EV_SYN, 0, 0), (EV_KEY, KEY_WAKEUP, 0), (EV_SYN, 0, 0)]);
        }
        self.st.retry = !ok;
        if !self.st.buttons {
            self.let_go(1);
        }
    }

    fn control(&mut self, msg: &str) {
        let w: Vec<&str> = msg.split_whitespace().collect();
        match w.as_slice() {
            ["display", v] => self.st.display = *v == "on",
            ["buttons", v] => self.st.buttons = *v == "on",
            ["pause"] => self.st.paused = true,
            // mothershipd: the guest is still blanked though shown (KEY_WAKEUP did not wake it): one power key press
            ["power"] if self.st.display => {
                self.send(KEYS, &[(EV_KEY, KEY_POWER, 1), (EV_SYN, 0, 0), (EV_KEY, KEY_POWER, 0), (EV_SYN, 0, 0)]);
                log("power key (wake)");
                return;
            }
            ["resume"] => self.st.paused = false,
            _ => {}
        }
        self.apply();
        log(&format!("state {:?}", self.st));
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: mship-inputd <vm dir> <touch evdev> <key evdev>[,...] [<power key evdev>[,<wake gesture evdev>]]");
        std::process::exit(2);
    }
    let d = Path::new(&a[1]).to_path_buf();
    let open = |p: &str| Dev::open(p).unwrap_or_else(|e| {
        eprintln!("mship-inputd: {p}: {e}");
        std::process::exit(1);
    });
    let socks = [listener(&d, "touch.sock").unwrap(), listener(&d, "keys.sock").unwrap()];
    let _ = std::fs::remove_file(d.join("input.ctl"));
    let ctl = UnixDatagram::bind(d.join("input.ctl")).unwrap();
    let mut b = Bridge {
        slots: Slots::default(),
        told: Default::default(),
        touch: open(&a[2]),
        keys: a[3].split(',').filter(|k| !k.is_empty()).map(open).collect(),
        power: a.get(4).map_or(vec![], |p| p.split(',').filter(|p| !p.is_empty()).map(open).collect()),
        conn: [None, None],
        st: State::default(),
        held: BTreeMap::new(),
        pair: Pair { on: mship_core::device::home_keys().len() > 1, taken: false },
        shown: false,
    };
    log(&format!("ready: touch {}, keys {}, power {}", a[2], a[3], a.get(4).map_or("-", |s| s)));
    loop {
        let mut fds = vec![ctl.as_raw_fd(), b.touch.fd()];
        fds.extend(b.keys.iter().map(Dev::fd));
        fds.extend(b.power.iter().map(Dev::fd));
        let listening: Vec<usize> = (0..2).filter(|k| b.conn[*k].is_none()).collect();
        fds.extend(listening.iter().map(|k| socks[*k].as_raw_fd()));
        let mut pfds: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let timeout = if b.st.retry { 500 } else { -1 };
        unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout) };
        let ready = |fd: RawFd| fd >= 0 && pfds.iter().any(|p| p.fd == fd && p.revents != 0);
        // a device that went away: POLLERR/POLLHUP/POLLNVAL for ever, until it is dropped
        let gone = |fd: RawFd| fd >= 0 && pfds.iter().any(|p| p.fd == fd && p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0);
        if gone(b.touch.fd()) {
            b.touch.lost();
        }
        for k in &mut b.keys {
            if gone(k.fd()) {
                k.lost();
            }
        }
        for p in b.power.iter_mut().filter(|p| gone(p.fd())) {
            p.lost();
        }
        if !b.touch.alive() || b.keys.iter().any(|k| !k.alive()) || b.power.iter().any(|p| !p.alive()) {
            b.st.retry = true;
        }
        if b.st.retry {
            b.apply();
        }
        for k in listening {
            if ready(socks[k].as_raw_fd())
                && let Ok((c, _)) = socks[k].accept()
            {
                b.conn[k] = Some(c);
                log(&format!("crosvm connected ({})", KIND[k]));
            }
        }
        if ready(ctl.as_raw_fd()) {
            let mut m = [0u8; 256];
            if let Ok(n) = ctl.recv(&mut m) {
                b.control(&String::from_utf8_lossy(&m[..n]));
            }
        }
        if ready(b.touch.fd()) {
            let ev = b.touch.read();
            if b.touch.grabbed {
                let ev: Vec<Ev> = ev.into_iter().filter(|e| matches!(e.0, EV_SYN | EV_KEY | EV_ABS)).collect();
                let ev = b.slots.filter(ev);
                b.send(TOUCH, &ev);
            }
        }
        for i in 0..b.power.len() {
            if !ready(b.power[i].fd()) {
                continue;
            }
            let ev: Vec<Ev> = b.power[i].read().into_iter().filter(|e| matches!(e.0, EV_SYN | EV_KEY)).collect();
            if b.power[i].grabbed {
                let ev = b.keys(0, true, ev);
                b.send(KEYS, &ev);
            }
        }
        for i in 0..b.keys.len() {
            if !ready(b.keys[i].fd()) {
                continue;
            }
            let mut out = vec![];
            for (t, code, val) in b.keys[i].read() {
                if t == EV_KEY && (code == VOLUP || code == VOLDOWN) {
                    if val == 1 {
                        b.held.insert(code, Instant::now());
                    } else if val == 0 {
                        b.held.remove(&code);
                    }
                    out.extend(b.pair.filter(&b.held, (t, code, val)));
                }
            }
            let on = b.st.buttons;
            let mut out = b.keys(1, on, out);
            if on && !out.is_empty() {
                out.push((EV_SYN, 0, 0));
                b.send(KEYS, &out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtio_input_event() {
        assert_eq!(encode(&[(EV_KEY, VOLUP, 1)]), [1, 0, 115, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn volume_pair_stays_here() {
        let mut held = BTreeMap::new();
        let mut p = Pair { on: true, taken: false };
        let mut ev = |p: &mut Pair, code, val| {
            if val == 1 { held.insert(code, Instant::now()); } else if val == 0 { held.remove(&code); }
            p.filter(&held, (EV_KEY, code, val))
        };
        assert_eq!(ev(&mut p, VOLUP, 1), [(EV_KEY, VOLUP, 1)]);
        assert_eq!(ev(&mut p, VOLDOWN, 1), [(EV_KEY, VOLUP, 0)]);
        assert!(ev(&mut p, VOLUP, 2).is_empty());
        assert!(ev(&mut p, VOLUP, 0).is_empty());
        assert!(ev(&mut p, VOLDOWN, 0).is_empty());
        // and works again afterwards
        assert_eq!(ev(&mut p, VOLDOWN, 1), [(EV_KEY, VOLDOWN, 1)]);
        assert_eq!(ev(&mut p, VOLDOWN, 0), [(EV_KEY, VOLDOWN, 0)]);
        // a phone with a home key: everything goes to the VM
        p.on = false;
        ev(&mut p, VOLUP, 1);
        assert_eq!(ev(&mut p, VOLDOWN, 1), [(EV_KEY, VOLDOWN, 1)]);
    }

    const X: u16 = 0x35;
    const Y: u16 = 0x36;
    const SYN: Ev = (EV_SYN, 0, 0);

    fn abs(code: u16, v: i32) -> Ev {
        (EV_ABS, code, v)
    }

    /// The touchscreen's state for the guest, a guest that was told everything else before.
    fn started(cur: usize, ids: [i32; 2], x: [i32; 2], y: [i32; 2]) -> (Slots, Vec<Ev>) {
        let mut s = Slots::default();
        let out = s.start(cur, &ids, &x, &y);
        (s, out)
    }

    #[test]
    fn first_touch_after_one_on_the_host() {
        // mothershipOS was touched last, at (500, 9) in slot 1: the kernel leaves that slot and column out next time
        let (mut s, sync) = started(1, [-1, -1], [3, 500], [4, 9]);
        assert_eq!(sync, [abs(ABS_SLOT, 0), abs(X, 3), abs(Y, 4), abs(ABS_SLOT, 1), abs(X, 500), abs(Y, 9), abs(ABS_SLOT, 1), SYN]);
        let got = s.filter(vec![abs(ABS_TRACKING, 7), abs(Y, 80), (EV_KEY, BTN_TOUCH, 1), SYN]);
        assert_eq!(got, [abs(ABS_TRACKING, 7), abs(ABS_TOOL, 0), abs(Y, 80), (EV_KEY, BTN_TOUCH, 1), SYN]);
    }

    #[test]
    fn a_finger_down_at_attach_is_not_the_vms() {
        let (mut s, sync) = started(0, [5, -1], [10, 0], [20, 0]);
        assert!(!sync.iter().any(|e| e.1 == ABS_TRACKING || e.1 == BTN_TOUCH));
        // it moves while a new one comes down in the other slot
        assert_eq!(s.filter(vec![abs(X, 11), SYN]), [(EV_KEY, BTN_TOUCH, 0), SYN]);
        let got = s.filter(vec![abs(X, 12), abs(ABS_SLOT, 1), abs(ABS_TRACKING, 6), abs(X, 30), SYN]);
        assert_eq!(got, [abs(ABS_SLOT, 1), abs(ABS_TRACKING, 6), abs(ABS_TOOL, 0), abs(X, 30), (EV_KEY, BTN_TOUCH, 1), SYN]);
        // it lifts, still unseen; its slot's next finger is the VM's
        assert_eq!(s.filter(vec![abs(ABS_SLOT, 0), abs(ABS_TRACKING, -1), SYN]), [(EV_KEY, BTN_TOUCH, 1), SYN]);
        let got = s.filter(vec![abs(ABS_TRACKING, 8), abs(X, 40), SYN]);
        assert_eq!(got, [abs(ABS_SLOT, 0), abs(ABS_TRACKING, 8), abs(ABS_TOOL, 0), abs(X, 40), (EV_KEY, BTN_TOUCH, 1), SYN]);
    }

    #[test]
    fn cancel_is_a_palm_then_gone() {
        let (mut s, _) = started(0, [-1, -1], [0, 0], [0, 0]);
        s.filter(vec![abs(ABS_TRACKING, 1), SYN, abs(ABS_SLOT, 1), abs(ABS_TRACKING, 2), SYN]);
        assert_eq!(s.cancel(), [
            abs(ABS_SLOT, 0), abs(ABS_TOOL, 2), SYN, abs(ABS_SLOT, 1), abs(ABS_TOOL, 2), SYN,
            abs(ABS_SLOT, 0), abs(ABS_TRACKING, -1), abs(ABS_SLOT, 1), abs(ABS_TRACKING, -1), (EV_KEY, BTN_TOUCH, 0), SYN,
        ]);
        assert!(s.cancel().is_empty()); // once
    }

    /// A bridge without devices, and crosvm's ends of its connections.
    fn bridge() -> (Bridge, [UnixStream; 2]) {
        let none = || Dev { f: None, name: String::new(), grabbed: false };
        let ((a, touch), (b, keys)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        for s in [&touch, &keys] {
            s.set_nonblocking(true).unwrap();
        }
        let b = Bridge { slots: Slots::default(), told: Default::default(), touch: none(), keys: vec![], power: vec![], conn: [Some(a), Some(b)],
                         st: State::default(), held: BTreeMap::new(), pair: Pair::default(), shown: false };
        (b, [touch, keys])
    }

    fn sent(s: &mut UnixStream) -> Vec<u8> {
        let mut b = [0u8; 4096];
        let n = std::io::Read::read(s, &mut b).unwrap_or(0);
        b[..n].to_vec()
    }

    #[test]
    fn taking_the_display_cancels_its_fingers() {
        let (mut b, [mut touch, _keys]) = bridge();
        b.control("display on");
        b.slots.filter(vec![abs(ABS_TRACKING, 1), SYN]);
        assert!(sent(&mut touch).is_empty());
        b.control("display off");
        assert_eq!(sent(&mut touch), encode(&[abs(ABS_SLOT, 0), abs(ABS_TOOL, 2), SYN, abs(ABS_SLOT, 0), abs(ABS_TRACKING, -1), (EV_KEY, BTN_TOUCH, 0), SYN]));
    }

    #[test]
    fn keys_the_guest_saw_pressed() {
        let (mut b, _c) = bridge();
        // down before the attach: neither its repeats nor its release
        assert!(b.keys(1, false, vec![(EV_KEY, VOLUP, 1)]).is_empty());
        assert!(b.keys(1, true, vec![(EV_KEY, VOLUP, 2), (EV_KEY, VOLUP, 0)]).is_empty());
        let press = vec![(EV_KEY, VOLUP, 1), (EV_KEY, VOLUP, 2), (EV_KEY, VOLUP, 0)];
        assert_eq!(b.keys(1, true, press.clone()), press);
    }

    #[test]
    fn a_key_down_at_release_is_let_go() {
        let (mut b, [_touch, mut keys]) = bridge();
        b.control("display on");
        b.control("buttons on");
        b.keys(0, true, vec![(EV_KEY, KEY_POWER, 1)]);
        b.keys(1, true, vec![(EV_KEY, VOLDOWN, 1)]);
        // each group its own
        b.control("buttons off");
        assert_eq!(sent(&mut keys), encode(&[(EV_KEY, VOLDOWN, 0), SYN]));
        b.control("display off");
        assert_eq!(sent(&mut keys), encode(&[(EV_KEY, KEY_POWER, 0), SYN]));
        // the real release afterwards isn't the guest's
        assert!(b.keys(0, true, vec![(EV_KEY, KEY_POWER, 0)]).is_empty());
    }
}
