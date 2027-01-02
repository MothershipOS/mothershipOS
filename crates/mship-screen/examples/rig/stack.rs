//! `rig stack <folder with the built programs>`: everything that runs on a phone for the screen, as it is there, mship-screen,
//! mothershipd, mship-home, mship-launch, mship-presenter and mship-inputd, with [`crate::vmm`] in place of crosvm.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use mship_core::api::Op;
use mship_core::client;
use mship_screen::UI;
use serde_json::{Value, json};

use crate::{Eye, Fake, PANEL, Systemd, lent, nodes, say, until};

const VM: &str = "rig-vm";
const SECOND_VM: &str = "rig-two";
const HOME_LOG: &str = "/tmp/rig/home.log";
const PROGRAMS: &str = "mship-screen mothershipd mship-system mship-home mship-launch mship-presenter mship-inputd";

fn sh(script: &str) {
    assert!(Command::new("/bin/sh").args(["-ec", script]).status().unwrap().success(), "{script}");
}

/// The places an image has, over the PC's read-only ones.
pub fn image(built: &Path) {
    let me = std::env::current_exe().unwrap();
    sh(&format!(
        "modprobe overlay; modprobe vgem
         for d in etc usr/share usr/local opt; do
             mkdir -p /tmp/over/$d/up /tmp/over/$d/work
             mount -t overlay overlay -o lowerdir=/$d,upperdir=/tmp/over/$d/up,workdir=/tmp/over/$d/work /$d
         done
         mount -t cgroup2 none /sys/fs/cgroup || true
         grep -q ^mship: /etc/passwd || echo mship:x:1000:1000::/tmp/home:/bin/sh >> /etc/passwd
         grep -q ^mship: /etc/group || echo mship:x:1000: >> /etc/group
         mkdir -p /etc/mothership /usr/share/mothership /usr/local/bin /usr/local/sbin /opt/mship-gpu/bin /opt/mship-gpu/lib /run/mothership
         printf 'MSHIP_PANEL={PANEL}\\nMSHIP_SOFTWARE_GL=1\\nLIBGL_ALWAYS_SOFTWARE=1\\n' > /usr/share/mothership/session.env
         # this machine's root doesn't come back from a sleep
         echo '{{\"screen_timeout\": 0, \"sleep\": false}}' > /etc/mothership/power.json
         for p in {PROGRAMS}; do cp {built}/$p /usr/local/sbin/; cp {built}/$p /usr/local/bin/; done
         cp {me} /opt/mship-gpu/bin/crosvm
         # vgem's render node lends its context and no memory for pictures: the VMs' presenter can use it, mship-home takes the lease
         echo rig-gpu:x:990:mship >> /etc/group
         sed -i -E 's/^(input:[^:]*:[^:]*:)(.*)$/\\1mship,\\2/; s/,$//' /etc/group
         chgrp 990 /dev/dri/renderD*; chmod 660 /dev/dri/renderD*; chmod 666 /dev/udmabuf /dev/input/event*; mkdir -p /tmp/home && chown 1000:1000 /tmp/home
         mkdir -p /var/lib/mothership/vms; ls -l /dev/dri",
        built = built.display(),
        me = me.display()
    ));
}

fn vm(name: &str) {
    let d = PathBuf::from("/var/lib/mothership/vms").join(name);
    std::fs::create_dir_all(&d).unwrap();
    let conf = json!({
        "schema": 1, "name": name, "min_mothership": "2026.1", "platform": {"id": "efi-virt-arm64", "version": "1.0"},
        "boot": {"kernel": "Image", "disk": "disk.img", "params": "root=/dev/vda"}, "resources": {"cpus": 1, "memory_mb": 256},
        "slots": {"display": {"contract": "mship.display", "version": "1.0"}, "touch": {"contract": "mship.touch", "version": "1.0"},
                  "keys": {"contract": "mship.keys", "version": "1.0"}, "gpu": {"contract": "mship.gpu", "version": "1.0"}},
        "env": {"MSHIP_VM_PRESENT": "zerocopy", "MSHIP_VM_SOUND": "0", "MSHIP_VM_VIDEO": "0", "MSHIP_VM_DISPLAY_STATS": "1"},
        "log": "launch.log"
    });
    std::fs::write(d.join("Image"), "").unwrap();
    std::fs::write(d.join("disk.img"), [0; 4096]).unwrap();
    std::fs::write(d.join("vm.json"), conf.to_string()).unwrap();
    std::fs::write(d.join("mothership-package.json"), json!({"id": name, "version": "1", "disks": {"disk.img": {}}}).to_string()).unwrap();
    sh(&format!("chown -R 1000:1000 {}", d.display()));
    mship_core::installed::adopt(Path::new(mship_core::installed::RECORDS), &d, "the rig").unwrap();
}

fn ask(op: Op) -> Value {
    client::call(op).unwrap_or_else(|e| panic!("mothershipd: {e}"))
}

/// (the one before may still be stopping)
fn start(vm: &str) {
    until("the VM may start", 40.0, || client::call(Op::VmStart { vm: vm.into() }).is_ok());
}

fn holder() -> String {
    let st = client::call(Op::HandoverStatus).unwrap_or_default();
    let h = st["holders"]["display"].as_str().or(st["display"].as_str()).unwrap_or("host");
    h.rsplit('/').next().unwrap().to_string()
}

fn frames(vm: &str) -> u64 {
    std::fs::read_to_string(format!("/var/lib/mothership/vms/{vm}/frames")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

/// A process by the end of its program's path; the VM's, where it is one.
fn pid(program: &str) -> i32 {
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok());
    let mut them = all.filter(|p| std::fs::read_link(format!("/proc/{p}/exe")).is_ok_and(|e| e.ends_with(program)));
    them.next().unwrap_or_else(|| panic!("{program} doesn't run"))
}

fn kill(program: &str) {
    assert_eq!(unsafe { libc::kill(pid(program), libc::SIGKILL) }, 0);
}

fn mothershipd(sd: &mut Systemd) {
    sd.start("mothershipd", Command::new("/usr/local/sbin/mothershipd").env("MSHIP_PANEL", PANEL));
    until("mothershipd answers", 20.0, || client::call(Op::Hello).is_ok());
}

fn home(sd: &mut Systemd) {
    let mut c = Command::new("/usr/local/bin/mship-home");
    // in the group "input", as on a phone: udev gives it the touchscreen, and may do so after us. Not in the render node's
    let groups = std::fs::read_to_string("/etc/group").unwrap();
    let input: libc::gid_t = groups.lines().find_map(|l| l.strip_prefix("input:")?.split(':').nth(1)?.parse().ok()).expect("a group input");
    let user = move || unsafe { libc::setgroups(1, &input) == 0 && libc::setgid(1000) == 0 && libc::setuid(1000) == 0 };
    unsafe { c.pre_exec(move || if user() { Ok(()) } else { Err(std::io::Error::last_os_error()) }) };
    c.stderr(std::fs::File::options().create(true).append(true).open(HOME_LOG).unwrap());
    c.env("XDG_RUNTIME_DIR", "/run/mship-session").env("MSHIP_PANEL", PANEL).env("HOME", "/tmp/home").arg("--panel");
    sd.start("ui", &mut c);
}

/// How many lines of the home screen's log have all of these in them.
fn logged(words: &[&str]) -> usize {
    std::fs::read_to_string(HOME_LOG).unwrap().lines().filter(|l| words.iter().all(|w| l.contains(w))).count()
}

/// A process that stands still except in [`Still::step`]; it runs on when this is dropped.
struct Still(i32);

impl Still {
    fn new(pid: u32) -> Still {
        let s = Still(pid as i32);
        s.signal(libc::SIGSTOP);
        s
    }

    fn signal(&self, what: i32) {
        assert_eq!(unsafe { libc::kill(self.0, what) }, 0);
    }

    /// It runs for a moment: too short for a commit and the event of its flip.
    fn step(&self) {
        self.signal(libc::SIGCONT);
        std::thread::sleep(Duration::from_millis(1));
        self.signal(libc::SIGSTOP);
    }

    /// The next flip event is taken from under its nose: the descriptor of its lease, as we get it, reads from the same queue.
    fn swallow_flip(&self) {
        let fds = std::fs::read_dir(format!("/proc/{}/fd", self.0)).unwrap().flatten();
        let cards = fds.filter(|f| std::fs::read_link(f.path()).is_ok_and(|p| p.starts_with("/dev/dri") && p.to_string_lossy().contains("/card")));
        // SAFETY: new descriptors that nobody else has
        let fd = |n: libc::c_long| if n < 0 { panic!("{}", std::io::Error::last_os_error()) } else { unsafe { OwnedFd::from_raw_fd(n as i32) } };
        let of = fd(unsafe { libc::syscall(libc::SYS_pidfd_open, self.0, 0) });
        let take = |n: i32| fd(unsafe { libc::syscall(libc::SYS_pidfd_getfd, of.as_raw_fd(), n, 0) });
        let cards: Vec<OwnedFd> = cards.map(|f| take(f.file_name().to_str().unwrap().parse().unwrap())).collect();
        assert!(!cards.is_empty(), "it has no lease");
        until("a flip to swallow", 60.0, || {
            self.step();
            // whatever it committed is through by then
            std::thread::sleep(Duration::from_millis(60));
            cards.iter().any(|c| {
                let mut p = libc::pollfd { fd: c.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let mut b = [0u8; 1024];
                // SAFETY: the buffer is as long as it is said to be
                unsafe { libc::poll(&mut p, 1, 0) == 1 && libc::read(p.fd, b.as_mut_ptr().cast(), b.len()) > 0 }
            })
        });
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

/// What the VM's programs wrote: for whoever reads a failed run.
struct Logs;

impl Drop for Logs {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for v in [VM, SECOND_VM] {
                sh(&format!("cd /var/lib/mothership/vms/{v} && tail -n 25 *.log display.state 2>/dev/null || true"));
            }
            sh(&format!("tail -n 40 {HOME_LOG} || true"));
        }
    }
}

pub fn run(built: &Path) {
    image(built);
    let _logs = Logs;
    vm(VM);
    vm(SECOND_VM);
    // the phone's buttons, there before anyone looks for them
    let power = Fake::new("rig power", &[116], false);
    let assist = Fake::new("rig assist", &[217], false);
    let touch = Fake::new("rig touch", &[], true);
    // (their nodes come after them, and on a busy computer not at once)
    let devices = |d: &str| std::fs::read_dir(d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("event")).count();
    until("their nodes", 20.0, || devices("/dev/input") >= 3 && devices("/dev/input") == devices("/sys/class/input"));
    sh("chmod 666 /dev/input/event*");
    let press = |f: &Fake, key: u16, ms: u64| {
        f.send(&[(1, key, 1)]);
        std::thread::sleep(Duration::from_millis(ms));
        f.send(&[(1, key, 0)]);
        // (two presses in a quarter of a second are one that bounced)
        std::thread::sleep(Duration::from_millis(400));
    };

    let mut sd = Systemd::new();
    let eye = Eye::on(0);
    sd.owner();
    until("black", 5.0, || eye.now().is_some());
    let black = eye.now().unwrap();
    mothershipd(&mut sd);
    home(&mut sd);
    until("the home screen", 120.0, || {
        let st = mship_screen::client::Client::connect().unwrap().state().unwrap();
        st.output(PANEL).is_some_and(|o| o.shown && o.lent.as_deref() == Some(UI)) && eye.now().is_some_and(|c| c != black)
    });
    say("the home screen is there, with the real mothershipd behind it");

    // a VM is started and shown
    ask(Op::HandoverAssign { item: "display".into(), owner: VM.into() });
    start(VM);
    until("the VM has the panel", 40.0, || lent(PANEL).as_deref() == Some(VM) && frames(VM) > 30);
    until("a picture", 5.0, || eye.now().is_some());
    let red = eye.now().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(red != black && eye.now().as_ref() == Some(&red), "the VM's colour, and nothing else");
    let (f, t) = (frames(VM), Instant::now());
    std::thread::sleep(Duration::from_secs(2));
    let rate = (frames(VM) - f) as f64 / t.elapsed().as_secs_f64();
    say(format!("a VM through mship-launch and mship-presenter, its own buffers on the display: {rate:.0} frames a second"));
    assert!((30.0..70.0).contains(&rate), "the guest is paced by the display");
    let home_there = |eye: &Eye| eye.now().is_some_and(|c| c != black && c != red);

    // the way home and back
    press(&assist, 217, 3300);
    until("the home key: home", 20.0, || home_there(&eye) && holder() == "host");
    press(&assist, 217, 3300);
    until("the home key: the VM", 20.0, || eye.now().as_ref() == Some(&red) && holder() == VM);
    say("the home key, both ways");

    // each of the programs is killed while the VM is shown
    let t = Instant::now();
    sd.kill("mothershipd");
    std::thread::sleep(Duration::from_secs(1));
    mothershipd(&mut sd);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(eye.since(t).0, [red.clone()], "nobody sees that mothershipd was gone");
    assert_eq!((holder(), lent(PANEL).as_deref()), (VM.into(), Some(VM)));
    say("mothershipd killed: the VM stays, and mothershipd knows who has the panel");
    let t = Instant::now();
    sd.kill("owner");
    sd.owner();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(eye.since(t).0, [red.clone()], "nobody sees that mship-screen was gone");
    assert_eq!((holder(), lent(PANEL).as_deref()), (VM.into(), Some(VM)));
    say("mship-screen killed: the VM stays");
    sd.kill("ui");
    home(&mut sd);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(eye.now().as_ref(), Some(&red), "a home screen that starts anew takes nothing");

    // off and on by the host's order; the VM's own power key belongs to the VM
    ask(Op::ScreenSet { on: false });
    until("dark", 5.0, || eye.now().is_none());
    let n = frames(VM);
    std::thread::sleep(Duration::from_secs(1));
    say(format!("off: the guest still draws {} frames a second", frames(VM) - n));
    ask(Op::ScreenSet { on: true });
    until("the VM after off and on", 10.0, || eye.now().as_ref() == Some(&red));

    kill("mship-presenter");
    until("home after a dead presenter", 30.0, || home_there(&eye));
    until("mothershipd knows it", 10.0, || holder() == "host");
    say("the presenter killed: home, and mothershipd knows it");
    // (the client in place of crosvm ends with its presenter)
    let _ = client::call(Op::VmStop { vm: VM.into() });
    until("it is stopped", 90.0, || !mship_core::vmm::launcher(Path::new("/var/lib/mothership/vms/rig-vm")).is_some());

    // another one; stopped while it is shown
    ask(Op::HandoverAssign { item: "display".into(), owner: SECOND_VM.into() });
    start(SECOND_VM);
    until("the second VM", 40.0, || eye.now().as_ref() == Some(&red) && frames(SECOND_VM) > 30);
    ask(Op::VmStop { vm: SECOND_VM.into() });
    until("home after the VM's end", 20.0, || home_there(&eye) && holder() == "host");
    start(SECOND_VM);
    until("the second VM", 40.0, || eye.now().as_ref() == Some(&red) && frames(SECOND_VM) > 30);
    kill("mship-launch");
    until("home after the launcher's end", 30.0, || home_there(&eye) && holder() == "host");
    say("the VM stopped, and its launcher killed: home");

    // the power key, the home screen's own
    press(&power, 116, 100);
    until("the power key: dark", 5.0, || eye.now().is_none());
    press(&power, 116, 100);
    until("the power key: home", 20.0, || home_there(&eye));
    // mothershipd away: the key still works
    sd.kill("mothershipd");
    std::thread::sleep(Duration::from_secs(9));
    press(&power, 116, 100);
    until("the power key without mothershipd: dark", 5.0, || eye.now().is_none());
    press(&power, 116, 100);
    until("the power key without mothershipd: home", 20.0, || home_there(&eye));
    press(&power, 116, 100);
    until("dark", 5.0, || eye.now().is_none());
    mothershipd(&mut sd);
    std::thread::sleep(Duration::from_secs(3));
    assert!(eye.now().is_none() && client::call(Op::ScreenStatus).unwrap() == json!(false), "what it finds dark stays dark, and it says so");
    press(&power, 116, 100);
    until("the power key: home", 20.0, || home_there(&eye));
    say("the power key, with and without mothershipd");

    // it dies while a VM has the panel: the home key works, and the home screen isn't frozen
    start(SECOND_VM);
    until("the VM again", 40.0, || eye.now().as_ref() == Some(&red) && frames(SECOND_VM) > 30);
    sd.kill("mothershipd");
    std::thread::sleep(Duration::from_secs(9));
    press(&assist, 217, 3300);
    until("the home key without mothershipd", 20.0, || home_there(&eye));
    let ui = sd.running["ui"].id();
    until("the home screen reads the touchscreen", 5.0, || nodes(ui) > 0);
    std::thread::sleep(Duration::from_secs(2));
    let before = eye.now();
    touch.tap(140, 627);
    until("what is touched opens", 20.0, || home_there(&eye) && eye.now() != before);
    // and it goes dark by its timeout
    std::fs::write("/etc/mothership/power.json", json!({"screen_timeout": 6, "sleep": false}).to_string()).unwrap();
    touch.tap(500, 200);
    until("the timeout without mothershipd", 20.0, || eye.now().is_none());
    std::fs::write("/etc/mothership/power.json", json!({"screen_timeout": 0, "sleep": false}).to_string()).unwrap();
    mothershipd(&mut sd);
    std::thread::sleep(Duration::from_secs(3));
    assert!(eye.now().is_none() && client::call(Op::ScreenStatus).unwrap() == json!(false), "dark stays dark");
    press(&power, 116, 100);
    until("the power key: home", 20.0, || home_there(&eye) && holder() == "host");
    ask(Op::VmStop { vm: SECOND_VM.into() });
    say("mothershipd dead while a VM has the panel: home, touch and timeout work");

    // the timeout: a touch counts, then nobody touches it
    std::fs::write("/etc/mothership/power.json", json!({"screen_timeout": 6, "sleep": false}).to_string()).unwrap();
    let ui = sd.running["ui"].id();
    until("the home screen reads the touchscreen", 5.0, || nodes(ui) > 0);
    touch.tap(500, 200);
    let t = Instant::now();
    until("dark by itself", 12.0, || eye.now().is_none());
    let after = t.elapsed().as_secs_f64();
    say(format!("dark {after:.1} s after the last touch (set: 6)"));
    assert!(after > 5.9);
    assert_eq!(client::call(Op::ScreenStatus).unwrap(), json!(false));
    assert_eq!(lent(PANEL).as_deref(), Some(UI));

    // a flip whose event never comes: the picture after the panel is lit, then one in the middle of a movement
    std::fs::write("/etc/mothership/power.json", json!({"screen_timeout": 0, "sleep": false}).to_string()).unwrap();
    sd.kill("ui");
    home(&mut sd);
    press(&power, 116, 100);
    until("home, started anew", 120.0, || home_there(&eye) && lent(PANEL).as_deref() == Some(UI));
    let ui = sd.running["ui"].id();
    until("the home screen reads the touchscreen", 5.0, || nodes(ui) > 0);
    std::thread::sleep(Duration::from_secs(2));
    let lost = ["no flip for"];
    assert_eq!(logged(&lost), 0, "no flip was lost in all that was before");
    ask(Op::ScreenSet { on: false });
    until("dark", 5.0, || eye.now().is_none());
    let still = Still::new(ui);
    ask(Op::ScreenSet { on: true });
    still.swallow_flip();
    drop(still);
    until("the log says that the first flip didn't come", 5.0, || logged(&["no flip for", "the first picture since then"]) == 1);
    until("home after it", 5.0, || home_there(&eye) && nodes(ui) > 0);
    std::thread::sleep(Duration::from_secs(1));
    let before = eye.now();
    touch.tap(140, 627);
    until("the movement begins", 20.0, || home_there(&eye) && eye.now() != before);
    let still = Still::new(ui);
    still.swallow_flip();
    let stuck = eye.now();
    drop(still);
    until("the movement goes on", 5.0, || home_there(&eye) && eye.now() != stuck);
    until("the log says that a flip didn't come", 5.0, || logged(&lost) == 2);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(logged(&lost), 2, "and no other one");
    say("a flip's event swallowed, right after the panel is lit and in a movement: the home screen goes on");
}
