//! The phone's vibration motor for the VM (mship.vibrator). Every VM may use it at any time: the motor's driver adds up
//! what several want. It stops when the VM's crosvm goes away or mothershipd puts the VM to sleep, and by itself after
//! the order's time (the kernel counts it, so also if this process hangs).

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;

use mship_core::vibrator::{CODE, EV_SND, Order};

use crate::{EV_SIZE, find, log};

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
/// _IOW('E', 0x80, struct ff_effect)
const EVIOCSFF: libc::c_ulong = 0x4030_4580;

/// struct ff_effect (64-bit) with a rumble
#[repr(C, align(8))]
struct Effect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: [u16; 2],
    length: u16,
    delay: u16,
    pad: u16,
    strong: u16,
    weak: u16,
    rest: [u16; 14],
}

/// What turns the motor.
pub trait Drive {
    fn set(&mut self, o: Order) -> std::io::Result<()>;
}

/// The motor's event node, found again by its name when its driver comes back.
pub struct Node {
    name: String,
    f: Option<std::fs::File>,
    /// the kernel's number of our effect; -1: none yet
    id: i16,
}

fn open(path: &str) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path)
}

impl Node {
    pub fn new(path: &str) -> std::io::Result<Self> {
        Ok(Self { name: crate::dev_name(path).unwrap_or_default(), f: Some(open(path)?), id: -1 })
    }

    fn try_set(&mut self, o: Order) -> std::io::Result<()> {
        let Some(f) = &mut self.f else { return Err(std::io::ErrorKind::NotFound.into()) };
        if o != Order::STOP {
            // the same effect again: it goes on without a gap
            let mut e = Effect { kind: FF_RUMBLE, id: self.id, direction: 0, trigger: [0; 2], length: o.ms, delay: 0, pad: 0, strong: o.strength, weak: 0, rest: [0; 14] };
            if unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSFF, &mut e as *mut Effect) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            self.id = e.id;
        } else if self.id < 0 {
            return Ok(());
        }
        let mut ev = [0u8; EV_SIZE];
        ev[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
        ev[18..20].copy_from_slice(&(self.id as u16).to_ne_bytes());
        ev[20..24].copy_from_slice(&i32::from(o != Order::STOP).to_ne_bytes());
        f.write_all(&ev)
    }
}

impl Drive for Node {
    fn set(&mut self, o: Order) -> std::io::Result<()> {
        if self.f.is_none() {
            (self.f, self.id) = (find(&self.name).and_then(|p| open(&p).ok()), -1);
        }
        let r = self.try_set(o);
        if r.as_ref().is_err_and(|e| e.raw_os_error() == Some(libc::ENODEV)) {
            self.f = None; // its driver was rebound: the next order finds it again
        }
        r
    }
}

/// The VM's end: crosvm's connection and the motor.
pub struct Motor<D> {
    drive: D,
    conn: Option<UnixStream>,
    /// the start of an event that isn't complete yet
    rest: Vec<u8>,
}

impl<D: Drive> Motor<D> {
    pub fn new(drive: D) -> Self {
        Self { drive, conn: None, rest: vec![] }
    }

    pub fn connect(&mut self, c: UnixStream) {
        let _ = c.set_nonblocking(true);
        self.stop();
        self.rest.clear();
        self.conn = Some(c);
    }

    pub fn connected(&self) -> bool {
        self.conn.is_some()
    }

    /// -1 without a VM (poll skips it)
    pub fn fd(&self) -> RawFd {
        self.conn.as_ref().map_or(-1, |c| c.as_raw_fd())
    }

    pub fn stop(&mut self) {
        self.set(Order::STOP);
    }

    fn set(&mut self, o: Order) {
        if let Err(e) = self.drive.set(o) {
            log(&format!("the vibration motor: {e}"));
        }
    }

    /// crosvm wrote something, or went away.
    pub fn read(&mut self) {
        let Some(c) = &mut self.conn else { return };
        let mut b = [0u8; 4096];
        match c.read(&mut b) {
            Ok(n) if n > 0 => self.rest.extend_from_slice(&b[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => return,
            _ => {
                log("crosvm vibrator connection lost");
                self.conn = None;
                return self.stop();
            }
        }
        // virtio_input_event: le16 type, le16 code, le32 value
        let whole = self.rest.len() / 8 * 8;
        let last = self.rest[..whole]
            .as_chunks::<8>().0.iter()
            .filter(|e| u16::from_le_bytes([e[0], e[1]]) == EV_SND && u16::from_le_bytes([e[2], e[3]]) == CODE)
            .next_back()
            .map(|e| i32::from_le_bytes([e[4], e[5], e[6], e[7]]));
        self.rest.drain(..whole);
        // each order replaces the one before: of several at once only the last counts
        if let Some(v) = last {
            self.set(Order::from_value(v));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake(Vec<Order>);

    impl Drive for Fake {
        fn set(&mut self, o: Order) -> std::io::Result<()> {
            self.0.push(o);
            Ok(())
        }
    }

    fn event(kind: u16, code: u16, v: i32) -> Vec<u8> {
        [kind.to_le_bytes().as_slice(), &code.to_le_bytes(), &v.to_le_bytes()].concat()
    }

    fn motor() -> (Motor<Fake>, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        let mut m = Motor::new(Fake::default());
        m.connect(a);
        m.drive.0.clear();
        (m, b)
    }

    #[test]
    fn the_kernels_struct() {
        assert_eq!((size_of::<Effect>(), std::mem::offset_of!(Effect, length), std::mem::offset_of!(Effect, strong)), (48, 10, 16));
    }

    #[test]
    fn the_last_order_counts() {
        let (mut m, mut vm) = motor();
        let (a, b) = (Order { ms: 20, strength: 1000 }, Order { ms: 30, strength: 2000 });
        let mut bytes = [event(EV_SND, CODE, a.value()), event(0, 0, 0), event(EV_SND, CODE, b.value()), event(0, 0, 0)].concat();
        // other events aren't orders
        bytes.extend(event(EV_SND, 1, 440));
        bytes.extend(event(0x11, CODE, 1 << 20));
        vm.write_all(&bytes).unwrap();
        m.read();
        assert_eq!(m.drive.0, [b]);
        m.read(); // nothing new
        assert_eq!(m.drive.0.len(), 1);
    }

    #[test]
    fn an_order_in_two_pieces() {
        let (mut m, mut vm) = motor();
        let o = Order { ms: 20, strength: 1000 };
        let bytes = event(EV_SND, CODE, o.value());
        vm.write_all(&bytes[..5]).unwrap();
        m.read();
        assert!(m.drive.0.is_empty());
        vm.write_all(&bytes[5..]).unwrap();
        m.read();
        assert_eq!(m.drive.0, [o]);
    }

    #[test]
    fn it_stops_with_the_vm() {
        let (mut m, mut vm) = motor();
        vm.write_all(&event(EV_SND, CODE, Order { ms: 9000, strength: 0xffff }.value())).unwrap();
        m.read();
        drop(vm);
        m.read();
        assert_eq!(m.drive.0.last(), Some(&Order::STOP));
        assert!(!m.connected() && m.fd() == -1);
    }
}
