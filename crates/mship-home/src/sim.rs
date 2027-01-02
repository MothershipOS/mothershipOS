//! A mothershipd that only pretends: for the PC, pictures and tests. It speaks the same types as JSON, and it is exact:
//! only the time given to [`Daemon::poll`] counts (no clock, no threads, no chance), so a run can be repeated.
//!
//! Here: the VMs and the time. What the other pages ask about is in `sim/`.
//!
//! Scenes ([`Sim::new`]) are so many VMs (`0`, `1`, `3`, `8`), `long` names, `states` (every state at once), and hard cases:
//!
//! - `down`: mothershipd isn't running
//! - `offline`: no Wi-Fi network in the air, the store can't be reached
//! - `bare`: a phone whose device.json says it has no modem, NFC, Bluetooth, battery, ... ([`hardware`])
//! - `slow`: every request waits 3 s before anything happens
//! - `errors`: every change is refused
//! - `many`: 60 networks, 30 Bluetooth devices, 40 VMs in the store

mod bt;
mod check;
mod errors;
mod hardware;
mod phone;
mod region;
mod sample;
mod store;
#[cfg(test)]
mod tests;
mod wifi;

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::BorrowedFd;
use std::sync::Arc;

use mship_core::api::*;
use mship_core::vmconf::check_name;
use serde::Serialize;
use serde_json::{Value, json};

use crate::daemon::{Daemon, Incoming, Ticket};
use crate::gauge::Gauges;

const SLOW_S: f64 = 3.0;
const START_S: f64 = 4.0;
/// ... until its first picture
const BOOT_S: f64 = 1.0;
const STOP_S: f64 = 3.0;
/// how long a VM "has the display" before the simulation takes it back, so that a PC window isn't stuck
const SHOWN_S: f64 = 3.0;
const REPAIR_S: f64 = 3.0;
const REMOVE_S: f64 = 2.0;
const LAB_WHY: &str = "Lab can't start: its disk is not what its package made it";
/// Something that happens by itself, at a time given to [`Sim::at`].
#[derive(Debug, Clone, PartialEq)]
pub enum Script {
    /// the power key is held
    PowerMenu,
    /// a running VM (its folder) ends without being asked
    Stops(String),
    /// the charger is plugged in or pulled
    Charger(bool),
}

#[derive(Debug, Clone)]
enum Do {
    Script(Script),
    /// a start is over
    Started(String, Ticket),
    Stopped(String),
    /// its first picture
    Up(String),
    ScreenBack(String),
    Repaired(String, Ticket),
    Removed(String, Ticket),
    Installed(String),
    /// a request that had to wait (scene `slow`)
    Handle(Ticket, Op),
    Wifi(wifi::Later),
    Bt(bt::Later),
    /// the screen comes on again
    ScreenOn,
    /// a group lent a moment ago has got as far as it gets
    Settled,
    Checked(Ticket),
}

#[derive(Debug, Clone)]
struct Vm {
    id: String,
    /// the user's; None: the package's
    name: Option<String>,
    package: String,
    running: bool,
    asleep: bool,
    /// it hasn't drawn yet
    boots: bool,
    /// it is to be shown when it does
    wanted: bool,
    busy: Option<&'static str>,
    last_stop: Option<&'static str>,
    memory_mb: Option<u64>,
    trouble: Option<&'static str>,
    update: bool,
    /// its vm.json can be read
    intact: bool,
}

impl Vm {
    fn new(id: &str, name: &str) -> Vm {
        Vm {
            id: id.into(),
            name: None,
            package: name.into(),
            running: false,
            asleep: false,
            boots: false,
            wanted: false,
            busy: None,
            last_stop: None,
            memory_mb: Some(4096),
            trouble: None,
            update: false,
            intact: true,
        }
    }

    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.package)
    }

    fn running(mut self) -> Vm {
        self.running = true;
        self
    }

    fn asleep(mut self) -> Vm {
        (self.running, self.asleep) = (true, true);
        self
    }

    fn busy(mut self, what: &'static str) -> Vm {
        self.busy = Some(what);
        self
    }
}

pub struct Sim {
    down: bool,
    slow: bool,
    errors: bool,
    /// topic `cpu` is read only for who asks
    subscribed: BTreeSet<Topic>,
    wifi: wifi::Wifi,
    bt: bt::Bt,
    phone: phone::Phone,
    now: f64,
    connected: bool,
    seen: bool,
    next: Ticket,
    asked: Vec<(Ticket, Op)>,
    /// (when, what), in order of time
    later: Vec<(f64, Do)>,
    out: Vec<Incoming>,
    sent: BTreeMap<Topic, Value>,

    vms: Vec<Vm>,
    hardware: hardware::Hardware,
    store: store::Store,
    menus: u64,
    region: region::Region,
    measured: Option<sample::Measured>,
    /// a mothershipd from before the topic `meter`
    old: bool,
}

impl Sim {
    /// `scene`: see the module; anything unknown is "3".
    pub fn new(scene: &str) -> Sim {
        let pixel = || Vm::new("pixelos", "PixelOS");
        let ubuntu = || Vm::new("ubuntu", "Ubuntu");
        let sailfish = || Vm::new("sailfish", "Sailfish OS");
        let vms = match scene {
            "0" | "down" => vec![],
            "1" => vec![pixel().running()],
            "8" => vec![
                pixel().running(),
                ubuntu().asleep(),
                sailfish(),
                Vm::new("debian", "Debian").running(),
                Vm::new("ubuntu-touch", "Ubuntu Touch"),
                Vm::new("work", "Work"),
                Vm::new("kids", "Kids"),
                Vm::new("lab", "Lab"),
            ],
            "long" => vec![
                Vm::new("long", "PixelOS for the long rides to the office and back home").running(),
                Vm::new("accents", "Ünïcödé Ñandú Crème Brûlée").asleep(),
                Vm::new("one", "A"),
                Vm::new("full", &"Mothership ".repeat(6)[..64]),
            ],
            "states" => {
                let mut v = vec![
                    pixel().running(),
                    ubuntu().asleep(),
                    sailfish(),
                    Vm::new("debian", "Debian").busy("starting"),
                    Vm::new("ubuntu-touch", "Ubuntu Touch").running().busy("stopping"),
                    Vm::new("work", "Work"),
                    Vm::new("kids", "Kids").busy("repairing"),
                ];
                v[0].trouble = Some("its sound stopped: nothing in the VM answers");
                v[2].update = true;
                v[5].last_stop = Some("failed");
                v
            }
            // one runs without a vm.json that can be read
            "broken" => {
                let mut v = vec![pixel().running(), sailfish(), Vm::new("work", "Work").running()];
                v[2].intact = false;
                v
            }
            // two that didn't shut down when they were told to
            "cut" => {
                let mut v = vec![pixel().running(), sailfish(), Vm::new("work", "Work")];
                (v[1].last_stop, v[2].last_stop) = (Some("unplugged"), Some("killed"));
                v
            }
            _ => vec![pixel().running(), ubuntu().asleep(), sailfish()],
        };
        let mut sim = Sim {
            down: scene == "down",
            slow: scene == "slow",
            errors: scene == "errors",
            subscribed: BTreeSet::new(),
            wifi: wifi::Wifi::new(scene == "offline", scene == "many"),
            bt: bt::Bt::new(scene == "bare", scene == "many"),
            phone: phone::Phone::new(scene == "bare", scene == "states"),
            now: 0.0,
            connected: false,
            seen: true,
            next: 0,
            asked: vec![],
            later: vec![],
            out: vec![],
            sent: BTreeMap::new(),
            vms,
            hardware: hardware::Hardware::new(scene == "bare"),
            store: store::Store::new(scene == "offline", scene == "many"),
            menus: 0,
            region: region::Region::new(),
            measured: None,
            old: scene == "old",
        };
        sim.lend_at_start();
        sim
    }

    /// Start with this battery.
    pub fn battery(mut self, percent: u32, charging: bool) -> Sim {
        self.phone.set_battery(0.0, percent, charging);
        self
    }

    /// Let `what` happen when the program's clock reaches `t`.
    pub fn at(&mut self, t: f64, what: Script) {
        self.plan(t, Do::Script(what));
    }

    fn plan(&mut self, t: f64, what: Do) {
        let i = self.later.partition_point(|(at, _)| *at <= t);
        self.later.insert(i, (t, what));
    }

    fn vm(&mut self, id: &str) -> Result<&mut Vm, String> {
        self.vms.iter_mut().find(|v| v.id == id).ok_or_else(|| "not a VM directory".into())
    }

    /// A stopped VM that nothing is being done to.
    fn stopped(&mut self, id: &str) -> Result<&mut Vm, String> {
        let installing = self.store.installing(id);
        let v = self.vm(id)?;
        match v.busy {
            _ if installing && !v.running => Err(format!("{id} is being installed")),
            Some(b) => Err(format!("{id} is {b}")),
            None if v.running => Err(format!("{id} is running: stop it first")),
            None => Ok(v),
        }
    }

    fn live(&mut self, id: &str) -> Result<&mut Vm, String> {
        let v = self.vm(id)?;
        if v.running { Ok(v) } else { Err(format!("{id} is not running")) }
    }

    /// Before the phone goes off: every running VM is shut down.
    fn stop_all(&mut self) {
        let running: Vec<String> = self.vms.iter().filter(|v| v.running && v.busy.is_none()).map(|v| v.id.clone()).collect();
        for id in running {
            if let Ok(v) = self.vm(&id) {
                v.busy = Some("stopping");
            }
            self.plan(self.now + STOP_S, Do::Stopped(id));
        }
    }

    fn answer(&mut self, t: Ticket, r: Result<Value, String>) {
        self.out.push(Incoming::Answer(t, r));
    }

    fn happens(&mut self, t: f64, what: Do) {
        match what {
            Do::Started(id, ticket) => {
                let Ok(v) = self.vm(&id) else { return };
                v.busy = None;
                if id == "lab" {
                    self.answer(ticket, Err(LAB_WHY.into()));
                } else {
                    (v.running, v.boots) = (true, true);
                    self.lend_running(&id);
                    self.plan(t + BOOT_S, Do::Up(id));
                }
            }
            Do::Stopped(id) => {
                if let Ok(v) = self.vm(&id) {
                    (v.running, v.asleep, v.busy, v.last_stop) = (false, false, None, Some("clean"));
                }
                self.release(&id);
            }
            Do::Up(id) => {
                let wanted = self.vm(&id).is_ok_and(|v| {
                    v.boots = false;
                    std::mem::take(&mut v.wanted) && v.running
                });
                if wanted {
                    self.show(&id);
                }
            }
            Do::ScreenBack(id) => {
                if self.hardware.holder("display") == Some(id.as_str()) {
                    self.screen_off();
                }
            }
            Do::Repaired(id, ticket) => {
                if let Ok(v) = self.vm(&id) {
                    (v.busy, v.last_stop) = (None, None);
                }
                self.answer(ticket, Ok(Value::Null));
            }
            Do::Removed(id, ticket) => {
                self.store.forget(&id);
                self.forget_assignments(&id);
                self.vms.retain(|v| v.id != id);
                self.answer(ticket, Ok(Value::Null));
            }
            Do::Installed(id) => self.installed(id),
            Do::Script(Script::PowerMenu) => self.menus += 1,
            Do::Script(Script::Stops(id)) => {
                if let Ok(v) = self.live(&id) {
                    (v.running, v.asleep, v.busy) = (false, false, None);
                    self.release(&id);
                }
            }
            Do::Script(Script::Charger(on)) => self.phone.plug(t, on),
            Do::Handle(ticket, op) => self.handle(ticket, op),
            Do::Wifi(what) => self.wifi_later(what),
            Do::Bt(what) => self.bt_later(what),
            Do::ScreenOn => self.phone.screen_on = true,
            Do::Settled => {}
            Do::Checked(ticket) => {
                let r = to(self.check_report());
                self.answer(ticket, r);
            }
        }
    }

    // ------------------------------------------------ requests

    /// Answers now, or plans what answers later.
    fn handle(&mut self, t: Ticket, op: Op) {
        let now = self.now;
        // `{}` and nothing at all, as mothershipd tells them apart
        let done = || Ok(json!({}));
        let nothing = || Ok(Value::Null);
        if let Some(why) = self.refusal(&op).filter(|_| self.errors) {
            return self.answer(t, Err(why));
        }
        let r: Result<Value, String> = match op {
            Op::Hello => to(Hello { daemon: "mothershipd".into(), release: "sim".into(), topics: TOPICS.to_vec() }),
            Op::Subscribe { topics } => {
                for t in topics {
                    self.sent.remove(&t);
                    self.subscribed.insert(t);
                }
                to(&self.subscribed)
            }
            Op::Unsubscribe { topics } => {
                self.subscribed.retain(|t| !topics.contains(t));
                to(&self.subscribed)
            }
            Op::PowerGet => Ok(self.topic(Topic::Power)),
            Op::VmList => Ok(self.topic(Topic::Vms)),
            op @ (Op::HandlesList
            | Op::HandoverStatus
            | Op::HandoverStates
            | Op::HandoverAssoc
            | Op::HandoverGive { .. }
            | Op::HandoverTake { .. }
            | Op::HandoverRelease { .. }
            | Op::HandoverToggle
            | Op::HandoverScreen { .. }
            | Op::HandoverAssign { .. }) => self.hardware_op(op),
            Op::VmStart { vm } => match self.vm(&vm).map(|v| (v.running, v.busy)) {
                Ok((true, _)) => Err(format!("{vm} is already running")),
                Ok((_, Some(b))) => Err(format!("{vm} is {b}")),
                Ok(_) if self.store.installing(&vm) => Err(format!("{vm} is being installed")),
                Ok(_) => {
                    if let Ok(v) = self.vm(&vm) {
                        (v.busy, v.last_stop) = (Some("starting"), None);
                    }
                    let lab = vm == "lab";
                    self.plan(now + START_S, Do::Started(vm, t));
                    if lab {
                        return; // its answer is why it failed, once that is known
                    }
                    nothing()
                }
                Err(e) => Err(e),
            },
            Op::VmRename { vm, name } => self.rename(&vm, &name).and_then(|()| nothing()),
            Op::VmStop { vm } => self.live(&vm).map(|v| v.busy = Some("stopping")).and_then(|()| {
                self.plan(now + STOP_S, Do::Stopped(vm));
                nothing()
            }),
            Op::VmShow { vm } => self.vm(&vm).map(|v| v.running).and_then(|running| to(ShowResult { message: running.then(|| self.show(&vm)).flatten() })),
            Op::VmScreen { vm } => self.vm(&vm).map(|_| ()).and_then(|()| self.screen(&vm)).and_then(|message| to(ShowResult { message })),
            Op::VmSleep { vm, .. } => self.live(&vm).map(|v| v.asleep = true).and_then(|()| {
                if self.hardware.holder("display") == Some(vm.as_str()) {
                    self.screen_off();
                }
                nothing()
            }),
            Op::VmWake { vm, .. } => self.vm(&vm).and_then(|v| if std::mem::take(&mut v.asleep) { done() } else { Err(format!("{vm} is not asleep")) }),
            Op::VmDisplay { vm, .. } => self.vm(&vm).map(|_| ()).and_then(|()| done()),
            Op::VmRepair { vm } => match self.stopped(&vm).map(|v| v.busy = Some("repairing")) {
                Ok(()) => return self.plan(now + REPAIR_S, Do::Repaired(vm, t)),
                Err(e) => Err(e),
            },
            Op::VmRemove { vm } => match self.stopped(&vm).map(|v| v.busy = Some("removing")) {
                Ok(()) => return self.plan(now + REMOVE_S, Do::Removed(vm, t)),
                Err(e) => Err(e),
            },
            Op::VmSize { vm } => {
                let mb = self.store_mb(&vm).unwrap_or(1200);
                self.vm(&vm).map(|_| ()).and_then(|()| to(VmSize { bytes: (mb * 3) << 20 }))
            }
            Op::VmMemory { vm, mb } => self.vm(&vm).map(|v| v.memory_mb = mb).and_then(|()| done()),
            op @ (Op::BatteryStatus
            | Op::BatterySet { .. }
            | Op::BrightnessSet { .. }
            | Op::ScreenStatus
            | Op::ScreenSet { .. }
            | Op::ScreenToggle
            | Op::PowerStatus
            | Op::PowerSet { .. }
            | Op::SshStatus
            | Op::SshSet { .. }
            | Op::SshPasswd { .. }
            | Op::SshAddKey { .. }
            | Op::CpuStatus
            | Op::CpuGuard
            | Op::CpuProfile { .. }
            | Op::CpuSet { .. }
            | Op::Resources
            | Op::PowerOff
            | Op::Reboot) => self.phone_op(op),
            op @ (Op::StoreStatus | Op::StoreList | Op::StoreSet { .. } | Op::StoreInstall { .. }) => self.store_op(op),
            op @ (Op::RegionStatus | Op::RegionCountries | Op::RegionCountry { .. } | Op::RegionTimezone { .. } | Op::RegionClock24 { .. }) => {
                self.region_op(op)
            }
            Op::CheckRun => return self.plan(now + check::CHECK_S, Do::Checked(t)),
            op @ (Op::WifiStatus
            | Op::WifiScan
            | Op::WifiConnect { .. }
            | Op::WifiDisconnect
            | Op::WifiForget { .. }
            | Op::WifiRadio { .. }
            | Op::OwnerSet { .. }) => match self.wifi_op(t, op) {
                Some(r) => r,
                None => return,
            },
            op @ (Op::BtStatus
            | Op::BtPower { .. }
            | Op::BtDiscoverable { .. }
            | Op::BtScan
            | Op::BtPair { .. }
            | Op::BtConnect { .. }
            | Op::BtDisconnect { .. }
            | Op::BtRemove { .. }) => match self.bt_op(t, op) {
                Some(r) => r,
                None => return,
            },
            Op::SetVote { .. } => Err("this is for root".into()),
        };
        self.answer(t, r);
    }

    /// As mothershipd does it, by the same rules.
    fn rename(&mut self, id: &str, typed: &str) -> Result<(), String> {
        let others: Vec<String> = self.vms.iter().filter(|v| v.id != id).map(|v| v.name().into()).collect();
        let v = self.vm(id)?;
        if v.busy == Some("removing") {
            return Err(format!("{id} is removing"));
        }
        v.name = check_name(typed, &v.package, &others)?;
        Ok(())
    }

    // ------------------------------------------------ state

    fn vm_info(&self, v: &Vm) -> VmInfo {
        VmInfo {
            vm: v.id.clone(),
            name: v.name().into(),
            package_name: v.name.is_some().then(|| v.package.clone()),
            manifest: v.intact,
            running: v.running,
            boots: v.running && v.boots,
            busy: v.busy.map(String::from),
            last_stop: v.last_stop.map(String::from),
            display_mode: None,
            output: if self.hardware.holder("display") == Some(v.id.as_str()) { "DSI-1".into() } else { String::new() },
            workspace: 2,
            memory_mb: v.memory_mb,
        }
    }

    fn topic(&self, t: Topic) -> Value {
        match t {
            Topic::Vms => json!(VmList { vms: self.vms.iter().map(|v| self.vm_info(v)).collect() }),
            Topic::Handover => json!(self.handover()),
            Topic::Host => json!(self.host()),
            Topic::Keys => json!({"power_menu": self.menus}),
            Topic::Handles => json!(self.handle_list()),
            Topic::Power => {
                let vote = |state, name: Option<&str>| Vote {
                    state,
                    may_sleep: state == VoteState::Suspended,
                    demand: BTreeMap::new(),
                    reason: String::new(),
                    seq: 0,
                    updated: None,
                    source: "host".into(),
                    name: name.map(String::from),
                };
                let own = if self.phone.screen_on { VoteState::Active } else { VoteState::ScreenOff };
                let mut participants = BTreeMap::from([("mothershipOS".to_string(), vote(own, None))]);
                for v in self.vms.iter().filter(|v| v.running) {
                    let state = if v.asleep { VoteState::Suspended } else { VoteState::Active };
                    participants.insert(v.id.clone(), vote(state, Some(v.name())));
                }
                json!(PowerState { participants, ..Default::default() })
            }
            Topic::Cpu => json!(self.cpu()),
            Topic::Meter => Value::Null,
        }
    }

    /// The topics that changed, as their subscriber gets them.
    fn publish(&mut self) {
        for t in [Topic::Vms, Topic::Power, Topic::Handover, Topic::Handles, Topic::Host, Topic::Keys, Topic::Cpu] {
            if t == Topic::Cpu && !self.subscribed.contains(&t) || matches!(t, Topic::Host | Topic::Cpu) && !self.seen {
                continue;
            }
            let v = self.topic(t);
            if self.sent.get(&t) != Some(&v) {
                self.sent.insert(t, v.clone());
                self.out.push(Incoming::Topic(t, v));
            }
        }
    }

    /// Something happens: the topics it changed come before its answer, so that what the answer refers to is known.
    fn step(&mut self, f: impl FnOnce(&mut Sim)) {
        let from = self.out.len();
        f(self);
        let answers = self.out.split_off(from);
        self.publish();
        self.out.extend(answers);
    }
}

fn to(v: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

impl Daemon for Sim {
    fn sample(&mut self, want: crate::sample::Want) -> Option<crate::sample::Reading> {
        Some(self.reading(want))
    }

    fn gauge(&mut self, what: Option<(&Arc<Gauges>, bool)>, now: f64) {
        self.measured = what.map(|(g, graphs)| match self.measured.take() {
            Some(m) if Arc::ptr_eq(m.of(), g) => m.seen(graphs, now),
            _ => sample::Measured::new(g.clone(), graphs, now),
        });
        self.measure(now);
    }

    fn request(&mut self, op: Op) -> Ticket {
        self.next += 1;
        self.asked.push((self.next, op));
        self.next
    }

    fn poll(&mut self, now: f64) -> Vec<Incoming> {
        let until = self.now.max(now);
        self.measure(until);
        if self.down {
            self.now = until;
            for (t, _) in std::mem::take(&mut self.asked) {
                self.answer(t, Err("mothershipd is not running".into()));
            }
            return std::mem::take(&mut self.out);
        }
        if !self.connected {
            self.connected = true;
            self.out.push(Incoming::Connected);
            self.publish();
        }
        // what was due, each at its own time
        while self.later.first().is_some_and(|(t, _)| *t <= until) {
            let (t, what) = self.later.remove(0);
            self.now = self.now.max(t);
            self.step(|s| s.happens(t, what));
        }
        self.now = until;
        for (t, op) in std::mem::take(&mut self.asked) {
            if self.slow {
                self.plan(until + SLOW_S, Do::Handle(t, op));
            } else {
                self.step(|s| s.handle(t, op));
            }
        }
        self.publish();
        std::mem::take(&mut self.out)
    }

    fn fd(&self) -> Option<BorrowedFd<'_>> {
        None
    }

    fn due(&self) -> Option<f64> {
        let now = !self.asked.is_empty() || (!self.down && (!self.connected || (self.seen && !self.sent.contains_key(&Topic::Host))));
        if now {
            return Some(self.now);
        }
        let planned = self.later.first().map(|(t, _)| *t);
        let battery = (self.seen && !self.down).then(|| self.phone.battery_due(self.now)).flatten();
        [planned, battery, self.cpu_due()].into_iter().flatten().reduce(f64::min)
    }

    fn manifest(&self, vm: &str) -> Value {
        hardware::vm_json(vm)
    }

    fn seen(&mut self, seen: bool) {
        if seen && !self.seen {
            self.sent.remove(&Topic::Host);
        }
        self.seen = seen;
    }
}

/// For the tests here and in sim/.
#[cfg(test)]
pub(super) mod answers {
    use super::*;
    use serde::de::DeserializeOwned;

    pub fn answer(got: &[Incoming], ticket: Ticket) -> Option<Result<Value, String>> {
        got.iter().find_map(|i| match i {
            Incoming::Answer(t, r) if *t == ticket => Some(r.clone()),
            _ => None,
        })
    }

    pub fn ask(s: &mut Sim, now: f64, op: Op) -> Option<Result<Value, String>> {
        let t = s.request(op);
        answer(&s.poll(now), t)
    }

    /// Ask at `now` and wait: the answer and when it came (to a tenth).
    pub fn wait(s: &mut Sim, now: f64, op: Op) -> (Result<Value, String>, f64) {
        let t = s.request(op);
        for i in 0..200 {
            let at = now + i as f64 / 10.0;
            if let Some(r) = answer(&s.poll(at), t) {
                return (r, at);
            }
        }
        panic!("no answer in 20 s");
    }

    pub fn of<T: DeserializeOwned>(r: Result<Value, String>) -> T {
        serde_json::from_value(r.unwrap()).unwrap()
    }
}

#[cfg(test)]
mod vm_tests {
    use super::answers::*;
    use super::*;
    use mship_core::status::*;
    use mship_core::vmdata::VMS;
    use serde::de::DeserializeOwned;

    fn topic<T: DeserializeOwned>(s: &Sim, t: Topic) -> T {
        serde_json::from_value(s.sent[&t].clone()).unwrap()
    }

    fn vm(s: &Sim, id: &str) -> Option<VmInfo> {
        topic::<VmList>(s, Topic::Vms).vms.into_iter().find(|v| v.vm == id)
    }

    #[test]
    fn every_scene_speaks_the_real_types() {
        for (scene, n) in [("0", 0), ("1", 1), ("3", 3), ("8", 8), ("long", 4), ("states", 7)] {
            let mut s = Sim::new(scene);
            assert_eq!(s.poll(0.0)[0], Incoming::Connected);
            assert_eq!(topic::<VmList>(&s, Topic::Vms).vms.len(), n, "{scene}");
            topic::<PowerState>(&s, Topic::Power);
            topic::<HandoverState>(&s, Topic::Handover);
            topic::<HandleList>(&s, Topic::Handles);
            assert_eq!(topic::<HostStatus>(&s, Topic::Host).battery.capacity, Some(76));
        }
        let mut s = Sim::new("states");
        s.poll(0.0);
        assert_eq!(topic::<HandoverState>(&s, Topic::Handover).troubles("pixelos").len(), 1);
        let status: StoreStatus = serde_json::from_value(ask(&mut s, 1.0, Op::StoreStatus).unwrap().unwrap()).unwrap();
        assert_eq!(status.updates, ["sailfish"]);
        assert!("Mothership ".repeat(6)[..64].len() == 64);
    }

    #[test]
    fn down_has_nothing_but_errors() {
        let mut s = Sim::new("down");
        assert!(s.poll(0.0).is_empty() && s.due().is_none());
        assert!(ask(&mut s, 1.0, Op::VmList).unwrap().is_err());
    }

    #[test]
    fn a_start_takes_its_time_and_lab_fails() {
        let mut s = Sim::new("8");
        s.poll(0.0);
        assert!(ask(&mut s, 10.0, Op::VmStart { vm: "sailfish".into() }).unwrap().is_ok());
        assert_eq!(vm(&s, "sailfish").unwrap().busy.as_deref(), Some("starting"));
        assert!(ask(&mut s, 11.0, Op::VmStart { vm: "sailfish".into() }).unwrap().is_err());
        assert_eq!(s.due(), Some(14.0));
        s.poll(13.9);
        assert!(!vm(&s, "sailfish").unwrap().running);
        s.poll(14.0);
        let v = vm(&s, "sailfish").unwrap();
        assert!(v.running && v.busy.is_none());
        assert!(ask(&mut s, 15.0, Op::VmStart { vm: "sailfish".into() }).unwrap().unwrap_err().contains("already running"));

        let lab = s.request(Op::VmStart { vm: "lab".into() });
        assert_eq!(answer(&s.poll(20.0), lab), None);
        assert_eq!(answer(&s.poll(30.0), lab), Some(Err(LAB_WHY.into())));
        assert!(!vm(&s, "lab").unwrap().running);
    }

    #[test]
    fn stopping_showing_and_sleeping() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let holder = |s: &Sim| topic::<HandoverState>(s, Topic::Handover).holders["display"].clone();
        let state = |s: &Sim| topic::<PowerState>(s, Topic::Power).participants["ubuntu"].state;
        assert_eq!(state(&s), VoteState::Suspended);
        // the screen is PixelOS's: nothing happens, and that is said
        let no = ask(&mut s, 0.5, Op::VmShow { vm: "ubuntu".into() }).unwrap().unwrap();
        assert!(no["message"].as_str().unwrap().contains("assigned to PixelOS") && holder(&s) == "host", "{no}");
        assert!(ask(&mut s, 1.0, Op::VmScreen { vm: "ubuntu".into() }).unwrap().unwrap()["message"].is_null());
        assert_eq!((holder(&s), state(&s)), (format!("{VMS}/ubuntu"), VoteState::Active));
        s.seen(false);
        s.poll(1.0 + SHOWN_S);
        assert_eq!(holder(&s), "host");

        assert!(ask(&mut s, 5.0, Op::VmSleep { vm: "ubuntu".into(), by_guest: false, alarm_ms: None }).unwrap().is_ok());
        assert_eq!(state(&s), VoteState::Suspended);
        assert!(ask(&mut s, 5.0, Op::VmWake { vm: "ubuntu".into(), reason: WakeReason::User }).unwrap().is_ok());
        assert!(ask(&mut s, 5.0, Op::VmWake { vm: "ubuntu".into(), reason: WakeReason::User }).unwrap().is_err());

        assert!(ask(&mut s, 6.0, Op::VmStop { vm: "ubuntu".into() }).unwrap().is_ok());
        assert_eq!(vm(&s, "ubuntu").unwrap().busy.as_deref(), Some("stopping"));
        s.poll(6.0 + STOP_S);
        let v = vm(&s, "ubuntu").unwrap();
        assert!(!v.running && v.last_stop.as_deref() == Some("clean"));
        assert!(ask(&mut s, 10.0, Op::VmStop { vm: "ubuntu".into() }).unwrap().is_err());
    }

    #[test]
    fn a_rename_follows_the_rules_of_the_phone() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let rename = |s: &mut Sim, name: &str| ask(s, 1.0, Op::VmRename { vm: "pixelos".into(), name: name.into() }).unwrap();
        assert!(rename(&mut s, "  Work   phone ").is_ok());
        let v = vm(&s, "pixelos").unwrap();
        assert_eq!((v.name.as_str(), v.package_name.as_deref()), ("Work phone", Some("PixelOS")));
        assert!(rename(&mut s, "ubuntu").unwrap_err().contains("Another VM"));
        assert!(rename(&mut s, &"a".repeat(41)).is_err());
        assert!(rename(&mut s, "").is_ok());
        let v = vm(&s, "pixelos").unwrap();
        assert_eq!((v.name.as_str(), v.package_name), ("PixelOS", None));
    }

    #[test]
    fn the_rest_of_what_can_be_asked() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let id = || "sailfish".to_string();
        for op in [Op::VmSize { vm: id() }, Op::VmMemory { vm: id(), mb: Some(2048) }, Op::Resources, Op::StoreList, Op::RegionStatus, Op::PowerOff, Op::Reboot, Op::HandlesList] {
            assert!(ask(&mut s, 1.0, op.clone()).unwrap().is_ok(), "{op:?}");
        }
        assert_eq!(vm(&s, "sailfish").unwrap().memory_mb, Some(2048));
        assert!(ask(&mut s, 1.0, Op::VmSize { vm: "nobody".into() }).unwrap().is_err());

        let t = s.request(Op::VmRepair { vm: id() });
        s.poll(2.0);
        assert_eq!(vm(&s, "sailfish").unwrap().busy.as_deref(), Some("repairing"));
        assert!(answer(&s.poll(2.0 + REPAIR_S), t).unwrap().is_ok());
        let t = s.request(Op::VmRemove { vm: id() });
        s.poll(10.0);
        assert!(answer(&s.poll(10.0 + REMOVE_S), t).unwrap().is_ok());
        assert!(vm(&s, "sailfish").is_none());

        assert!(ask(&mut s, 20.0, Op::StoreInstall { vm: "debian".into() }).unwrap().is_ok());
        let status = |s: &mut Sim, now| serde_json::from_value::<StoreStatus>(ask(s, now, Op::StoreStatus).unwrap().unwrap()).unwrap();
        let half = status(&mut s, 24.0).jobs["debian"].clone();
        assert_eq!((half.phase.as_str(), half.done * 2), ("downloading", half.total));
        assert_eq!(status(&mut s, 29.0).jobs["debian"].phase, "installing");
        assert!(status(&mut s, 31.0).jobs.is_empty());
        assert!(vm(&s, "debian").is_some());
    }

    #[test]
    fn things_happen_by_themselves_and_the_host_is_only_read_when_seen() {
        let mut s = Sim::new("1");
        s.at(5.0, Script::PowerMenu);
        s.at(6.0, Script::Stops("pixelos".into()));
        s.at(7.0, Script::Charger(true));
        s.poll(0.0);
        s.poll(10.0);
        assert_eq!(s.sent[&Topic::Keys]["power_menu"], 1);
        assert!(!vm(&s, "pixelos").unwrap().running);
        assert!(topic::<HostStatus>(&s, Topic::Host).battery.charger.unwrap().online);
        s.seen(false);
        assert_eq!(s.due(), None);
        assert!(s.poll(1000.0).is_empty());
        s.seen(true);
        assert!(s.due().is_some());
        assert!(matches!(s.poll(1000.0)[..], [Incoming::Topic(Topic::Host, _)]));
    }

    #[test]
    fn the_same_run_gives_the_same_messages() {
        let run = || {
            let mut s = Sim::new("8");
            s.at(3.0, Script::PowerMenu);
            let mut got = s.poll(0.0);
            s.request(Op::VmStart { vm: "kids".into() });
            s.request(Op::Resources);
            for i in 1..600 {
                got.extend(s.poll(i as f64 * 0.5));
                if i % 100 == 0 {
                    s.request(Op::Resources);
                }
            }
            got
        };
        assert_eq!(run(), run());
    }
}
