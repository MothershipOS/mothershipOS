//! The simulated `check.run`: a part of mship-check's list in its own words, with something of every kind of result.

use mship_core::check::{Area, ClassTest, HandleTests, Item, Report, State, TestResult};
use mship_core::api::HandleList;

use super::Sim;

/// how long the real one looks
pub(super) const CHECK_S: f64 = 1.0;

/// (id, title, icon), as mship-check's AREAS
const AREAS: &[(&str, &str, &str)] = &[
    ("install", "Installing VMs", "folder-download-symbolic"),
    ("run", "Running VMs", "media-playback-start-symbolic"),
    ("assign", "Giving hardware to VMs", "send-to-symbolic"),
    ("display", "Screen and touch", "video-display-symbolic"),
    ("buttons", "Buttons", "input-keyboard-symbolic"),
    ("video", "Video playback in hardware", "video-x-generic-symbolic"),
    ("sound", "Sound", "audio-speakers-symbolic"),
    ("battery", "Battery", "battery-good-symbolic"),
    ("usb", "USB devices", "media-removable-symbolic"),
    ("display-ext", "External display", "video-joined-displays-symbolic"),
    ("internet", "Internet for VMs", "network-wired-symbolic"),
    ("wifi", "Wi-Fi", "network-wireless-symbolic"),
    ("bluetooth", "Bluetooth", "bluetooth-active-symbolic"),
    ("nfc", "NFC", "nfc-symbolic"),
    ("cellular", "Mobile network", "network-cellular-symbolic"),
    ("location", "Location", "find-location-symbolic"),
    ("cameras", "Cameras", "camera-photo-symbolic"),
    ("sensors", "Sensors", "find-location-symbolic"),
    ("fingerprint", "Fingerprint", "auth-fingerprint-symbolic"),
    ("vibrator", "Vibration", "phone-symbolic"),
    ("phone", "The phone's own screen and settings", "phone-symbolic"),
    ("layout", "The same system as on every phone", "drive-harddisk-symbolic"),
];

const PORT: &str = "the phone's port has to bring it (docs/ports.md)";

/// (id, title, what stops without it, need, what was found, fix); the area is the id's first part
type Row = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str);

/// there and fine
const FINE: &[Row] = &[
    ("install.curl", "Downloading from the store", "The store shows nothing and no VM can be downloaded.", "the program curl", "/usr/bin/curl", ""),
    ("install.certificates", "Trusting the store's address", "Every download fails: the store's certificate can't be checked.", "the file /etc/ssl/certs/ca-certificates.crt", "/etc/ssl/certs/ca-certificates.crt", ""),
    ("install.xz", "Unpacking .tar.xz packages", "VMs packed with xz (the store's PixelOS) can't be installed.", "the program xz", "/usr/bin/xz", ""),
    ("run.daemon", "mothershipOS's service", "Nothing works: VMs, hardware and settings all go through it.", "the service mothershipd.service running", "running", "systemctl restart mothershipd; its log: journalctl -u mothershipd"),
    ("run.kvm", "Virtualization", "No VM can start.", "the device /dev/kvm, usable by the user mship", "/dev/kvm", "the phone has to start Linux at EL2 with KVM (docs/ports.md)"),
    ("run.crosvm", "The program that runs VMs", "No VM can start.", "the program /opt/mship-gpu/bin/crosvm and the libraries it loads", "/opt/mship-gpu/bin/crosvm", ""),
    ("assign.handles", "The list of the phone's hardware", "A VM's Hardware page is empty.", "the folder /run/mothership/handles", "/run/mothership/handles", "systemctl restart 'mship-*': the device services write it"),
    ("display.panel", "The phone's screen", "No VM can be shown.", "a built-in screen in /sys/class/drm", "DSI-1", PORT),
    ("display.touch", "The touchscreen", "VMs don't react to touch.", "a touchscreen among the input devices", "Example touchscreen", PORT),
    ("buttons.volume", "Volume buttons", "Volume buttons do nothing in VMs.", "the volume keys among the input devices", "gpio-keys", PORT),
    ("video.decoder", "Playing video in hardware", "VMs play video with the CPU: slower and warmer.", "a V4L2 decoder in /sys/class/video4linux", "/dev/video0", PORT),
    ("sound.card", "The phone's sound card", "No sound.", "a sound card in /proc/asound/cards", "Example-Sound", PORT),
    ("battery.supply", "The battery's level", "VMs don't know the battery's level.", "a battery in /sys/class/power_supply", "battery", PORT),
    ("usb.host", "Plugging devices into the phone", "USB devices can't be given to VMs: the phone doesn't see any.", "a USB host controller in /sys/bus/usb/devices", "usb1", PORT),
    ("display-ext.output", "A connection for a monitor", "No VM can use an external display.", "a connector besides the phone's screen in /sys/class/drm", "DP-1", PORT),
    ("internet.service", "The VMs' network service", "VMs can't be given internet.", "the service mship-net.service running", "running", "journalctl -u mship-net"),
    ("wifi.device", "The Wi-Fi radio", "No Wi-Fi, on the phone and in VMs.", "a wireless interface", "wlan0", PORT),
    ("wifi.manager", "Connecting to Wi-Fi", "The phone can't connect to Wi-Fi.", "the service NetworkManager.service running", "running", "journalctl -u NetworkManager"),
    ("bluetooth.device", "The Bluetooth radio", "No Bluetooth.", "a controller in /sys/class/bluetooth", "hci0", PORT),
    ("nfc.chip", "The NFC reader", "VMs read no tags.", "the NFC chip answering on /dev/nci0", "/dev/nci0", PORT),
    ("cellular.modem", "The modem", "No calls, no SMS, no mobile data.", "the modem answering on QRTR", "answering", PORT),
    ("location.engine", "The GPS receiver", "VMs get no position.", "the location engine answering on QRTR", "answering", PORT),
    ("cameras.found", "The cameras themselves", "VMs see no camera.", "cameras found by the camera service", "back, front", PORT),
    ("sensors.answer", "The sensors themselves", "VMs don't rotate and don't switch the screen off at the ear.", "the sensor processor answering", "answering", PORT),
    ("fingerprint.service", "The fingerprint service", "The fingerprint reader can't be given to VMs.", "the service mship-fingerprint.service running", "running", "journalctl -u mship-fingerprint"),
    ("vibrator.motor", "The vibration motor", "VMs can't vibrate: calls and messages are only heard.", "the vibration motor among the input devices", "Example haptics", PORT),
    ("phone.home", "mothershipOS's screen", "The screen stays empty.", "the program /usr/local/bin/mship-home and the libraries it loads", "/usr/local/bin/mship-home", ""),
    ("layout.images", "The system as it was built", "A VM can find something here that other phones don't have, or miss something they have.", "the images as /", "mounted", ""),
];

/// missing: (the row, something fails because of it)
const MISSING: &[(Row, bool)] = &[
    (("install.python3", "VM packages' own build steps (Python)", "VMs whose package builds itself on the phone (Ubuntu Desktop) can't be installed.", "the program python3", "python3 is not installed", ""), true),
    (("cameras.cam", "Finding cameras", "VMs see no camera.", "the program cam", "cam is not installed", ""), true),
    (("install.space", "Free space", "Large VMs don't fit: a package needs about three times its size while it is installed.", "10 GB free in /var/lib/mothership", "7.2 GB free", "remove a VM or its backups"), false),
    (("run.memory", "Swap space", "With two VMs running, the phone runs out of memory and stops one.", "a swap file in use", "no swap in use", "journalctl -u mship-swapfile"), false),
    (("phone.terminal", "The terminal's description", "Programs in the terminal draw wrongly.", "the folder /usr/share/mothership/terminfo", "/usr/share/mothership/terminfo is missing", ""), false),
];

/// only a try or root can tell
const UNKNOWN: &[Row] = &[
    ("phone.at-rest", "mothershipOS itself needs little of the processor", "The battery empties faster and VMs run slower.", "mothershipd and mship-audio below 3 % of one core on average", "only the running system can tell", "something asks again and again: top -H, then the service's log: journalctl -u mothershipd"),
    ("layout.changes", "No changes besides settings", "A changed file hides the images', also after an update.", "only settings in /persist/mship-images/state/etc", "only root can look", "remove the file in /persist/mship-images/state/etc/upper, then restart the phone"),
];

impl Sim {
    pub(super) fn check_report(&self) -> Report {
        let HandleList { groups, handles } = self.handle_list();
        // the area of a piece of hardware is not there when the port says so
        let not_here = |area: &str| {
            let group = match area {
                "sound" => "speaker",
                "video" | "internet" | "vibrator" | "sensors" => return None,
                "wifi" => "wifi-2g",
                a => a,
            };
            groups.iter().find(|g| g.name == group && !g.present)?;
            handles.iter().find(|h| h.handle.group.as_deref() == Some(group)).and_then(|h| h.handle.why.clone())
        };
        // and of what no group stands for, the handle says it
        let no_handle = |area: &str| handles.iter().find(|h| h.handle.class() == area && !h.handle.present).and_then(|h| h.handle.why.clone());
        let item = |row: &Row, state: State, blocks: bool| {
            let (id, title, stops, need, detail, fix) = *row;
            let area = id.split('.').next().unwrap_or_default();
            let gone = not_here(area).or_else(|| no_handle(area));
            let (state, detail, blocks) = match gone {
                Some(why) => (State::NotHere, why, false),
                None => (state, detail.into(), blocks),
            };
            // as the real one: what an install needs is no VM's matter
            let vms = if blocks && area != "install" { self.vms.iter().map(|v| v.id.clone()).take(1).collect() } else { vec![] };
            Item { id: id.into(), area: area.into(), title: title.into(), stops: stops.into(), need: need.into(), state, detail, fix: fix.into(), blocks, vms }
        };
        let mut items: Vec<Item> = FINE.iter().map(|r| item(r, State::Ok, false)).collect();
        items.extend(MISSING.iter().map(|(r, blocks)| item(r, State::Missing, *blocks)));
        items.extend(UNKNOWN.iter().map(|r| item(r, State::Unknown, false)));
        for v in &self.vms {
            let broken = v.id == "lab" || v.id == "sailfish";
            items.push(Item {
                id: format!("vm.{}.installed", v.id),
                area: "run".into(),
                title: format!("{}: what is installed", v.name()),
                stops: format!("{} can't start.", v.name()),
                need: "the files its package brought".into(),
                state: if broken { State::Missing } else { State::Ok },
                detail: if broken { "its disk is not what its package made it".into() } else { "as installed".into() },
                fix: "install the VM again".into(),
                blocks: broken,
                vms: vec![v.id.clone()],
            });
        }
        let class = |class: &str, result, text: &str| ClassTest { class: class.into(), result, text: text.into() };
        let classes = vec![
            class("display", TestResult::Pass, "3 frames shown and read back"),
            class("touch", TestResult::Manual, "touch the four corners and watch the VM"),
            class("wifi", TestResult::Pass, "2.4 and 5 GHz: a scan lists networks"),
            class("audio", TestResult::Fail, "the earpiece plays nothing: no level at the microphone"),
            class("nfc", if not_here("nfc").is_some() { TestResult::NotHere } else { TestResult::Manual }, &not_here("nfc").unwrap_or_else(|| "hold a tag to the back".into())),
            class("gnss", TestResult::Unknown, "no fix within 120 s"),
        ];
        Report {
            areas: AREAS.iter().map(|&(id, title, icon)| Area { id: id.into(), title: title.into(), icon: icon.into() }).collect(),
            items,
            // 2027-01-01 12:00 UTC
            tests: Some(HandleTests { time: 1_798_804_800, classes }),
            took_ms: (CHECK_S * 1000.0) as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::answers::{of, wait};
    use mship_core::api::Op;

    #[test]
    fn the_report_takes_a_second_and_has_every_kind_of_result() {
        let mut s = Sim::new("3");
        let (r, at) = wait(&mut s, 2.0, Op::CheckRun);
        let r: Report = of(r);
        assert!(at >= 2.0 + CHECK_S && r.took_ms == 1000);
        for state in [State::Ok, State::Missing, State::Unknown] {
            assert!(r.count(state) > 0, "{state:?}");
        }
        assert_eq!(r.count(State::NotHere), 0);
        assert!(r.blocking().count() > 0 && r.problems("run").iter().any(|i| !i.blocks) && r.failed_tests().count() == 1);
        assert!(r.items.iter().all(|i| r.areas.iter().any(|a| a.id == i.area)), "every item has its area");
        let bare: Report = of(wait(&mut Sim::new("bare"), 0.0, Op::CheckRun).0);
        let gone: Vec<&str> = bare.items.iter().filter(|i| i.state == State::NotHere).map(|i| i.area.as_str()).collect();
        for area in ["nfc", "cellular", "bluetooth", "fingerprint", "battery", "cameras", "vibrator", "sensors"] {
            assert!(gone.contains(&area), "{area} {gone:?}");
        }
    }
}
