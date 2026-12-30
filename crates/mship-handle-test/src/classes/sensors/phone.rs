//! The phone's side of the radio and sensor cases (sensors, gnss, modem, fingerprint): the services' control sockets,
//! and the hardware behind them read without the services (QMI over QRTR), so a service's own word is not the only
//! evidence. Unit tests use a fake [`Phone`].

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{Ctx, Outcome};

/// QMI services
pub const DMS: u32 = 0x02;
pub const LOC: u32 = 0x10;
/// Qualcomm SEE: the sensor DSP's sensors
pub const SEE: u32 = 400;

/// What the sensor DSP itself reported while a recording ran: samples by SEE data type.
pub type Recording = BTreeMap<String, Vec<Vec<f32>>>;

pub trait Phone {
    /// One request to a service's control socket.
    fn control(&mut self, socket: &str, msg: &str) -> Result<String, String>;
    /// A client of a service's stream socket; the last one is closed by opening another or [`close`](Self::close).
    fn open(&mut self, socket: &str) -> Result<(), String>;
    fn send(&mut self, b: &[u8]) -> Result<(), String>;
    fn receive(&mut self, ms: u64) -> Result<Vec<u8>, String>;
    fn close(&mut self);
    /// Where a QMI service runs: QRTR (node, port), empty when nothing offers it.
    fn qmi(&mut self, service: u32) -> Result<Vec<(u32, u32)>, String>;
    /// The answer to a QMI query without arguments (reads only).
    fn qmi_read(&mut self, service: u32, msg: u16) -> Result<BTreeMap<u8, Vec<u8>>, String>;
    /// Power the NFC chip, send it one packet: what it says within `ms`.
    fn nci(&mut self, packet: &[u8], ms: u64) -> Result<Vec<Vec<u8>>, String>;
    /// Does the sensor DSP have a sensor of this SEE data type?
    fn dsp_has(&mut self, data_type: &str) -> Result<bool, String>;
    /// Record the DSP's own streams from now until [`record_stop`](Self::record_stop).
    fn record(&mut self, data_types: &[&str], hz: f32) -> Result<(), String>;
    fn record_stop(&mut self) -> Result<Recording, String>;
    /// Names in a directory (none: no such directory).
    fn list(&self, dir: &str) -> Vec<String>;
    fn sleep(&mut self, ms: u64);
    /// The phone's clock, UTC in milliseconds since 1970.
    fn utc_ms(&self) -> i64;
    /// An option of the person who runs the tests: the environment's MSHIP_TEST_<NAME>.
    fn asked(&self, name: &str) -> Option<String>;
    /// A number no earlier run used, below `max`.
    fn random(&mut self, max: u32) -> u32;
}

/// `status` of a service.
pub fn status(p: &mut dyn Phone, socket: &str) -> Result<Value, String> {
    let r = p.control(socket, "status")?;
    serde_json::from_str(&r).map_err(|e| format!("{socket}: status is not JSON ({e}): {}", r.chars().take(80).collect::<String>()))
}

/// Ask for the status until `ok` or the time is over; the last status and whether it was ok.
pub fn wait_status(p: &mut dyn Phone, socket: &str, ms: u64, ok: impl Fn(&Value) -> bool) -> (Value, bool) {
    let mut waited = 0;
    loop {
        let s = status(p, socket).unwrap_or(Value::Null);
        if ok(&s) {
            return (s, true);
        }
        if waited >= ms {
            return (s, false);
        }
        p.sleep(200);
        waited += 200;
    }
}

// ---------------------------------------------------------------- what every case here does

/// A case's body: the evidence, or how it ended otherwise.
pub type Run = Result<String, Outcome>;

pub fn outcome(r: Run) -> Outcome {
    r.map_or_else(|o| o, |evidence| Outcome::Pass { evidence })
}

pub fn fail<T>(what: impl Into<String>, look_at: impl Into<String>) -> Result<T, Outcome> {
    Err(Outcome::Fail { what: what.into(), look_at: look_at.into() })
}

/// The class's handle. Without one, or one the port says this phone hasn't: not on this phone, unless the port configured
/// it or its service failed. One that the port has and its service doesn't find is for the case to judge.
pub fn offered(ctx: &mut dyn Ctx, p: &dyn Phone, class: &str) -> Result<Value, Outcome> {
    if let Some(h) = ctx.handles(class).into_iter().next() {
        if h["present"] == false && !ctx.ported(h["id"].as_str().unwrap_or("")) {
            return Err(Outcome::NotHere { why: h["why"].as_str().unwrap_or("its handle says not present").into() });
        }
        return Ok(h);
    }
    if p.list("/etc/mothership").contains(&format!("{class}.json")) {
        return fail(format!("/etc/mothership/{class}.json is there, but no {class} handle is published"), format!("journalctl -u mship-{class}"));
    }
    Err(ctx.unpublished(class))
}

/// Ask the guest; an error is the case's failure.
pub fn guest(ctx: &mut dyn Ctx, command: &str, args: Value) -> Result<Value, Outcome> {
    ctx.guest(command, args).or_else(|e| fail(format!("{command} in the guest: {e}"), "the test VM's slots and its log"))
}

pub fn attach(ctx: &mut dyn Ctx, group: &str) -> Result<(), Outcome> {
    ctx.attach(group).or_else(|e| fail(format!("lending {group}: {e}"), "journalctl -u mothershipd"))
}

/// Restart a class's service (mship-<class>).
pub fn restart(ctx: &mut dyn Ctx, class: &str) -> Result<(), Outcome> {
    ctx.restart_service(class).or_else(|e| fail(format!("restarting mship-{class}: {e}"), format!("journalctl -u mship-{class}")))
}

/// Kill the VM as a crash would, look at the host with `then`, start the VM again whatever `then` says.
pub fn killed(ctx: &mut dyn Ctx, p: &mut dyn Phone, then: impl FnOnce(&mut dyn Phone) -> Run) -> Run {
    let look = "journalctl -u mothershipd and the VM's log";
    ctx.kill_vm().or_else(|e| fail(format!("killing the VM: {e}"), look))?;
    let r = then(p);
    ctx.start_vm().or_else(|e| fail(format!("starting the VM again: {e}"), look))?;
    r
}

pub fn detach(ctx: &mut dyn Ctx, group: &str) -> Result<(), Outcome> {
    ctx.detach(group).or_else(|e| fail(format!("taking {group} back: {e}"), "journalctl -u mothershipd"))
}

#[derive(Default)]
pub struct Real {
    stream: Option<UnixStream>,
    rec: Option<(Arc<AtomicBool>, JoinHandle<Result<Recording, String>>)>,
}

impl Phone for Real {
    fn control(&mut self, socket: &str, msg: &str) -> Result<String, String> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let me = format!("/run/mothership/.handle-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let r = (|| {
            let s = UnixDatagram::bind(&me)?;
            s.set_read_timeout(Some(Duration::from_secs(10)))?;
            s.send_to(msg.as_bytes(), socket)?;
            let mut b = vec![0u8; 65536];
            let n = s.recv(&mut b)?;
            Ok(String::from_utf8_lossy(&b[..n]).into_owned())
        })();
        let _ = std::fs::remove_file(&me);
        r.map_err(|e: std::io::Error| format!("{socket}: {msg}: {e}"))
    }

    fn open(&mut self, socket: &str) -> Result<(), String> {
        self.stream = Some(UnixStream::connect(socket).map_err(|e| format!("{socket}: {e}"))?);
        Ok(())
    }

    fn send(&mut self, b: &[u8]) -> Result<(), String> {
        self.stream.as_mut().ok_or("no stream")?.write_all(b).map_err(|e| e.to_string())
    }

    fn receive(&mut self, ms: u64) -> Result<Vec<u8>, String> {
        let s = self.stream.as_mut().ok_or("no stream")?;
        let end = Instant::now() + Duration::from_millis(ms);
        let (mut out, mut b) = (vec![], [0u8; 4096]);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(out);
            }
            s.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
            match s.read(&mut b) {
                Ok(0) => return Ok(out),
                Ok(n) => out.extend_from_slice(&b[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    fn close(&mut self) {
        self.stream = None;
    }

    fn qmi(&mut self, service: u32) -> Result<Vec<(u32, u32)>, String> {
        servers(service)
    }

    fn qmi_read(&mut self, service: u32, msg: u16) -> Result<BTreeMap<u8, Vec<u8>>, String> {
        let at = *servers(service)?.first().ok_or(format!("no QMI service {service:#x} on QRTR"))?;
        Client::new(at)?.request(msg, &[])
    }

    fn nci(&mut self, packet: &[u8], ms: u64) -> Result<Vec<Vec<u8>>, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK).open("/dev/nci0").map_err(|e| e.to_string())?;
        f.write_all(packet).map_err(|e| e.to_string())?;
        let end = Instant::now() + Duration::from_millis(ms);
        let (mut out, mut b) = (vec![], [0u8; 258]);
        while Instant::now() < end {
            match f.read(&mut b) {
                Ok(n) if n > 0 => out.push(b[..n].to_vec()),
                Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => return Err(e.to_string()),
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        Ok(out)
    }

    fn dsp_has(&mut self, data_type: &str) -> Result<bool, String> {
        Ok(suid(see()?, data_type)?.is_some())
    }

    fn record(&mut self, data_types: &[&str], hz: f32) -> Result<(), String> {
        let at = see()?;
        let mut streams = vec![];
        for t in data_types {
            let id = suid(at, t)?.ok_or(format!("the DSP has no {t} sensor"))?;
            let mut c = Client::new(at)?;
            c.request(0x20, &see_request(&id, 513, &[&[0x0d][..], &hz.to_le_bytes()].concat()))?;
            streams.push((t.to_string(), id, c));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let t = std::thread::spawn(move || {
            let mut out = Recording::new();
            while !flag.load(Ordering::Relaxed) {
                for (t, _, c) in &mut streams {
                    for ind in c.indications(20)? {
                        out.entry(t.clone()).or_default().extend(samples(&ind));
                    }
                }
            }
            for (_, id, c) in &mut streams {
                let _ = c.request(0x20, &see_request(id, 10, &[])); // off
            }
            Ok(out)
        });
        self.rec = Some((stop, t));
        Ok(())
    }

    fn record_stop(&mut self) -> Result<Recording, String> {
        let (stop, t) = self.rec.take().ok_or("no recording")?;
        stop.store(true, Ordering::Relaxed);
        t.join().map_err(|_| "the recording ended badly")?
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(Path::new(dir)).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    fn sleep(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn utc_ms(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
    }

    fn asked(&self, name: &str) -> Option<String> {
        std::env::var(format!("MSHIP_TEST_{}", name.to_uppercase())).ok()
    }

    fn random(&mut self, max: u32) -> u32 {
        let mut b = [0u8; 4];
        let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
        u32::from_le_bytes(b) % max.max(1)
    }
}

impl Drop for Real {
    fn drop(&mut self) {
        let _ = self.record_stop(); // a case that gave up early must not leave the DSP streaming
    }
}

// ---------------------------------------------------------------- QMI over QRTR, on its own (not the services' code)

const AF_QIPCRTR: i32 = 42;
const NAME_SERVICE: u32 = 0xffff_fffe;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Addr {
    family: u16,
    node: u32,
    port: u32,
}

struct Sock(OwnedFd, u32);

impl Sock {
    fn new() -> Result<Self, String> {
        let e = || format!("QRTR: {}", std::io::Error::last_os_error());
        let fd = unsafe { libc::socket(AF_QIPCRTR, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0) };
        if fd < 0 {
            return Err(e());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let (mut a, mut n) = (Addr::default(), size_of::<Addr>() as libc::socklen_t);
        if unsafe { libc::getsockname(fd.as_raw_fd(), (&raw mut a).cast(), &mut n) } != 0 {
            return Err(e());
        }
        Ok(Self(fd, a.node))
    }

    fn send(&self, (node, port): (u32, u32), b: &[u8]) -> Result<(), String> {
        let a = Addr { family: AF_QIPCRTR as u16, node, port };
        let n = unsafe { libc::sendto(self.0.as_raw_fd(), b.as_ptr().cast(), b.len(), 0, (&raw const a).cast(), size_of::<Addr>() as libc::socklen_t) };
        if n < 0 { Err(format!("QRTR {node}:{port}: {}", std::io::Error::last_os_error())) } else { Ok(()) }
    }

    /// The next datagram within `ms`.
    fn receive(&self, ms: i32) -> Option<((u32, u32), Vec<u8>)> {
        let mut p = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, ms) } <= 0 {
            return None;
        }
        let mut b = vec![0u8; 65536];
        let (mut a, mut l) = (Addr::default(), size_of::<Addr>() as libc::socklen_t);
        let n = unsafe { libc::recvfrom(self.0.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0, (&raw mut a).cast(), &mut l) };
        if n < 0 {
            return None;
        }
        b.truncate(n as usize);
        Some(((a.node, a.port), b))
    }
}

fn servers(service: u32) -> Result<Vec<(u32, u32)>, String> {
    let s = Sock::new()?;
    let ask: Vec<u8> = [10, service, 0, 0, 0].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
    s.send((s.1, NAME_SERVICE), &ask)?;
    let mut out = vec![];
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        let Some(((_, NAME_SERVICE), b)) = s.receive(100) else { continue };
        let w = |i: usize| b.get(i * 4..i * 4 + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()));
        match (w(0), w(1)) {
            (4, 0) => break, // the end of the list
            (4, s) if s == service => out.push((w(3), w(4))),
            _ => {}
        }
    }
    Ok(out)
}

fn see() -> Result<(u32, u32), String> {
    servers(SEE)?.first().copied().ok_or("the sensor DSP offers no sensor service (QMI 400 on QRTR)".into())
}

struct Client {
    s: Sock,
    at: (u32, u32),
    txn: u16,
    pending: Vec<BTreeMap<u8, Vec<u8>>>,
}

/// kind, transaction, message, TLVs
fn message(b: &[u8]) -> Option<(u8, u16, u16, BTreeMap<u8, Vec<u8>>)> {
    let u16_at = |i: usize| Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]));
    let (mut i, end) = (7, 7 + u16_at(5)? as usize);
    let mut t = BTreeMap::new();
    while i + 3 <= end {
        let n = u16_at(i + 1)? as usize;
        t.insert(b[i], b.get(i + 3..i + 3 + n)?.to_vec());
        i += 3 + n;
    }
    Some((b[0], u16_at(1)?, u16_at(3)?, t))
}

impl Client {
    fn new(at: (u32, u32)) -> Result<Self, String> {
        Ok(Self { s: Sock::new()?, at, txn: 0, pending: vec![] })
    }

    fn request(&mut self, msg: u16, body: &[u8]) -> Result<BTreeMap<u8, Vec<u8>>, String> {
        self.txn += 1;
        let head = [&[0][..], &self.txn.to_le_bytes(), &msg.to_le_bytes(), &(body.len() as u16).to_le_bytes()].concat();
        self.s.send(self.at, &[&head, body].concat())?;
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            let Some((from, b)) = self.s.receive(200) else { continue };
            if from != self.at {
                continue;
            }
            match message(&b) {
                Some((2, t, m, tlvs)) if t == self.txn && m == msg => {
                    let r = tlvs.get(&2).cloned().unwrap_or_default();
                    return if r.starts_with(&[0, 0]) { Ok(tlvs) } else { Err(format!("QMI {msg:#06x}: refused ({r:02x?})")) };
                }
                Some((4, _, _, tlvs)) => self.pending.push(tlvs),
                _ => {}
            }
        }
        Err(format!("QMI {msg:#06x} to QRTR {}:{}: no answer in 5 s", self.at.0, self.at.1))
    }

    fn indications(&mut self, ms: i32) -> Result<Vec<BTreeMap<u8, Vec<u8>>>, String> {
        let mut out = std::mem::take(&mut self.pending);
        let mut wait = ms;
        while let Some((from, b)) = self.s.receive(wait) {
            wait = 0;
            if from == self.at && let Some((4, _, _, t)) = message(&b) {
                out.push(t);
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- SEE's proto2 messages

fn field(n: u8, wire: u8, b: &[u8]) -> Vec<u8> {
    let mut out = vec![n << 3 | wire];
    if wire == 2 {
        assert!(b.len() < 128); // one length byte: every message here is short
        out.push(b.len() as u8);
    }
    out.extend_from_slice(b);
    out
}

/// The TLVs of a request to the sensor `id` (its sns_std_suid message).
fn see_request(id: &[u8], msg: u32, payload: &[u8]) -> Vec<u8> {
    let std = if payload.is_empty() { vec![] } else { field(2, 2, payload) };
    let r = [field(1, 2, id), field(2, 5, &msg.to_le_bytes()), field(3, 2, &[0x08, 1, 0x10, 1]), field(4, 2, &std)].concat();
    let n = r.len() as u16;
    [&[1][..], &(n + 2).to_le_bytes(), &n.to_le_bytes(), &r, &[0x10, 1, 0, 0]].concat()
}

/// The fields of a message: number and raw content (a varint as its 8 bytes). Malformed: what came before.
fn fields(b: &[u8]) -> Vec<(u32, Vec<u8>)> {
    fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
        let mut v = 0;
        for s in (0..64).step_by(7) {
            let c = *b.get(*i)?;
            *i += 1;
            v |= ((c & 0x7f) as u64) << s;
            if c < 0x80 {
                return Some(v);
            }
        }
        None
    }
    let (mut i, mut out) = (0, vec![]);
    while i < b.len() {
        let Some(k) = varint(b, &mut i) else { break };
        let n = match k & 7 {
            0 => {
                let Some(v) = varint(b, &mut i) else { break };
                out.push(((k >> 3) as u32, v.to_le_bytes().to_vec()));
                continue;
            }
            1 => 8,
            5 => 4,
            2 => match varint(b, &mut i) {
                Some(n) => n as usize,
                None => break,
            },
            _ => break,
        };
        let Some(v) = i.checked_add(n).and_then(|e| b.get(i..e)) else { break };
        i += n;
        out.push(((k >> 3) as u32, v.to_vec()));
    }
    out
}

/// The events of a report: message id and payload.
fn see_events(ind: &BTreeMap<u8, Vec<u8>>) -> Vec<(u32, Vec<u8>)> {
    let Some(b) = ind.get(&2).and_then(|v| v.get(2..)) else { return vec![] };
    fields(b).into_iter().filter(|(n, _)| *n == 2).filter_map(|(_, e)| {
        let e = fields(&e);
        let get = |n| e.iter().find(|(f, _)| *f == n).map(|(_, v)| v.clone());
        Some((u32::from_le_bytes(get(1)?.try_into().ok()?), get(3)?))
    }).collect()
}

fn floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
}

/// The values of the sensor events (1025) in a report.
fn samples(ind: &BTreeMap<u8, Vec<u8>>) -> Vec<Vec<f32>> {
    see_events(ind).into_iter().filter(|(m, _)| *m == 1025)
        .map(|(_, p)| fields(&p).into_iter().filter(|(n, _)| *n == 1).flat_map(|(_, v)| floats(&v)).collect()).collect()
}

/// The id of the default sensor of a data type (as its message), None if the DSP has none.
fn suid(at: (u32, u32), data_type: &str) -> Result<Option<Vec<u8>>, String> {
    let lookup = [field(1, 1, &[0xab; 8]), field(2, 1, &[0xab; 8])].concat();
    let mut c = Client::new(at)?;
    c.request(0x20, &see_request(&lookup, 512, &[field(1, 2, data_type.as_bytes()), vec![0x10, 0, 0x18, 1]].concat()))?;
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        for (m, p) in c.indications(200)?.iter().flat_map(see_events) {
            if m == 768 {
                return Ok(fields(&p).into_iter().find(|(n, _)| *n == 2).map(|(_, v)| v));
            }
        }
    }
    Err(format!("{data_type}: the DSP's lookup sensor does not answer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn see_messages() {
        // a report as the DSP sends it: suid, one event {1025, timestamp, {data (packed), status}}
        let data: Vec<u8> = [0.5f32, -1.25, 9.75].iter().flat_map(|v| v.to_le_bytes()).collect();
        let ev = [field(1, 5, &1025u32.to_le_bytes()), field(2, 1, &[7; 8]), field(3, 2, &[field(1, 2, &data), vec![0x10, 3]].concat())].concat();
        let r = [field(1, 2, &[]), field(2, 2, &ev)].concat();
        let ind = BTreeMap::from([(2u8, [&(r.len() as u16).to_le_bytes()[..], &r].concat())]);
        assert_eq!(samples(&ind), vec![vec![0.5, -1.25, 9.75]]);
        // broken lengths end the message, nothing else
        assert!(fields(&[0x12, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]).is_empty());
    }

    #[test]
    fn requests() {
        let r = see_request(&[9; 18], 513, &[0x0d, 0, 0, 0x48, 0x42]);
        let n = u16::from_le_bytes([r[1], r[2]]) as usize;
        let f = fields(&r[5..3 + n]);
        assert_eq!(f[1], (2, 513u32.to_le_bytes().to_vec()));
        assert_eq!(fields(&f[3].1)[0].1, [0x0d, 0, 0, 0x48, 0x42]);
        assert_eq!(&r[3 + n..], [0x10, 1, 0, 0]);
        assert_eq!(message(&[2, 1, 0, 0x20, 0, 7, 0, 2, 4, 0, 0, 0, 0, 0]).unwrap().3[&2], [0; 4]);
    }
}
