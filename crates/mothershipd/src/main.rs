//! mothershipd: the mothershipOS host daemon (root). It owns the host's live state in memory and serves it over one
//! socket (mship_core::api); nothing is published as files.
//!
//! Domains: power ([`power`]: mship.power votes and the guest channel, VM sleep/wake and display power, frequency
//! floors, phone suspend, critical battery), the CPU temperature guard ([`cpuguard`]), the hardware handover
//! ([`handover`]), the panel brightness following the display ([`brightness`]), VM lifecycle ([`vms`]), the VMs' shared CPUs and RAM ([`pool`]), host status and settings (mship-host). At start it applies the saved
//! charge limit (the battery driver starts at 100 %), CPU mode and brightness.

mod alarm;
mod api;
mod brightness;
mod cpuguard;
mod events;
mod gesture;
mod handles;
mod handover;
mod homekey;
mod hub;
mod keys;
mod meter;
mod pool;
mod power;
mod powerkey;
mod screen;
mod session;
mod store;
mod vms;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use mship_core::api::Topic;
use mship_host::{cpu, power as hpower};

/// the policy pass runs when something changed (events.rs), and this often in case an event got lost
const PASS: Duration = Duration::from_secs(30);
/// host status is only read while someone subscribes to it: the CPU and the battery this often,
const HOST_POLL: Duration = Duration::from_secs(4);
/// Wi-Fi and SSH (other programs answer those) when the network or a setting changed, and at this age
const NETWORK_AGE: Duration = Duration::from_secs(60);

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
    /// Wi-Fi and SSH as last read; None: they changed since
    network: Mutex<Option<(Instant, mship_host::Network)>>,
}

/// The power state without timestamps and the temperature: what decides whether it changed.
fn power_key(v: &serde_json::Value) -> serde_json::Value {
    let mut k = v.clone();
    if let Some(g) = k["guard"].as_object_mut() {
        g.remove("hottest");
    }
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
        let vm = d.rsplit('/').next().unwrap_or(&d).to_string();
        power.wake(&vm, mship_core::api::WakeReason::Shown); // its KEY_WAKEUP waits in its keyboard
        std::thread::sleep(std::time::Duration::from_secs(2));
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
        let (b, light) = (brightness.clone(), brightness.clone());
        let p = power.clone();
        let shown: Arc<Mutex<String>> = Arc::default();
        let naps = power.clone();
        let handover = Arc::new(handover::Handover::new(handles.clone(), move |vm| light.trouble(vm), move |vm| naps.is_asleep(vm), move |st| {
            b.follow(&st.holders); // the panel's brightness follows the display
            let holder = st.holders.get("display").map_or("host", String::as_str);
            gesture::follow(holder);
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
        Arc::new(Self { hub, guard: Mutex::default(), power, handover, handles, vms, pool, brightness, host_kick: (Mutex::new(false), Condvar::new()), network: Mutex::new(None) })
    }

    /// Read host status again now, if someone looks. `network`: Wi-Fi or SSH changed.
    pub fn kick_host(&self, network: bool) {
        if network {
            *self.network.lock().unwrap() = None;
        }
        *self.host_kick.0.lock().unwrap() = true;
        self.host_kick.1.notify_one();
    }

    /// Read the host status and publish it.
    pub fn read_host(&self) {
        let guard = self.guard.lock().unwrap().state.clone();
        let mut n = self.network.lock().unwrap();
        let net = match n.as_ref().filter(|(t, _)| t.elapsed() < NETWORK_AGE) {
            Some((_, net)) => net.clone(),
            None => {
                let net = mship_host::network();
                *n = Some((Instant::now(), net.clone()));
                net
            }
        };
        drop(n);
        self.hub.set(Topic::Host, serde_json::to_value(mship_host::host_status(net, Some(&guard))).unwrap_or_default());
    }

    fn host_loop(self: Arc<Self>) {
        loop {
            if self.hub.wanted(Topic::Host) {
                self.read_host();
            }
            if self.hub.wanted(Topic::Cpu) {
                // the CPU page's detail, only while it is open
                let guard = self.guard.lock().unwrap().state.clone();
                self.hub.set(Topic::Cpu, serde_json::to_value(cpu::status(Some(&guard))).unwrap_or_default());
            }
            let looked_at = self.hub.wanted(Topic::Host) || self.hub.wanted(Topic::Cpu);
            let mut kicked = self.host_kick.0.lock().unwrap();
            if !*kicked {
                kicked = if looked_at {
                    self.host_kick.1.wait_timeout(kicked, HOST_POLL).unwrap().0
                } else {
                    self.host_kick.1.wait_while(kicked, |k| !*k).unwrap()
                };
            }
            *kicked = false;
        }
    }

    /// The policy pass: what each part does when something changed.
    fn pass(&self) {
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
        let running: Vec<String> = self.vms.list().vms.into_iter().filter(|v| v.running).map(|v| v.vm).collect();
        let mut pids = self.handles.pids();
        pids.extend(running.iter().filter_map(|v| mship_host::vm::pid(&std::path::Path::new(mship_host::vm::VMS).join(v))));
        events::watch_pids(pids);
        self.brightness.tick(running);
        gesture::follow(self.handover.holders().get("display").map_or("host", String::as_str)); // the setting, or the VM's line
        let guard = self.guard.lock().unwrap().state.clone();
        self.power.tick(&guard);
        self.handover.looked_at(self.power.panel_lit() && self.handover.holders().get("display").is_none_or(|h| h == "host"));
    }

    fn run(self: Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new().name("api".into()).spawn(move || me.api_loop()).unwrap();
        let me = self.clone();
        std::thread::spawn(move || me.vms.finish_removals());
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
        session::prepare();
        screen::follow(self.handover.clone());
        self.power.start();
        self.handover.clone().watch(); // how far each lent handle got in its VM
        homekey::start(self.handover.clone(), self.hub.clone()); // holding the assist key: home
        powerkey::start(self.handover.clone(), self.hub.clone());
        let me = self.clone();
        std::thread::Builder::new().name("host-status".into()).spawn(move || me.host_loop()).unwrap();
        let hub = self.hub.clone();
        let counters = move || meter::serve(&hub, "/".as_ref(), mship_core::meter::COUNTERS.as_ref(), Some(session::user().1));
        std::thread::Builder::new().name("meter".into()).spawn(counters).unwrap();
        println!("mothershipd {} running", mship_core::RELEASE);
        let me = self.clone();
        events::start(move || me.kick_host(true));
        // each part when it is due; a kick makes the pass, and the pool after it, due now
        let (mut guard, mut pass, mut pool) = (Instant::now(), Instant::now(), Instant::now());
        loop {
            let mut kicks = events::wait(guard.min(pass).min(pool));
            let now = Instant::now();
            if now >= guard || kicks.policy {
                let mut g = self.guard.lock().unwrap();
                if g.tick() {
                    println!("cpu guard: limit {:?} °C, hottest {} °C{}", g.state.limit, g.state.hottest,
                             if g.state.throttled { ", throttling" } else { "" });
                    kicks.policy = true; // the floors stay under its caps
                }
                guard = now + g.due(hpower::screen_on());
            }
            if now >= pass || kicks.policy {
                self.pass();
                pass = now + self.power.due().map_or(PASS, |d| d.min(PASS));
            }
            if now >= pool || kicks.policy || kicks.memory {
                pool = now + self.pool.tick(&self.power.state().participants);
            }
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
