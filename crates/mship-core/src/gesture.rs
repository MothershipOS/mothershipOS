//! Wake gestures: what the touchscreen's firmware reports while the panel is off (docs/contracts/mship.touch-1.md).
//!
//! A port's touch driver offers one by giving it an input device of its own, with KEY_WAKEUP and no KEY_POWER, whose
//! parent device has the attribute `wakeup_gesture` (1: the controller waits for a double tap when the panel turns off,
//! 0: it doesn't, and what it would keep powered goes off). Each phone's driver does; nothing here knows the phone.
//!
//! Who has the display decides: mothershipOS by its setting, a VM by a line on its kernel console ([`from_guest`]),
//! which its launcher keeps in the VM's folder ([`FILE`]).

use std::path::{Path, PathBuf};

use crate::device::{self, Input, KEY_POWER, KEY_WAKEUP};

/// The one gesture there is: two taps anywhere on the dark screen.
pub const DOUBLE_TAP: &str = "double-tap";
/// What a guest's line starts with; the wanted gestures follow, or `none`.
pub const GUEST_LINE: &str = "MSHIP_TOUCH_WAKE_GESTURES";
/// In a VM's folder: what its guest last asked for, in the same words. None there: it hasn't said, the gesture is on.
pub const FILE: &str = "wake.gestures";

/// The switch of the gesture device `i`; None: it isn't one.
pub fn switch_of(i: &Input) -> Option<PathBuf> {
    if !i.is_keys() || !i.has_key(KEY_WAKEUP) || i.has_key(KEY_POWER) {
        return None;
    }
    // eventN/device: the input device; its device: the driver's
    let p = Path::new("/sys/class/input").join(i.node.rsplit('/').next()?).join("device/device/wakeup_gesture");
    p.exists().then_some(p)
}

/// The phone's gesture device and its switch.
pub fn device() -> Option<(Input, PathBuf)> {
    device::inputs().into_iter().find_map(|i| switch_of(&i).map(|s| (i, s)))
}

/// The gestures this phone's touchscreen reports (the touch handle's caps).
pub fn offered() -> Vec<&'static str> {
    device().map(|_| DOUBLE_TAP).into_iter().collect()
}

/// Is the double tap among these words? None: no word at all.
fn double_tap(words: &str) -> Option<bool> {
    let mut w = words.split_whitespace().peekable();
    w.peek()?;
    Some(w.any(|w| w == DOUBLE_TAP))
}

/// A line of a guest's kernel console: whether it wants the double tap; None: another line.
pub fn from_guest(line: &str) -> Option<bool> {
    double_tap(line.split_once(GUEST_LINE)?.1)
}

/// Does the guest of the VM in `dir` want the double tap? Yes until it says otherwise.
pub fn wanted(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(FILE)).ok().and_then(|s| double_tap(&s)).unwrap_or(true)
}

pub fn save(dir: &Path, on: bool) -> std::io::Result<()> {
    let tmp = dir.join(format!("{FILE}.new"));
    std::fs::write(&tmp, if on { DOUBLE_TAP } else { "none" })?;
    std::fs::rename(tmp, dir.join(FILE))
}

/// Turn the switch; true if that changed it.
pub fn set(switch: &Path, on: bool) -> std::io::Result<bool> {
    if std::fs::read_to_string(switch)?.trim() == if on { "1" } else { "0" } {
        return Ok(false);
    }
    std::fs::write(switch, if on { "1" } else { "0" })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_lines() {
        assert_eq!(from_guest("[   12.345678] MSHIP_TOUCH_WAKE_GESTURES double-tap"), Some(true));
        assert_eq!(from_guest("MSHIP_TOUCH_WAKE_GESTURES none"), Some(false));
        // a later minor's gestures: only what is known here counts
        assert_eq!(from_guest("MSHIP_TOUCH_WAKE_GESTURES swipe-up double-tap"), Some(true));
        assert_eq!(from_guest("MSHIP_TOUCH_WAKE_GESTURES swipe-up"), Some(false));
        assert_eq!(from_guest("MSHIP_TOUCH_WAKE_GESTURES"), None);
        assert_eq!(from_guest("VIRTUAL_DEVICE_DISPLAY_POWER_MODE_CHANGED display=0 mode=OFF"), None);
    }

    #[test]
    fn a_vm_that_says_nothing_has_it() {
        let d = std::env::temp_dir().join(format!("mship-gesture-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(wanted(&d));
        save(&d, false).unwrap();
        assert!(!wanted(&d));
        save(&d, true).unwrap();
        assert!(wanted(&d));
        let s = d.join("wakeup_gesture");
        std::fs::write(&s, "1\n").unwrap();
        assert!(!set(&s, true).unwrap());
        assert!(set(&s, false).unwrap());
        assert_eq!(std::fs::read_to_string(&s).unwrap(), "0");
        assert!(set(&d.join("none"), true).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
