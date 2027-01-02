//! The settings files as the release before writes them (/etc/mothership/*.json) are read with every value: a renamed
//! field would silently be the built-in one again, and going back to that release has to work too.

use mship_core::status::{BatteryConf, PowerConf, RegionConf, SshConf};
use mship_host::cpu::CpuConf;

#[test]
fn the_settings_files_of_the_release_before_are_read_with_every_value() {
    let p: PowerConf = serde_json::from_str(r#"{"screen_timeout": 45, "sleep": false, "sleep_delay": 7, "stay_awake_usb": false, "double_tap_wake": false}"#).unwrap();
    assert_eq!((p.screen_timeout, p.sleep, p.sleep_delay, p.stay_awake_usb, p.double_tap_wake), (45, false, 7, false, false));
    let b: BatteryConf = serde_json::from_str(r#"{"end_threshold": 75, "charging": false}"#).unwrap();
    assert_eq!((b.end_threshold, b.charging), (75, false));
    let s: SshConf = serde_json::from_str(r#"{"enabled": false, "listen": "usb", "password-auth": true, "root-login": false}"#).unwrap();
    assert_eq!((s.enabled, s.listen.as_str(), s.password_auth, s.root_login), (false, "usb", true, false));
    let r: RegionConf = serde_json::from_str(r#"{"country": "DE", "clock24": false}"#).unwrap();
    assert_eq!((r.country.as_str(), r.clock24), ("DE", false));
    let c: CpuConf = serde_json::from_str(r#"{"profile": "custom", "governor": {"policy0": "powersave"}, "max": {"policy0": 900000}, "limit": 70.0}"#).unwrap();
    assert_eq!((c.profile.as_deref(), c.governor["policy0"].as_str(), c.max["policy0"], c.limit), (Some("custom"), "powersave", 900000, Some(70.0)));
}
