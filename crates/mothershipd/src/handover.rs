//! Hardware handover: lend hardware to VMs, take it back.
//!
//! What there is comes from the handle registry (`handles`): every assignable group has one assigned owner
//! (mothershipOS or a VM) in /var/lib/mothership/config/hardware.json (a VM's page › Hardware), and is lent the way its
//! handles say: with the screen (`while_shown`: they move with the shown VM) or while the VM runs. A group whose
//! handles have a control socket is lent through it (`attach <vm> [arg]`, `detach <vm> <reason> [arg]`); handles
//! every VM gets (`every_vm`) need no handover.
//!
//! Nothing is lent silently in vain: what can't be lent to a VM (mship_core::handle::can_lend, or its service refuses) is
//! refused with the reason, an assignment that can't take effect isn't kept, and how far each lent group got in the guest
//! is asked of its service and published ([`HandoverState::states`]).
//!
//! mothershipd lends the session's groups itself: display = panel + touchscreen + power key. VMs with
//! "display_mode": "lease" (crosvm + mship-vm-display) get the panel itself: sway leases the panel's connector to the
//! VM's presenter (`swaymsg lease_output <connector> on`) and gets it back on take. Other VMs: their window fullscreen
//! at scale one. Either way the host idle timeout is off while a VM has the display, and touch goes to the VM (its
//! input bridge, `<vm dir>/input.ctl`). The buttons group is the volume keys, internet the shared internet
//! (mship-net), display-ext the USB-C external display, leased to the VM's presenter (sway itself never uses it).

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use mship_core::api::{HandoverState, When};
use mship_core::handle::{DISPLAY_STATE, GroupState, Handle, INPUT_STATE, Lend, Progress, Report, Seen, can_lend};
use mship_host::util::{Result, fail, load_value};
use mship_host::vm;

use crate::handles::Registry;
use crate::session;

/// the panel's connector and the session's scale on it (mship_core::device)
fn out() -> String {
    mship_core::device::panel_output()
}

fn session_scale() -> String {
    mship_core::device::panel().map_or(2.0, |p| p.scale).to_string()
}

/// display-ext: leased to a VM, never sway's
fn ext_out() -> String {
    mship_core::device::output("display-ext")
}
use mship_core::vmdata::HARDWARE as ASSOC;
/// a repeated toggle (re-announced key state) is ignored; well under the shortest home hold (1 s, the volume pair), so
/// one begun right after a hand-over counts
const DEBOUNCE: Duration = Duration::from_millis(500);
/// private: who holds what, for mothershipd's own restart only
const RECOVER: &str = "/run/mothership/handover.recover";
/// how often the services are asked how far their groups got: only while mothershipOS's own screen is seen, or a group
/// was lent just now
const WATCH: Duration = Duration::from_secs(2);
/// a guest without a driver connection this long after a group was lent has none (Android takes under 30 s to start)
const NO_DRIVER: Duration = Duration::from_secs(60);

fn conf(d: &Path) -> serde_json::Value {
    load_value(d.join("vm.json")).unwrap_or_default()
}

/// The VM's presenter shows it through a DRM lease: every launcher does; only a vm.json that says "window" doesn't.
/// (A package may leave display_mode out, as the store's PixelOS 16 did: without the lease its panel stayed dark.)
fn leased(d: &str) -> bool {
    lease_mode(&conf(Path::new(d)))
}

fn lease_mode(vm: &serde_json::Value) -> bool {
    vm["display_mode"].as_str() != Some("window")
}

fn base(d: &str) -> String {
    Path::new(d).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Ask a device service (datagram, one reply): its answer.
fn request(path: &str, cmd: &str) -> std::result::Result<String, String> {
    mship_core::ctl::request(path, cmd, Duration::from_secs(5)).map_err(|e| format!("its service doesn't answer ({e})"))
}

/// The VM's input bridge (mship-vm-inputd): `<vm dir>/input.ctl`.
fn ctl(d: &str, msg: &str) -> bool {
    let path = Path::new(d).join("input.ctl");
    path.exists() && UnixDatagram::unbound().is_ok_and(|s| s.send_to(msg.as_bytes(), &path).is_ok())
}

/// Each running VM's display handles into its directory (mship_core::device::DISPLAY_HELD): its presenter shows the
/// VM on the display they name (mship_core::device::vm_output), and follows when they change.
fn write_display_held(st: &BTreeMap<String, String>) {
    for d in vm::running_dirs() {
        let ds = d.to_string_lossy();
        let held: Vec<&str> = ["display", "display-ext"].into_iter().filter(|it| st.get(*it).is_some_and(|h| *h == ds)).collect();
        let want = held.iter().map(|h| format!("{h}\n")).collect::<String>();
        let path = d.join(mship_core::device::DISPLAY_HELD);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(want.as_str()) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, &want).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

/// The host's idle timeout (swayidle, in the session): off while a VM has the display.
pub fn idle(on: bool) {
    session::pkill("swayidle");
    if on {
        let _ = session::spawn(&["/usr/local/bin/mship", "idle"], &[], None);
    }
}

struct Inner {
    /// who holds each item now: "host" | VM dir
    st: BTreeMap<String, String>,
    /// a leased VM's display, taken back for the power key's screen off
    resume: Option<String>,
    changed_at: Option<Instant>,
    /// a lend that failed: group -> (VM name, why); until it succeeds, or the VM stops
    refused: BTreeMap<String, (String, String)>,
    lent_at: BTreeMap<String, Instant>,
    /// groups whose service went away while a VM (dir) had them: they go back to it with the service
    away: BTreeMap<String, String>,
    /// the VMs (dirs) whose guest is up: groups that need its driver may go to them
    up: BTreeSet<String>,
    /// what the service of a lent group said last
    reports: BTreeMap<String, Report>,
    published: BTreeMap<String, GroupState>,
}

/// Where it works: the phone, or a test's folder and services.
struct Env {
    vms: PathBuf,
    assoc: PathBuf,
    recover: PathBuf,
    running: fn(&Path) -> bool,
    ask: Box<dyn Fn(&str, &str) -> std::result::Result<String, String> + Send + Sync>,
    /// what is wrong with the brightness of the VM that has the display (brightness.rs)
    light: Light,
}

type Light = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// How far a group without a service got: what the VM's presenter and input bridge saw.
fn seen(d: &Path, group: &str, light: &Light) -> Report {
    let of = |file: &str, who: &str| match Seen::load(&d.join(file)) {
        Some(Ok(groups)) => groups.get(group).cloned(),
        Some(Err(())) => Some(Report::new(Progress::Lent, format!("the VM's {who} stopped"))),
        None => None,
    };
    let input = of(INPUT_STATE, "input bridge");
    let unknown = || Report::new(Progress::Unchecked, "");
    if group == "buttons" {
        return input.unwrap_or_else(unknown);
    }
    let r = of(DISPLAY_STATE, "presenter").unwrap_or_else(unknown);
    if let Some(i) = input.filter(|i| i.state < Progress::Unchecked) {
        return i; // no touch
    }
    match (group == "display" && r.state >= Progress::Ready && r.why.is_empty()).then(|| light(&base(&d.to_string_lossy()))).flatten() {
        Some(why) => Report::new(r.state, why),
        None => r,
    }
}

impl Env {
    fn phone(light: Light) -> Self {
        Self { vms: vm::VMS.into(), assoc: ASSOC.into(), recover: RECOVER.into(), running: vm::running, ask: Box::new(request), light }
    }
}

pub struct Handover {
    inner: Mutex<Inner>,
    /// someone may look at the states now ([`Self::looked_at`]), and what tells the asking thread
    looked: (Mutex<bool>, Condvar),
    reg: Arc<Registry>,
    publish: Box<dyn Fn(HandoverState) + Send + Sync>,
    env: Env,
}

/// who holds a group now ("host" | VM dir)
fn holder(i: &Inner, item: &str) -> String {
    i.st.get(item).cloned().unwrap_or_else(|| "host".into())
}

impl Handover {
    pub fn new(reg: Arc<Registry>, light: impl Fn(&str) -> Option<String> + Send + Sync + 'static, publish: impl Fn(HandoverState) + Send + Sync + 'static) -> Self {
        Self::with(Env::phone(Box::new(light)), reg, publish)
    }

    fn with(env: Env, reg: Arc<Registry>, publish: impl Fn(HandoverState) + Send + Sync + 'static) -> Self {
        let mut st: BTreeMap<String, String> = reg.groups().into_iter().map(|g| (g.name, "host".to_string())).collect();
        if let Some(old) = load_value(&env.recover).and_then(|v| serde_json::from_value::<BTreeMap<String, String>>(v).ok()) {
            for (i, d) in old {
                if d == "host" || (env.running)(Path::new(&d)) {
                    st.insert(i, d);
                }
            }
        }
        let inner = Inner { st, resume: None, changed_at: None, refused: BTreeMap::new(), lent_at: BTreeMap::new(), away: BTreeMap::new(), up: BTreeSet::new(), reports: BTreeMap::new(), published: BTreeMap::new() };
        Self { inner: Mutex::new(inner), looked: Default::default(), reg, publish: Box::new(publish), env }
    }

    fn all(&self) -> Vec<String> {
        self.reg.groups().into_iter().map(|g| g.name).collect()
    }

    // ------------------------------------------------ the assignment map (a setting: kept in a file)
    fn assoc_file(&self) -> BTreeMap<String, String> {
        load_value(&self.env.assoc).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
    }

    /// {group: "host" | VM name}, for every group there is now (an assignment of a group that is gone is kept in
    /// the file for when it comes back)
    pub fn assoc(&self) -> BTreeMap<String, String> {
        let a = self.assoc_file();
        self.all().into_iter().map(|g| { let o = a.get(&g).cloned().unwrap_or_else(|| "host".into()); (g, o) }).collect()
    }

    /// The registry changed or device services (re)started: hardware is hot-plugged. A group a running VM has stays with
    /// it, assigned or given by name, and is lent to it again when its service restarted (the new process doesn't know it
    /// was lent). One nobody has goes to the VM that had it when its service went away, else to the running VM it is
    /// assigned to, if it may be lent now (screen groups only to the shown VM).
    pub fn handles_changed(&self, started: &[String]) {
        let mut i = self.inner.lock().unwrap();
        let all = self.all();
        for g in &all {
            i.st.entry(g.clone()).or_insert_with(|| "host".into());
        }
        // a group whose service went away is held by nobody until the service is back
        let Inner { st, away, .. } = &mut *i;
        for (g, h) in st.iter_mut() {
            if !all.contains(g) && *h != "host" {
                println!("handover: {g} unplugged from {} (its service is gone)", base(h));
                away.insert(g.clone(), std::mem::replace(h, "host".into()));
            }
        }
        let shown = holder(&i, "display");
        let mut lend: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let runs = |d: &str| (self.env.running)(Path::new(d));
        for (g, owner) in self.assoc() {
            let had = i.away.remove(&g).filter(|d| runs(d));
            let has = holder(&i, &g);
            if has != "host" && runs(&has) {
                if self.reg.services(&g).iter().any(|s| started.contains(s)) {
                    lend.entry(has).or_default().push(g);
                }
                continue;
            }
            let d = match had {
                Some(d) => d,
                None if owner == "host" => continue,
                None => {
                    let d = self.env.vms.join(&owner);
                    d.canonicalize().unwrap_or(d).to_string_lossy().into_owned()
                }
            };
            let Some(group) = self.reg.group(&g) else { continue };
            if !runs(&d) || (group.lend == Lend::WhileShown && shown != d) || (group.needs_guest && !i.up.contains(&d)) {
                continue;
            }
            lend.entry(d).or_default().push(g);
        }
        for (d, groups) in lend {
            println!("handover: hot-plugging {} into {}", groups.join(", "), base(&d));
            self.give_locked(&mut i, Path::new(&d), Some(groups));
        }
        self.done(&mut i);
    }

    fn assoc_save(&self, new: &BTreeMap<String, String>) -> Result<()> {
        // a fresh root has no config directory yet
        if let Some(dir) = self.env.assoc.parent() {
            std::fs::create_dir_all(dir).map_err(|e| mship_host::util::Error(format!("{}: {e}", dir.display())))?;
        }
        mship_core::vmdata::change(&self.env.assoc, Some(session::user()), |a| a.extend(new.clone()))
            .map_err(|e| mship_host::util::Error(format!("{}: {e}", self.env.assoc.display())))?;
        Ok(())
    }

    // ------------------------------------------------ what becomes of an assignment
    /// A group for a VM (its directory): Ok(a warning, if any) or why not.
    fn may_lend(&self, group: &str, d: &Path) -> std::result::Result<Option<String>, String> {
        let Some(g) = self.reg.group(group) else { return Err("its service isn't running".into()) };
        let Some(vm) = load_value(d.join("vm.json")) else { return Err(format!("no VM {}", d.display())) };
        let list = self.reg.list();
        can_lend(&g, list.handles.iter().map(|i| &i.handle as &Handle), &vm)
    }

    /// The VM (by name) runs, and its guest isn't known to be up yet.
    fn booting(&self, i: &Inner, vm: &str) -> bool {
        let d = self.env.vms.join(vm);
        let d = d.canonicalize().unwrap_or(d);
        (self.env.running)(&d) && !i.up.contains(d.to_string_lossy().as_ref())
    }

    /// Every group a VM holds or is assigned, and how far it got.
    fn states(&self, i: &Inner) -> BTreeMap<String, GroupState> {
        let assoc = self.assoc_file();
        let mut out = BTreeMap::new();
        for g in self.all().iter().chain(assoc.keys()) {
            let held = holder(i, g);
            let owner = assoc.get(g).map_or("host", String::as_str);
            let vm = if held != "host" { base(&held) } else { owner.to_string() };
            if vm == "host" || out.contains_key(g) {
                continue;
            }
            let fit = self.may_lend(g, &self.env.vms.join(&vm));
            let mut report = if held != "host" {
                i.reports.get(g).cloned().unwrap_or_else(|| Report::new(if self.reg.controls(g).is_empty() { Progress::Unchecked } else { Progress::Lent }, ""))
            } else if let Some((_, why)) = i.refused.get(g).filter(|(v, _)| *v == vm) {
                Report::new(Progress::Refused, why)
            } else if let Err(why) = &fit {
                Report::new(Progress::Refused, why)
            } else if self.reg.group(g).is_some_and(|g| g.needs_guest) && self.booting(i, &vm) {
                Report::new(Progress::Assigned, "it is lent once the VM shows its first picture")
            } else {
                Report::new(Progress::Assigned, "")
            };
            if report.why.is_empty() && report.state != Progress::Working {
                if let Ok(Some(warning)) = fit {
                    report.why = warning;
                } else if report.state == Progress::Lent && i.lent_at.get(g).is_some_and(|t| t.elapsed() > NO_DRIVER) {
                    report.why = format!("nothing in the VM has connected to it in {} s", NO_DRIVER.as_secs());
                }
            }
            out.insert(g.clone(), GroupState { vm, report });
        }
        out
    }

    /// Ask the services how far their lent groups got; publish what changed.
    pub fn look(&self) {
        let held: Vec<(String, String, Vec<(String, Option<String>)>)> = {
            let i = self.inner.lock().unwrap();
            i.st.iter().filter(|(_, d)| *d != "host").map(|(g, d)| (g.clone(), d.clone(), self.reg.controls(g))).collect()
        };
        // without the lock: a slow service holds up no handover
        let answers: Vec<(String, String, Report)> = held
            .into_iter()
            .filter_map(|(g, d, controls)| {
                let ask = |(sock, arg): (String, Option<String>)| match (self.env.ask)(&sock, format!("state {} {}", base(&d), arg.unwrap_or_default()).trim_end()) {
                    Ok(r) => Report::parse(&r),
                    Err(e) => Report::new(Progress::Unchecked, e),
                };
                if controls.is_empty() {
                    let r = seen(Path::new(&d), &g, &self.env.light);
                    return Some((g, d, r));
                }
                // a group of several: as far as the one that is furthest behind
                let r = controls.into_iter().map(ask).min_by_key(|r| r.state)?;
                Some((g, d, r))
            })
            .collect();
        let mut i = self.inner.lock().unwrap();
        for (g, d, r) in answers {
            if holder(&i, &g) == d {
                i.reports.insert(g, r);
            }
        }
        let now = self.states(&i);
        if now != i.published {
            self.published(&mut i, now);
        }
    }

    /// Asked while someone may look at the states, and while a group lent just now can still come up.
    pub fn watch(self: Arc<Self>) {
        std::thread::Builder::new().name("handle-states".into()).spawn(move || loop {
            self.look();
            std::thread::sleep(WATCH);
            loop {
                let looked = self.looked.0.lock().unwrap();
                let soon = |i: &Inner| i.lent_at.values().any(|t| t.elapsed() < NO_DRIVER + WATCH);
                if *looked || soon(&self.inner.lock().unwrap()) {
                    break;
                }
                drop(self.looked.1.wait(looked));
            }
        }).unwrap();
    }

    /// mothershipOS's own screen is seen, or not.
    pub fn looked_at(&self, now: bool) {
        *self.looked.0.lock().unwrap() = now;
        self.looked.1.notify_all();
    }

    fn published(&self, i: &mut Inner, states: BTreeMap<String, GroupState>) {
        i.published = states.clone();
        (self.publish)(HandoverState { holders: i.st.clone(), assoc: self.assoc(), states });
    }

    pub fn holders(&self) -> BTreeMap<String, String> {
        self.inner.lock().unwrap().st.clone()
    }

    pub fn state(&self) -> HandoverState {
        let i = self.inner.lock().unwrap();
        HandoverState { holders: i.st.clone(), assoc: self.assoc(), states: self.states(&i) }
    }

    fn done(&self, i: &mut Inner) -> BTreeMap<String, String> {
        i.changed_at = Some(Instant::now());
        write_display_held(&i.st);
        // survives a mothershipd restart while VMs hold hardware
        let tmp = self.env.recover.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_string(&i.st).unwrap()).is_ok() {
            let _ = mship_host::util::set_mode(&tmp, 0o600);
            let _ = std::fs::rename(&tmp, &self.env.recover);
        }
        let states = self.states(i);
        self.published(i, states);
        i.st.clone()
    }

    // ------------------------------------------------ screen
    fn show_vm(d: &str) {
        // sway doesn't have the panel: the VM's presenter has it already, and the VM may have switched it off. All that
        // the host could light then is the backlight, behind a dark panel.
        if leased(d) && session::outputs().is_some_and(|o| !o.contains(&out())) {
            return idle(false);
        }
        crate::screen::panel(true);
        if leased(d) {
            session::sway(&["lease_output", &out(), "on"]); // the VM's presenter takes it
        } else {
            session::sway(&["workspace", "number", "2"]);
            session::sway(&["output", &out(), "scale", "1"]);
            session::sway(&["[workspace=\"^2$\"]", "fullscreen", "enable"]);
        }
        idle(false); // the VM is in charge of its screen; the host would blank it under a grabbed touchscreen
    }

    fn show_host(prev: Option<&str>) {
        if prev.is_some_and(leased) {
            session::sway(&["lease_output", &out(), "off"]); // revoke: the panel comes back to sway as a new output
            for _ in 0..30 {
                if session::outputs().is_some_and(|o| o.iter().any(|n| *n == out())) {
                    break; // sway has it again: configure it
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        session::sway(&["output", &out(), "scale", &session_scale()]);
        session::sway(&["workspace", "number", "1"]);
        idle(true);
    }

    // ------------------------------------------------ transitions
    fn take_locked(&self, i: &mut Inner, items: &[&str]) -> BTreeMap<String, String> {
        let prev = holder(i, "display");
        i.away.retain(|g, _| !items.contains(&g.as_str()));
        let items: Vec<&str> = items.iter().copied().filter(|it| holder(i, it) != "host").collect();
        for item in &items {
            let holder = holder(i, item);
            match *item {
                "display-ext" => {
                    session::sway(&["lease_output", &ext_out(), "off"]); // revokes only this output's lease
                }
                g => {
                    for (sock, arg) in self.reg.controls(g) {
                        let _ = self.tell(&sock, format!("detach {} user {}", base(&holder), arg.unwrap_or_default()).trim_end());
                    }
                }
            }
            ctl(&holder, &format!("{item} off"));
            if *item == "display" {
                ctl(&holder, "resume");
            }
            i.st.insert(item.to_string(), "host".into());
            i.reports.remove(*item);
            i.lent_at.remove(*item);
        }
        if items.contains(&"display") {
            Self::show_host((prev != "host").then_some(prev.as_str()));
        }
        if !items.is_empty() {
            println!("handover: took {}", items.join(", "));
        }
        self.done(i)
    }

    pub fn take(&self, items: &[&str]) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        self.take_locked(&mut i, items)
    }

    /// A command to a device service: Err is why it refused.
    fn tell(&self, sock: &str, cmd: &str) -> std::result::Result<(), String> {
        let r = (self.env.ask)(sock, cmd).and_then(|r| if r.starts_with("ok") { Ok(()) } else { Err(r.strip_prefix("error: ").unwrap_or(&r).to_string()) });
        if let Err(e) = &r {
            println!("{sock}: {cmd}: {e}");
        }
        r
    }

    /// One group to a VM (its canonical directory).
    fn lend(&self, i: &mut Inner, d: &str, item: &str) -> std::result::Result<(), String> {
        self.may_lend(item, Path::new(d))?;
        let (name, holder) = (base(d), holder(i, item));
        let other = holder != "host" && holder != d;
        if item == "display-ext" {
            if other {
                session::sway(&["lease_output", &ext_out(), "off"]);
            }
            session::sway(&["lease_output", &ext_out(), "on"]); // the VM's presenter takes it
            return Ok(());
        }
        let controls = self.reg.controls(item);
        if controls.is_empty() {
            if other {
                ctl(&holder, &format!("{item} off"));
            }
            return if ctl(d, &format!("{item} on")) || item == "display" { Ok(()) } else { Err("the VM's input bridge isn't running".into()) };
        }
        let mut attached: Vec<(String, String)> = vec![];
        for (sock, arg) in controls {
            let arg = arg.unwrap_or_default();
            if other {
                let _ = self.tell(&sock, format!("detach {} revoked {arg}", base(&holder)).trim_end());
            }
            if let Err(e) = self.tell(&sock, format!("attach {name} {arg}").trim_end()) {
                // a group goes whole or not at all
                for (sock, arg) in &attached {
                    let _ = self.tell(sock, format!("detach {name} gone {arg}").trim_end());
                }
                return Err(e);
            }
            attached.push((sock, arg));
        }
        Ok(())
    }

    /// `items` (none: everything assigned to it) to the VM. What was refused, and why.
    fn give_locked(&self, i: &mut Inner, d: &Path, items: Option<Vec<String>>) -> Vec<(String, String)> {
        let d = d.canonicalize().unwrap_or_else(|_| d.to_path_buf()).to_string_lossy().into_owned();
        let name = base(&d);
        let items: Vec<String> = items.unwrap_or_else(|| {
            self.assoc().into_iter().filter(|(_, owner)| *owner == name).map(|(i, _)| i).collect()
        });
        let (mut lent, mut refused) = (vec![], vec![]);
        for item in items {
            match self.lend(i, &d, &item) {
                Ok(()) => {
                    if holder(i, &item) != d {
                        i.lent_at.insert(item.clone(), Instant::now());
                        i.reports.remove(&item);
                    }
                    i.refused.remove(&item);
                    i.st.insert(item.clone(), d.clone());
                    if self.reg.group(&item).is_some_and(|g| g.needs_guest) {
                        i.up.insert(d.clone()); // asked for: it goes to this VM again if its service restarts
                    }
                    lent.push(item);
                }
                Err(why) => {
                    println!("handover: {item} refused to {name}: {why}");
                    // whoever had it was told to let go, or never had it
                    i.st.insert(item.clone(), "host".into());
                    i.reports.remove(&item);
                    i.refused.insert(item.clone(), (name.clone(), why.clone()));
                    refused.push((item, why));
                }
            }
        }
        if lent.iter().any(|i| i == "display") {
            write_display_held(&i.st); // before the offer: the presenter takes the panel at once
            Self::show_vm(&d);
        }
        println!("handover: gave {} to {name}", if lent.is_empty() { "nothing".into() } else { lent.join(", ") });
        self.done(i);
        refused
    }

    /// Everything assigned to the VM. What is refused is in the states: the rest is lent.
    pub fn give(&self, d: &Path, items: Option<Vec<String>>) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        self.give_locked(&mut i, d, items);
        i.st.clone()
    }

    /// What is assigned to the VM and may go to it now, by how far its launcher says it is.
    pub fn give_when(&self, d: &Path, when: Option<When>) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        let dir = d.canonicalize().unwrap_or_else(|_| d.to_path_buf()).to_string_lossy().into_owned();
        let items = match when {
            None | Some(When::Other) => None,
            Some(w) => Some(self.assoc().into_iter().filter(|(g, owner)| {
                *owner == base(&dir) && holder(&i, g) != dir
                    && (w == When::Shown || self.reg.group(g).is_some_and(|g| g.lend == Lend::WhileRunning && !g.needs_guest))
            }).map(|(g, _)| g).collect::<Vec<_>>()),
        };
        if when != Some(When::Running) {
            i.up.insert(dir);
        }
        if items.as_ref().is_none_or(|l| !l.is_empty()) {
            self.give_locked(&mut i, d, items);
        } else {
            self.done(&mut i);
        }
        i.st.clone()
    }

    /// These groups to the VM, as asked by name: an error if one is refused (the others are lent).
    pub fn give_named(&self, d: &Path, items: Vec<String>) -> Result<BTreeMap<String, String>> {
        let mut i = self.inner.lock().unwrap();
        let refused = self.give_locked(&mut i, d, Some(items));
        if refused.is_empty() { Ok(i.st.clone()) } else { fail(refused.iter().map(|(g, w)| format!("{g}: {w}")).collect::<Vec<_>>().join("; ")) }
    }

    /// New owner for one piece of hardware; lent right away if that VM is running (and shown, for screen hardware). One it
    /// can't be lent to is refused, and the assignment stays as it was.
    pub fn assign(&self, item: &str, owner: &str) -> Result<BTreeMap<String, String>> {
        let Some(group) = self.reg.group(item) else {
            return fail(format!("no hardware group {item:?} (there are: {})", self.all().join(", ")));
        };
        let refuse = |why: &str| fail(format!("{} can't go to {owner}: {why}", group.label));
        let d = self.env.vms.join(owner);
        if owner != "host"
            && let Err(why) = self.may_lend(item, &d)
        {
            return refuse(&why);
        }
        let mut i = self.inner.lock().unwrap();
        let before = self.assoc_file().get(item).cloned().unwrap_or_else(|| "host".into());
        self.assoc_save(&BTreeMap::from([(item.to_string(), owner.to_string())]))?;
        i.refused.remove(item);
        let had = holder(&i, item);
        if had != "host" && base(&had) != owner {
            self.take_locked(&mut i, &[item]);
        }
        let shown = holder(&i, "display") == d.canonicalize().unwrap_or(d.clone()).to_string_lossy();
        if owner != "host" && (self.env.running)(&d) && (group.lend != Lend::WhileShown || shown)
            && let Some((_, why)) = self.give_locked(&mut i, &d, Some(vec![item.into()])).pop()
        {
            if before != owner {
                self.assoc_save(&BTreeMap::from([(item.to_string(), before)]))?;
                i.refused.remove(item);
                if had != "host" {
                    self.give_locked(&mut i, Path::new(&had), Some(vec![item.into()])); // who had it keeps it
                }
                self.done(&mut i);
            }
            return refuse(&why);
        }
        Ok(self.done(&mut i))
    }

    /// A VM stops: back to mothershipOS, only what it holds (other VMs keep theirs).
    pub fn release(&self, d: &Path) -> BTreeMap<String, String> {
        let d = d.canonicalize().unwrap_or_else(|_| d.to_path_buf()).to_string_lossy().into_owned();
        let mut i = self.inner.lock().unwrap();
        i.refused.retain(|_, (v, _)| *v != base(&d)); // its next start tries again
        i.up.remove(&d);
        i.away.retain(|_, o| *o != d);
        let held: Vec<String> = i.st.iter().filter(|(_, o)| **o == d).map(|(k, _)| k.clone()).collect();
        if held.is_empty() {
            return i.st.clone();
        }
        let held: Vec<&str> = held.iter().map(String::as_str).collect();
        self.take_locked(&mut i, &held)
    }

    /// A VM was removed, and its assignments with it (mship-system vm-remove).
    pub fn removed(&self, vm: &str) {
        let mut i = self.inner.lock().unwrap();
        i.refused.retain(|_, (v, _)| v != vm);
        self.done(&mut i);
    }

    /// Home (holding the assist key): take the screen back, or lend it to the running VM.
    pub fn toggle(&self) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        if i.changed_at.is_some_and(|t| t.elapsed() < DEBOUNCE) {
            return i.st.clone(); // key bounce, re-announced key state
        }
        if holder(&i, "display") != "host" {
            let screen = self.reg.screen_groups();
            return self.take_locked(&mut i, &screen.iter().map(String::as_str).collect::<Vec<_>>());
        }
        match vm::running_dirs().first() {
            Some(d) => {
                self.give_locked(&mut i, d, None);
                i.st.clone()
            }
            None => {
                let all = self.all();
                self.take_locked(&mut i, &all.iter().map(String::as_str).collect::<Vec<_>>())
            }
        }
    }

    /// The screen's groups back to mothershipOS.
    pub fn take_screen(&self) -> BTreeMap<String, String> {
        let screen = self.reg.screen_groups();
        self.take(&screen.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Everything (or the named groups) back to mothershipOS.
    pub fn take_named(&self, items: &[String]) -> BTreeMap<String, String> {
        let all = self.all();
        // also what a VM would get back when its service returns
        self.inner.lock().unwrap().away.retain(|g, _| !items.is_empty() && !items.contains(g));
        let items: Vec<&str> = all.iter().map(String::as_str).filter(|g| items.is_empty() || items.iter().any(|x| x == g)).collect();
        self.take(&items)
    }

    /// The power key: pause/resume the VM's touch while the panel is off.
    pub fn screen(&self, on: bool) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        let shown = holder(&i, "display");
        if !on && shown != "host" && leased(&shown) {
            // sway can only switch the panel off while it has it: take it back, re-lend on screen on
            i.resume = Some(shown);
            return self.take_locked(&mut i, &["display"]);
        }
        if !on && shown != "host" {
            ctl(&shown, "pause");
        } else if on && i.resume.is_some() {
            let d = PathBuf::from(i.resume.take().unwrap());
            if (self.env.running)(&d) {
                self.give_locked(&mut i, &d, Some(vec!["display".into()]));
            }
        } else if on && shown != "host" {
            ctl(&shown, "resume");
        }
        i.st.clone()
    }

    /// VMs that stopped without giving their hardware back: close network hardware now, forget the rest.
    pub fn tick(&self) {
        let mut i = self.inner.lock().unwrap();
        i.up.retain(|d| (self.env.running)(Path::new(d)));
        i.away.retain(|_, d| (self.env.running)(Path::new(d)));
        let running_groups: Vec<String> = self.reg.groups().into_iter().filter(|g| g.lend == Lend::WhileRunning).map(|g| g.name).collect();
        let gone: Vec<&str> = running_groups
            .iter()
            .map(String::as_str)
            .filter(|item| holder(&i, item) != "host" && !(self.env.running)(Path::new(&holder(&i, item))))
            .collect();
        if !gone.is_empty() {
            self.take_locked(&mut i, &gone);
        }
        let stale: Vec<String> = i
            .st
            .iter()
            .filter(|(_, d)| *d != "host" && !(self.env.running)(Path::new(d)))
            .map(|(k, _)| k.clone())
            .collect();
        for k in &stale {
            i.st.insert(k.clone(), "host".into());
        }
        if !stale.is_empty() {
            self.done(&mut i);
        }
    }
}

#[cfg(test)]
mod lease_tests {
    use super::lease_mode;
    use serde_json::json;

    #[test]
    fn lease_unless_a_window_is_asked_for() {
        assert!(lease_mode(&json!({})));
        assert!(lease_mode(&json!({"display_mode": "lease"})));
        assert!(!lease_mode(&json!({"display_mode": "window"})));
    }
}

#[cfg(test)]
mod lending_tests {
    use super::*;
    use mship_core::handle::Direction;
    use serde_json::json;

    type Services = Arc<Mutex<BTreeMap<&'static str, String>>>;

    /// Two running VMs, `old` (a package without cid, wifi or gnss slots) and `new`, and services that say what `says` has.
    fn phone(name: &str) -> (Handover, Services, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mship-handover-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (vm, slots) in [("old", json!({})), ("new", json!({"wifi": {"contract": "mship.wifi", "version": "1.0"}, "gnss": {"contract": "mship.gnss", "version": "1.0"}}))] {
            std::fs::create_dir_all(dir.join("vms").join(vm)).unwrap();
            std::fs::write(dir.join("vms").join(vm).join("vm.json"), json!({"platform": {"id": "cuttlefish-arm64"}, "slots": slots}).to_string()).unwrap();
        }
        let h = |id: &str, contract: &str, group: &str, sock: &str| Handle::new(id, contract, group, "", Direction::Both, group).control(sock, None);
        let reg = Registry::of(vec![h("wifi:2g", "mship.wifi", "wifi-2g", "wifi"), h("gnss:0", "mship.gnss", "location", "gnss"),
                                    h("camera:all", "mship.camera", "cameras", "camera").absent("not ported yet")]);
        let says: Services = Arc::new(Mutex::new(BTreeMap::from([("attach", "ok".into()), ("detach", "ok".into()), ("state", "error: attach <vm>".into())])));
        let s = says.clone();
        let env = Env {
            vms: dir.join("vms"), assoc: dir.join("config/hardware.json"), recover: dir.join("recover"), running: |_| true,
            ask: Box::new(move |_, cmd| Ok(s.lock().unwrap()[cmd.split(' ').next().unwrap()].clone())),
            light: Box::new(|_| None),
        };
        (Handover::with(env, Arc::new(reg), |_| {}), says, dir)
    }

    fn state(h: &Handover, g: &str) -> Progress {
        h.look();
        h.state().states[g].report.state
    }

    #[test]
    fn a_refusal_is_an_error_and_changes_nothing() {
        let (h, says, dir) = phone("refusal");
        h.assign("wifi-2g", "new").unwrap();
        says.lock().unwrap().insert("attach", "error: the radio is gone".into());
        assert!(h.assign("location", "new").unwrap_err().0.contains("the radio is gone"));
        assert_eq!((h.assoc()["location"].as_str(), h.holders()["location"].as_str()), ("host", "host"));
        assert!(h.give_named(&dir.join("vms/new"), vec!["location".into()]).unwrap_err().0.contains("the radio is gone"));
        assert_eq!(h.holders()["location"], "host");
        // refused before its service is asked
        for (g, vm, why) in [("location", "old", "mship.gnss"), ("cameras", "new", "not ported yet"), ("wifi-2g", "gone", "no VM")] {
            let e = h.assign(g, vm).unwrap_err().0;
            assert!(e.contains(why), "{e}");
        }
        assert_eq!(h.assoc()["wifi-2g"], "new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_move_leaves_it_with_its_owner() {
        let (h, _, dir) = phone("move");
        h.assign("wifi-2g", "new").unwrap();
        // the service takes it for `new` only
        let Handover { inner, looked, reg, publish, env } = h;
        let env = Env { ask: Box::new(|_, cmd| Ok(if cmd.starts_with("attach old") { "error: no".into() } else { "ok".into() })), ..env };
        let h = Handover { inner, looked, reg, publish, env };
        assert!(h.assign("wifi-2g", "old").is_err());
        assert_eq!(h.assoc()["wifi-2g"], "new");
        assert!(h.holders()["wifi-2g"].ends_with("/new"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn display_and_buttons_say_what_their_programs_saw() {
        let d = std::env::temp_dir().join(format!("mship-handover-seen-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let fine: Light = Box::new(|_| None);
        let dim: Light = Box::new(|_| Some("too dark".into()));
        let put = |f: &str, l: &[(&str, Progress, &str)]| Seen::new(l.iter().map(|(g, p, w)| (g.to_string(), Report::new(*p, *w))).collect()).save(&d.join(f)).unwrap();
        // programs from before: not known, and not called broken
        assert_eq!(seen(&d, "display", &fine), Report::new(Progress::Unchecked, ""));
        put(DISPLAY_STATE, &[("display", Progress::Working, "")]);
        assert_eq!(seen(&d, "display", &fine).state, Progress::Working);
        assert_eq!(seen(&d, "display", &dim).why, "too dark");
        put(INPUT_STATE, &[("display", Progress::Lent, "no touchscreen"), ("buttons", Progress::Ready, "")]);
        assert_eq!(seen(&d, "display", &fine), Report::new(Progress::Lent, "no touchscreen"));
        assert_eq!(seen(&d, "buttons", &fine).state, Progress::Ready);
        // a presenter that died
        let dead = Seen { pid: u32::MAX, groups: BTreeMap::from([("display".into(), Report::new(Progress::Working, ""))]) };
        dead.save(&d.join(DISPLAY_STATE)).unwrap();
        put(INPUT_STATE, &[("display", Progress::Ready, "")]);
        assert_eq!(seen(&d, "display", &fine), Report::new(Progress::Lent, "the VM's presenter stopped"));
        std::fs::remove_dir_all(d).unwrap();
    }

    type Asked = Arc<Mutex<Vec<String>>>;

    /// `vm` has wifi, location, cameras, usb (needs its driver), a group whose service is missing and the screen's.
    fn starting(name: &str) -> (Handover, Asked, Services, PathBuf) {
        let (h, says, dir) = phone(name);
        let vm = dir.join("vms/vm");
        std::fs::create_dir_all(&vm).unwrap();
        let slots = json!({"wifi": {"contract": "mship.wifi", "version": "1.0"}, "gnss": {"contract": "mship.gnss", "version": "1.0"}, "camera": {"contract": "mship.camera", "version": "1.0"},
                           "usb": {"contract": "mship.usb", "version": "1.0"}, "display": {"contract": "mship.display", "version": "1.0"}, "keys": {"contract": "mship.keys", "version": "1.0"}});
        std::fs::write(vm.join("vm.json"), json!({"platform": {"id": "cuttlefish-arm64"}, "slots": slots}).to_string()).unwrap();
        let n = |id: &str, contract: &str, group: &str| Handle::new(id, contract, group, "", Direction::Both, group);
        let reg = Registry::of(vec![n("wifi:2g", "mship.wifi", "wifi-2g").control("wifi", None), n("gnss:0", "mship.gnss", "location").control("gnss", None),
                                    n("camera:all", "mship.camera", "cameras").control("camera", None), n("usb:host", "mship.usb", "usb").needs_guest().control("usb", None),
                                    n("display:panel0", "mship.display", "display").while_shown().control("panel", None), n("keys:volume", "mship.keys", "buttons").while_shown().control("keys", None)]);
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let mine: BTreeMap<&str, &str> = ["wifi-2g", "location", "cameras", "usb", "display", "buttons", "modem"].into_iter().map(|g| (g, "vm")).collect();
        std::fs::write(dir.join("config/hardware.json"), json!(mine).to_string()).unwrap();
        let (asked, says2): (Asked, Services) = Default::default();
        let (a, s) = (asked.clone(), says2.clone());
        let _ = says;
        let env = Env {
            ask: Box::new(move |sock, cmd| {
                a.lock().unwrap().push(format!("{sock} {}", cmd.split(' ').next().unwrap()));
                match s.lock().unwrap().get(sock) {
                    Some(e) if cmd.starts_with("attach") => Err(e.clone()),
                    _ => Ok("ok".into()),
                }
            }),
            ..h.env
        };
        (Handover::with(env, Arc::new(reg), |_| {}), asked, says2, dir)
    }

    fn held(h: &Handover) -> Vec<String> {
        h.holders().into_iter().filter(|(_, d)| d.ends_with("/vm")).map(|(g, _)| g).collect()
    }

    fn attaches(asked: &Asked) -> Vec<String> {
        std::mem::take(&mut *asked.lock().unwrap()).into_iter().filter_map(|a| a.strip_suffix(" attach").map(String::from)).collect()
    }

    #[test]
    fn a_vm_without_a_screen_gets_the_rest() {
        let (h, asked, _, dir) = starting("headless");
        let vm = dir.join("vms/vm");
        h.give_when(&vm, Some(When::Running));
        assert_eq!(held(&h), ["cameras", "location", "wifi-2g"]);
        assert!(h.state().states["usb"].report.why.contains("first picture"), "why it has no usb must be said");
        // its services come back: still nothing for a guest that may not be up, and nothing the screen's
        h.handles_changed(&["test".into()]);
        assert_eq!(held(&h), ["cameras", "location", "wifi-2g"]);
        attaches(&asked);
        // the retry attaches nothing again
        h.give_when(&vm, Some(When::Running));
        assert!(attaches(&asked).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_first_frame_brings_what_is_missing() {
        let (h, asked, says, dir) = starting("shown");
        let vm = dir.join("vms/vm");
        says.lock().unwrap().insert("camera", "the camera service doesn't answer".into());
        h.give_when(&vm, Some(When::Running));
        assert_eq!(held(&h), ["location", "wifi-2g"], "a service that is missing must not keep the others back");
        let st = &h.state().states["cameras"].report;
        assert_eq!((st.state, st.why.as_str()), (Progress::Refused, "the camera service doesn't answer"));
        says.lock().unwrap().clear();
        attaches(&asked);
        // (the screen's own groups go through sway: usb and cameras here)
        std::fs::write(dir.join("config/hardware.json"), json!({"wifi-2g": "vm", "location": "vm", "cameras": "vm", "usb": "vm"}).to_string()).unwrap();
        h.give_when(&vm, Some(When::Shown));
        assert_eq!(attaches(&asked), ["camera", "usb"], "only what it didn't hold");
        assert_eq!(held(&h), ["cameras", "location", "usb", "wifi-2g"]);
        // it stops and starts again: from the beginning
        h.release(&vm);
        assert!(held(&h).is_empty());
        attaches(&asked);
        h.give_when(&vm, Some(When::Running));
        assert_eq!(attaches(&asked), ["camera", "gnss", "wifi"]);
        assert!(!held(&h).contains(&"usb".to_string()), "its guest boots again");
        // a launcher from before, or a newer one's word: everything
        for when in [None, Some(When::Other)] {
            h.give_when(&vm, when);
            assert_eq!(attaches(&asked), ["camera", "gnss", "usb", "wifi"]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_restarted_service_lends_again_to_who_has_it() {
        let (h, asked, _, dir) = starting("given");
        let vm = dir.join("vms/vm");
        // wifi-2g is assigned to nobody and location to another VM: both are only given; cameras is assigned
        std::fs::write(dir.join("config/hardware.json"), json!({"cameras": "vm", "location": "new"}).to_string()).unwrap();
        h.give_named(&vm, ["wifi-2g", "location", "cameras", "usb"].map(String::from).to_vec()).unwrap();
        attaches(&asked);
        // another service comes or changes: nobody loses anything
        h.handles_changed(&["other".into()]);
        assert!(attaches(&asked).is_empty());
        h.handles_changed(&["test".into()]);
        assert_eq!(attaches(&asked), ["camera", "gnss", "usb", "wifi"], "the new process must be told");
        assert_eq!(held(&h), ["cameras", "location", "usb", "wifi-2g"]);
        // taken back: a restart doesn't lend it again
        h.take_named(&["wifi-2g".into()]);
        h.handles_changed(&["test".into()]);
        assert_eq!(attaches(&asked), ["camera", "gnss", "usb"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_service_that_was_away_gives_back_what_the_vm_had() {
        let (h, asked, _, dir) = starting("away");
        let vm = dir.join("vms/vm");
        std::fs::remove_file(dir.join("config/hardware.json")).unwrap();
        let all = h.reg.list().handles.into_iter().map(|i| i.handle).collect::<Vec<_>>();
        let there = |on: bool| {
            h.reg.set(if on { all.clone() } else { vec![] });
            h.handles_changed(&if on { vec!["test".into()] } else { vec![] });
        };
        let give = || h.give_named(&vm, vec!["wifi-2g".into()]).unwrap();
        give();
        attaches(&asked);
        there(false);
        assert!(held(&h).is_empty(), "nobody has it while its service is gone");
        there(true);
        assert_eq!((attaches(&asked), held(&h)), (vec!["wifi".to_string()], vec!["wifi-2g".to_string()]));
        // taken back while it was away, or the VM stopped meanwhile
        there(false);
        h.take_named(&["wifi-2g".into()]);
        there(true);
        assert!(held(&h).is_empty());
        give();
        there(false);
        h.release(&vm);
        there(true);
        assert!(held(&h).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_state_is_what_the_service_saw() {
        let (h, says, dir) = phone("state");
        h.assign("wifi-2g", "old").unwrap(); // no slot: warned about, lent
        assert!(h.state().states["wifi-2g"].report.why.contains("mship.wifi"));
        assert_eq!(state(&h, "wifi-2g"), Progress::Unchecked); // a service that doesn't know the question
        for s in [Progress::Lent, Progress::Ready, Progress::Working] {
            says.lock().unwrap().insert("state", Report::new(s, "").reply());
            assert_eq!(state(&h, "wifi-2g"), s);
        }
        // an assignment from before, refused at the VM's start: said, not dropped
        std::fs::write(dir.join("config/hardware.json"), json!({"location": "old", "cameras": "new", "later": "new"}).to_string()).unwrap();
        h.give(&dir.join("vms/old"), None);
        let st = h.state().states;
        for g in ["location", "cameras", "later"] {
            assert_eq!(st[g].report.state, Progress::Refused, "{g}");
            assert!(!st[g].report.why.is_empty());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
