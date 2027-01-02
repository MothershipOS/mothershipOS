//! The panel's backlight (sysfs, raw 0..max) and fades between levels. A fade moves evenly in perceived brightness
//! (gamma 2.2: raw = max * L^2.2), not in raw current, so it does not rush through the dark end.

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The saved brightness (percent of max), mothershipOS's Display setting
pub const DISPLAY_CONF: &str = "/etc/mothership/display.json";

/// The panel's backlight (mship_core::device: device.json, else the first one)
fn path() -> PathBuf {
    crate::device::backlight().unwrap_or_else(|| "/sys/class/backlight/backlight".into())
}

fn read(name: &str) -> Option<u64> {
    std::fs::read_to_string(path().join(name)).ok()?.trim().parse().ok()
}

/// Set the raw level.
pub fn set(raw: u64) -> std::io::Result<()> {
    std::fs::write(path().join("brightness"), raw.min(max()).to_string())
}

pub fn max() -> u64 {
    read("max_brightness").unwrap_or(4095).max(1)
}

pub fn get() -> u64 {
    read("brightness").unwrap_or(0)
}

/// The saved brightness in percent (default 50).
pub fn saved_percent() -> u32 {
    std::fs::read_to_string(DISPLAY_CONF)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v["brightness"].as_u64())
        .unwrap_or(50)
        .clamp(1, 100) as u32
}

/// The saved brightness as a raw level.
pub fn saved() -> u64 {
    (max() * saved_percent() as u64 / 100).max(1)
}

/// The raw levels of a fade from `from` to `to` (both raw, of `max`), `steps` of them after `from`.
pub fn ramp(from: u64, to: u64, max: u64, steps: u32) -> Vec<u64> {
    let l = |raw: u64| (raw as f64 / max as f64).powf(1.0 / 2.2);
    let (a, b) = (l(from), l(to));
    (1..=steps.max(1))
        .map(|i| {
            let t = i as f64 / steps.max(1) as f64;
            let t = t * t * (3.0 - 2.0 * t); // ease in and out
            let v = a + (b - a) * t;
            (v.powf(2.2) * max as f64).round() as u64
        })
        .collect()
}

/// Fade the backlight to `to` (raw) over `ms`.
pub fn fade(to: u64, ms: u64) -> std::io::Result<()> {
    let (from, max) = (get(), max());
    let to = to.min(max);
    let steps = (ms / 16).max(1) as u32;
    let start = Instant::now();
    for (i, v) in ramp(from, to, max, steps).into_iter().enumerate() {
        set(v)?;
        let due = Duration::from_millis(ms * (i as u64 + 1) / steps as u64);
        if let Some(d) = due.checked_sub(start.elapsed()) {
            std::thread::sleep(d);
        }
    }
    Ok(())
}

/// Is the backlight powered down (bl_power, FB_BLANK_*: 0 is lit)? Its level stays readable and settable meanwhile.
pub fn blanked() -> bool {
    read("bl_power").is_some_and(|v| v != 0)
}

fn blank(on: bool) -> std::io::Result<()> {
    std::fs::write(path().join("bl_power"), if on { "4" } else { "0" }) // FB_BLANK_POWERDOWN, FB_BLANK_UNBLANK
}

/// Switch the panel off (`cut`) with the backlight: fade it out, then power it down. Not every panel driver does that
/// (drm_panel_of_backlight), and without it the LEDs stay lit behind a panel that is off. The level is kept.
pub fn panel_off(cut: impl FnOnce()) {
    let level = get();
    if !blanked() && level > 0 {
        let _ = fade(0, OFF_MS);
    }
    cut();
    let _ = blank(true);
    let _ = set(level); // blanked: only remembered
}

/// Switch the panel on (`light`, returning once it is up) with the backlight still dark, then fade to the level it
/// had: what the panel shows while it starts is not seen. Nothing but `light` if the backlight is on already.
pub fn panel_on(light: impl FnOnce()) {
    if !blanked() {
        return light();
    }
    let level = match get() {
        0 => saved(),
        l => l,
    };
    let _ = set(0); // first: a panel driver with a backlight powers it up itself
    light();
    let _ = unblank_dark();
    let _ = fade(level, ON_MS);
}

/// Power the backlight up at level 0, if it was down (a compositor that restarts while the screen is off).
pub fn unblank_dark() -> std::io::Result<()> {
    if blanked() {
        set(0)?;
        blank(false)?;
    }
    Ok(())
}

/// What is on the panel now has to be seen: nothing if it is lit already.
pub fn light_up() -> std::io::Result<()> {
    if !blanked() && get() > 0 {
        return Ok(());
    }
    unblank_dark()?;
    fade(saved(), ON_MS)
}

const OFF_MS: u64 = 160;
const ON_MS: u64 = 240;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramp_ends_and_order() {
        let r = ramp(0, 2048, 4095, 30);
        assert_eq!(r.len(), 30);
        assert_eq!(*r.last().unwrap(), 2048);
        assert!(r.windows(2).all(|w| w[0] <= w[1]));
        let down = ramp(2048, 0, 4095, 25);
        assert_eq!(*down.last().unwrap(), 0);
        assert!(down.windows(2).all(|w| w[0] >= w[1]));
    }
}
