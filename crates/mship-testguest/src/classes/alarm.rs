//! mship.alarm, the guest side of its tests: the clock's alarm and the guest's own suspend, as Android uses them.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static SLEPT: Mutex<Option<Result<Value, String>>> = Mutex::new(None);

/// struct rtc_wkalrm of linux/rtc.h
#[repr(C)]
struct Alarm {
    enabled: u8,
    pending: u8,
    time: [i32; 9],
}
/// _IOR('p', 0x09, struct rtc_time), _IOW('p', 0x0f, struct rtc_wkalrm)
const RTC_RD_TIME: u32 = 0x80247009;
const RTC_WKALM_SET: u32 = 0x4028700f;

fn ms(clock: libc::clockid_t) -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(clock, &mut t) };
    t.tv_sec as i64 * 1000 + t.tv_nsec as i64 / 1_000_000
}

fn sleep_until_alarm(in_s: i64) -> Result<Value, String> {
    let os = |w: &str| format!("{w}: {}", std::io::Error::last_os_error());
    let mut rtc = File::options().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/rtc0").map_err(|e| format!("/dev/rtc0: {e}"))?;
    let mut now = [0i32; 9];
    if unsafe { libc::ioctl(rtc.as_raw_fd(), RTC_RD_TIME as _, now.as_mut_ptr()) } != 0 {
        return Err(os("RTC_RD_TIME"));
    }
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_sec, tm.tm_min, tm.tm_hour, tm.tm_mday, tm.tm_mon, tm.tm_year) = (now[0], now[1], now[2], now[3], now[4], now[5]);
        let at = libc::timegm(&mut tm) + in_s as libc::time_t;
        libc::gmtime_r(&at, &mut tm);
        let a = Alarm { enabled: 1, pending: 0, time: [tm.tm_sec, tm.tm_min, tm.tm_hour, tm.tm_mday, tm.tm_mon, tm.tm_year, 0, 0, 0] };
        if libc::ioctl(rtc.as_raw_fd(), RTC_WKALM_SET as _, &a) != 0 {
            return Err(os("RTC_WKALM_SET"));
        }
    }
    let due = ms(libc::CLOCK_BOOTTIME) + in_s * 1000;
    let asleep = || ms(libc::CLOCK_BOOTTIME) - ms(libc::CLOCK_MONOTONIC);
    let before = asleep();
    // (refused if the alarm is due by now: then it simply rings)
    let refused = std::fs::write("/sys/power/state", "mem").err().map(|e| e.to_string());
    let slept = asleep() - before;
    let mut b = [0u8; 8];
    loop {
        if rtc.read(&mut b).is_ok() {
            return Ok(json!({"slept_ms": slept, "late_ms": ms(libc::CLOCK_BOOTTIME) - due, "refused": refused}));
        }
        if ms(libc::CLOCK_BOOTTIME) > due + 6000 {
            return Err(format!("suspended for {slept} ms (refused: {refused:?}); no alarm from the clock 6 s after its time"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        // on a thread: the answer to this command is out before the VM suspends
        "sleep" => {
            let in_s = args["in_s"].as_i64().ok_or("in_s?")?;
            let wait = Duration::from_millis(args["after_ms"].as_u64().unwrap_or(300));
            *SLEPT.lock().unwrap() = None;
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                let r = sleep_until_alarm(in_s);
                *SLEPT.lock().unwrap() = Some(r);
            });
            Ok(Value::Null)
        }
        "slept" => {
            let (t, max) = (Instant::now(), Duration::from_millis(args["ms"].as_u64().unwrap_or(5000).min(9000)));
            loop {
                if let Some(r) = SLEPT.lock().unwrap().take() {
                    return r;
                }
                if t.elapsed() > max {
                    return Err("the guest's suspend hasn't ended".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        _ => Err(format!("alarm.{command}: not a command")),
    }
}
