//! What the UI knows, from mothershipd's topics ([`Feed`] puts it together).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};

use mship_core::api::{HandleList, HandoverState, Op, PowerState, StoreList, StoreStatus, StoreVm, Topic, VmInfo, VmList, VoteState};
use mship_core::status::{CpuStatus, HostStatus, WifiStatus};
use mship_liquid::scene::Image;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::keep::Size;

/// where the VMs' folders are
pub const VMS: &str = "/var/lib/mothership/vms";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    /// false: mothershipd isn't there, nothing can be started
    pub connected: bool,
    /// false: the list of VMs hasn't been here yet: an empty one means nothing
    pub known: bool,
    /// always in the same order: a pill stays where the user knows it
    pub vms: Vec<Vm>,
    pub status: Status,
    /// installs from the store in progress
    pub installs: Vec<Install>,
    /// what the store has and this phone doesn't; empty while nobody asked it
    pub offers: Vec<Offer>,
    /// how many VMs have an update
    pub updates: usize,
    /// mothershipd's last answer about the store, whoever asked; None: not yet
    pub store: Option<StoreStatus>,
    /// ... and what the store has. With an error: why it couldn't be read, and the VMs as they were before
    pub shop: Option<StoreList>,
    /// what was handed over to be done one after the other ([`Fx::work`](crate::ui::kit::Fx::work)): the first of each line is
    /// with mothershipd
    pub work: Vec<Work>,
    /// how many each line had since it was empty
    pub jobs: BTreeMap<&'static str, usize>,
    /// today, as the backend's clock has it
    pub day: Day,
    /// whether anybody sees this screen: the host has the display and it is on
    pub seen: bool,
    /// how large the UI draws everything: its own choice, not mothershipd's
    pub size: Size,

    // the topics as mothershipd sends them, None: not yet
    pub host: Option<HostStatus>,
    pub power: Option<PowerState>,
    pub handles: Option<HandleList>,
    pub handover: Option<HandoverState>,
    /// only kept up while a page is open that has [`Topic::Cpu`] among its topics
    pub cpu: Option<CpuStatus>,
}

impl Model {
    pub fn vm(&self, id: &str) -> Option<&Vm> {
        self.vms.iter().find(|v| v.id == id)
    }

    /// (done, all) of a line of work, counted since it was empty.
    pub fn worked(&self, line: &str) -> (usize, usize) {
        let all = self.jobs.get(line).copied().unwrap_or(0);
        (all.saturating_sub(self.work.iter().filter(|w| w.line == line).count()), all)
    }

    /// Is it still waiting, or with mothershipd?
    pub fn waits(&self, line: &str, key: &str) -> bool {
        self.work.iter().any(|w| w.line == line && w.key == key)
    }
}

/// Something that is asked of mothershipd when it is its turn, whether the page that wanted it is still there or not.
#[derive(Debug, Clone, PartialEq)]
pub struct Work {
    pub line: &'static str,
    /// what the page knows it by
    pub key: String,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Vm {
    /// its folder: never shown when there is a name
    pub id: String,
    /// the user's name for it, else its package's
    pub name: String,
    /// its package's name (what an emptied name goes back to)
    pub package_name: String,
    pub state: State,
    /// also true in a few states that don't say so: one that failed to stop, one that stops
    pub running: bool,
    /// it runs and hasn't drawn yet: the screen goes to it with its first picture
    pub boots: bool,
    /// how its last stop ended, until it starts again (as in `VmInfo`)
    pub last_stop: Option<String>,
    /// it has the phone's screen, or the external one
    pub shown: bool,
    pub image: Option<Image>,
    /// something in it stopped working: (what, why)
    pub troubles: Vec<(String, String)>,
    pub update: Option<String>,
    /// false: its vm.json is missing or broken, it can only be removed
    pub intact: bool,
    /// the most RAM it gets, None: shares all there is
    pub memory_mb: Option<u64>,
    /// its vm.json: what it has a place for. Null: unknown
    pub conf: Arc<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Off,
    Starting,
    Running,
    Asleep,
    Stopping,
    /// "repairing", "removing", "installing"
    Busy(String),
    /// its last start or stop went wrong, and why; until it is started again
    Failed(String),
}

/// "Sleep" was touched, and it is still awake.
pub const FALLS: &str = "falling asleep";

/// Weekday (0: Sunday), day and month (1..12); all 0: unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Day {
    pub weekday: u8,
    pub day: u8,
    pub month: u8,
}

impl std::fmt::Display for Day {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        match (DAYS.get(self.weekday as usize), (self.month as usize).checked_sub(1).and_then(|m| MONTHS.get(m))) {
            (Some(d), Some(m)) => write!(f, "{d}, {} {m}", self.day),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// None: no battery
    pub battery: Option<u32>,
    pub charging: bool,
    pub full: bool,
    /// °C
    pub temp: Option<f32>,
    /// 0..4, None: not connected
    pub wifi: Option<u8>,
    pub clock24: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub id: String,
    pub name: String,
    /// 0..1, None: unknown
    pub progress: Option<f32>,
    pub detail: String,
    pub failed: bool,
}

/// A VM of the store that isn't installed.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub id: String,
    pub name: String,
    pub summary: String,
    /// the package's bytes
    pub size: u64,
    pub image: Image,
    /// what its install needs and the phone doesn't have
    pub missing: Vec<String>,
}

/// What mothershipd said last, and what has to be remembered to understand it.
#[derive(Default)]
pub struct Feed {
    connected: bool,
    /// the first list was here
    known: bool,
    power: Option<PowerState>,
    vms: Vec<VmInfo>,
    handover: Option<HandoverState>,
    handles: Option<HandleList>,
    host: Option<HostStatus>,
    cpu: Option<CpuStatus>,
    store: Option<StoreStatus>,
    shop: Option<StoreList>,
    confs: HashMap<String, Arc<Value>>,
    clock12: bool,
    /// the power key's count; the first value is only where it stands
    menus: Option<u64>,
    /// likewise the home key
    homes: Option<u64>,
    home: bool,
    /// why a VM didn't start, until it is started again
    failed: HashMap<String, String>,
    /// asked for a moment ago, until mothershipd says so itself: a pill answers the finger at once
    asked: HashMap<String, State>,
}

/// it ended before it ran, and that is all that is known
pub const NO_REASON: &str = "it didn't start";

/// Refused because the store is at work on it: over when that is.
pub fn blocked(why: &str) -> bool {
    why.contains("is being installed")
}

/// How to come back from a VM's screen, if this phone has a key for it.
pub fn way_back() -> Option<&'static str> {
    use mship_core::device;
    static WAY: LazyLock<Option<String>> = LazyLock::new(|| device::home_key_name().map(|k| format!("Hold the {k} for {} s to come back.", device::home_hold_s())));
    WAY.as_deref()
}

fn parse<T: DeserializeOwned>(v: Value) -> Option<T> {
    serde_json::from_value(v).inspect_err(|e| log::warn!("mothershipd: {e}")).ok()
}

impl Feed {
    /// The home key was held since the last call.
    pub fn take_home(&mut self) -> bool {
        std::mem::take(&mut self.home)
    }

    /// True: the power key was held.
    pub fn topic(&mut self, t: Topic, v: Value) -> bool {
        match t {
            Topic::Power => {
                self.power = parse(v);
                // who was asked to sleep, and does
                let asleep: Vec<String> = self.asked.keys().filter(|vm| self.suspended(vm)).cloned().collect();
                self.asked.retain(|vm, s| *s != State::Asleep && !(*s == State::Busy(FALLS.into()) && asleep.contains(vm)));
            }
            Topic::Handover => self.handover = parse(v),
            Topic::Handles => self.handles = parse(v),
            Topic::Host => self.host = parse(v).or(self.host.take()),
            Topic::Vms => {
                if let Some(l) = parse::<VmList>(v) {
                    self.vms(l.vms);
                }
            }
            Topic::Keys => {
                if let Some(n) = v["home"].as_u64() {
                    self.home |= self.homes.replace(n).is_some_and(|l| n > l);
                }
                let Some(n) = v["power_menu"].as_u64() else { return false };
                return self.menus.replace(n).is_some_and(|l| n > l);
            }
            Topic::Cpu => self.cpu = parse(v).or(self.cpu.take()),
            // where it is counted: who reads it knows
            Topic::Meter => {}
        }
        false
    }

    fn vms(&mut self, mut new: Vec<VmInfo>) {
        // a start that ends without the VM running is the only sign of most failures
        for v in &new {
            let started = self.vms.iter().any(|o| o.vm == v.vm && o.busy.as_deref() == Some("starting"));
            if v.running || v.busy.is_some() {
                self.failed.remove(&v.vm);
            } else if started {
                self.failed.entry(v.vm.clone()).or_insert_with(|| NO_REASON.into());
            }
        }
        self.failed.retain(|id, _| new.iter().any(|v| v.vm == *id));
        self.asked.clear();
        new.sort_by_key(|v| (!v.manifest, v.vm.clone()));
        self.vms = new;
        self.known = true;
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn connected(&mut self, on: bool) {
        // everything stays as it was last known until the new lists come; the key's count starts again, questions are lost
        self.connected = on;
        self.menus = None;
        self.asked.clear();
    }

    pub fn store(&mut self, s: StoreStatus) {
        self.failed.retain(|id, why| !blocked(why) || s.jobs.get(id).is_some_and(|j| j.phase != "failed"));
        self.store = Some(s);
    }

    /// One that couldn't be read leaves the VMs as they were, if it is still the same store.
    pub fn shop(&mut self, mut l: StoreList) {
        if let Some(old) = self.shop.take().filter(|o| l.error.is_some() && o.url == l.url) {
            l.vms = old.vms;
        }
        self.shop = Some(l);
    }

    /// Read the VMs' vm.json again: one may have been updated.
    pub fn manifests(&mut self, read: impl Fn(&str) -> Value) {
        self.confs = self.vms.iter().map(|v| (v.vm.clone(), Arc::new(read(&v.vm)))).collect();
    }

    pub fn clock24(&mut self, on: bool) {
        self.clock12 = !on;
    }

    pub fn ask(&mut self, vm: &str, s: State) {
        self.failed.remove(vm);
        self.asked.insert(vm.into(), s);
    }

    /// It sleeps, says the answer: so it is until the next news of who is awake, or that is here already.
    pub fn slept(&mut self, vm: &str) {
        let here = self.suspended(vm);
        if let Some(s) = self.asked.get_mut(vm).filter(|s| **s == State::Busy(FALLS.into())) {
            *s = State::Asleep;
            if here {
                self.asked.remove(vm);
            }
        }
    }

    fn suspended(&self, vm: &str) -> bool {
        self.power.as_ref().and_then(|p| p.participants.get(vm)).is_some_and(|e| e.state == VoteState::Suspended)
    }

    /// The request was refused. `start`: it was to start, and that is why it didn't.
    pub fn refused(&mut self, vm: &str, start: Option<&str>) {
        self.asked.remove(vm);
        if let Some(why) = start {
            self.failed.insert(vm.into(), why.into());
        }
    }

    fn state(&self, v: &VmInfo) -> State {
        match v.busy.as_deref() {
            Some("starting") => return State::Starting,
            Some("stopping") => return State::Stopping,
            Some(b) => return State::Busy(b.into()),
            None => {}
        }
        if let Some(s) = self.asked.get(&v.vm) {
            return s.clone();
        }
        let asleep = self.suspended(&v.vm);
        match (v.running, self.failed.get(&v.vm), v.last_stop.as_deref()) {
            (_, None, Some("failed")) => State::Failed("it didn't stop".into()),
            (true, ..) if asleep => State::Asleep,
            (true, ..) => State::Running,
            (_, Some(why), _) => State::Failed(why.clone()),
            (.., Some("killed")) => State::Failed("it hung and was killed".into()),
            _ => State::Off,
        }
    }

    pub fn model(&self) -> Model {
        let has = |h: &str, id: &str| self.handover.as_ref().and_then(|o| o.holders.get(h)).is_some_and(|o| o.rsplit('/').next() == Some(id));
        let label = |g: &str| self.handles.as_ref().and_then(|l| l.groups.iter().find(|i| i.name == g)).map_or(g, |i| i.label.as_str()).to_string();
        let offered = || self.shop.iter().flat_map(|l| &l.vms);
        let shop = |id: &str| offered().find(|s| s.id == id);
        let store = self.store.clone().unwrap_or_default();
        let vms = self.vms.iter().map(|v| {
            let id = v.vm.as_str();
            let icon = shop(id).and_then(|s| s.icon.as_deref()).map(std::path::Path::new);
            Vm {
                id: id.into(),
                name: if v.name.trim().is_empty() { id.into() } else { v.name.clone() },
                package_name: v.package_name.clone().unwrap_or_else(|| v.name.clone()),
                state: self.state(v),
                running: v.running,
                boots: v.boots,
                last_stop: v.last_stop.clone(),
                shown: v.running && (has("display", id) || has("display-ext", id)),
                image: Some(crate::icons::vm(id, None, icon, Some(&std::path::Path::new(VMS).join(id)))),
                troubles: if v.running { self.handover.iter().flat_map(|o| o.troubles(id)).map(|(g, why)| (label(g), why.to_string())).collect() } else { vec![] },
                update: store.updates.iter().any(|u| u == id).then(|| store.available.get(id).cloned().unwrap_or_default()),
                intact: v.manifest,
                memory_mb: v.memory_mb,
                conf: self.confs.get(id).cloned().unwrap_or_default(),
            }
        });
        let name = |id: &str| {
            let own = self.vms.iter().find(|v| v.vm == id).map(|v| v.name.clone());
            own.or_else(|| shop(id).map(|s| s.name.clone())).filter(|n| !n.is_empty()).unwrap_or_else(|| id.into())
        };
        let installs = store.jobs.iter().map(|(id, j)| Install {
            id: id.clone(),
            name: name(id),
            progress: (j.phase == "downloading" && j.total > 0).then(|| (j.done as f32 / j.total as f32).clamp(0.0, 1.0)),
            detail: if j.phase == "downloading" { "downloading".into() } else { j.detail.clone() },
            failed: j.phase == "failed",
        });
        let host = self.host.as_ref();
        let battery = host.map(|h| &h.battery).filter(|b| b.present);
        let screen_off = self.power.as_ref().and_then(|p| p.participants.get("mothershipOS")).is_some_and(|v| v.state == VoteState::ScreenOff);
        Model {
            connected: self.connected,
            known: self.known,
            vms: vms.collect(),
            status: Status {
                battery: battery.and_then(|b| b.capacity).map(|c| c.clamp(0, 100) as u32),
                charging: battery.is_some_and(|b| b.status.as_deref() == Some("Charging")),
                full: battery.is_some_and(|b| b.status.as_deref() == Some("Full")),
                temp: battery.map(|b| b.temp as f32).filter(|t| *t != 0.0),
                wifi: host.and_then(|h| bars(&h.wifi)),
                clock24: !self.clock12,
            },
            installs: installs.collect(),
            offers: offered().filter(|s| self.known && !self.vms.iter().any(|v| v.vm == s.id)).map(offer).collect(),
            updates: store.updates.len(),
            store: self.store.clone(),
            shop: self.shop.clone(),
            work: vec![],
            jobs: BTreeMap::new(),
            day: Day::default(),
            // (without mothershipd what it said last is old; whether anything is drawn is the lease's and the panel's business)
            seen: !self.connected || !screen_off && self.handover.as_ref().and_then(|o| o.holders.get("display")).is_none_or(|h| h == "host"),
            host: self.host.clone(),
            power: self.power.clone(),
            handles: self.handles.clone(),
            handover: self.handover.clone(),
            cpu: self.cpu.clone(),
            size: Size::default(),
        }
    }
}

fn offer(s: &StoreVm) -> Offer {
    Offer {
        id: s.id.clone(),
        name: if s.name.is_empty() { s.id.clone() } else { s.name.clone() },
        summary: s.summary.clone(),
        size: s.size,
        image: crate::icons::vm(&s.id, None, s.icon.as_deref().map(std::path::Path::new), None),
        missing: s.missing.clone(),
    }
}

fn bars(w: &WifiStatus) -> Option<u8> {
    (w.owner == "host" && w.state == "connected").then(|| match w.signal.unwrap_or(-60) {
        -58.. => 4,
        -67.. => 3,
        -75.. => 2,
        -83.. => 1,
        _ => 0,
    })
}

/// The VMs that run, by name: who is shut down first.
pub fn running(m: &Model) -> Vec<&str> {
    m.vms.iter().filter(|v| v.running).map(|v| v.name.as_str()).collect()
}

/// For tests and pictures: topic `power` with these VMs asleep.
pub fn asleep(ids: &[&str]) -> Value {
    let vote = serde_json::json!({"state": "suspended", "may_sleep": true, "demand": {}, "reason": "", "updated": null, "source": "guest"});
    let p: BTreeMap<&str, &Value> = ids.iter().map(|i| (*i, &vote)).collect();
    let mut v = serde_json::to_value(PowerState::default()).unwrap_or_default();
    v["participants"] = serde_json::to_value(p).unwrap_or_default();
    v
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn vm(id: &str, running: bool, busy: Option<&str>, last: Option<&str>) -> Value {
        json!({"vm": id, "name": id.to_uppercase(), "manifest": true, "running": running, "busy": busy, "last_stop": last,
               "display_mode": null, "output": "", "workspace": 1, "memory_mb": null})
    }

    fn state(f: &Feed) -> State {
        f.model().vms[0].state.clone()
    }

    #[test]
    fn a_start_that_ends_without_the_vm_running_failed_until_the_next_one() {
        let mut f = Feed::default();
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, None, None)]}));
        assert_eq!(state(&f), State::Off);
        f.ask("a", State::Starting);
        assert_eq!(state(&f), State::Starting);
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, Some("starting"), None)]}));
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, None, None)]}));
        assert!(matches!(state(&f), State::Failed(_)));
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, Some("starting"), None)]}));
        assert_eq!(state(&f), State::Starting);
        f.topic(Topic::Vms, json!({"vms": [vm("a", true, None, None)]}));
        assert_eq!(state(&f), State::Running);
        f.topic(Topic::Power, asleep(&["a"]));
        assert_eq!(state(&f), State::Asleep);
        f.topic(Topic::Vms, json!({"vms": [vm("a", true, None, Some("failed"))]}));
        assert!(matches!(state(&f), State::Failed(_)) && f.model().vms[0].running);
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, None, Some("killed"))]}));
        assert!(matches!(state(&f), State::Failed(_)));
    }

    #[test]
    fn a_refused_start_says_why_and_a_refused_stop_leaves_it_running() {
        let mut f = Feed::default();
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, None, None), vm("b", true, None, None)]}));
        f.ask("a", State::Starting);
        f.refused("a", Some("no memory"));
        assert_eq!(state(&f), State::Failed("no memory".into()));
        f.ask("b", State::Stopping);
        f.refused("b", None);
        assert_eq!(f.model().vms[1].state, State::Running);
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, None, None), vm("b", false, None, Some("clean"))]}));
        assert_eq!(f.model().vms[1].state, State::Off, "and it stops as any other");
    }

    #[test]
    fn a_start_refused_because_of_an_install_is_forgotten_when_that_is_done() {
        let mut f = Feed::default();
        f.topic(Topic::Vms, json!({"vms": [vm("a", false, None, None)]}));
        f.refused("a", Some("a is being installed, updated, repaired or removed: try again when that is done"));
        let status = |jobs: Value| serde_json::from_value::<StoreStatus>(json!({"jobs": jobs})).unwrap();
        f.store(status(json!({"a": {"phase": "downloading", "done": 1, "total": 2, "detail": ""}})));
        assert!(matches!(state(&f), State::Failed(_)));
        f.store(status(json!({})));
        assert_eq!(state(&f), State::Off);
    }

    #[test]
    fn a_new_mothershipd_empties_nothing_before_its_list_is_here() {
        let mut f = Feed::default();
        f.connected(true);
        assert!(!f.model().known);
        f.topic(Topic::Vms, json!({"vms": [vm("a", true, None, None)]}));
        f.connected(false);
        f.connected(true);
        assert!(f.model().known && f.model().vms.len() == 1);
        f.topic(Topic::Vms, json!({"vms": []}));
        assert!(f.model().known && f.model().vms.is_empty());
    }

    #[test]
    fn the_order_stays_whatever_runs() {
        let mut f = Feed::default();
        let ids = |f: &Feed| f.model().vms.iter().map(|v| v.id.clone()).collect::<Vec<_>>();
        f.topic(Topic::Vms, json!({"vms": [vm("b", true, None, None), vm("a", false, None, None)]}));
        let was = ids(&f);
        f.topic(Topic::Vms, json!({"vms": [vm("a", true, None, None), vm("b", false, None, None)]}));
        assert_eq!(ids(&f), was);
    }

    #[test]
    fn the_power_keys_first_count_opens_nothing() {
        let mut f = Feed::default();
        assert!(!f.topic(Topic::Keys, json!({"power_menu": 3})));
        assert!(!f.topic(Topic::Keys, json!({"power_menu": 3})));
        assert!(f.topic(Topic::Keys, json!({"power_menu": 4})));
    }

    #[test]
    fn one_that_falls_asleep_says_so_until_it_sleeps() {
        let power = |s: &str| asleep(if s == "suspended" { &["a"] } else { &[] });
        let falls = State::Busy(FALLS.into());
        let begin = || {
            let mut f = Feed::default();
            f.topic(Topic::Vms, json!({"vms": [vm("a", true, None, None)]}));
            f.topic(Topic::Power, power("active"));
            f.ask("a", State::Busy(FALLS.into()));
            f
        };
        // other news of the phone in between change nothing; then the answer or the news that it sleeps, whichever is first
        let mut f = begin();
        f.topic(Topic::Power, power("active"));
        assert_eq!(state(&f), falls);
        f.slept("a");
        assert_eq!(state(&f), State::Asleep);
        f.topic(Topic::Power, power("suspended"));
        assert_eq!(state(&f), State::Asleep);
        f.topic(Topic::Power, power("active"));
        assert_eq!(state(&f), State::Running);
        let mut f = begin();
        f.topic(Topic::Power, power("suspended"));
        assert_eq!(state(&f), State::Asleep);
        f.slept("a");
        f.topic(Topic::Power, power("active"));
        assert_eq!(state(&f), State::Running);
        let mut f = begin();
        f.refused("a", None);
        assert_eq!(state(&f), State::Running);
    }

    #[test]
    fn a_day_in_words() {
        assert_eq!(Day { weekday: 6, day: 2, month: 1 }.to_string(), "Saturday, 2 January");
        assert_eq!(Day::default().to_string(), "");
    }

    #[test]
    fn seen_unless_a_vm_has_the_display_or_the_screen_is_off() {
        let mut f = Feed::default();
        f.connected(true);
        assert!(f.model().seen);
        f.topic(Topic::Vms, json!({"vms": [vm("a", true, None, None)]}));
        f.topic(Topic::Handover, json!({"holders": {"display": "/var/lib/mothership/vms/a"}, "assoc": {}}));
        assert!(!f.model().seen && f.model().vms[0].shown);
        f.connected(false);
        assert!(f.model().seen, "mothershipd died meanwhile: the panel may be the home screen's again");
        f.connected(true);
        assert!(!f.model().seen);
        f.topic(Topic::Handover, json!({"holders": {"display": "host"}, "assoc": {}}));
        assert!(f.model().seen);
    }
}
