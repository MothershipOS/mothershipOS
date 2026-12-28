//! A USB device made of software, plugged into the phone: the kernel's USB/IP host controller (CONFIG_USBIP_VHCI_HCD)
//! with this process at the other end of a socket pair instead of a network. To the host, mship-usb and crosvm it is a
//! device like any other. It keeps what it was sent and sends it back changed ([`turned`]).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};

const DIR: &str = "/sys/devices/platform/vhci_hcd.0";
/// pid.codes' numbers for tests
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;
const HIGH_SPEED: u32 = 3;
const STALL: i32 = -32;

/// The device's answer to a byte.
pub fn turned(b: &[u8]) -> Vec<u8> {
    b.iter().map(|b| b ^ 0x5a).collect()
}

pub fn available() -> bool {
    Path::new(DIR).join("attach").exists()
}

/// What the device saw.
#[derive(Debug, Default, Clone)]
pub struct Log {
    /// bytes to bulk endpoint 1
    pub got: Vec<u8>,
    /// configurations set: once per enumeration or reset
    pub configured: u32,
}

pub struct Device {
    port: u32,
    sock: UnixStream,
    pub serial: String,
    log: Arc<Mutex<Log>>,
}

struct Desc {
    device: [u8; 18],
    config: Vec<u8>,
    serial: String,
}

fn text(s: &str) -> Vec<u8> {
    let u: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
    [&[u.len() as u8 + 2, 3][..], &u].concat()
}

impl Desc {
    fn new(class: u8, serial: &str) -> Self {
        let (v, p) = (VID.to_le_bytes(), PID.to_le_bytes());
        // one vendor interface, bulk out 1 and bulk in 1, 512 bytes
        let config = [&[9, 2, 32, 0, 1, 1, 0, 0x80, 50][..], &[9, 4, 0, 0, 2, 0xff, 0, 0, 0], &[7, 5, 0x01, 2, 0, 2, 0], &[7, 5, 0x81, 2, 0, 2, 0]].concat();
        Self { device: [18, 1, 0, 2, class, 0, 0, 64, v[0], v[1], p[0], p[1], 0, 1, 1, 2, 3, 1], config, serial: serial.into() }
    }

    /// A control request: (status, data to the host).
    fn control(&self, s: &[u8], log: &mut Log) -> (i32, Vec<u8>) {
        let len = u16::from_le_bytes([s[6], s[7]]) as usize;
        let mut d = match (s[0], s[1], s[3], s[2]) {
            (0x80, 6, 1, _) => self.device.to_vec(),
            (0x80, 6, 2, _) => self.config.clone(),
            (0x80, 6, 3, 0) => vec![4, 3, 9, 4],
            (0x80, 6, 3, 1) => text("mothershipOS"),
            (0x80, 6, 3, 2) => text("Handle test"),
            (0x80, 6, 3, 3) => text(&self.serial),
            (0x80, 0, ..) => vec![0, 0],
            (0x00, 9, ..) => {
                log.configured += 1;
                vec![]
            }
            (0x00 | 0x01 | 0x02, ..) => vec![],
            _ => return (STALL, vec![]),
        };
        d.truncate(len);
        (0, d)
    }
}

fn be(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
}

/// A 48-byte header: command, seqnum, devid, direction, endpoint, then five fields and 8 bytes.
fn header(command: u32, seq: u32, f: [i32; 5]) -> Vec<u8> {
    let mut b = vec![];
    for v in [command, seq, 0, 0, 0] {
        b.extend(v.to_be_bytes());
    }
    for v in f {
        b.extend(v.to_be_bytes());
    }
    b.resize(48, 0);
    b
}

/// The device side until the port is detached.
fn serve(mut s: UnixStream, d: Desc, log: Arc<Mutex<Log>>) -> std::io::Result<()> {
    // reads waiting for data: (seqnum, length); data waiting for reads
    let (mut waiting, mut data): (VecDeque<(u32, usize)>, VecDeque<u8>) = Default::default();
    let mut h = [0u8; 48];
    loop {
        s.read_exact(&mut h)?;
        let (command, seq, input, ep) = (be(&h, 0), be(&h, 1), be(&h, 3) == 1, be(&h, 4));
        match command {
            1 => {
                let len = be(&h, 6) as usize;
                let mut out = vec![0u8; if input { 0 } else { len }];
                s.read_exact(&mut out)?;
                if ep == 0 {
                    let (status, reply) = d.control(&h[40..48], &mut log.lock().unwrap());
                    let n = if input { reply.len() } else { out.len() };
                    s.write_all(&header(3, seq, [status, n as i32, 0, 0, 0]))?;
                    if input {
                        s.write_all(&reply)?;
                    }
                } else if input {
                    waiting.push_back((seq, len));
                } else {
                    data.extend(turned(&out));
                    log.lock().unwrap().got.extend(&out);
                    s.write_all(&header(3, seq, [0, len as i32, 0, 0, 0]))?;
                }
            }
            2 => {
                // unlink: -ECONNRESET when it was still waiting, 0 when it had its answer
                let victim = be(&h, 5);
                let before = waiting.len();
                waiting.retain(|w| w.0 != victim);
                s.write_all(&header(4, seq, [if waiting.len() < before { -104 } else { 0 }, 0, 0, 0, 0]))?;
            }
            _ => return Ok(()),
        }
        while !data.is_empty()
            && let Some((seq, len)) = waiting.pop_front()
        {
            let part: Vec<u8> = data.drain(..len.min(data.len())).collect();
            s.write_all(&header(3, seq, [0, part.len() as i32, 0, 0, 0]))?;
            s.write_all(&part)?;
        }
    }
}

/// The first free high-speed port in the controller's status table.
fn free_port(status: &str) -> Option<u32> {
    status.lines().filter_map(|l| {
        let w: Vec<&str> = l.split_whitespace().collect();
        (w.first() == Some(&"hs") && w.get(2) == Some(&"004")).then(|| w[1].parse().ok())?
    }).next()
}

impl Device {
    /// Plug one in; `class` is the device class (0x11: Billboard).
    pub fn plug(class: u8, serial: &str) -> Result<Self, String> {
        let status = std::fs::read_to_string(Path::new(DIR).join("status")).map_err(|e| format!("{DIR}/status: {e}"))?;
        let port = free_port(&status).ok_or("no free port on the USB/IP controller")?;
        let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
        let log = Arc::new(Mutex::new(Log::default()));
        let (d, l, s) = (Desc::new(class, serial), log.clone(), ours.try_clone().map_err(|e| e.to_string())?);
        std::thread::spawn(move || serve(s, d, l));
        std::fs::write(Path::new(DIR).join("attach"), format!("{port} {} {} {HIGH_SPEED}", theirs.as_raw_fd(), 0x10000 + port)).map_err(|e| format!("{DIR}/attach: {e}"))?;
        Ok(Self { port, sock: ours, serial: serial.into(), log })
    }

    pub fn log(&self) -> Log {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for Device {
    /// Unplugged.
    fn drop(&mut self) {
        let _ = std::fs::write(Path::new(DIR).join("detach"), self.port.to_string());
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        let s = "hub port sta spd dev      sockfd local_busid\nhs  0000 006 003 00010002 000003 1-1\nhs  0001 004 000 00000000 000000 0-0\nss  0008 004 000 00000000 000000 0-0\n";
        assert_eq!(free_port(s), Some(1));
        assert_eq!(free_port("hub port sta\n"), None);
    }

    /// The kernel's side of the wire, by hand.
    #[test]
    fn answers_what_it_was_sent() {
        let (mut k, dev) = UnixStream::pair().unwrap();
        let log = Arc::new(Mutex::new(Log::default()));
        let l = log.clone();
        std::thread::spawn(move || serve(dev, Desc::new(0, "token"), l));
        let submit = |seq: u32, input: u32, ep: u32, len: u32, setup: [u8; 8]| {
            let mut b: Vec<u8> = [1, seq, 0, input, ep, 0, len, 0, 0, 0].iter().flat_map(|v: &u32| v.to_be_bytes()).collect();
            b.extend(setup);
            b
        };
        let reply = |k: &mut UnixStream, data: usize| {
            let mut b = vec![0u8; 48 + data];
            k.read_exact(&mut b).unwrap();
            (be(&b, 1), be(&b, 5) as i32, b[48..].to_vec())
        };
        k.write_all(&submit(1, 1, 0, 255, [0x80, 6, 3, 3, 9, 4, 255, 0])).unwrap();
        assert_eq!(reply(&mut k, 12), (1, 0, text("token")));
        k.write_all(&submit(2, 0, 0, 0, [0, 9, 1, 0, 0, 0, 0, 0])).unwrap();
        assert_eq!(reply(&mut k, 0).0, 2);
        // a read before there is anything, then the data
        k.write_all(&submit(3, 1, 1, 3, [0; 8])).unwrap();
        k.write_all(&[submit(4, 0, 1, 3, [0; 8]), b"abc".to_vec()].concat()).unwrap();
        assert_eq!(reply(&mut k, 0), (4, 0, vec![]));
        assert_eq!(reply(&mut k, 3), (3, 0, turned(b"abc")));
        let l = log.lock().unwrap();
        assert_eq!((l.got.as_slice(), l.configured), (&b"abc"[..], 1));
    }
}
