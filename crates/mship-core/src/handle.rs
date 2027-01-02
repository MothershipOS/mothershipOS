//! Hardware handles: the universal description of a piece of hardware mothershipOS can give VMs
//! (docs/hardware-handles.md §2b). Every handle has the same structure, whatever it is; the classes (display, gnss,
//! audio, ...) only differ in their contract and caps.
//!
//! Discovery: each device service publishes the handles it serves in /run/mothership/handles/<service>.json
//! ([`HandleFile`], schema [`SCHEMA`]) and rewrites it when its hardware changes; mothershipd reads that directory
//! (files of services that are no longer running are ignored), adds its own built-in handles, and lends the groups.

use std::path::{Path, PathBuf};

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::GroupInfo;
use crate::contracts;
use crate::version::Version;

/// The directory device services publish their handles in.
pub const DIR: &str = "/run/mothership/handles";
/// The handle file schema. Newer schemas may add fields; a reader ignores what it doesn't know.
pub const SCHEMA: u32 = 1;

/// Which way the data goes, seen from the VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// the VM receives (sensors, location, cameras, microphones, battery)
    In,
    /// the VM sends (display, speaker, earpiece)
    Out,
    /// both ways (Wi-Fi, Bluetooth, USB, modem, GPU, buttons, touch)
    Both,
}

/// How many VMs may use it at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum Sharing {
    /// one holder at a time (mothershipOS or one VM)
    Exclusive,
    /// several VMs at once; `max` None = any number
    Shared {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u32>,
    },
}

impl Sharing {
    pub fn exclusive(self) -> bool {
        self == Sharing::Exclusive
    }
}

/// When an assigned VM gets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lend {
    /// while the VM is shown (it moves with the screen)
    WhileShown,
    /// while the VM runs
    WhileRunning,
    /// every running VM whose manifest has the slot, without assignment (shared handles)
    EveryVm,
}

/// One handle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Handle {
    /// `<class>:<name>`; names are generic (panel0, 5g, speaker), never part names
    pub id: String,
    /// the slot contract (`mship.gnss`) and the versions served
    pub contract: String,
    pub versions: Vec<String>,
    /// what the user sees
    pub label: String,
    /// a symbolic icon name
    #[serde(default)]
    pub icon: String,
    pub direction: Direction,
    pub sharing: Sharing,
    pub lend: Lend,
    /// it can't be attached before the guest's driver runs: lent only once the VM has shown its first frame
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_guest: bool,
    /// the unit the user assigns (several handles may form one group: display = panel + touch + power key);
    /// None: not assignable (shared with every VM)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// per class facts (resolution, bands, parts, ...)
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub caps: Value,
    /// how the broker lends it: `attach <vm dir name> [arg]`, `detach <vm dir name> <reason> [arg]` on this service's
    /// control socket (datagram, "ok" or "error: ..."). None: mothershipd lends it itself, or nothing to lend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<Control>,
    /// false while the hardware is missing (a monitor unplugged, the modem down)
    #[serde(default = "yes")]
    pub present: bool,
    /// why it isn't present, in words for the user
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// what happens on it can wake the sleeping phone and the VM that holds it; None: a handle that wakes nobody
    /// ([`Handle::by_port`] sets it, never a service)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<Wake>,
}

/// Whether something on this handle wakes the sleeping phone, and the VM it is for (docs/hardware-handles.md §2c). The form
/// is the same for keys, touch, alarms, networks and calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    /// what it counts as (`WakeReason`): key, touch, alarm, network, call
    pub reason: String,
    pub works: bool,
    /// why it doesn't, in words for the user
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl Wake {
    /// The port's answer (device.json `wake.<reason>`): true, or why not. No answer is a no.
    fn by_port(reason: &str, wake: &Value) -> Self {
        let (works, why) = match &wake[reason] {
            Value::Bool(true) => (true, String::new()),
            Value::String(why) if !why.trim().is_empty() => (false, why.clone()),
            _ => (false, format!("this phone's device.json doesn't say whether it does (wake.{reason})")),
        };
        Self { reason: reason.into(), works, why }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    pub socket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arg: Option<String>,
}

impl Handle {
    /// An exclusive handle lent while its VM runs, version 1.0 of `contract`, in group `group`; the builder methods
    /// change the rest.
    pub fn new(id: &str, contract: &str, label: &str, icon: &str, direction: Direction, group: &str) -> Self {
        Self {
            id: id.into(),
            contract: contract.into(),
            versions: vec!["1.0".into()],
            label: label.into(),
            icon: icon.into(),
            direction,
            sharing: Sharing::Exclusive,
            lend: Lend::WhileRunning,
            needs_guest: false,
            group: Some(group.into()),
            caps: Value::Null,
            control: None,
            present: true,
            why: None,
            wake: None,
        }
    }

    /// Every running VM with the slot gets it (shared by up to `max` VMs, None = any number); no group.
    pub fn every_vm(mut self, max: Option<u32>) -> Self {
        self.sharing = Sharing::Shared { max };
        self.lend = Lend::EveryVm;
        self.group = None;
        self
    }

    /// The contract version served, if it isn't 1.0 (the highest minor: it serves the ones before too).
    pub fn version(mut self, v: &str) -> Self {
        self.versions = vec![v.into()];
        self
    }

    pub fn while_shown(mut self) -> Self {
        self.lend = Lend::WhileShown;
        self
    }

    /// Not before the guest is up.
    pub fn needs_guest(mut self) -> Self {
        self.needs_guest = true;
        self
    }

    pub fn control(mut self, socket: &str, arg: Option<&str>) -> Self {
        self.control = Some(Control { socket: socket.into(), arg: arg.map(String::from) });
        self
    }

    pub fn caps(mut self, caps: Value) -> Self {
        self.caps = caps;
        self
    }

    pub fn present(mut self, present: bool) -> Self {
        self.present = present;
        self
    }

    /// Not there, and why.
    pub fn absent(mut self, why: impl Into<String>) -> Self {
        self.present = false;
        self.why = Some(why.into());
        self
    }

    /// What the port says (device.json `hardware` and `wake`: `port` is the whole file) wins over what a service found: a
    /// handle the port doesn't have is never offered, and one that the port doesn't say wakes the phone says so. The build
    /// checks the same file with the same table (handles.json, handles.py).
    pub fn by_port(mut self, port: &Value) -> Self {
        let entry = required(&self.id);
        self.wake = entry.as_ref().and_then(|e| e["wake"].as_str()).map(|r| Wake::by_port(r, &port["wake"]));
        let Some(key) = entry.and_then(|e| e["hardware"].as_str().map(String::from)) else { return self };
        match &port["hardware"][&key] {
            Value::Bool(true) => self,
            Value::String(why) if !why.trim().is_empty() => {
                let why = why.clone();
                self.absent(why)
            }
            _ => self.absent(format!("this phone's device.json doesn't say it has it (hardware.{key})")),
        }
    }

    pub fn class(&self) -> &str {
        self.id.split(':').next().unwrap_or(&self.id)
    }

    /// One line on what it is and how it is shared, for people.
    pub fn summary(&self) -> String {
        let dir = match self.direction {
            Direction::In => "to the VM",
            Direction::Out => "from the VM",
            Direction::Both => "both ways",
        };
        let share = match (self.sharing, self.lend) {
            (_, Lend::EveryVm) => match self.sharing {
                Sharing::Shared { max: Some(n) } => format!("shared by up to {n} VMs"),
                _ => "shared by every VM".into(),
            },
            (Sharing::Exclusive, Lend::WhileShown) => "one owner, lent while shown".into(),
            (Sharing::Exclusive, _) => "one owner, lent while it runs".into(),
            (Sharing::Shared { max: Some(n) }, _) => format!("up to {n} VMs"),
            (Sharing::Shared { max: None }, _) => "any number of VMs".into(),
        };
        format!("{share} · {dir}")
    }

    /// The structure every handle must have.
    pub fn check(&self) -> Result<(), String> {
        let (class, name) = self.id.split_once(':').ok_or(format!("{}: id must be <class>:<name>", self.id))?;
        let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !word(class) || !word(name) {
            return Err(format!("{}: id must be <class>:<name> (letters, digits, - and _)", self.id));
        }
        if !self.contract.starts_with("mship.") || self.versions.is_empty() {
            return Err(format!("{}: needs a contract (mship.*) and its versions", self.id));
        }
        if self.versions.iter().any(|v| v.parse::<crate::version::Version>().is_err()) {
            return Err(format!("{}: versions are MAJOR.MINOR", self.id));
        }
        match (self.lend, &self.group) {
            (Lend::EveryVm, Some(_)) => Err(format!("{}: a handle every VM gets has no group", self.id)),
            (Lend::WhileShown | Lend::WhileRunning, None) => Err(format!("{}: an assigned handle needs a group", self.id)),
            (Lend::EveryVm, None) if self.sharing.exclusive() => Err(format!("{}: an exclusive handle can't go to every VM", self.id)),
            (_, Some(g)) if !word(g) => Err(format!("{}: group {g:?} is not a name", self.id)),
            _ => Ok(()),
        }
    }
}

/// A handle's entry in handles.json (every handle a phone has to provide); one it doesn't name (`wifi:any`, a second
/// controller) goes by its class. Without `hardware` in it, every phone has it (the screen, the keys, the GPU).
fn required(id: &str) -> Option<Value> {
    let all: BTreeMap<String, Value> = serde_json::from_str(include_str!("../../../handles.json")).expect("handles.json");
    let class = |id: &str| id.split(':').next().unwrap_or(id).to_string();
    all.get(id).or_else(|| all.iter().find(|(h, _)| class(h) == class(id)).map(|(_, v)| v)).cloned()
}

// ------------------------------------------------ lending
/// How far a lent group got. A service answers `state <vm> [arg]` on its control socket with a [`Report`]; mothershipd adds
/// what only it knows (assigned, refused) and publishes one [`GroupState`] per group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    /// it can't be lent to this VM: `why`
    Refused,
    /// the VM's, but not lent now (the VM doesn't run, or isn't shown)
    Assigned,
    /// lent; the guest's driver hasn't connected
    Lent,
    /// lent; nothing can tell whether the guest uses it
    Unchecked,
    /// the guest's driver is connected
    Ready,
    /// the service saw the guest use it since it was lent
    Working,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub state: Progress,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// With `lent`: what to tell the user if the guest's driver was connected before and stays away. Only mothershipd knows
    /// whether it was (a VM without that driver, or one that still starts, is no trouble); it publishes [`GroupState::trouble`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lost: String,
}

impl Report {
    pub fn new(state: Progress, why: impl Into<String>) -> Self {
        Self { state, why: why.into(), lost: String::new() }
    }

    pub fn lost(self, text: &str) -> Self {
        Self { lost: text.into(), ..self }
    }

    /// A service's reply to `state`. One that doesn't know the question answers with an error: that is not a result.
    pub fn parse(reply: &str) -> Self {
        serde_json::from_str(reply).unwrap_or_else(|_| Self::new(Progress::Unchecked, ""))
    }

    pub fn reply(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupState {
    /// the VM (its directory name)
    pub vm: String,
    #[serde(flatten)]
    pub report: Report,
    /// it worked, and doesn't any more: the user should see `why`
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trouble: bool,
}

impl GroupState {
    /// For people: "in use", "refused: ...".
    pub fn text(&self) -> String {
        let s = match self.report.state {
            Progress::Refused => "refused",
            Progress::Assigned => "not lent now",
            Progress::Lent => "lent, waiting for the VM's driver",
            Progress::Unchecked => "lent, can't be checked",
            Progress::Ready => "connected, not used yet",
            Progress::Working => "working",
        };
        if self.report.why.is_empty() { s.into() } else { format!("{s}: {}", self.report.why) }
    }
}

/// In a VM's directory: how far its display (mship-presenter) and its touch and buttons (mship-inputd) got, by group, as the
/// program itself saw it. Written when it changes.
pub const DISPLAY_STATE: &str = "display.state";
/// In a VM's directory: its guest's last word on its screen (mship.display-power), "on" or "off", written by the launcher.
/// One signal, SIGHUP, tells the presenter to look: with one for "on" and one for "off", of two that wait the kernel
/// delivers the lower number first, not the older. None there: it hasn't said.
pub const GUEST_POWER: &str = "display.power";
pub const INPUT_STATE: &str = "input.state";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// who wrote it: what a program that is gone saw doesn't count
    pub pid: u32,
    pub groups: BTreeMap<String, Report>,
}

impl Seen {
    pub fn new(groups: BTreeMap<String, Report>) -> Self {
        Self { pid: std::process::id(), groups }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("state.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }

    /// None: nothing was written (a program from before this file). Err: its writer is gone.
    pub fn load(path: &Path) -> Option<Result<BTreeMap<String, Report>, ()>> {
        let s: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        Some(if Path::new(&format!("/proc/{}", s.pid)).exists() { Ok(s.groups) } else { Err(()) })
    }
}

/// What a platform gives every VM, whatever its vm.json declares (docs/platforms).
fn given(platform: &str, contract: &str) -> bool {
    matches!(contract, "mship.net-shared" | "mship.keys" | "mship.usb") || (contract == "mship.wifi" && platform == "cuttlefish-arm64")
}

/// Can this group be lent to a VM with this vm.json? Ok: yes, with a warning if there is one. Err: why not. `handles`: all
/// there are; the group's are picked from them.
pub fn can_lend<'a>(group: &GroupInfo, handles: impl Iterator<Item = &'a Handle>, conf: &Value) -> Result<Option<String>, String> {
    let hs: Vec<&Handle> = handles.filter(|h| h.group.as_deref() == Some(&group.name)).collect();
    if !hs.iter().any(|h| h.present) {
        return Err(hs.iter().find_map(|h| h.why.clone()).unwrap_or_else(|| format!("{}: not there now", group.label)));
    }
    let slot = |contract: &str| conf["slots"].as_object().and_then(|s| s.values().find(|v| v["contract"] == contract));
    let mut wrong = None;
    for h in hs.iter().filter(|h| h.present) {
        let Some(s) = slot(&h.contract) else { continue };
        let want = s["version"].as_str().map(String::from).unwrap_or_else(|| s["version"].to_string());
        // what this release implements, and what this service serves of it
        let known = contracts::contract_support(&h.contract, &want, contracts::release());
        let served = want.parse::<Version>().is_ok_and(|w| h.versions.iter().any(|v| v.parse::<Version>().is_ok_and(|v| v.satisfies(w))));
        match (known.ok, served) {
            (true, true) => return Ok(None),
            (false, _) => wrong = Some(known.reason),
            _ => wrong = Some(format!("the VM needs {} {want}, this phone has {}", h.contract, h.versions.join(", "))),
        }
    }
    if let Some(w) = wrong {
        return Err(w);
    }
    let platform = conf["platform"]["id"].as_str().unwrap_or_default();
    match hs.iter().find(|h| given(platform, &h.contract)) {
        Some(h) => Ok(Some(format!("its vm.json doesn't declare {}: it may have no driver for it", h.contract))),
        None => Err(format!("the VM has no place for it (no {} slot in its vm.json)", hs[0].contract)),
    }
}

/// Has this VM a place for the phone's screen itself? [`can_lend`] is not enough: the power key is in the screen's group, and
/// every VM takes keys. (A vm.json without slots is from before they were declared: nobody knows.)
pub fn can_show<'a>(group: &GroupInfo, handles: impl Iterator<Item = &'a Handle>, conf: &Value) -> Result<(), String> {
    if !conf["slots"].is_object() {
        return Ok(());
    }
    can_lend(group, handles.filter(|h| h.contract == "mship.display"), conf).map(drop)
}

/// A device service's handle file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandleFile {
    pub schema: u32,
    /// the publisher (its file name)
    pub service: String,
    /// its process: a file whose process is gone is stale
    pub pid: u32,
    pub handles: Vec<Handle>,
}

fn path(service: &str) -> PathBuf {
    Path::new(DIR).join(format!("{service}.json"))
}

/// Publish (replace) `service`'s handles, atomically, as far as the port has them. Invalid handles are refused.
pub fn publish(service: &str, handles: &[Handle]) -> Result<(), String> {
    for h in handles {
        h.check()?;
    }
    let handles = handles.iter().map(|h| h.clone().by_port(crate::device::conf())).collect();
    let f = HandleFile { schema: SCHEMA, service: service.into(), pid: std::process::id(), handles };
    std::fs::create_dir_all(DIR).map_err(|e| format!("{DIR}: {e}"))?;
    let p = path(service);
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&f).unwrap()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
}

/// Every published handle of running services, with its service and the service's process (a new process = the
/// service restarted); files of newer schemas are read for what this release knows.
pub fn discover() -> Vec<(String, u32, Handle)> {
    let mut out = vec![];
    for e in std::fs::read_dir(DIR).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(f) = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<HandleFile>(&s).ok()) else { continue };
        if !Path::new(&format!("/proc/{}", f.pid)).exists() {
            continue; // stale: its service is gone
        }
        out.extend(f.handles.into_iter().filter(|h| h.check().is_ok()).map(|h| (f.service.clone(), f.pid, h)));
    }
    out.sort_by(|a, b| a.2.id.cmp(&b.2.id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gnss() -> Handle {
        Handle::new("gnss:0", "mship.gnss", "Location (GPS)", "find-location-symbolic", Direction::In, "location")
            .caps(serde_json::json!({"constellations": ["gps"]}))
            .control("/run/mothership/gnss.sock", None)
    }

    #[test]
    fn structure() {
        assert!(gnss().check().is_ok());
        let mut h = gnss();
        h.group = None;
        assert!(h.check().is_err()); // assigned, but no group
        h.lend = Lend::EveryVm;
        assert!(h.check().is_err()); // exclusive for every VM
        h.sharing = Sharing::Shared { max: None };
        assert!(h.check().is_ok());
        h.id = "gnss".into();
        assert!(h.check().is_err());
        assert_eq!(gnss().summary(), "one owner, lent while it runs · to the VM");
        let sensors = Handle::new("sensors:0", "mship.sensors", "Sensors", "", Direction::In, "x").every_vm(None);
        assert!(sensors.check().is_ok());
        assert_eq!(sensors.summary(), "shared by every VM · to the VM");
    }

    fn group(h: &Handle) -> GroupInfo {
        GroupInfo { name: h.group.clone().unwrap(), label: h.label.clone(), icon: String::new(), lend: h.lend, needs_guest: h.needs_guest, summary: String::new(), handles: vec![h.id.clone()], present: h.present }
    }

    #[test]
    fn the_port_says_what_there_is() {
        let port = serde_json::json!({"hardware": {"location": "not ported yet", "wifi": true, "bluetooth": false}});
        let h = gnss().by_port(&port);
        assert_eq!((h.present, h.why.as_deref()), (false, Some("not ported yet")));
        let of = |id: &str| Handle::new(id, "mship.x", "", "", Direction::Both, "g").by_port(&port);
        assert!(of("wifi:any").present && of("wifi:2g").present); // by its class
        assert!(!of("bt:hci0").present && !of("usb:host").present); // no, and not said
        assert!(of("display:panel0").present && !of("display:dp0").present);
        // what a service didn't find stays absent
        assert!(!Handle::new("wifi:2g", "mship.wifi", "", "", Direction::Both, "g").present(false).by_port(&port).present);
    }

    #[test]
    fn the_port_says_what_wakes_it() {
        let port = serde_json::json!({"hardware": {"wifi": true, "alarm": true}, "wake": {"alarm": true, "network": "Wi-Fi is off while it sleeps"}});
        let of = |id: &str| Handle::new(id, "mship.x", "", "", Direction::Both, "g").by_port(&port).wake;
        assert_eq!(of("alarm:0"), Some(Wake { reason: "alarm".into(), works: true, why: String::new() }));
        assert_eq!(of("wifi:2g").unwrap().why, "Wi-Fi is off while it sleeps");
        let key = of("keys:power").unwrap(); // not said: no, and the reason names the file
        assert!(!key.works && key.why.contains("wake.key"));
        assert_eq!(of("gpu:0"), None);
        // every reason of handles.json is one that VMs are woken with
        let all: BTreeMap<String, Value> = serde_json::from_str(include_str!("../../../handles.json")).unwrap();
        for r in all.values().filter_map(|e| e["wake"].as_str()) {
            assert_ne!(serde_json::from_value::<crate::api::WakeReason>(r.into()).unwrap(), crate::api::WakeReason::Other, "{r}");
        }
    }

    #[test]
    fn who_can_be_lent_what() {
        let lend = |h: &Handle, vm: Value| can_lend(&group(h), [h].into_iter(), &vm);
        let vm = |contract: &str, version: &str| serde_json::json!({"platform": {"id": "cuttlefish-arm64"}, "slots": {"s": {"contract": contract, "version": version}}});
        assert_eq!(lend(&gnss(), vm("mship.gnss", "1.0")), Ok(None));
        assert!(lend(&gnss(), vm("mship.bt", "1.0")).unwrap_err().contains("no mship.gnss slot"));
        assert!(lend(&gnss(), vm("mship.gnss", "1.7")).unwrap_err().contains("newer"));
        assert_eq!(lend(&gnss().absent("not ported yet"), vm("mship.gnss", "1.0")).unwrap_err(), "not ported yet");
        // cards of the platform: old packages don't declare them
        let wifi = Handle::new("wifi:2g", "mship.wifi", "", "", Direction::Both, "wifi-2g");
        assert!(lend(&wifi, vm("mship.bt", "1.0")).unwrap().unwrap().contains("mship.wifi"));
        let linux = serde_json::json!({"platform": {"id": "efi-virt-arm64"}, "slots": {}});
        assert!(lend(&wifi, linux.clone()).is_err()); // it has no Wi-Fi card
        let net = Handle::new("internet:uplink", "mship.net-shared", "", "", Direction::Both, "internet");
        assert!(lend(&net, linux).unwrap().is_some());
    }

    #[test]
    fn an_old_service_proves_nothing() {
        assert_eq!(Report::parse("error: attach <vm> | detach <vm> [reason] | status").state, Progress::Unchecked);
        let r = Report::new(Progress::Lent, "x");
        assert_eq!(Report::parse(&r.reply()), r);
        assert!(Progress::Ready < Progress::Working && Progress::Lent < Progress::Ready);
    }

    #[test]
    fn wire_format() {
        let j = serde_json::to_value(gnss()).unwrap();
        assert_eq!(j["sharing"], serde_json::json!({"mode": "exclusive"}));
        assert_eq!(j["lend"], "while_running");
        assert_eq!(j["direction"], "in");
        let shared: Sharing = serde_json::from_value(serde_json::json!({"mode": "shared", "max": 2})).unwrap();
        assert_eq!(shared, Sharing::Shared { max: Some(2) });
        // a newer publisher's extra fields are ignored; present defaults to true
        let mut v = j.clone();
        v["future_field"] = 1.into();
        v.as_object_mut().unwrap().remove("present");
        let h: Handle = serde_json::from_value(v).unwrap();
        assert!(h.present);
    }
}
