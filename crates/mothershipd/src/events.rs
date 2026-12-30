//! What the policy pass (main.rs) waits for: it runs when something it judges changed, not on a clock. One thread
//! waits on the kernel for all of it:
//! - files: the handles the device services publish, the VM folders (a VM installed, started, ended), the settings
//!   (/etc/mothership), mothershipd's and the services' state (/run/mothership: the screen flag), and video devices
//!   opened or closed (a guest that decodes)
//! - uevents: displays, the battery and charger, the USB controller, input devices (a wake gesture that comes late)
//! - the end of a launcher or a device service (its pidfd)
//! - memory pressure (PSI) for the pool, the network for the host status
//!
//! What mothershipd learns itself (a vote, a guest's display) says so with [`kick`].

use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mship_core::uevent;

/// Tasks stalled on memory this long within PSI's window: the pool looks at once
const PRESSURE: &str = "some 100000 2000000\0";
/// uevents the policy pass cares about
const SUBSYSTEMS: &[&str] = &["drm", "power_supply", "udc", "typec", "video4linux", "input"];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Kicks {
    /// something the policy pass judges changed
    pub policy: bool,
    /// the host is short of memory
    pub memory: bool,
}

static KICKS: Mutex<Kicks> = Mutex::new(Kicks { policy: false, memory: false });
static WAKE: Condvar = Condvar::new();
/// the processes whose end counts, and what tells the thread that they changed
static PIDS: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());
static PIDS_CHANGED: OnceLock<OwnedFd> = OnceLock::new();

fn wake(f: impl FnOnce(&mut Kicks)) {
    f(&mut KICKS.lock().unwrap());
    WAKE.notify_one();
}

/// The policy pass runs now.
pub fn kick() {
    wake(|k| k.policy = true);
}

/// Wait for a kick, until `due` at the latest: what was kicked since the last call.
pub fn wait(due: Instant) -> Kicks {
    let mut k = KICKS.lock().unwrap();
    while *k == Kicks::default() {
        let left = due.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        k = WAKE.wait_timeout(k, left).unwrap().0;
    }
    std::mem::take(&mut *k)
}

/// The processes whose end is a kick: the launchers, the device services.
pub fn watch_pids(pids: BTreeSet<i32>) {
    let mut p = PIDS.lock().unwrap();
    if *p != pids {
        *p = pids;
        if let Some(fd) = PIDS_CHANGED.get() {
            unsafe { libc::write(fd.as_raw_fd(), 1u64.to_ne_bytes().as_ptr().cast(), 8) };
        }
    }
}

fn files() -> std::io::Result<OwnedFd> {
    let written = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE;
    let folder = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM;
    let mut p: Vec<(PathBuf, u32)> = vec![(mship_core::handle::DIR.into(), written), ("/run/mothership".into(), libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO), ("/etc/mothership".into(), written),
                                          (mship_host::vm::VMS.into(), folder)];
    let below = |d: &str| std::fs::read_dir(d).into_iter().flatten().flatten();
    p.extend(below(mship_host::vm::VMS).filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| (e.path(), folder)));
    p.extend(below("/dev").filter(|e| e.file_name().to_string_lossy().starts_with("video")).map(|e| (e.path(), libc::IN_OPEN | libc::IN_CLOSE)));
    uevent::inotify(&p)
}

/// The kernel's memory pressure trigger: POLLPRI once per window with that much stall.
fn pressure() -> std::io::Result<OwnedFd> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open("/proc/pressure/memory")?;
    f.write_all(PRESSURE.as_bytes())?;
    Ok(f.into())
}

fn ours(ev: &[u8]) -> bool {
    ev.split(|b| *b == 0).filter_map(|l| l.strip_prefix(b"SUBSYSTEM=")).any(|s| SUBSYSTEMS.iter().any(|w| w.as_bytes() == s))
}

/// Start the thread. `network`: called when a link or an address changed.
pub fn start(network: impl Fn() + Send + 'static) {
    let _ = std::fs::create_dir_all(mship_core::handle::DIR);
    let ev = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    assert!(ev >= 0, "eventfd: {}", std::io::Error::last_os_error());
    let ev = PIDS_CHANGED.get_or_init(|| unsafe { OwnedFd::from_raw_fd(ev) }).as_raw_fd();
    let some = |what: &str, r: std::io::Result<OwnedFd>| r.map_err(|e| println!("events: no {what}: {e}")).ok();
    let (ue, net, psi) = (some("uevents", uevent::uevents()), some("network changes", uevent::network()), some("memory pressure", pressure()));
    std::thread::Builder::new().name("events".into()).spawn(move || {
        let raw = |f: &Option<OwnedFd>| f.as_ref().map_or(-1, |f| f.as_raw_fd()); // poll skips -1
        let mut fs = some("file changes", files());
        let mut pids: Vec<OwnedFd> = vec![];
        loop {
            let pri = |fd: RawFd, events| libc::pollfd { fd, events, revents: 0 };
            let mut p = vec![pri(ev, libc::POLLIN), pri(raw(&fs), libc::POLLIN), pri(raw(&ue), libc::POLLIN), pri(raw(&net), libc::POLLIN), pri(raw(&psi), libc::POLLPRI)];
            p.extend(pids.iter().map(|f| pri(f.as_raw_fd(), libc::POLLIN)));
            if unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, -1) } <= 0 {
                continue;
            }
            let hit = |i: usize| p[i].revents != 0;
            let mut n = 5;
            let ended = pids.len();
            pids.retain(|_| { n += 1; p[n - 1].revents == 0 });
            let mut policy = pids.len() != ended;
            if hit(0) {
                uevent::drain(ev);
                pids = PIDS.lock().unwrap().iter().filter_map(|p| uevent::pidfd(*p).ok()).collect();
                policy = true; // one of them may have ended before it was watched
            }
            let mut again = false;
            if hit(1) {
                uevent::drain(raw(&fs));
                (policy, again) = (true, true); // maybe a new VM's folder
            }
            if hit(2) {
                while let Some(e) = uevent::read_uevent(raw(&ue)) {
                    policy |= ours(&e);
                    again |= e.windows(21).any(|w| w == b"SUBSYSTEM=video4linux");
                }
            }
            if again {
                fs = some("file changes", files()); // before the kick: nothing is missed in between
            }
            if hit(3) {
                uevent::drain(raw(&net));
                network();
            }
            let memory = hit(4);
            if policy || memory {
                wake(|k| { k.policy |= policy; k.memory |= memory });
            }
            std::thread::sleep(Duration::from_millis(50)); // a burst (a VM starting) is one kick
        }
    }).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kicks_are_kept_until_waited_for() {
        kick();
        assert!(wait(Instant::now() + Duration::from_secs(5)).policy);
        let t = Instant::now();
        std::thread::spawn(|| { std::thread::sleep(Duration::from_millis(20)); wake(|k| k.memory = true) });
        assert_eq!(wait(t + Duration::from_secs(5)), Kicks { policy: false, memory: true });
        assert!(t.elapsed() < Duration::from_secs(4));
        assert_eq!(wait(Instant::now()), Kicks::default());
        assert!(ours(b"change@/x\0SUBSYSTEM=drm\0HOTPLUG=1\0") && !ours(b"add@/x\0SUBSYSTEM=net\0"));
        assert!(ours(b"add@/x\0SUBSYSTEM=input\0")); // the touchscreen's wake gesture, once its panel is there
    }
}
