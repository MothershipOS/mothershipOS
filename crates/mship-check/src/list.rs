//! The checks: the one list of what mothershipOS needs on the phone. Titles are for the user (what it is for), `need`
//! and `fix` for whoever repairs it.
//!
//! Adding something to mothershipOS that needs a program, a device node, a file or a folder on the phone means a check
//! here; `cargo xtask check` says so (tests/guard.rs) and names it.

use mship_core::programs::FIX;

use crate::{Ctx, Found, layout, probes, session};

/// What the user wants to do: (id, title, icon), in the page's order.
pub const AREAS: &[(&str, &str, &str)] = &[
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

/// device.json `hardware`: the keys a port can declare (docs/ports.md).
pub const HARDWARE: &[&str] = &["audio", "headset", "video", "battery", "usb", "display-ext", "wifi", "bluetooth", "cellular", "location", "cameras", "sensors", "fingerprint", "nfc", "alarm", "vibrator"];

#[derive(Clone, Copy)]
pub enum Need {
    /// by name, in the usual folders
    Program(&'static str),
    /// a program by path, and the libraries it loads (found in these folders or the system's)
    Exec(&'static str, &'static [&'static str]),
    File(&'static str),
    Dir(&'static str),
    /// a device node the session user (the VMs' user) can use
    Node(&'static str),
    /// the session user's group
    Group(&'static str),
    /// a systemd unit: running, or a one-shot that succeeded
    Unit(&'static str),
    /// anything else: what is needed, in words
    Probe(&'static str, fn(&Ctx) -> Found),
}

/// Which installed VMs it matters to.
#[derive(Clone, Copy)]
pub enum For {
    /// everything mothershipOS does, whatever is installed
    Every,
    /// VMs with a slot of this contract
    Slot(&'static str),
    /// VMs given one of these hardware groups
    Given(&'static [&'static str]),
}

#[derive(Clone, Copy)]
pub struct Check {
    pub id: &'static str,
    pub area: &'static str,
    pub title: &'static str,
    /// what doesn't work without it
    pub stops: &'static str,
    pub need: Need,
    pub when: For,
    /// without it something the user starts or gives fails (else it only works less well)
    pub blocks: bool,
    pub fix: &'static str,
    /// device.json `hardware` key: a phone without it isn't missing anything
    pub hardware: Option<&'static str>,
    /// further programs and paths this check answers for (the guard test)
    pub covers: &'static [&'static str],
}

const fn check(area: &'static str, id: &'static str, title: &'static str, stops: &'static str, need: Need) -> Check {
    Check { id, area, title, stops, need, when: For::Every, blocks: true, fix: FIX, hardware: None, covers: &[] }
}

impl Check {
    const fn when(mut self, w: For) -> Self {
        self.when = w;
        self
    }
    /// works without it, less well
    const fn soft(mut self) -> Self {
        self.blocks = false;
        self
    }
    const fn fix(mut self, f: &'static str) -> Self {
        self.fix = f;
        self
    }
    const fn hw(mut self, h: &'static str) -> Self {
        self.hardware = Some(h);
        self
    }
    const fn covers(mut self, c: &'static [&'static str]) -> Self {
        self.covers = c;
        self
    }
}

use Need::*;

const PORT: &str = "the phone's port has to bring it (docs/ports.md)";
const GPU: &[&str] = &["/opt/mship-gpu/lib"];
const AUDIO: &[&str] = &["speaker", "earpiece", "headset", "microphone"];
const WIFI: &[&str] = &["wifi-2g", "wifi-5g", "wifi-any"];

pub const CHECKS: &[Check] = &[
    // ------------------------------------------------ installing
    check("install", "install.curl", "Downloading from the store", "The store shows nothing and no VM can be downloaded.", Program("curl"))
        .covers(&["wget"]),
    check("install", "install.certificates", "Trusting the store's address", "Every download fails: the store's certificate can't be checked.", File("/etc/ssl/certs/ca-certificates.crt")),
    check("install", "install.clock", "A clock that is right", "Downloads fail: certificates look not yet valid or expired.", Probe("a date after this release", probes::clock))
        .fix("connect to the internet and wait a minute, or: timedatectl set-time"),
    check("install", "install.internet", "An internet connection", "Nothing can be downloaded.", Probe("a default route and a DNS server", probes::internet)).soft()
        .fix("connect in Phone > Wi-Fi"),
    check("install", "install.space", "Free space", "Large VMs don't fit: a package needs about three times its size while it is installed.", Probe("10 GB free in /var/lib/mothership", probes::space)).soft()
        .fix("remove a VM or its backups"),
    check("install", "install.tar", "Unpacking packages", "No VM can be installed.", Program("tar")),
    check("install", "install.gzip", "Unpacking .tar.gz packages", "VMs packed with gzip can't be installed.", Program("gzip")),
    check("install", "install.xz", "Unpacking .tar.xz packages", "VMs packed with xz (the store's PixelOS) can't be installed.", Program("xz")),
    check("install", "install.zstd", "Unpacking .tar.zst packages", "VMs packed with zstd can't be installed.", Program("zstd")),
    check("install", "install.git", "Installing from a git repository", "mship-system vm-install can't fetch a VM from a git address (the store doesn't need it).", Program("git")).soft(),
    check("install", "install.python3", "VM packages' own build steps (Python)", "VMs whose package builds itself on the phone (Ubuntu Desktop) can't be installed.", Program("python3")),
    check("install", "install.resize-f2fs", "Making an Android VM's disk (f2fs)", "PixelOS can't be installed: its disk can't be made as large as chosen.", Program("resize.f2fs")),
    check("install", "install.resize-ext4", "Making a Linux VM's disk (ext4)", "Sailfish OS and other Linux VMs can't be installed.", Probe("resize2fs, e2fsck and debugfs", probes::ext4_tools))
        .covers(&["resize2fs", "e2fsck", "debugfs"]),
    check("install", "install.tools", "Basic tools for packages", "No VM can be installed.", Probe("the coreutils (cp, mkdir, truncate, ...), sh, awk, grep and sed", probes::basic_tools))
        .covers(probes::BASIC),
    check("install", "install.installer", "mothershipOS's installer", "No VM can be installed.", Exec("/usr/local/sbin/mship-system", &[])),
    check("install", "install.user", "The user VMs belong to", "VMs can't be installed or started, and the screen stays empty.", Probe("the user mship in /etc/passwd, with a home folder", probes::user))
        .covers(&["/home/mship", "/etc/passwd"]),
    check("install", "install.vms-folder", "The folder VMs live in", "No VM can be installed or started.", Dir("/var/lib/mothership/vms"))
        .fix("restart the phone (mothershipd makes it), or: mkdir -p /var/lib/mothership/vms"),
    check("install", "install.downloads-folder", "The folder for downloads", "The store can't save a VM.", Dir("/var/lib/mothership/build"))
        .fix("restart the phone (mothershipd makes it), or: mkdir -p /var/lib/mothership/build"),
    check("install", "install.icons-folder", "The folder for the store's pictures", "The store shows VMs without their pictures.", Dir("/var/cache/mothership/store")).soft()
        .fix("restart the phone (mothershipd makes it), or: mkdir -p /var/cache/mothership/store"),
    check("install", "install.store-address", "The store's address", "The store shows nothing.", Probe("no /etc/mothership/store.json (the usual store), or one that can be read", probes::store_conf))
        .fix("set the address again on the store's page").covers(&["/etc/mothership/store.json"]),

    // ------------------------------------------------ running
    check("run", "run.daemon", "mothershipOS's service", "Nothing works: VMs, hardware and settings all go through it.", Unit("mothershipd.service"))
        .fix("systemctl restart mothershipd; its log: journalctl -u mothershipd").covers(&["/run/mothership", "/usr/local/sbin/mothershipd"]),
    check("run", "run.kvm", "Virtualization", "No VM can start.", Node("/dev/kvm"))
        .fix("the phone has to start Linux at EL2 with KVM (docs/ports.md)"),
    check("run", "run.kvm-group", "Permission to use virtualization", "No VM can start: permission denied.", Group("kvm")),
    check("run", "run.vsock", "The line between the phone and its VMs", "No VM can start: crosvm connects every VM over vsock.", Node("/dev/vhost-vsock"))
        .fix("modprobe vhost_vsock; kernel: CONFIG_VHOST_VSOCK"),
    check("run", "run.crosvm", "The program that runs VMs", "No VM can start.", Exec("/opt/mship-gpu/bin/crosvm", GPU))
        .covers(&["/opt/mship-gpu/lib"]),
    check("run", "run.launcher", "mothershipOS's VM starter", "No VM can start.", Exec("/usr/local/bin/mship-launch", &[])),
    check("run", "run.presenter", "Showing a VM on the screen", "No VM can start.", Exec("/usr/local/bin/mship-presenter", GPU)),
    check("run", "run.inputd", "Touch and buttons for VMs", "No VM can start.", Exec("/usr/local/bin/mship-inputd", &[])),
    check("run", "run.gpu", "Graphics", "No VM can start or draw.", Probe("a graphics device in /dev/dri, usable by the user mship", probes::gpu))
        .fix("the phone's kernel has to bring the GPU driver and its firmware").covers(&["/dev/dri"]),
    check("run", "run.timeout", "Not waiting forever for a VM", "Stopping Android VMs and several settings fail.", Program("timeout")),
    check("run", "run.tun", "A network card for VMs", "VMs with internet can't start.", Node("/dev/net/tun")).fix("modprobe tun; kernel: CONFIG_TUN"),
    check("run", "run.memory", "Swap space", "With two VMs running, the phone runs out of memory and stops one.", Probe("a swap file in use", probes::swap)).soft()
        .fix("journalctl -u mship-swapfile").covers(&["/var/lib/mothership/swapfile", "mkswap"]),
    check("run", "run.huge-pages", "Large memory pages for VMs", "VMs run a little slower.", Probe("shmem_enabled set to advise", probes::huge_pages)).soft()
        .fix("systemd-tmpfiles --create mothership-vm-memory.conf; kernel: CONFIG_TRANSPARENT_HUGEPAGE"),
    check("run", "run.gpu-memory", "Keeping VM graphics in memory", "VMs' graphics can stutter when memory is short.", Unit("mship-gpu-noevict.service")).soft()
        .fix("its log: journalctl -u mship-gpu-noevict"),
    check("run", "run.ssh-key", "The key for logging in to VMs", "mothershipOS can't log in to Linux VMs over SSH (they run without it).", File("/root/.ssh/id_ed25519_vm.pub")).soft()
        .fix("journalctl -u mship-vm-key; a VM installed without it has to be installed again"),

    // ------------------------------------------------ giving hardware
    check("assign", "assign.config-folder", "Remembering what each VM gets", "Hardware can't be given to a VM: \"No such file or directory\".", Dir("/var/lib/mothership/config"))
        .fix("restart the phone (mothershipd makes it), or: mkdir -p /var/lib/mothership/config"),
    check("assign", "assign.config", "The saved choices", "What was given to VMs is forgotten.", Probe("no hardware.json yet, or one that can be read", probes::assignments))
        .fix("remove /var/lib/mothership/config/hardware.json and give the hardware again"),
    check("assign", "assign.handles", "The list of the phone's hardware", "A VM's Hardware page is empty.", Dir("/run/mothership/handles"))
        .fix("systemctl restart 'mship-*': the device services write it"),

    // ------------------------------------------------ screen, buttons, video
    check("display", "display.panel", "The phone's screen", "No VM can be shown.", Probe("a built-in screen in /sys/class/drm", probes::panel)).fix(PORT),
    check("display", "display.touch", "The touchscreen", "VMs don't react to touch.", Probe("a touchscreen among the input devices", probes::touch)).fix(PORT).covers(&["/dev/input"]),
    check("display", "display.session", "The screen's program", "The screen stays empty and no VM can be shown.", Exec("/usr/local/bin/sway-mship", &["/usr/local/lib/mothership-wlroots"]))
        .covers(&["/usr/local/lib/mothership-wlroots", "sway-mship", "sway", "/usr/bin/sway"]),
    check("display", "display.session-runs", "The screen's program running", "The screen stays empty and no VM can be shown.", Unit("mship-sway.service"))
        .fix("journalctl -u mship-sway").covers(&["/run/mship-wayland"]),
    check("display", "display.session-config", "The screen's settings", "Parts of the screen don't work: the keyboard, the terminal or touch.", Probe("/usr/share/mothership/sway.conf, accepted by sway", session::config)).soft()
        .fix("journalctl -u mship-sway; install the images again").covers(&["/usr/share/mothership/sway.conf", "journalctl"]),
    check("display", "display.seatd", "Permission to use the screen", "The screen stays empty.", Unit("seatd.service")).fix("journalctl -u seatd"),
    check("display", "display.render-group", "Permission to use the graphics", "VMs can't draw.", Group("render")),
    check("display", "display.input-group", "Permission to read touch and buttons", "VMs get no touch and no buttons.", Group("input")),
    check("display", "display.backlight", "Screen brightness", "Brightness can't be changed and VMs can't switch the screen off.", Probe("a backlight in /sys/class/backlight", probes::backlight)).soft().fix(PORT),
    check("buttons", "buttons.volume", "Volume buttons", "Volume buttons do nothing in VMs.", Probe("the volume keys among the input devices", probes::volume)).soft().fix(PORT),
    check("buttons", "buttons.power", "Power button", "The power button does nothing.", Probe("a power key among the input devices", probes::power)).soft().fix(PORT),
    check("buttons", "buttons.home", "The way back to mothershipOS", "While a VM has the screen, no button leads back to mothershipOS.", Probe("a home key, or both volume keys", probes::home)).soft().fix(PORT),
    check("video", "video.decoder", "Playing video in hardware", "VMs play video with the CPU: slower and warmer.", Probe("a V4L2 decoder in /sys/class/video4linux", probes::decoder)).soft()
        .hw("video").fix(PORT).covers(&["/dev/video"]),

    // ------------------------------------------------ sound
    // not .hw("audio"): the launcher starts the backend for the slot whatever the phone has
    check("sound", "sound.device", "The VMs' sound card", "A VM with sound can't start.", Exec("/usr/local/bin/vhost-device-sound", &[])).when(For::Slot("mship.audio")),
    check("sound", "sound.card", "The phone's sound card", "No sound.", Probe("a sound card in /proc/asound/cards", probes::sound_card)).when(For::Given(AUDIO)).hw("audio").fix(PORT).covers(&["/dev/snd"]),
    check("sound", "sound.config", "Which speaker and microphone are which", "Sound given to a VM goes nowhere.", File("/etc/mothership/audio.json")).when(For::Given(AUDIO)).hw("audio").fix(PORT),
    check("sound", "sound.protection", "What protects the speakers", "The speaker stays silent: nothing says that it is protected.", Probe("audio.json's protection for each speaker, working in the kernel", probes::speakers)).when(For::Given(AUDIO)).hw("audio").fix(PORT),
    check("sound", "sound.service", "The sound service", "Speaker and microphone can't be given to VMs.", Unit("mship-audio.service")).when(For::Given(AUDIO)).hw("audio").fix("journalctl -u mship-audio"),
    check("sound", "sound.pipewire", "The session's sound server", "No sound, in mothershipOS and in VMs.", Probe("PipeWire running for the user mship", probes::pipewire)).when(For::Slot("mship.audio")).hw("audio")
        .covers(&["/run/user", "loginctl", "runuser"]),
    check("sound", "sound.environment", "The screen's way to the sound server", "VMs started from the screen are silent.", File("/usr/lib/systemd/system/mship-sway.service.d/audio.conf")).when(For::Slot("mship.audio")).hw("audio"),
    check("sound", "sound.tools", "Connecting VMs to the sound server", "VMs are silent.", Program("pw-loopback")).when(For::Slot("mship.audio")).hw("audio").covers(&["pw-dump", "pw-link", "pw-cli", "pw-cat", "wpctl"]),
    check("sound", "sound.group", "Permission to use sound", "VMs are silent.", Group("audio")).when(For::Slot("mship.audio")).hw("audio"),
    check("sound", "sound.dp", "Sound on the external display", "A Linux VM on the external display is silent.", Program("aplay")).when(For::Given(&["display-ext"])).soft().hw("display-ext").covers(&["amixer"]),

    // ------------------------------------------------ asleep
    check("phone", "phone.wake-alarm", "Waking for alarms", "The phone stays awake while a sleeping VM has an alarm set: the battery empties faster.",
          Probe("a clock that can wake the phone, and device.json wake.alarm true", probes::wake_alarm)).soft().hw("alarm").fix(PORT),

    // ------------------------------------------------ battery, USB, external display
    check("battery", "battery.supply", "The battery's level", "VMs don't know the battery's level.", Probe("a battery in /sys/class/power_supply", probes::battery)).when(For::Slot("mship.battery")).soft().hw("battery").fix(PORT),
    check("battery", "battery.service", "The battery service", "VMs don't know the battery's level.", Unit("mship-battery.service")).when(For::Slot("mship.battery")).soft().hw("battery").fix("journalctl -u mship-battery"),
    check("usb", "usb.host", "Plugging devices into the phone", "USB devices can't be given to VMs: the phone doesn't see any.", Probe("a USB host controller in /sys/bus/usb/devices", probes::usb_host)).when(For::Given(&["usb"])).hw("usb").fix(PORT)
        .covers(&["/dev/bus/usb"]),
    check("usb", "usb.service", "The USB service", "USB devices can't be given to VMs.", Unit("mship-usb.service")).when(For::Given(&["usb"])).hw("usb").fix("journalctl -u mship-usb"),
    check("display-ext", "display-ext.output", "A connection for a monitor", "No VM can use an external display.", Probe("a connector besides the phone's screen in /sys/class/drm", probes::external)).when(For::Given(&["display-ext"])).hw("display-ext").fix(PORT),

    // ------------------------------------------------ networks
    check("internet", "internet.service", "The VMs' network service", "VMs can't be given internet.", Unit("mship-net.service")).when(For::Given(&["internet"])).fix("journalctl -u mship-net"),
    check("internet", "internet.rules", "Sharing the phone's internet", "VMs have no internet.", Unit("mship-vm-net.service")).when(For::Given(&["internet", "cellular"])).fix("journalctl -u mship-vm-net"),
    check("internet", "internet.dnsmasq", "Addresses for VMs", "VMs get no address and no internet.", Program("dnsmasq")).when(For::Given(&["internet"])),
    check("internet", "internet.ip", "Setting up network cards", "VMs can't start.", Program("ip")).covers(&["tc"]),
    check("internet", "internet.iptables", "Sharing one connection", "VMs have no internet.", Program("iptables-legacy")).when(For::Given(&["internet", "cellular"])),
    check("internet", "internet.forward", "Passing VMs' traffic on", "VMs have no internet.", Probe("net.ipv4.ip_forward = 1", probes::ip_forward)).when(For::Given(&["internet", "cellular"]))
        .fix("systemctl restart mship-vm-net").covers(&["sysctl"]),
    check("internet", "internet.ethtool", "Full network speed for VMs", "Some VMs' downloads hang or are slow.", Program("ethtool")).when(For::Given(&["internet"])).soft(),
    check("wifi", "wifi.device", "The Wi-Fi radio", "No Wi-Fi, on the phone and in VMs.", Probe("a wireless interface", probes::wifi)).hw("wifi").fix(PORT),
    check("wifi", "wifi.manager", "Connecting to Wi-Fi", "The phone can't connect to Wi-Fi.", Unit("NetworkManager.service")).hw("wifi").fix("journalctl -u NetworkManager").covers(&["nmcli"]),
    check("wifi", "wifi.wpa", "Protected Wi-Fi networks", "The phone can't connect to Wi-Fi with a password.", Program("wpa_supplicant")).hw("wifi"),
    check("wifi", "wifi.service", "Giving Wi-Fi to VMs", "Wi-Fi can't be given to VMs.", Unit("mship-wifi-bridge.service")).when(For::Given(WIFI)).hw("wifi").fix("journalctl -u mship-wifi-bridge"),
    check("wifi", "wifi.iw", "Wi-Fi channels and country", "Wi-Fi can't be given to VMs, and the country can't be set.", Program("iw")).hw("wifi"),
    check("bluetooth", "bluetooth.device", "The Bluetooth radio", "No Bluetooth.", Probe("a controller in /sys/class/bluetooth", probes::bluetooth)).when(For::Given(&["bluetooth"])).hw("bluetooth").fix(PORT),
    check("bluetooth", "bluetooth.service", "Giving Bluetooth to VMs", "Bluetooth can't be given to VMs.", Unit("mship-bt-bridge.service")).when(For::Given(&["bluetooth"])).hw("bluetooth").fix("journalctl -u mship-bt-bridge"),
    check("bluetooth", "bluetooth.host", "Bluetooth in mothershipOS", "mothershipOS itself can't pair Bluetooth devices.", Program("bluetoothctl")).soft().hw("bluetooth"),
    check("cellular", "cellular.service", "The mobile network service", "The mobile network can't be given to VMs.", Unit("mship-modem.service")).when(For::Given(&["cellular"])).hw("cellular").fix("journalctl -u mship-modem")
        .covers(&["/var/lib/mothership/modem", "/lib/firmware/mothership/modem"]),
    check("cellular", "cellular.modem", "The modem", "No calls, no SMS, no mobile data.", Probe("the modem answering on QRTR", probes::modem)).when(For::Given(&["cellular"])).hw("cellular").fix(PORT),
    check("cellular", "cellular.port", "The modem's line for calls and SMS", "Android sees no SIM card.", Probe("a port the modem takes commands on (/dev/wwan*at*)", probes::at_port)).when(For::Given(&["cellular"])).hw("cellular").fix(PORT)
        .covers(&["/dev/wwan0at0", "/dev/wwan"]),
    check("cellular", "cellular.dns", "Name lookup over mobile data", "Mobile data connects but finds no addresses.", Program("resolvectl")).when(For::Given(&["cellular"])).soft().hw("cellular").covers(&["/run/systemd/resolve"]),

    // ------------------------------------------------ location, cameras, sensors, fingerprint
    check("location", "location.service", "The location service", "Location can't be given to VMs.", Unit("mship-gnss.service")).when(For::Given(&["location"])).hw("location").fix("journalctl -u mship-gnss"),
    check("location", "location.engine", "The GPS receiver", "VMs get no position.", Probe("the location engine answering on QRTR", probes::gnss)).when(For::Given(&["location"])).hw("location").fix(PORT),
    check("nfc", "nfc.service", "The NFC service", "NFC can't be given to VMs.", Unit("mship-nfc.service")).when(For::Given(&["nfc"])).hw("nfc").fix("journalctl -u mship-nfc"),
    check("nfc", "nfc.chip", "The NFC reader", "VMs read no tags.", Probe("the NFC chip answering on /dev/nci0", probes::nfc)).when(For::Given(&["nfc"])).hw("nfc").fix(PORT).covers(&["/dev/nci0"]),
    check("cameras", "cameras.service", "The camera service", "Cameras can't be given to VMs.", Unit("mship-camera.service")).when(For::Given(&["cameras"])).hw("cameras").fix("journalctl -u mship-camera"),
    check("cameras", "cameras.config", "Which cameras there are", "Cameras can't be given to VMs.", File("/etc/mothership/camera.json")).when(For::Given(&["cameras"])).hw("cameras").fix(PORT),
    check("cameras", "cameras.found", "The cameras themselves", "VMs see no camera.", Probe("cameras found by the camera service", probes::cameras)).when(For::Given(&["cameras"])).hw("cameras").fix(PORT),
    check("cameras", "cameras.node", "The cameras' line to VMs", "VMs see no camera.", Probe("/dev/mship-vcam", probes::vcam)).when(For::Given(&["cameras"])).hw("cameras").fix("the kernel module mship-vcam (docs/ports.md)").covers(&["/dev/mship-vcam"]),
    check("cameras", "cameras.cam", "Finding cameras", "VMs see no camera.", Program("cam")).when(For::Given(&["cameras"])).hw("cameras"),
    check("cameras", "cameras.gstreamer", "Reading the cameras' pictures", "VMs see a black picture.", Program("gst-launch-1.0")).when(For::Given(&["cameras"])).hw("cameras"),
    check("sensors", "sensors.config", "Which sensors there are", "VMs don't rotate and don't switch the screen off at the ear.", File("/etc/mothership/sensors.json")).when(For::Slot("mship.sensors")).soft().hw("sensors").fix(PORT),
    check("sensors", "sensors.service", "The sensor service", "VMs don't rotate and don't switch the screen off at the ear.", Unit("mship-sensors.service")).when(For::Slot("mship.sensors")).soft().hw("sensors").fix("journalctl -u mship-sensors")
        .covers(&["/var/lib/mothership/sensors", "/dev/disk/by-partlabel", "/usr/local/lib/mothership/hexagonrpcd"]),
    check("sensors", "sensors.answer", "The sensors themselves", "VMs don't rotate and don't switch the screen off at the ear.", Probe("the sensor processor answering", probes::sensors)).when(For::Slot("mship.sensors")).soft().hw("sensors").fix(PORT),
    check("fingerprint", "fingerprint.config", "The fingerprint reader's data", "The fingerprint reader can't be given to VMs.", File("/etc/mothership/fingerprint.json")).when(For::Slot("mship.fingerprint")).soft().hw("fingerprint").fix(PORT),
    check("fingerprint", "fingerprint.service", "The fingerprint service", "The fingerprint reader can't be given to VMs.", Unit("mship-fingerprint.service")).when(For::Slot("mship.fingerprint")).soft().hw("fingerprint").fix("journalctl -u mship-fingerprint")
        .covers(&["/dev/fpc_tee", "/var/lib/mothership/fingerprint"]),

    // ------------------------------------------------ vibration
    check("vibrator", "vibrator.motor", "The vibration motor", "VMs can't vibrate: calls and messages are only heard.", Probe("the vibration motor among the input devices", probes::vibrator)).when(For::Slot("mship.vibrator")).soft().hw("vibrator").fix(PORT),

    // ------------------------------------------------ the phone itself
    check("phone", "phone.shell", "mothershipOS's screen", "The screen stays empty.", Exec("/usr/local/bin/mship-shell", &[])),
    check("phone", "phone.home", "The new home screen", "Only the old one can be used.", Exec("/usr/local/bin/mship-home", &[])).soft(),
    check("phone", "phone.command", "The mship command", "The screen never switches off by itself, and nothing works from a terminal.", Exec("/usr/local/bin/mship", &[])).soft(),
    check("phone", "phone.idle", "Switching the screen off when unused", "The screen stays on until the power button is pressed.", Program("swayidle")).soft(),
    check("phone", "phone.keyboard", "The on-screen keyboard", "Nothing can be typed in terminals.", Program("wvkbd-mobintl")).soft(),
    check("phone", "phone.terminal", "Terminals", "The terminal button does nothing.", Program("foot")).soft(),
    check("phone", "phone.systemctl", "Starting and stopping services", "Settings can't change services, and the phone can't be switched off from the screen.", Program("systemctl"))
        .covers(&["systemd-run", "udevadm", "timedatectl"]),
    check("phone", "phone.kill", "Restarting parts of the screen", "The screen can't replace a hung program.", Program("pkill")).soft(),
    check("phone", "phone.time-zones", "Time zones and countries", "Region and time can't be set.", File("/usr/share/zoneinfo/zone.tab")).soft().covers(&["/usr/share/zoneinfo"]),
    check("phone", "phone.ssh", "Remote access", "SSH can't be switched on.", Program("sshd")).soft().covers(&["ssh-keygen", "chpasswd", "/etc/ssh"]),
    check("phone", "phone.modules", "The kernel's modules", "Hardware is missing after an update of the kernel.", Probe("modules for the running kernel in /lib/modules", probes::modules))
        .fix("they come with the boot image: install it again (mship-dev install)").covers(&["modprobe", "/lib/modules"]),
    check("phone", "phone.device", "The phone's description", "Screen size, buttons and missing hardware are guessed.", Probe("/etc/mothership/device.json that can be read", probes::device_conf)).soft().fix(PORT).covers(&["/etc/mothership/device.json"]),
    check("phone", "phone.at-rest", "mothershipOS itself needs little of the processor", "The battery empties faster and VMs run slower.",
          Probe("mothershipd and mship-audio below 3 % of one core on average", probes::at_rest)).soft()
        .fix("something asks again and again: top -H, then the service's log: journalctl -u mothershipd"),
    check("phone", "phone.clock-kept", "Keeping the time while switched off", "After a restart without internet the date is wrong.", Unit("mship-rtc.service")).soft().fix("journalctl -u mship-rtc"),

    // ------------------------------------------------ laid out like every phone (host-layout.json)
    check("layout", "layout.images", "The system as it was built", "A VM can find something here that other phones don't have, or miss something they have.", Probe("the images as /", layout::root)).soft(),
    check("layout", "layout.folders", "Where VMs and pairings are kept", "What is written there goes somewhere else than on other phones.", Probe("the partition mship-data at /persist and its folders in their places", layout::folders)).soft()
        .fix("restart the phone: mship-init mounts them; its log: journalctl -k -g mothership:").covers(&["/persist"]),
    check("layout", "layout.user", "The number of the user mship", "VMs copied from another phone belong to someone else.", Probe("the user mship with the number every phone has", layout::user)).soft(),
    check("layout", "layout.changes", "No changes besides settings", "A changed file hides the images', also after an update.", Probe("only settings in /persist/mship-images/state/etc", layout::changes)).soft()
        .fix("remove the file in /persist/mship-images/state/etc/upper, then restart the phone"),
    check("layout", "layout.data", "What only this phone has", "Hardware that needs its own calibration or address doesn't work.", Probe("what device.json data names, in /persist", layout::own_data)).soft()
        .fix("from the phone's backup (its port's docs/boot.md)"),
    check("layout", "layout.programs", "The images' own programs", "What is tried out is gone after a restart, and tests of it don't count.", Probe("nothing mounted over /usr or /opt", layout::tried)).soft()
        .fix("mship-dev try <program> --off, or restart the phone"),
    check("layout", "layout.update", "The last update", "The phone runs the images from before it.", Probe("no folder /persist/mship-images/failed", layout::update)).soft()
        .fix("journalctl -b -2; the next mship-dev install removes the folder"),
];
