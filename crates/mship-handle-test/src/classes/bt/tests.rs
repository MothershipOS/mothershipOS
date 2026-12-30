//! The cases with the real guest code on a pseudo terminal, against a small bridge and controller with faults.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::sync::{Arc, Mutex};

use super::*;

#[path = "../../../../mship-testguest/src/classes/bt.rs"]
#[allow(dead_code)]
mod guest_side;

#[derive(Default, Clone, Copy, PartialEq, Debug)]
enum Fault {
    #[default]
    None,
    /// lent, but nothing is connected (the relay is gone)
    Dead,
    WrongAddress,
    NoEventOnRelease,
    NoEventOnAttach,
    ResetUnanswered,
    AnswersWhileEmpty,
    LosesOne,
    StaysOff,
}

#[derive(Default)]
struct Bridge {
    fault: Fault,
    attached: bool,
    pending_reset: bool,
    answers: u32,
}

const ADDR: [u8; 6] = [0x66, 0x55, 0x44, 0x33, 0x22, 0x11];

impl Bridge {
    fn answer(&mut self, op: u16) -> Vec<u8> {
        let mut p = vec![0u8];
        match op {
            READ_VERSION => p.extend([11, 1, 0, 11, 29, 0, 2, 0]),
            READ_ADDRESS => p.extend(if self.fault == Fault::WrongAddress { [1; 6] } else { ADDR }),
            READ_COMMANDS => p.extend([0xa5; 64]),
            _ => {}
        }
        [&[4, 0x0e, p.len() as u8 + 3, 1][..], &op.to_le_bytes(), &p].concat()
    }

    fn on_guest(&mut self, p: &[u8]) -> Vec<u8> {
        let op = u16::from_le_bytes([p[1], p[2]]);
        if !self.attached && self.fault != Fault::AnswersWhileEmpty {
            self.pending_reset = op == RESET;
            return vec![];
        }
        self.answers += 1;
        if self.fault == Fault::Dead || self.fault == Fault::LosesOne && self.answers == 20 {
            return vec![];
        }
        self.answer(op)
    }
}

/// One guest, one console: the tests take turns.
struct Rig {
    bridge: Arc<Mutex<Bridge>>,
    master: Mutex<File>,
    dev: String,
}

static RIG: Mutex<Option<Arc<Rig>>> = Mutex::new(None);
static ONE: Mutex<()> = Mutex::new(());

fn rig() -> Arc<Rig> {
    RIG.lock().unwrap().get_or_insert_with(|| {
        let (mut m, mut s) = (0, 0);
        let mut name = [0; 128];
        unsafe {
            assert_eq!(libc::openpty(&mut m, &mut s, name.as_mut_ptr(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(s, &mut t);
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(s, libc::TCSANOW, &t);
        }
        let dev = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
        let master = unsafe { File::from_raw_fd(m) };
        let r = Arc::new(Rig { bridge: Arc::default(), master: Mutex::new(master.try_clone().unwrap()), dev });
        let (mut rd, me) = (master, r.clone());
        std::thread::spawn(move || {
            let mut p = [0u8; 4];
            while rd.read_exact(&mut p).is_ok() {
                let a = me.bridge.lock().unwrap().on_guest(&p);
                let _ = me.master.lock().unwrap().write_all(&a);
            }
        });
        r
    }).clone()
}

struct Fake(Arc<Rig>);

impl Fake {
    fn event(&self, e: &[u8]) {
        let _ = self.0.master.lock().unwrap().write_all(e);
    }
}

impl Ctx for Fake {
    fn handles(&self, _: &str) -> Vec<Value> {
        vec![json!({"id": "bt:hci0", "caps": {"transport": "h4", "address": "11:22:33:44:55:66", "features": ["br-edr", "le"]}})]
    }

    fn guest(&mut self, command: &str, mut args: Value) -> Result<Value, String> {
        let cmd = command.strip_prefix("bt.").unwrap();
        if cmd == "open" {
            args["dev"] = json!(self.0.dev);
        }
        // the cases' patience is for real hardware
        if let Some(ms) = args["ms"].as_u64() {
            args["ms"] = json!(ms.min(300));
        }
        guest_side::run(cmd, &args)
    }

    fn attach(&mut self, _: &str) -> Result<(), String> {
        let e = {
            let mut b = self.0.bridge.lock().unwrap();
            b.attached = true;
            match (std::mem::take(&mut b.pending_reset), b.fault) {
                (_, Fault::Dead) | (true, Fault::ResetUnanswered) | (false, Fault::NoEventOnAttach) => vec![],
                (true, _) => b.answer(RESET),
                (false, _) => HW_ERROR.to_vec(),
            }
        };
        self.event(&e);
        Ok(())
    }

    fn detach(&mut self, _: &str) -> Result<(), String> {
        let was = std::mem::take(&mut self.0.bridge.lock().unwrap().attached);
        if was && self.0.bridge.lock().unwrap().fault != Fault::NoEventOnRelease {
            self.event(HW_ERROR);
        }
        Ok(())
    }

    fn kill_vm(&mut self) -> Result<(), String> {
        self.0.bridge.lock().unwrap().attached = false;
        Ok(())
    }
}

struct FakeHost(Arc<Rig>, usize);

impl Host for FakeHost {
    fn controller(&mut self, _: u16) -> Result<Controller, String> {
        let b = self.0.bridge.lock().unwrap();
        if b.attached {
            return Err("invalid index".into());
        }
        // off after the first loan
        let off = b.fault == Fault::StaysOff && b.answers > 0;
        Ok(Controller { address: "11:22:33:44:55:66".into(), version: 11, manufacturer: 29, powered: !off, br_edr: true, le: true })
    }
    fn connected(&mut self, _: u16) -> usize {
        self.1
    }
    fn raw(&mut self, _: u16, op: u16) -> Result<Vec<u8>, String> {
        Ok(self.0.bridge.lock().unwrap().answer(op))
    }
    fn bluez(&mut self) -> Option<(String, bool)> {
        Some(("11:22:33:44:55:66".into(), self.controller(0).ok()?.powered))
    }
}

type Run = fn(&mut dyn Ctx, &mut dyn Host, u16, &Controller) -> Step<String>;

fn outcome(f: Run, fault: Fault, connected: usize) -> Outcome {
    let _g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let r = rig();
    *r.bridge.lock().unwrap() = Bridge { fault, ..Default::default() };
    done(guarded(&mut Fake(r.clone()), &mut FakeHost(r, connected), f))
}

fn green(f: Run) {
    let o = outcome(f, Fault::None, 0);
    assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
}

fn red(f: Run, fault: Fault, says: &str) {
    match outcome(f, fault, 0) {
        Outcome::Fail { what, .. } => assert!(what.contains(says), "{what}"),
        o => panic!("{fault:?} should fail with {says:?}: {o:?}"),
    }
}

#[test]
fn identity_case() {
    green(identity);
    red(identity, Fault::Dead, "got no answer");
    red(identity, Fault::WrongAddress, "another address than the phone's");
    red(identity, Fault::StaysOff, "after the release");
    assert!(matches!(outcome(identity, Fault::None, 1), Outcome::Manual { .. }));
}

#[test]
fn stream_case() {
    green(stream);
    red(stream, Fault::LosesOne, "of 50");
}

#[test]
fn events_case() {
    green(events);
    red(events, Fault::NoEventOnRelease, "at the release");
    red(events, Fault::NoEventOnAttach, "at the attach");
    red(events, Fault::ResetUnanswered, "HCI_Reset");
    red(events, Fault::AnswersWhileEmpty, "nothing should answer");
}

#[test]
fn killed_case() {
    green(killed);
    red(killed, Fault::StaysOff, "after the release");
}

#[test]
fn host_cases() {
    let _g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let r = rig();
    *r.bridge.lock().unwrap() = Bridge::default();
    let mut c = Fake(r.clone());
    assert!(controller(&mut c, &mut FakeHost(r.clone(), 0)).is_ok());
    assert!(caps(&mut c, &mut FakeHost(r, 0)).is_ok());
}

#[test]
fn management_answers() {
    // Read Controller Information of a powered dual-mode controller
    let mut m = vec![1, 0, 0, 0, 0x1b, 1, 4, 0, 0];
    m.extend(ADDR);
    m.extend([11, 29, 0, 0xff, 0xfd, 1, 0, 0x81, 0x02, 0, 0]);
    let k = hci::controller_of(&hci::mgmt_answer(&m, 4).unwrap().unwrap()).unwrap();
    assert_eq!(k, Controller { address: "11:22:33:44:55:66".into(), version: 11, manufacturer: 29, powered: true, br_edr: true, le: false });
    assert_eq!(hci::mgmt_answer(&[2, 0, 0, 0, 3, 0, 4, 0, 0x11], 4), Some(Err(0x11))); // no such controller
    assert_eq!(hci::mgmt_answer(&m, 5), None);
    assert_eq!(hci::bluez_of("Controller 11:22:33:44:55:66 (public)\n\tName: x\n\tPowered: yes\n"), Some(("11:22:33:44:55:66".into(), true)));
    assert_eq!(hci::bluez_of("No default controller available\n"), None);
}

#[test]
#[ignore = "reads this machine's Bluetooth controller (changes nothing)"]
fn this_machine() {
    let k = hci::controller(0);
    let raw = hci::raw(0, READ_VERSION).map(|v| version(&v));
    println!("{k:?}, {} connected, BlueZ {:?}, raw {raw:?}", hci::connected(0), hci::bluez());
    let k = k.unwrap();
    assert!(!hci::no_address(&k.address));
    assert_eq!(raw, Ok(Some((k.version, k.manufacturer))));
}
