//! The PM8150 RTC counter keeps running across reboots and power-off, but Linux cannot set it (TZ / modem own it;
//! stock Android keeps an offset in time_daemon). Same scheme here: wall time = RTC + offset, with the offset
//! (seconds) stored on the rootfs.
//!
//! - `restore` (boot): the system clock from RTC + saved offset; never before the images were built (a new phone has no
//!   offset, and certificates aren't valid yet in the past)
//! - `save` (once the clock is known good: time sync, shutdown): offset = now - RTC
//! - `show`

use crate::{Res, now, set_clock};

const STATE: &str = "/var/lib/mothership/rtc-offset";
/// anything before this is a clock that was never set
const SANE: i64 = 1_700_000_000;

fn rtc() -> Res<i64> {
    let dev = std::env::var("MSHIP_RTC").unwrap_or_else(|_| "/sys/class/rtc/rtc0".into());
    std::fs::read_to_string(format!("{dev}/since_epoch"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| format!("no RTC at {dev}"))
}

fn offset() -> Option<i64> {
    std::fs::read_to_string(STATE).ok()?.trim().parse().ok()
}

/// When the phone's images were built (/usr/share/mothership/build.json)
fn built() -> i64 {
    let v = std::fs::read_to_string("/usr/share/mothership/build.json").ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    v.and_then(|v| v["built"].as_i64()).unwrap_or(0)
}

/// The time at start: what the RTC says with the saved offset, else the system's, and at least `built`
fn at_start(rtc: Option<i64>, offset: Option<i64>, system: i64, built: i64) -> i64 {
    rtc.zip(offset).map_or(system, |(r, o)| r + o).max(built)
}

pub fn save() -> Res<()> {
    let (raw, now) = (rtc()?, now());
    if now < SANE {
        return Err(format!("system clock not set ({now}), not saving"));
    }
    if let Some(d) = std::path::Path::new(STATE).parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = format!("{STATE}.tmp");
    std::fs::write(&tmp, format!("{}\n", now - raw)).and_then(|_| std::fs::rename(&tmp, STATE)).map_err(|e| format!("{STATE}: {e}"))?;
    if let Ok(f) = std::fs::File::open(STATE) {
        let _ = f.sync_all();
    }
    println!("RTC offset saved: {} s", now - raw);
    Ok(())
}

pub fn main(cmd: &str) -> Res<()> {
    match cmd {
        "restore" => {
            let off = offset();
            let t = at_start(rtc().ok(), off, now(), built());
            set_clock(t)?;
            println!("clock set to {t}{}", if off.is_some() { "" } else { ": no saved RTC offset yet (made at the first time sync)" });
            Ok(())
        }
        "save" => save(),
        "show" => {
            let raw = rtc()?;
            let off = offset();
            println!("rtc={raw} offset={} rtc_time={} system={}", off.map_or("none".into(), |o| o.to_string()),
                     off.map_or("-".into(), |o| (raw + o).to_string()), now());
            Ok(())
        }
        _ => Err("usage: mship-system rtc restore|save|show".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_clock_never_starts_before_the_images() {
        let t = super::at_start;
        assert_eq!(t(Some(50), Some(1000), 7, 900), 1050);
        assert_eq!(t(Some(50), Some(1000), 7, 2000), 2000);
        assert_eq!((t(Some(50), None, 7, 900), t(None, Some(1), 950, 900)), (900, 950));
    }
}
