//! mship-screen on a real display controller (vkms, in the machine of `cargo xtask screen-vm`): each of its programs is killed
//! in turn, and what the display scans out (its CRCs) has to be right all the time.
//!
//!     cargo build -p mship-screen --bins --example rig
//!     cargo xtask screen-vm -- target/debug/examples/rig [<the real mship-home> [<words for it>]]
//!     cargo xtask screen-vm --timeout 500 -- target/debug/examples/rig stack target/debug     (all of them together: stack.rs)
//!
//! It is systemd (keeps the card's descriptor, starts a program again), mothershipd (whose turn it is) and, as
//! `rig borrow <name> <colour> [mute]`, a home screen or a VM's presenter that shows one colour.

mod stack;
mod vmm;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mship_screen::client::{Borrower, Client, Event};
use mship_screen::kms::{Commit, Kms};

const PANEL: &str = "Virtual-1";
const SECOND: &str = "Virtual-2";
const DIR: &str = "/tmp/rig";

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.get(1).is_some_and(|x| x == "borrow") {
        return borrow(&a[2], u32::from_str_radix(&a[3], 16).unwrap(), a.get(4).is_some());
    }
    // (on a phone: a test picture on its panel, docs/screen.md)
    if a.get(1).is_some_and(|x| x == "front") {
        front(&a[2], a.get(3).map(String::as_str));
        return println!("{:#?}", Client::connect().unwrap().state().unwrap());
    }
    if a[0].ends_with("/crosvm") {
        return vmm::main(&a[1..]);
    }
    assert!(Path::new("/sys/kernel/debug/dri/0/crtc-0/crc").exists() && std::env::var_os("MSHIP_EXTERNAL_STATUS").is_some(), "only in cargo xtask screen-vm");
    std::fs::create_dir_all(DIR).unwrap();
    // SAFETY: no thread yet
    unsafe { std::env::set_var("MSHIP_PANEL", PANEL) };
    // (only the places an image has: for a script)
    if a.get(1).is_some_and(|x| x == "image") {
        return stack::image(&PathBuf::from(&a[2]).canonicalize().unwrap());
    }
    if a.get(1).is_some_and(|x| x == "stack") {
        // (llvmpipe compiles its shaders for the CPU)
        unsafe { std::env::set_var("MSHIP_SCREEN_SLOW", "12") };
        stack::run(&PathBuf::from(&a[2]).canonicalize().unwrap());
        return println!("rig: everything held");
    }
    unsafe {
        std::env::set_var("MSHIP_SCREEN_SOCKET", format!("{DIR}/screen.sock"));
        std::env::set_var("MSHIP_SCREEN_STATE", format!("{DIR}/screen.json"));
    }
    run(a.get(1).map(|h| (PathBuf::from(h), a[2..].to_vec())));
    println!("rig: everything held");
}

// ------------------------------------------------------------------ a borrower of one colour
fn borrow(who: &str, colour: u32, mute: bool) {
    let mut s = Borrower::new(who);
    let output = std::env::var("RIG_OUTPUT").unwrap_or(PANEL.into());
    s.want(Some(output));
    let mut kms: Option<Kms> = None;
    let (mut lit, mut draw) = (true, false);
    loop {
        for e in s.events() {
            match e {
                Event::Lease { fd, on } => (kms, lit, draw) = (Some(Kms::open(fd, None).unwrap()), on, true),
                Event::Gone => drop(kms.take().map(Kms::forget)),
                Event::Power(on) => (lit, draw) = (on, true),
                Event::Kept { .. } => {}
                Event::Shot => s.picture(Err("one colour".into())),
            }
        }
        if let Some(k) = kms.as_mut().filter(|k| lit && draw && !k.flip_pending && !mute) {
            let (w, h) = k.size();
            let px: Vec<u8> = colour.to_ne_bytes().repeat((w * h) as usize);
            let fb = k.copy(&px, w, h, w as usize * 4).unwrap();
            match k.commit(fb, w, h) {
                Commit::Ok => draw = false,
                Commit::Failed(e) => println!("{who}: {e}"),
                Commit::Drop => s.anew(),
            }
        }
        let mut fds: Vec<i32> = s.fd().map(|f| f.as_raw_fd()).into_iter().collect();
        fds.extend(kms.as_ref().map(|k| k.card.0.as_raw_fd()));
        let wait = if draw && kms.is_some() && !mute { Duration::from_millis(20) } else { Duration::from_secs(60) };
        mship_core::uevent::poll(&fds, Some(s.due().map_or(wait, |t| t.saturating_duration_since(Instant::now())).min(wait)));
        if let Some(k) = &mut kms
            && k.flip_pending
            && k.flips() > 0
        {
            k.flip_pending = false;
            s.shown();
        }
    }
}

// ------------------------------------------------------------------ what is scanned out
/// (when, the picture's checksum) of every refresh.
#[derive(Clone)]
struct Eye(Arc<Mutex<Vec<(Instant, String)>>>);

impl Eye {
    fn on(crtc: usize) -> Eye {
        let dir = format!("/sys/kernel/debug/dri/0/crtc-{crtc}/crc");
        let seen: Arc<Mutex<Vec<(Instant, String)>>> = Arc::default();
        let (s, d) = (seen.clone(), dir.clone());
        std::thread::spawn(move || loop {
            // it can only be opened while the CRTC is lit, and ends with it
            let _ = std::fs::write(format!("{d}/control"), "auto");
            if let Ok(f) = std::fs::File::open(format!("{d}/data")) {
                for l in BufReader::new(f).lines() {
                    let Ok(l) = l else { break };
                    // "<frame> <crc>": one without a frame number counts too
                    s.lock().unwrap().push((Instant::now(), l.split_whitespace().last().unwrap_or_default().into()));
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        });
        Eye(seen)
    }

    /// The picture now; None: dark. (A busy computer leaves out refreshes for longer than a blink.)
    fn now(&self) -> Option<String> {
        self.0.lock().unwrap().last().filter(|(t, _)| t.elapsed() < Duration::from_millis(600)).map(|(_, c)| c.clone())
    }

    /// Since then: the different pictures in their order, and the longest time without any (ms).
    fn since(&self, t: Instant) -> (Vec<String>, u128) {
        let all = self.0.lock().unwrap();
        let (mut out, mut last, mut gap): (Vec<String>, _, _) = (vec![], t, 0);
        for (at, c) in all.iter().filter(|(at, _)| *at >= t) {
            gap = gap.max(at.duration_since(last).as_millis());
            last = *at;
            if out.last() != Some(c) {
                out.push(c.clone());
            }
        }
        (out, gap.max(last.elapsed().as_millis()))
    }
}

// ------------------------------------------------------------------ systemd
struct Systemd {
    socket: UnixDatagram,
    card: Option<OwnedFd>,
    running: BTreeMap<String, Child>,
    me: PathBuf,
}

impl Systemd {
    fn new() -> Systemd {
        let path = format!("{DIR}/notify");
        let socket = UnixDatagram::bind(&path).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        // the fake home screen has to be called like the real one
        std::fs::copy(std::env::current_exe().unwrap(), format!("{DIR}/mship-home")).unwrap();
        Systemd { socket, card: None, running: BTreeMap::new(), me: std::env::current_exe().unwrap() }
    }

    fn start(&mut self, name: &str, c: &mut Command) {
        let c = unsafe {
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            })
        };
        assert!(self.running.insert(name.into(), c.spawn().unwrap()).is_none(), "{name} runs");
    }

    /// The owner, until it says READY; the card it gives to keep comes back with the next start.
    fn owner(&mut self) {
        let exe = self.me.parent().unwrap().parent().unwrap().join("mship-screen");
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "LISTEN_PID=$$ exec \"$0\""]).arg(exe).env("NOTIFY_SOCKET", format!("{DIR}/notify")).env("FDSTORE", "4");
        if let Some(fd) = &self.card {
            let fd = fd.as_raw_fd();
            c.env("LISTEN_FDS", "1").env("LISTEN_FDNAMES", "card");
            unsafe { c.pre_exec(move || if libc::dup2(fd, 3) == 3 { Ok(()) } else { Err(std::io::Error::last_os_error()) }) };
        }
        self.start("owner", &mut c);
        while !self.hear() {}
    }

    /// One notification: was it READY?
    fn hear(&mut self) -> bool {
        let mut text = [0u8; 256];
        let mut space = [0u64; 8];
        let mut io = libc::iovec { iov_base: text.as_mut_ptr().cast(), iov_len: text.len() };
        // SAFETY: the buffers outlive the call
        let (n, fd) = unsafe {
            let mut m: libc::msghdr = std::mem::zeroed();
            (m.msg_iov, m.msg_iovlen, m.msg_control, m.msg_controllen) = (&mut io, 1, space.as_mut_ptr().cast(), size_of_val(&space));
            let n = libc::recvmsg(self.socket.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC);
            let c = libc::CMSG_FIRSTHDR(&m);
            let fd = (!c.is_null() && (*c).cmsg_type == libc::SCM_RIGHTS).then(|| OwnedFd::from_raw_fd(libc::CMSG_DATA(c).cast::<i32>().read_unaligned()));
            (n, fd)
        };
        assert!(n > 0, "mship-screen doesn't start");
        let text = String::from_utf8_lossy(&text[..n as usize]).into_owned();
        if text.contains("FDSTORE=1") {
            self.card = fd;
        }
        text.contains("READY=1")
    }

    fn colour(&mut self, name: &str, who: &str, colour: &str, more: &[&str]) {
        let exe = if who == mship_screen::UI { PathBuf::from(DIR).join("mship-home") } else { self.me.clone() };
        let output = if more.contains(&"second") { SECOND } else { PANEL };
        self.start(name, Command::new(exe).args(["borrow", who, colour]).args(more.iter().filter(|m| **m == "mute")).env("RIG_OUTPUT", output));
    }

    fn kill(&mut self, name: &str) {
        let mut c = self.running.remove(name).unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
    }
}

// ------------------------------------------------------------------ fingers and keys
/// An input device of the kernel's uinput; gone when dropped.
struct Fake(std::fs::File);

impl Fake {
    fn new(name: &str, keys: &[u16], touch: bool) -> Fake {
        let f = std::fs::File::options().write(true).open("/dev/uinput").expect("uinput");
        // UI_SET_EVBIT, _KEYBIT, _ABSBIT, _PROPBIT
        let set = |what: libc::c_ulong, v: u16| assert!(unsafe { libc::ioctl(f.as_raw_fd(), what as _, v as libc::c_int) } == 0);
        // struct uinput_user_dev: name, id, ff, then absmax, absmin, absfuzz, absflat of 64 each
        let mut dev = vec![0u8; 80 + 8 + 4 + 4 * 64 * 4];
        dev[..name.len()].copy_from_slice(name.as_bytes());
        set(0x40045564, 1);
        keys.iter().for_each(|k| set(0x40045565, *k));
        if touch {
            set(0x40045564, 3);
            set(0x4004556e, 1);
            for (axis, max) in [(0x2f, 9), (0x35, 1023), (0x36, 767), (0x39, 65535)] {
                set(0x40045567, axis);
                dev[92 + axis as usize * 4..][..4].copy_from_slice(&i32::to_ne_bytes(max));
            }
        }
        (&f).write_all(&dev).unwrap();
        assert!(unsafe { libc::ioctl(f.as_raw_fd(), 0x5501) } == 0, "no input device");
        Fake(f)
    }

    fn send(&self, events: &[(u16, u16, i32)]) {
        for (kind, code, v) in events.iter().chain(&[(0, 0, 0)]) {
            let mut e = [0u8; 24];
            e[16..18].copy_from_slice(&kind.to_ne_bytes());
            e[18..20].copy_from_slice(&code.to_ne_bytes());
            e[20..].copy_from_slice(&v.to_ne_bytes());
            (&self.0).write_all(&e).unwrap();
        }
    }

    fn tap(&self, x: i32, y: i32) {
        self.send(&[(3, 0x2f, 0), (3, 0x39, 7), (3, 0x35, x), (3, 0x36, y)]);
        std::thread::sleep(Duration::from_millis(80));
        self.send(&[(3, 0x39, -1)]);
    }

    fn press(&self, key: u16) {
        self.send(&[(1, key, 1)]);
        self.send(&[(1, key, 0)]);
    }
}

/// How many input devices a process has open.
fn nodes(pid: u32) -> usize {
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).unwrap().flatten();
    fds.filter(|f| std::fs::read_link(f.path()).is_ok_and(|p| p.starts_with("/dev/input"))).count()
}

// ------------------------------------------------------------------ the scenes
fn until(what: &str, s: f64, mut f: impl FnMut() -> bool) -> Duration {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed().as_secs_f64() < s, "not in {s} s: {what}\n{:?}", Client::connect().ok().and_then(|mut c| c.state().ok()));
        std::thread::sleep(Duration::from_millis(5));
    }
    t.elapsed()
}

fn say(text: impl AsRef<str>) {
    println!("rig: {}", text.as_ref());
    let _ = std::io::stdout().flush();
}

fn lent(output: &str) -> Option<String> {
    Client::connect().ok()?.state().ok()?.output(output)?.lent.clone()
}

fn front(output: &str, who: Option<&str>) {
    Client::connect().unwrap().front(output, who).unwrap();
}

fn run(home: Option<(PathBuf, Vec<String>)>) {
    let mut sd = Systemd::new();
    let eye = Eye::on(0);
    let ui = mship_screen::UI;

    sd.owner();
    until("black from the owner", 5.0, || eye.now().is_some());
    let black = eye.now().unwrap();
    say(format!("the owner lights the panel: {black}"));

    sd.colour("ui", ui, "2040ff", &[]);
    until("the home screen", 5.0, || eye.now().is_some_and(|c| c != black));
    let blue = eye.now().unwrap();
    sd.colour("a", "a", "ff4020", &[]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(eye.now().as_ref(), Some(&blue), "a VM that only asks gets nothing");

    // there and back, without the display going dark (a busy PC makes gaps of its own)
    let t = Instant::now();
    front(PANEL, Some("a"));
    until("the VM", 5.0, || eye.now().is_some_and(|c| c != black && c != blue));
    let red = eye.now().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let (pictures, gap) = eye.since(t);
    say(format!("to the VM: {} pictures, none for {gap} ms at most", pictures.len()));
    assert!(pictures.iter().all(|c| [&black, &blue, &red].contains(&c)) && gap < 500, "{pictures:?} {gap}");
    let t = Instant::now();
    front(PANEL, None);
    until("home", 5.0, || eye.now().as_ref() == Some(&blue));
    let (_, gap) = eye.since(t);
    say(format!("and back: none for {gap} ms at most"));
    assert!(gap < 500);

    // the VM's presenter is killed: black at once, home 5 s later
    front(PANEL, Some("a"));
    until("the VM", 5.0, || eye.now().as_ref() == Some(&red));
    let t = Instant::now();
    sd.kill("a");
    until("home after a dead presenter", 8.0, || eye.now().as_ref() == Some(&blue));
    say(format!("a killed presenter: home after {:.1} s, no picture for {} ms at most", t.elapsed().as_secs_f64(), eye.since(t).1));

    // the owner is killed while the VM is shown: nobody sees it
    sd.colour("a", "a", "ff4020", &[]);
    front(PANEL, Some("a"));
    until("the VM", 5.0, || eye.now().as_ref() == Some(&red));
    let t = Instant::now();
    sd.kill("owner");
    std::thread::sleep(Duration::from_millis(500));
    sd.owner();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(eye.since(t).0, [red.clone()], "the picture stays while the owner is away");
    assert_eq!(lent(PANEL).as_deref(), Some("a"));
    say(format!("a killed owner: the VM's picture stays, no refresh without it for {} ms at most", eye.since(t).1));
    front(PANEL, None);
    until("home after the owner's restart", 5.0, || eye.now().as_ref() == Some(&blue));

    // both at once; the home screen too
    front(PANEL, Some("a"));
    until("the VM", 5.0, || eye.now().as_ref() == Some(&red));
    sd.kill("owner");
    sd.kill("a");
    sd.owner();
    until("home after both", 8.0, || eye.now().as_ref() == Some(&blue));
    sd.kill("owner");
    sd.kill("ui");
    sd.owner();
    until("black", 3.0, || eye.now().as_ref() == Some(&black));
    sd.colour("ui", ui, "2040ff", &[]);
    until("home after all three", 5.0, || eye.now().as_ref() == Some(&blue));
    say("owner and presenter, owner and home screen killed together: home again");

    // the home screen, with the panel lit and dark
    sd.kill("ui");
    until("black", 3.0, || eye.now().as_ref() == Some(&black));
    sd.colour("ui", ui, "2040ff", &[]);
    until("home", 5.0, || eye.now().as_ref() == Some(&blue));
    Client::connect().unwrap().power(PANEL, false).unwrap();
    until("dark", 3.0, || eye.now().is_none());
    sd.kill("ui");
    sd.colour("ui", ui, "2040ff", &[]);
    sd.kill("owner");
    sd.owner();
    std::thread::sleep(Duration::from_secs(1));
    assert!(eye.now().is_none(), "off stays off, whoever is started again");
    Client::connect().unwrap().power(PANEL, true).unwrap();
    until("home after on", 5.0, || eye.now().as_ref() == Some(&blue));
    say("off and on, with both started again in between");

    // suspended: with the panel dark, and with a VM's picture on it
    Client::connect().unwrap().power(PANEL, false).unwrap();
    until("dark", 3.0, || eye.now().is_none());
    if sleep() {
        std::thread::sleep(Duration::from_millis(500));
        assert!(eye.now().is_none(), "waking lights nothing");
        Client::connect().unwrap().power(PANEL, true).unwrap();
        until("home after a sleep", 5.0, || eye.now().as_ref() == Some(&blue));
        sd.colour("a", "a", "ff4020", &[]);
        front(PANEL, Some("a"));
        until("the VM", 5.0, || eye.now().as_ref() == Some(&red));
        assert!(sleep());
        until("the VM's picture after a sleep", 5.0, || eye.now().as_ref() == Some(&red));
        assert_eq!(lent(PANEL).as_deref(), Some("a"));
        sd.kill("a");
        front(PANEL, None);
        until("home", 5.0, || eye.now().as_ref() == Some(&blue));
        say("every program frozen as for a sleep and thawed, dark and with a VM's lease (no device slept)");
    } else {
        say("NOT TRIED: suspend, this kernel can't");
        Client::connect().unwrap().power(PANEL, true).unwrap();
    }

    // the second display, at the same time
    let plug = |on: bool| std::fs::write(std::env::var_os("MSHIP_EXTERNAL_STATUS").unwrap(), if on { "1" } else { "2" }).unwrap();
    let eye2 = Eye::on(1);
    plug(true);
    sd.colour("x", "x", "20c040", &["second"]);
    until("the second display is known", 5.0, || Client::connect().unwrap().front(SECOND, Some("x")).is_ok());
    until("the VM on the second display", 5.0, || eye2.now().is_some_and(|c| c != black));
    let green = eye2.now().unwrap();
    assert_eq!(eye.now().as_ref(), Some(&blue));
    plug(false);
    until("nothing lent without a monitor", 5.0, || lent(SECOND).is_none());
    plug(true);
    until("the VM again on the second display", 5.0, || eye2.now().as_ref() == Some(&green));
    front(PANEL, Some("a"));
    sd.colour("a", "a", "ff4020", &[]);
    until("two VMs on two displays", 5.0, || eye.now().as_ref() == Some(&red) && eye2.now().as_ref() == Some(&green));
    // an owner that starts anew while it is lent knows it, and can switch it off
    sd.kill("owner");
    sd.owner();
    until("the owner is back", 5.0, || Client::connect().is_ok_and(|mut c| c.state().is_ok_and(|s| s.output(SECOND).is_some_and(|o| o.on))));
    front(SECOND, None);
    until("the second display is dark", 5.0, || eye2.now().is_none() && eye.now().as_ref() == Some(&red));
    front(SECOND, Some("x"));
    until("the VM once more on the second display", 5.0, || eye2.now().as_ref() == Some(&green));
    sd.kill("x");
    sd.kill("owner");
    sd.owner();
    until("one's end isn't the other's", 5.0, || eye.now().as_ref() == Some(&red) && eye2.now().as_ref() != Some(&green));
    front(SECOND, None);
    front(PANEL, None);
    until("home", 5.0, || eye.now().as_ref() == Some(&blue) && eye2.now().is_none());
    plug(false);
    say("a second display: plugged, pulled, lent at the same time");

    // one that hangs is ended; at the third time there is the note
    sd.kill("ui");
    let t = Instant::now();
    for n in 1..=3 {
        sd.colour("ui", ui, "2040ff", &["mute"]);
        until("the mute one is ended", 15.0, || sd.running.get_mut("ui").unwrap().try_wait().unwrap().is_some());
        sd.running.remove("ui");
        say(format!("a home screen that shows nothing is ended ({n}, after {:.0} s)", t.elapsed().as_secs_f64()));
    }
    until("the note", 3.0, || eye.now().is_some_and(|c| ![&black, &blue, &red].contains(&&c)));
    sd.colour("ui", ui, "2040ff", &[]);
    std::thread::sleep(Duration::from_secs(1));
    assert_ne!(eye.now().as_ref(), Some(&blue), "the note stays until somebody is there");
    Client::connect().unwrap().power(PANEL, false).unwrap();
    Client::connect().unwrap().power(PANEL, true).unwrap();
    until("home after the note", 5.0, || eye.now().as_ref() == Some(&blue));
    say("the note, and home after the power key");
    sd.kill("ui");

    if let Some((exe, words)) = home {
        real(&mut sd, &eye, &exe, &words, &red);
    }
}

/// A touchscreen and a keyboard that come while the home screen runs; it has them only while it is seen.
fn hands(sd: &Systemd, eye: &Eye, red: &str) {
    let pid = sd.running["ui"].id();
    let inside = || Client::connect().unwrap().state().unwrap().inside;
    let touch = Fake::new("rig touch", &[], true);
    let board = Fake::new("rig keyboard", &[1, 28, 30, 57], false);
    until("both are found", 5.0, || nodes(pid) >= 2);
    touch.tap(140, 627);
    until("a tap opens the settings", 20.0, inside);
    board.press(1);
    until("Escape closes them", 20.0, || !inside());
    front(PANEL, Some("a"));
    until("the VM", 5.0, || eye.now().as_deref() == Some(red));
    until("with a VM shown nothing is read", 5.0, || nodes(pid) == 0);
    touch.tap(140, 627);
    std::thread::sleep(Duration::from_millis(500));
    front(PANEL, None);
    until("they are open again", 20.0, || nodes(pid) >= 2);
    std::thread::sleep(Duration::from_secs(1));
    assert!(!inside(), "a finger on the VM isn't the home screen's");
    Client::connect().unwrap().power(PANEL, false).unwrap();
    until("dark, nothing is read", 5.0, || nodes(pid) == 0);
    Client::connect().unwrap().power(PANEL, true).unwrap();
    until("lit, they are open", 20.0, || nodes(pid) >= 2);
    say("touch and keyboard: found while it runs, read only while it is seen");
}

/// As far towards sleep as this machine can go: every program is frozen for 5 s (pm_test). Its devices stay awake: the root
/// file system is one that doesn't come back. What the display's driver does is a phone's to show. False: this kernel can't.
fn sleep() -> bool {
    std::fs::write("/sys/power/pm_test", "freezer").is_ok() && std::fs::write("/sys/power/state", "freeze").map_err(|e| say(format!("suspend: {e}"))).is_ok()
}

/// The same with the real home screen.
fn real(sd: &mut Systemd, eye: &Eye, exe: &Path, words: &[String], red: &str) {
    let still = |black: &str| {
        let c = eye.now()?;
        (c != black && c != red).then_some(c)
    };
    until("black", 3.0, || eye.now().is_some());
    let black = eye.now().unwrap();
    // llvmpipe compiles its shaders for the CPU
    sd.kill("owner");
    // SAFETY: the other threads only read files
    unsafe { std::env::set_var("MSHIP_SCREEN_SLOW", "12") };
    sd.owner();
    let t = Instant::now();
    sd.start("ui", Command::new(exe).args(words));
    until("the real home screen", 120.0, || still(&black).is_some());
    say(format!("the real home screen: its first picture after {:.1} s", t.elapsed().as_secs_f64()));
    hands(sd, eye, red);
    for n in 0..3 {
        front(PANEL, Some("a"));
        until("the VM", 5.0, || eye.now().as_deref() == Some(red));
        let t = Instant::now();
        front(PANEL, None);
        let took = until("the real home screen again", 20.0, || still(&black).is_some());
        say(format!("back to it ({n}): {} ms, no refresh for {} ms at most", took.as_millis(), eye.since(t).1));
    }
    Client::connect().unwrap().power(PANEL, false).unwrap();
    until("dark", 3.0, || eye.now().is_none());
    std::thread::sleep(Duration::from_secs(1));
    assert!(eye.now().is_none(), "it lights nothing by itself");
    Client::connect().unwrap().power(PANEL, true).unwrap();
    until("it is there again", 20.0, || still(&black).is_some());
    // a picture of it
    if let Some(out) = std::env::var_os("MSHIP_OUT") {
        let png = Client::connect().unwrap().shot().unwrap();
        let mut from = std::fs::File::from(png);
        std::io::Seek::rewind(&mut from).unwrap();
        let mut to = std::fs::File::create(Path::new(&out).join("home.png")).unwrap();
        say(format!("its picture: {} bytes", std::io::copy(&mut from, &mut to).unwrap()));
    }
    let t = Instant::now();
    sd.kill("owner");
    sd.owner();
    std::thread::sleep(Duration::from_secs(2));
    assert!(still(&black).is_some() && lent(PANEL).as_deref() == Some(mship_screen::UI) && !eye.since(t).0.contains(&black));
    say("the owner killed under it: it stays");
    sd.kill("ui");
    until("black", 3.0, || eye.now().as_ref() == Some(&black));
    sd.start("ui", Command::new(exe).args(words));
    until("it is there again", 120.0, || still(&black).is_some());
    sd.kill("ui");
}
