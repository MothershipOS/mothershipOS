//! mship.alarm (docs/contracts/mship.alarm-1.md), the phone's side: one timer for the earliest thing a sleeping VM has to
//! run for. It is a CLOCK_BOOTTIME_ALARM timerfd: when the phone suspends, the kernel programs the phone's RTC for it by
//! itself, and refuses a suspend that would end within 2 s. CLOCK_BOOTTIME doesn't follow a change of the phone's clock.
//! power.rs keeps the alarms (they come with vm.sleep) and wakes the VMs.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use mship_core::handle::{Direction, Handle};
use serde_json::json;

/// The VM runs this long before its alarm: the RTC counts whole seconds, and the phone takes 1.8 to 2.8 s to resume (nio).
/// A Linux guest that is awake again refuses to suspend in the last 2 s before an alarm.
pub const EARLY_MS: u64 = 3000;

pub fn clock_ms(clock: libc::clockid_t) -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(clock, &mut t) };
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

pub struct Clock(Option<OwnedFd>);

impl Clock {
    pub fn new() -> Self {
        let open = |clock| {
            let fd = unsafe { libc::timerfd_create(clock, libc::TFD_CLOEXEC) };
            (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
        };
        // without the right to wake the phone (a test on a PC): the timer alone
        Self(open(libc::CLOCK_BOOTTIME_ALARM).or_else(|| open(libc::CLOCK_BOOTTIME)))
    }

    /// Run out at `at` (CLOCK_BOOTTIME, ms; the past: now), or not at all.
    pub fn set(&self, at: Option<u64>) {
        let Some(fd) = &self.0 else { return };
        let at = at.map_or(0, |a| a.max(1));
        let t = libc::itimerspec {
            it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
            it_value: libc::timespec { tv_sec: (at / 1000) as _, tv_nsec: (at % 1000 * 1_000_000) as _ },
        };
        if unsafe { libc::timerfd_settime(fd.as_raw_fd(), libc::TFD_TIMER_ABSTIME, &t, std::ptr::null_mut()) } != 0 {
            println!("mship.alarm: timer: {}", std::io::Error::last_os_error());
        }
    }

    /// Wait until it runs out, however often it is set meanwhile. false: there is no timer.
    pub fn wait(&self) -> bool {
        let Some(fd) = &self.0 else { return false };
        let mut n = 0u64;
        loop {
            match unsafe { libc::read(fd.as_raw_fd(), (&raw mut n).cast(), 8) } {
                8 => return true,
                _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                _ => return false,
            }
        }
    }
}

/// The RTC the kernel uses for alarms: the first that can wake the phone.
fn rtc(class: &Path) -> Option<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(class).ok()?.flatten().map(|e| e.path()).collect();
    all.sort();
    // the kernel makes the file `wakealarm` only for one whose driver can set an alarm and wake
    all.into_iter().find(|p| p.join("wakealarm").exists()
        && std::fs::read_to_string(p.join("device/power/wakeup")).is_ok_and(|s| s.trim() == "enabled"))
}

/// alarm:0. Every VM has it; what the port says (device.json `hardware.alarm`, `wake.alarm`) comes on top (Handle::by_port).
pub fn handle() -> Handle {
    let h = Handle::new("alarm:0", "mship.alarm", "Alarms", "preferences-system-time-symbolic", Direction::Both, "").every_vm(None)
        .caps(json!({"accuracy_ms": 1000, "early_ms": EARLY_MS, "from_power_off": false}));
    match rtc(Path::new("/sys/class/rtc")) {
        Some(_) => h,
        None => h.absent("this phone has no clock that can wake it"),
    }
}

/// Why this phone would miss an alarm if it slept; None: it wakes.
pub fn cannot_wake() -> Option<String> {
    let h = handle().by_port(mship_core::device::conf());
    if !h.present {
        return Some(h.why.unwrap_or_else(|| "it can't wake for one".into()));
    }
    h.wake.filter(|w| !w.works).map(|w| w.why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_follows_the_earliest_alarm() {
        let c = Clock::new();
        let now = clock_ms(libc::CLOCK_BOOTTIME);
        c.set(Some(now + 60_000));
        c.set(Some(now + 300)); // an earlier one comes in
        assert!(c.wait());
        let t = clock_ms(libc::CLOCK_BOOTTIME);
        assert!((now + 300..now + 1500).contains(&t), "{}", t - now);
        c.set(Some(5)); // in the past: at once
        assert!(c.wait());
        assert!(clock_ms(libc::CLOCK_BOOTTIME) < t + 500);
    }

    #[test]
    fn only_an_rtc_that_can_wake_counts() {
        let d = std::env::temp_dir().join(format!("mship-rtc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (n, alarm, wakeup) in [("rtc0", false, ""), ("rtc1", true, "disabled\n"), ("rtc2", true, "enabled\n")] {
            std::fs::create_dir_all(d.join(n).join("device/power")).unwrap();
            if alarm {
                std::fs::write(d.join(n).join("wakealarm"), "").unwrap();
            }
            std::fs::write(d.join(n).join("device/power/wakeup"), wakeup).unwrap();
        }
        assert_eq!(rtc(&d), Some(d.join("rtc2")));
        std::fs::remove_dir_all(d.join("rtc2")).unwrap();
        assert_eq!(rtc(&d), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
