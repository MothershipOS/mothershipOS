//! VM lifecycle: the VMs on the phone, starting them (their launcher, as the session user in the session's
//! environment), stopping them (cleanly: woken first if asleep, then the guest's own power-off) and showing them.
//! A VM's network cards (blank taps, the same for every VM of its platform: mship_core::vmnet) are made before its
//! launcher starts and removed once it has stopped, however it stopped; the handles' services fill them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mship_core::api::{ShowResult, VmInfo, VmList};
use mship_core::device;
use mship_host::util::{Result, fail, load_value};
use mship_host::{vm, vmnet as hvmnet};

use crate::handover::Handover;
use crate::pool::Pool;
use crate::power::Power;
use crate::session;

/// runs a VM from its vm.json (vm.json "launcher" overrides it, for development)
const VM_LAUNCHER: &str = "/usr/local/bin/mship-launch";
const VM_NAMES: &[(&str, &str)] = &[("ubuntu-touch-2004", "Ubuntu Touch 20.04"), ("ubuntu-touch-2404", "Ubuntu Touch 24.04"),
                                    ("ubuntu-touch", "Ubuntu Touch 26.04 (dev)")];
/// "starting" is shown this long (or until the VM runs)
const STARTING: Duration = Duration::from_secs(20);

pub struct Vms {
    busy: Mutex<BTreeMap<String, String>>,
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
        let busy = self.busy.lock().unwrap().clone();
        let last_stop = self.last_stop.lock().unwrap().clone();
        let vms = vm::names()
            .into_iter()
            .map(|name| {
                let d = Path::new(vm::VMS).join(&name);
                let conf = load_value(d.join("vm.json"));
                let c = conf.clone().unwrap_or_default();
                let fallback = VM_NAMES.iter().find(|(n, _)| *n == name).map(|(_, t)| t.to_string()).unwrap_or_else(|| name.clone());
                VmInfo {
                    name: c["name"].as_str().map(String::from).unwrap_or(fallback),
                    manifest: conf.is_some(),
                    running: vm::running(&d),
                    busy: busy.get(&name).cloned(),
                    last_stop: last_stop.get(&name).cloned(),
                    display_mode: c["display_mode"].as_str().map(String::from),
                    // the display it is on now, from the display handles it holds ("" = none)
                    output: device::vm_output(&d).unwrap_or_default(),
                    workspace: c["workspace"].as_u64().unwrap_or(2) as u32,
                    memory_mb: c["resources"]["memory_mb"].as_u64(),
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
        let busy = self.busy.lock().unwrap().clone();
        for net in mship_core::vmnet::all() {
            if !busy.contains_key(&net.vm) && !st.vms.iter().any(|v| v.vm == net.vm && v.running) {
                hvmnet::down(&net.vm);
                println!("{}: network down", net.vm);
            }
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
            Some(w) => b.insert(vm.into(), w.into()),
            None => b.remove(vm),
        };
        drop(b);
        self.tick();
    }

    pub fn start(self: &Arc<Self>, name: &str) -> Result<()> {
        let d = vm::vm_dir(name)?;
        if vm::running(&d) {
            return fail(format!("{name} is already running"));
        }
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
        // its network cards first (the launcher reads them); "starting" before, so the tick doesn't remove them meanwhile
        self.set_busy(name, Some("starting"));
        match hvmnet::up(name, &c) {
            Ok(n) => println!("{name}: network {}", n.nics.iter().map(|x| format!("{} {}", x.kind, x.tap)).collect::<Vec<_>>().join(", ")),
            Err(e) => {
                self.set_busy(name, None);
                return fail(format!("{name}: network: {e}"));
            }
        }
        let dir = d.to_string_lossy().into_owned();
        // in its own cgroup: the pool weighs its CPU share
        if let Err(e) = session::spawn_in(&[&launcher], &[("MSHIP_VM_DIR", &dir)], Some(&log), self.pool.cgroup(name).as_deref()) {
            self.set_busy(name, None); // the tick takes its network down
            return fail(format!("{name}: {}", mship_core::programs::failed(&launcher, &e)));
        }
        println!("{name}: starting ({launcher})");
        self.last_stop.lock().unwrap().remove(name);
        let me = self.clone();
        let name = name.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(STARTING);
            me.set_busy(&name, None);
        });
        Ok(())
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
            me.power.thaw(&name, "stop"); // a sleeping VM cannot shut down (no-op if awake)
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
            self.power.thaw(&name, "power off");
            self.end(&name, &d);
        }
    }

    /// Bring the VM to the front (a message when there is nothing to switch).
    pub fn show(&self, name: &str) -> Result<ShowResult> {
        let d = vm::vm_dir(name)?;
        let conf = load_value(d.join("vm.json"));
        let c = conf.clone().unwrap_or_default();
        // assigned the external display and not the panel (a VM's page › Hardware): it shows there, the panel stays
        let assoc = self.handover.assoc();
        let mine = |item: &str| assoc.get(item).is_some_and(|o| o == name);
        if conf.is_some() && !mine("display") && mine("display-ext") {
            self.handover.give(&d, None);
            let msg = if device::external_output().is_some() { "is on the external display" } else { "shows once a monitor is connected" };
            return Ok(ShowResult { message: Some(format!("{} {msg}", c["name"].as_str().unwrap_or(name))) });
        }
        if c["display_mode"].as_str() == Some("window") {
            // a window in the host's compositor, on its workspace (sway config: 3 = the external display if any)
            let ws = c["workspace"].as_u64().unwrap_or(2).to_string();
            if ws == "3" && device::external_output().is_some_and(|ext| session::outputs().is_some_and(|o| o.contains(&ext))) {
                session::sway(&["workspace", "number", &ws]); // the panel stays with whoever has it
                return Ok(ShowResult::default());
            }
            self.handover.take_screen(); // on the panel: a leased VM gives it back
            session::sway(&["workspace", "number", &ws]);
            session::sway(&["output", &device::panel_output(), "scale", "1"]);
        } else if conf.is_some() {
            self.handover.give(&d, None); // everything assigned to the VM (a VM's page › Hardware)
        } else {
            session::sway(&["workspace", "2"]);
            session::sway(&["output", &device::panel_output(), "scale", "1"]);
        }
        Ok(ShowResult::default())
    }
}
