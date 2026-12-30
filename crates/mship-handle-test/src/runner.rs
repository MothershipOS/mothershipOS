//! A run: which cases, each in a process of its own with a time limit, the test VM around them, and the user's phone as it
//! was afterwards.
//!
//! What has to be put back is written down before anything is changed (`handle-tests.restore.json`): the assignments, the
//! screen, the services that ran. It is put back at the end, on Ctrl-C and on SIGTERM; by a guard process if this one
//! dies; and by `mship-handle-test --restore` (at the next start, or at boot) if the phone did.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mship_core::api::{HandleList, Op};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lifecycle::{self, Job};
use crate::phone::{Paths, Phone};
use crate::report::{self, Detail, Row, Verdict};
use crate::{Level, Outcome};

const STATE: &str = "/var/lib/mothership/handle-tests.restore.json";
const DETAIL: &str = "/var/lib/mothership/handle-tests-detail.json";
const ASSOC: &str = "/var/lib/mothership/config/hardware.json";
const LOCK: &str = "/run/mothership/handle-test.lock";
/// the case process writes its outcomes here
const OUT: &str = "MSHIP_HANDLE_TEST_OUT";
const LINUX: &str = " (Linux VM)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Platform {
    /// cuttlefish-arm64: every slot there is (PixelOS's platform)
    #[default]
    Android,
    /// efi-virt-arm64: the desktop Linux VMs' (other GPU contexts, the presenter copies)
    Linux,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// none: all
    pub classes: Vec<String>,
    /// none: all
    pub levels: Vec<Level>,
    pub json: bool,
    pub list: bool,
    pub restore: bool,
    pub platform: Platform,
    pub package: Option<PathBuf>,
    /// one of the user's VMs instead of the test VM (crate::realvm)
    pub vm: Option<String>,
    pub confirm: Option<String>,
}

pub const USAGE: &str = "mship-handle-test [class...] [--level host|data|lifecycle]... [--platform android|linux] [--json] [--list]
mship-handle-test --vm NAME [--confirm WHAT] [--json]
mship-handle-test --restore

Does the phone's hardware reach a VM? Each handle's cases, against its contract, with a small test VM.
  --level      only these levels: host (no VM, any time), data and lifecycle (a test VM; none of yours may run)
  --platform   the test VM's platform: android (as PixelOS, every slot; default) or linux (as the Ubuntu desktop)
  --vm         one of your VMs, running, instead of the test VM: each hardware group lent, taken back, lent again
  --confirm    with --vm: you tried WHAT (a group, or wifi-join) in the VM, and it worked
  --list       the cases of this phone, without running them
  --json       print the detail file instead of text
  --restore    put back what a run that was cut off left changed
  --package D  the test VM's files (default: handle-test/ beside this program)
Exit: 0 all fine, 1 something failed, 2 it couldn't run, 3 nothing failed but something wasn't tested.
Results: /var/lib/mothership/handle-tests.json (per class) and handle-tests-detail.json (per case).";

pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--json" => o.json = true,
            "--list" => o.list = true,
            "--restore" => o.restore = true,
            "--level" => {
                for l in value()?.split(',') {
                    o.levels.push(match l {
                        "host" => Level::Host,
                        "data" => Level::Data,
                        "lifecycle" => Level::Lifecycle,
                        l => return Err(format!("no level {l:?} (host, data, lifecycle)")),
                    });
                }
            }
            "--platform" => {
                o.platform = match value()?.as_str() {
                    "android" => Platform::Android,
                    "linux" => Platform::Linux,
                    p => return Err(format!("no platform {p:?} (android, linux)")),
                }
            }
            "--vm" => o.vm = Some(value()?.clone()),
            "--confirm" => o.confirm = Some(value()?.clone()),
            "--package" => o.package = Some(value()?.into()),
            c if c.starts_with('-') => return Err(format!("unknown option {c}")),
            c => {
                let all: Vec<&str> = crate::classes::all().iter().map(|(n, _)| *n).collect();
                if !all.contains(&c) {
                    return Err(format!("no class {c:?} (there are: {})", all.join(", ")));
                }
                o.classes.push(c.into());
            }
        }
    }
    if o.confirm.is_some() && o.vm.is_none() {
        return Err("--confirm needs --vm".into());
    }
    Ok(o)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ------------------------------------------------ ending early
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn catch_signals() {
    for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(s, on_signal as *const () as libc::sighandler_t) };
    }
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) }; // the terminal may be gone: putting things back goes on
}

fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

// ------------------------------------------------ the phone as it was
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Before {
    /// hardware.json as it was, byte for byte; none: there was none
    hardware: Option<String>,
    assoc: BTreeMap<String, String>,
    screen: bool,
    services: Vec<String>,
    #[serde(default)]
    radios: Radios,
}

/// The user's connections. A state that can't be read is not compared, and said nowhere: a phone may lack either.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Radios {
    wifi_on: Option<bool>,
    /// the connection that was up
    wifi: Option<String>,
    bt_on: Option<bool>,
}

fn radios(p: &Phone) -> Radios {
    let w = p.op(Op::WifiStatus).unwrap_or_default();
    let b = p.op(Op::BtStatus).unwrap_or_default();
    Radios {
        wifi_on: w["radio"].as_bool().filter(|_| w["present"] == true),
        wifi: w["ssid"].as_str().filter(|_| w["state"] == "connected").map(String::from),
        bt_on: b["powered"].as_str().filter(|_| b["present"] == true).map(|v| v == "yes"),
    }
}

/// What still differs from `b`. Only a state that was known before counts.
fn radios_differ(b: &Radios, n: &Radios) -> Vec<String> {
    let on = |o: Option<bool>| o.map_or("gone", |o| if o { "on" } else { "off" });
    let mut d = vec![];
    if b.wifi_on.is_some() && n.wifi_on != b.wifi_on {
        d.push(format!("Wi-Fi was {}, is {}", on(b.wifi_on), on(n.wifi_on)));
    }
    if b.wifi.is_some() && n.wifi != b.wifi {
        d.push(format!("Wi-Fi was connected to {}, is {}", b.wifi.as_deref().unwrap_or_default(), n.wifi.as_deref().map_or("not connected".into(), |w| format!("connected to {w}"))));
    }
    if b.bt_on.is_some() && n.bt_on != b.bt_on {
        d.push(format!("Bluetooth was {}, is {}", on(b.bt_on), on(n.bt_on)));
    }
    d
}

/// The switches back as they were; the connection comes back by itself (NetworkManager), which gets `wait`. No
/// connection is made here: that would need the user's password, and may be another network by now.
fn radios_back(p: &Phone, b: &Radios, wait: Duration) -> Vec<String> {
    let t = Instant::now();
    let mut tried = false;
    loop {
        let n = radios(p);
        let d = radios_differ(b, &n);
        if d.is_empty() || t.elapsed() > wait {
            return d;
        }
        // a service that just restarted may still be on its way: the switches only after a moment
        if !tried && t.elapsed() > wait / 6 {
            tried = true;
            if let Some(on) = b.wifi_on.filter(|_| n.wifi_on.is_some() && n.wifi_on != b.wifi_on) {
                let _ = p.op(Op::WifiRadio { on });
            }
            if let Some(on) = b.bt_on.filter(|_| n.bt_on.is_some() && n.bt_on != b.bt_on) {
                let _ = p.op(Op::BtPower { on });
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn systemctl(args: &[&str]) -> String {
    Command::new("systemctl").args(args).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

fn active_services() -> Vec<String> {
    systemctl(&["list-units", "--state=active", "--plain", "--no-legend", "mship-*.service"])
        .lines().filter_map(|l| l.split_whitespace().next()).map(String::from).collect()
}

fn write_down(p: &Phone) -> Result<(), String> {
    let b = Before {
        hardware: std::fs::read_to_string(p.paths.at(ASSOC)).ok(),
        assoc: p.assoc()?,
        screen: p.op(Op::ScreenStatus)? == Value::Bool(true),
        services: active_services(),
        radios: radios(p),
    };
    report::save(&p.paths.at(STATE), &b).map_err(|e| format!("{}: {e}", p.paths.at(STATE).display()))
}

/// Everything back as [`write_down`] found it. Nothing to do when nothing is written down. What can't be put back stays
/// written down, and is said.
pub fn restore(p: &Phone) -> Result<bool, String> {
    let file = p.paths.at(STATE);
    let Ok(text) = std::fs::read_to_string(&file) else { return Ok(false) };
    let b: Before = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    // mothershipd may just be starting (boot, or a case that restarted it)
    p.daemon(Duration::from_secs(30))?;
    let mut wrong = vec![];
    if let Err(e) = p.give_back() {
        wrong.push(e);
    }
    if p.stop_vm().is_err() {
        p.end_vm();
    }
    if let Err(e) = remove_vm(p) {
        wrong.push(e);
    }
    let running = active_services();
    for s in b.services.iter().filter(|s| !running.contains(s)) {
        systemctl(&["start", s]);
    }
    let have = p.assoc().unwrap_or_default();
    for (g, owner) in b.assoc.iter().filter(|(g, o)| have.get(*g).is_some_and(|h| h != *o)) {
        if let Err(e) = p.op(Op::HandoverAssign { item: g.clone(), owner: owner.clone() }) {
            wrong.push(format!("{g} was {owner}'s: {e}"));
        }
    }
    // the same bytes: mothershipd wrote "host" for groups the user never assigned
    let hw = p.paths.at(ASSOC);
    if std::fs::read_to_string(&hw).ok() != b.hardware {
        let r = match &b.hardware {
            None => std::fs::remove_file(&hw),
            Some(t) => replace(&hw, t),
        };
        if let Err(e) = r {
            wrong.push(format!("{}: {e}", hw.display()));
        }
    }
    let _ = p.op(Op::ScreenSet { on: b.screen });
    match p.assoc() {
        Ok(a) => wrong.extend(b.assoc.iter().filter(|(g, o)| a.get(*g).is_some_and(|h| h != *o)).map(|(g, o)| format!("{g} was assigned to {o}, is {}'s", a[g]))),
        Err(e) => wrong.push(e),
    }
    // said, but not kept: a network out of reach (after a reboot elsewhere) would hold up every later run
    let radios = radios_back(p, &b.radios, Duration::from_secs(if p.paths.real() { 45 } else { 3 }));
    if wrong.is_empty() {
        std::fs::remove_file(&file).map_err(|e| e.to_string())?;
        if radios.is_empty() { Ok(true) } else { Err(radios.join("; ")) }
    } else {
        wrong.extend(radios);
        Err(format!("{}. Try mship-handle-test --restore", wrong.join("; ")))
    }
}

/// Replace a file's content, keeping its owner and mode.
fn replace(p: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    if let Ok(m) = std::fs::metadata(p) {
        std::fs::set_permissions(&tmp, m.permissions())?;
        let _ = std::os::unix::fs::chown(&tmp, Some(m.uid()), Some(m.gid()));
    }
    std::fs::rename(tmp, p)
}

/// A process that outlives this one: when its input ends (this process is gone, however), it puts back what is still
/// written down.
fn guard() -> Result<Child, String> {
    let mut c = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    c.arg("--guard").stdin(Stdio::piped()).stdout(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid(); // Ctrl-C and a closing terminal are for the runner
            Ok(())
        });
    }
    c.spawn().map_err(|e| format!("guard: {e}"))
}

pub fn guard_main() -> i32 {
    catch_signals();
    let _ = std::io::stdin().read_to_end(&mut vec![]);
    match restore(&Phone::new(Paths::from_env())) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("mship-handle-test: not everything is as it was: {e}");
            1
        }
    }
}

// ------------------------------------------------ the test VM
fn session_user() -> Option<(u32, u32)> {
    let pw = unsafe { libc::getpwnam(c"mship".as_ptr()) };
    (!pw.is_null()).then(|| unsafe { ((*pw).pw_uid, (*pw).pw_gid) })
}

/// Only what this program made: its package names it.
fn remove_vm(p: &Phone) -> Result<(), String> {
    let d = &p.vm.dir;
    if !d.exists() {
        return Ok(());
    }
    let ours = std::fs::read_to_string(d.join("mothership-package.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).is_some_and(|v| v["id"] == p.vm.name.as_str());
    if !ours {
        return Err(format!("{} isn't the test VM's: move it away", d.display()));
    }
    if p.running() {
        return Err("the test VM still runs".into());
    }
    mship_core::installed::forget(&p.paths.at(mship_core::installed::RECORDS), &p.vm.name);
    std::fs::remove_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))
}

fn package(o: &Options) -> Result<PathBuf, String> {
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("handle-test")));
    let d = o.package.clone().or(beside).unwrap_or_default();
    Some(&d).filter(|d| d.join("vm.json").is_file()).and_then(|d| d.canonicalize().ok()).ok_or_else(|| format!("the test VM isn't there ({})", d.display()))
}

/// The VM's directory, there only while tests run: mothershipd lists every directory under vms/ as a VM.
fn make_vm(p: &Phone, pkg: &Path, platform: Platform) -> Result<(), String> {
    remove_vm(p)?;
    let d = &p.vm.dir;
    let e = |e: std::io::Error| format!("{}: {e}", d.display());
    std::fs::create_dir_all(d.join("pkg")).map_err(e)?;
    std::fs::copy(pkg.join("mothership-package.json"), d.join("mothership-package.json")).map_err(e)?;
    // the big files aren't copied: read only, and gone again in minutes
    for f in std::fs::read_dir(pkg.join("pkg")).map_err(e)?.flatten() {
        std::os::unix::fs::symlink(f.path(), d.join("pkg").join(f.file_name())).map_err(e)?;
    }
    match platform {
        Platform::Android => std::fs::File::create(d.join("disk.img")).and_then(|f| f.set_len(16 << 20)).map_err(e)?,
        Platform::Linux => std::fs::copy(pkg.join("linux.img"), d.join("disk.img")).map(|_| ()).map_err(e)?,
    }
    // vm.json last: with it, it is a VM
    let conf = if platform == Platform::Linux { "vm-linux.json" } else { "vm.json" };
    std::fs::copy(pkg.join(conf), d.join("vm.json")).map_err(e)?;
    if let Some((uid, gid)) = session_user().filter(|_| unsafe { libc::geteuid() } == 0) {
        for f in [d.clone(), d.join("pkg"), d.join("disk.img"), d.join("vm.json"), d.join("mothership-package.json")] {
            std::os::unix::fs::chown(&f, Some(uid), Some(gid)).map_err(e)?;
        }
    }
    // without a record it isn't started
    mship_core::installed::adopt(&p.paths.at(mship_core::installed::RECORDS), d, "the hardware tests")
}

// ------------------------------------------------ what to run
/// The classes a platform's manifest has slots for.
fn slot_classes(manifest: &str) -> BTreeSet<String> {
    let v: Value = serde_json::from_str(manifest).unwrap_or_default();
    v["slots"].as_object().into_iter().flatten().filter_map(|(_, s)| s["contract"].as_str()?.strip_prefix("mship.").map(String::from)).collect()
}

/// `l` with only these classes: the cases that take every group then take only these classes' groups.
fn only(l: &HandleList, keep: &dyn Fn(&str) -> bool) -> HandleList {
    let class = |id: &str| id.split(':').next().unwrap_or(id).to_string();
    let contract = |h: &mship_core::handle::Handle| h.contract.strip_prefix("mship.").map(String::from).unwrap_or(class(&h.id));
    let handles: Vec<_> = l.handles.iter().filter(|i| keep(&contract(&i.handle))).cloned().collect();
    let groups = l.groups.iter().filter(|g| g.handles.iter().any(|h| handles.iter().any(|i| i.handle.id == *h))).cloned().collect();
    HandleList { handles, groups }
}

fn suffixed(mut jobs: Vec<Job>, p: Platform) -> Vec<Job> {
    if p == Platform::Linux {
        for r in jobs.iter_mut().flat_map(|j| &mut j.rows) {
            r.1.push_str(LINUX);
        }
    }
    jobs
}

/// This phone's cases for the options.
fn plan(l: &HandleList, o: &Options) -> Vec<Job> {
    let linux = slot_classes(include_str!("../vm/vm-linux.json"));
    let keep = |c: &str| (o.classes.is_empty() || o.classes.iter().any(|x| x == c)) && (o.platform == Platform::Android || linux.contains(c));
    let jobs = lifecycle::jobs(&only(l, &keep), mship_core::device::external_output().is_some());
    let jobs = jobs.into_iter()
        .filter(|j| o.levels.is_empty() || o.levels.contains(&j.level))
        .filter(|j| o.platform == Platform::Android || j.level != Level::Host) // the host side is the same for both
        .filter(|j| j.rows.iter().all(|r| keep(&r.0)))
        .collect();
    suffixed(jobs, o.platform)
}

fn rows(j: &Job) -> Vec<Row> {
    j.rows.iter().map(|(class, case, loses)| Row {
        class: class.clone(), level: report::level(j.level).into(), case: case.clone(), loses: loses.clone(), own: j.own,
        text: "not run yet".into(), ..Row::default()
    }).collect()
}

/// Run by the case's own process: `--case <platform> <level> <class> <case>` (a job is known by its first row).
pub fn case_main(args: &[String]) -> i32 {
    let [platform, level, class, case] = args else { return 2 };
    let o = Options { platform: if platform == "linux" { Platform::Linux } else { Platform::Android }, classes: std::env::var("MSHIP_HANDLE_TEST_CLASSES").ok()
        .map(|c| c.split(',').filter(|c| !c.is_empty()).map(String::from).collect()).unwrap_or_default(), ..Options::default() };
    let mut p = Phone::new(Paths::from_env());
    let l = match p.list() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let Some(j) = plan(&l, &o).into_iter().find(|j| report::level(j.level) == level && j.rows[0].0 == *class && j.rows[0].1 == *case) else {
        eprintln!("{class} › {case}: not a case (any more)");
        return 2;
    };
    let mut rs = rows(&j);
    for (r, o) in rs.iter_mut().zip((j.run)(&mut p)) {
        r.set(o);
    }
    let Some(out) = std::env::var_os(OUT) else {
        println!("{}", serde_json::to_string_pretty(&rs).unwrap());
        return 0;
    };
    if report::save(Path::new(&out), &rs).is_ok() { 0 } else { 2 }
}

enum End {
    Done,
    TimedOut,
    Stopped,
    Died(String),
}

/// Wait for a case's process; at its limit, or when the run is stopped, it and everything it started are killed.
fn supervise(mut c: Child, limit: Duration) -> End {
    let t = Instant::now();
    let kill = |c: &mut Child| {
        unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) };
        let _ = c.wait();
    };
    loop {
        match c.try_wait() {
            Ok(Some(s)) if s.success() => return End::Done,
            Ok(Some(s)) => {
                let mut err = String::new();
                unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) }; // what it left behind (it would hold stderr open)
                if let Some(mut e) = c.stderr.take() {
                    let _ = e.read_to_string(&mut err);
                }
                let last: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty() && !l.contains("RUST_BACKTRACE")).collect();
                return End::Died(format!("{s}{}", if last.is_empty() { String::new() } else { format!(": {}", last[last.len().saturating_sub(3)..].join(" / ")) }));
            }
            _ => {}
        }
        if stopped() {
            kill(&mut c);
            return End::Stopped;
        }
        if t.elapsed() >= limit {
            kill(&mut c);
            return End::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run_job(j: &Job, o: &Options, paths: &Paths) -> Vec<Row> {
    let mut rs = rows(j);
    let out = paths.at(&format!("/run/mothership/handle-test-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&out);
    let t = Instant::now();
    let platform = if o.platform == Platform::Linux { "linux" } else { "android" };
    let child = std::env::current_exe().and_then(|exe| Command::new(exe).args(["--case", platform, report::level(j.level), &j.rows[0].0, &j.rows[0].1])
        .env(OUT, &out).env("MSHIP_HANDLE_TEST_CLASSES", o.classes.join(",")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).process_group(0).spawn());
    let end = match child {
        Ok(c) => supervise(c, j.limit),
        Err(e) => End::Died(e.to_string()),
    };
    let got: Vec<Row> = std::fs::read_to_string(&out).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    for r in &mut rs {
        match (&end, got.iter().find(|g| g.same(r))) {
            (End::Done, Some(g)) => *r = g.clone(),
            (End::Stopped, _) => r.not_run("the run was stopped"),
            (End::TimedOut, _) => r.set(Outcome::Fail { what: format!("no result within {} s: it hangs", j.limit.as_secs()), look_at: "the class's service, the test VM's kernel.log".into() }),
            (End::Done, None) => r.set(Outcome::Fail { what: "the case ended without a result".into(), look_at: "crates/mship-handle-test".into() }),
            (End::Died(why), _) => r.set(Outcome::Fail { what: format!("the case itself broke: {why}"), look_at: "crates/mship-handle-test/src/classes".into() }),
        }
        (r.at, r.ms) = (now(), t.elapsed().as_millis() as u64);
    }
    rs
}

/// One case at a time, in the order of the plan.
fn run_all(p: &mut Phone, jobs: &[Job], o: &Options, say: &dyn Fn(&str)) -> (Vec<Row>, String) {
    let mut done: Vec<Row> = vec![];
    let left_out = |done: &mut Vec<Row>, jobs: &[&Job], why: &str| {
        for r in jobs.iter().flat_map(|j| rows(j)) {
            let mut r = r;
            r.not_run(why);
            r.at = now(); // asked for, and not tested: an earlier result doesn't stand
            done.push(r);
        }
    };
    let progress = |rs: &[Row]| {
        for r in rs {
            say(&format!("{:8} {} › {} ({}.{} s)", serde_json::to_value(r.result).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(), r.class, r.case, r.ms / 1000, r.ms % 1000 / 100));
        }
    };
    let (host, vm): (Vec<&Job>, Vec<&Job>) = jobs.iter().partition(|j| j.level == Level::Host);
    for (n, j) in host.iter().enumerate() {
        if stopped() {
            left_out(&mut done, &host[n..], "the run was stopped");
            left_out(&mut done, &vm, "the run was stopped");
            return (done, "Stopped.".into());
        }
        let rs = run_job(j, o, &p.paths);
        progress(&rs);
        done.extend(rs);
    }
    if vm.is_empty() {
        return (done, String::new());
    }
    let refuse = |p: &Phone| match p.users_vms() {
        Ok(v) if v.is_empty() => None,
        Ok(v) => Some(format!("{} runs: the tests that lend hardware would take it away. Stop it and run them again.", v.join(" and "))),
        Err(e) => Some(e),
    };
    if let Some(why) = refuse(p) {
        left_out(&mut done, &vm, &why);
        return (done, why);
    }
    let ready = package(o).and_then(|pkg| {
        write_down(p)?;
        make_vm(p, &pkg, o.platform)
    });
    let guard = match ready.and_then(|()| guard()) {
        Ok(g) => g,
        Err(why) => {
            left_out(&mut done, &vm, &why);
            let back = restore(p).err().map(|e| format!(" Not everything is as it was: {e}")).unwrap_or_default();
            return (done, format!("{why}.{back}"));
        }
    };
    let mut ended = String::new();
    let mut no_vm = 0;
    for (n, j) in vm.iter().enumerate() {
        let _ = p.daemon(Duration::from_secs(30)); // the case before may have restarted it
        let why = if stopped() {
            Some("the run was stopped".to_string())
        } else {
            refuse(p).or_else(|| {
                // the VM the case needs, everything with the host: tried again for the next case, but not for ever
                match p.settle() {
                    Ok(()) => {
                        no_vm = 0;
                        None
                    }
                    Err(_) if stopped() => Some("the run was stopped".into()),
                    Err(e) => {
                        no_vm += 1;
                        say(&format!("the test VM isn't ready: {e}"));
                        Some(format!("the test VM isn't ready: {e}"))
                    }
                }
            })
        };
        match why {
            None => {
                let rs = run_job(j, o, &p.paths);
                progress(&rs);
                done.extend(rs);
            }
            Some(why) if no_vm == 1 => left_out(&mut done, &vm[n..=n], &why),
            Some(why) => {
                left_out(&mut done, &vm[n..], &why);
                ended = why;
                break;
            }
        }
    }
    if let Err(e) = restore(p) {
        ended = format!("{ended}{}NOT EVERYTHING IS AS IT WAS: {e}.", if ended.is_empty() { "" } else { "\n" });
    }
    let mut guard = guard;
    drop(guard.stdin.take());
    let _ = guard.wait();
    (done, ended)
}

/// `--vm`: the user's assignments are put back as after any run; the VM itself is only lent things.
fn real_vm(p: &Phone, vm: &str, o: &Options) -> Result<i32, String> {
    let mut all = crate::realvm::load(p);
    let file = p.paths.at(mship_core::check::VM_TESTS);
    let save = |all: &BTreeMap<String, mship_core::check::VmTests>| report::save(&file, all).map_err(|e| format!("{}: {e}", file.display()));
    if let Some(what) = &o.confirm {
        crate::realvm::confirm(all.get_mut(vm).ok_or(format!("{vm} was never tested here"))?, what, now())?;
        save(&all)?;
        return Ok(0);
    }
    let v = p.vms()?.into_iter().find(|v| v.vm == vm).ok_or(format!("no VM {vm}"))?;
    if !v.running || v.busy.is_some() {
        return Err(format!("start {} first, and let it finish starting", v.name));
    }
    let conf = std::fs::read_to_string(p.paths.at(mship_core::vmnet::VMS).join(vm).join("vm.json")).map_err(|e| e.to_string())?;
    let conf: Value = serde_json::from_str(&conf).map_err(|e| format!("vm.json: {e}"))?;
    write_down(p)?;
    let mut guard = guard()?;
    let r = crate::realvm::run(p, vm, &conf, &stopped, &|s| eprintln!("{s}"));
    let back = restore(p);
    drop(guard.stdin.take());
    let _ = guard.wait();
    let groups = r?;
    let package = mship_core::installed::load(vm).unwrap_or_default();
    let t = mship_core::check::VmTests { time: now(), release: mship_core::RELEASE.into(), version: package.version, digest: package.digest, groups };
    let failed = t.groups.values().any(|g| g.result == mship_core::check::TestResult::Fail);
    if o.json {
        println!("{}", serde_json::to_string_pretty(&t).unwrap());
    }
    all.insert(vm.into(), t);
    save(&all)?;
    back.map_err(|e| format!("NOT EVERYTHING IS AS IT WAS: {e}"))?;
    Ok(failed.into())
}

fn lock(p: &Paths) -> Result<std::fs::File, String> {
    use std::os::fd::AsRawFd;
    let f = p.at(LOCK);
    let _ = std::fs::create_dir_all(f.parent().unwrap_or(Path::new("/")));
    let h = std::fs::File::create(&f).map_err(|e| format!("{}: {e} (run it as root)", f.display()))?;
    if unsafe { libc::flock(h.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("another run is going on".into());
    }
    Ok(h)
}

pub fn exit_code(rows: &[Row], stopped: &str) -> i32 {
    if rows.iter().any(|r| r.result == Verdict::Fail) {
        1
    } else if !stopped.is_empty() || rows.iter().any(|r| r.result == Verdict::NotRun) {
        3
    } else {
        0
    }
}

pub fn main(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    };
    let mut p = Phone::new(Paths::from_env());
    let couldnt = |e: String| {
        eprintln!("mship-handle-test: {e}");
        2
    };
    if o.list {
        let l = match p.list() {
            Ok(l) => l,
            Err(e) => return couldnt(e),
        };
        for r in plan(&l, &o).iter().flat_map(rows) {
            println!("{:9} {} › {}: {}", r.level, r.class, r.case, r.loses);
        }
        return 0;
    }
    if p.paths.real() && unsafe { libc::geteuid() } != 0 {
        return couldnt("run it as root".into());
    }
    let _lock = match lock(&p.paths) {
        Ok(l) => l,
        Err(e) => return couldnt(e),
    };
    catch_signals();
    match restore(&p) {
        Ok(true) => eprintln!("an earlier run was cut off: the phone's assignments are as they were before it"),
        Ok(false) if o.restore => eprintln!("nothing to put back"),
        Ok(false) => {}
        Err(e) => return couldnt(format!("an earlier run was cut off, and not everything could be put back: {e}")),
    }
    if o.restore {
        return 0;
    }
    if let Some(vm) = &o.vm {
        return real_vm(&p, vm, &o).unwrap_or_else(couldnt);
    }
    let l = match p.list() {
        Ok(l) => l,
        Err(e) => return couldnt(e),
    };
    let t = Instant::now();
    let (done, ended) = run_all(&mut p, &plan(&l, &o), &o, &|s| eprintln!("{s}"));
    // the whole list, so that what was never tested shows as that
    let detail_file = p.paths.at(DETAIL);
    let before = report::load(&detail_file);
    let mut all: Vec<Row> = done.clone();
    for r in plan(&l, &Options::default()).iter().flat_map(rows) {
        if !all.iter().any(|x| x.same(&r)) {
            all.push(r);
        }
    }
    // Linux VM results only where such a run was made
    all.extend(before.cases.iter().filter(|b| b.case.ends_with(LINUX) && !all.iter().any(|x| x.same(b))).cloned().collect::<Vec<_>>());
    let head = |cases: Vec<Row>| Detail {
        schema: report::SCHEMA, release: mship_core::RELEASE.into(), phone: mship_core::device::model(), time: now(),
        took_ms: t.elapsed().as_millis() as u64, stopped: ended.clone(), cases,
    };
    let detail = head(report::merge(all, &before));
    let summary = report::summary(detail.time, &detail.cases);
    for r in [report::save(&detail_file, &detail), report::save(&p.paths.at(mship_core::check::HANDLE_TESTS), &summary)] {
        if let Err(e) = r {
            eprintln!("mship-handle-test: the results can't be saved: {e}");
        }
    }
    let mine = head(done);
    if o.json {
        println!("{}", serde_json::to_string_pretty(&mine).unwrap());
    } else {
        print!("{}", report::print(&mine));
    }
    exit_code(&mine.cases, &ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn options() {
        let o = parse(&args("display wifi --level data --level host --json")).unwrap();
        assert_eq!(o.classes, ["display", "wifi"]);
        assert_eq!(o.levels, [Level::Data, Level::Host]);
        assert!(o.json && !o.list);
        assert_eq!(parse(&args("--vm pixelos --confirm wifi-join")).unwrap().confirm.as_deref(), Some("wifi-join"));
        for bad in ["--confirm wifi-join", "screen", "--level all", "--level", "--what"] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_hang_and_a_crash_end_that_case_only() {
        let sh = |s: &str| Command::new("sh").args(["-c", s]).stderr(Stdio::piped()).process_group(0).spawn().unwrap();
        let t = Instant::now();
        assert!(matches!(supervise(sh("sleep 60 & wait"), Duration::from_millis(300)), End::TimedOut));
        assert!(t.elapsed() < Duration::from_secs(5));
        let End::Died(why) = supervise(sh("echo thread main panicked >&2; exit 101"), Duration::from_secs(5)) else { panic!() };
        assert!(why.contains("101") && why.contains("panicked"), "{why}");
        assert!(matches!(supervise(sh("true"), Duration::from_secs(5)), End::Done));
    }

    #[test]
    fn the_manifests_are_valid_and_declare_every_slot() {
        for (m, platform) in [(include_str!("../vm/vm.json"), "cuttlefish-arm64"), (include_str!("../vm/vm-linux.json"), "efi-virt-arm64")] {
            let (d, _) = mship_core::manifest::parse(&serde_json::from_str(m).unwrap()).unwrap();
            assert_eq!(d["platform"]["id"], platform);
            // the Linux one has none, as packages from before it: the default has to do everywhere
            assert_eq!(d.get("cid").and_then(Value::as_u64), (platform == "cuttlefish-arm64").then_some(crate::TestVm::default().cid.into()));
        }
        let slots = slot_classes(include_str!("../vm/vm.json"));
        let missing: Vec<&str> = crate::classes::all().iter().map(|(c, _)| *c).filter(|c| !slots.contains(*c) && *c != "power").collect(); // mship.power has no slot: every VM takes part
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn exit_codes() {
        let r = |v| Row { result: v, ..Row::default() };
        assert_eq!(exit_code(&[r(Verdict::Pass), r(Verdict::Manual), r(Verdict::NotHere)], ""), 0);
        assert_eq!(exit_code(&[r(Verdict::NotRun), r(Verdict::Fail)], ""), 1);
        assert_eq!(exit_code(&[r(Verdict::NotRun)], ""), 3);
        assert_eq!(exit_code(&[r(Verdict::Pass)], "Stopped."), 3);
    }
}
