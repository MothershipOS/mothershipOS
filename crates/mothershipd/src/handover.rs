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
//! mothershipd lends the screen's groups itself: display = panel + touchscreen + power key. The panel goes to the VM's
//! presenter as a DRM lease from mship-screen (screen.rs) and comes back on take; touch goes to the VM (its input bridge,
//! `<vm dir>/input.ctl`). The buttons group is the volume keys, internet the shared internet (mship-net), display-ext the
//! USB-C external display, leased like the panel (the home screen itself never uses it).

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use mship_core::api::{HandoverState, When};
use mship_core::handle::{DISPLAY_STATE, GroupState, Handle, INPUT_STATE, Lend, Progress, Report, Seen, can_lend, can_show};
use mship_host::util::{Result, fail, load_value};
use mship_host::vm;

use crate::handles::Registry;
use crate::screen::{Owner, Screen};
use crate::session;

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
/// how often a service is asked whose guest lost its driver, while nobody looks: until it is back
const SLOW: Duration = Duration::from_secs(30);
/// a VM that hasn't drawn this long after its start is shown all the same: what is wrong may be seen then
const FIRST_PICTURE: Duration = Duration::from_secs(90);

fn base(d: &str) -> String {
    Path::new(d).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Ask a device service (datagram, one reply): its answer.
fn request(path: &str, cmd: &str) -> std::result::Result<String, String> {
    mship_core::ctl::request(path, cmd, Duration::from_secs(5)).map_err(|e| format!("its service doesn't answer ({e})"))
}

/// The VM's input bridge (mship-vm-inputd): `<vm dir>/input.ctl`.
pub fn ctl(d: &str, msg: &str) -> bool {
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

struct Inner {
    /// who holds each item now: "host" | VM dir
    st: BTreeMap<String, String>,
    /// a VM's display, taken back for the power key's screen off
    resume: Option<String>,
    changed_at: Option<Instant>,
    /// a lend that failed: group -> (VM name, why); until it succeeds, or the VM stops
    refused: BTreeMap<String, (String, String)>,
    lent_at: BTreeMap<String, Instant>,
    /// (group, VM dir) whose driver was connected since the VM started
    had: BTreeSet<(String, String)>,
    /// groups whose driver was connected and isn't any more, while the VM was awake, since then
    lost: BTreeMap<String, Instant>,
    /// groups whose service went away while a VM (dir) had them: they go back to it with the service
    away: BTreeMap<String, String>,
    /// groups taken back by hand from the running VM (dir) they are assigned to: nothing lends them to it by itself
    /// until they are given again, assigned anew, or it stops
    kept: BTreeMap<String, String>,
    /// the VMs (dirs) whose guest is up: groups that need its driver may go to them
    up: BTreeSet<String>,
    /// when a VM (dir) was started. Not known after mothershipd's own restart: then it counts as up
    began: BTreeMap<String, Instant>,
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
    /// the VM (by name) sleeps
    asleep: Asleep,
    screen: Box<dyn Screen>,
}

type Asleep = Box<dyn Fn(&str) -> bool + Send + Sync>;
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
    fn phone(light: Light, asleep: Asleep) -> Self {
        Self { vms: vm::VMS.into(), assoc: ASSOC.into(), recover: RECOVER.into(), running: vm::running, ask: Box::new(request), light, asleep, screen: Box::new(Owner::default()) }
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

fn rises(i: &Inner, d: &str) -> bool {
    !i.up.contains(d) && i.began.get(d).is_some_and(|t| t.elapsed() < FIRST_PICTURE)
}

/// who holds a group now ("host" | VM dir)
fn holder(i: &Inner, item: &str) -> String {
    i.st.get(item).cloned().unwrap_or_else(|| "host".into())
}

impl Handover {
    pub fn new(reg: Arc<Registry>, light: impl Fn(&str) -> Option<String> + Send + Sync + 'static, asleep: impl Fn(&str) -> bool + Send + Sync + 'static, publish: impl Fn(HandoverState) + Send + Sync + 'static) -> Self {
        Self::with(Env::phone(Box::new(light), Box::new(asleep)), reg, publish)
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
        let mut kept: BTreeMap<String, String> = load_value(env.recover.with_extension("kept")).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        kept.retain(|_, d| (env.running)(Path::new(d)));
        let inner = Inner { st, kept, resume: None, changed_at: None, refused: BTreeMap::new(), lent_at: BTreeMap::new(), had: BTreeSet::new(), lost: BTreeMap::new(), away: BTreeMap::new(), up: BTreeSet::new(), began: BTreeMap::new(), reports: BTreeMap::new(), published: BTreeMap::new() };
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
    /// assigned to, if it may be lent now (screen groups only to the shown VM) and wasn't taken back from it by hand.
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
                    i.lent_at.insert(g.clone(), Instant::now()); // whether the guest finds the new process is seen anew
                    i.reports.remove(&g);
                    lend.entry(has).or_default().push(g);
                }
                continue;
            }
            let d = match had {
                Some(d) => d,
                None if owner == "host" => continue,
                None => {
                    let d = self.dir(&owner);
                    if i.kept.get(&g) == Some(&d) {
                        continue;
                    }
                    d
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

    /// A VM's canonical directory.
    fn dir(&self, vm: &str) -> String {
        let d = self.env.vms.join(vm);
        d.canonicalize().unwrap_or(d).to_string_lossy().into_owned()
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
            let text = std::mem::take(&mut report.lost);
            let trouble = held != "host" && i.lost.get(g).is_some_and(|t| t.elapsed() >= NO_DRIVER);
            if trouble {
                report.why = text;
            } else if report.why.is_empty() && report.state != Progress::Working {
                if let Ok(Some(warning)) = fit {
                    report.why = warning;
                } else if report.state == Progress::Lent && i.lent_at.get(g).is_some_and(|t| t.elapsed() > NO_DRIVER) {
                    report.why = format!("nothing in the VM has connected to it in {} s", NO_DRIVER.as_secs());
                }
            }
            out.insert(g.clone(), GroupState { vm, report, trouble });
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
        // (asked before the lock: the answer comes from who may be waiting for it)
        let answers: Vec<_> = answers.into_iter().map(|(g, d, r)| { let a = (self.env.asleep)(&base(&d)); (g, d, r, a) }).collect();
        let mut i = self.inner.lock().unwrap();
        for (g, d, r, asleep) in answers {
            if holder(&i, &g) != d {
                continue;
            }
            let had = (g.clone(), d);
            if r.state >= Progress::Ready {
                i.had.insert(had.clone());
            }
            if !r.lost.is_empty() && i.had.contains(&had) && !asleep {
                if !i.lost.contains_key(&g) {
                    i.lost.insert(g.clone(), Instant::now());
                }
            } else if i.lost.remove(&g).is_some_and(|t| t.elapsed() >= NO_DRIVER) && r.state >= Progress::Ready {
                println!("handover: {g} is connected again in {}", base(&had.1));
            }
            i.reports.insert(g, r);
        }
        let now = self.states(&i);
        if now != i.published {
            for (g, s) in now.iter().filter(|(g, s)| s.trouble && !i.published.get(*g).is_some_and(|p| p.trouble)) {
                println!("handover: {g} in {}: {}", s.vm, s.report.why);
            }
            self.published(&mut i, now);
        }
    }

    /// Is a guest without its driver, by a service that has something to say about it (`Report::lost`)? Asked about then though
    /// nobody looks: until it connects, which may take long after a start, and again when it is lost. Not while the VM sleeps:
    /// nobody uses it, and its time doesn't count. The service answers from what it knows, so no VM is woken for it; and the
    /// thread's wait neither counts as a reason to stay awake (power.rs) nor ends a suspend.
    fn misses(&self) -> bool {
        let held: Vec<(String, String)> = self.inner.lock().unwrap().st.iter().filter(|(_, d)| *d != "host").map(|(g, d)| (g.clone(), d.clone())).collect();
        let awake: BTreeSet<(String, String)> = held.into_iter().filter(|(_, d)| !(self.env.asleep)(&base(d))).collect();
        let mut i = self.inner.lock().unwrap();
        let there = |i: &Inner, g: &String| i.st.get(g).is_some_and(|d| awake.contains(&(g.clone(), d.clone())));
        let over: Vec<String> = i.lost.keys().filter(|g| !there(&i, g)).cloned().collect();
        for g in over {
            i.lost.remove(&g);
        }
        i.reports.iter().any(|(g, r)| !r.lost.is_empty() && there(&i, g))
    }

    /// When to ask next, if at all: soon while someone may look at the states, and while a group lent just now can still come
    /// up; now and then while a guest misses a driver.
    fn every(&self, looked: bool) -> Option<Duration> {
        let misses = self.misses();
        if looked || self.inner.lock().unwrap().lent_at.values().any(|t| t.elapsed() < NO_DRIVER + WATCH) {
            return Some(WATCH);
        }
        misses.then_some(SLOW)
    }

    pub fn watch(self: Arc<Self>) {
        std::thread::Builder::new().name("handle-states".into()).spawn(move || loop {
            self.look();
            let asked = Instant::now();
            loop {
                let looked = self.looked.0.lock().unwrap();
                match self.every(*looked).map(|t| t.saturating_sub(asked.elapsed())) {
                    Some(Duration::ZERO) => break,
                    Some(left) => drop(self.looked.1.wait_timeout(looked, left)),
                    None => drop(self.looked.1.wait(looked)),
                }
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
        for (path, what) in [(self.env.recover.clone(), &i.st), (self.env.recover.with_extension("kept"), &i.kept)] {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, serde_json::to_string(what).unwrap()).is_ok() {
                let _ = mship_host::util::set_mode(&tmp, 0o600);
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        let states = self.states(i);
        self.published(i, states);
        i.st.clone()
    }

    // ------------------------------------------------ screen
    pub fn display(&self) -> &dyn Screen {
        &*self.env.screen
    }

    fn show_vm(&self, d: &str) {
        let vm = base(d);
        // it has the panel already, and may have switched it off: what the host could light then is the backlight alone, in
        // front of nothing
        if self.display().state().is_some_and(|s| s.output(&mship_core::device::panel_output()).is_some_and(|o| o.front.as_ref() == Some(&vm))) {
            return;
        }
        self.display().panel_to(Some(&vm));
    }

    /// mship-screen decided something itself: a VM that doesn't draw lost the panel, or a key was pressed while mothershipd
    /// was away. Its word counts for the panel; the external display is given again to who has it here.
    pub fn adopt(&self, panel: &str, external: &str) {
        let mut i = self.inner.lock().unwrap();
        // read with the lock: no hand-over is half done
        let Some(s) = self.display().state() else { return };
        let vm = |i: &Inner, g: &str| Some(holder(i, g)).filter(|h| h != "host").map(|h| base(&h));
        let front = |o: &str| s.output(o).and_then(|o| o.front.clone()).filter(|f| f != mship_screen::UI);
        let has = vm(&i, "display");
        if has != front(panel) {
            println!("handover: the panel is {}'s, not {}'s", front(panel).as_deref().unwrap_or("mothershipOS"), has.as_deref().unwrap_or("mothershipOS"));
            if has.is_some() {
                let screen = self.reg.screen_groups();
                self.take_locked(&mut i, &screen.iter().map(String::as_str).filter(|g| *g != "display-ext").collect::<Vec<_>>());
            } else {
                self.display().panel_to(None);
            }
        }
        let has = vm(&i, "display-ext");
        if has != front(external) && s.output(external).is_some() {
            self.display().external_to(has.as_deref());
        }
    }

    // ------------------------------------------------ transitions
    fn take_locked(&self, i: &mut Inner, items: &[&str]) -> BTreeMap<String, String> {
        i.away.retain(|g, _| !items.contains(&g.as_str()));
        let items: Vec<&str> = items.iter().copied().filter(|it| holder(i, it) != "host").collect();
        for item in &items {
            let holder = holder(i, item);
            match *item {
                "display-ext" => self.display().external_to(None),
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
            i.lost.remove(*item);
        }
        if items.contains(&"display") {
            self.display().panel_to(None);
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
            self.display().external_to(Some(&name));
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
                    i.kept.remove(&item);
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
            write_display_held(&i.st); // the presenter asks for the panel at once
            self.show_vm(&d);
        }
        println!("handover: gave {} to {name}", if lent.is_empty() { "nothing".into() } else { lent.join(", ") });
        self.done(i);
        refused
    }

    /// Everything assigned to the VM. What was refused, by its name, and why (what isn't there now is no news).
    pub fn give_all(&self, d: &Path) -> Vec<(String, String)> {
        let refused = self.give_locked(&mut self.inner.lock().unwrap(), d, None);
        refused.into_iter().filter_map(|(g, why)| self.reg.group(&g).filter(|g| g.present).map(|g| (if g.name == "display" { g.name } else { g.label }, why))).collect()
    }

    /// It was started just now.
    pub fn begins(&self, d: &Path) {
        self.inner.lock().unwrap().began.insert(self.dir(&base(&d.to_string_lossy())), Instant::now());
    }

    /// Its guest hasn't drawn yet: the screen would be black until it does.
    pub fn rises(&self, d: &Path) -> bool {
        rises(&self.inner.lock().unwrap(), &self.dir(&base(&d.to_string_lossy())))
    }

    /// It is to be shown with its first picture ([`When::Shown`]), also with what was taken from it by hand.
    pub fn wanted(&self, d: &Path) {
        let d = self.dir(&base(&d.to_string_lossy()));
        self.inner.lock().unwrap().kept.retain(|_, o| *o != d);
    }

    /// The VM has the phone's screen.
    pub fn has_screen(&self, d: &Path) -> bool {
        holder(&self.inner.lock().unwrap(), "display") == d.canonicalize().unwrap_or_else(|_| d.to_path_buf()).to_string_lossy()
    }

    /// The phone's screen with its touch, and the volume keys if the VM has a place for them: both or none.
    pub fn assign_screen(&self, vm: &str) -> Result<()> {
        if let (Some(g), Some(conf)) = (self.reg.group("display"), load_value(self.env.vms.join(vm).join("vm.json")))
            && let Err(why) = can_show(&g, self.reg.list().handles.iter().map(|i| &i.handle as &Handle), &conf)
        {
            return fail(format!("{} can't go to {vm}: {why}", g.label));
        }
        let before = self.assoc().get("display").cloned().unwrap_or_else(|| "host".into());
        self.assign("display", vm)?;
        if self.may_lend("buttons", &self.env.vms.join(vm)).is_ok()
            && let Err(e) = self.assign("buttons", vm)
        {
            self.assign("display", &before)?;
            return Err(e);
        }
        Ok(())
    }

    /// What is assigned to the VM and may go to it now, by how far its launcher says it is (not what was taken back
    /// from it by hand meanwhile).
    pub fn give_when(&self, d: &Path, when: Option<When>) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        let dir = d.canonicalize().unwrap_or_else(|_| d.to_path_buf()).to_string_lossy().into_owned();
        let items = match when {
            None | Some(When::Other) => None,
            Some(w) => Some(self.assoc().into_iter().filter(|(g, owner)| {
                *owner == base(&dir) && holder(&i, g) != dir && i.kept.get(g) != Some(&dir)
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
        i.kept.remove(item);
        Ok(self.done(&mut i))
    }

    /// A VM stops: back to mothershipOS, only what it holds (other VMs keep theirs).
    pub fn release(&self, d: &Path) -> BTreeMap<String, String> {
        let d = d.canonicalize().unwrap_or_else(|_| d.to_path_buf()).to_string_lossy().into_owned();
        let mut i = self.inner.lock().unwrap();
        i.refused.retain(|_, (v, _)| *v != base(&d)); // its next start tries again
        i.up.remove(&d);
        i.began.remove(&d);
        i.had.retain(|(_, v)| *v != d); // its next start is another one
        i.away.retain(|_, o| *o != d);
        let kept = i.kept.len();
        i.kept.retain(|_, o| *o != d);
        let held: Vec<String> = i.st.iter().filter(|(_, o)| **o == d).map(|(k, _)| k.clone()).collect();
        if held.is_empty() {
            return if i.kept.len() != kept { self.done(&mut i) } else { i.st.clone() };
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
        // who the screen is assigned to; only without one that runs, any
        let owner = self.assoc().remove("display").filter(|o| o != "host").map(|o| self.dir(&o)).filter(|d| (self.env.running)(Path::new(d)));
        if owner.as_ref().is_some_and(|d| rises(&i, d)) {
            i.kept.retain(|_, d| Some(&*d) != owner.as_ref());
            return i.st.clone(); // with its first picture
        }
        match owner.map(PathBuf::from).or_else(|| vm::running_dirs().into_iter().next()) {
            Some(d) => {
                self.give_locked(&mut i, &d, None);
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

    /// Everything (or the named groups) back to mothershipOS, by hand: it stays there ([`Inner::kept`]).
    pub fn take_named(&self, items: &[String]) -> BTreeMap<String, String> {
        let asked = |g: &String| items.is_empty() || items.contains(g);
        let mut i = self.inner.lock().unwrap();
        // also what a VM would get when its service returns
        i.away.retain(|g, _| !asked(g));
        for (g, owner) in self.assoc_file().into_iter().filter(|(g, o)| o != "host" && asked(g)) {
            let d = self.dir(&owner);
            if (self.env.running)(Path::new(&d)) {
                i.kept.insert(g, d);
            }
        }
        let all: Vec<String> = self.all().into_iter().filter(asked).collect();
        self.take_locked(&mut i, &all.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// The power key: pause/resume the VM's touch while the panel is off.
    pub fn screen(&self, on: bool) -> BTreeMap<String, String> {
        let mut i = self.inner.lock().unwrap();
        let shown = holder(&i, "display");
        if !on && shown != "host" {
            // a VM's panel is its own: taken back, and lent again on screen on
            i.resume = Some(shown);
            return self.take_locked(&mut i, &["display"]);
        }
        if on && i.resume.is_some() {
            let d = PathBuf::from(i.resume.take().unwrap());
            if (self.env.running)(&d) {
                self.give_locked(&mut i, &d, Some(vec!["display".into()]));
            }
        }
        i.st.clone()
    }

    /// VMs that stopped without giving their hardware back: close network hardware now, forget the rest.
    pub fn tick(&self) {
        let mut i = self.inner.lock().unwrap();
        i.up.retain(|d| (self.env.running)(Path::new(d)));
        i.began.retain(|_, t| t.elapsed() < FIRST_PICTURE);
        i.had.retain(|(_, d)| (self.env.running)(Path::new(d)));
        i.away.retain(|_, d| (self.env.running)(Path::new(d)));
        i.kept.retain(|_, d| (self.env.running)(Path::new(d)));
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
        if stale.iter().any(|k| k == "display") {
            self.display().panel_to(None);
        }
        if !stale.is_empty() {
            self.done(&mut i);
        }
    }
}

#[cfg(test)]
mod lending_tests {
    use super::*;
    use mship_core::handle::Direction;
    use serde_json::json;

    /// mship-screen: whose turn it is on the panel and on the external display, and what it was told.
    #[derive(Clone, Default)]
    struct Displays(Arc<Mutex<(BTreeMap<String, Option<String>>, Vec<String>)>>);

    impl Displays {
        fn set(&self, output: &str, vm: Option<&str>, said: String) {
            let mut d = self.0.lock().unwrap();
            d.0.insert(output.into(), vm.map(Into::into));
            d.1.push(said);
        }
        fn said(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap().1)
        }
    }

    impl Screen for Displays {
        fn panel_to(&self, vm: Option<&str>) {
            self.set("DSI-1", vm, format!("panel {}", vm.unwrap_or("home")));
        }
        fn external_to(&self, vm: Option<&str>) {
            self.set("DP-1", vm, format!("external {}", vm.unwrap_or("nobody")));
        }
        fn power(&self, on: bool) {
            self.0.lock().unwrap().1.push(format!("power {on}"));
        }
        fn state(&self) -> Option<mship_screen::proto::State> {
            let d = self.0.lock().unwrap();
            let of = |o: &str, none: Option<&str>| mship_screen::proto::Output {
                name: o.into(), connected: true, front: d.0.get(o).cloned().flatten().or(none.map(Into::into)), lent: None, shown: false, on: true,
            };
            Some(mship_screen::proto::State { outputs: vec![of("DSI-1", Some(mship_screen::UI)), of("DP-1", None)], inside: false })
        }
    }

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
            asleep: Box::new(|_| false),
            screen: Box::new(Displays::default()),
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

    #[test]
    fn the_screen_is_assigned_with_its_keys_and_nothing_else_moves() {
        let (h, _, services, dir) = starting("screen");
        let other = dir.join("vms/other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::copy(dir.join("vms/vm/vm.json"), other.join("vm.json")).unwrap();
        let before = h.assoc();
        h.assign_screen("other").unwrap();
        let moved: Vec<String> = h.assoc().into_iter().filter(|(g, o)| before[g] != *o).map(|x| x.0).collect();
        assert_eq!(moved, ["buttons", "display"]);
        assert!(!h.has_screen(&other), "assigned, not shown yet");
        h.give_all(&other);
        assert!(h.has_screen(&other));
        // one without a place for a screen: as it was
        let e = h.assign_screen("new").unwrap_err().0;
        assert!(e.contains("display"), "{e}");
        assert_eq!(h.assoc()["display"], "other");
        // what is refused when it is shown is told
        services.lock().unwrap().insert("gnss".into(), "the receiver is gone".into());
        assert_eq!(h.give_all(&dir.join("vms/vm")), [("location".to_string(), "the receiver is gone".to_string())]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn home_held_again_shows_who_the_screen_is_assigned_to() {
        let (h, _, _, dir) = starting("toggle");
        for vm in ["a-first", "other"] {
            std::fs::create_dir_all(dir.join("vms").join(vm)).unwrap();
            std::fs::copy(dir.join("vms/vm/vm.json"), dir.join("vms").join(vm).join("vm.json")).unwrap();
        }
        let hold = || {
            h.inner.lock().unwrap().changed_at = None;
            h.toggle()["display"].clone()
        };
        h.assign_screen("other").unwrap();
        assert!(hold().ends_with("/other"));
        assert_eq!(hold(), "host");
        assert!(hold().ends_with("/other"), "again, and not the first of the list");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_vm_that_hasnt_drawn_yet_gets_the_screen_with_its_first_picture() {
        let (h, _, _, dir) = starting("rises");
        let vm = dir.join("vms/vm");
        assert!(!h.rises(&vm), "mothershipd was restarted: it may run for days");
        h.begins(&vm);
        assert!(h.rises(&vm));
        h.toggle();
        assert!(!h.has_screen(&vm), "no black screen");
        // its launcher, as at every start
        h.give_when(&vm, Some(When::Running));
        assert!(h.rises(&vm) && !h.has_screen(&vm));
        h.take_named(&[]);
        h.wanted(&vm);
        h.give_when(&vm, Some(When::Shown));
        assert!(!h.rises(&vm) && h.has_screen(&vm));
        // one that never draws isn't waited for
        h.release(&vm);
        h.begins(&vm);
        h.inner.lock().unwrap().began.values_mut().for_each(|t| *t = t.checked_sub(FIRST_PICTURE).unwrap());
        assert!(!h.rises(&vm));
        std::fs::remove_dir_all(dir).unwrap();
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

    /// The screen and the external display are the VM's, and it is shown.
    fn shown(name: &str) -> (Handover, Displays, PathBuf, PathBuf) {
        let (h, _, _, dir) = starting(name);
        let screen = Displays::default();
        let Handover { inner, looked, reg, publish, env } = h;
        let n = |id: &str, contract: &str, group: &str| Handle::new(id, contract, group, "", Direction::Both, group).while_shown();
        reg.set(vec![n("display:panel0", "mship.display", "display"), n("display:external", "mship.display", "display-ext")]);
        let h = Handover { inner, looked, reg, publish, env: Env { screen: Box::new(screen.clone()), ..env } };
        let vm = dir.join("vms/vm").canonicalize().unwrap();
        h.give_named(&vm, vec!["display".into(), "display-ext".into()]).unwrap();
        assert_eq!(held(&h), ["display", "display-ext"]);
        (h, screen, vm, dir)
    }

    #[test]
    fn the_panel_and_the_external_display_go_to_the_vm_and_come_back() {
        let (h, screen, vm, dir) = shown("panel");
        assert_eq!(screen.said(), ["external vm", "panel vm"]);
        // home: both
        h.toggle(); // (right after the other: a bounce)
        assert!(screen.said().is_empty());
        h.take_screen();
        assert_eq!(screen.said(), ["external nobody", "panel home"]);
        h.give_named(&vm, vec!["display".into()]).unwrap();
        // the power key from outside: the panel is taken back for it, and given again
        h.screen(false);
        assert_eq!((screen.said(), held(&h).len()), (vec!["panel vm".to_string(), "panel home".into()], 0));
        h.screen(true);
        assert_eq!((screen.said(), held(&h)), (vec!["panel vm".to_string()], vec!["display".to_string()]));
        // it stops
        h.release(&vm);
        assert!(screen.said() == ["panel home"] && held(&h).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_mship_screen_did_itself_is_taken_over() {
        let (h, screen, _, dir) = shown("adopt");
        screen.said();
        h.adopt("DSI-1", "DP-1");
        assert!(screen.said().is_empty(), "nothing to do while they agree");
        // it started from nothing: the external display is asked for again, the panel is the home screen's
        *screen.0.lock().unwrap() = Default::default();
        h.adopt("DSI-1", "DP-1");
        assert_eq!((screen.said(), held(&h)), (vec!["panel home".to_string(), "external vm".into()], vec!["display-ext".to_string()]));
        // mothershipd doesn't know of a VM that is shown: home
        screen.panel_to(Some("other"));
        screen.said();
        h.adopt("DSI-1", "DP-1");
        assert_eq!(screen.said(), ["panel home"]);
        std::fs::remove_dir_all(dir).unwrap();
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
        // (usb and cameras here; the screen's own groups have their own test)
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
    fn what_was_taken_by_hand_stays_until_it_is_asked_for() {
        let (h, asked, _, dir) = starting("kept");
        let vm = dir.join("vms/vm");
        std::fs::write(dir.join("config/hardware.json"), json!({"wifi-2g": "vm", "location": "vm", "cameras": "vm"}).to_string()).unwrap();
        let start = || h.give_when(&vm, Some(When::Running));
        let taken = |h: &Handover| {
            h.take_named(&["wifi-2g".into()]);
            attaches(&asked);
        };
        let changed = |h: &Handover| {
            h.handles_changed(&[]);
            h.handles_changed(&["test".into()]);
            held(h)
        };
        const ALL: [&str; 3] = ["cameras", "location", "wifi-2g"];
        start();
        taken(&h);
        assert_eq!(changed(&h), ["cameras", "location"], "a handle change must not lend it again");
        assert_eq!(attaches(&asked), ["camera", "gnss"]);
        // nor does its first frame, or its own service that goes away and returns
        h.give_when(&vm, Some(When::Shown));
        let all = h.reg.list().handles.into_iter().map(|i| i.handle).collect::<Vec<_>>();
        h.reg.set(vec![]);
        h.handles_changed(&[]);
        h.reg.set(all);
        assert_eq!(changed(&h), ["cameras", "location"], "what it had comes back, what was taken doesn't");
        // a restarted mothershipd knows it
        let Handover { looked, reg, publish, env, .. } = h;
        let h = Handover { looked, ..Handover::with(env, reg, publish) };
        assert_eq!(changed(&h), ["cameras", "location"]);
        // given again
        h.give_named(&vm, vec!["wifi-2g".into()]).unwrap();
        assert_eq!(changed(&h), ALL);
        // assigned again, or everything asked for (Show)
        taken(&h);
        h.assign("wifi-2g", "vm").unwrap();
        assert_eq!(changed(&h), ALL);
        taken(&h);
        h.give_all(&vm);
        assert_eq!(changed(&h), ALL);
        // the VM stops: its next start gets everything, also when everything had been taken
        h.take_named(&[]);
        assert!(changed(&h).is_empty());
        h.release(&vm);
        h.give_when(&vm, Some(When::Running));
        assert_eq!(held(&h), ALL);
        // mothershipd's own taking (the screen, a VM's stop) keeps nothing back
        h.take(&["wifi-2g"]);
        assert_eq!(changed(&h), ALL);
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
        h.give_all(&dir.join("vms/old"));
        let st = h.state().states;
        for g in ["location", "cameras", "later"] {
            assert_eq!(st[g].report.state, Progress::Refused, "{g}");
            assert!(!st[g].report.why.is_empty());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// wifi-2g of `new`, whose service says that the guest's driver is connected or not.
    fn lent(name: &str) -> (Handover, impl Fn(bool), impl Fn(bool), Arc<Mutex<usize>>, PathBuf) {
        let (h, says, dir) = phone(name);
        let (asleep, asked) = (Arc::new(Mutex::new(false)), Arc::new(Mutex::new(0)));
        let (a, n, s) = (asleep.clone(), asked.clone(), says.clone());
        let env = Env {
            asleep: Box::new(move |_| *a.lock().unwrap()),
            ask: Box::new(move |_, cmd| {
                let what = cmd.split(' ').next().unwrap();
                *n.lock().unwrap() += (what == "state") as usize;
                Ok(s.lock().unwrap()[what].clone())
            }),
            ..h.env
        };
        let h = Handover { inner: h.inner, looked: h.looked, reg: h.reg, publish: h.publish, env };
        let there = move |on: bool| {
            let r = if on { Report::new(Progress::Ready, "") } else { Report::new(Progress::Lent, "").lost("it is gone") };
            says.lock().unwrap().insert("state", r.reply());
        };
        (h, there, move |on| *asleep.lock().unwrap() = on, asked, dir)
    }

    /// So much time passes.
    fn later(h: &Handover, t: Duration) {
        let mut i = h.inner.lock().unwrap();
        i.lost.values_mut().for_each(|x| *x = x.checked_sub(t).unwrap());
        i.lent_at.values_mut().for_each(|x| *x = x.checked_sub(t).unwrap());
    }

    fn trouble(h: &Handover) -> Option<String> {
        h.look();
        let s = h.state().states["wifi-2g"].clone();
        assert!(s.report.lost.is_empty(), "only for mothershipd");
        s.trouble.then_some(s.report.why)
    }

    #[test]
    fn a_driver_that_went_away_is_told() {
        let (h, there, _, _, dir) = lent("lost");
        // never connected: a guest that starts, or has no driver
        there(false);
        h.assign("wifi-2g", "new").unwrap();
        h.look();
        later(&h, NO_DRIVER * 10);
        assert_eq!(trouble(&h), None);
        assert!(h.state().states["wifi-2g"].report.why.starts_with("nothing in the VM has connected"));
        assert_eq!(h.every(false), Some(SLOW), "it may still come, with nobody looking");
        // connected: nobody asks any more
        there(true);
        assert_eq!((trouble(&h), h.every(false)), (None, None));
        // its service restarts: watched again, and told after a minute
        there(false);
        h.handles_changed(&["test".into()]);
        assert_eq!(h.every(false), Some(WATCH));
        assert_eq!(trouble(&h), None);
        later(&h, NO_DRIVER - Duration::from_secs(1));
        assert_eq!(trouble(&h), None);
        later(&h, Duration::from_secs(5));
        assert_eq!(trouble(&h).as_deref(), Some("it is gone"));
        assert_eq!(h.every(false), Some(SLOW));
        assert_eq!(h.every(true), Some(WATCH));
        // over by itself
        there(true);
        assert_eq!((trouble(&h), h.every(false)), (None, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_driver_ends_with_the_loan_and_the_vm() {
        let (h, there, _, _, dir) = lent("ends");
        let gone = || {
            there(true);
            h.give_named(&dir.join("vms/new"), vec!["wifi-2g".into()]).unwrap();
            h.look();
            there(false);
            h.look();
            later(&h, NO_DRIVER * 2);
            assert!(trouble(&h).is_some());
        };
        h.assign("wifi-2g", "new").unwrap();
        gone();
        h.take_named(&["wifi-2g".into()]);
        assert_eq!((trouble(&h), h.every(false)), (None, None));
        gone();
        h.release(&dir.join("vms/new"));
        h.give_named(&dir.join("vms/new"), vec!["wifi-2g".into()]).unwrap();
        h.look();
        later(&h, NO_DRIVER * 2);
        assert_eq!((trouble(&h), h.every(false)), (None, Some(SLOW)), "its next start: it boots");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_sleeping_vm_is_left_alone() {
        let (h, there, sleeps, asked, dir) = lent("sleeps");
        there(true);
        h.assign("wifi-2g", "new").unwrap();
        h.look();
        there(false);
        h.look();
        later(&h, NO_DRIVER * 2);
        assert_eq!(h.every(false), Some(SLOW));
        sleeps(true);
        assert_eq!(h.every(false), None, "no timer while it sleeps");
        // somebody looks at it meanwhile: its time still doesn't count
        h.look();
        later(&h, NO_DRIVER * 2);
        assert_eq!(trouble(&h), None);
        // the thread itself: it asks at once, and then no more until the VM is awake
        let h = Arc::new(h);
        h.clone().watch();
        std::thread::sleep(Duration::from_millis(300));
        let n = *asked.lock().unwrap();
        for _ in 0..5 {
            h.looked_at(false); // every policy pass
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(*asked.lock().unwrap(), n);
        // awake again: its minute starts anew
        sleeps(false);
        assert_eq!(trouble(&h), None);
        later(&h, NO_DRIVER);
        assert!(trouble(&h).is_some());
        sleeps(true); // the thread stays without a timer
        h.looked_at(false);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
