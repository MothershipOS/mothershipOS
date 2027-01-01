//! mship.vibrator: docs/contracts/mship.vibrator-1.md
//!
//! No case makes the phone vibrate: the tests run at night too. What the bridge does with orders is measured on a stand-in
//! motor; the phone's own is felt by hand (Manual).

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mship_core::vibrator::{CODE, EV_SND, MAX_MS, NAME, Order};
use serde_json::{Value, json};

use super::touch::evdev::{EV_FF, Virtual, ioc};
use super::touch::rig::fail;
use crate::{Case, Ctx, Level, Outcome};

const MOTOR: &str = "crates/mship-inputd/src/motor.rs";

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("motor", "nothing vibrates in any VM", Host, motor),
        c("bridge", "vibration is missing, too long, or goes on after the VM is gone", Host, bridge),
        c("felt", "nothing vibrates in any VM", Host, felt),
        c("device", "VMs think that the phone can't vibrate", Data, device),
    ]
}

/// Why there is nothing to test, else the handle.
fn handle(ctx: &mut dyn Ctx) -> Result<Value, Outcome> {
    let Some(h) = ctx.handles("vibrator").into_iter().next() else { return Err(ctx.unpublished("vibrator")) };
    if h["present"] == true {
        return Ok(h);
    }
    let why = h["why"].as_str().unwrap_or("not offered").to_string();
    // device.json says there is one: its driver is missing
    Err(if ctx.ported("vibrator:0") { fail(format!("the port says this phone has a motor, but: {why}"), "the motor's driver and its device tree node; mship_core::device::vibrator") } else { Outcome::NotHere { why } })
}

fn motor(ctx: &mut dyn Ctx) -> Outcome {
    let h = match handle(ctx) {
        Ok(h) => h,
        Err(o) => return o,
    };
    let (Some(ms), Some(true)) = (h["caps"]["max_ms"].as_u64(), h["caps"]["amplitude"].as_bool()) else {
        return fail(format!("vibrator:0 has caps {}, expected max_ms and amplitude", h["caps"]), "crates/mothershipd/src/handles.rs vibrator()");
    };
    match mship_core::device::vibrator() {
        Some(m) => Outcome::Pass { evidence: format!("vibrator:0 is offered, at most {ms} ms; the motor is {}", m.name) },
        None => fail("vibrator:0 is offered, but no input device has FF_RUMBLE alone", "the motor's driver went away: dmesg"),
    }
}

fn felt(ctx: &mut dyn Ctx) -> Outcome {
    match handle(ctx) {
        Ok(_) => Outcome::Manual { todo: "By day: `fftest <the motor's event node>`, effect 4 or 5 (rumble) is felt and ends. In PixelOS: Settings, Sound and vibration, Vibration and haptics; typing clicks. Stop the VM during a long vibration: it ends at once.".into() },
        Err(o) => o,
    }
}

fn device(ctx: &mut dyn Ctx) -> Outcome {
    if let Err(o) = handle(ctx) {
        return o;
    }
    // it writes a stop, which the motor's owner takes without moving anything
    match ctx.guest("vibrator.device", json!({})) {
        Err(e) => fail(e, "crates/mship-launch/src/main.rs input_args(); the guest's virtio_input"),
        Ok(g) if g["name"] != NAME => fail(format!("the guest's device is {}, expected {NAME:?}", g["name"]), "crates/mship-core/src/vibrator.rs config()"),
        Ok(g) if g["rumble"] != true => fail("the guest takes orders, but its Linux programs find no force feedback (FF_RUMBLE)", "ubuntu_26.04_desktop_VM/linux/patches/0003, CONFIG_INPUT_FF_MEMLESS"),
        Ok(_) => Outcome::Pass { evidence: format!("the guest has {NAME}, writes orders to it, and offers its programs FF_RUMBLE (a stop only: nothing vibrated)") },
    }
}

// ---------------------------------------------------------------- the bridge on a stand-in motor

#[derive(Debug, Clone, Copy, PartialEq)]
enum Seen {
    /// an effect was loaded: its length, its strength
    Loaded(u16, u16),
    Play,
    Stop,
}

/// struct uinput_ff_upload: request, answer, struct ff_effect, the one before
const UPLOAD: usize = 8 + 48 + 48;
/// struct uinput_ff_erase
const ERASE: usize = 12;

/// Answers for the stand-in's driver, as long as the device is there.
fn serve(f: &std::fs::File, seen: &Mutex<Vec<Seen>>, gone: &std::sync::atomic::AtomicBool) {
    let fd = f.as_raw_fd();
    let mut f = f;
    let mut b = [0u8; 24];
    while !gone.load(std::sync::atomic::Ordering::Relaxed) {
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        unsafe { libc::poll(&mut p, 1, 100) };
        if !matches!(f.read(&mut b), Ok(24)) {
            continue;
        }
        let (t, c, v) = (u16::from_ne_bytes([b[16], b[17]]), u16::from_ne_bytes([b[18], b[19]]), [b[20], b[21], b[22], b[23]]);
        match (t, c) {
            (0x0101, 1) => {
                let mut u = [0u8; UPLOAD];
                u[..4].copy_from_slice(&v);
                unsafe { libc::ioctl(fd, ioc(3, b'U', 200, UPLOAD) as _, u.as_mut_ptr()) };
                let n = |i: usize| u16::from_ne_bytes([u[8 + i], u[9 + i]]);
                seen.lock().unwrap().push(Seen::Loaded(n(10), n(16)));
                u[4..8].fill(0);
                unsafe { libc::ioctl(fd, ioc(1, b'U', 201, UPLOAD) as _, u.as_mut_ptr()) };
            }
            (0x0101, 2) => {
                let mut e = [0u8; ERASE];
                e[..4].copy_from_slice(&v);
                unsafe { libc::ioctl(fd, ioc(3, b'U', 202, ERASE) as _, e.as_mut_ptr()) };
                e[4..8].fill(0);
                unsafe { libc::ioctl(fd, ioc(1, b'U', 203, ERASE) as _, e.as_mut_ptr()) };
            }
            (EV_FF, _) if c < 0x60 => seen.lock().unwrap().push(if i32::from_ne_bytes(v) > 0 { Seen::Play } else { Seen::Stop }),
            _ => {}
        }
    }
}

struct Rig {
    dir: PathBuf,
    child: Option<Child>,
    seen: Arc<Mutex<Vec<Seen>>>,
    gone: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // the bridge first: its last erase still wants an answer
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.gone.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn new() -> Result<Self, String> {
        let me = std::process::id();
        let bin = std::env::var("MSHIP_INPUTD").unwrap_or_else(|_| "/usr/local/bin/mship-inputd".into());
        let motor = Virtual::motor(&format!("mship-test-motor-{me}"))?;
        // the bridge wants a touchscreen and keys too
        let touch = Virtual::new(&format!("mship-test-touch-{me}"), &[], &[(0x2f, 1), (0x35, 9), (0x36, 9)], true)?;
        let keys = Virtual::new(&format!("mship-test-keys-{me}"), &[115], &[], false)?;
        let power = Virtual::new(&format!("mship-test-power-{me}"), &[143], &[], false)?;
        let nodes = [touch.node.clone(), keys.node.clone(), power.node.clone(), motor.node.clone()];
        let dir = PathBuf::from(format!("/run/mship-handle-test-vib-{me}"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let (seen, gone) = (Arc::new(Mutex::new(vec![])), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let (s, g) = (seen.clone(), gone.clone());
        let thread = std::thread::spawn(move || {
            let _others = (touch, keys, power);
            serve(motor.file(), &s, &g);
        });
        let mut r = Self { dir, child: None, seen, gone, thread: Some(thread) };
        r.child = Some(Command::new(&bin).arg(&r.dir).args(&nodes).stdout(Stdio::null()).spawn().map_err(|e| format!("{bin}: {e}"))?);
        Ok(r)
    }

    /// A VM's crosvm connects.
    fn connect(&self) -> Result<UnixStream, String> {
        let t = Instant::now();
        loop {
            match UnixStream::connect(self.dir.join("vibrator.sock")) {
                Ok(s) => return Ok(s),
                Err(e) if t.elapsed() > Duration::from_secs(3) => return Err(format!("mship-inputd's vibrator.sock: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// What reached the motor since the last call, once it is as many as expected (or 1 s has passed).
    fn expect(&self, what: &str, want: &[Seen]) -> Result<Duration, String> {
        let t = Instant::now();
        while self.seen.lock().unwrap().len() < want.len() && t.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let took = t.elapsed();
        std::thread::sleep(Duration::from_millis(50)); // anything more would be wrong
        let got = std::mem::take(&mut *self.seen.lock().unwrap());
        if got == want { Ok(took) } else { Err(format!("{what}: the motor got {got:?}, expected {want:?}")) }
    }
}

/// An order as crosvm writes it: virtio_input_event.
fn send(vm: &mut UnixStream, o: Order) -> Result<(), String> {
    let ev = [EV_SND.to_le_bytes().as_slice(), &CODE.to_le_bytes(), &o.value().to_le_bytes(), &[0; 8]].concat();
    vm.write_all(&ev).map_err(|e| format!("vibrator.sock: {e}"))
}

fn bridge(_: &mut dyn Ctx) -> Outcome {
    let r = (|| {
        let rig = Rig::new()?;
        let mut vm = rig.connect()?;
        std::thread::sleep(Duration::from_millis(200));
        rig.seen.lock().unwrap().clear();
        send(&mut vm, Order { ms: 30, strength: 0x8000 })?;
        let took = rig.expect("30 ms at half strength", &[Seen::Loaded(30, 0x8000), Seen::Play])?;
        if took > Duration::from_millis(20) {
            return Err(format!("the motor got the order after {} ms: a key's click needs less than 20", took.as_millis()));
        }
        send(&mut vm, Order { ms: 60_000, strength: 0xffff })?;
        rig.expect("60 s", &[Seen::Loaded(MAX_MS, 0xffff), Seen::Play])?;
        send(&mut vm, Order::STOP)?;
        rig.expect("a stop", &[Seen::Stop])?;
        let again = |vm: &mut UnixStream| {
            send(vm, Order { ms: 9000, strength: 1000 })?;
            rig.expect("9 s", &[Seen::Loaded(9000, 1000), Seen::Play])
        };
        again(&mut vm)?;
        let ctl = UnixDatagram::unbound().and_then(|c| c.send_to(b"asleep", rig.dir.join("input.ctl")));
        ctl.map_err(|e| format!("input.ctl: {e}"))?;
        rig.expect("the VM falls asleep", &[Seen::Stop])?;
        again(&mut vm)?;
        drop(vm);
        rig.expect("the VM dies", &[Seen::Stop])?;
        let mut vm = rig.connect()?;
        std::thread::sleep(Duration::from_millis(200));
        rig.seen.lock().unwrap().clear();
        again(&mut vm)?;
        Ok(format!("an order reached a stand-in motor after {:.1} ms; 60 s were cut to {} s; it stopped on order, as the VM fell asleep and as it died; the next VM's orders came through", took.as_secs_f64() * 1000.0, MAX_MS / 1000))
    })();
    match r {
        Ok(evidence) => Outcome::Pass { evidence },
        Err(e) => fail(e, MOTOR),
    }
}
