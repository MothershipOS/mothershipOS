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
mod wifi;

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::BorrowedFd;

use mship_core::api::*;
use mship_core::handle::{GroupState, Lend, Progress, Report};
use mship_core::status::*;
use mship_core::vmconf::check_name;
use mship_core::vmdata::VMS;
use serde::Serialize;
use serde_json::{Value, json};

use crate::daemon::{Daemon, Incoming, Ticket};

const SLOW_S: f64 = 3.0;
const START_S: f64 = 4.0;
const STOP_S: f64 = 3.0;
/// how long a VM "has the display" before the simulation takes it back, so that a PC window isn't stuck
const SHOWN_S: f64 = 3.0;
const REPAIR_S: f64 = 3.0;
const REMOVE_S: f64 = 2.0;
const DOWNLOAD_S: f64 = 8.0;
const UNPACK_S: f64 = 3.0;
/// s for one percent of battery
const DRAIN_S: f64 = 120.0;
const CHARGE_S: f64 = 30.0;
const LAB_WHY: &str = "Lab can't start: its disk is not what its package made it";
/// (group, label, lend)
const GROUPS: &[(&str, &str, Lend)] = &[
    ("display", "Screen and touch", Lend::WhileShown),
    ("audio", "Sound", Lend::WhileRunning),
    ("wifi-5g", "Wi-Fi 5 GHz", Lend::WhileRunning),
];
/// what the store has: (id, name, summary, MB)
const STORE: &[(&str, &str, &str, u64)] = &[
    ("pixelos", "PixelOS", "Android for phones", 1900),
    ("ubuntu", "Ubuntu", "A desktop in your pocket", 2600),
    ("sailfish", "Sailfish OS", "Gestures and cards", 900),
    ("debian", "Debian", "The universal system", 700),
    ("postmarket", "postmarketOS", "A small Linux for phones", 500),
];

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
    ScreenBack(String),
    Repaired(String, Ticket),
    Removed(String, Ticket),
    Installed(String),
    /// a request that had to wait (scene `slow`)
    Handle(Ticket, Op),
    Wifi(wifi::Later),
    Bt(bt::Later),
}

#[derive(Debug, Clone)]
struct Vm {
    id: String,
    /// the user's; None: the package's
    name: Option<String>,
    package: String,
    running: bool,
    asleep: bool,
    busy: Option<&'static str>,
    last_stop: Option<&'static str>,
    memory_mb: Option<u64>,
    trouble: Option<&'static str>,
    update: bool,
}

impl Vm {
    fn new(id: &str, name: &str) -> Vm {
        Vm {
            id: id.into(),
            name: None,
            package: name.into(),
            running: false,
            asleep: false,
            busy: None,
            last_stop: None,
            memory_mb: Some(4096),
            trouble: None,
            update: false,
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

struct Install {
    name: String,
    since: f64,
    size: u64,
}

pub struct Sim {
    down: bool,
    slow: bool,
    /// topic `cpu` is read only for who asks
    subscribed: BTreeSet<Topic>,
    wifi: wifi::Wifi,
    bt: bt::Bt,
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
    /// who has the display: "host" or a VM's folder
    screen: String,
    installs: BTreeMap<String, Install>,
    /// battery % at `battery_since`, and whether it charges
    battery: u32,
    battery_since: f64,
    charging: bool,
    brightness: u32,
    menus: u64,
    clock24: bool,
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
            _ => vec![pixel().running(), ubuntu().asleep(), sailfish()],
        };
        Sim {
            down: scene == "down",
            slow: scene == "slow",
            subscribed: BTreeSet::new(),
            wifi: wifi::Wifi::new(scene == "offline", scene == "many"),
            bt: bt::Bt::new(scene == "bare", scene == "many"),
            now: 0.0,
            connected: false,
            seen: true,
            next: 0,
            asked: vec![],
            later: vec![],
            out: vec![],
            sent: BTreeMap::new(),
            vms,
            screen: "host".into(),
            installs: BTreeMap::new(),
            battery: 76,
            battery_since: 0.0,
            charging: false,
            brightness: 60,
            menus: 0,
            clock24: true,
        }
    }

    /// Start with this battery.
    pub fn battery(mut self, percent: u32, charging: bool) -> Sim {
        (self.battery, self.charging) = (percent, charging);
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
        let v = self.vm(id)?;
        match v.busy {
            Some(b) => Err(format!("{id} is {b}")),
            None if v.running => Err(format!("{id} is running: stop it first")),
            None => Ok(v),
        }
    }

    fn live(&mut self, id: &str) -> Result<&mut Vm, String> {
        let v = self.vm(id)?;
        if v.running { Ok(v) } else { Err(format!("{id} is not running")) }
    }

    /// A VM holds this group now.
    fn lent(&self, _group: &str) -> bool {
        false
    }

    fn release(&mut self, id: &str) {
        if self.screen == id {
            self.screen = "host".into();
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
                    v.running = true;
                }
            }
            Do::Stopped(id) => {
                if let Ok(v) = self.vm(&id) {
                    (v.running, v.asleep, v.busy, v.last_stop) = (false, false, None, Some("clean"));
                }
                self.release(&id);
            }
            Do::ScreenBack(id) => self.release(&id),
            Do::Repaired(id, ticket) => {
                if let Ok(v) = self.vm(&id) {
                    (v.busy, v.last_stop) = (None, None);
                }
                self.answer(ticket, Ok(json!({})));
            }
            Do::Removed(id, ticket) => {
                self.vms.retain(|v| v.id != id);
                self.answer(ticket, Ok(json!({})));
            }
            Do::Installed(id) => {
                let Some(i) = self.installs.remove(&id) else { return };
                match self.vms.iter_mut().find(|v| v.id == id) {
                    Some(v) => v.update = false,
                    None => self.vms.push(Vm::new(&id, &i.name)),
                }
            }
            Do::Script(Script::PowerMenu) => self.menus += 1,
            Do::Script(Script::Stops(id)) => {
                if let Ok(v) = self.live(&id) {
                    (v.running, v.asleep, v.busy) = (false, false, None);
                    self.release(&id);
                }
            }
            Do::Script(Script::Charger(on)) => (self.battery, self.battery_since, self.charging) = (self.percent(t), t, on),
            Do::Handle(ticket, op) => self.handle(ticket, op),
            Do::Wifi(what) => self.wifi_later(what),
            Do::Bt(what) => self.bt_later(what),
        }
    }

    // ------------------------------------------------ requests

    /// Answers now, or plans what answers later.
    fn handle(&mut self, t: Ticket, op: Op) {
        let now = self.now;
        let done = || Ok(json!({}));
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
            Op::HandlesList => Ok(self.topic(Topic::Handles)),
            Op::HandoverStatus => to(self.handover().holders),
            Op::HandoverStates => to(self.handover().states),
            Op::HandoverAssoc => to(self.handover().assoc),
            Op::HandoverTake { .. } => {
                self.screen = "host".into();
                to(self.handover().holders)
            }
            Op::VmStart { vm } => match self.vm(&vm).map(|v| (v.running, v.busy)) {
                Ok((true, _)) => Err(format!("{vm} is already running")),
                Ok((_, Some(b))) => Err(format!("{vm} is {b}")),
                Ok(_) => {
                    if let Ok(v) = self.vm(&vm) {
                        (v.busy, v.last_stop) = (Some("starting"), None);
                    }
                    let lab = vm == "lab";
                    self.plan(now + START_S, Do::Started(vm, t));
                    if lab {
                        return; // its answer is why it failed, once that is known
                    }
                    done()
                }
                Err(e) => Err(e),
            },
            Op::VmRename { vm, name } => self.rename(&vm, &name).and_then(|()| done()),
            Op::VmStop { vm } => self.live(&vm).map(|v| v.busy = Some("stopping")).and_then(|()| {
                self.plan(now + STOP_S, Do::Stopped(vm));
                done()
            }),
            Op::VmShow { vm } => self.vm(&vm).map(|v| (v.running, std::mem::take(&mut v.asleep))).and_then(|(running, _)| {
                if running {
                    self.screen = vm.clone();
                    self.later.retain(|(_, d)| !matches!(d, Do::ScreenBack(_)));
                    self.plan(now + SHOWN_S, Do::ScreenBack(vm));
                }
                done()
            }),
            Op::VmSleep { vm, .. } => self.live(&vm).map(|v| v.asleep = true).and_then(|()| {
                self.release(&vm);
                done()
            }),
            Op::VmWake { vm, .. } => self.vm(&vm).and_then(|v| if std::mem::take(&mut v.asleep) { done() } else { Err(format!("{vm} is not asleep")) }),
            Op::VmRepair { vm } => match self.stopped(&vm).map(|v| v.busy = Some("repairing")) {
                Ok(()) => return self.plan(now + REPAIR_S, Do::Repaired(vm, t)),
                Err(e) => Err(e),
            },
            Op::VmRemove { vm } => match self.stopped(&vm).map(|v| v.busy = Some("removing")) {
                Ok(()) => return self.plan(now + REMOVE_S, Do::Removed(vm, t)),
                Err(e) => Err(e),
            },
            Op::VmSize { vm } => {
                let mb = STORE.iter().find(|s| s.0 == vm).map_or(1200, |s| s.3);
                self.vm(&vm).map(|_| ()).and_then(|()| to(VmSize { bytes: (mb * 3) << 20 }))
            }
            Op::VmMemory { vm, mb } => self.vm(&vm).map(|v| v.memory_mb = mb).and_then(|()| done()),
            Op::Resources => to(self.resources()),
            Op::StoreStatus => to(self.store_status()),
            Op::StoreList => to(StoreList {
                url: "https://store.example".into(),
                vms: STORE
                    .iter()
                    .map(|&(id, name, summary, mb)| StoreVm {
                        id: id.into(),
                        name: name.into(),
                        version: "2.0".into(),
                        summary: summary.into(),
                        description: summary.into(),
                        size: mb << 20,
                        missing: if id == "postmarket" { vec!["qemu-img".into()] } else { vec![] },
                        ..Default::default()
                    })
                    .collect(),
                error: None,
            }),
            Op::StoreInstall { vm } => self.install(&vm).and_then(|()| to(self.store_status())),
            Op::RegionStatus => to(RegionStatus {
                conf: RegionConf { country: "00".into(), clock24: self.clock24 },
                timezone: "Etc/UTC".into(),
                wifi_regdom: None,
                time: String::new(),
            }),
            Op::RegionClock24 { on } => {
                self.clock24 = on;
                done()
            }
            Op::BatteryStatus => to(self.host().battery),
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
            Op::BrightnessSet { percent } => {
                self.brightness = percent.min(100);
                done()
            }
            Op::ScreenSet { .. } | Op::PowerOff | Op::Reboot => done(),
            _ => Err("the simulation doesn't know this request".into()),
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

    fn install(&mut self, id: &str) -> Result<(), String> {
        let &(_, name, _, mb) = STORE.iter().find(|s| s.0 == id).ok_or_else(|| format!("the store has no {id}"))?;
        if self.installs.contains_key(id) {
            return Err(format!("{id} is being installed already"));
        }
        if self.vms.iter().any(|v| v.id == id && v.running) {
            return Err(format!("{id} is running: stop it first"));
        }
        self.installs.insert(id.into(), Install { name: name.into(), since: self.now, size: mb << 20 });
        self.plan(self.now + DOWNLOAD_S + UNPACK_S, Do::Installed(id.into()));
        Ok(())
    }

    // ------------------------------------------------ state

    fn percent(&self, t: f64) -> u32 {
        let gone = (t - self.battery_since).max(0.0);
        if self.charging {
            (self.battery + (gone / CHARGE_S) as u32).min(100)
        } else {
            self.battery.saturating_sub((gone / DRAIN_S) as u32).max(1)
        }
    }

    /// When the battery's percentage changes next.
    fn battery_due(&self) -> Option<f64> {
        let (step, end) = if self.charging { (CHARGE_S, 100) } else { (DRAIN_S, 1) };
        let n = ((self.now - self.battery_since) / step).floor() + 1.0;
        (self.percent(self.now) != end).then(|| self.battery_since + n * step)
    }

    fn host(&self) -> HostStatus {
        HostStatus {
            wifi: self.wifi_status(),
            owners: BTreeMap::from([("wifi".to_string(), self.wifi.owner.clone())]),
            brightness: self.brightness,
            battery: BatteryStatus {
                present: true,
                capacity: Some(self.percent(self.now).into()),
                status: Some(if self.charging && self.percent(self.now) == 100 { "Full" } else if self.charging { "Charging" } else { "Discharging" }.into()),
                temp: 31.0,
                charger: Some(Charger { online: self.charging, ..Default::default() }),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn resources(&self) -> Resources {
        let t = self.now;
        // a slow swing between 0 and 1, different for each VM
        let swing = |i: usize| ((t / 7.0 + i as f64).sin() + 1.0) / 2.0;
        let vms: Vec<_> = self
            .vms
            .iter()
            .enumerate()
            .filter(|(_, v)| v.running)
            .map(|(i, v)| VmResources {
                dir: v.id.clone(),
                name: v.name().into(),
                ticks: if v.asleep { 1000 } else { (t * (8.0 + 2.0 * i as f64) + 40.0 * swing(i)) as u64 },
                pss_kb: 900_000 + 300_000 * i as u64 + (60_000.0 * swing(i)) as u64,
                gpu_ns: if v.asleep { 0 } else { (t * 5e7 + 2e7 * swing(i)) as u64 },
            })
            .collect();
        Resources { t, gpu_ns: vms.iter().map(|v| v.gpu_ns).sum(), venus_hz: 0, vms }
    }

    fn store_status(&self) -> StoreStatus {
        let jobs = self.installs.iter().map(|(id, i)| {
            let gone = self.now - i.since;
            let loading = gone < DOWNLOAD_S;
            let job = StoreJob {
                phase: if loading { "downloading" } else { "installing" }.into(),
                done: (i.size as f64 * (gone / DOWNLOAD_S).min(1.0)) as u64,
                total: i.size,
                detail: if loading { String::new() } else { "making its disk".into() },
            };
            (id.clone(), job)
        });
        let updates: Vec<String> = self.vms.iter().filter(|v| v.update).map(|v| v.id.clone()).collect();
        StoreStatus {
            url: "https://store.example".into(),
            jobs: jobs.collect(),
            installed: self.vms.iter().map(|v| (v.id.clone(), "1.0".into())).collect(),
            available: STORE.iter().map(|s| (s.0.into(), if updates.iter().any(|u| u == s.0) { "2.0" } else { "1.0" }.into())).collect(),
            updates,
            checked: 0,
        }
    }

    fn vm_info(&self, v: &Vm) -> VmInfo {
        VmInfo {
            vm: v.id.clone(),
            name: v.name().into(),
            package_name: v.name.is_some().then(|| v.package.clone()),
            manifest: true,
            running: v.running,
            busy: v.busy.map(String::from),
            last_stop: v.last_stop.map(String::from),
            display_mode: None,
            output: if self.screen == v.id { "DSI-1".into() } else { String::new() },
            workspace: 2,
            memory_mb: v.memory_mb,
        }
    }

    fn handover(&self) -> HandoverState {
        let path = |vm: &str| format!("{VMS}/{vm}");
        let mut holders: BTreeMap<String, String> = GROUPS.iter().map(|g| (g.0.into(), "host".into())).collect();
        if self.screen != "host" {
            holders.insert("display".into(), path(&self.screen));
        }
        let mut states = BTreeMap::new();
        for v in self.vms.iter().filter(|v| v.running) {
            if let Some(why) = v.trouble {
                holders.insert("audio".into(), path(&v.id));
                states.insert("audio".into(), GroupState { vm: v.id.clone(), report: Report::new(Progress::Lent, why), trouble: true });
            }
        }
        HandoverState { holders, assoc: GROUPS.iter().map(|g| (g.0.into(), "host".into())).collect(), states }
    }

    fn topic(&self, t: Topic) -> Value {
        match t {
            Topic::Vms => json!(VmList { vms: self.vms.iter().map(|v| self.vm_info(v)).collect() }),
            Topic::Handover => json!(self.handover()),
            Topic::Host => json!(self.host()),
            Topic::Keys => json!({"power_menu": self.menus}),
            Topic::Handles => {
                let groups = GROUPS.iter().map(|&(name, label, lend)| GroupInfo {
                    name: name.into(),
                    label: label.into(),
                    icon: String::new(),
                    lend,
                    needs_guest: false,
                    summary: String::new(),
                    handles: vec![],
                    present: true,
                });
                json!(HandleList { handles: vec![], groups: groups.collect() })
            }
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
                let mut participants = BTreeMap::from([("mothershipOS".to_string(), vote(VoteState::Active, None))]);
                for v in self.vms.iter().filter(|v| v.running) {
                    let state = if v.asleep { VoteState::Suspended } else { VoteState::Active };
                    participants.insert(v.id.clone(), vote(state, Some(v.name())));
                }
                json!(PowerState { participants, ..Default::default() })
            }
            Topic::Cpu => json!(CpuStatus::default()),
        }
    }

    /// The topics that changed, as their subscriber gets them.
    fn publish(&mut self) {
        for t in [Topic::Vms, Topic::Power, Topic::Handover, Topic::Handles, Topic::Host, Topic::Keys] {
            if t == Topic::Host && !self.seen {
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
    fn request(&mut self, op: Op) -> Ticket {
        self.next += 1;
        self.asked.push((self.next, op));
        self.next
    }

    fn poll(&mut self, now: f64) -> Vec<Incoming> {
        let until = self.now.max(now);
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
        let battery = (self.seen && !self.down).then(|| self.battery_due()).flatten();
        [planned, battery].into_iter().flatten().reduce(f64::min)
    }

    fn seen(&mut self, seen: bool) {
        if seen && !self.seen {
            self.sent.remove(&Topic::Host);
        }
        self.seen = seen;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde::de::DeserializeOwned;

    pub(in super::super) fn answer(got: &[Incoming], ticket: Ticket) -> Option<Result<Value, String>> {
        got.iter().find_map(|i| match i {
            Incoming::Answer(t, r) if *t == ticket => Some(r.clone()),
            _ => None,
        })
    }

    fn topic<T: DeserializeOwned>(s: &Sim, t: Topic) -> T {
        serde_json::from_value(s.sent[&t].clone()).unwrap()
    }

    fn vm(s: &Sim, id: &str) -> Option<VmInfo> {
        topic::<VmList>(s, Topic::Vms).vms.into_iter().find(|v| v.vm == id)
    }

    pub(in super::super) fn ask(s: &mut Sim, now: f64, op: Op) -> Option<Result<Value, String>> {
        let t = s.request(op);
        answer(&s.poll(now), t)
    }

    /// Ask at `now` and wait: the answer and when it came (to a tenth).
    pub(in super::super) fn wait(s: &mut Sim, now: f64, op: Op) -> (Result<Value, String>, f64) {
        let t = s.request(op);
        for i in 0..200 {
            let at = now + i as f64 / 10.0;
            if let Some(r) = answer(&s.poll(at), t) {
                return (r, at);
            }
        }
        panic!("no answer in 20 s");
    }

    pub(in super::super) fn of<T: DeserializeOwned>(r: Result<Value, String>) -> T {
        serde_json::from_value(r.unwrap()).unwrap()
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
        assert!(ask(&mut s, 1.0, Op::VmShow { vm: "ubuntu".into() }).unwrap().is_ok());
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
        assert!(ask(&mut s, 1.0, Op::CheckRun).unwrap().is_err());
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
