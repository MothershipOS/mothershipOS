//! The touchscreen's wake gesture follows the display: a VM that has it decides for its screen, mothershipOS by its
//! setting (Settings, Display) for its own. The switch takes effect when the panel next turns off; the gesture itself
//! reaches the VM through mship-inputd, mothershipOS through powerkey.rs.

use std::path::Path;

use mship_core::gesture;
use mship_host::power::power_conf;
use mship_host::vm::VMS;

/// Does whoever has the display want the double tap?
fn wanted(holder: &str, host: bool, vms: &Path) -> bool {
    match holder.rsplit('/').next() {
        Some("host") | None => host,
        Some(vm) => gesture::wanted(&vms.join(vm)),
    }
}

/// `holder`: the display's ("host" or a VM).
pub fn follow(holder: &str) {
    let Some((_, switch)) = gesture::device() else { return };
    let on = wanted(holder, power_conf().double_tap_wake, Path::new(VMS));
    match gesture::set(&switch, on) {
        Ok(true) => println!("double tap to wake: {} for {holder}", if on { "on" } else { "off" }),
        Ok(false) => {}
        Err(e) => println!("double tap to wake: {}: {e}", switch.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_displays_holder_decides() {
        let d = std::env::temp_dir().join(format!("mothershipd-gesture-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a")).unwrap();
        assert!(wanted("host", true, &d) && !wanted("host", false, &d));
        assert!(wanted("a", false, &d)); // it hasn't said: on, whatever mothershipOS's own setting
        gesture::save(&d.join("a"), false).unwrap();
        assert!(!wanted("a", true, &d) && !wanted("/some/where/a", true, &d));
        assert!(wanted("host", true, &d));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
