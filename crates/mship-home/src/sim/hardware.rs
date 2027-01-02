//! The phone's hardware and who has it: `handles.list` and `handover.*`, by the rules and with the words of mothershipd's
//! handles.rs and handover.rs. The handles are built as the device services build them and go through mship-core's
//! `by_port` and `can_lend`, with a device.json of the simulation's own: what is refused, and why, is the phone's.

use std::collections::BTreeMap;

use mship_core::api::*;
use mship_core::handle::{Direction, GroupState, Handle, Lend, Progress, Report, can_lend};
use mship_core::vmdata::VMS;
use serde_json::{Value, json};

use super::{Do, SHOWN_S, Sim, to};

/// s until a group lent just now has got as far as it gets
const SETTLE_S: f64 = 2.0;
const NO_GUEST_YET: &str = "it is lent once the VM shows its first picture";
/// what a port says to have (device.json `hardware`)
const HARDWARE: &[&str] =
    &["audio", "headset", "video", "battery", "usb", "display-ext", "wifi", "bluetooth", "cellular", "location", "cameras", "sensors", "fingerprint", "nfc", "alarm", "vibrator"];
/// what scene `bare` doesn't have, and why
const MISSING: &[(&str, &str)] = &[
    ("cellular", "this phone has no modem"),
    ("nfc", "this phone has no NFC chip"),
    ("bluetooth", "this phone has no Bluetooth radio"),
    ("display-ext", "this phone's USB socket carries no picture"),
    ("fingerprint", "this phone has no fingerprint reader"),
    ("sensors", "this phone has no motion sensors"),
    ("location", "this phone has no GPS receiver"),
    ("cameras", "this phone has no camera"),
    ("headset", "this phone has no headset jack"),
    ("vibrator", "this phone has no vibration motor"),
    ("battery", "this phone has no battery"),
];
/// what "use as the phone" gave PixelOS; Bluetooth and the shared internet stay, so that their pages have something to do
const PHONE_VM: &[&str] = &["display", "buttons", "speaker", "earpiece", "headset", "microphone", "cameras", "location", "cellular", "wifi-2g", "wifi-5g"];

fn device_json(bare: bool) -> Value {
    let hardware: BTreeMap<&str, Value> = HARDWARE
        .iter()
        .map(|&h| (h, MISSING.iter().find(|m| bare && m.0 == h).map_or(json!(true), |m| json!(m.1))))
        .collect();
    let touch = if bare { json!("the touchscreen is switched off while the screen is") } else { json!(true) };
    json!({"hardware": hardware, "wake": {"key": true, "touch": touch, "network": true, "alarm": true, "call": true}})
}

/// Every handle with the service that publishes it, as on a phone that has everything.
fn published() -> Vec<(&'static str, Handle)> {
    use Direction::{Both, In, Out};
    let h = |id: &str, contract: &str, label: &str, dir, group: &str| Handle::new(id, contract, label, "", dir, group);
    let own = |id: &str, contract: &str, label: &str, dir, group: &str, icon: &str| Handle::new(id, contract, label, icon, dir, group);
    let shared = |id: &str, contract: &str, label: &str, dir, icon: &str| Handle::new(id, contract, label, icon, dir, "").every_vm(None);
    let radio = |band: &str, label| own(&format!("wifi:{band}"), "mship.wifi", label, Both, &format!("wifi-{band}"), "network-wireless-symbolic").control("wifi", Some(band));
    let sound = |id, label, dir, group, icon| own(id, "mship.audio", label, dir, group, icon).version("1.2").control("audio", Some(group));
    let me = "mothershipd";
    vec![
        (me, own("display:panel0", "mship.display", "Display & touchscreen", Out, "display", "video-display-symbolic").while_shown()),
        (me, h("display-power:panel0", "mship.display-power", "Screen power", Out, "display").while_shown()),
        (me, h("touch:panel0", "mship.touch", "Touchscreen", In, "display").version("1.1").while_shown()),
        (me, h("keys:power", "mship.keys", "Power key", In, "display").while_shown()),
        (me, own("keys:volume", "mship.keys", "Volume buttons", In, "buttons", "audio-volume-high-symbolic").while_shown()),
        (me, own("display:dp0", "mship.display", "External display (USB-C)", Out, "display-ext", "video-joined-displays-symbolic").needs_guest()),
        (me, shared("gpu:0", "mship.gpu", "GPU", Both, "video-display-symbolic")),
        (me, shared("alarm:0", "mship.alarm", "Alarms", Both, "preferences-system-time-symbolic")),
        (me, shared("vibrator:0", "mship.vibrator", "Vibration", Out, "phone-symbolic")),
        ("battery", shared("battery:0", "mship.battery", "Battery status", In, "battery-good-symbolic")),
        ("sensors", shared("sensors:0", "mship.sensors", "Sensors", In, "find-location-symbolic")),
        ("net", own("internet:uplink", "mship.net-shared", "Shared internet", Both, "internet", "network-transmit-receive-symbolic").control("net", None)),
        ("wifi-bridge", radio("2g", "Wi-Fi 2.4 GHz")),
        ("wifi-bridge", radio("5g", "Wi-Fi 5 GHz")),
        ("bt-bridge", own("bt:hci0", "mship.bt", "Bluetooth", Both, "bluetooth", "bluetooth-active-symbolic").control("bt", None)),
        ("usb", own("usb:host", "mship.usb", "USB devices", Both, "usb", "media-removable-symbolic").needs_guest().control("usb", None)),
        ("modem", own("modem:0", "mship.modem", "Mobile network (SIM, calls, data)", Both, "cellular", "network-cellular-symbolic").version("1.1").control("modem", None)),
        ("gnss", own("gnss:0", "mship.gnss", "Location (GPS)", In, "location", "find-location-symbolic").control("gnss", None)),
        ("nfc", own("nfc:0", "mship.nfc", "NFC", Both, "nfc", "nfc-symbolic").control("nfc", None)),
        ("camera", own("camera:all", "mship.camera", "Cameras", In, "cameras", "camera-photo-symbolic").control("camera", None)),
        ("fingerprint", own("fingerprint:0", "mship.fingerprint", "Fingerprint reader", In, "fingerprint", "auth-fingerprint-symbolic").control("fingerprint", None)),
        ("audio", sound("audio:speaker", "Speaker", Out, "speaker", "audio-speakers-symbolic")),
        ("audio", sound("audio:earpiece", "Earpiece", Out, "earpiece", "call-start-symbolic")),
        ("audio", sound("audio:headset", "Headset (3.5 mm jack)", Both, "headset", "audio-headset-symbolic")),
        ("audio", sound("audio:mic", "Microphones", In, "microphone", "audio-input-microphone-symbolic")),
    ]
}

/// mothershipd's grouping and order: screen groups first, then by label.
fn groups(handles: &[HandleInfo]) -> Vec<GroupInfo> {
    let mut by: BTreeMap<&str, Vec<&Handle>> = BTreeMap::new();
    for h in handles.iter().map(|i| &i.handle) {
        if let Some(g) = &h.group {
            by.entry(g).or_default().push(h);
        }
    }
    let mut out: Vec<GroupInfo> = by
        .into_iter()
        .map(|(name, hs)| {
            let main = hs.iter().find(|h| name.starts_with(h.class())).copied().unwrap_or(hs[0]);
            GroupInfo {
                name: name.into(),
                label: main.label.clone(),
                icon: main.icon.clone(),
                lend: main.lend,
                needs_guest: hs.iter().any(|h| h.needs_guest),
                summary: match hs.iter().filter_map(|h| h.wake.as_ref()).find(|w| !w.works) {
                    Some(w) => format!("{} · can't wake the sleeping phone: {}", main.summary(), w.why),
                    None => main.summary(),
                },
                handles: hs.iter().map(|h| h.id.clone()).collect(),
                present: hs.iter().any(|h| h.present),
            }
        })
        .collect();
    out.sort_by_key(|g| (g.lend != Lend::WhileShown, g.label.to_lowercase()));
    out
}

/// The slots of a VM's vm.json: PixelOS is a phone's Android, Sailfish a phone's Linux, everything else a desktop.
pub(super) fn vm_json(id: &str) -> Value {
    let desktop = ["display", "touch", "gpu", "net-shared", "battery", "camera", "vibrator"];
    let phone = ["display-power", "keys", "wifi", "bt", "usb", "modem", "audio", "gnss", "sensors", "nfc", "fingerprint", "alarm"];
    let (platform, slots): (&str, Vec<&str>) = match id {
        "pixelos" => ("cuttlefish-arm64", desktop.iter().chain(&phone).copied().collect()),
        "sailfish" => ("efi-virt-arm64", desktop.iter().chain(&["audio", "modem", "gnss"]).copied().collect()),
        _ => ("efi-virt-arm64", desktop.to_vec()),
    };
    let version = |c: &str| match c {
        "audio" => "1.2",
        "modem" | "touch" => "1.1",
        _ => "1.0",
    };
    let slots: BTreeMap<&str, Value> = slots.into_iter().map(|c| (c, json!({"contract": format!("mship.{c}"), "version": version(c)}))).collect();
    json!({"platform": {"id": platform, "version": "1.0"}, "slots": slots})
}

#[derive(Debug)]
pub(super) struct Hardware {
    pub(super) handles: Vec<HandleInfo>,
    pub(super) groups: Vec<GroupInfo>,
    /// group -> VM: what is not here is mothershipOS's
    assoc: BTreeMap<String, String>,
    /// group -> the VM that holds it now
    holders: BTreeMap<String, String>,
    lent_at: BTreeMap<String, f64>,
    /// a lend that failed: group -> (VM, why)
    refused: BTreeMap<String, (String, String)>,
    /// the VM whose screen was taken for the screen's being off
    resume: Option<String>,
}

impl Hardware {
    pub(super) fn new(bare: bool) -> Hardware {
        let port = device_json(bare);
        let handles: Vec<HandleInfo> = published().into_iter().map(|(service, h)| HandleInfo { service: service.into(), handle: h.by_port(&port) }).collect();
        let groups = groups(&handles);
        Hardware { handles, groups, assoc: BTreeMap::new(), holders: BTreeMap::new(), lent_at: BTreeMap::new(), refused: BTreeMap::new(), resume: None }
    }

    fn group(&self, name: &str) -> Option<&GroupInfo> {
        self.groups.iter().find(|g| g.name == name)
    }

    /// Ok(a warning, if any), or why this group can't go to this VM.
    fn may_lend(&self, group: &str, vm: &str) -> Result<Option<String>, String> {
        let Some(g) = self.group(group) else { return Err("its service isn't running".into()) };
        can_lend(g, self.handles.iter().map(|i| &i.handle), &vm_json(vm))
    }

    pub(super) fn holder(&self, group: &str) -> Option<&str> {
        self.holders.get(group).map(String::as_str)
    }

    fn screen_groups(&self) -> Vec<String> {
        self.groups.iter().filter(|g| g.lend == Lend::WhileShown).map(|g| g.name.clone()).collect()
    }
}

fn path(vm: &str) -> String {
    format!("{VMS}/{vm}")
}

impl Sim {
    /// A VM holds this group now.
    pub(super) fn lent(&self, group: &str) -> bool {
        self.hardware.holder(group).is_some()
    }

    /// Who had what when the simulation begins.
    pub(super) fn lend_at_start(&mut self) {
        if self.vms.iter().any(|v| v.id == "pixelos") {
            self.hardware.assoc = PHONE_VM.iter().map(|g| (g.to_string(), "pixelos".to_string())).collect();
        }
        for id in self.running() {
            self.lend_running(&id);
        }
        self.hardware.lent_at.values_mut().for_each(|t| *t = -SETTLE_S);
        self.later.retain(|(_, d)| !matches!(d, Do::Settled));
    }

    fn running(&self) -> Vec<String> {
        self.vms.iter().filter(|v| v.running).map(|v| v.id.clone()).collect()
    }

    fn assigned(&self, vm: &str) -> Vec<String> {
        self.hardware.assoc.iter().filter(|(_, o)| *o == vm).map(|(g, _)| g.clone()).collect()
    }

    /// Who lends the internet has the Wi-Fi uplink, as mship-net records it.
    fn uplink(&mut self) {
        let owner = self.hardware.holder("internet").map_or_else(|| "host".into(), |vm| format!("vm:{}", path(vm)));
        if self.hardware.holder("internet").is_some() || self.wifi.owner != "host" {
            self.wifi.owner = owner;
        }
    }

    /// `items` to the VM: what was refused, and why.
    fn give(&mut self, vm: &str, items: &[String]) -> Vec<(String, String)> {
        let mut refused = vec![];
        for item in items {
            match self.hardware.may_lend(item, vm) {
                Ok(_) => {
                    if self.hardware.holder(item) != Some(vm) {
                        self.hardware.lent_at.insert(item.clone(), self.now);
                        self.plan(self.now + SETTLE_S, Do::Settled);
                    }
                    self.hardware.holders.insert(item.clone(), vm.into());
                    self.hardware.refused.remove(item);
                }
                Err(why) => {
                    self.hardware.holders.remove(item);
                    self.hardware.refused.insert(item.clone(), (vm.into(), why.clone()));
                    refused.push((item.clone(), why));
                }
            }
        }
        self.uplink();
        refused
    }

    fn take(&mut self, items: &[String]) {
        for item in items {
            self.hardware.holders.remove(item);
            self.hardware.lent_at.remove(item);
        }
        self.uplink();
    }

    /// A VM that runs now gets what is assigned to it and doesn't wait for the screen.
    pub(super) fn lend_running(&mut self, vm: &str) {
        let items: Vec<String> = self
            .assigned(vm)
            .into_iter()
            .filter(|g| self.hardware.group(g).is_some_and(|g| g.lend == Lend::WhileRunning && g.present))
            .collect();
        self.give(vm, &items);
    }

    /// The VM gets what is assigned to it, the screen too if that is its own; on a PC it gives it back by itself. A message
    /// when it isn't on the phone's screen, as mothershipd says it.
    pub(super) fn show(&mut self, vm: &str) -> Option<String> {
        let (items, name) = (self.assigned(vm), self.name_of(vm));
        if items.iter().any(|g| g == "display")
            && let Some(v) = self.vms.iter_mut().find(|v| v.id == vm && (v.boots || v.busy == Some("starting")))
        {
            v.wanted = true;
            return Some(format!("{name} is still starting: it is shown with its first picture"));
        }
        if items.iter().any(|g| g == "display") {
            self.screen_off();
            self.later.retain(|(_, d)| !matches!(d, Do::ScreenBack(_)));
            self.plan(self.now + SHOWN_S, Do::ScreenBack(vm.into()));
        }
        self.give(vm, &items);
        if self.hardware.holder("display") == Some(vm) {
            // mothershipd wakes who is given the phone's own screen
            self.vms.iter_mut().filter(|v| v.id == vm).for_each(|v| v.asleep = false);
            return None;
        }
        if items.iter().any(|g| g == "display-ext") {
            return Some(format!("{name} shows once a monitor is connected"));
        }
        let owner = self.hardware.assoc.get("display").cloned().map_or_else(|| "no VM".into(), |o| self.name_of(&o));
        Some(format!("{name} isn't shown: the phone's screen is assigned to {owner}"))
    }

    fn name_of(&self, vm: &str) -> String {
        self.vms.iter().find(|v| v.id == vm).map_or_else(|| vm.into(), |v| v.name().into())
    }

    /// The screen and the volume keys are its own from now on, and it is shown, or will be.
    pub(super) fn screen(&mut self, vm: &str) -> Result<Option<String>, String> {
        self.assign("display", vm)?;
        if self.hardware.may_lend("buttons", vm).is_ok() {
            self.assign("buttons", vm)?;
        }
        let (name, v) = (self.name_of(vm), self.vms.iter().find(|v| v.id == vm));
        match v.map(|v| (v.running, v.busy)) {
            Some((true, _) | (_, Some("starting"))) => Ok(self.show(vm)),
            _ => Ok(Some(format!("{name} has the screen from its next start on"))),
        }
    }

    /// What goes with the screen comes back to mothershipOS.
    pub(super) fn screen_off(&mut self) {
        let items = self.hardware.screen_groups();
        self.take(&items);
    }

    /// A VM stops: back to mothershipOS, only what it holds.
    pub(super) fn release(&mut self, vm: &str) {
        let held: Vec<String> = self.hardware.holders.iter().filter(|(_, o)| *o == vm).map(|(g, _)| g.clone()).collect();
        self.take(&held);
        self.hardware.refused.retain(|_, (v, _)| v != vm);
    }

    pub(super) fn forget_assignments(&mut self, vm: &str) {
        self.release(vm);
        self.hardware.assoc.retain(|_, o| o != vm);
    }

    fn assign(&mut self, item: &str, owner: &str) -> Result<(), String> {
        let Some(group) = self.hardware.group(item).cloned() else {
            let all: Vec<&str> = self.hardware.groups.iter().map(|g| g.name.as_str()).collect();
            return Err(format!("no hardware group {item:?} (there are: {})", all.join(", ")));
        };
        let refuse = |why: &str| format!("{} can't go to {owner}: {why}", group.label);
        if owner != "host" {
            if !self.vms.iter().any(|v| v.id == owner) {
                return Err(refuse(&format!("no VM {}", path(owner))));
            }
            self.hardware.may_lend(item, owner).map_err(|why| refuse(&why))?;
        }
        self.hardware.refused.remove(item);
        if self.hardware.holder(item).is_some_and(|had| had != owner) {
            self.take(&[item.to_string()]);
        }
        if owner == "host" {
            self.hardware.assoc.remove(item);
            return Ok(());
        }
        self.hardware.assoc.insert(item.into(), owner.into());
        let running = self.vms.iter().any(|v| v.id == owner && v.running);
        if running && (group.lend != Lend::WhileShown || self.hardware.holder("display") == Some(owner)) {
            self.give(owner, &[item.to_string()]);
        }
        Ok(())
    }

    fn holders(&self) -> BTreeMap<String, String> {
        self.hardware.groups.iter().map(|g| (g.name.clone(), self.hardware.holder(&g.name).map_or_else(|| "host".into(), path))).collect()
    }

    fn assoc(&self) -> BTreeMap<String, String> {
        self.hardware.groups.iter().map(|g| (g.name.clone(), self.hardware.assoc.get(&g.name).cloned().unwrap_or_else(|| "host".into()))).collect()
    }

    /// How far each group a VM holds or is assigned has got.
    fn states(&self) -> BTreeMap<String, GroupState> {
        let hw = &self.hardware;
        let mut out = BTreeMap::new();
        for g in &hw.groups {
            let held = hw.holder(&g.name);
            let Some(vm) = held.or_else(|| hw.assoc.get(&g.name).map(String::as_str)) else { continue };
            let Some(v) = self.vms.iter().find(|v| v.id == vm) else { continue };
            let fit = hw.may_lend(&g.name, vm);
            let trouble = v.trouble.filter(|_| held.is_some() && g.name == "speaker");
            let settled = hw.lent_at.get(&g.name).is_none_or(|t| self.now >= t + SETTLE_S);
            let mut report = match (held, hw.refused.get(&g.name).filter(|r| r.0 == vm), &fit) {
                (Some(_), ..) if trouble.is_some() => Report::new(Progress::Lent, trouble.unwrap_or_default()),
                (Some(_), ..) => match g.name.as_str() {
                    "buttons" => Report::new(Progress::Unchecked, ""),
                    _ if !settled => Report::new(Progress::Lent, ""),
                    "speaker" | "earpiece" | "headset" | "microphone" => Report::new(Progress::Ready, "no app in the VM has used it yet"),
                    _ => Report::new(Progress::Working, ""),
                },
                (None, Some((_, why)), _) => Report::new(Progress::Refused, why),
                (None, None, Err(why)) => Report::new(Progress::Refused, why),
                (None, None, Ok(_)) if g.needs_guest && v.busy == Some("starting") => Report::new(Progress::Assigned, NO_GUEST_YET),
                (None, None, Ok(_)) => Report::new(Progress::Assigned, ""),
            };
            if report.why.is_empty()
                && report.state != Progress::Working
                && let Ok(Some(warning)) = fit
            {
                report.why = warning;
            }
            out.insert(g.name.clone(), GroupState { vm: vm.into(), report, trouble: trouble.is_some() });
        }
        out
    }

    pub(super) fn handover(&self) -> HandoverState {
        HandoverState { holders: self.holders(), assoc: self.assoc(), states: self.states() }
    }

    pub(super) fn handle_list(&self) -> HandleList {
        HandleList { handles: self.hardware.handles.clone(), groups: self.hardware.groups.clone() }
    }

    pub(super) fn hardware_op(&mut self, op: Op) -> Result<Value, String> {
        // mothershipd takes a name or the VM's folder
        let vm = |s: &Sim, v: &str| {
            let id = v.strip_prefix(VMS).map_or(v, |r| r.trim_matches('/')).to_string();
            if s.vms.iter().any(|x| x.id == id) { Ok(id) } else { Err("not a VM directory".to_string()) }
        };
        match op {
            Op::HandlesList => return to(self.handle_list()),
            Op::HandoverStatus => {}
            Op::HandoverStates => return to(self.states()),
            Op::HandoverAssoc => return to(self.assoc()),
            Op::HandoverGive { vm: v, items, when } => {
                let id = vm(self, &v)?;
                if items.is_empty() {
                    let items: Vec<String> = self
                        .assigned(&id)
                        .into_iter()
                        .filter(|g| when != Some(When::Running) || self.hardware.group(g).is_some_and(|g| g.lend == Lend::WhileRunning && !g.needs_guest))
                        .collect();
                    self.give(&id, &items);
                } else {
                    let refused = self.give(&id, &items);
                    if !refused.is_empty() {
                        return Err(refused.iter().map(|(g, w)| format!("{g}: {w}")).collect::<Vec<_>>().join("; "));
                    }
                }
            }
            Op::HandoverTake { items } => {
                let items = if items.is_empty() { self.hardware.groups.iter().map(|g| g.name.clone()).collect() } else { items };
                self.take(&items);
            }
            Op::HandoverRelease { vm: v } => {
                let id = vm(self, &v)?;
                self.release(&id);
            }
            Op::HandoverToggle => {
                if self.lent("display") {
                    self.screen_off();
                } else if let Some(first) = self.running().first().cloned() {
                    let items = self.assigned(&first);
                    self.give(&first, &items);
                }
            }
            Op::HandoverScreen { on: false } => {
                self.hardware.resume = self.hardware.holder("display").map(String::from);
                if self.hardware.resume.is_some() {
                    self.take(&["display".into()]);
                }
            }
            Op::HandoverScreen { on: true } => {
                if let Some(id) = self.hardware.resume.take() {
                    self.give(&id, &["display".into()]);
                }
            }
            Op::HandoverAssign { item, owner } => self.assign(&item, &owner)?,
            _ => return Err("not a request about the hardware".into()),
        }
        to(self.holders())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;
    use crate::sim::answers::{ask, of, wait};

    fn assign(item: &str, owner: &str) -> Op {
        Op::HandoverAssign { item: item.into(), owner: owner.into() }
    }

    fn state(s: &mut Sim, now: f64) -> HandoverState {
        let holders = of(ask(s, now, Op::HandoverStatus).unwrap());
        let assoc = of(ask(s, now, Op::HandoverAssoc).unwrap());
        let states = of(ask(s, now, Op::HandoverStates).unwrap());
        HandoverState { holders, assoc, states }
    }

    #[test]
    fn a_phone_with_everything_and_a_bare_one() {
        let list = |scene: &str| -> HandleList { of(ask(&mut Sim::new(scene), 0.0, Op::HandlesList).unwrap()) };
        let full = list("3");
        for h in &full.handles {
            h.handle.check().unwrap();
        }
        assert!(full.groups.iter().all(|g| g.present), "{:?}", full.groups);
        assert_eq!(full.groups[0].name, "display");
        let bare = list("bare");
        let gone: Vec<&str> = bare.groups.iter().filter(|g| !g.present).map(|g| g.name.as_str()).collect();
        assert_eq!(gone, ["bluetooth", "cameras", "display-ext", "fingerprint", "headset", "location", "cellular", "nfc"]);
        assert!(bare.groups[0].summary.contains("can't wake"));
        let mut s = Sim::new("bare");
        s.poll(0.0);
        assert_eq!(ask(&mut s, 1.0, assign("nfc", "pixelos")).unwrap(), Err("NFC can't go to pixelos: this phone has no NFC chip".into()));
    }

    #[test]
    fn what_is_assigned_is_lent_and_taken_back() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let st = state(&mut s, 1.0);
        assert_eq!(st.holders["speaker"], path("pixelos"));
        assert_eq!((st.holders["display"].as_str(), st.assoc["display"].as_str()), ("host", "pixelos"));
        assert_eq!((st.states["speaker"].report.state, st.states["display"].report.state), (Progress::Ready, Progress::Assigned));
        assert!(!s.lent("bluetooth"));
        assert!(ask(&mut s, 2.0, assign("bluetooth", "pixelos")).unwrap().is_ok());
        assert_eq!(state(&mut s, 2.0).states["bluetooth"].report.state, Progress::Lent);
        assert_eq!(state(&mut s, 2.0 + SETTLE_S).states["bluetooth"].report.state, Progress::Working);
        assert!(!of::<mship_core::status::BtStatus>(ask(&mut s, 5.0, Op::BtStatus).unwrap()).present);

        assert!(ask(&mut s, 5.0, assign("internet", "pixelos")).unwrap().is_ok());
        assert_eq!(wait(&mut s, 5.0, Op::WifiScan).0, Err("Wi-Fi is lent to PixelOS; take it back first".into()));
        assert!(ask(&mut s, 9.0, Op::HandoverTake { items: vec!["internet".into()] }).unwrap().is_ok());
        assert!(wait(&mut s, 9.0, Op::WifiScan).0.is_ok());

        let no = ask(&mut s, 20.0, assign("speaker", "ubuntu")).unwrap().unwrap_err();
        assert_eq!(no, "Speaker can't go to ubuntu: the VM has no place for it (no mship.audio slot in its vm.json)");
        assert!(ask(&mut s, 20.0, assign("nonsense", "host")).unwrap().unwrap_err().starts_with("no hardware group"));
        assert!(ask(&mut s, 20.0, assign("speaker", "host")).unwrap().is_ok());
        let st = state(&mut s, 20.0);
        assert_eq!((st.holders["speaker"].as_str(), st.assoc["speaker"].as_str()), ("host", "host"));
        assert!(ask(&mut s, 21.0, Op::VmStop { vm: "pixelos".into() }).unwrap().is_ok());
        s.poll(30.0);
        assert!(state(&mut s, 30.0).holders.values().all(|h| h == "host"));
    }

    #[test]
    fn a_guest_without_its_driver_is_told_in_the_states() {
        let mut s = Sim::new("states");
        s.poll(0.0);
        let st = state(&mut s, 1.0);
        assert_eq!(st.troubles("pixelos"), [("speaker", "its sound stopped: nothing in the VM answers")]);
    }
}
