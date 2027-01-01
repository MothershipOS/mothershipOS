//! What the checks look at, read once per run. Everything comes from [`Ctx`], so a test can make any phone.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use mship_core::handle::Handle;
use mship_core::manifest::{self, Manifest};
use mship_core::{device, programs};
use serde_json::Value;

use crate::Found;
use crate::list::{CHECKS, For, Need};

pub const VMS: &str = "/var/lib/mothership/vms";
/// what the user assigned: {"group": "<vm dir>" | "host"} (mothershipd's handover)
pub const ASSIGNED: &str = "/var/lib/mothership/config/hardware.json";
/// the user the session and the VMs run as
pub const USER: &str = "mship";

/// An installed VM.
#[derive(Debug, Clone)]
pub struct Vm {
    /// its folder's name
    pub id: String,
    pub path: PathBuf,
    pub manifest: Result<Manifest, String>,
    /// the hardware groups the user or its vm.json gives it
    pub groups: BTreeSet<String>,
}

impl Vm {
    pub fn contracts(&self) -> BTreeSet<String> {
        let Ok(m) = &self.manifest else { return BTreeSet::new() };
        let slots = m.data.get("slots").and_then(Value::as_object);
        slots.into_iter().flat_map(|s| s.values()).filter_map(|s| s["contract"].as_str()).map(String::from).collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unit {
    pub load: String,
    pub active: String,
    pub sub: String,
    pub result: String,
    pub condition: bool,
    /// it was started since boot
    pub ran: bool,
    pub oneshot: bool,
}

/// The phone's parts as mship_core::device finds them.
#[derive(Debug, Clone, Default)]
pub struct Parts {
    pub panel: Option<String>,
    pub backlight: Option<String>,
    pub touchscreen: Option<String>,
    pub volume_keys: bool,
    pub power_key: bool,
    pub home_key: Option<String>,
    pub battery: Option<String>,
    pub wifi: Option<String>,
    pub vibrator: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Ctx {
    root: PathBuf,
    /// the running phone (else a folder made to look like one)
    pub live: bool,
    pub vms: Vec<Vm>,
    pub device: Value,
    pub parts: Parts,
    pub handles: Vec<Handle>,
    /// None: systemd didn't answer
    pub units: Option<BTreeMap<String, Unit>>,
    /// failed units of mothershipOS and its port
    pub failed: Vec<String>,
    /// the device services' answers to "status", by socket name
    pub status: BTreeMap<String, Value>,
    user: Option<User>,
}

#[derive(Debug, Clone, Default)]
struct User {
    uid: u32,
    gid: u32,
    /// (name, gid)
    groups: Vec<(String, u32)>,
}

/// The device services asked for their status.
const ASKED: &[&str] = &["modem", "gnss", "camera", "sensors", "fingerprint", "nfc"];

impl Ctx {
    pub fn live() -> Self {
        let mut c = Self::at_root("/");
        c.live = true;
        c.parts = Parts {
            panel: device::panel().map(|p| p.output),
            backlight: device::backlight().filter(|p| p.exists()).map(|p| p.display().to_string()),
            touchscreen: device::touchscreen().map(|t| t.name),
            volume_keys: !device::volume_keys().is_empty(),
            power_key: !device::power_keys().is_empty(),
            home_key: device::home_key_name().filter(|_| device::home_keys().iter().all(|k| device::inputs().iter().any(|i| i.has_key(*k)))),
            battery: device::power_supply("Battery").map(|p| p.display().to_string()),
            wifi: device::wifi_iface(),
            vibrator: device::vibrator().map(|v| v.name),
        };
        c.handles = mship_core::handle::discover().into_iter().map(|(_, _, h)| h).collect();
        // systemd and the services answer side by side: a hung one costs its own timeout only
        std::thread::scope(|s| {
            let units = s.spawn(units);
            let failed = s.spawn(failed);
            let asked: Vec<_> = ASKED.iter().map(|n| (*n, s.spawn(|| ask(n)))).collect();
            c.units = units.join().ok().flatten();
            c.failed = failed.join().unwrap_or_default();
            c.status = asked.into_iter().filter_map(|(n, t)| Some((n.to_string(), t.join().ok().flatten()?))).collect();
        });
        c
    }

    /// What the files under `root` tell; the rest (parts, handles, units) empty.
    pub fn at_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let mut c = Self { root, ..Self::default() };
        c.device = c.json(device::CONF).unwrap_or(Value::Null);
        c.user = c.read_user();
        let assigned = c.json(ASSIGNED).unwrap_or(Value::Null);
        let mut dirs: Vec<PathBuf> =
            std::fs::read_dir(c.at(VMS)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| manifest::is_vm_dir(p)).collect();
        dirs.sort();
        c.vms = dirs
            .into_iter()
            .map(|path| {
                let id = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let manifest = manifest::load(&path).map_err(|e| e.0);
                let mut groups: BTreeSet<String> = manifest.as_ref().map(|m| m.lent_groups().into_iter().collect()).unwrap_or_default();
                for (g, to) in assigned.as_object().into_iter().flatten() {
                    // the user's assignment (a VM folder's path or name) replaces the package's
                    let mine = to.as_str().is_some_and(|t| Path::new(t).file_name().is_some_and(|n| n == id.as_str()));
                    if mine { groups.insert(g.clone()) } else { groups.remove(g) };
                }
                Vm { id, path, manifest, groups }
            })
            .collect();
        c
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A phone path in this context.
    pub fn at(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    /// A path of this context as the phone names it.
    pub fn shown(&self, p: &Path) -> String {
        p.strip_prefix(&self.root).map_or_else(|_| p.display().to_string(), |r| format!("/{}", r.display()))
    }

    pub fn text(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.at(path)).ok()
    }

    pub fn json(&self, path: &str) -> Option<Value> {
        serde_json::from_str(&self.text(path)?).ok()
    }

    /// The names in a folder.
    pub fn names(&self, dir: &str) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(self.at(dir)).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// The hardware isn't on this phone: its port says so (device.json `hardware`: false, or why), or its service.
    pub fn not_here(&self, hardware: &str) -> Option<Found> {
        match &self.device["hardware"][hardware] {
            Value::Bool(false) => return Some(Found::absent("this phone doesn't have it")),
            Value::String(why) => return Some(Found::absent(why)),
            _ => {}
        }
        let mine: Vec<&Handle> = self.handles.iter().filter(|h| h.group.as_deref() == Some(hardware) || h.contract == format!("mship.{hardware}")).collect();
        (!mine.is_empty() && mine.iter().all(|h| !h.present) && self.device["hardware"][hardware] != Value::Bool(true))
            .then(|| Found::absent("its service found none on this phone"))
    }

    /// The port says the phone has it.
    pub fn declared(&self, hardware: &str) -> bool {
        self.device["hardware"][hardware] == Value::Bool(true)
    }

    /// The installed VMs a check matters to.
    pub fn asking(&self, w: &For) -> Vec<String> {
        let ids = |f: &dyn Fn(&Vm) -> bool| self.vms.iter().filter(|v| f(v)).map(|v| v.id.clone()).collect();
        match w {
            For::Every => vec![],
            For::Slot(contract) => ids(&|v| v.contracts().contains(*contract)),
            For::Given(groups) => ids(&|v| groups.iter().any(|g| v.groups.contains(*g))),
        }
    }

    pub fn uid(&self) -> Option<u32> {
        self.user.as_ref().map(|u| u.uid)
    }

    pub fn gid(&self) -> Option<u32> {
        self.user.as_ref().map(|u| u.gid)
    }

    pub fn in_group(&self, g: &str) -> bool {
        self.user.as_ref().is_some_and(|u| u.groups.iter().any(|(n, _)| n == g))
    }

    /// May the session user read and write this?
    pub fn usable(&self, m: &std::fs::Metadata) -> bool {
        let Some(u) = &self.user else { return false };
        let bits = if m.uid() == u.uid {
            m.mode() >> 6
        } else if m.gid() == u.gid || u.groups.iter().any(|(_, g)| *g == m.gid()) {
            m.mode() >> 3
        } else {
            m.mode()
        };
        bits & 6 == 6
    }

    fn read_user(&self) -> Option<User> {
        let passwd = self.text("/etc/passwd")?;
        let f: Vec<&str> = passwd.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|f| f.first() == Some(&USER) && f.len() > 3)?;
        let (uid, gid) = (f[2].parse().ok()?, f[3].parse().ok()?);
        let groups = self.text("/etc/group").unwrap_or_default().lines().filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            let id: u32 = f.get(2)?.parse().ok()?;
            (id == gid || f.get(3)?.split(',').any(|u| u == USER)).then(|| (f[0].to_string(), id))
        }).collect();
        Some(User { uid, gid, groups })
    }
}

fn ask(service: &str) -> Option<Value> {
    let sock = format!("/run/mothership/{service}.sock");
    if !Path::new(&sock).exists() {
        return None;
    }
    let r = mship_core::ctl::request(&sock, "status", std::time::Duration::from_millis(1500)).ok()?;
    serde_json::from_str(&r).ok()
}

/// systemctl's answer; a hung systemd costs 3 s.
fn systemctl(args: &[&str]) -> Option<String> {
    programs::find("timeout")?;
    let mut a = vec!["3", "systemctl"];
    a.extend(args);
    let r = mship_host::util::run("timeout", &a);
    r.ok().then_some(r.stdout)
}

fn units() -> Option<BTreeMap<String, Unit>> {
    let mut a = vec!["show", "--property=Id,LoadState,ActiveState,SubState,Result,ConditionResult,Type,ActiveEnterTimestampMonotonic,InactiveEnterTimestampMonotonic"];
    a.extend(CHECKS.iter().filter_map(|k| if let Need::Unit(u) = k.need { Some(u) } else { None }));
    Some(parse_units(&systemctl(&a)?))
}

/// `systemctl show` of several units: blocks of NAME=value, separated by empty lines.
pub fn parse_units(out: &str) -> BTreeMap<String, Unit> {
    out.split("\n\n")
        .filter_map(|b| {
            let p: BTreeMap<&str, &str> = b.lines().filter_map(|l| l.split_once('=')).collect();
            let s = |k: &str| p.get(k).copied().unwrap_or_default().to_string();
            let ran = ["ActiveEnterTimestampMonotonic", "InactiveEnterTimestampMonotonic"].iter().any(|k| !matches!(s(k).as_str(), "" | "0"));
            Some((p.get("Id")?.to_string(), Unit { load: s("LoadState"), active: s("ActiveState"), sub: s("SubState"), result: s("Result"), condition: s("ConditionResult") != "no", ran, oneshot: s("Type") == "oneshot" }))
        })
        .collect()
}

fn failed() -> Vec<String> {
    let out = systemctl(&["list-units", "--state=failed", "--all", "--plain", "--no-legend", "mship*", "mothership*", "seatd.service", "NetworkManager.service", "bluetooth.service"]).unwrap_or_default();
    out.lines().filter_map(|l| l.split_whitespace().next()).map(String::from).collect()
}
