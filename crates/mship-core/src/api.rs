//! The mothershipd API: `/run/mothership/mothershipd.sock` (root and group mship), one JSON object per line.
//!
//! - request: `{"id": n, "op": "<op>", ...args}` ([`Request`])
//! - reply: `{"id": n, "ok": true, "result": ...}` or `{"id": n, "ok": false, "error": "..."}` ([`Reply`])
//! - event: `{"event": "<topic>", "data": ...}` ([`Event`]), pushed to subscribers on every change and once on
//!   subscribe
//!
//! Topics: `power` ([`PowerState`]), `vms` ([`VmList`]), `handover` ([`HandoverState`]), `host`
//! ([`crate::status::HostStatus`]), `cpu` ([`crate::status::CpuStatus`]: only read while someone subscribes), `meter` (`{"file": ...}`:
//! where [`crate::meter::Counters`] are written, up to 30 times a second while someone subscribes).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::status::GuardState;

pub const SOCKET: &str = "/run/mothership/mothershipd.sock";
/// the guest channel of mship.power (vsock, host CID 2)
pub const POWER_VSOCK_PORT: u32 = 7720;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Topic {
    Power,
    Vms,
    Handover,
    Host,
    Cpu,
    Handles,
    Keys,
    Meter,
}

pub const TOPICS: &[Topic] = &[Topic::Power, Topic::Vms, Topic::Handover, Topic::Host, Topic::Cpu, Topic::Handles, Topic::Keys, Topic::Meter];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum Op {
    #[serde(rename = "hello")]
    Hello,
    #[serde(rename = "subscribe")]
    Subscribe { topics: Vec<Topic> },
    #[serde(rename = "unsubscribe")]
    Unsubscribe { topics: Vec<Topic> },

    // power (mship.power)
    #[serde(rename = "power.get")]
    PowerGet,
    /// a host-side agent's vote (root only)
    #[serde(rename = "power.set_vote")]
    SetVote {
        participant: String,
        #[serde(flatten)]
        vote: VoteRequest,
    },
    #[serde(rename = "cpu.guard")]
    CpuGuard,
    #[serde(rename = "resources")]
    Resources,
    /// the self check ([`crate::check::Report`]): is everything there to install and run VMs and give them hardware
    /// (read-only, about a second)
    #[serde(rename = "check.run")]
    CheckRun,

    // VMs
    #[serde(rename = "vm.list")]
    VmList,
    #[serde(rename = "vm.start")]
    VmStart { vm: String },
    /// make a stopped VM what its package says again (`mship-system vm-repair`); the reply comes when it is done
    #[serde(rename = "vm.repair")]
    VmRepair { vm: String },
    /// delete a stopped VM for good, with all its data (`mship-system vm-remove`); the reply comes when it is gone
    #[serde(rename = "vm.remove")]
    VmRemove { vm: String },
    /// [`VmSize`]
    #[serde(rename = "vm.size")]
    VmSize { vm: String },
    /// the most RAM the VM gets, from its next start on (None: no limit)
    #[serde(rename = "vm.memory")]
    VmMemory {
        vm: String,
        #[serde(default)]
        mb: Option<u64>,
    },
    /// the name the user gives the VM (empty: its package's again), as [`crate::vmconf::check_name`] takes it
    #[serde(rename = "vm.rename")]
    VmRename { vm: String, name: String },
    #[serde(rename = "vm.stop")]
    VmStop { vm: String },
    #[serde(rename = "vm.show")]
    VmShow { vm: String },
    /// The phone's screen (with its touch) and volume keys are assigned to it from now on, and it is shown. In one request:
    /// half of it would be a VM without keys, or keys without a VM.
    #[serde(rename = "vm.screen")]
    VmScreen { vm: String },
    #[serde(rename = "vm.sleep")]
    VmSleep {
        vm: String,
        /// the guest suspended itself (from its crosvm); else the host freezes it
        #[serde(default)]
        by_guest: bool,
        /// when it has to run again: its next alarm (mship.alarm), in ms of CLOCK_BOOTTIME
        #[serde(default)]
        alarm_ms: Option<u64>,
    },
    #[serde(rename = "vm.wake")]
    VmWake {
        vm: String,
        #[serde(default)]
        reason: WakeReason,
    },
    /// From a VM's presenter: the guest's display is on (its window is shown) or off (it blanked: crosvm closes the
    /// window when the guest disables its scanout).
    #[serde(rename = "vm.display")]
    VmDisplay { vm: String, on: bool },

    // hardware handles and their handover
    #[serde(rename = "handles.list")]
    HandlesList,
    #[serde(rename = "handover.status")]
    HandoverStatus,
    /// [`HandoverState::states`]
    #[serde(rename = "handover.states")]
    HandoverStates,
    #[serde(rename = "handover.assoc")]
    HandoverAssoc,
    #[serde(rename = "handover.give")]
    HandoverGive {
        vm: String,
        #[serde(default)]
        items: Vec<String>,
        /// without `items`: which of the VM's assigned groups (none: all of them, at once)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        when: Option<When>,
    },
    #[serde(rename = "handover.take")]
    HandoverTake {
        #[serde(default)]
        items: Vec<String>,
    },
    #[serde(rename = "handover.release")]
    HandoverRelease { vm: String },
    #[serde(rename = "handover.toggle")]
    HandoverToggle,
    #[serde(rename = "handover.screen")]
    HandoverScreen { on: bool },
    #[serde(rename = "handover.assign")]
    HandoverAssign { item: String, owner: String },

    // settings and their status
    #[serde(rename = "wifi.status")]
    WifiStatus,
    #[serde(rename = "wifi.scan")]
    WifiScan,
    #[serde(rename = "wifi.connect")]
    WifiConnect {
        ssid: String,
        #[serde(default)]
        password: String,
    },
    #[serde(rename = "wifi.disconnect")]
    WifiDisconnect,
    #[serde(rename = "wifi.forget")]
    WifiForget { ssid: String },
    #[serde(rename = "wifi.radio")]
    WifiRadio { on: bool },
    #[serde(rename = "owner.set")]
    OwnerSet { device: String, owner: String },
    #[serde(rename = "ssh.status")]
    SshStatus,
    #[serde(rename = "ssh.set")]
    SshSet { key: String, value: String },
    #[serde(rename = "ssh.passwd")]
    SshPasswd { user: String, password: String },
    #[serde(rename = "ssh.addkey")]
    SshAddKey { user: String, key: String },
    #[serde(rename = "cpu.status")]
    CpuStatus,
    #[serde(rename = "cpu.profile")]
    CpuProfile { name: String },
    #[serde(rename = "cpu.set")]
    CpuSet { policy: String, governor: String, max_khz: u64 },
    #[serde(rename = "region.status")]
    RegionStatus,
    #[serde(rename = "region.countries")]
    RegionCountries,
    #[serde(rename = "region.country")]
    RegionCountry { code: String },
    #[serde(rename = "region.timezone")]
    RegionTimezone { tz: String },
    #[serde(rename = "region.clock24")]
    RegionClock24 { on: bool },
    /// the phone's screen (panel, backlight, touch): off also pauses a VM's touch, and lets the phone sleep
    #[serde(rename = "screen.set")]
    ScreenSet { on: bool },
    #[serde(rename = "screen.toggle")]
    ScreenToggle,
    #[serde(rename = "screen.status")]
    ScreenStatus,
    #[serde(rename = "power.status")]
    PowerStatus,
    #[serde(rename = "power.set")]
    PowerSet { key: String, value: String },
    #[serde(rename = "battery.status")]
    BatteryStatus,
    #[serde(rename = "battery.set")]
    BatterySet { key: String, value: String },
    #[serde(rename = "brightness.set")]
    BrightnessSet { percent: u32 },
    #[serde(rename = "bt.status")]
    BtStatus,
    #[serde(rename = "bt.power")]
    BtPower { on: bool },
    #[serde(rename = "bt.discoverable")]
    BtDiscoverable { on: bool },
    #[serde(rename = "bt.scan")]
    BtScan,
    #[serde(rename = "bt.pair")]
    BtPair { mac: String },
    #[serde(rename = "bt.connect")]
    BtConnect { mac: String },
    #[serde(rename = "bt.disconnect")]
    BtDisconnect { mac: String },
    #[serde(rename = "bt.remove")]
    BtRemove { mac: String },
    // the VM store (a vmstore server): its VMs, installing one from it
    /// the store's VMs (fetched now; their icons cached on the phone)
    #[serde(rename = "store.list")]
    StoreList,
    /// installs in progress, installed versions (cheap: no network)
    #[serde(rename = "store.status")]
    StoreStatus,
    /// the store's address (http(s)://host[:port])
    #[serde(rename = "store.set")]
    StoreSet { url: String },
    /// download a VM from the store and install it (or update it): `mship-system vm-install`; `vm` is its store id
    /// (not `id`: that is the request's)
    #[serde(rename = "store.install")]
    StoreInstall { vm: String },
    /// stop every running VM cleanly, then power off / reboot the phone
    #[serde(rename = "system.poweroff")]
    PowerOff,
    #[serde(rename = "system.reboot")]
    Reboot,
}

impl Op {
    /// only root may send these
    pub fn root_only(&self) -> bool {
        matches!(self, Op::SetVote { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub id: Option<u64>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: Topic,
    pub data: serde_json::Value,
}

/// One line from the daemon: a reply to a request, or an event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Message {
    Event(Event),
    Reply(Reply),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub daemon: String,
    pub release: String,
    pub topics: Vec<Topic>,
}

// ---------------------------------------------------------------- power (mship.power)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoteState {
    Active,
    Idle,
    ScreenOff,
    Sleeping,
    Suspended,
    /// a running VM without a fresh vote
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resource {
    Cpu,
    Gpu,
    Codec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Low,
    Balanced,
    High,
}

/// What a participant asks for (a guest's `set`, or a host agent's `power.set_vote`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoteRequest {
    pub state: VoteState,
    #[serde(default)]
    pub may_sleep: bool,
    #[serde(default)]
    pub demand: BTreeMap<Resource, Level>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub seq: u64,
}

/// A participant's vote as the host holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Vote {
    pub state: VoteState,
    pub may_sleep: bool,
    pub demand: BTreeMap<Resource, Level>,
    pub reason: String,
    #[serde(default)]
    pub seq: u64,
    /// unix time of the last update
    pub updated: Option<f64>,
    /// host | guest | host-agent | none
    pub source: String,
    /// the VM's name (VMs)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SleepVerdict {
    pub allowed: bool,
    pub blockers: Vec<String>,
}

/// Why something that slept runs again (mship.power 1.1): one list for all, counted per VM ([`SleepStats`]). A program that
/// wakes a VM names it in `vm.wake`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeReason {
    /// the Wake button, `mship vm wake`
    #[default]
    User,
    /// a key of the phone
    Key,
    /// the touchscreen's wake gesture
    Touch,
    /// a USB keyboard or mouse
    Input,
    /// its own alarm (mship.alarm)
    Alarm,
    /// traffic for it on a network it holds
    Network,
    /// a call or an SMS
    Call,
    /// it was given the screen
    Shown,
    /// it is to shut down
    Stop,
    /// one this release doesn't know, or none was found
    #[serde(other)]
    Other,
}

impl WakeReason {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Key => "key",
            Self::Touch => "touch",
            Self::Input => "input",
            Self::Alarm => "alarm",
            Self::Network => "network",
            Self::Call => "call",
            Self::Shown => "shown",
            Self::Stop => "stop",
            Self::Other => "other",
        }
    }
}

/// How a VM slept since it started, or the phone since mothershipd did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SleepStats {
    /// how often it fell asleep
    pub sleeps: u64,
    /// ... and was asleep in all, ended sleeps only
    pub asleep_ms: u64,
    pub wakes: BTreeMap<WakeReason, u64>,
    pub last_wake: Option<WakeReason>,
    /// asleep now: its next alarm, ms of CLOCK_BOOTTIME
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alarm_ms: Option<u64>,
    /// the phone: the interrupt that ended its last suspend, as the kernel names it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq: Option<String>,
}

/// Topic `power`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerState {
    pub contract: String,
    pub version: String,
    pub sleep: SleepVerdict,
    pub floors: BTreeMap<Resource, Level>,
    /// what the floors set: cpu.policyN (kHz), gpu (Hz), codec (no control: null)
    pub applied: BTreeMap<String, Option<u64>>,
    /// "mothershipOS" and every running VM (by directory name)
    pub participants: BTreeMap<String, Vote>,
    pub guard: GuardState,
    /// the sleep of each participant that slept (mship.power 1.1)
    #[serde(default)]
    pub slept: BTreeMap<String, SleepStats>,
}

// ---------------------------------------------------------------- VMs and handover
/// One VM (topic `vms`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmInfo {
    /// directory name under /var/lib/mothership/vms
    pub vm: String,
    /// what to show: the user's name for it, else its package's
    pub name: String,
    /// its package's name, while the user's replaces it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_name: Option<String>,
    /// it has a vm.json
    pub manifest: bool,
    pub running: bool,
    /// it runs, and its guest hasn't drawn its first picture yet: the phone's screen goes to it with that
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub boots: bool,
    /// "starting" | "stopping" | "repairing" | "removing"
    pub busy: Option<String>,
    /// how the last `vm.stop` ended, until it starts again: "clean" (the guest shut down) | "unplugged" (it didn't,
    /// its power was cut) | "killed" | "failed" (it still runs)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stop: Option<String>,
    pub display_mode: Option<String>,
    pub output: String,
    pub workspace: u32,
    pub memory_mb: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VmList {
    pub vms: Vec<VmInfo>,
}

/// `vm.size`
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VmSize {
    /// what comes free when the VM is removed (its disks are sparse: what they take, not what they could)
    pub bytes: u64,
}

// ---------------------------------------------------------------- the VM store
/// One VM of the store (its index.json).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreVm {
    /// its folder in the store, and the VM's directory on the phone
    pub id: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub description: String,
    /// the package's size in bytes
    pub size: u64,
    /// the package's SHA-256: which package it is, whatever its version says ("" from a store that doesn't tell)
    pub sha256: String,
    /// its icon, cached on the phone (a file the shell can read)
    pub icon: Option<String>,
    /// the programs its install needs that the phone doesn't have, each with its fix (from the store's `host_programs`)
    pub missing: Vec<String>,
}

/// `store.list`
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreList {
    pub url: String,
    pub vms: Vec<StoreVm>,
    /// why the store could not be read
    pub error: Option<String>,
}

/// An install from the store.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreJob {
    /// "downloading" | "installing" | "failed"
    pub phase: String,
    /// bytes downloaded of `total`
    pub done: u64,
    pub total: u64,
    /// the installer's last line, or why it failed
    pub detail: String,
}

/// `store.status`
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreStatus {
    pub url: String,
    pub jobs: BTreeMap<String, StoreJob>,
    /// installed VMs by id: their version (their package's; "" if nothing says)
    pub installed: BTreeMap<String, String>,
    /// the store's version of each VM, as of the last check
    pub available: BTreeMap<String, String>,
    /// installed VMs the store has another package for
    pub updates: Vec<String>,
    /// when the store was last read (Unix time; 0: not yet)
    pub checked: u64,
}

/// Topic `handover`: who holds each item now ("host" | a VM directory), and who it is assigned to ("host" | a VM
/// name), and what became of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HandoverState {
    pub holders: BTreeMap<String, String>,
    pub assoc: BTreeMap<String, String>,
    /// how far each group a VM has got: lent, its driver connected, in use, or refused and why
    #[serde(default)]
    pub states: BTreeMap<String, crate::handle::GroupState>,
}

impl HandoverState {
    /// What worked in this VM and doesn't any more, for the user: (group, why). Empty again once it works.
    pub fn troubles(&self, vm: &str) -> Vec<(&str, &str)> {
        self.states.iter().filter(|(_, s)| s.trouble && s.vm == vm).map(|(g, s)| (g.as_str(), s.report.why.as_str())).collect()
    }
}

/// Topic `handles` / `handles.list`: every handle mothershipOS knows (discovered from the device services and its own),
/// and the groups the user assigns, in display order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HandleList {
    pub handles: Vec<HandleInfo>,
    pub groups: Vec<GroupInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandleInfo {
    /// who publishes it ("mothershipd" for the built-in ones)
    pub service: String,
    #[serde(flatten)]
    pub handle: crate::handle::Handle,
}

/// How far a VM is that gets what it is assigned (`handover.give`). What it holds already isn't attached again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// its VMM runs: the groups lent while it runs, but not one that needs the guest's driver
    Running,
    /// its first frame: everything it doesn't hold yet
    Shown,
    /// from a newer launcher: as without
    #[serde(other)]
    Other,
}

/// An assignable group: what the user gives a VM (its handles move together).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupInfo {
    pub name: String,
    pub label: String,
    pub icon: String,
    pub lend: crate::handle::Lend,
    /// a handle in it can only be attached once the guest runs
    #[serde(default)]
    pub needs_guest: bool,
    pub summary: String,
    /// the handle ids in it
    pub handles: Vec<String>,
    /// false while none of its handles' hardware is there
    pub present: bool,
}

/// vm.show's and vm.screen's answer: a message when it isn't on the phone's screen now, or didn't get all that is its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShowResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_give_from_another_version() {
        let op = |v: serde_json::Value| serde_json::from_value::<Op>(v).unwrap();
        let give = |when| Op::HandoverGive { vm: "a".into(), items: vec![], when };
        let mut v = serde_json::to_value(give(None)).unwrap();
        assert_eq!(op(v.clone()), give(None));
        assert!(!v.to_string().contains("when"), "an older mothershipd gets what it knows");
        v["when"] = "later".into();
        assert_eq!(op(v), give(Some(When::Other)));
    }

    #[test]
    fn a_vm_from_another_version() {
        let old = r#"{"vm":"a","name":"A","manifest":true,"running":false,"busy":null,"display_mode":null,"output":"","workspace":2,"memory_mb":null}"#;
        let mut v: VmInfo = serde_json::from_str(old).unwrap();
        assert_eq!(v.package_name, None);
        assert!(!serde_json::to_string(&v).unwrap().contains("package_name"));
        v.package_name = Some("B".into());
        assert_eq!(serde_json::from_value::<VmInfo>(serde_json::to_value(&v).unwrap()).unwrap(), v);
        let r: Request = serde_json::from_str(r#"{"id": 1, "op": "vm.rename", "vm": "a", "name": "Work"}"#).unwrap();
        assert_eq!(r.op, Op::VmRename { vm: "a".into(), name: "Work".into() });
    }

    #[test]
    fn wire_format() {
        let r: Request = serde_json::from_str(r#"{"id": 3, "op": "vm.start", "vm": "pixelos"}"#).unwrap();
        assert_eq!(r, Request { id: 3, op: Op::VmStart { vm: "pixelos".into() } });
        let r: Request = serde_json::from_str(r#"{"id": 1, "op": "handover.take"}"#).unwrap();
        assert_eq!(r.op, Op::HandoverTake { items: vec![] });
        let v: Request = serde_json::from_str(
            r#"{"id": 2, "op": "power.set_vote", "participant": "x", "state": "screen_off", "demand": {"cpu": "high"}}"#,
        )
        .unwrap();
        let Op::SetVote { participant, vote } = v.op else { panic!() };
        assert_eq!((participant.as_str(), vote.state, vote.demand[&Resource::Cpu]), ("x", VoteState::ScreenOff, Level::High));
        assert_eq!(serde_json::to_value(Request { id: 1, op: Op::PowerGet }).unwrap(), serde_json::json!({"id": 1, "op": "power.get"}));
        let m: Message = serde_json::from_str(r#"{"event": "vms", "data": {"vms": []}}"#).unwrap();
        assert!(matches!(m, Message::Event(Event { event: Topic::Vms, .. })));
        let m: Message = serde_json::from_str(r#"{"id": 4, "ok": false, "error": "no"}"#).unwrap();
        assert!(matches!(m, Message::Reply(Reply { ok: false, .. })));
        assert!(serde_json::from_str::<Request>(r#"{"id": 1, "op": "nope"}"#).is_err());
    }

    #[test]
    fn op_fields_do_not_collide_with_the_request() {
        // an op's field named like the request's ("id", "op") would be lost in the flattened request
        for op in [Op::StoreInstall { vm: "pixelos".into() }, Op::StoreSet { url: "https://example.org".into() }, Op::VmStart { vm: "x".into() }] {
            let r = Request { id: 7, op: op.clone() };
            assert_eq!(serde_json::from_str::<Request>(&serde_json::to_string(&r).unwrap()).unwrap(), r);
        }
    }
}
