//! The simulated VM store: `store.*`, by the rules and with the words of mothershipd's store.rs (and of the curl it runs).
//! No address really answers; one whose host ends in `.invalid` behaves like one that can't be reached.

use std::collections::BTreeMap;

use mship_core::api::{Op, StoreJob, StoreList, StoreStatus, StoreVm};
use serde_json::Value;

use super::{Do, Sim, Vm, to};

const URL: &str = "https://store.example";
const DOWNLOAD_S: f64 = 8.0;
const UNPACK_S: f64 = 3.0;
/// this far into its download the broken package's connection ends
const BREAKS: f64 = 0.6;
const FREE_GB: u64 = 64;
/// when the simulation begins: 2027-01-02 12:00 UTC
const EPOCH: u64 = 1_798_891_200;

/// (id, name, version, the one before, summary, description, MB)
type Entry = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str, u64);

const CATALOG: &[Entry] = &[
    ("pixelos", "PixelOS", "16.0", "15.2", "Android for phones", "Android without accounts you have to have. Calls, messages and cameras work when the phone gives them to it.", 1900),
    ("ubuntu", "Ubuntu", "26.04", "24.04", "A desktop in your pocket", "The GNOME desktop for an external screen, keyboard and mouse.", 2600),
    ("sailfish", "Sailfish OS", "5.1", "5.0", "Gestures and cards", "A Linux phone system that is worked with gestures.\n\nRunning apps are cards on the home screen. Swipe from an edge to move between them.\n\nAndroid apps don't run in it.", 900),
    ("debian", "Debian", "13.1", "12.9", "The universal system", "A plain Debian with a phone shell: everything of its archive, nothing you didn't ask for.", 700),
    ("postmarket", "postmarketOS", "26.06", "25.12", "A small Linux for phones", "Alpine with a phone's interface. Its disk is made on the phone, which needs qemu-img.", 500),
    ("alpine", "Alpine", "3.23", "3.22", "Small, for the terminal", "No screen of its own: you work in it over SSH.", 300),
];
/// the download that breaks
const BROKEN: &str = "alpine";

#[derive(Debug, Clone)]
struct Job {
    name: String,
    version: String,
    since: f64,
    size: u64,
}

#[derive(Debug)]
pub(super) struct Store {
    url: String,
    offline: bool,
    many: bool,
    /// when the list was last read (unix); 0: not yet
    checked: u64,
    /// what was read then: id -> version
    available: BTreeMap<String, String>,
    jobs: BTreeMap<String, Job>,
    /// id -> why its install failed
    failed: BTreeMap<String, String>,
    /// VMs installed here, with the version they got
    installed: BTreeMap<String, String>,
}

fn version_of(id: &str, old: bool) -> &'static str {
    CATALOG.iter().find(|e| e.0 == id).map_or("", |e| if old { e.3 } else { e.2 })
}

impl Store {
    pub(super) fn new(offline: bool, many: bool) -> Store {
        let mut s = Store {
            url: URL.into(),
            offline,
            many,
            checked: 0,
            available: BTreeMap::new(),
            jobs: BTreeMap::new(),
            failed: BTreeMap::new(),
            installed: BTreeMap::new(),
        };
        // mothershipd reads the list a minute after it starts
        if !offline {
            s.remember(0.0, &s.entries());
        }
        s
    }

    fn entries(&self) -> Vec<StoreVm> {
        let vm = |id: &str, name: &str, version: &str, summary: &str, description: &str, mb: u64| StoreVm {
            id: id.into(),
            name: name.into(),
            version: version.into(),
            summary: summary.into(),
            description: description.into(),
            size: mb << 20,
            sha256: format!("{:064x}", mb),
            icon: None,
            missing: if id == "postmarket" { vec!["qemu-img".into()] } else { vec![] },
        };
        let mut list: Vec<StoreVm> = CATALOG.iter().map(|&(id, name, version, _, summary, description, mb)| vm(id, name, version, summary, description, mb)).collect();
        if self.many {
            list.push(vm("workstation", "Workstation with everything", "2.0", "Every tool there is, and the space they take", "Large: it needs 120 GB to install.", 40_000));
            list.extend((list.len()..40).map(|i| {
                let name = format!("Lab system {:02}", i + 1);
                // a store may not know a size, and a picture may not be one
                let mb = if i == 8 { 0 } else { 200 + 37 * i as u64 };
                let mut e = vm(&format!("lab-{:02}", i + 1), &name, "1.0", "One of many, to see a long list", "An example entry.", mb);
                e.icon = (i == 9).then(|| "/var/cache/mothership/store/missing.png".into());
                e
            }));
        }
        list
    }

    fn remember(&mut self, now: f64, list: &[StoreVm]) {
        self.checked = EPOCH + now as u64;
        self.available = list.iter().map(|v| (v.id.clone(), v.version.clone())).collect();
    }

    /// The store's index, or what curl says instead.
    fn read(&mut self, now: f64) -> Result<Vec<StoreVm>, String> {
        let host = self.url.split("//").nth(1).unwrap_or_default().split(['/', ':']).next().unwrap_or_default();
        if self.offline || host.ends_with(".invalid") {
            return Err(format!("(6) Could not resolve host: {host}"));
        }
        let list = self.entries();
        self.remember(now, &list);
        Ok(list)
    }

    /// Is an install of it going on?
    pub(super) fn installing(&self, id: &str) -> bool {
        self.jobs.contains_key(id)
    }

    /// A removed VM's failed install is no longer shown.
    pub(super) fn forget(&mut self, id: &str) {
        self.failed.remove(id);
        self.installed.remove(id);
    }

    /// `vms`: what is on the phone, and whether the store has something newer for each
    fn status(&self, now: f64, vms: &[Vm]) -> StoreStatus {
        let going = self.jobs.iter().map(|(id, j)| {
            let gone = now - j.since;
            let loading = gone < DOWNLOAD_S;
            let job = StoreJob {
                phase: if loading { "downloading" } else { "installing" }.into(),
                done: if loading { (j.size as f64 * (gone / DOWNLOAD_S)) as u64 } else { 0 },
                total: if loading { j.size } else { 0 },
                detail: match () {
                    _ if loading => String::new(),
                    _ if gone < DOWNLOAD_S + 1.0 => "unpacking".into(),
                    _ => format!("making {}'s disk", j.name),
                },
            };
            (id.clone(), job)
        });
        let over = self.failed.iter().map(|(id, why)| (id.clone(), StoreJob { phase: "failed".into(), done: 0, total: 0, detail: why.clone() }));
        let installed: BTreeMap<String, String> = vms
            .iter()
            .map(|v| {
                let version = self.installed.get(&v.id).cloned().unwrap_or_else(|| version_of(&v.id, v.update).into());
                (v.id.clone(), version)
            })
            .collect();
        let updates = vms.iter().filter(|v| v.update && self.available.contains_key(&v.id)).map(|v| v.id.clone()).collect();
        StoreStatus { url: self.url.clone(), jobs: going.chain(over).collect(), installed, available: self.available.clone(), updates, checked: self.checked }
    }
}

/// As mothershipd takes an address.
fn valid_url(u: &str) -> bool {
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    rest.is_some_and(|r| {
        !r.is_empty() && r.len() < 256 && r.chars().all(|c| c.is_ascii_alphanumeric() || "-._~:/[]%".contains(c)) && !r.starts_with('/')
    })
}

impl Sim {
    pub(super) fn store_status(&self) -> StoreStatus {
        self.store.status(self.now, &self.vms)
    }

    /// The download's size, for what a VM takes on disk.
    pub(super) fn store_mb(&self, id: &str) -> Option<u64> {
        self.store.entries().iter().find(|v| v.id == id).map(|v| v.size >> 20)
    }

    fn store_install(&mut self, id: &str) -> Result<(), String> {
        if let Some(busy) = self.vms.iter().find(|v| v.id == id).and_then(|v| v.busy) {
            return Err(format!("{id} is {busy}"));
        }
        if id.is_empty() || id.len() > 64 || id.starts_with('-') || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err("not a store VM id".into());
        }
        if self.store.installing(id) {
            return Err(format!("{id} is being installed already"));
        }
        if self.vms.iter().any(|v| v.id == id && v.running) {
            return Err(format!("{id} is running: stop it first"));
        }
        let Some(vm) = self.store.read(self.now)?.into_iter().find(|v| v.id == id) else { return Err(format!("the store has no {id}")) };
        if !vm.missing.is_empty() {
            return Err(format!("{} can't be installed: missing on the phone: {}", vm.name, vm.missing.join(", ")));
        }
        let need = vm.size.saturating_mul(3);
        if need > FREE_GB << 30 {
            return Err(format!("not enough space: {id} needs about {} GB free", need.div_ceil(1 << 30)));
        }
        self.store.failed.remove(id);
        self.store.jobs.insert(id.into(), Job { name: vm.name, version: vm.version, since: self.now, size: vm.size });
        let takes = if id == BROKEN { DOWNLOAD_S * BREAKS } else { DOWNLOAD_S + UNPACK_S };
        self.plan(self.now + takes, Do::Installed(id.into()));
        Ok(())
    }

    /// An install is over.
    pub(super) fn installed(&mut self, id: String) {
        let Some(job) = self.store.jobs.remove(&id) else { return };
        if id == BROKEN {
            let left = job.size - (job.size as f64 * BREAKS) as u64;
            self.store.failed.insert(id, format!("download failed: (18) transfer closed with {left} bytes remaining to read"));
            return;
        }
        self.store.installed.insert(id.clone(), job.version);
        match self.vms.iter_mut().find(|v| v.id == id) {
            Some(v) => v.update = false,
            None => self.vms.push(Vm::new(&id, &job.name)),
        }
    }

    pub(super) fn store_op(&mut self, op: Op) -> Result<Value, String> {
        match op {
            Op::StoreStatus => {}
            Op::StoreList => {
                let (vms, error) = match self.store.read(self.now) {
                    Ok(vms) => (vms, None),
                    Err(e) => (vec![], Some(e)),
                };
                return to(StoreList { url: self.store.url.clone(), vms, error });
            }
            Op::StoreSet { url } => {
                let url = url.trim().trim_end_matches('/');
                if !url.is_empty() && !valid_url(url) {
                    return Err("the store's address: http://host[:port] or https://host[:port], optionally with a path".into());
                }
                self.store.url = if url.is_empty() { URL } else { url }.into();
            }
            Op::StoreInstall { vm } => self.store_install(&vm)?,
            _ => return Err("not a request about the store".into()),
        }
        to(self.store_status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;
    use crate::sim::answers::{ask, of};

    fn status(s: &mut Sim, now: f64) -> StoreStatus {
        of(ask(s, now, Op::StoreStatus).unwrap())
    }

    fn install(s: &mut Sim, now: f64, id: &str) -> Result<Value, String> {
        ask(s, now, Op::StoreInstall { vm: id.into() }).unwrap()
    }

    #[test]
    fn the_list_has_its_details_and_the_status_its_updates() {
        let mut s = Sim::new("states");
        s.poll(0.0);
        let list: StoreList = of(ask(&mut s, 1.0, Op::StoreList).unwrap());
        assert!(list.error.is_none() && list.vms.iter().all(|v| !v.description.is_empty() && v.size > 0 && v.sha256.len() == 64));
        let st = status(&mut s, 2.0);
        assert_eq!((st.updates, st.installed["sailfish"].as_str(), st.available["sailfish"].as_str()), (vec!["sailfish".to_string()], "5.0", "5.1"));
        assert_eq!(of::<StoreList>(ask(&mut Sim::new("many"), 0.0, Op::StoreList).unwrap()).vms.len(), 40);
    }

    #[test]
    fn an_install_runs_to_the_end_and_a_broken_one_stays_failed() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        assert!(install(&mut s, 0.0, "debian").is_ok());
        assert_eq!(install(&mut s, 0.0, "debian"), Err("debian is being installed already".into()));
        assert!(install(&mut s, 0.0, "alpine").is_ok());
        let percent: Vec<u64> = [2.0, 4.0, 7.9].iter().map(|&t| { let j = status(&mut s, t).jobs["debian"].clone(); j.done * 100 / j.total }).collect();
        assert_eq!(percent, [25, 50, 98]);
        let broken = status(&mut s, 7.9).jobs["alpine"].clone();
        assert!(broken.phase == "failed" && broken.detail.starts_with("download failed: (18)"), "{broken:?}");
        assert_eq!(status(&mut s, 8.5).jobs["debian"].detail, "unpacking");
        let st = status(&mut s, 12.0);
        assert_eq!((st.jobs.len(), st.installed["debian"].as_str()), (1, "13.1"));
        assert!(install(&mut s, 13.0, "alpine").is_ok(), "it can be tried again");
        assert_eq!(status(&mut s, 13.0).jobs["alpine"].phase, "downloading");
    }

    #[test]
    fn what_is_being_installed_is_left_alone() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        assert!(install(&mut s, 0.0, "sailfish").is_ok());
        for op in [Op::VmStart { vm: "sailfish".into() }, Op::VmRemove { vm: "sailfish".into() }, Op::VmRepair { vm: "sailfish".into() }] {
            assert_eq!(ask(&mut s, 1.0, op).unwrap(), Err("sailfish is being installed".into()));
        }
        assert_eq!(install(&mut s, 2.0, "pixelos"), Err("pixelos is running: stop it first".into()));
        assert_eq!(install(&mut s, 2.0, "postmarket"), Err("postmarketOS can't be installed: missing on the phone: qemu-img".into()));
        assert_eq!(install(&mut s, 2.0, "nothing"), Err("the store has no nothing".into()));
        assert_eq!(install(&mut s, 2.0, "../x"), Err("not a store VM id".into()));
        let mut many = Sim::new("many");
        assert_eq!(install(&mut many, 0.0, "workstation"), Err("not enough space: workstation needs about 118 GB free".into()));
    }

    #[test]
    fn a_store_that_cannot_be_reached_says_so() {
        let mut s = Sim::new("offline");
        s.poll(0.0);
        let list: StoreList = of(ask(&mut s, 1.0, Op::StoreList).unwrap());
        assert_eq!((list.vms.len(), list.error.as_deref()), (0, Some("(6) Could not resolve host: store.example")));
        let st = status(&mut s, 1.0);
        assert!(st.checked == 0 && st.available.is_empty() && st.updates.is_empty());
        assert!(install(&mut s, 2.0, "debian").is_err());

        let mut s = Sim::new("3");
        s.poll(0.0);
        let set = |url: &str| Op::StoreSet { url: url.into() };
        assert!(ask(&mut s, 1.0, set("ftp://x")).unwrap().is_err());
        let st: StoreStatus = of(ask(&mut s, 1.0, set(" https://vms.invalid/ ")).unwrap());
        assert_eq!(st.url, "https://vms.invalid");
        assert!(of::<StoreList>(ask(&mut s, 2.0, Op::StoreList).unwrap()).error.is_some());
        assert_eq!(of::<StoreStatus>(ask(&mut s, 3.0, set("")).unwrap()).url, URL);
    }
}
