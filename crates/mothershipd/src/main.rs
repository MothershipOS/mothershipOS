//! mothershipd: the mothershipOS host daemon (root). It owns the host's live state in memory and serves it over one
//! socket (mship_core::api); nothing is published as files.
//!
//! Domains: power ([`power`]: mship.power votes and the guest channel, VM sleep/wake and display power, frequency
//! floors, phone suspend, critical battery), the CPU temperature guard ([`cpuguard`]), the hardware handover
//! ([`handover`]), the panel brightness following the display ([`brightness`]), VM lifecycle ([`vms`]), the VMs' shared CPUs and RAM ([`pool`]), host status and settings (mship-host). At start it applies the saved
//! charge limit (the battery driver starts at 100 %), CPU mode and brightness.

mod api;
mod brightness;
mod cpuguard;
mod handles;
mod handover;
mod homekey;
mod hub;
mod pool;
mod power;
mod powerkey;
mod screen;
mod session;
mod store;
mod vms;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use mship_core::api::Topic;
use mship_host::{cpu, power as hpower};

/// the policy pass
const TICK: Duration = Duration::from_secs(2);
/// host status (Wi-Fi, CPU, battery, SSH) is read this often, or at once after a settings change
const HOST_POLL: Duration = Duration::from_secs(4);

pub struct Daemon {
    pub hub: Arc<hub::Hub>,
    pub guard: Mutex<cpuguard::CpuGuard>,
    pub power: Arc<power::Power>,
    pub handover: Arc<handover::Handover>,
    pub handles: Arc<handles::Registry>,
    pub vms: Arc<vms::Vms>,
    pub pool: Arc<pool::Pool>,
    pub brightness: Arc<brightness::Brightness>,
    host_kick: (Mutex<bool>, Condvar),
}

/// The power state without timestamps: what decides whether it changed.
fn power_key(v: &serde_json::Value) -> serde_json::Value {
    let mut k = v.clone();
    if let Some(p) = k["participants"].as_object_mut() {
        for e in p.values_mut() {
            if let Some(e) = e.as_object_mut() {
                e.remove("updated");
            }
        }
    }
    k
}

/// A VM given the display wakes: lending it sends KEY_WAKEUP (mship-inputd), which wakes Android but not every OS
/// (Sailfish OS's mce wakes on the power key only). A guest still blanked a moment later gets one power key press;
/// one awake by then is left alone (the power key would blank it).
fn wake_shown(power: &Arc<power::Power>, shown: &Arc<Mutex<String>>, holder: &str) {
    let mut cur = shown.lock().unwrap();
    if *cur == holder {
        return;
    }
    *cur = holder.to_string();
    if holder == "host" {
        return;
    }
    let (power, shown, d) = (power.clone(), shown.clone(), holder.to_string());
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let vm = d.rsplit('/').next().unwrap_or(&d).to_string();
        if *shown.lock().unwrap() == d && power.guest_screen(&vm) == Some(false) {
            println!("{vm}: still blanked when shown: power key");
            let ctl = std::path::Path::new(&d).join("input.ctl");
            let _ = std::os::unix::net::UnixDatagram::unbound().and_then(|s| s.send_to(b"power", &ctl));
        }
    });
}

impl Daemon {
    fn new() -> Arc<Self> {
        let hub = Arc::new(hub::Hub::default());
        let h = hub.clone();
        let power = power::Power::new(move |st| {
            let v = serde_json::to_value(st).unwrap_or_default();
            h.set_keyed(Topic::Power, v.clone(), power_key(&v));
        });
        let handles = Arc::new(handles::Registry::default());
        handles.refresh();
        hub.set(Topic::Handles, serde_json::to_value(handles.list()).unwrap_or_default());
        let h = hub.clone();
        let brightness = brightness::Brightness::new();
        let b = brightness.clone();
        let p = power.clone();
        let shown: Arc<Mutex<String>> = Arc::default();
        let handover = Arc::new(handover::Handover::new(handles.clone(), move |st| {
            b.follow(&st.holders); // the panel's brightness follows the display
            let holder = st.holders.get("display").map_or("host", String::as_str);
            p.set_panel_holder((holder != "host").then(|| holder.rsplit('/').next().unwrap_or(holder).to_string()));
            wake_shown(&p, &shown, holder);
            h.set(Topic::Handover, serde_json::to_value(st).unwrap_or_default());
        }));
        let pool = Arc::new(pool::Pool::new());
        let h = hub.clone();
        let vms = vms::Vms::new(power.clone(), handover.clone(), pool.clone(), move |st| {
            h.set(Topic::Vms, serde_json::to_value(st).unwrap_or_default());
        });
        hub.set(Topic::Handover, serde_json::to_value(handover.state()).unwrap_or_default());
        brightness.follow(&handover.holders());
        Arc::new(Self { hub, guard: Mutex::default(), power, handover, handles, vms, pool, brightness, host_kick: (Mutex::new(false), Condvar::new()) })
    }

    /// Read host status again now (a setting changed, or someone subscribed).
    pub fn kick_host(&self) {
        *self.host_kick.0.lock().unwrap() = true;
        self.host_kick.1.notify_one();
    }

    fn host_loop(self: Arc<Self>) {
        loop {
            let guard = self.guard.lock().unwrap().state.clone();
            let st = mship_host::host_status(Some(&guard));
            self.hub.set(Topic::Host, serde_json::to_value(st).unwrap_or_default());
            if self.hub.wanted(Topic::Cpu) {
                // the CPU page's detail, only while it is open
                self.hub.set(Topic::Cpu, serde_json::to_value(cpu::status(Some(&guard))).unwrap_or_default());
            }
            let mut kicked = self.host_kick.0.lock().unwrap();
            if !*kicked {
                kicked = self.host_kick.1.wait_timeout(kicked, HOST_POLL).unwrap().0;
            }
            *kicked = false;
        }
    }

    fn run(self: Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new().name("api".into()).spawn(move || me.api_loop()).unwrap();
        store::watch(); // updates of the installed VMs
        // boot: the saved charge limit (the battery driver starts at 100 %) and CPU mode (the brightness is the boot
        // splash's: mship-init fades the logo in to it, mship-system splash-in the shell)
        std::thread::spawn(|| {
            if let Err(e) = hpower::battery_apply() {
                println!("charge limit: {e}");
            }
            if let Err(e) = cpu::apply_saved() {
                println!("cpu mode: {e}");
            }
        });
        self.power.start();
        homekey::start(self.handover.clone()); // holding the assist key: home
        powerkey::start(self.handover.clone(), self.hub.clone());
        let me = self.clone();
        std::thread::Builder::new().name("host-status".into()).spawn(move || me.host_loop()).unwrap();
        println!("mothershipd {} running", mship_core::RELEASE);
        loop {
            let guard = {
                let mut g = self.guard.lock().unwrap();
                if g.tick() {
                    println!("cpu guard: limit {:?} °C, hottest {} °C{}", g.state.limit, g.state.hottest,
                             if g.state.throttled { ", throttling" } else { "" });
                }
                g.state.clone()
            };
            let c = self.handles.refresh();
            if c.list {
                // a device service came, went or changed its hardware
                self.hub.set(Topic::Handles, serde_json::to_value(self.handles.list()).unwrap_or_default());
            }
            if c.list || !c.started.is_empty() {
                // hot: what is assigned to running VMs is lent now (again, from a service that restarted)
                self.handover.handles_changed(&c.started);
            }
            self.vms.tick();
            self.handover.tick();
            self.brightness.tick(self.vms.list().vms.into_iter().filter(|v| v.running).map(|v| v.vm).collect());
            self.power.tick(&guard);
            self.pool.tick(&self.power.state().participants);
            std::thread::sleep(TICK);
        }
    }
}

/// mothershipOS's own folders: a root made without them (or one folder removed) must not fail the user's next tap
/// with "No such file or directory". Checked too (mship-check): this can fail, e.g. on a full disk.
fn folders() {
    for d in ["/var/lib/mothership/config", "/var/lib/mothership/vms", "/var/lib/mothership/build", "/var/cache/mothership/store"] {
        if let Err(e) = std::fs::create_dir_all(d) {
            println!("{d}: {e}");
        }
    }
}

fn main() {
    folders();
    Daemon::new().run();
}
