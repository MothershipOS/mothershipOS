//! The way home: holding the home key (device.json home_key, default KEY_SEARCH: the nio's assist key) for 3 s switches
//! the panel between mothershipOS and the VM: a VM shown -> its screen hardware back to mothershipOS; mothershipOS
//! shown -> lent to the running VM (on the terminals' or the pages' workspace: back to the home screen first). A short press does nothing.
//! A phone without a spare key: volume up and volume down held together for 1 s (mship-inputd keeps the pair from the VM).
//!
//! The keys are read here, not grabbed (sway leaves them unbound; grabbing their devices would also take the volume
//! keys from the VMs' input bridges), whoever has the screen.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::handover::Handover;
use crate::session;

const EV_KEY: u16 = 1;

/// mothershipOS has the screen and shows something over its home screen: a terminal, or a page of the GTK shell that
/// mship-home opened (sway.conf). A VM's own workspace (2, 3) is none of them.
fn over_home(holder: Option<&str>, workspace: impl FnOnce() -> Option<String>) -> bool {
    holder.is_none_or(|h| h == "host") && workspace().is_some_and(|w| w == "terminal" || w == "page")
}

fn home(handover: &Handover) {
    if over_home(handover.holders().get("display").map(String::as_str), session::focused_workspace) {
        session::sway(&["workspace", "number", "1"]);
        return;
    }
    handover.toggle();
}

/// The home keys that are down, and since when all of them are.
struct Hold {
    keys: Vec<u16>,
    time: Duration,
    down: BTreeSet<u16>,
    since: Option<Instant>,
}

impl Hold {
    fn new(keys: Vec<u16>, time: Duration) -> Self {
        Self { keys, time, down: BTreeSet::new(), since: None }
    }

    fn event(&mut self, now: Instant, code: u16, value: i32) {
        if !self.keys.contains(&code) {
            return;
        }
        match value {
            1 => {
                if self.down.insert(code) && self.down.len() == self.keys.len() {
                    self.since = Some(now);
                }
            }
            0 => {
                self.down.remove(&code);
                self.since = None;
            }
            _ => {} // autorepeat
        }
    }

    /// Time left until it counts; None: not held, or done already.
    fn left(&self, now: Instant) -> Option<Duration> {
        self.since.map(|t| self.time.saturating_sub(now.duration_since(t)))
    }

    /// Held long enough: true once per hold.
    fn fired(&mut self, now: Instant) -> bool {
        let done = self.left(now).is_some_and(|l| l.is_zero());
        if done {
            self.since = None;
        }
        done
    }
}

/// The devices with these keys, open; None while one of the keys is missing.
fn open(keys: &[u16]) -> Option<Vec<File>> {
    let devs: Vec<_> = mship_core::device::inputs().into_iter().filter(|i| i.is_keys() && keys.iter().any(|k| i.has_key(*k))).collect();
    if !keys.iter().all(|k| devs.iter().any(|d| d.has_key(*k))) {
        return None;
    }
    devs.iter().map(|d| File::open(&d.node).ok()).collect()
}

/// One open of the devices: until one goes away (its driver rebound).
fn watch(mut files: Vec<File>, keys: &[u16], handover: &Handover) {
    let mut hold = Hold::new(keys.to_vec(), Duration::from_secs(mship_core::device::home_hold_s()));
    let mut ev = [0u8; 24]; // struct input_event (64-bit): timeval, type u16, code u16, value i32
    loop {
        // rounded up: not woken just before it is due
        let wait = hold.left(Instant::now()).map_or(-1, |l| l.as_millis() as i32 + 1);
        let mut p: Vec<libc::pollfd> = files.iter().map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait) };
        for (f, p) in files.iter_mut().zip(&p) {
            if p.revents == 0 {
                continue;
            }
            if f.read_exact(&mut ev).is_err() {
                return;
            }
            if u16::from_ne_bytes([ev[16], ev[17]]) == EV_KEY {
                let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                hold.event(Instant::now(), u16::from_ne_bytes([ev[18], ev[19]]), value);
            }
        }
        if hold.fired(Instant::now()) {
            println!("home key held {} s: home", hold.time.as_secs());
            home(handover);
        }
    }
}

pub fn start(handover: Arc<Handover>) {
    std::thread::Builder::new()
        .name("homekey".into())
        .spawn(move || {
            let mut last = vec![];
            loop {
                let keys = mship_core::device::home_keys();
                if let Some(files) = open(&keys) {
                    if keys != last {
                        println!("home key: {}, held {} s", mship_core::device::home_key_name().unwrap_or_default(), mship_core::device::home_hold_s());
                        last = keys.clone();
                    }
                    watch(files, &keys, &handover);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: u16 = 115;
    const DOWN: u16 = 114;

    #[test]
    fn both_volume_keys_held() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut h = Hold::new(vec![UP, DOWN], Duration::from_secs(3));
        // one alone, however long
        h.event(at(0), UP, 1);
        assert!(!h.fired(at(9000)));
        // both: from the second one on, once
        h.event(at(9000), DOWN, 1);
        h.event(at(9500), UP, 2);
        assert!(!h.fired(at(11_900)));
        assert!(h.fired(at(12_000)));
        assert!(!h.fired(at(20_000)));
        // one released and pressed again: a new hold
        h.event(at(20_000), DOWN, 0);
        h.event(at(20_100), DOWN, 1);
        assert!(!h.fired(at(23_000)));
        assert!(h.fired(at(23_100)));
        // let go too early
        h.event(at(24_000), UP, 0);
        h.event(at(24_000), DOWN, 0);
        h.event(at(25_000), UP, 1);
        h.event(at(25_000), DOWN, 1);
        h.event(at(27_000), UP, 0);
        assert!(!h.fired(at(29_000)));
    }

    #[test]
    fn home_from_a_terminal_or_a_page_is_the_home_screen() {
        let on = |w: &str| Some(w.to_string());
        for w in ["terminal", "page"] {
            assert!(over_home(Some("host"), || on(w)) && over_home(None, || on(w)));
            // a VM has the screen: its hardware comes back, whatever workspace lies behind
            assert!(!over_home(Some("/var/lib/mothership/vms/a"), || on(w)));
        }
        // the home screen itself, a VM as a window, no answer from sway: the screen changes hands as before
        for w in [on("1"), on("2"), on("3"), None] {
            assert!(!over_home(Some("host"), || w));
        }
    }

    #[test]
    fn one_key() {
        let t = Instant::now();
        let mut h = Hold::new(vec![217], Duration::from_secs(3));
        h.event(t, UP, 1);
        assert!(h.left(t).is_none());
        h.event(t, 217, 1);
        assert!(h.fired(t + Duration::from_secs(3)));
    }
}
