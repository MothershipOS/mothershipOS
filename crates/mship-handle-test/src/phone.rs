//! The phone (and the test VM) as the cases see it: [`Ctx`] over mothershipd's API, the device services' control sockets
//! and the guest's server. Every change goes the way the UI goes: `handover.assign`, `vm.show`, `vm.start`, `vm.stop`.
//!
//! `MSHIP_HANDLE_TEST_ROOT=<dir>` moves every path under a directory, for tests on a PC with a mothershipd of their own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use mship_core::api::{GroupInfo, HandleList, Op, VmInfo, VmList};
use mship_core::client::Client;
use mship_core::handle::Lend;
use serde_json::{Value, json};

use crate::classes::display::eye::{OWNER, PRESENTER};
use crate::guest::{self, Addr};
use crate::{Ctx, Outcome, TestVm};

#[derive(Debug, Clone, Default)]
pub struct Paths(pub PathBuf);

impl Paths {
    pub fn from_env() -> Self {
        Paths(std::env::var_os("MSHIP_HANDLE_TEST_ROOT").map(PathBuf::from).unwrap_or_default())
    }
    pub fn at(&self, p: &str) -> PathBuf {
        if self.0.as_os_str().is_empty() { p.into() } else { self.0.join(p.trim_start_matches('/')) }
    }
    pub fn real(&self) -> bool {
        self.0.as_os_str().is_empty()
    }
}

fn wait<T>(limit: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let t = Instant::now();
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if t.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn tail(p: &Path, lines: usize) -> String {
    let s = String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned();
    let l: Vec<&str> = s.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    l[l.len().saturating_sub(lines)..].iter().map(|l| l.chars().take(200).collect::<String>()).collect::<Vec<_>>().join("\n")
}

/// The unit that serves a class (none: mothershipd itself).
fn unit(class: &str) -> Option<&'static str> {
    Some(match class {
        "audio" => "mship-audio",
        "battery" => "mship-battery",
        "bt" => "mship-bt-bridge",
        "camera" => "mship-camera",
        "fingerprint" => "mship-fingerprint",
        "gnss" => "mship-gnss",
        "modem" => "mship-modem",
        "net-shared" => "mship-net",
        "nfc" => "mship-nfc",
        "sensors" => "mship-sensors",
        "usb" => "mship-usb",
        "wifi" => "mship-wifi-bridge",
        _ => return None,
    })
}

pub struct Phone {
    pub paths: Paths,
    pub vm: TestVm,
    /// the display is lent only for the buttons (they go to the VM that is shown)
    shown_for_buttons: bool,
}

impl Phone {
    pub fn new(paths: Paths) -> Self {
        let vm = TestVm::default();
        let dir = paths.at(&vm.dir.to_string_lossy());
        Phone { vm: TestVm { dir, ..vm }, paths, shown_for_buttons: false }
    }

    pub fn op(&self, op: Op) -> Result<Value, String> {
        let mut c = Client::connect_to(&self.paths.at(mship_core::api::SOCKET).to_string_lossy()).map_err(|e| e.to_string())?;
        // a display handover waits for mship-screen, a service for its hardware
        let _ = c.set_timeout(Some(Duration::from_secs(45)));
        c.call(op).map_err(|e| e.to_string())
    }

    fn get<T: serde::de::DeserializeOwned>(&self, op: Op) -> Result<T, String> {
        serde_json::from_value(self.op(op)?).map_err(|e| e.to_string())
    }

    pub fn list(&self) -> Result<HandleList, String> {
        self.get(Op::HandlesList)
    }

    pub fn vms(&self) -> Result<Vec<VmInfo>, String> {
        self.get::<VmList>(Op::VmList).map(|l| l.vms)
    }

    /// The user's VMs that run (or are starting).
    pub fn users_vms(&self) -> Result<Vec<String>, String> {
        Ok(self.vms()?.into_iter().filter(|v| v.vm != self.vm.name && (v.running || v.busy.is_some())).map(|v| v.name).collect())
    }

    /// {group: "host" | VM name}
    pub fn assoc(&self) -> Result<BTreeMap<String, String>, String> {
        self.get(Op::HandoverAssoc)
    }

    pub fn holders(&self) -> Result<BTreeMap<String, String>, String> {
        let h: BTreeMap<String, String> = self.get(Op::HandoverStatus)?;
        Ok(h.into_iter().map(|(g, d)| (g, d.rsplit('/').next().unwrap_or(&d).to_string())).collect())
    }

    fn group(&self, group: &str) -> Result<GroupInfo, String> {
        let l = self.list()?;
        let names = || l.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", ");
        l.groups.iter().find(|g| g.name == group).cloned().ok_or_else(|| format!("no hardware group {group} on this phone (there are: {})", names()))
    }

    pub fn addr(&self) -> Addr {
        if self.paths.real() { Addr::Vsock(self.vm().cid) } else { Addr::Unix(self.paths.at("/guest.sock")) }
    }

    fn assign(&self, group: &str, owner: &str) -> Result<(), String> {
        self.op(Op::HandoverAssign { item: group.into(), owner: owner.into() }).map(|_| ())
    }

    fn has(&self, group: &str) -> bool {
        self.holders().is_ok_and(|h| h.get(group) == Some(&self.vm.name))
    }

    /// Assign, and for the screen's groups Show, as a user does.
    fn lend(&mut self, g: &GroupInfo) -> Result<(), String> {
        let shown = g.lend == Lend::WhileShown;
        if shown {
            self.op(Op::ScreenSet { on: true })?;
        }
        self.assign(&g.name, &self.vm.name)?;
        if shown && !self.has(&g.name) {
            if g.name != "display" && !self.has("display") {
                self.assign("display", &self.vm.name)?;
                self.shown_for_buttons = true;
            }
            self.op(Op::VmShow { vm: self.vm.name.clone() })?;
        }
        match wait(Duration::from_secs(5), || self.has(&g.name).then_some(())) {
            Some(()) => Ok(()),
            None => {
                let h = self.holders()?.get(&g.name).cloned().unwrap_or_else(|| "nobody".into());
                Err(format!("assigned {} to the test VM, {h} has it after 5 s: its service refused, or isn't there", g.name))
            }
        }
    }

    fn launcher_pid(&self) -> Option<i32> {
        mship_core::vmm::launcher(&self.vm.dir)
    }

    /// The test VM's crosvm processes.
    fn crosvm(&self) -> Vec<i32> {
        mship_core::vmm::of(&self.vm.dir)
    }

    /// mothershipd answers; it may be starting (a case restarted it, or the phone did).
    pub fn daemon(&self, limit: Duration) -> Result<(), String> {
        let mut last = String::new();
        wait(limit, || self.assoc().map_err(|e| last = e).ok()).map(|_| ()).ok_or_else(|| format!("mothershipd doesn't answer: {last}"))
    }

    pub fn running(&self) -> bool {
        self.vms().is_ok_and(|v| v.iter().any(|v| v.vm == self.vm.name && v.running))
    }

    fn stopped(&self, limit: Duration) -> bool {
        wait(limit, || (!self.running() && self.crosvm().is_empty()).then_some(())).is_some()
    }

    /// After its end nothing of the VM runs on: not its sound, its screen or its keys (their processes are in its cgroup).
    fn nothing_left(&self) -> Result<(), String> {
        let procs = format!("/sys/fs/cgroup/system.slice/mothershipd.service/vm-{}/cgroup.procs", self.vm.name);
        wait(Duration::from_secs(5), || still_runs(&read(&procs)).is_empty().then_some(()))
            .ok_or_else(|| format!("5 s after the VM's end these still run: {}", still_runs(&read(&procs)).join(", ")))
    }

    fn logs(&self) -> String {
        let log = |n: &str| Some(tail(&self.vm.dir.join(n), 6)).filter(|t| !t.is_empty()).map(|t| format!("{n}:\n{t}"));
        ["qemu.log", "launch.log", "kernel.log", "serial.log"].into_iter().filter_map(log).collect::<Vec<_>>().join("\n")
    }

    /// The guest answers; `server`: with a server newer than that one.
    pub fn answers(&self, limit: Duration, server: Option<u64>) -> Option<u64> {
        wait(limit, || guest::call(&self.addr(), "guest.hello", Value::Null, Duration::from_secs(3)).ok()?["server"].as_u64().filter(|s| Some(*s) != server))
    }

    /// Stop the VM the way the UI does. The test guest has no adb to be told through, so it is told over its own channel.
    pub fn stop_vm(&self) -> Result<(), String> {
        if !self.running() {
            return Ok(());
        }
        self.op(Op::VmStop { vm: self.vm.name.clone() })?;
        let _ = guest::call(&self.addr(), "guest.poweroff", Value::Null, Duration::from_secs(5));
        if !self.stopped(Duration::from_secs(90)) {
            return Err(format!("the test VM still runs 90 s after vm.stop\n{}", self.logs()));
        }
        self.nothing_left()
    }

    /// Whatever still runs of the test VM.
    pub fn end_vm(&self) {
        for p in self.crosvm() {
            unsafe { libc::kill(p, libc::SIGKILL) };
        }
        if !self.stopped(Duration::from_secs(15)) && self.running()
            && let Some(p) = self.launcher_pid().filter(|p| *p > 1)
        {
            unsafe { libc::kill(p, libc::SIGTERM) };
            self.stopped(Duration::from_secs(15));
        }
    }

    /// Between two cases: every group the VM holds back with the host, the guest there with a fresh server.
    pub fn settle(&mut self) -> Result<(), String> {
        self.give_back()?;
        self.shown_for_buttons = false;
        if !self.running() || self.answers(Duration::from_secs(5), None).is_none() {
            self.end_vm();
            return self.start_vm();
        }
        let old = self.answers(Duration::from_secs(3), None);
        let _ = guest::call(&self.addr(), "guest.reset", Value::Null, Duration::from_secs(3));
        match self.answers(Duration::from_secs(10), old) {
            Some(_) => Ok(()),
            None => {
                self.end_vm();
                self.start_vm()
            }
        }
    }

    /// Every group held by or assigned to the test VM: the host's.
    pub fn give_back(&self) -> Result<(), String> {
        let (holders, assoc) = (self.holders()?, self.assoc()?);
        for g in assoc.keys().chain(holders.keys()).collect::<std::collections::BTreeSet<_>>() {
            if holders.get(g) == Some(&self.vm.name) || assoc.get(g) == Some(&self.vm.name) {
                self.assign(g, "host")?;
            }
        }
        Ok(())
    }

    /// What of `status` says the test VM has something lent.
    fn lent_in(&self, status: &Value) -> bool {
        let cid = self.vm().cid.to_string();
        fn names(v: &Value, who: &[&str]) -> bool {
            match v {
                Value::String(s) => who.contains(&s.as_str()),
                Value::Array(a) => a.iter().any(|v| names(v, who)),
                // a map by VM (or cid): a key counts unless nothing is in it
                Value::Object(m) => m.iter().any(|(k, v)| names(v, who) || (who.contains(&k.as_str()) && !(v.is_null() || v.as_array().is_some_and(|a| a.is_empty())))),
                _ => false,
            }
        }
        ["lent", "holder", "owner"].iter().any(|k| names(&status[*k], &[&self.vm.name, &cid]))
    }

    /// Who drew what the panel's CRTC scans out now (debugfs: `allocated by = `).
    fn scanout(&self) -> Option<Vec<String>> {
        let mut out = vec![];
        let mut seen = false;
        for d in std::fs::read_dir(self.paths.at("/sys/kernel/debug/dri")).ok()?.flatten() {
            let s = read(d.path().join("state"));
            seen |= !s.is_empty();
            for plane in s.split("plane[").skip(1).filter(|p| !p.contains("crtc=(null)")) {
                let plane = plane.split("\ncrtc[").next().unwrap_or(plane);
                out.extend(plane.lines().filter_map(|l| l.trim().strip_prefix("allocated by = ").map(String::from)));
            }
        }
        seen.then_some(out)
    }
}

impl Ctx for Phone {
    fn handles(&self, class: &str) -> Vec<Value> {
        self.list().map(|l| l.handles).unwrap_or_default().into_iter().filter(|h| h.handle.class() == class)
            .filter_map(|h| serde_json::to_value(h).ok()).collect()
    }

    fn guest(&mut self, command: &str, args: Value) -> Result<Value, String> {
        // the case's own limit ends it before this does
        guest::call(&self.addr(), command, args, Duration::from_secs(120))
    }

    fn attach(&mut self, group: &str) -> Result<(), String> {
        let g = self.group(group)?;
        self.start_vm()?;
        self.lend(&g)
    }

    fn detach(&mut self, group: &str) -> Result<(), String> {
        self.assign(group, "host")?;
        if group != "display" && self.shown_for_buttons && self.group(group)?.lend == Lend::WhileShown {
            self.shown_for_buttons = false;
            self.assign("display", "host")?;
        }
        match self.holder(group)?.as_str() {
            "host" => Ok(()),
            h => Err(format!("assigned {group} to mothershipOS, {h} still has it")),
        }
    }

    fn vm(&self) -> TestVm {
        // the CID it got at its start (another may have had its wish)
        TestVm { cid: mship_core::vmnet::cid(&self.vm.name).unwrap_or(self.vm.cid), ..self.vm.clone() }
    }

    fn holder(&mut self, group: &str) -> Result<String, String> {
        self.holders()?.get(group).cloned().ok_or_else(|| format!("no hardware group {group} on this phone"))
    }

    fn state(&mut self, group: &str) -> Result<mship_core::handle::Report, String> {
        let s: BTreeMap<String, mship_core::handle::GroupState> = self.get(Op::HandoverStates)?;
        s.get(group).map(|g| g.report.clone()).ok_or_else(|| format!("{group} has no state: nobody has it"))
    }

    fn host_default(&mut self, group: &str) -> Result<String, String> {
        let l = self.list()?;
        let mut said = vec![];
        for h in l.handles.iter().map(|i| &i.handle).filter(|h| h.group.as_deref() == Some(group)) {
            let Some(c) = &h.control else { continue };
            let s = self.service_status(&c.socket)?;
            // a service with several groups names each one it has lent: only this one is back
            let others = l.handles.iter().any(|o| o.handle.group.as_deref() != Some(group) && o.handle.control.as_ref().is_some_and(|x| x.socket == c.socket)
                && o.handle.group.as_ref().is_some_and(|g| self.has(g)));
            if !others && self.lent_in(&s) {
                return Err(format!("mothershipd has it back, the service behind {} still has it lent to the test VM: {}", h.id, s));
            }
            said.push(format!("{} is free in its service", h.id));
        }
        if group == "display" {
            let on = self.op(Op::ScreenStatus)? == json!(true);
            // the home screen draws its first picture a moment after the display is its again
            let mut by = self.scanout();
            if on {
                wait(Duration::from_secs(2), || {
                    by = self.scanout();
                    (!by.as_ref().is_some_and(|b| b.iter().all(|b| b == OWNER))).then_some(())
                });
            }
            match by {
                Some(by) if by.iter().any(|b| b == PRESENTER) => return Err(format!("the panel still shows the VM's picture (drawn by {})", by.join(", "))),
                Some(by) if by.is_empty() && on => return Err("the screen is on and the panel shows nothing".into()),
                Some(by) if on && by.iter().all(|b| b == OWNER) => return Err("the screen is on and the panel shows mship-screen's picture, not the home screen's".into()),
                Some(by) if on => said.push(format!("the panel shows {}", by.join(", "))),
                _ => {}
            }
        }
        Ok(if said.is_empty() { "mothershipd has it back".into() } else { said.join(", ") })
    }

    fn service_status(&mut self, socket: &str) -> Result<Value, String> {
        let r = mship_core::ctl::request(self.paths.at(socket), "status", Duration::from_secs(5)).map_err(|e| e.to_string())?;
        serde_json::from_str(&r).map_err(|_| format!("status: {r}"))
    }

    fn ported(&self, id: &str) -> bool {
        use mship_core::handle::{Direction, Handle};
        Handle::new(id, "", "", "", Direction::Both, "").by_port(mship_core::device::conf()).present
    }

    fn unpublished(&mut self, class: &str) -> Outcome {
        let Some(u) = unit(class) else { return Outcome::NotHere { why: "no handle: mothershipd serves it to every VM itself".into() } };
        let show = Command::new("systemctl").args(["show", "-p", "LoadState,ActiveState,SubState,Result,ConditionResult", u]).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let is = |k: &str, v: &str| show.lines().any(|l| l == format!("{k}={v}"));
        if is("ActiveState", "failed") || is("ActiveState", "activating") {
            return Outcome::Fail {
                what: format!("{u} doesn't stay up ({}), so it publishes nothing", show.split_whitespace().collect::<Vec<_>>().join(" ")),
                look_at: format!("journalctl -u {u}"),
            };
        }
        Outcome::NotHere {
            why: if is("LoadState", "not-found") {
                format!("{u} isn't installed on this phone")
            } else if is("ActiveState", "active") {
                format!("{u} runs and finds no hardware")
            } else {
                format!("{u} doesn't run on this phone{}", if is("ConditionResult", "no") { " (its unit's condition: the port has no settings for it)" } else { "" })
            },
        }
    }

    fn restart_service(&mut self, service: &str) -> Result<(), String> {
        let file = self.paths.at(mship_core::handle::DIR).join(format!("{service}.json"));
        let pid = || serde_json::from_str::<Value>(&read(&file)).ok().and_then(|v| v["pid"].as_u64());
        let old = pid();
        let o = Command::new("systemctl").args(["restart", &format!("mship-{service}")]).output().map_err(|e| format!("systemctl: {e}"))?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
        }
        wait(Duration::from_secs(30), || pid().filter(|p| Some(*p) != old && Path::new(&format!("/proc/{p}")).exists()))
            .map(|_| ()).ok_or_else(|| "restarted, and published no handles within 30 s".into())
    }

    fn kill_vm(&mut self) -> Result<(), String> {
        let p = self.crosvm();
        if p.is_empty() {
            return Err("no crosvm runs the test VM".into());
        }
        for p in p {
            unsafe { libc::kill(p, libc::SIGKILL) };
        }
        self.shown_for_buttons = false;
        if !self.stopped(Duration::from_secs(20)) {
            return Err("20 s after its crosvm was killed mothershipd still has it running (mship-launch didn't end)".into());
        }
        self.nothing_left()
    }

    fn kill_launcher(&mut self) -> Result<(), String> {
        let p = self.launcher_pid().filter(|p| *p > 1).ok_or("no mship-launch runs the test VM")?;
        unsafe { libc::kill(p, libc::SIGKILL) };
        self.shown_for_buttons = false;
        if !self.stopped(Duration::from_secs(20)) {
            return Err("20 s after its mship-launch was killed the VM still runs".into());
        }
        self.nothing_left()
    }

    fn start_vm(&mut self) -> Result<(), String> {
        if self.running() && self.answers(Duration::from_secs(5), None).is_some() {
            return Ok(());
        }
        // one that is just stopping has to be gone first
        wait(Duration::from_secs(30), || self.vms().ok()?.iter().all(|v| v.vm != self.vm.name || v.busy.as_deref() != Some("stopping")).then_some(()));
        if !self.running() {
            self.op(Op::VmStart { vm: self.vm.name.clone() })?;
        }
        match self.answers(Duration::from_secs(60), None) {
            Some(_) => Ok(()),
            None => Err(format!("the test guest doesn't answer 60 s after vm.start\n{}", self.logs())),
        }
    }
}

/// A cgroup's processes, by name (one that has ended and waits for its parent doesn't count).
fn still_runs(procs: &str) -> Vec<String> {
    procs.lines().filter_map(|p| {
        let stat = read(&format!("/proc/{}/stat", p.trim()));
        let (name, rest) = stat.rsplit_once(')')?;
        (!rest.trim_start().starts_with('Z')).then(|| format!("{} ({p})", name.split_once('(').map_or(name, |x| x.1)))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_what_a_vm_left_behind() {
        let mut c = Command::new("sleep").arg("60").spawn().unwrap();
        let procs = format!("{}\n", c.id());
        assert!(wait(Duration::from_secs(2), || (still_runs(&procs) == [format!("sleep ({})", c.id())]).then_some(())).is_some());
        c.kill().unwrap();
        assert!(wait(Duration::from_secs(2), || still_runs(&procs).is_empty().then_some(())).is_some()); // not reaped yet
        c.wait().unwrap();
        assert!(still_runs(&procs).is_empty() && still_runs("").is_empty());
    }

    #[test]
    fn finds_a_crosvm_that_renamed_itself() {
        let root = std::env::temp_dir().join(format!("mship-ht-vmm-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::copy("/bin/bash", root.join("crosvm")).unwrap();
        let p = Phone::new(Paths(root.clone()));
        let sock = p.vm.dir.join("crosvm.sock");
        let mut c = Command::new(root.join("crosvm")).args(["-c", "printf handle-test > /proc/self/comm; read x", "run", "--socket"]).arg(&sock)
            .stdin(std::process::Stdio::piped()).spawn().unwrap();
        let comm = format!("/proc/{}/comm", c.id());
        let renamed = wait(Duration::from_secs(5), || (read(&comm).trim() == "handle-test").then_some(()));
        let found = p.crosvm();
        let _ = c.kill();
        let _ = c.wait();
        std::fs::remove_dir_all(root).unwrap();
        assert!(renamed.is_some());
        assert_eq!(found, [c.id() as i32]);
    }

    #[test]
    fn what_a_service_still_has_lent() {
        let p = Phone::new(Paths("/nowhere".into()));
        for (lent, s) in [
            (true, json!({"lent": "handle-test"})),
            (true, json!({"holder": "handle-test", "card": "vm77n2"})),
            (true, json!({"lent": {"speaker": "handle-test"}})),
            (true, json!({"lent": {"77": ["5g"]}})),
            (false, json!({"lent": {"77": []}})),
            (false, json!({"lent": null, "vms": {"handle-test": {"connected": true}}})),
            (false, json!({"owner": "ubuntu-desktop"})),
        ] {
            assert_eq!(p.lent_in(&s), lent, "{s}");
        }
    }

    #[test]
    fn who_draws_the_panel() {
        let root = std::env::temp_dir().join(format!("mship-ht-dri-{}", std::process::id()));
        let d = root.join("sys/kernel/debug/dri/1");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("state"), "plane[31]: plane-0\n\tcrtc=crtc-0\n\tfb=90\n\t\tallocated by = mship-presenter\nplane[37]: plane-1\n\tcrtc=(null)\n\tfb=0\ncrtc[60]: crtc-0\n\tenable=1\n").unwrap();
        assert_eq!(Phone::new(Paths(root.clone())).scanout(), Some(vec!["mship-presenter".to_string()]));
        std::fs::remove_dir_all(root).unwrap();
    }
}
