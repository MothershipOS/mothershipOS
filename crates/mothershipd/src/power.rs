//! Power: mship.power 1.x (docs/contracts/mship.power-1.md).
//!
//! Every participant states what it wants; the host decides. Participants: "mothershipOS" (built here from the
//! phone's screen, USB dev link, external display, charging) and every running VM. A VM's vote comes from its guest
//! adapter over vsock if it has one (host CID 2, port 7720; 4-byte big-endian length + UTF-8 JSON, as mship.wifi),
//! identified by the peer CID (mship_core::vmnet); otherwise the host builds it from what it sees of the VM: its
//! display (on, or blanked: the presenter reports `vm.display`) and its video decoder sessions (crosvm has the
//! decoder open). A running VM without either is "unknown" and blocks sleep.
//!
//! Every pass (when something changed: events.rs): sleep is allowed when every participant is fresh and either sleeping/suspended or not active
//! with may_sleep; floors (the highest level asked for) go to CPU scaling_min_freq and GPU devfreq min_freq, below
//! the caps the host sets (CPU mode, CPU guard); codec is recorded only. A VM's own display output follows its vote.
//! The phone suspends (suspend-to-idle) once its screen has been off for the sleep delay and sleep is allowed; it
//! powers off at critical battery.
//!
//! A VM whose vm.json has the slot mship.power decides itself when it sleeps (Android's wakelocks): with its screen off it
//! still blocks until it has suspended itself. Its next alarm (mship.alarm) comes with vm.sleep; [`alarm`] wakes the phone
//! and the VM before it is due. Whoever has something else for a sleeping VM asks for vm.wake with the reason.
//!
//! VM sleep: a guest suspends itself (its kernel's PSCI SYSTEM_SUSPEND: crosvm parks it and asks for vm.sleep;
//! or "sleep" over a guest adapter's channel), or the host puts it to sleep (vm.sleep). The VM's vCPUs are frozen (crosvm suspend), its display output
//! switched off, its USB devices taken back (mship-usb) and their input devices grabbed; the first key, button or
//! motion, or vm.wake, hands them back and resumes it. A frozen VM counts as suspended.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use mship_core::api::{Level, PowerState, Resource, SleepStats, SleepVerdict, Vote, VoteRequest, VoteState, WakeReason, POWER_VSOCK_PORT};
use mship_core::crosvm;
use mship_core::status::GuardState;
use mship_host::util::{Result, fail, load_value, rd, rd_u64, run, wr};
use mship_host::{power as hpower, vm};
use serde_json::{Value, json};

use crate::alarm;
use crate::events;

const CPUFREQ: &str = "/sys/devices/system/cpu/cpufreq";
/// the GPU's devfreq, the battery and the USB device controller's state (mship_core::device; empty paths read as
/// absent)
fn gpu() -> PathBuf {
    mship_core::device::gpu_devfreq().unwrap_or_default()
}

fn batt() -> PathBuf {
    mship_core::device::power_supply("Battery").unwrap_or_default()
}

fn udc_state() -> PathBuf {
    std::fs::read_dir("/sys/class/udc").ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path().join("state")).unwrap_or_default()
}
const USB_CTL: &str = "/run/mothership/usb.sock";
const VERSIONS: &[&str] = &["1.0", "1.1"];
/// s without a set/heartbeat from a guest: its vote no longer counts
const STALE: f64 = 150.0;
const MAX_MSG: u32 = 64 * 1024;
const CRITICAL_PCT: i64 = 2;
/// The phone sleeps again this long after a wake that didn't turn the screen on, once every VM sleeps
const AGAIN: Duration = Duration::from_secs(1);
/// Clock readings that differ by more than this (ms): the phone was suspended in between.
const SLEPT_MS: u64 = 20;
/// A wake asked for a VM that still ran counts for a suspend this soon after it: the two crossed
const CROSSED: Duration = Duration::from_secs(2);
/// a phone about to suspend that has a VM to run: it wakes again this much later, in case it did suspend
const GUARD_MS: u64 = 4000;
/// _IOW('E', 0x90, int)
const EVIOCGRAB: libc::c_ulong = 0x40044590;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
pub const HOST: &str = "mothershipOS";

fn now() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

// ---------------------------------------------------------------- pure policy (tested)
/// Does this participant agree to a physical host suspend now?
pub fn asleep(v: &Vote) -> bool {
    matches!(v.state, VoteState::Sleeping | VoteState::Suspended)
        || (!matches!(v.state, VoteState::Active | VoteState::Unknown) && v.may_sleep)
}

fn state_name(s: VoteState) -> String {
    serde_json::to_value(s).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

/// (blockers, floors) for a participant table.
pub fn decide(table: &BTreeMap<String, Vote>) -> (Vec<String>, BTreeMap<Resource, Level>) {
    let blockers = table
        .iter()
        .filter(|(_, v)| !asleep(v))
        .map(|(n, v)| {
            let who = v.name.clone().unwrap_or_else(|| n.clone());
            if n == HOST { format!("{who}: {}", v.reason) } else { format!("{who}: {}", state_name(v.state)) }
        })
        .collect();
    let mut floors = BTreeMap::new();
    for v in table.values() {
        for (r, l) in &v.demand {
            let e = floors.entry(*r).or_insert(*l);
            *e = (*e).max(*l);
        }
    }
    (blockers, floors)
}

/// The frequency for a named level within a table, never above `top` (the caps the host set).
pub fn freq_floor(freqs: &[u64], top: u64, level: Level) -> u64 {
    let mut t: Vec<u64> = freqs.iter().copied().filter(|f| *f <= top).collect();
    if t.is_empty() {
        t = freqs.iter().take(1).copied().collect();
    }
    match level {
        Level::Low => t[0],
        Level::Balanced => t[t.len() / 3],
        Level::High => t[t.len() - 1],
    }
}

fn vote_from(r: VoteRequest, source: &str) -> Vote {
    // (characters, not bytes: truncate() panics inside a multi-byte letter, and the guest chooses the text)
    let reason: String = r.reason.chars().take(200).collect();
    Vote { state: r.state, may_sleep: r.may_sleep, demand: r.demand, reason, seq: r.seq, updated: Some(now()),
           source: source.into(), name: None }
}

// ---------------------------------------------------------------- guest framing
fn send(w: &mut impl Write, v: &Value) -> std::io::Result<()> {
    let b = serde_json::to_vec(v).map_err(std::io::Error::other)?;
    w.write_all(&(b.len() as u32).to_be_bytes())?;
    w.write_all(&b)
}

fn recv(r: &mut impl Read) -> std::io::Result<Value> {
    let mut n = [0u8; 4];
    r.read_exact(&mut n)?;
    let n = u32::from_be_bytes(n);
    if n > MAX_MSG {
        return Err(std::io::Error::other("message too large"));
    }
    let mut b = vec![0u8; n as usize];
    r.read_exact(&mut b)?;
    serde_json::from_slice(&b).map_err(std::io::Error::other)
}

// ---------------------------------------------------------------- system access
/// {vm dir name: vm.json} of the running VMs
fn running_vms() -> BTreeMap<String, Value> {
    vm::names()
        .into_iter()
        .filter(|n| vm::running(&Path::new(vm::VMS).join(n)))
        .map(|n| {
            let c = load_value(Path::new(vm::VMS).join(&n).join("vm.json")).unwrap_or_default();
            (n, c)
        })
        .collect()
}

fn vm_for_cid(cid: u32) -> Option<String> {
    mship_core::vmnet::by_cid(cid).map(|n| n.vm)
}

/// The phone's own vote: what mothershipOS itself needs.
/// `screen_on`: the phone's panel is lit (Power::panel_lit: a VM holding it may have blanked it).
fn host_vote(screen_on: bool) -> Vote {
    let conf = hpower::power_conf();
    let mut hold = vec![];
    if !conf.sleep {
        hold.push("sleep disabled in Settings");
    }
    if screen_on {
        hold.push("screen on");
    }
    // suspended, the phone stops answering the monitor's USB PD and a monitor can wedge (2026-10-19)
    let dp = std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().any(|e| {
        e.file_name().to_string_lossy().contains("-DP-") && rd(e.path().join("status"), "") == "connected"
    });
    if dp {
        hold.push("external display connected");
    }
    // the charge limit is enforced by the driver's poll loop, which does not run while suspended
    let end: u32 = rd(batt().join("charge_control_end_threshold"), "100").parse().unwrap_or(100);
    if end < 100 && rd(batt().join("status"), "") == "Charging" {
        hold.push("charging to the charge limit");
    }
    if conf.stay_awake_usb && rd(udc_state(), "") == "configured" {
        hold.push("USB dev link");
    }
    Vote {
        state: if screen_on { VoteState::Active } else { VoteState::ScreenOff },
        may_sleep: hold.is_empty(),
        demand: BTreeMap::new(),
        reason: if hold.is_empty() { "idle".into() } else { hold.join(", ") },
        seq: 0,
        updated: Some(now()),
        source: "host".into(),
        name: None,
    }
}

fn table_of(path: impl AsRef<Path>) -> Vec<u64> {
    let mut t: Vec<u64> = rd(path, "").split_whitespace().filter_map(|f| f.parse().ok()).collect();
    t.sort();
    t
}

fn apply_floors(floors: &BTreeMap<Resource, Level>) -> BTreeMap<String, Option<u64>> {
    let mut applied = BTreeMap::new();
    let lvl = floors.get(&Resource::Cpu).copied().unwrap_or(Level::Low);
    for p in mship_host::cpu::policies() {
        let b = Path::new(CPUFREQ).join(&p);
        let freqs = table_of(b.join("scaling_available_frequencies"));
        if freqs.is_empty() {
            continue;
        }
        let top = rd(b.join("scaling_max_freq"), "").parse().unwrap_or(freqs[freqs.len() - 1]); // CPU mode + guard caps
        let want = freq_floor(&freqs, top, lvl);
        if rd_u64(b.join("scaling_min_freq")) != want {
            let _ = wr(b.join("scaling_min_freq"), want);
        }
        applied.insert(format!("cpu.{p}"), Some(want));
    }
    let freqs = table_of(gpu().join("available_frequencies"));
    if !freqs.is_empty() {
        let top = rd(gpu().join("max_freq"), "").parse().unwrap_or(freqs[freqs.len() - 1]);
        let want = freq_floor(&freqs, top, floors.get(&Resource::Gpu).copied().unwrap_or(Level::Low));
        if rd_u64(gpu().join("min_freq")) != want {
            let _ = wr(gpu().join("min_freq"), want);
        }
        applied.insert("gpu".into(), Some(want));
    }
    applied.insert("codec".into(), None); // no control yet: Venus clocks follow the decode sessions' declared load
    applied
}

fn usb_ctl(cmd: &str) -> String {
    mship_core::ctl::request(USB_CTL, cmd, Duration::from_secs(10)).unwrap_or_else(|e| format!("error: {e}"))
}

/// Switch a VM's own display output (its mship-vm-display presenter's DRM lease, e.g. the USB-C monitor):
/// SIGUSR1 turns its CRTC off (the monitor loses the signal), SIGUSR2 on again with the last frame.
pub fn vm_display(vm: &str, on: bool) {
    let sock = Path::new(vm::VMS).join(vm).join("display.sock");
    let sock = sock.to_string_lossy();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|p| p.parse::<i32>().ok()) else { continue };
        let Ok(raw) = std::fs::read(e.path().join("cmdline")) else { continue };
        let argv: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
        if argv[0].ends_with(b"mship-presenter") && argv.iter().any(|a| *a == sock.as_bytes()) {
            unsafe { libc::kill(pid, if on { libc::SIGUSR2 } else { libc::SIGUSR1 }) };
        }
    }
}

/// The vote of a VM without a guest adapter, from what the host sees: its display, and its video decoder sessions
/// (crosvm has the decoder's /dev/video* open while the guest decodes).
/// `itself`: the guest suspends itself when nothing in it needs to run ([`sleeps_itself`]), so a dark screen says nothing yet.
fn seen_vote(vm: &str, display_on: bool, itself: bool, name: Option<String>) -> Vote {
    let decoding = decoder_open(vm);
    let demand = if decoding { BTreeMap::from([(Resource::Codec, Level::High)]) } else { BTreeMap::new() };
    let (state, reason) = match (display_on, decoding) {
        (true, _) => (VoteState::Active, "display on"),
        (false, true) => (VoteState::ScreenOff, "display blanked, decoding video"),
        (false, false) if itself => (VoteState::ScreenOff, "display blanked, something in it still runs"),
        (false, false) => (VoteState::ScreenOff, "display blanked"),
    };
    Vote { state, may_sleep: !display_on && !decoding && !itself, demand, reason: reason.into(), seq: 0, updated: Some(now()),
           source: "host".into(), name }
}

/// Does this VM suspend itself (its vm.json has the slot mship.power)?
fn sleeps_itself(conf: &Value) -> bool {
    conf["slots"].as_object().is_some_and(|s| s.values().any(|x| x["contract"] == "mship.power"))
}

/// ms the phone was suspended since it started
fn suspended_ms() -> u64 {
    alarm::clock_ms(libc::CLOCK_BOOTTIME).saturating_sub(alarm::clock_ms(libc::CLOCK_MONOTONIC))
}

/// How long the phone stays awake with its screen off before it may be suspended.
#[derive(Clone, Copy)]
struct Rest {
    since: Instant,
    delay: Duration,
    /// [`suspended_ms`] at that time
    suspended: u64,
}

impl Rest {
    fn new(delay: Duration) -> Self {
        Self { since: Instant::now(), delay, suspended: suspended_ms() }
    }

    /// After a suspend that somebody else asked for, too, the phone stays awake for [`AGAIN`] at least: what blocks sleep
    /// (the USB link) isn't back at the moment of the resume.
    fn resumed(&mut self, suspended: u64, now: Instant) {
        if suspended > self.suspended + SLEPT_MS {
            let left = self.delay.saturating_sub(now.saturating_duration_since(self.since));
            *self = Self { since: now, delay: left.max(AGAIN), suspended };
        }
    }
}

/// The interrupt that ended the last suspend: "35 pm8xxx_rtc_alarm".
fn wake_irq() -> Option<String> {
    let n = rd("/sys/power/pm_wakeup_irq", "");
    let n = n.trim();
    (!n.is_empty()).then(|| irq_name(n, &rd("/proc/interrupts", "")))
}

fn irq_name(n: &str, table: &str) -> String {
    let line = table.lines().find(|l| l.trim_start().strip_prefix(n).is_some_and(|r| r.starts_with(':')));
    match line.and_then(|l| l.split_whitespace().last()) {
        Some(name) => format!("{n} {name}"),
        None => n.to_string(),
    }
}

/// Is the display of `vm` off: its guest blanked it, or mothershipd switched it off by the VM's vote?
fn dark(vm: &str, screens: &BTreeMap<String, bool>, off: &BTreeMap<String, bool>) -> bool {
    screens.get(vm) == Some(&false) || off.get(vm) == Some(&true)
}

/// The VM's crosvm has a video device open.
fn decoder_open(vm: &str) -> bool {
    mship_core::vmm::of(&Path::new(vm::VMS).join(vm)).into_iter().any(|p| {
        std::fs::read_dir(format!("/proc/{p}/fd")).into_iter().flatten().flatten().any(|fd| {
            std::fs::read_link(fd.path()).is_ok_and(|l| l.to_string_lossy().starts_with("/dev/video"))
        })
    })
}

fn socket(vm: &str) -> PathBuf {
    vm::socket(&Path::new(vm::VMS).join(vm))
}

/// Event devices of USB input hardware (the devices the host took back from sleeping VMs).
fn usb_inputs() -> Vec<String> {
    std::fs::read_dir("/sys/class/input")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .filter(|e| std::fs::canonicalize(e.path()).is_ok_and(|p| p.to_string_lossy().contains("/usb")))
        .map(|e| format!("/dev/input/{}", e.file_name().to_string_lossy()))
        .collect()
}

/// Wait for a suspend that was asked for to end: ms it lasted, 0 if there was none. `before`: [`suspended_ms`] before it.
/// systemctl returns before logind has let the programs prepare (at most 5 s) and the sleep hooks have run.
fn wait_suspended(before: u64) -> u64 {
    let (start, mut began) = (Instant::now(), false);
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let ms = suspended_ms().saturating_sub(before);
        if ms > SLEPT_MS {
            return ms;
        }
        let state = std::process::Command::new("systemctl").args(["is-active", "systemd-suspend.service"]).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        let runs = state == "activating" || state == "active";
        began |= runs;
        if (began && !runs) || (!began && start.elapsed() > Duration::from_secs(8)) || start.elapsed() > Duration::from_secs(120) {
            return suspended_ms().saturating_sub(before);
        }
    }
}

fn asleep_text(alarm: Option<u64>, now: u64) -> String {
    match alarm {
        Some(a) => format!("asleep; its next alarm is in {} s", a.saturating_sub(now) / 1000),
        None => "asleep; it set no alarm".into(),
    }
}

fn battery_critical() -> bool {
    let cap: Option<i64> = rd(batt().join("capacity"), "").parse().ok();
    cap.is_some_and(|c| c <= CRITICAL_PCT) && rd(batt().join("status"), "") == "Discharging"
}

// ---------------------------------------------------------------- the domain
struct Frozen {
    since: f64,
    /// CLOCK_BOOTTIME, ms
    from: u64,
    /// its next alarm, CLOCK_BOOTTIME, ms
    alarm: Option<u64>,
    /// it held the USB devices
    usb: bool,
    /// the guest's suspend call, answered "resumed" after the wake
    waiter: Option<vsock::VsockStream>,
}

#[derive(Default)]
struct Inner {
    /// participant -> its vote (VMs keyed by VM dir name)
    entries: BTreeMap<String, Vote>,
    /// VM -> open guest connections (agent, and the sleep helper while asleep)
    sessions: HashMap<String, BTreeSet<u64>>,
    next_session: u64,
    frozen: BTreeMap<String, Frozen>,
    /// VM -> its display output is switched off
    display_off: BTreeMap<String, bool>,
    /// VM -> its guest's display is on, as its presenter sees it (VMs without a guest adapter)
    screens: BTreeMap<String, bool>,
    /// the VM the panel is lent to (the handover's display holder)
    panel_holder: Option<String>,
    slept: BTreeMap<String, SleepStats>,
    /// VM -> it was to be woken while it ran
    crossed: HashMap<String, (Instant, WakeReason)>,
    /// VMs woken so far: a decision to suspend made before the last one doesn't count
    woken: u64,
    /// the phone is about to suspend, or does
    suspending: bool,
    /// ... but a VM runs: wake it then (CLOCK_BOOTTIME, ms)
    guard: Option<u64>,
}

impl Inner {
    /// When the phone has to run next: a sleeping VM's alarm, early enough.
    fn next_wake(&self) -> Option<u64> {
        self.frozen.values().filter_map(|f| f.alarm).map(|a| a.saturating_sub(alarm::EARLY_MS)).chain(self.guard).min()
    }

    /// The VMs whose alarm is due.
    fn due(&self, now: u64) -> Vec<String> {
        self.frozen.iter().filter(|(_, f)| f.alarm.is_some_and(|a| a.saturating_sub(alarm::EARLY_MS) <= now)).map(|(n, _)| n.clone()).collect()
    }
}

pub struct Power {
    inner: Mutex<Inner>,
    /// a VM went to sleep (with [`Self::inner`]): the wake-up watch starts
    slept: Condvar,
    state: Mutex<PowerState>,
    /// the phone's screen went off at, and how long after that it may suspend
    off_since: Mutex<Option<Rest>>,
    /// one freeze or thaw at a time
    gate: Mutex<()>,
    clock: alarm::Clock,
    last_log: Mutex<String>,
    /// the daemon's latest sleep line (Settings › Display shows it)
    pub last_decision: Mutex<String>,
    publish: Box<dyn Fn(&PowerState) + Send + Sync>,
}

impl Power {
    pub fn new(publish: impl Fn(&PowerState) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            slept: Condvar::new(),
            state: Mutex::new(PowerState::default()),
            off_since: Mutex::new(None),
            gate: Mutex::new(()),
            clock: alarm::Clock::new(),
            last_log: Mutex::new(String::new()),
            last_decision: Mutex::new(String::new()),
            publish: Box::new(publish),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let p = self.clone();
        std::thread::Builder::new().name("power-vsock".into()).spawn(move || p.vsock_loop()).unwrap();
        let p = self.clone();
        std::thread::Builder::new().name("power-wake".into()).spawn(move || p.wake_loop()).unwrap();
        let p = self.clone();
        std::thread::Builder::new().name("power-alarm".into()).spawn(move || p.alarm_loop()).unwrap();
    }

    pub fn state(&self) -> PowerState {
        self.state.lock().unwrap().clone()
    }

    pub fn is_asleep(&self, vm: &str) -> bool {
        self.inner.lock().unwrap().frozen.contains_key(vm)
    }

    /// The handover lent the panel to `vm` (None: the host has it).
    pub fn set_panel_holder(&self, vm: Option<String>) {
        self.inner.lock().unwrap().panel_holder = vm;
    }

    /// Is the phone's panel lit? The host's screen flag, unless the panel is lent to a VM whose guest blanked it (its
    /// presenter switched the panel off): then the phone's screen is off although the host never turned it off.
    pub fn panel_lit(&self) -> bool {
        if !hpower::screen_on() {
            return false;
        }
        let i = self.inner.lock().unwrap();
        !i.panel_holder.as_ref().is_some_and(|vm| dark(vm, &i.screens, &i.display_off))
    }

    // ------------------------------------------------ table
    fn table(&self) -> BTreeMap<String, Vote> {
        let t = now();
        let mut out = BTreeMap::from([(HOST.to_string(), host_vote(self.panel_lit()))]);
        let running = running_vms();
        let mut i = self.inner.lock().unwrap();
        i.frozen.retain(|n, _| running.contains_key(n)); // stopped while asleep
        i.screens.retain(|n, _| running.contains_key(n));
        i.slept.retain(|n, _| n == HOST || running.contains_key(n));
        i.crossed.retain(|_, (t, _)| t.elapsed() < CROSSED);
        self.clock.set(i.next_wake()); // a VM killed asleep takes its alarm along
        for (n, conf) in &running {
            let name = Some(mship_core::vmconf::shown_name(Path::new("/"), n, conf["name"].as_str()));
            let v = if let Some(f) = i.frozen.get(n) {
                Vote { state: VoteState::Suspended, may_sleep: true, demand: BTreeMap::new(),
                       reason: asleep_text(f.alarm, alarm::clock_ms(libc::CLOCK_BOOTTIME)), seq: 0,
                       updated: Some(f.since), source: "host".into(), name }
            } else {
                match i.entries.get(n) {
                    Some(e) if t - e.updated.unwrap_or(0.0) <= STALE => Vote { name, ..e.clone() },
                    None if i.screens.contains_key(n) => seen_vote(n, i.screens[n], sleeps_itself(conf), name),
                    e => Vote {
                        state: VoteState::Unknown, may_sleep: false, demand: BTreeMap::new(),
                        reason: match e {
                            None => "starting (no display yet)".into(),
                            Some(e) => format!("no update for {:.0} s", t - e.updated.unwrap_or(0.0)),
                        },
                        seq: 0, updated: e.and_then(|e| e.updated), source: "none".into(), name,
                    },
                }
            };
            out.insert(n.clone(), v);
        }
        // a phone that can't wake for an alarm stays awake for it
        if i.frozen.values().any(|f| f.alarm.is_some()) && let Some(why) = alarm::cannot_wake() {
            let host = out.get_mut(HOST).unwrap();
            host.reason = if host.may_sleep { format!("a VM's alarm: {why}") } else { format!("{}, a VM's alarm: {why}", host.reason) };
            host.may_sleep = false;
        }
        // host-side agents count while their vote is fresh
        for (n, e) in &i.entries {
            if e.source == "host-agent" && !out.contains_key(n) && t - e.updated.unwrap_or(0.0) <= STALE {
                out.insert(n.clone(), e.clone());
            }
        }
        out
    }

    /// A VM's own display output follows its vote: off while its screen is off or it sleeps, on otherwise; VMs
    /// without a vote are left alone.
    fn follow_displays(&self, table: &BTreeMap<String, Vote>) {
        let mut i = self.inner.lock().unwrap();
        for (n, v) in table {
            if n == HOST || v.source == "none" || !Path::new(vm::VMS).join(n).is_dir() {
                continue;
            }
            let off = matches!(v.state, VoteState::ScreenOff | VoteState::Sleeping | VoteState::Suspended);
            if i.display_off.get(n) != Some(&off) {
                i.display_off.insert(n.clone(), off);
                vm_display(n, !off);
                println!("{n}: display {} ({})", if off { "off" } else { "on" }, state_name(v.state));
            }
        }
        i.display_off.retain(|n, _| table.contains_key(n));
    }

    /// When the pass has something to do without anything having changed: the sleep delay is over.
    pub fn due(&self) -> Option<Duration> {
        let Rest { since, delay, .. } = (*self.off_since.lock().unwrap())?;
        let allowed = self.state.lock().unwrap().sleep.allowed;
        allowed.then(|| delay.saturating_sub(since.elapsed()).max(Duration::from_millis(500)))
    }

    // ------------------------------------------------ the pass
    pub fn tick(&self, guard: &GuardState) {
        if battery_critical() {
            println!("battery at {}% and discharging: powering off", rd(batt().join("capacity"), "?"));
            run("systemctl", &["poweroff"]);
            return;
        }
        let woken = self.inner.lock().unwrap().woken;
        let table = self.table();
        let (blockers, floors) = decide(&table);
        self.follow_displays(&table);
        let applied = apply_floors(&floors);
        let st = PowerState {
            contract: "mship.power".into(),
            version: VERSIONS[VERSIONS.len() - 1].into(),
            sleep: SleepVerdict { allowed: blockers.is_empty(), blockers: blockers.clone() },
            floors: floors.clone(),
            applied,
            participants: table,
            guard: guard.clone(),
            slept: self.slept(),
        };
        *self.state.lock().unwrap() = st.clone();
        (self.publish)(&st);
        let line = format!(
            "sleep {}{}",
            if blockers.is_empty() { "allowed".to_string() } else { format!("blocked: {}", blockers.join("; ")) },
            if floors.is_empty() { String::new() } else { format!(" · floors {}", serde_json::to_string(&floors).unwrap()) }
        );
        let mut last = self.last_log.lock().unwrap();
        if *last != line {
            println!("{line}");
            *self.last_decision.lock().unwrap() = line.clone();
            *last = line;
        }
        drop(last);
        self.maybe_suspend(blockers.is_empty(), woken);
    }

    fn slept(&self) -> BTreeMap<String, SleepStats> {
        let i = self.inner.lock().unwrap();
        let mut s = i.slept.clone();
        for (n, f) in &i.frozen {
            s.entry(n.clone()).or_default().alarm_ms = f.alarm;
        }
        s
    }

    /// Suspend-to-idle once the screen has been off for the sleep delay and every participant agrees; after a wake that
    /// did not turn the screen on (an alarm, traffic) as soon as every VM sleeps again.
    fn maybe_suspend(&self, allowed: bool, woken: u64) {
        let lit = self.panel_lit();
        let mut off = self.off_since.lock().unwrap();
        if lit {
            *off = None;
            return;
        }
        let rest = off.get_or_insert_with(|| Rest::new(Duration::from_secs(hpower::power_conf().sleep_delay)));
        rest.resumed(suspended_ms(), Instant::now());
        if !allowed || rest.since.elapsed() < rest.delay {
            return;
        }
        *off = Some(Rest::new(AGAIN)); // the next try, however this one ends
        drop(off);
        {
            // decided from a table that may be old by now: who was woken since, and is an alarm about to be due?
            let mut i = self.inner.lock().unwrap();
            let now = alarm::clock_ms(libc::CLOCK_BOOTTIME);
            if i.woken != woken || i.next_wake().is_some_and(|t| t < now + 3000) {
                return;
            }
            i.suspending = true;
        }
        println!("suspend");
        *self.last_decision.lock().unwrap() = "suspend".into();
        let before = suspended_ms();
        run("systemctl", &["suspend"]);
        let slept = wait_suspended(before);
        let irq = (slept > 0).then(wake_irq).flatten();
        let mut i = self.inner.lock().unwrap();
        i.suspending = false;
        i.guard = None;
        self.clock.set(i.next_wake());
        if slept > 0 {
            let s = i.slept.entry(HOST.into()).or_default();
            s.sleeps += 1;
            s.asleep_ms += slept;
            s.irq = irq.clone();
        }
        drop(i);
        match slept {
            0 => println!("did not suspend"),
            ms => println!("suspended {}.{:03} s, woken by {}", ms / 1000, ms % 1000, irq.as_deref().unwrap_or("?")),
        }
        *self.off_since.lock().unwrap() = Some(Rest::new(AGAIN));
        events::kick();
    }

    /// Alarms of sleeping VMs, and a VM that was woken while the phone went to sleep.
    fn alarm_loop(self: Arc<Self>) {
        loop {
            if !self.clock.wait() {
                println!("mship.alarm: no timer: a phone with a VM's alarm stays awake");
                return;
            }
            let now = alarm::clock_ms(libc::CLOCK_BOOTTIME);
            let due = self.inner.lock().unwrap().due(now);
            for vm in &due {
                self.thaw(vm, WakeReason::Alarm);
            }
            let mut i = self.inner.lock().unwrap();
            if i.guard.is_some_and(|g| g <= now) {
                i.guard = i.suspending.then_some(now + GUARD_MS);
            }
            self.clock.set(i.next_wake());
        }
    }

    // ------------------------------------------------ API
    /// A VM's display as its presenter sees it (the vote of VMs without a guest adapter).
    pub fn set_display(&self, vm: &str, on: bool) {
        if self.inner.lock().unwrap().screens.insert(vm.into(), on) != Some(on) {
            println!("{vm}: guest display {}", if on { "on" } else { "blanked" });
            events::kick();
        }
    }

    /// A VM's guest display as its presenter last saw it (None: not heard of).
    pub fn guest_screen(&self, vm: &str) -> Option<bool> {
        self.inner.lock().unwrap().screens.get(vm).copied()
    }

    pub fn set_vote(&self, participant: &str, r: VoteRequest) {
        self.inner.lock().unwrap().entries.insert(participant.into(), vote_from(r, "host-agent"));
        events::kick();
    }

    // ------------------------------------------------ guest channel (vsock)
    fn guest_session(self: &Arc<Self>, mut conn: vsock::VsockStream, vm: String, sid: u64) {
        let mut hello = false;
        let result = (|| -> std::io::Result<()> {
            loop {
                let m = recv(&mut conn)?;
                let op = m["op"].as_str().unwrap_or_default().to_string();
                let rid = m["id"].clone();
                let reply = |status: i32, extra: Value| {
                    let mut r = json!({"op": "result", "id": rid, "status": status});
                    if let (Some(r), Some(e)) = (r.as_object_mut(), extra.as_object()) {
                        r.extend(e.clone());
                    }
                    r
                };
                match op.as_str() {
                    "hello" => {
                        // the newest both speak
                        let version = VERSIONS.iter().rev().find(|v| m["contract"] == "mship.power" && m["versions"].as_array().is_some_and(|o| o.iter().any(|x| x == *v)));
                        let Some(version) = version else {
                            send(&mut conn, &reply(-71, json!({"error": format!("supported: {VERSIONS:?}")})))?;
                            return Ok(());
                        };
                        hello = true;
                        send(&mut conn, &reply(0, json!({"version": version, "states": ["active", "idle", "screen_off", "sleeping", "suspended"],
                                                          "levels": ["low", "balanced", "high"], "resources": ["cpu", "gpu", "codec"],
                                                          "heartbeat_s": 60, "stale_s": STALE})))?;
                        println!("{vm}: hello {version}");
                    }
                    _ if !hello => send(&mut conn, &reply(-71, json!({"error": "hello first"})))?,
                    "set" => {
                        let r: VoteRequest = match serde_json::from_value(m.clone()) {
                            Ok(r) => r,
                            Err(e) => {
                                send(&mut conn, &reply(-22, json!({"error": e.to_string()})))?;
                                continue;
                            }
                        };
                        let v = vote_from(r, "guest");
                        let old = {
                            let mut i = self.inner.lock().unwrap();
                            let old = i.entries.get(&vm).cloned();
                            if old.as_ref().is_some_and(|o| o.seq > v.seq) {
                                drop(i);
                                send(&mut conn, &reply(-116, json!({"error": "old seq"})))?; // stale or reordered
                                continue;
                            }
                            i.entries.insert(vm.clone(), v.clone());
                            old
                        };
                        if old.is_none_or(|o| (o.state, o.may_sleep, &o.demand) != (v.state, v.may_sleep, &v.demand)) {
                            println!("{vm}: {}{}{} ({})", state_name(v.state), if v.may_sleep { " may sleep" } else { "" },
                                     if v.demand.is_empty() { String::new() } else { format!(" {}", serde_json::to_string(&v.demand).unwrap()) },
                                     v.reason);
                            events::kick();
                        }
                        send(&mut conn, &reply(0, json!({})))?;
                    }
                    "sleep" => {
                        // the guest's own suspend: freeze it, answer "resumed" after the wake
                        let waiter = conn.try_clone().ok();
                        match self.freeze(&vm, waiter, false, None) {
                            Ok(()) => send(&mut conn, &reply(0, json!({})))?,
                            Err(e) => send(&mut conn, &reply(-16, json!({"error": e.0})))?,
                        }
                    }
                    "get_state" => {
                        let st = self.state();
                        send(&mut conn, &reply(0, json!({"sleep_allowed": st.sleep.allowed, "floors": st.floors})))?;
                    }
                    other => send(&mut conn, &reply(-95, json!({"error": format!("unknown op {other}")})))?,
                }
            }
        })();
        if let Err(e) = result {
            println!("{vm}: disconnected ({})", e.kind());
        }
        let mut i = self.inner.lock().unwrap();
        let last = i.sessions.get_mut(&vm).map(|s| {
            s.remove(&sid);
            s.is_empty()
        });
        if last == Some(true) {
            // no connection left: no vote, it blocks
            i.sessions.remove(&vm);
            i.entries.remove(&vm);
            events::kick();
        }
    }

    fn vsock_loop(self: Arc<Self>) {
        let l = match vsock::VsockListener::bind_with_cid_port(libc::VMADDR_CID_ANY, POWER_VSOCK_PORT) {
            Ok(l) => l,
            Err(e) => {
                println!("mship.power: cannot listen on vsock port {POWER_VSOCK_PORT}: {e}");
                return;
            }
        };
        println!("mship.power: listening on vsock port {POWER_VSOCK_PORT}");
        for conn in l.incoming().flatten() {
            let cid = conn.peer_addr().map(|a| a.cid()).unwrap_or(0);
            let Some(vm) = vm_for_cid(cid) else {
                println!("cid {cid}: not a configured VM, closing");
                continue;
            };
            let sid = {
                let mut i = self.inner.lock().unwrap();
                i.next_session += 1;
                let sid = i.next_session;
                i.sessions.entry(vm.clone()).or_default().insert(sid);
                sid
            };
            let p = self.clone();
            std::thread::spawn(move || p.guest_session(conn, vm, sid));
        }
    }

    // ------------------------------------------------ VM sleep (host-side freeze)
    /// Put a running crosvm VM to sleep. `by_guest`: it suspended itself and is parked already. `alarm`: when it has to run
    /// again (CLOCK_BOOTTIME, ms).
    pub fn freeze(&self, vm_name: &str, waiter: Option<vsock::VsockStream>, by_guest: bool, alarm: Option<u64>) -> Result<()> {
        let _gate = self.gate.lock().unwrap();
        if self.inner.lock().unwrap().frozen.contains_key(vm_name) {
            return Ok(());
        }
        let d = Path::new(vm::VMS).join(vm_name);
        if !vm::running(&d) || !d.join("crosvm.sock").exists() {
            return fail("not a running crosvm VM");
        }
        let crossed = self.inner.lock().unwrap().crossed.remove(vm_name);
        if by_guest && let Some((_, reason)) = crossed.filter(|(t, _)| t.elapsed() < CROSSED) {
            // what should wake it came while it went to sleep
            println!("{vm_name}: suspended itself, runs again ({})", reason.name());
            let mut i = self.inner.lock().unwrap();
            let s = i.slept.entry(vm_name.into()).or_default();
            s.sleeps += 1;
            *s.wakes.entry(reason).or_default() += 1;
            s.last_wake = Some(reason);
            drop(i);
            return crosvm::resume(&socket(vm_name)).or_else(|e| fail(format!("crosvm resume failed: {e}")));
        }
        self.inner.lock().unwrap().frozen.insert(vm_name.into(),
            Frozen { since: now(), from: alarm::clock_ms(libc::CLOCK_BOOTTIME), alarm: None, usb: false, waiter });
        let owner = serde_json::from_str::<Value>(&usb_ctl("status")).ok().and_then(|v| v["owner"].as_str().map(String::from));
        if owner.as_deref() == Some(vm_name) {
            // take the keyboard/mouse back: the host watches them for the wake-up
            let taken = usb_ctl(&format!("detach {vm_name} user")).starts_with("ok");
            if let Some(f) = self.inner.lock().unwrap().frozen.get_mut(vm_name) {
                f.usb = taken;
            }
        }
        if let Err(e) = crosvm::suspend(&socket(vm_name)) {
            self.thaw_now(vm_name, WakeReason::Other);
            return fail(format!("crosvm suspend failed: {e}"));
        }
        crate::handover::ctl(&d.to_string_lossy(), "asleep"); // it can't stop its vibration now
        vm_display(vm_name, false);
        let mut i = self.inner.lock().unwrap();
        i.display_off.insert(vm_name.into(), true);
        i.slept.entry(vm_name.into()).or_default().sleeps += 1;
        let usb = i.frozen.get_mut(vm_name).is_some_and(|f| {
            f.alarm = alarm;
            f.usb
        });
        self.clock.set(i.next_wake());
        println!("{vm_name}: asleep{}{}", alarm.map_or(String::new(), |a| format!(", alarm in {} s", a.saturating_sub(alarm::clock_ms(libc::CLOCK_BOOTTIME)) / 1000)),
                 if usb { " (USB devices back on the host)" } else { "" });
        drop(i);
        self.slept.notify_all();
        events::kick();
        Ok(())
    }

    /// Something is there for a VM: it runs if it slept. false: it doesn't sleep (one just falling asleep runs again).
    pub fn wake(&self, vm_name: &str, reason: WakeReason) -> bool {
        if self.thaw(vm_name, reason) {
            return true;
        }
        self.inner.lock().unwrap().crossed.insert(vm_name.into(), (Instant::now(), reason));
        // parked, and mothershipd doesn't know (it restarted since): harmless for one that runs
        if reason != WakeReason::Network && vm::running(&Path::new(vm::VMS).join(vm_name)) {
            let _ = crosvm::resume(&socket(vm_name));
        }
        false
    }

    pub fn thaw(&self, vm_name: &str, why: WakeReason) -> bool {
        let _gate = self.gate.lock().unwrap();
        self.thaw_now(vm_name, why)
    }

    fn thaw_now(&self, vm_name: &str, why: WakeReason) -> bool {
        let f = {
            let mut i = self.inner.lock().unwrap();
            let Some(f) = i.frozen.remove(vm_name) else { return false };
            let s = i.slept.entry(vm_name.into()).or_default();
            s.asleep_ms += alarm::clock_ms(libc::CLOCK_BOOTTIME).saturating_sub(f.from);
            *s.wakes.entry(why).or_default() += 1;
            s.last_wake = Some(why);
            i.woken += 1;
            if i.suspending {
                i.guard = Some(alarm::clock_ms(libc::CLOCK_BOOTTIME) + GUARD_MS);
            }
            self.clock.set(i.next_wake());
            f
        };
        vm_display(vm_name, true); // stays off if the guest itself blanked it
        // the next pass switches it off again if the guest is still blanked
        self.inner.lock().unwrap().display_off.insert(vm_name.into(), false);
        let ok = crosvm::resume(&socket(vm_name)).is_ok();
        if f.usb {
            usb_ctl(&format!("attach {vm_name}"));
        }
        if let Some(mut w) = f.waiter {
            // the guest's suspend call returns: its resume path runs (GNOME shows the lock screen)
            let _ = send(&mut w, &json!({"op": "resumed", "id": 0, "reason": why.name()}));
        }
        // keep its pre-sleep vote (it could not refresh it while frozen)
        if let Some(e) = self.inner.lock().unwrap().entries.get_mut(vm_name) {
            e.updated = Some(now());
        }
        println!("{vm_name}: woken ({}){}{}", why.name(),
                 f.alarm.filter(|_| why == WakeReason::Alarm).map_or(String::new(), |a| format!(", {} ms before its alarm", a as i64 - alarm::clock_ms(libc::CLOCK_BOOTTIME) as i64)),
                 if ok { "" } else { ", crosvm resume FAILED" });
        events::kick();
        ok
    }

    /// While a VM sleeps with its USB devices on the host: grab their input devices (the home screen does not see the wake-up
    /// keystroke) and wake the VMs on the first key, button or motion.
    fn wake_loop(self: Arc<Self>) {
        let mut fds: BTreeMap<String, i32> = BTreeMap::new();
        let close_all = |fds: &mut BTreeMap<String, i32>| {
            for fd in fds.values() {
                unsafe { libc::close(*fd) };
            }
            fds.clear();
        };
        loop {
            let sleepers = |i: &Inner| i.frozen.iter().filter(|(_, f)| f.usb).map(|(n, _)| n.clone()).collect::<Vec<String>>();
            let mut i = self.inner.lock().unwrap();
            if sleepers(&i).is_empty() {
                close_all(&mut fds);
                i = self.slept.wait_while(i, |i| sleepers(i).is_empty()).unwrap();
            }
            let sleepers = sleepers(&i);
            drop(i);
            for dev in usb_inputs() {
                if fds.contains_key(&dev) {
                    continue;
                }
                let c = std::ffi::CString::new(dev.clone()).unwrap();
                let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };
                if fd >= 0 {
                    unsafe { libc::ioctl(fd, EVIOCGRAB, 1) };
                    fds.insert(dev, fd);
                }
            }
            if fds.is_empty() {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            let mut pfds: Vec<libc::pollfd> = fds.values().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
            unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 2000) };
            let mut woke = false;
            let mut dead = vec![];
            for p in pfds.iter().filter(|p| p.revents != 0) {
                let mut buf = [0u8; 24 * 64];
                let n = unsafe { libc::read(p.fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    dead.push(p.fd); // unplugged
                    continue;
                }
                // struct input_event (64-bit): timeval (16), type u16, code u16, value i32
                for ev in buf[..n as usize].as_chunks::<24>().0 {
                    let typ = u16::from_ne_bytes([ev[16], ev[17]]);
                    let val = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                    if (typ == EV_KEY && val == 1) || typ == EV_REL || typ == EV_ABS {
                        woke = true;
                    }
                }
            }
            fds.retain(|_, fd| {
                let d = dead.contains(fd);
                if d {
                    unsafe { libc::close(*fd) };
                }
                !d
            });
            if woke {
                close_all(&mut fds); // release before the devices go back to the VM
                for v in &sleepers {
                    self.thaw(v, WakeReason::Input);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vote(state: VoteState, may_sleep: bool, demand: &[(Resource, Level)]) -> Vote {
        Vote { state, may_sleep, demand: demand.iter().copied().collect(), reason: state_name(state), seq: 0,
               updated: None, source: "guest".into(), name: None }
    }

    /// The screen has been off for long when a suspend ends that mothershipd did not start: not suspended again at once.
    #[test]
    fn stays_awake_after_any_resume() {
        let t = Instant::now();
        let left = |r: &Rest, now: Instant| r.delay.saturating_sub(now.saturating_duration_since(r.since));
        let s = Duration::from_secs;
        let mut r = Rest { since: t, delay: s(10), suspended: 500 };
        r.resumed(505, t + s(100));
        assert_eq!(left(&r, t + s(100)), s(0), "no suspend: nothing starts again");
        r.resumed(15_500, t + s(100));
        assert_eq!(left(&r, t + s(100)), AGAIN);
        r.resumed(15_500, t + s(101));
        assert_eq!(left(&r, t + s(101)), s(0), "one resume counts once");
        let mut r = Rest { since: t, delay: s(10), suspended: 500 };
        r.resumed(15_500, t + s(4));
        assert_eq!(left(&r, t + s(4)), s(6), "the rest of the delay stays");
    }

    #[test]
    fn a_display_is_dark_by_its_guest_or_by_our_order() {
        let m = |on: bool| BTreeMap::from([("a".to_string(), on)]);
        assert!(dark("a", &m(false), &m(false)));
        assert!(dark("a", &m(true), &m(true)), "switched off by the VM's vote, the guest didn't blank");
        assert!(!dark("a", &m(true), &m(false)));
        assert!(!dark("b", &m(false), &m(true)));
    }

    #[test]
    fn all_agree() {
        let t = BTreeMap::from([(HOST.to_string(), vote(VoteState::ScreenOff, true, &[])),
                                ("vm".to_string(), vote(VoteState::Suspended, true, &[]))]);
        assert_eq!(decide(&t), (vec![], BTreeMap::new()));
    }

    #[test]
    fn unknown_vm_blocks() {
        let mut v = vote(VoteState::Unknown, false, &[]);
        v.name = Some("Ubuntu".into());
        let t = BTreeMap::from([(HOST.to_string(), vote(VoteState::ScreenOff, true, &[])), ("vm".to_string(), v)]);
        assert_eq!(decide(&t).0, ["Ubuntu: unknown"]);
    }

    #[test]
    fn screen_off_needs_may_sleep() {
        assert!(!asleep(&vote(VoteState::ScreenOff, false, &[])));
        assert!(asleep(&vote(VoteState::Idle, true, &[])));
        assert!(!asleep(&vote(VoteState::Active, true, &[]))); // in use: never, whatever it says
        assert!(asleep(&vote(VoteState::Sleeping, false, &[])));
    }

    #[test]
    fn highest_floor_wins() {
        let t = BTreeMap::from([
            ("a".to_string(), vote(VoteState::Active, false, &[(Resource::Cpu, Level::Balanced)])),
            ("b".to_string(), vote(VoteState::Active, false, &[(Resource::Cpu, Level::High), (Resource::Codec, Level::Low)])),
        ]);
        assert_eq!(decide(&t).1, BTreeMap::from([(Resource::Cpu, Level::High), (Resource::Codec, Level::Low)]));
    }

    #[test]
    fn floor_respects_cap() {
        let t = [300, 600, 900, 1200, 1500, 1800];
        assert_eq!(freq_floor(&t, 1800, Level::Low), 300);
        assert_eq!(freq_floor(&t, 1800, Level::Balanced), 900);
        assert_eq!(freq_floor(&t, 1200, Level::High), 1200); // never above the cap
    }

    #[test]
    fn a_vm_that_sleeps_itself_blocks_until_it_does() {
        assert!(asleep(&seen_vote("none", false, false, None)));
        assert!(!asleep(&seen_vote("none", false, true, None)));
        assert!(sleeps_itself(&json!({"slots": {"system_power": {"contract": "mship.power", "version": "1.1"}}})));
        assert!(!sleeps_itself(&json!({"slots": {"power": {"contract": "mship.display-power", "version": "1.0"}}})));
    }

    fn frozen(alarm: Option<u64>) -> Frozen {
        Frozen { since: 0.0, from: 0, alarm, usb: false, waiter: None }
    }

    #[test]
    fn the_earliest_alarm_wakes_the_phone_and_only_its_vm() {
        let mut i = Inner::default();
        assert_eq!(i.next_wake(), None);
        i.frozen.insert("silent".into(), frozen(None));
        assert_eq!(i.next_wake(), None);
        i.frozen.insert("late".into(), frozen(Some(900_000)));
        i.frozen.insert("early".into(), frozen(Some(300_000)));
        assert_eq!(i.next_wake(), Some(300_000 - alarm::EARLY_MS));
        assert!(i.due(300_000 - alarm::EARLY_MS - 1).is_empty());
        assert_eq!(i.due(300_000 - alarm::EARLY_MS), ["early"]);
        // killed with its alarm: the other's is next
        i.frozen.remove("early");
        assert_eq!(i.next_wake(), Some(900_000 - alarm::EARLY_MS));
        // in the past, and before the lead: at once
        i.frozen.insert("past".into(), frozen(Some(5)));
        assert_eq!((i.next_wake(), i.due(10)), (Some(0), vec!["past".to_string()]));
    }

    #[test]
    fn a_vm_woken_while_the_phone_falls_asleep_wakes_it() {
        let mut i = Inner { suspending: true, guard: Some(7000), ..Default::default() };
        i.frozen.insert("b".into(), frozen(Some(60_000)));
        assert_eq!(i.next_wake(), Some(7000));
    }

    #[test]
    fn names_the_irq() {
        let t = "           CPU0\n 35:  1  pmic_arb 6357248 Edge      pm8xxx_rtc_alarm\n135: 0 GICv3 5 Level other\n";
        assert_eq!(irq_name("35", t), "35 pm8xxx_rtc_alarm");
        assert_eq!(irq_name("5", t), "5");
    }

    #[test]
    fn framing() {
        let mut buf = vec![];
        send(&mut buf, &json!({"op": "hello"})).unwrap();
        assert_eq!(&buf[..4], &(14u32).to_be_bytes()); // {"op":"hello"}
        assert_eq!(recv(&mut buf.as_slice()).unwrap(), json!({"op": "hello"}));
    }
}
