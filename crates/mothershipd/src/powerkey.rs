//! The power key. Short press: the screen off (on release) or on (at once). Held for [`LONG`]: the shell's power menu.
//! Nothing else acts on it: logind ignores it (`logind.conf.d/mothership.conf`) and sway leaves it unbound. While a
//! VM has the display, mship-inputd grabs the key and nothing arrives here.
//!
//! The touchscreen's wake gesture (mship_core::gesture) goes the same way: a double tap turns the screen on, never off.
//!
//! Made for worn buttons: contact lost for less than [`SETTLE`] is still the same press, a press within [`QUIET`] of
//! the last one's end is its bounce, and a key that stays down (stuck, or its release lost) acts at most once.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::Duration;

use mship_core::api::Topic;
use mship_core::device::{self, KEY_POWER, KEY_WAKEUP};
use mship_core::gesture;
use mship_host::power::power_conf;
use serde_json::json;

use crate::handover::Handover;
use crate::hub::Hub;
use crate::{screen, session};

const LONG: Duration = Duration::from_millis(1000);
const SETTLE: Duration = Duration::from_millis(50);
const QUIET: Duration = Duration::from_millis(250);
/// how often to look for new or rebound devices
const RESCAN: Duration = Duration::from_secs(60);

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const SYN_DROPPED: u16 = 3;
const EVIOCSCLOCKID: libc::c_ulong = 0x400445a0;
const EVIOCGKEY_96: libc::c_ulong = 0x80604518; // EVIOCGKEY(96): KEY_CNT bits

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    ScreenOn,
    ScreenOff,
    Menu,
}

/// One key's presses. Times are the events' own (CLOCK_MONOTONIC), so events that waited while the panel faded count
/// as they happened.
#[derive(Default)]
struct Press {
    down: Option<Duration>,
    /// released at, until it has stayed so for SETTLE
    released: Option<Duration>,
    ended: Option<Duration>,
    short_done: bool,
    long_done: bool,
}

impl Press {
    /// A key already down when it is first seen: nothing until it is released.
    fn held(t: Duration) -> Self {
        Self { down: Some(t), short_done: true, long_done: true, ..Default::default() }
    }

    fn event(&mut self, t: Duration, pressed: bool, screen_on: impl Fn() -> bool) -> Vec<Action> {
        let mut out: Vec<Action> = self.tick(t).into_iter().collect();
        if !pressed {
            if self.down.is_some() && self.released.is_none() {
                self.released = Some(t);
            }
            return out;
        }
        if self.released.take().is_some() {
            return out; // the contact came back
        }
        // (down already: its release went to a VM's grab; a new press)
        let bounce = self.ended.is_some_and(|e| t.saturating_sub(e) < QUIET);
        *self = Self { down: Some(t), short_done: bounce, ..Default::default() };
        if !bounce && !screen_on() {
            self.short_done = true;
            out.push(Action::ScreenOn);
        }
        out
    }

    fn deadline(&self) -> Option<Duration> {
        match (self.released, self.down) {
            (Some(r), _) => Some(r + SETTLE),
            (None, Some(d)) if !self.long_done => Some(d + LONG),
            _ => None,
        }
    }

    fn tick(&mut self, now: Duration) -> Option<Action> {
        if self.deadline().is_none_or(|d| now < d) {
            return None;
        }
        if let Some(r) = self.released {
            let short = !self.short_done;
            *self = Self { ended: Some(r), ..Default::default() };
            return short.then_some(Action::ScreenOff);
        }
        (self.short_done, self.long_done) = (true, true);
        Some(Action::Menu)
    }
}

fn now() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

struct Key {
    node: String,
    f: File,
    press: Press,
    /// the touchscreen's wake gesture, not a key
    gesture: bool,
}

/// A press of the wake gesture's "key".
fn tapped(screen_on: impl Fn() -> bool, setting: impl Fn() -> bool) -> Option<Action> {
    (setting() && !screen_on()).then_some(Action::ScreenOn)
}

impl Key {
    fn open(node: String, gesture: bool) -> Option<Self> {
        let f = File::open(&node).ok()?;
        let clock: libc::c_int = libc::CLOCK_MONOTONIC;
        unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSCLOCKID as _, &clock) };
        let mut k = Self { node, f, press: Press::default(), gesture };
        if k.pressed() {
            println!("power key: down already ({}), ignored until released", k.node);
            k.press = Press::held(now());
        }
        Some(k)
    }

    /// The key's state in the kernel now.
    fn pressed(&self) -> bool {
        let mut bits = [0u8; 96];
        let ok = unsafe { libc::ioctl(self.f.as_raw_fd(), EVIOCGKEY_96 as _, bits.as_mut_ptr()) } >= 0;
        ok && bits[KEY_POWER as usize / 8] >> (KEY_POWER % 8) & 1 == 1
    }

    /// One event; false when the device is gone.
    fn read(&mut self, out: &mut Vec<Action>) -> bool {
        let mut ev = [0u8; 24]; // struct input_event (64-bit): timeval, type u16, code u16, value i32
        if self.f.read_exact(&mut ev).is_err() {
            return false;
        }
        let long = |i: usize| i64::from_ne_bytes(ev[i..i + 8].try_into().unwrap()) as u64;
        let t = Duration::from_secs(long(0)) + Duration::from_micros(long(8));
        let (ty, code) = (u16::from_ne_bytes([ev[16], ev[17]]), u16::from_ne_bytes([ev[18], ev[19]]));
        let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
        if self.gesture {
            if (ty, code, value) == (EV_KEY, KEY_WAKEUP, 1) {
                out.extend(tapped(screen::is_on, || power_conf().double_tap_wake));
            }
        } else if ty == EV_KEY && code == KEY_POWER && value != 2 {
            out.extend(self.press.event(t, value == 1, screen::is_on));
        } else if ty == EV_SYN && code == SYN_DROPPED && !self.pressed() {
            out.extend(self.press.event(t, false, screen::is_on)); // events were lost: its release may be one
        }
        true
    }

    fn tick(&mut self) -> Option<Action> {
        let a = self.press.tick(now())?;
        if a == Action::Menu && !self.pressed() {
            // released while a VM's input bridge had the key
            self.press = Press::default();
            return None;
        }
        Some(a)
    }
}

/// Every device with a power key (the phone's own, a USB keyboard's), and the touchscreen's wake gesture.
fn rescan(keys: &mut Vec<Key>, seen: &mut Vec<std::ffi::OsString>) {
    let mut names: Vec<_> = std::fs::read_dir("/dev/input").map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
    names.sort();
    if names == *seen {
        return;
    }
    *seen = names;
    for i in device::inputs() {
        let gesture = gesture::switch_of(&i).is_some();
        if (gesture || i.is_keys() && i.has_key(KEY_POWER))
            && !keys.iter().any(|k| k.node == i.node)
            && let Some(k) = Key::open(i.node, gesture)
        {
            println!("power key: {} ({})", k.node, i.name);
            keys.push(k);
        }
    }
}

fn act(a: Action, handover: &Handover, hub: &Hub, menus: &mut u64) {
    println!("power key: {a:?}");
    let r = match a {
        Action::ScreenOn => screen::set(handover, true),
        Action::ScreenOff => screen::set(handover, false),
        Action::Menu => {
            *menus += 1;
            session::sway(&["workspace", "number", "1"]); // the shell's
            hub.set(Topic::Keys, json!({"power_menu": *menus}));
            Ok(())
        }
    };
    if let Err(e) = r {
        println!("power key: {e}");
    }
}

pub fn start(handover: Arc<Handover>, hub: Arc<Hub>) {
    hub.set(Topic::Keys, json!({"power_menu": 0}));
    std::thread::Builder::new()
        .name("powerkey".into())
        .spawn(move || {
            let (mut keys, mut seen, mut menus) = (vec![], vec![], 0);
            // a device that comes or goes
            let changes = mship_core::uevent::inotify(&[("/dev/input", libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB)]).ok();
            loop {
                rescan(&mut keys, &mut seen);
                let t = now();
                let wait = keys.iter().filter_map(|k: &Key| k.press.deadline()).map(|d| d.saturating_sub(t)).min().unwrap_or(RESCAN).min(RESCAN);
                let mut p: Vec<_> = keys.iter().map(|k| libc::pollfd { fd: k.f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
                p.extend(changes.iter().map(|c| libc::pollfd { fd: c.as_raw_fd(), events: libc::POLLIN, revents: 0 }));
                unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait.as_millis() as i32 + 1) };
                if let Some(c) = &changes && p.last().is_some_and(|p| p.revents != 0) {
                    mship_core::uevent::drain(c.as_raw_fd());
                    seen.clear();
                }
                let mut acts = vec![];
                let mut ready = p.iter().map(|p| p.revents != 0);
                keys.retain_mut(|k| {
                    if ready.next() == Some(true) {
                        let there = k.read(&mut acts);
                        if !there {
                            seen.clear(); // rebound or unplugged: look again
                        }
                        return there;
                    }
                    acts.extend(k.tick());
                    true
                });
                for a in acts {
                    act(a, &handover, &hub, &mut menus);
                }
            }
        })
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::Action::*;
    use super::*;

    /// Feed (ms, pressed) events to a screen that follows the actions, then let `end` ms pass.
    fn run(mut on: bool, mut p: Press, evs: &[(u64, bool)], end: u64) -> Vec<Action> {
        let mut all = vec![];
        let apply = |v: Vec<Action>, on: &mut bool, all: &mut Vec<Action>| {
            for a in v {
                match a {
                    ScreenOn => *on = true,
                    ScreenOff => *on = false,
                    Menu => {}
                }
                all.push(a);
            }
        };
        let mut evs = evs.iter().peekable();
        for ms in 0..end {
            let t = Duration::from_millis(ms);
            while let Some(&&(_, down)) = evs.peek().filter(|e| e.0 == ms) {
                let v = p.event(t, down, || on);
                apply(v, &mut on, &mut all);
                evs.next();
            }
            let v = p.tick(t).into_iter().collect();
            apply(v, &mut on, &mut all);
        }
        all
    }
    fn fresh(on: bool, evs: &[(u64, bool)], end: u64) -> Vec<Action> {
        run(on, Press::default(), evs, end)
    }

    #[test]
    fn a_double_tap_only_turns_it_on() {
        assert_eq!(tapped(|| false, || true), Some(ScreenOn));
        assert_eq!(tapped(|| true, || true), None);
        assert_eq!(tapped(|| false, || false), None);
    }

    #[test]
    fn short_press() {
        assert_eq!(fresh(true, &[(10, true), (150, false)], 3000), [ScreenOff]);
        assert_eq!(fresh(false, &[(10, true), (150, false)], 3000), [ScreenOn]);
        assert_eq!(fresh(true, &[(10, true), (150, false), (900, true), (1000, false)], 3000), [ScreenOff, ScreenOn]);
    }

    #[test]
    fn long_press() {
        assert_eq!(fresh(true, &[(10, true), (2000, false)], 5000), [Menu]);
        assert_eq!(fresh(false, &[(10, true), (2000, false)], 5000), [ScreenOn, Menu]);
    }

    #[test]
    fn bounce_is_one_press() {
        // on the way down, in the middle, on the way up
        let e = [(10, true), (14, false), (20, true), (100, false), (130, true), (200, false), (215, true), (225, false)];
        assert_eq!(fresh(true, &e, 3000), [ScreenOff]);
        assert_eq!(fresh(false, &e, 3000), [ScreenOn]);
        // later than SETTLE: within QUIET of the end
        assert_eq!(fresh(true, &[(10, true), (100, false), (180, true), (200, false), (320, true), (330, false)], 3000), [ScreenOff]);
    }

    #[test]
    fn contact_lost_during_a_hold() {
        assert_eq!(fresh(true, &[(10, true), (500, false), (530, true), (1500, false)], 3000), [Menu]);
    }

    #[test]
    fn stuck_acts_once() {
        assert_eq!(fresh(true, &[(10, true)], 60_000), [Menu]);
        assert_eq!(run(true, Press::held(Duration::ZERO), &[(30_000, false), (31_000, true), (31_100, false)], 40_000), [ScreenOff]);
    }

    #[test]
    fn lost_release() {
        // the first press's release never came: the next press counts
        assert_eq!(fresh(true, &[(10, true), (5000, true), (5100, false)], 8000), [Menu, ScreenOff]);
    }

    #[test]
    fn late_events_keep_their_times() {
        // both read long after they happened (the thread was fading the panel): still a short press
        let mut p = Press::default();
        let ms = Duration::from_millis;
        assert_eq!(p.event(ms(100), true, || true), []);
        assert_eq!(p.event(ms(250), false, || true), []);
        assert_eq!(p.tick(ms(4000)), Some(ScreenOff));
        assert_eq!(p.tick(ms(9000)), None);
    }
}
