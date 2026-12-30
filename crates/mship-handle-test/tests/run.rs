//! Whole runs of the program against a mothershipd in memory (the real API over a real socket): what it changes on the
//! user's phone, and that it is all put back however the run ends. The cases themselves fail here (there is no hardware);
//! that is not what is tested.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mship_core::api::{GroupInfo, HandleInfo, HandleList, Op, Request};
use mship_core::handle::{Direction, Handle, Lend};
use serde_json::{Value, json};

const USERS: &str = "{\n  \"location\": \"pixelos\",\n  \"later\": \"ubuntu-desktop\"\n}";

#[derive(Default)]
struct State {
    root: PathBuf,
    holders: BTreeMap<String, String>,
    running: Vec<String>,
    server: u64,
    /// the ops that change something, in order
    log: Vec<String>,
    /// lending to the test VM is done, and never answered: the case hangs with the hardware lent
    lending_hangs: bool,
    /// lending to the test VM switches Bluetooth off / drops the user's Wi-Fi
    breaks: Option<&'static str>,
    bt_off: bool,
    wifi_gone: bool,
}

impl State {
    fn hardware(&self) -> PathBuf {
        self.root.join("var/lib/mothership/config/hardware.json")
    }
    fn assoc(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(self.hardware()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    fn op(&mut self, op: Op) -> Result<Value, String> {
        match &op {
            Op::HandlesList | Op::HandoverStatus | Op::HandoverAssoc | Op::VmList | Op::ScreenStatus | Op::WifiStatus | Op::BtStatus => {}
            o => self.log.push(serde_json::to_string(o).unwrap()),
        }
        Ok(match op {
            Op::HandlesList => serde_json::to_value(list()).unwrap(),
            Op::HandoverStatus => json!(self.holders),
            // as mothershipd: every group there is now, "host" unless assigned; not those of absent hardware ("later")
            Op::HandoverAssoc => json!({"location": self.assoc().get("location").cloned().unwrap_or("host".into())}),
            Op::HandoverAssign { item, owner } => {
                if owner == "handle-test" {
                    self.bt_off |= self.breaks == Some("bt");
                    self.wifi_gone |= self.breaks == Some("wifi");
                }
                if owner == "handle-test" && self.breaks == Some("mothershipd") {
                    // it goes away for a while, and its VMs with it
                    self.breaks = None;
                    self.running.clear();
                    let sock = self.root.join("run/mothership/mothershipd.sock");
                    let away = sock.with_extension("away");
                    std::fs::rename(&sock, &away).unwrap();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(4));
                        std::fs::rename(away, sock).unwrap();
                    });
                }
                let mut a = self.assoc();
                a.insert(item.clone(), owner.clone());
                std::fs::write(self.hardware(), serde_json::to_string_pretty(&a).unwrap()).unwrap();
                let dir = format!("/var/lib/mothership/vms/{owner}");
                self.holders.insert(item, if self.running.contains(&owner) { dir } else { "host".into() });
                json!(self.holders)
            }
            Op::VmList => json!({"vms": self.vms().into_iter().map(|v| json!({"vm": v, "name": v, "manifest": true, "running": self.running.contains(&v),
                "busy": null, "display_mode": null, "output": "", "workspace": 2, "memory_mb": null})).collect::<Vec<_>>()}),
            Op::VmStart { vm } => {
                assert!(self.root.join("var/lib/mothership/vms").join(&vm).join("vm.json").is_file());
                self.server += 1;
                self.running.push(vm);
                json!({})
            }
            Op::VmStop { vm } => {
                self.running.retain(|r| *r != vm);
                self.holders.values_mut().filter(|h| h.ends_with(&vm)).for_each(|h| *h = "host".into());
                json!({})
            }
            Op::ScreenStatus => json!(false),
            Op::WifiStatus => json!({"present": true, "radio": true, "state": if self.wifi_gone { "disconnected" } else { "connected" },
                "ssid": if self.wifi_gone { None } else { Some("home") }}),
            Op::BtStatus => json!({"present": true, "powered": if self.bt_off { "no" } else { "yes" }}),
            Op::BtPower { on } => {
                self.bt_off = !on;
                json!({})
            }
            Op::ScreenSet { .. } => json!({}),
            o => return Err(format!("{o:?}: not here")),
        })
    }
    fn vms(&self) -> Vec<String> {
        std::fs::read_dir(self.root.join("var/lib/mothership/vms")).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect()
    }
    fn guest(&mut self, q: &Value) -> Value {
        match q["cmd"].as_str().unwrap() {
            "guest.hello" => json!({"ok": true, "result": {"server": self.server}}),
            "guest.reset" => {
                self.server += 1;
                json!({"ok": true, "result": {}})
            }
            "guest.slots" => json!({"ok": true, "result": {"gnss": {"present": true, "detail": "/dev/hvc6"}}}),
            c => json!({"ok": false, "error": format!("{c}: not in this test")}),
        }
    }
}

fn list() -> HandleList {
    let h = Handle::new("gnss:0", "mship.gnss", "Location", "", Direction::In, "location");
    HandleList {
        handles: vec![HandleInfo { service: "gnss".into(), handle: h }],
        groups: vec![GroupInfo { name: "location".into(), label: "Location".into(), icon: String::new(), lend: Lend::WhileRunning, needs_guest: false, summary: String::new(),
            handles: vec!["gnss:0".into()], present: true }],
    }
}

struct Phone {
    root: PathBuf,
    s: Arc<Mutex<State>>,
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn serve(path: PathBuf, s: Arc<Mutex<State>>, f: fn(&mut State, &str) -> String) {
    let l = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let s = s.clone();
            std::thread::spawn(move || {
                let mut w = c.try_clone().unwrap();
                for line in BufReader::new(c).lines().map_while(Result::ok) {
                    let r = f(&mut s.lock().unwrap(), &line);
                    if r.is_empty() {
                        std::thread::sleep(Duration::from_secs(600));
                    }
                    let _ = w.write_all(r.as_bytes());
                }
            });
        }
    });
}

impl Phone {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("mship-ht-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["run/mothership", "var/lib/mothership/config", "var/lib/mothership/vms/pixelos", "bin", "pkg/pkg"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("vm");
        for f in ["vm.json", "mothership-package.json"] {
            std::fs::copy(here.join(f), root.join("pkg").join(f)).unwrap();
        }
        for f in ["Image", "initrd-crosvm-native.img", "cmdline.crosvm"] {
            std::fs::write(root.join("pkg/pkg").join(f), f).unwrap();
        }
        let s = Arc::new(Mutex::new(State { root: root.clone(), ..State::default() }));
        std::fs::write(s.lock().unwrap().hardware(), USERS).unwrap();
        // the only program the cases find: nothing of the PC's is touched
        std::fs::write(root.join("bin/systemctl"), "#!/bin/sh\nexit 0\n").unwrap();
        Command::new("chmod").args(["755", &root.join("bin/systemctl").to_string_lossy()]).status().unwrap();
        serve(root.join("run/mothership/mothershipd.sock"), s.clone(), |s, line| {
            let q: Request = serde_json::from_str(line).unwrap();
            let hang = s.lending_hangs && matches!(&q.op, Op::HandoverAssign { owner, .. } if owner == "handle-test");
            let r = match s.op(q.op) {
                Ok(_) if hang => return String::new(),
                Ok(v) => json!({"id": q.id, "ok": true, "result": v}),
                Err(e) => json!({"id": q.id, "ok": false, "error": e}),
            };
            format!("{r}\n")
        });
        serve(root.join("guest.sock"), s.clone(), |s, line| {
            let q: Value = serde_json::from_str(line).unwrap();
            format!("{}\n", s.guest(&q))
        });
        Phone { root, s }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mship-handle-test"));
        c.args(args).env("MSHIP_HANDLE_TEST_ROOT", &self.root).env("PATH", self.root.join("bin"));
        if !args.contains(&"--restore") {
            c.arg("--package").arg(self.root.join("pkg"));
        }
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn start(&self, args: &[&str]) -> Child {
        self.command(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    fn file(&self, p: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.root.join(p)).unwrap()).unwrap()
    }

    fn wait(&self, what: &str, f: impl Fn(&State) -> bool) {
        let t = Instant::now();
        while !f(&self.s.lock().unwrap()) {
            assert!(t.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn as_before(&self) {
        let s = self.s.lock().unwrap();
        assert_eq!(std::fs::read_to_string(s.hardware()).unwrap(), USERS);
        assert_eq!(s.vms(), ["pixelos"], "the test VM's directory is gone");
        assert!(s.running.is_empty() && s.holders.values().all(|h| h == "host"), "{:?} {:?}", s.running, s.holders);
        assert!(!self.root.join("var/lib/mothership/handle-tests.restore.json").exists());
        assert!(s.log.iter().rev().any(|o| o.contains("screen.set") && o.contains("false")), "the screen was off");
    }
}

fn hangs(p: &Phone) {
    p.s.lock().unwrap().lending_hangs = true;
}

#[test]
fn a_run_leaves_the_phone_as_it_was() {
    let p = Phone::new("whole");
    let o = p.run(&["gnss", "--level", "host", "--level", "data", "--json"]);
    p.as_before();
    let d: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {o:?}"));
    let slot = d["cases"].as_array().unwrap().iter().find(|c| c["case"].as_str().unwrap().starts_with("its slot")).unwrap();
    assert_eq!((slot["result"].as_str(), slot["text"].as_str()), (Some("pass"), Some("/dev/hvc6")));
    assert_eq!(o.status.code(), Some(1), "nothing flows here: {d:#}");
    let sum = p.file("var/lib/mothership/handle-tests.json");
    let class = |c: &str| sum["classes"].as_array().unwrap().iter().find(|x| x["class"] == c).unwrap()["result"].clone();
    assert_eq!((class("gnss"), class("wifi")), (json!("fail"), json!("unknown")));
    // the VM was there for the cases, with the user's VM's assignment taken only through the API
    assert!(p.s.lock().unwrap().log.iter().any(|o| o.contains("vm.start") && o.contains("handle-test")));
}

#[test]
fn not_while_a_vm_of_the_users_runs() {
    let p = Phone::new("refuse");
    p.s.lock().unwrap().running.push("pixelos".into());
    let o = p.run(&["gnss"]);
    assert!(p.s.lock().unwrap().log.is_empty(), "it changed something: {:?}", p.s.lock().unwrap().log);
    assert!(String::from_utf8_lossy(&o.stdout).contains("pixelos runs"), "{o:?}");
    assert_ne!(o.status.code(), Some(0));
    let sum = p.file("var/lib/mothership/handle-tests.json");
    assert!(sum["classes"].as_array().unwrap().iter().all(|c| c["result"] != "pass"));
}

#[test]
fn ctrl_c_puts_everything_back() {
    let p = Phone::new("int");
    hangs(&p);
    let mut c = p.start(&["gnss", "--level", "lifecycle"]);
    p.wait("the gnss case lends", |s| s.holders.get("location").is_some_and(|h| h.ends_with("handle-test")));
    unsafe { libc::kill(c.id() as i32, libc::SIGINT) };
    let code = c.wait().unwrap().code();
    p.as_before();
    let d = p.file("var/lib/mothership/handle-tests-detail.json");
    let of = |v: &str| d["cases"].as_array().unwrap().iter().filter(|c| c["result"] == v).count();
    let hung = d["cases"].as_array().unwrap().iter().find(|c| c["case"].as_str().unwrap().starts_with("location: attach")).unwrap();
    assert_eq!((hung["result"].as_str(), hung["text"].as_str()), (Some("not_run"), Some("the run was stopped")));
    // 1 when a case had failed before the stop (the class's own ones do, without hardware), else 3; never 0
    assert_eq!(code, Some(if of("fail") > 0 { 1 } else { 3 }), "{d:#}");
}

#[test]
fn killed_the_guard_puts_everything_back() {
    let p = Phone::new("kill");
    hangs(&p);
    let mut c = p.start(&["gnss", "--level", "lifecycle"]);
    p.wait("the gnss case lends", |s| s.holders.get("location").is_some_and(|h| h.ends_with("handle-test")));
    c.kill().unwrap();
    c.wait().unwrap();
    let state = p.root.join("var/lib/mothership/handle-tests.restore.json");
    p.wait("the guard is done", |_| !state.exists());
    p.as_before();
}

#[test]
fn after_the_phone_went_off_the_next_start_puts_everything_back() {
    let p = Phone::new("boot");
    // as such a run leaves it: written down, the VM's directory there, its group assigned, nothing running
    let state = json!({"hardware": USERS, "assoc": {"location": "pixelos"}, "screen": false, "services": []});
    std::fs::write(p.root.join("var/lib/mothership/handle-tests.restore.json"), state.to_string()).unwrap();
    let vm = p.root.join("var/lib/mothership/vms/handle-test");
    std::fs::create_dir_all(&vm).unwrap();
    std::fs::copy(p.root.join("pkg/mothership-package.json"), vm.join("mothership-package.json")).unwrap();
    std::fs::write(p.s.lock().unwrap().hardware(), r#"{"location": "handle-test", "later": "ubuntu-desktop"}"#).unwrap();
    assert_eq!(p.run(&["--restore"]).status.code(), Some(0));
    p.as_before();
}

#[test]
fn bluetooth_is_switched_back_on() {
    let p = Phone::new("bt");
    p.s.lock().unwrap().breaks = Some("bt");
    p.run(&["gnss", "--level", "lifecycle"]);
    assert!(p.s.lock().unwrap().log.iter().any(|o| o.contains("handle-test") && o.contains("assign")), "the case lent nothing");
    assert!(!p.s.lock().unwrap().bt_off);
    p.as_before();
}

#[test]
fn a_lost_wifi_connection_is_said() {
    let p = Phone::new("wifi");
    p.s.lock().unwrap().breaks = Some("wifi");
    let o = p.run(&["gnss", "--level", "lifecycle"]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("NOT EVERYTHING IS AS IT WAS") && text.contains("Wi-Fi was connected to home, is not connected"), "{text}");
    assert_ne!(o.status.code(), Some(0));
    // everything else is back, and the next run isn't held up
    assert_eq!(std::fs::read_to_string(p.s.lock().unwrap().hardware()).unwrap(), USERS);
    assert!(!p.root.join("var/lib/mothership/handle-tests.restore.json").exists());
}

#[test]
fn a_restarted_mothershipd_does_not_end_the_run() {
    let p = Phone::new("daemon");
    p.s.lock().unwrap().breaks = Some("mothershipd");
    let o = p.run(&["gnss", "--level", "lifecycle", "--json"]);
    let d: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {o:?}"));
    let cases = d["cases"].as_array().unwrap();
    assert!(cases.len() > 2 && cases.iter().all(|c| c["result"] != "not_run") && d["stopped"].as_str().unwrap_or_default().is_empty(), "{d:#}");
    assert!(p.s.lock().unwrap().log.iter().filter(|o| o.contains("vm.start")).count() >= 2, "the test VM was started again");
    p.as_before();
}
