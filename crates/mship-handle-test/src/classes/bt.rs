//! mship.bt: docs/contracts/mship.bt-1.md
//!
//! The guest asks the controller who it is; the host knows the answer from its own stack and doesn't tell. No pairing,
//! no scan, no advertising: only Reset and commands that read. The tests need the Bluetooth connections of the phone
//! to be closed (lending the controller ends them).

use std::time::Duration;

use serde_json::{Value, json};

use super::net_shared::util::{Step, attach, done, fail, hex, unhex, until};
use crate::{Case, Ctx, Level, Outcome};

pub mod hci;

use hci::Controller;

const GROUP: &str = "bluetooth";
const BRIDGE: &str = "crates/mship-devices/src/bin/bt.rs; journalctl -u mship-bt-bridge";
const RELAY: &str = "the slot's relay (crates/mship-launch/src/slots.rs, `slot bt` in the VM's log); crates/mship-devices/src/bin/bt.rs";
const HOST_STACK: &str = "journalctl -u bluetooth, dmesg (the controller's driver and firmware)";

const RESET: u16 = 0x0c03;
const READ_VERSION: u16 = 0x1001;
const READ_COMMANDS: u16 = 0x1002;
const READ_ADDRESS: u16 = 0x1009;
/// Hardware Error event, code 0
const HW_ERROR: &[u8] = &[4, 0x10, 1, 0];

pub fn cases() -> Vec<Case> {
    vec![
        Case { name: "controller: there, with an address, answering the host", what: "The phone has no working Bluetooth", level: Level::Host, run: |c| done(controller(c, &mut Phone)) },
        Case { name: "caps: transport, features and address as the controller has them", what: "A VM is told the wrong things about the phone's Bluetooth", level: Level::Host, run: |c| done(caps(c, &mut Phone)) },
        Case { name: "bluetooth: the guest talks to the phone's controller", what: "Bluetooth stays off in the VM", level: Level::Data, run: |c| done(guarded(c, &mut Phone, identity)) },
        Case { name: "stream: 50 commands in a row, none lost", what: "Bluetooth in the VM drops out or restarts under load", level: Level::Data, run: |c| done(guarded(c, &mut Phone, stream)) },
        Case { name: "attach and release: the guest's stack is told", what: "Bluetooth in the VM hangs after it was lent or taken back", level: Level::Lifecycle, run: |c| done(guarded(c, &mut Phone, events)) },
        Case { name: "killed VM: the phone has its Bluetooth back", what: "After a VM crash the phone has no Bluetooth", level: Level::Lifecycle, run: |c| done(guarded(c, &mut Phone, killed)) },
    ]
}

/// The host's side of the controller; a fake in the tests.
pub trait Host {
    fn controller(&mut self, dev: u16) -> Result<Controller, String>;
    fn connected(&mut self, dev: u16) -> usize;
    fn raw(&mut self, dev: u16, opcode: u16) -> Result<Vec<u8>, String>;
    fn bluez(&mut self) -> Option<(String, bool)>;
}

struct Phone;

impl Host for Phone {
    fn controller(&mut self, dev: u16) -> Result<Controller, String> {
        hci::controller(dev)
    }
    fn connected(&mut self, dev: u16) -> usize {
        hci::connected(dev)
    }
    fn raw(&mut self, dev: u16, opcode: u16) -> Result<Vec<u8>, String> {
        hci::raw(dev, opcode)
    }
    fn bluez(&mut self) -> Option<(String, bool)> {
        hci::bluez()
    }
}

/// The handle and its hciN.
fn here(c: &dyn Ctx) -> Step<(Value, u16)> {
    c.handles("bt").into_iter()
        .filter(|h| h["present"].as_bool().unwrap_or(true))
        .find_map(|h| Some((h.clone(), h["id"].as_str()?.strip_prefix("bt:hci")?.parse().ok()?)))
        .ok_or(Outcome::NotHere { why: "no handle bt:hci<n> is published (mship-bt-bridge)".into() })
}

fn read(h: &mut dyn Host, dev: u16) -> Step<Controller> {
    let c = h.controller(dev).map_err(|e| fail(format!("the handle is published, but the phone's Bluetooth has no controller hci{dev}: {e}"), HOST_STACK))?;
    if hci::no_address(&c.address) {
        return Err(fail(format!("hci{dev} has no address of its own"), HOST_STACK));
    }
    Ok(c)
}

fn controller(c: &mut dyn Ctx, h: &mut dyn Host) -> Step<String> {
    let (_, dev) = here(c)?;
    let k = read(h, dev)?;
    if !k.powered {
        return Err(Outcome::Manual { todo: "Bluetooth is off on the phone: turn it on and run this again.".into() });
    }
    let v = h.raw(dev, READ_VERSION).map_err(|e| fail(format!("hci{dev} is powered but doesn't answer Read Local Version: {e}"), HOST_STACK))?;
    let v = version(&v).ok_or_else(|| fail(format!("hci{dev} refuses Read Local Version: {}", hex(&v)), HOST_STACK))?;
    Ok(format!("hci{dev}: an address of its own, HCI version {}, manufacturer {}, answers", v.0, v.1))
}

fn caps(c: &mut dyn Ctx, h: &mut dyn Host) -> Step<String> {
    let (handle, dev) = here(c)?;
    let k = read(h, dev)?;
    let features: Vec<&str> = [("br-edr", k.br_edr), ("le", k.le)].iter().filter(|f| f.1).map(|f| f.0).collect();
    let caps = &handle["caps"];
    let mut wrong = vec![];
    if caps["transport"] != "h4" {
        wrong.push(format!("transport: \"h4\" expected, {} given", caps["transport"]));
    }
    if !caps["address"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(&k.address)) {
        wrong.push(format!("address: the controller's expected, {} given", if caps["address"].is_null() { "none" } else { "another" }));
    }
    let mut given: Vec<&str> = caps["features"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).collect();
    given.sort();
    if given != features {
        wrong.push(format!("features: {features:?} expected, {} given", caps["features"]));
    }
    if wrong.is_empty() { Ok(format!("transport h4, features {}, the controller's address", caps["features"])) } else { Err(fail(wrong.join("; "), "the handle's caps in bt.rs (serve)")) }
}

// ---------------------------------------------------------------- the guest's side

fn guest(c: &mut dyn Ctx, command: &str, args: Value) -> Step<Value> {
    c.guest(&format!("bt.{command}"), args).map_err(|e| fail(format!("in the guest, {command}: {e}"), RELAY))
}

fn command(op: u16) -> String {
    hex(&[1, op as u8, (op >> 8) as u8, 0])
}

/// The Command Complete the guest gets for a command without parameters: None when nothing comes in `ms`.
fn ask(c: &mut dyn Ctx, op: u16, ms: u64) -> Step<Option<Vec<u8>>> {
    let r = guest(c, "ask", json!({"packet": command(op), "ms": ms, "match": [[0, "040e"], [4, hex(&op.to_le_bytes())]]}))?;
    Ok(r["found"].as_str().map(unhex))
}

/// Status 0, or the case fails.
fn answer(c: &mut dyn Ctx, op: u16) -> Step<Vec<u8>> {
    // the first command after an attach waits for the controller's firmware
    let a = ask(c, op, 5000)?.ok_or_else(|| fail(format!("the guest's HCI command {op:#06x} got no answer in 5 s"), RELAY))?;
    if a.get(6) == Some(&0) { Ok(a) } else { Err(fail(format!("the controller refused {op:#06x}: {}", hex(&a)), HOST_STACK)) }
}

/// (HCI version, manufacturer) of a Read Local Version answer.
fn version(a: &[u8]) -> Option<(u8, u16)> {
    (a.get(6) == Some(&0)).then_some(())?;
    Some((*a.get(7)?, u16::from_le_bytes([*a.get(11)?, *a.get(12)?])))
}

/// The case, on a phone whose Bluetooth nobody uses; afterwards the controller must be the host's again, as it was.
fn guarded(c: &mut dyn Ctx, h: &mut dyn Host, case: fn(&mut dyn Ctx, &mut dyn Host, u16, &Controller) -> Step<String>) -> Step<String> {
    let (_, dev) = here(c)?;
    // by the harness's own attachment (a lifecycle proof) the host can't see it now
    let lent = c.holder(GROUP).is_ok_and(|o| o != "host");
    if lent {
        return case(c, h, dev, &Controller::default());
    }
    let before = read(h, dev)?;
    if h.connected(dev) > 0 {
        return Err(Outcome::Manual { todo: "A device is connected to the phone over Bluetooth, and the test would cut it off: disconnect it and run this again.".into() });
    }
    let r = guest(c, "open", json!({})).and_then(|_| case(c, h, dev, &before));
    let _ = c.detach(GROUP);
    let back = host_default(h, dev, &before);
    match (r, back) {
        (Ok(e), Ok(b)) => Ok(format!("{e}; {b}")),
        (Ok(_), Err(b)) => Err(b),
        (Err(e), _) => Err(e),
    }
}

/// After the release: the same controller, in the same power state, for the kernel and for BlueZ, and it answers.
fn host_default(h: &mut dyn Host, dev: u16, before: &Controller) -> Step<String> {
    let mut now = Err("not asked".to_string());
    let mut bluez = None;
    let ok = until(Duration::from_secs(10), || {
        now = h.controller(dev);
        now.as_ref().is_ok_and(|n| n.address == before.address && n.powered == before.powered) && {
            bluez = h.bluez();
            bluez.as_ref().is_some_and(|(a, p)| *a == before.address && *p == before.powered)
        }
    });
    if !ok {
        return Err(fail(format!("10 s after the release the phone's Bluetooth should be as before (powered: {}); kernel: {now:?}, BlueZ: {:?}", before.powered,
                                bluez.map(|(a, p)| (if a == before.address { "the same address" } else { "another address" }, p))),
                        "bt.rs release; journalctl -u bluetooth"));
    }
    if !before.powered {
        return Ok("back with BlueZ, off as before".into());
    }
    h.raw(dev, READ_VERSION).map_err(|e| fail(format!("back with BlueZ and powered, but the controller doesn't answer the host: {e}"), HOST_STACK))?;
    Ok("back with BlueZ, powered and answering".into())
}

// ---------------------------------------------------------------- cases

fn identity(c: &mut dyn Ctx, h: &mut dyn Host, dev: u16, before: &Controller) -> Step<String> {
    // the largest answer there is, from the host's side first
    let commands = if before.powered { h.raw(dev, READ_COMMANDS).ok() } else { None };
    guest(c, "open", json!({}))?;
    attach(c, GROUP, BRIDGE)?;
    answer(c, RESET)?;
    let v = answer(c, READ_VERSION)?;
    let a = answer(c, READ_ADDRESS)?;
    let l = answer(c, READ_COMMANDS)?;
    let (ver, man) = version(&v).unwrap_or_default();
    let addr = a.get(7..13).map(hci::address).unwrap_or_default();
    if before.address.is_empty() {
        // lent by the harness beforehand: nothing of the host's to compare with
        if hci::no_address(&addr) {
            return Err(fail("the guest reads no address", HOST_STACK));
        }
        return Ok(format!("the controller answers the guest: an address, HCI version {ver}, manufacturer {man}"));
    }
    if addr != before.address {
        return Err(fail("the guest reads another address than the phone's", "the driver's set_bdaddr when the user channel opens; the port's address service"));
    }
    // the kernel knows the version once the controller has been powered
    if before.version != 0 && (ver, man) != (before.version, before.manufacturer) {
        return Err(fail(format!("HCI version {} and manufacturer {} expected, the guest reads {ver} and {man}", before.version, before.manufacturer), RELAY));
    }
    if commands.as_ref().is_some_and(|k| *k != l) {
        return Err(fail(format!("Read Local Supported Commands: the host got {}, the guest {}", hex(&commands.unwrap()), hex(&l)), RELAY));
    }
    Ok(format!("the guest reads the phone's address, HCI version {ver}, manufacturer {man} and the {}-byte command list, as the host does", l.len()))
}

fn stream(c: &mut dyn Ctx, _: &mut dyn Host, _: u16, _: &Controller) -> Step<String> {
    guest(c, "open", json!({}))?;
    attach(c, GROUP, BRIDGE)?;
    answer(c, RESET)?;
    let first = answer(c, READ_COMMANDS)?;
    for i in 1..50 {
        let r = guest(c, "ask", json!({"packet": command(READ_COMMANDS), "ms": 2000, "match": [[0, "040e"], [4, "0210"]]}))?;
        let extra = r["others"].as_array().is_some_and(|o| !o.is_empty());
        if r["found"] != hex(&first) || extra {
            return Err(fail(format!("answer {} of 50 should be {} and nothing else; got {r}", i + 1, hex(&first)), RELAY));
        }
    }
    Ok(format!("50 answers of {} bytes, all whole and alike", first.len()))
}

/// The event that tells the guest's stack to start over.
fn told(c: &mut dyn Ctx, when: &str) -> Step<()> {
    let r = guest(c, "wait", json!({"ms": 5000, "match": [[0, hex(HW_ERROR)]]}))?;
    if r["found"].is_null() {
        return Err(fail(format!("{when}, the guest should get a Hardware Error event (04100100); it got {}", r["others"]), BRIDGE));
    }
    Ok(())
}

fn silent(c: &mut dyn Ctx, op: u16, when: &str) -> Step<()> {
    match ask(c, op, 700)? {
        None => Ok(()),
        Some(a) => Err(fail(format!("{when}, nothing should answer the guest; it got {}", hex(&a)), BRIDGE)),
    }
}

fn events(c: &mut dyn Ctx, _: &mut dyn Host, _: u16, _: &Controller) -> Step<String> {
    let take = |c: &mut dyn Ctx| c.detach(GROUP).map_err(|e| fail(format!("taking Bluetooth back: {e}"), BRIDGE));
    // a HAL that waits for its first Reset
    silent(c, RESET, "with the slot empty")?;
    attach(c, GROUP, BRIDGE)?;
    let r = guest(c, "wait", json!({"ms": 5000, "match": [[0, "040e"], [4, "030c00"]]}))?;
    if r["found"].is_null() {
        return Err(fail(format!("a guest whose last command was HCI_Reset should have it answered at the attach; it got {}", r["others"]), BRIDGE));
    }
    answer(c, READ_VERSION)?;
    guest(c, "clear", json!({}))?;
    take(c)?;
    told(c, "at the release")?;
    // a stack that was already running
    silent(c, READ_VERSION, "after the release")?;
    attach(c, GROUP, BRIDGE)?;
    told(c, "at the attach")?;
    answer(c, READ_VERSION)?;
    guest(c, "clear", json!({}))?;
    take(c)?;
    told(c, "at the second release")?;
    silent(c, READ_VERSION, "after the second release")?;
    Ok("empty: silence; attach: the waiting Reset answered, or a Hardware Error event; release: a Hardware Error event, then silence; twice".into())
}

fn killed(c: &mut dyn Ctx, h: &mut dyn Host, dev: u16, before: &Controller) -> Step<String> {
    attach(c, GROUP, BRIDGE)?;
    answer(c, RESET)?;
    c.kill_vm().map_err(|e| fail(format!("killing the VM: {e}"), "the harness"))?;
    // before anything of the test takes it back
    let r = host_default(h, dev, before);
    let _ = c.start_vm();
    r.map(|e| format!("VM killed: {e}"))
}

#[cfg(test)]
mod tests;
