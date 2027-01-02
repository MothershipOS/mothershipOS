//! VM lifecycle: the VMs on the phone, starting them (their launcher, as the session user in the session's
//! environment; only what is as its package made it: mship_core::installed), stopping them (cleanly: woken first if asleep, then the guest's own power-off) and showing them.
//! A VM's network cards (blank taps, the same for every VM of its platform: mship_core::vmnet) are made before its
//! launcher starts and removed once it has stopped, however it stopped; the handles' services fill them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mship_core::api::{ShowResult, VmInfo, VmList, WakeReason};
use mship_core::{device, installed, vmconf};
use mship_host::util::{Error, Result, fail, load_value};
use mship_host::{vm, vmnet as hvmnet};

use crate::handover::Handover;
use crate::pool::Pool;
use crate::power::Power;
use crate::session;

/// runs a VM from its vm.json (its package can bring another: vm.json "launcher")
const VM_LAUNCHER: &str = "/usr/local/bin/mship-launch";
/// "starting" lasts until the VM runs, or this long when it never does
const STARTING: Duration = Duration::from_secs(20);

/// What is being done to a VM, and which time: whoever waits for the end of one start must not end what came after it.
#[derive(Default)]
struct Busy {
    vms: BTreeMap<String, (u64, String)>,
    count: u64,
}

impl Busy {
    fn what(&self, vm: &str) -> Option<&String> {
        self.vms.get(vm).map(|b| &b.1)
    }

    fn set(&mut self, vm: &str, what: &str) -> u64 {
        self.count += 1;
        self.vms.insert(vm.into(), (self.count, what.into()));
        self.count
    }

    fn end(&mut self, vm: &str) {
        self.vms.remove(vm);
    }

    /// `f`, unless something is being done to `vm` (nothing can begin before `f` is done: the caller has the lock).
    fn if_idle(&self, vm: &str, f: impl FnOnce()) -> bool {
        let idle = self.what(vm).is_none();
        if idle {
            f();
        }
        idle
    }

    /// End it if it is still `this` one.
    fn end_this(&mut self, vm: &str, this: u64) -> bool {
        let is = self.vms.get(vm).is_some_and(|b| b.0 == this);
        if is {
            self.end(vm);
        }
        is
    }
}

/// Wait for `ok`, at most `long`.
fn until(long: Duration, ok: impl Fn() -> bool) {
    let end = Instant::now() + long;
    while !ok() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub struct Vms {
    busy: Mutex<Busy>,
    last_stop: Mutex<BTreeMap<String, String>>,
    state: Mutex<VmList>,
    power: Arc<Power>,
    handover: Arc<Handover>,
    pool: Arc<Pool>,
    publish: Box<dyn Fn(&VmList) + Send + Sync>,
}

impl Vms {
    pub fn new(power: Arc<Power>, handover: Arc<Handover>, pool: Arc<Pool>,
               publish: impl Fn(&VmList) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { busy: Mutex::default(), last_stop: Mutex::default(), state: Mutex::default(), power, handover, pool, publish: Box::new(publish) })
    }

    fn scan(&self) -> VmList {
        let busy: BTreeMap<String, String> = self.busy.lock().unwrap().vms.iter().map(|(n, b)| (n.clone(), b.1.clone())).collect();
        let last_stop = self.last_stop.lock().unwrap().clone();
        let vms = vm::all()
            .into_iter()
            .map(|name| {
                let d = Path::new(vm::VMS).join(&name);
                let conf = load_value(d.join("vm.json"));
                let c = conf.clone().unwrap_or_default();
                let package = vmconf::package_name(&name, c["name"].as_str());
                let shown = vmconf::shown_name(Path::new("/"), &name, c["name"].as_str());
                VmInfo {
                    package_name: (shown != package).then_some(package),
                    name: shown,
                    manifest: conf.is_some(),
                    running: vm::running(&d),
                    boots: vm::running(&d) && self.handover.rises(&d),
                    busy: busy.get(&name).cloned(),
                    last_stop: last_stop.get(&name).cloned(),
                    display_mode: c["display_mode"].as_str().map(String::from),
                    // the display it is on now, from the display handles it holds ("" = none)
                    output: device::vm_output(&d).unwrap_or_default(),
                    workspace: c["workspace"].as_u64().unwrap_or(2) as u32,
                    memory_mb: mship_core::pool::memory_limit(&name).or(c["resources"]["memory_mb"].as_u64()),
                    vm: name,
                }
            })
            .collect();
        VmList { vms }
    }

    pub fn list(&self) -> VmList {
        self.state.lock().unwrap().clone()
    }

    /// Publish when a VM started, stopped or changed.
    pub fn tick(&self) {
        let st = self.scan();
        // the networks of VMs that have stopped (not those starting: their launcher is not up yet)
        for net in mship_core::vmnet::all() {
            // looked at and taken down in one: a start between the two (right after mothershipd's own, with the cards
            // of a VM that ended with the last one still there) lost its cards. And not by `st`, which can be older
            self.busy.lock().unwrap().if_idle(&net.vm, || {
                if !vm::running(&Path::new(vm::VMS).join(&net.vm)) {
                    hvmnet::down(&net.vm);
                    println!("{}: network down", net.vm);
                }
            });
        }
        let mut cur = self.state.lock().unwrap();
        if *cur != st {
            *cur = st.clone();
            drop(cur);
            (self.publish)(&st);
        }
    }

    fn set_busy(self: &Arc<Self>, vm: &str, what: Option<&str>) {
        let mut b = self.busy.lock().unwrap();
        match what {
            Some(w) => drop(b.set(vm, w)),
            None => b.end(vm),
        }
        drop(b);
        self.tick();
    }

    /// Nothing is being done to it.
    pub fn idle(&self, name: &str) -> Result<()> {
        self.busy.lock().unwrap().what(name).map_or(Ok(()), |what| fail(format!("{name} is {what}")))
    }

    /// A stopped VM that is `what` from here on, if nothing else is being done to it ([`Self::set_busy`] ends it). Its number.
    fn claim(self: &Arc<Self>, name: &str, what: &str) -> Result<u64> {
        if vm::running(&Path::new(vm::VMS).join(name)) {
            return fail(format!("{name} is running: stop it first"));
        }
        if crate::store::installing(name) {
            return fail(format!("{name} is being installed"));
        }
        let this = {
            let mut b = self.busy.lock().unwrap();
            if let Some(is) = b.what(name) {
                return fail(format!("{name} is {is}"));
            }
            b.set(name, what)
        };
        self.tick();
        Ok(this)
    }

    pub fn start(self: &Arc<Self>, name: &str) -> Result<()> {
        let d = vm::vm_dir(name)?;
        if vm::running(&d) {
            return fail(format!("{name} is already running"));
        }
        // "starting" before its network cards are there, so the tick doesn't remove them
        let this = self.claim(name, "starting")?;
        self.handover.release(&d); // what it held when its launcher was killed: its services start fresh, too
        self.launch(name, &d, this).inspect_err(|_| self.set_busy(name, None)) // the tick takes its network down
    }

    fn launch(self: &Arc<Self>, name: &str, d: &Path, this: u64) -> Result<()> {
        // only what its package makes of it on every phone
        installed::verify(d).map_err(|e| Error(format!("{name} can't start: {e}")))?;
        let c = load_value(d.join("vm.json")).unwrap_or_default();
        let launcher = c["launcher"].as_str().unwrap_or(VM_LAUNCHER).to_string();
        // a file name in the VM's directory only (vm.json comes with the VM's package)
        let Some(log) = c.as_object().and_then(mship_core::manifest::log_name).map(|l| d.join(l)) else {
            return fail(format!("{name}: vm.json \"log\" must be a file name in the VM directory"));
        };
        if std::fs::metadata(&log).is_ok_and(|m| m.len() > 0) {
            // keep the previous run's log
            let s = log.to_string_lossy();
            let prev = s.strip_suffix(".log").map(|b| format!("{b}.prev.log")).unwrap_or_else(|| format!("{s}.prev"));
            let _ = std::fs::rename(&log, prev);
        }
        // its network cards first (the launcher reads them)
        match hvmnet::up(name, &c) {
            Ok(n) => println!("{name}: network {}", n.nics.iter().map(|x| format!("{} {}", x.kind, x.tap)).collect::<Vec<_>>().join(", ")),
            Err(e) => return fail(format!("{name}: network: {e}")),
        }
        let dir = d.to_string_lossy().into_owned();
        // in its own cgroup: the pool weighs its CPU share
        let place = self.pool.cgroup(name);
        let started = session::spawn_in(&[&launcher], &[("MSHIP_VM_DIR", &dir)], Some(&log), place.as_ref().map(|p| p.dir.as_path()));
        drop(place); // the launcher is in it, or there is none
        if let Err(e) = started {
            return fail(format!("{name}: {}", mship_core::programs::failed(&launcher, &e)));
        }
        println!("{name}: starting ({launcher})");
        self.handover.begins(d);
        self.last_stop.lock().unwrap().remove(name);
        let me = self.clone();
        let (name, d) = (name.to_string(), d.to_path_buf());
        std::thread::spawn(move || {
            until(STARTING, || vm::running(&d));
            let ended = me.busy.lock().unwrap().end_this(&name, this);
            if ended {
                me.tick();
            }
        });
        Ok(())
    }

    /// `vm.rename`: the name the user gives a VM (empty: its package's again). Its id and folder stay.
    pub fn rename(&self, name: &str, typed: &str) -> Result<()> {
        // two at once must not both take one name
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap();
        if self.busy.lock().unwrap().what(name).is_some_and(|w| w == "removing") {
            return fail(format!("{name} is removing"));
        }
        let root = Path::new("/");
        let package = |n: &str| load_value(Path::new(vm::VMS).join(n).join("vm.json")).and_then(|c| c["name"].as_str().map(String::from));
        let others: Vec<String> = vm::all().iter().filter(|n| *n != name).map(|n| vmconf::shown_name(root, n, package(n).as_deref())).collect();
        let new = vmconf::check_name(typed, &vmconf::package_name(name, package(name).as_deref()), &others).map_err(Error)?;
        vmconf::set_name(root, name, new.as_deref()).map_err(|e| Error(format!("{name}'s name: {e}")))?;
        self.tick();
        Ok(())
    }

    /// `mship-system vm-repair`: done when it returns (a disk that is made again takes minutes).
    pub fn repair(self: &Arc<Self>, name: &str) -> Result<()> {
        vm::vm_dir(name)?;
        self.claim(name, "repairing")?;
        let r = mship_host::util::run("/usr/local/sbin/mship-system", &["vm-repair", name]);
        self.set_busy(name, None);
        println!("{name}: repair: {}", if r.ok() { r.stdout.trim() } else { r.stderr.trim() });
        if r.ok() { Ok(()) } else { fail(r.stderr.trim().trim_start_matches("mship-system: ").to_string()) }
    }

    /// `mship-system vm-remove`: gone when it returns.
    pub fn remove(self: &Arc<Self>, name: &str) -> Result<()> {
        self.claim(name, "removing")?;
        self.handover.release(&Path::new(vm::VMS).join(name)); // what a VM that crashed just now still holds
        let r = mship_host::util::run("/usr/local/sbin/mship-system", &["vm-remove", name]);
        println!("{name}: remove: {}", if r.ok() { r.stdout.trim() } else { r.stderr.trim() });
        self.last_stop.lock().unwrap().remove(name);
        crate::store::forget(name);
        self.handover.removed(name);
        self.set_busy(name, None);
        if r.ok() { Ok(()) } else { fail(r.stderr.trim().trim_start_matches("mship-system: ").to_string()) }
    }

    /// Removals a power loss cut off, finished.
    pub fn finish_removals(self: &Arc<Self>) {
        let left: Vec<String> = std::fs::read_dir(mship_core::vmdata::REMOVING).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        if left.is_empty() {
            return;
        }
        let r = mship_host::util::run("/usr/local/sbin/mship-system", &["vm-remove"]);
        println!("removals cut off: {}", if r.ok() { r.stdout.trim() } else { r.stderr.trim() });
        left.iter().for_each(|vm| self.handover.removed(vm));
    }

    pub fn stop(self: &Arc<Self>, name: &str) -> Result<()> {
        let d = vm::vm_dir(name)?;
        if !vm::running(&d) {
            return fail(format!("{name} is not running"));
        }
        self.set_busy(name, Some("stopping"));
        let me = self.clone();
        let name = name.to_string();
        std::thread::spawn(move || {
            me.power.thaw(&name, WakeReason::Stop); // a sleeping VM cannot shut down (no-op if awake)
            me.end(&name, &d);
            me.handover.release(&d);
            me.set_busy(&name, None);
        });
        Ok(())
    }

    /// Stop it and record how it ended (VmInfo::last_stop).
    fn end(&self, name: &str, d: &Path) {
        let how = match vm::stop(d) {
            Ok(s) => {
                println!("{name}: {s}");
                s.id()
            }
            Err(e) => {
                println!("{name}: stop failed: {e}");
                "failed"
            }
        };
        self.last_stop.lock().unwrap().insert(name.into(), how.into());
    }

    /// Stop every running VM and wait for them (power off / reboot).
    pub fn stop_all(&self) {
        for d in vm::running_dirs() {
            let name = d.file_name().unwrap().to_string_lossy().into_owned();
            self.power.thaw(&name, WakeReason::Stop);
            self.end(&name, &d);
        }
    }

    /// Bring the VM to the front (a message when there is nothing to switch).
    pub fn show(&self, name: &str) -> Result<ShowResult> {
        let d = vm::vm_dir(name)?;
        // assigned the external display and not the panel (a VM's page › Hardware): it shows there, the panel stays
        let assoc = self.handover.assoc();
        let mine = |item: &str| assoc.get(item).is_some_and(|o| o == name);
        if d.join("vm.json").exists() && !mine("display") && mine("display-ext") {
            let refused = self.handover.give_all(&d);
            let msg = if device::external_output().is_some() { "is on the external display" } else { "shows once a monitor is connected" };
            let more = not_given(&refused).map(|t| format!(". {t}")).unwrap_or_default();
            return Ok(ShowResult { message: Some(format!("{} {msg}{more}", shown_name(name))) });
        }
        if mine("display") && !self.handover.has_screen(&d) && (self.starts(name) || self.handover.rises(&d)) {
            self.handover.wanted(&d);
            return Ok(ShowResult { message: Some(format!("{} is still starting: it is shown with its first picture", shown_name(name))) });
        }
        let refused = self.handover.give_all(&d); // everything assigned to the VM (a VM's page › Hardware)
        let owner = match assoc.get("display").map(String::as_str) {
            _ if mine("display") || self.handover.has_screen(&d) => None,
            None | Some("host") => Some("no VM".into()),
            Some(o) => Some(shown_name(o)),
        };
        Ok(ShowResult { message: shown(&shown_name(name), owner.as_deref(), &refused) })
    }

    /// The phone's screen is this VM's from now on, and it is shown: at once, or when it is up.
    pub fn screen(&self, name: &str) -> Result<ShowResult> {
        let d = vm::vm_dir(name)?;
        self.handover.assign_screen(name)?;
        if vm::running(&d) || self.starts(name) {
            return self.show(name);
        }
        Ok(ShowResult { message: Some(format!("{} has the screen from its next start on", shown_name(name))) })
    }

    fn starts(&self, name: &str) -> bool {
        self.busy.lock().unwrap().what(name).is_some_and(|w| w == "starting")
    }
}

/// What the user calls it.
fn shown_name(vm: &str) -> String {
    let conf = load_value(Path::new(vm::VMS).join(vm).join("vm.json")).unwrap_or_default();
    vmconf::shown_name(Path::new("/"), vm, conf["name"].as_str())
}

/// Why it isn't on the phone's screen although it was asked for, and what else it didn't get. None: it has all. `owner`: whose
/// the screen is, when it isn't this VM's.
fn shown(name: &str, owner: Option<&str>, refused: &[(String, String)]) -> Option<String> {
    let screen = match (owner, refused.iter().find(|r| r.0 == "display")) {
        (Some(o), _) => Some(format!("{name} isn't shown: the phone's screen is assigned to {o}")),
        (_, Some((_, why))) => Some(format!("{name} isn't shown: {why}")),
        _ => None,
    };
    match (screen, not_given(refused)) {
        (Some(s), Some(r)) => Some(format!("{s}. {r}")),
        (None, Some(r)) => Some(format!("{name}: {r}")),
        (s, None) => s,
    }
}

fn not_given(refused: &[(String, String)]) -> Option<String> {
    let l: Vec<String> = refused.iter().filter(|r| r.0 != "display").map(|(g, why)| format!("{g}: {why}")).collect();
    (!l.is_empty()).then(|| format!("Not given: {}", l.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_starts_while_an_idle_vms_network_goes() {
        let b = Mutex::new(Busy::default());
        let gone = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let (looked, wait) = std::sync::mpsc::channel();
            let (b, gone) = (&b, &gone);
            s.spawn(move || b.lock().unwrap().if_idle("a", || {
                looked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                gone.store(true, std::sync::atomic::Ordering::SeqCst);
            }));
            wait.recv().unwrap();
            b.lock().unwrap().set("a", "starting");
            assert!(gone.load(std::sync::atomic::Ordering::SeqCst), "its cards went after its start began");
        });
        assert!(!b.lock().unwrap().if_idle("a", || panic!("it is starting")));
        assert!(b.lock().unwrap().if_idle("b", || ()));
    }

    #[test]
    fn a_vm_that_was_asked_for_and_isnt_shown_is_told() {
        let no = |g: &str, why: &str| (g.to_string(), why.to_string());
        assert_eq!(shown("Test", None, &[]), None);
        assert_eq!(shown("Test", Some("PixelOS"), &[]).unwrap(), "Test isn't shown: the phone's screen is assigned to PixelOS");
        assert_eq!(shown("Test", None, &[no("display", "it has none")]).unwrap(), "Test isn't shown: it has none");
        assert_eq!(shown("Test", None, &[no("Location", "gone")]).unwrap(), "Test: Not given: Location: gone");
        assert_eq!(shown("Test", Some("no VM"), &[no("Location", "gone")]).unwrap(), "Test isn't shown: the phone's screen is assigned to no VM. Not given: Location: gone");
    }

    #[test]
    fn a_start_ends_only_itself() {
        let mut b = Busy::default();
        let first = b.set("a", "starting");
        // it crashed and was started again before anybody noticed the first start's end
        b.end("a");
        let second = b.set("a", "starting");
        assert!(!b.end_this("a", first));
        assert_eq!(b.what("a").map(String::as_str), Some("starting"));
        // stopped while it started: the start's end isn't the stop's
        b.set("a", "stopping");
        assert!(!b.end_this("a", second));
        assert_eq!(b.what("a").map(String::as_str), Some("stopping"));
        let other = b.set("b", "repairing");
        b.end("a");
        assert!(b.what("a").is_none() && b.end_this("b", other) && b.what("b").is_none());
    }

    #[test]
    fn starting_ends_when_the_vm_runs() {
        let t = Instant::now();
        until(STARTING, || t.elapsed() > Duration::from_millis(150));
        assert!(t.elapsed() < Duration::from_secs(2), "a VM that crashed right after its start couldn't be started again");
    }
}
