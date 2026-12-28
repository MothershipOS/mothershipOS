//! VMs on the phone: their directories, whether they run, and stopping them cleanly.

use std::path::{Path, PathBuf};

use mship_core::vmm;

use crate::util::{Result, alive, fail, load_value, rd, run, sleep_s};

pub const VMS: &str = "/var/lib/mothership/vms";
const CROSVM: &str = "/opt/mship-gpu/bin/crosvm";

/// A VM directory under /var/lib/mothership/vms (by name or path).
pub fn vm_dir(vm: &str) -> Result<PathBuf> {
    let p = if vm.contains('/') { PathBuf::from(vm) } else { Path::new(VMS).join(vm) };
    let p = p.canonicalize().unwrap_or(p);
    if p.parent() != Some(Path::new(VMS)) || !p.is_dir() {
        return fail("not a VM directory");
    }
    Ok(p)
}

/// The names of the VMs on the phone (directories with a vm.json).
pub fn names() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(VMS)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("vm.json").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

/// The VMM's pid (vm.json VMs: the launcher's run.pid), if it runs.
pub fn pid(d: &Path) -> Option<i32> {
    rd(d.join("run.pid"), "").parse().ok().filter(|p| alive(*p))
}

/// The launcher runs, or a crosvm it left behind (which still has the VM's disk open).
pub fn running(d: &Path) -> bool {
    pid(d).is_some() || (d.join("crosvm.sock").exists() && !vmm::of(d).is_empty())
}

pub fn running_dirs() -> Vec<PathBuf> {
    names().into_iter().map(|n| Path::new(VMS).join(n)).filter(|d| running(d)).collect()
}

fn gone(pid: i32, seconds: u32) -> bool {
    for _ in 0..seconds {
        if !alive(pid) {
            return true;
        }
        sleep_s(1.0);
    }
    !alive(pid)
}

/// How a VM ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// the guest shut itself down
    Clean,
    /// it didn't: crosvm was told to stop, as if its power was cut. What the guest had not written is lost
    Unplugged,
    /// crosvm didn't end either and was killed
    Killed,
}

impl Stopped {
    /// for the API (VmInfo::last_stop)
    pub fn id(self) -> &'static str {
        match self {
            Stopped::Clean => "clean",
            Stopped::Unplugged => "unplugged",
            Stopped::Killed => "killed",
        }
    }
}

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Stopped::Clean => "shut down",
            Stopped::Unplugged => "did not shut down: pulled the plug (unsaved data is lost)",
            Stopped::Killed => "did not shut down: killed (unsaved data is lost)",
        })
    }
}

/// Stop a VM (the caller wakes it first if it sleeps): the guest is asked to shut down, and if it doesn't its plug is
/// pulled, killed last. Afterwards neither its launcher nor its crosvm runs, or this fails.
pub fn stop(d: &Path) -> Result<Stopped> {
    let Some(pid) = pid(d) else { return end(d, Stopped::Clean) }; // at most a crosvm left behind
    let conf = load_value(d.join("vm.json")).unwrap_or_default();
    let platform = conf["platform"]["id"].as_str().unwrap_or("cuttlefish-arm64");
    let clean = if platform.starts_with("cuttlefish") { ask_android(d, &conf, pid) } else { ask_linux(d, pid) };
    if clean {
        return end(d, Stopped::Clean);
    }
    crosvm("stop", d);
    gone(pid, 10);
    end(d, Stopped::Unplugged)
}

fn socket(d: &Path) -> String {
    d.join("crosvm.sock").to_string_lossy().into_owned()
}

fn crosvm(cmd: &str, d: &Path) -> bool {
    run("timeout", &["10", CROSVM, cmd, &socket(d)]).ok()
}

/// Linux guests: their power button (the guest's power key).
fn ask_linux(d: &Path, pid: i32) -> bool {
    crosvm("powerbtn", d) && gone(pid, 60)
}

/// Android: its battery reads empty and off the charger, so it shuts down by itself, in order and without asking
/// (BatteryService: ACTION_REQUEST_SHUTDOWN). Needs nothing from the guest but its battery (crosvm's goldfish battery,
/// the health HAL): no adb key it trusts, nothing on its screen. The faked battery wins over the phone's live one.
/// Without that battery (another crosvm): over adb.
fn ask_android(d: &Path, conf: &serde_json::Value, pid: i32) -> bool {
    let empty = run("timeout", &["10", CROSVM, "battery", "goldfish", "set_fake_bat_config", "0", &socket(d)]);
    if empty.ok() && gone(pid, 60) {
        return true;
    }
    eprintln!("{}: did not shut down on an empty battery, trying adb {}", d.display(), empty.stderr.trim());
    let serial = format!("vsock:{}:5555", conf["cid"].as_u64().unwrap_or(3));
    run("timeout", &["10", "adb", "connect", &serial]);
    let asked = run("timeout", &["15", "adb", "-s", &serial, "shell", "reboot", "-p"]);
    let refused = ["offline", "not found", "unauthorized", "adb: "].iter().any(|e| asked.stderr.contains(e)) || asked.code == 127;
    if refused {
        eprintln!("{}: no shutdown over adb: {}", d.display(), asked.stderr.trim());
    }
    !refused && gone(pid, 60)
}

/// The launcher and crosvm gone for certain, whatever the guest did: the launcher asked first (its cleanup ends
/// crosvm and gives the hardware back), what is left killed.
fn end(d: &Path, mut how: Stopped) -> Result<Stopped> {
    let kill = |p: i32, sig: i32| unsafe { libc::kill(p, sig) };
    if let Some(p) = pid(d) {
        how = Stopped::Killed;
        kill(p, libc::SIGTERM);
        if !gone(p, 15) {
            kill(p, libc::SIGKILL);
            gone(p, 5);
        }
    }
    let left = vmm::of(d);
    for p in &left {
        how = Stopped::Killed;
        kill(*p, libc::SIGKILL);
    }
    if let Some(p) = left.iter().find(|p| !gone(**p, 10)) {
        return fail(format!("crosvm {p} does not end"));
    }
    Ok(how)
}
