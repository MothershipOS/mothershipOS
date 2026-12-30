//! mship-nfc: the phone's NFC reader (root), the mship.nfc 1.x contract (docs/contracts/mship.nfc-1.md).
//!
//! Every VM whose manifest has a `mship.nfc` slot gets /run/mothership/nfc/<vm>.sock, which its slot's console is relayed
//! to (cuttlefish-arm64: hvc12). It carries NCI packets, and what answers there is a controller of this service's own
//! (`nfcc`), whether the VM holds the handle `nfc:0` or not. The phone's chip is /dev/nci0 (the kernel driver mship_nci:
//! one whole packet per read and write; open powers and resets it, close cuts its power). It is open only while the VM
//! that holds the handle polls for tags.
//!
//! Control: datagrams on /run/mothership/nfc.sock, one reply each: `attach <vm>`, `detach <vm> [reason]`, `state <vm>`,
//! `status`. Nothing about a tag is logged or told but how many there were.

mod nfcc;
#[cfg(test)]
mod sim;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mship_core::handle::{Direction, Handle, Progress, Report};
use mship_devices::{for_session, fresh, log, poll, publish_handles};
use serde_json::{Value, json};

use nfcc::{Nfcc, Out};

const CTL: &str = "/run/mothership/nfc.sock";
const SOCKS: &str = "/run/mothership/nfc";
const VMS: &str = "/var/lib/mothership/vms";
const CONTRACT: &str = "mship.nfc";
const DEV: &str = "/dev/nci0";
const REASONS: &[&str] = &["user", "screen", "stop", "revoked", "gone"];
/// bytes queued towards a guest that doesn't read; beyond that it is disconnected (a packet less would confuse it)
const OUT_MAX: usize = 64 * 1024;
const SCAN: Duration = Duration::from_secs(10);
/// a chip that doesn't answer at the start is asked this often, a scan apart
const PROBES: u32 = 5;

type Open = Box<dyn Fn() -> std::io::Result<OwnedFd>>;

fn open_chip() -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::open(c"/dev/nci0".as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
}

/// One packet, None: none there.
fn read_chip(fd: RawFd) -> std::io::Result<Option<Vec<u8>>> {
    let mut b = vec![0u8; 258];
    let n = unsafe { libc::read(fd, b.as_mut_ptr().cast(), b.len()) };
    if n > 0 {
        b.truncate(n as usize);
        return Ok(Some(b));
    }
    if n == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    let e = std::io::Error::last_os_error();
    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) { Ok(None) } else { Err(e) }
}

fn write_chip(fd: RawFd, p: &[u8]) -> std::io::Result<()> {
    let n = unsafe { libc::write(fd, p.as_ptr().cast(), p.len()) };
    if n == p.len() as isize { Ok(()) } else if n < 0 { Err(std::io::Error::last_os_error()) } else { Err(ErrorKind::WriteZero.into()) }
}

/// The driver turned the chip off because the phone slept.
fn slept(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(libc::ESHUTDOWN)
}

/// Is a chip there that speaks NCI? Its version. Reset only, no field.
fn probe(open: &Open) -> Result<u8, String> {
    let fd = open().map_err(|e| format!("{DEV}: {e}"))?;
    write_chip(fd.as_raw_fd(), nfcc::CORE_RESET).map_err(|e| format!("the chip can't be written to: {e}"))?;
    let end = Instant::now() + Duration::from_secs(1);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        poll(&[fd.as_raw_fd()], Some(left));
        match read_chip(fd.as_raw_fd()).map_err(|e| format!("the chip can't be read: {e}"))?.as_deref() {
            // NCI 1.0 says its version at once, 2.0 in the notification for this reset
            Some([0x40, 0, 3, 0, v, _]) => return Ok(*v),
            Some([0x60, 0, _, 2, _, v, ..]) => return Ok(*v),
            Some([0x40, 0, _, s, ..]) if *s != 0 => return Err(format!("the chip refused a reset (status {s:02x})")),
            _ => {}
        }
    }
    Err("the chip doesn't answer".into())
}

/// One VM's slot: its console's stream and the controller it sees.
struct Slot {
    listener: UnixListener,
    conn: Option<UnixStream>,
    inbuf: Vec<u8>,
    /// when the first part of an incomplete packet came
    part: Option<Instant>,
    out: Vec<u8>,
    nfcc: Nfcc,
    saved: String,
    /// polled for tags since the attach
    used: bool,
}

struct Service {
    dir: PathBuf,
    open: Open,
    chip: Option<OwnedFd>,
    slots: BTreeMap<String, Slot>,
    lent: Option<String>,
}

impl Service {
    fn new(dir: &Path, open: Open) -> Self {
        Self { dir: dir.into(), open, chip: None, slots: BTreeMap::new(), lent: None }
    }

    fn state_file(&self, vm: &str) -> PathBuf {
        self.dir.join(format!("{vm}.state"))
    }

    fn scan(&mut self, vms: &BTreeSet<String>) {
        for n in vms.iter().filter(|n| !self.slots.contains_key(*n)).cloned().collect::<Vec<_>>() {
            let path = self.dir.join(format!("{n}.sock"));
            fresh(&path);
            let listener = match UnixListener::bind(&path).and_then(|l| l.set_nonblocking(true).map(|()| l)) {
                Ok(l) => l,
                Err(e) => {
                    log(format!("{n}: {e}"));
                    continue;
                }
            };
            for_session(&path, 0o660);
            self.slots.insert(n, Slot { listener, conn: None, inbuf: vec![], part: None, out: vec![], nfcc: Nfcc::new(Default::default()), saved: String::new(), used: false });
        }
        for n in self.slots.keys().filter(|n| !vms.contains(*n)).cloned().collect::<Vec<_>>() {
            self.detach(&n, "gone");
            self.slots.remove(&n);
            let _ = std::fs::remove_file(self.dir.join(format!("{n}.sock")));
            let _ = std::fs::remove_file(self.state_file(&n));
        }
    }

    /// Do what the controller of `vm` says. Only the holder's ever asks for the chip.
    fn run(&mut self, vm: &str, out: Vec<Out>) {
        let mut todo: VecDeque<Out> = out.into();
        while let Some(o) = todo.pop_front() {
            let now = Instant::now();
            let Some(s) = self.slots.get_mut(vm) else { return };
            match o {
                Out::Guest(p) => {
                    if s.conn.is_some() {
                        s.out.extend(p);
                    }
                }
                Out::Chip(p) => {
                    let r = self.chip.as_ref().map(|c| write_chip(c.as_raw_fd(), &p));
                    if let Some(Err(e)) = r {
                        // what else it wanted from the chip goes with it
                        todo.retain(|o| matches!(o, Out::Guest(_)));
                        todo.extend(if slept(&e) { s.nfcc.chip_slept(now) } else { s.nfcc.chip_gone(&format!("the chip can't be written to: {e}"), now) });
                    }
                }
                Out::On => {
                    let r = (self.open)().map_err(|e| format!("{DEV}: {e}"));
                    let r = r.map(|c| self.chip = Some(c));
                    todo.extend(s.nfcc.powered(r, now));
                }
                Out::Off => self.chip = None,
            }
        }
        self.flush(vm);
        let Some(s) = self.slots.get_mut(vm) else { return };
        s.used |= s.nfcc.polls();
        if s.conn.is_some() {
            let now = serde_json::to_string(&s.nfcc.guest).unwrap_or_default();
            if now != s.saved {
                let _ = std::fs::write(self.dir.join(format!("{vm}.state")), &now);
                s.saved = now;
            }
        }
    }

    fn flush(&mut self, vm: &str) {
        let Some(s) = self.slots.get_mut(vm) else { return };
        let Some(c) = s.conn.as_mut() else { return };
        let mut gone = s.out.len() > OUT_MAX;
        while !s.out.is_empty() && !gone {
            match c.write(&s.out) {
                Ok(n) if n > 0 => {
                    s.out.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                _ => gone = true,
            }
        }
        if gone {
            self.disconnected(vm);
        }
    }

    fn accept(&mut self, vm: &str) {
        let state = std::fs::read_to_string(self.state_file(vm)).ok();
        let Some(s) = self.slots.get_mut(vm) else { return };
        let Ok((conn, _)) = s.listener.accept() else { return };
        let _ = conn.set_nonblocking(true);
        let again = s.conn.replace(conn).is_some();
        s.inbuf.clear();
        s.out.clear();
        s.part = None;
        // a state that is there: the service restarted under this guest (a guest that left took its state with it)
        let kept = if again { None } else { state.and_then(|t| serde_json::from_str(&t).ok()) };
        let resumed = kept.is_some();
        let mut out = s.nfcc.restarted();
        let now = Instant::now();
        if let Some(g) = kept {
            s.nfcc.guest = g;
            out.extend(s.nfcc.resume(now));
        }
        log(format!("{vm}: guest connected{}", if resumed { ", its settings kept" } else { "" }));
        self.run(vm, out);
    }

    /// The VM ended: what it had goes; the handle stays lent (mothershipd takes it back).
    fn disconnected(&mut self, vm: &str) {
        let Some(s) = self.slots.get_mut(vm) else { return };
        s.conn = None;
        s.out.clear();
        s.inbuf.clear();
        let out = s.nfcc.restarted();
        s.saved.clear();
        s.used = false;
        log(format!("{vm}: guest disconnected"));
        self.run(vm, out);
        let _ = std::fs::remove_file(self.state_file(vm));
    }

    fn on_guest(&mut self, vm: &str) {
        let Some(s) = self.slots.get_mut(vm) else { return };
        let Some(c) = s.conn.as_mut() else { return };
        let mut b = [0u8; 4096];
        match c.read(&mut b) {
            Ok(n) if n > 0 => {
                let now = Instant::now();
                // the rest of a packet comes at once; what is old was cut off by a restart of this service
                if s.part.is_some_and(|t| now > t + Duration::from_secs(1)) {
                    s.inbuf.clear();
                }
                s.inbuf.extend_from_slice(&b[..n]);
                let packets = nfcc::split(&mut s.inbuf).unwrap_or_else(|b| {
                    log(format!("{vm}: not NCI ({b:02x}), dropped"));
                    s.inbuf.clear();
                    vec![]
                });
                s.part = (!s.inbuf.is_empty()).then_some(now);
                for p in packets {
                    let Some(s) = self.slots.get_mut(vm).filter(|s| s.conn.is_some()) else { return };
                    let out = s.nfcc.guest_says(p, now);
                    self.run(vm, out);
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            _ => self.disconnected(vm),
        }
    }

    fn on_chip(&mut self) {
        let Some(vm) = self.lent.clone() else { return };
        // each packet may close the chip
        while let Some(fd) = self.chip.as_ref().map(|c| c.as_raw_fd()) {
            let r = read_chip(fd);
            let Some(s) = self.slots.get_mut(&vm) else { return };
            let before = s.nfcc.error.clone();
            let (out, more) = match r {
                Ok(Some(p)) => (s.nfcc.chip_says(&p, Instant::now()), true),
                Ok(None) => return,
                Err(e) if slept(&e) => (s.nfcc.chip_slept(Instant::now()), false),
                Err(e) => (s.nfcc.chip_gone(&format!("the chip can't be read: {e}"), Instant::now()), false),
            };
            self.say_error(&vm, &before);
            self.run(&vm, out);
            if !more {
                return;
            }
        }
    }

    fn say_error(&self, vm: &str, before: &str) {
        if let Some(e) = self.slots.get(vm).map(|s| &s.nfcc.error).filter(|e| !e.is_empty() && *e != before) {
            log(format!("chip: {e}"));
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        for vm in self.slots.keys().cloned().collect::<Vec<_>>() {
            let s = self.slots.get_mut(&vm).unwrap();
            if s.nfcc.next().is_some_and(|t| now >= t) {
                let before = s.nfcc.error.clone();
                let out = s.nfcc.tick(now);
                self.say_error(&vm, &before);
                self.run(&vm, out);
            }
        }
    }

    // ------------------------------------------------ the handle
    fn attach(&mut self, vm: &str) -> Result<(), String> {
        if !self.slots.contains_key(vm) {
            return Err(format!("{vm}: no {CONTRACT} slot in its vm.json"));
        }
        if self.lent.as_deref() == Some(vm) {
            return Ok(());
        }
        if let Some(old) = self.lent.clone() {
            self.detach(&old, "revoked");
        }
        self.lent = Some(vm.into());
        let s = self.slots.get_mut(vm).unwrap();
        s.used = false;
        let out = s.nfcc.attach(Instant::now());
        log(format!("{vm}: attached"));
        self.run(vm, out);
        Ok(())
    }

    fn detach(&mut self, vm: &str, reason: &str) {
        if self.lent.as_deref() != Some(vm) {
            return;
        }
        // first of all, whatever the guest or its controller are at
        self.chip = None;
        self.lent = None;
        if let Some(s) = self.slots.get_mut(vm) {
            let out = s.nfcc.detach(Instant::now());
            self.run(vm, out);
        }
        log(format!("{vm}: released ({reason}); the chip is off"));
    }

    fn state(&self, vm: &str) -> Report {
        match self.slots.get(vm).filter(|_| self.lent.as_deref() == Some(vm)) {
            None => Report::new(Progress::Refused, "not lent"),
            Some(s) if s.conn.is_none() => Report::new(Progress::Lent, ""),
            Some(s) if !s.nfcc.error.is_empty() && !s.nfcc.polls() => Report::new(Progress::Ready, s.nfcc.error.clone()),
            Some(s) if s.used => Report::new(Progress::Working, ""),
            Some(s) if s.nfcc.guest_state() == "off" => Report::new(Progress::Ready, "NFC is off in the VM"),
            Some(_) => Report::new(Progress::Ready, "the VM hasn't looked for tags yet"),
        }
    }

    fn status(&self, chip: &Result<u8, String>) -> Value {
        let holder = self.lent.as_ref().and_then(|v| self.slots.get(v)).map(|s| &s.nfcc);
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        json!({
            // the version as "2.0"
            "chip": chip.as_ref().ok().map(|v| format!("NCI {}.{}", v >> 4, v & 15)),
            "chip_error": chip.as_ref().err(),
            "maker": holder.and_then(|n| n.version.as_ref()).map(|v| hex(&v.1)),
            "power": self.chip.is_some(),
            "state": holder.map_or("off", |n| n.chip_state()),
            "error": holder.map(|n| &n.error).filter(|e| !e.is_empty()),
            "lent": self.lent,
            "vms": self.slots.iter().map(|(n, s)| (n.clone(), json!({"connected": s.conn.is_some(), "nfc": s.nfcc.guest_state(), "tags": s.nfcc.tags,
                "refused": s.nfcc.refused}))).collect::<serde_json::Map<_, _>>(),
        })
    }

    fn control(&mut self, msg: &str, chip: &Result<u8, String>) -> String {
        let w: Vec<&str> = msg.split_whitespace().collect();
        match w.as_slice() {
            ["attach", vm, ..] => self.attach(vm).map_or_else(|e| format!("error: {e}"), |()| "ok".into()),
            ["detach", vm, rest @ ..] => {
                self.detach(vm, rest.first().filter(|r| REASONS.contains(r)).copied().unwrap_or("user"));
                "ok".into()
            }
            ["state", vm] => self.state(vm).reply(),
            ["status", ..] => self.status(chip).to_string(),
            _ => "error: attach <vm> | detach <vm> [reason] | state <vm> | status".into(),
        }
    }

    /// Wait for one thing to happen, at most `max`, and do what it asks for. `ctl`: someone wrote to the control socket.
    fn turn(&mut self, ctl: RawFd, max: Duration) -> bool {
        let mut fds: Vec<(RawFd, u8, String)> = vec![(ctl, 0, String::new())];
        fds.extend(self.chip.as_ref().map(|c| (c.as_raw_fd(), 1, String::new())));
        for (n, s) in &self.slots {
            fds.push((s.listener.as_raw_fd(), 2, n.clone()));
            fds.extend(s.conn.as_ref().map(|c| (c.as_raw_fd(), 3, n.clone())));
        }
        let now = Instant::now();
        let mut wait = self.slots.values().filter_map(|s| s.nfcc.next()).min().map_or(max, |t| t.saturating_duration_since(now).min(max));
        let backlog = self.slots.values().any(|s| !s.out.is_empty());
        if backlog {
            wait = wait.min(Duration::from_millis(20));
        }
        // poll counts whole milliseconds; a deadline is over when it returns
        let ready = poll(&fds.iter().map(|f| f.0).collect::<Vec<_>>(), Some(wait + Duration::from_millis(1)));
        let mut asked = false;
        for (_, what, vm) in fds.iter().filter(|f| ready.contains(&f.0)) {
            match what {
                0 => asked = true,
                1 => self.on_chip(),
                2 => self.accept(vm),
                _ => self.on_guest(vm),
            }
        }
        if backlog {
            for vm in self.slots.keys().cloned().collect::<Vec<_>>() {
                self.flush(&vm);
            }
        }
        self.tick();
        asked
    }
}

/// VM directories whose manifest has a mship.nfc slot.
fn nfc_vms() -> BTreeSet<String> {
    std::fs::read_dir(VMS).into_iter().flatten().flatten()
        .filter(|e| {
            let m: Value = std::fs::read_to_string(e.path().join("vm.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            m["slots"].as_object().is_some_and(|s| s.values().any(|x| x["contract"] == CONTRACT))
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn serve() -> std::io::Result<()> {
    std::fs::create_dir_all(SOCKS)?;
    for_session(Path::new(SOCKS), 0o750);
    let open: Open = Box::new(open_chip);
    let mut chip = probe(&open);
    let mut s = Service::new(Path::new(SOCKS), open);
    s.scan(&nfc_vms());
    fresh(Path::new(CTL));
    let ctl = UnixDatagram::bind(CTL)?;
    for_session(Path::new(CTL), 0o660);
    let publish = |chip: &Result<u8, String>| {
        let h = Handle::new("nfc:0", CONTRACT, "NFC", "nfc-symbolic", Direction::Both, "nfc")
            .caps(json!({"technologies": ["nfc-a", "nfc-b", "nfc-f", "nfc-v"], "modes": ["reader"]}))
            .control(CTL, None);
        publish_handles("nfc", &[match chip {
            Ok(_) => h.present(true),
            Err(e) => h.absent(format!("this phone's NFC reader isn't there: {e}")),
        }]);
    };
    publish(&chip);
    let word = |chip: &Result<u8, String>| match chip {
        Ok(v) => format!("chip: NCI {}.{}", v >> 4, v & 15),
        Err(e) => format!("chip: {e}"),
    };
    log(format!("serving {} VM slots in {SOCKS}; {}", s.slots.len(), word(&chip)));
    let (mut scanned, mut probes) = (Instant::now(), 1);
    loop {
        if s.turn(ctl.as_raw_fd(), SCAN) {
            let mut m = [0u8; 512];
            if let Ok((n, peer)) = ctl.recv_from(&mut m) {
                let reply = s.control(&String::from_utf8_lossy(&m[..n]), &chip);
                if let Some(p) = peer.as_pathname() {
                    let _ = ctl.send_to(reply.as_bytes(), p);
                }
            }
        }
        if scanned.elapsed() >= SCAN {
            scanned = Instant::now();
            s.scan(&nfc_vms());
            // its driver may come later than this service
            if chip.is_err() && s.chip.is_none() && probes < PROBES && Path::new(DEV).exists() {
                probes += 1;
                chip = probe(&s.open);
                log(word(&chip));
                publish(&chip);
            }
        }
    }
}

fn main() -> std::process::ExitCode {
    if std::env::args().len() > 1 {
        eprintln!("usage: mship-nfc (control: {CTL})");
        return std::process::ExitCode::from(2);
    }
    if let Err(e) = serve() {
        eprintln!("mship-nfc: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::{Sim, State};
    use std::sync::{Arc, Mutex};

    /// The simulated chip behind a file like /dev/nci0's: whole packets, power by open and close.
    fn chip(sim: Arc<Mutex<Sim>>) -> Open {
        Box::new(move || {
            let mut fds = [0; 2];
            if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK, 0, fds.as_mut_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let (ours, its) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
            let sim = sim.clone();
            sim.lock().unwrap().power(true);
            std::thread::spawn(move || loop {
                poll(&[its.as_raw_fd()], Some(Duration::from_millis(5)));
                let mut s = sim.lock().unwrap();
                match read_chip(its.as_raw_fd()) {
                    Ok(Some(p)) => s.packet(&p),
                    Ok(None) => {}
                    Err(_) => return s.power(false),
                }
                while let Some(p) = s.out.pop_front() {
                    let _ = write_chip(its.as_raw_fd(), &p);
                }
            });
            Ok(ours)
        })
    }

    struct Rig {
        s: Service,
        sim: Arc<Mutex<Sim>>,
        ctl: UnixDatagram,
        dir: PathBuf,
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("mship-nfc-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let sim = Arc::new(Mutex::new(Sim::new(0x20)));
            let mut s = Service::new(&dir, chip(sim.clone()));
            s.scan(&["a".to_string(), "b".into()].into());
            Self { s, sim, ctl: UnixDatagram::unbound().unwrap(), dir }
        }

        fn guest(&self, vm: &str) -> UnixStream {
            let c = UnixStream::connect(self.dir.join(format!("{vm}.sock"))).unwrap();
            c.set_nonblocking(true).unwrap();
            c
        }

        /// What `g` gets until it is `n` bytes long, or for a while.
        fn read(&mut self, g: &mut UnixStream, n: usize) -> Vec<u8> {
            let (mut got, end) = (vec![], Instant::now() + Duration::from_secs(2));
            while got.len() < n && Instant::now() < end {
                self.s.turn(self.ctl.as_raw_fd(), Duration::from_millis(5));
                let mut b = [0; 512];
                if let Ok(n) = g.read(&mut b) {
                    got.extend(&b[..n]);
                }
            }
            got
        }

        fn until(&mut self, what: &str, ok: impl Fn(&Self) -> bool) {
            let end = Instant::now() + Duration::from_secs(2);
            while !ok(self) {
                assert!(Instant::now() < end, "never: {what}");
                self.s.turn(self.ctl.as_raw_fd(), Duration::from_millis(5));
            }
        }

        fn chip(&mut self, want: State) {
            self.until(&format!("chip {want:?}"), |r| r.sim.lock().unwrap().state == want);
        }

        fn works(&mut self, vm: &str) {
            self.until("working", |r| r.s.state(vm).state == Progress::Working);
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const START: &[u8] = &[0x20, 0, 1, 1, 0x20, 1, 2, 0, 0, 0x21, 3, 3, 1, 0, 1];

    #[test]
    fn a_vm_reads_a_tag_and_loses_the_handle() {
        let mut r = Rig::new("life");
        assert!(matches!(probe(&r.s.open), Ok(0x20)));
        r.chip(State::Off);
        let (mut a, mut b) = (r.guest("a"), r.guest("b"));
        for g in [&mut a, &mut b] {
            g.write_all(START).unwrap();
            assert_eq!(r.read(g, 4 + 8 + 23 + 4)[35..], [0x41, 3, 1, 0]);
        }
        assert_eq!((r.sim.lock().unwrap().state, r.s.state("a").state), (State::Off, Progress::Refused));
        assert!(r.s.attach("nobody").is_err());
        r.s.attach("a").unwrap();
        r.chip(State::Polling);
        r.works("a");
        r.sim.lock().unwrap().tag(1, 2);
        assert_eq!(r.read(&mut a, 23)[..4], [0x61, 5, 20, 1]);
        // taken for the other one: a's tag is gone, b polls
        r.s.attach("b").unwrap();
        assert_eq!(r.read(&mut a, 5), [0x61, 6, 2, 3, 2]);
        r.chip(State::Polling);
        r.works("b");
        assert_eq!(r.s.state("a").state, Progress::Refused);
        let st = r.s.status(&Ok(0x20));
        assert_eq!((&st["chip"], &st["state"], &st["lent"], &st["vms"]["a"]["tags"]), (&json!("NCI 2.0"), &json!("polling"), &json!("b"), &json!(1)));
        r.s.detach("b", "user");
        r.chip(State::Off);
    }

    #[test]
    fn a_restart_of_the_service_and_of_the_vm() {
        let mut r = Rig::new("restart");
        let mut a = r.guest("a");
        a.write_all(START).unwrap();
        r.read(&mut a, 39);
        assert!(r.s.state_file("a").exists());
        // the service comes back, the launcher connects again; the guest says nothing
        r.s = Service::new(&r.dir, chip(r.sim.clone()));
        r.s.scan(&["a".to_string()].into());
        r.s.attach("a").unwrap();
        assert_eq!(r.s.state("a").state, Progress::Lent);
        let a = r.guest("a");
        r.chip(State::Polling);
        // the VM ends: the chip is off, and the next one starts from nothing
        drop(a);
        r.chip(State::Off);
        assert!(!r.s.state_file("a").exists());
        let _a = r.guest("a");
        r.read(&mut _a.try_clone().unwrap(), 1);
        assert_eq!((r.s.slots["a"].nfcc.guest_state(), r.s.state("a").why.as_str()), ("off", "NFC is off in the VM"));
    }

    #[test]
    fn a_chip_that_is_gone() {
        let mut r = Rig::new("gone");
        r.sim.lock().unwrap().dead = true;
        assert_eq!(probe(&r.s.open), Err("the chip doesn't answer".into()));
        r.s.open = Box::new(|| Err(ErrorKind::NotFound.into()));
        assert!(probe(&r.s.open).unwrap_err().starts_with(DEV));
        let mut a = r.guest("a");
        a.write_all(START).unwrap();
        r.read(&mut a, 39);
        r.s.attach("a").unwrap();
        assert!(r.s.state("a").why.starts_with(DEV));
        // the guest goes on
        a.write_all(&[0x21, 6, 1, 0]).unwrap();
        assert_eq!(r.read(&mut a, 4), [0x41, 6, 1, 0]);
    }
}
