//! The self check on made-up phones: what is missing, what isn't on the phone, what the installed VMs ask for.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use mship_check::ctx::{Ctx, Unit};
use mship_check::list::{AREAS, CHECKS, HARDWARE, Need};
use mship_core::check::{Item, Report, State};
use mship_core::{installed, package};
use mship_core::programs::PROGRAMS;

fn put(root: &Path, p: &str, text: &str) {
    let f = root.join(p.trim_start_matches('/'));
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(f, text).unwrap();
}

fn program(root: &Path, p: &str) {
    put(root, p, "#!/bin/sh\n");
    std::fs::set_permissions(root.join(p.trim_start_matches('/')), std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A phone with everything a check looks for in files, services running, PixelOS installed.
fn phone(device: &str) -> (tempfile::TempDir, Ctx) {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    for p in PROGRAMS {
        program(r, &format!("/usr/bin/{p}"));
    }
    for k in CHECKS {
        match k.need {
            Need::Exec(p, _) => program(r, p),
            Need::File(p) => put(r, p, "x"),
            Need::Dir(p) => std::fs::create_dir_all(r.join(p.trim_start_matches('/'))).unwrap(),
            _ => {}
        }
    }
    let me = unsafe { (libc::getuid(), libc::getgid()) };
    put(r, "/etc/passwd", &format!("root:x:0:0::/root:/bin/sh\nmship:x:{}:{}::/home/mship:/bin/bash\n", me.0, me.1));
    put(r, "/etc/group", "root:x:0:\nkvm:x:991:mship\nrender:x:992:mship\ninput:x:993:mship\naudio:x:29:mship\n");
    std::fs::create_dir_all(r.join("home/mship")).unwrap();
    put(r, "/etc/mothership/device.json", device);
    for n in ["/dev/kvm", "/dev/vhost-vsock", "/dev/net/tun", "/dev/dri/card0", "/dev/dri/renderD128"] {
        put(r, n, "");
    }
    put(r, "/proc/sys/net/ipv4/ip_forward", "1\n");
    vm(r, "pixelos", PIXEL);
    for f in ["Image", "cmdline.crosvm", "initrd-crosvm-native.img"] {
        put(r, &format!("/var/lib/mothership/vms/pixelos/pkg/{f}"), "x");
    }
    put(r, "/var/lib/mothership/vms/pixelos/disk.img", "x");
    record(r, "pixelos");
    let mut c = Ctx::at_root(r);
    c.parts.panel = Some("DSI-1".into());
    c.units = Some(CHECKS.iter().filter_map(|k| if let Need::Unit(u) = k.need { Some((u.to_string(), running())) } else { None }).collect());
    (t, c)
}

fn running() -> Unit {
    Unit { load: "loaded".into(), active: "active".into(), sub: "running".into(), result: "success".into(), condition: true, ran: true, oneshot: false }
}

const PIXEL: &str = r#"{"schema": 1, "name": "PixelOS", "cid": 3, "platform": {"id": "cuttlefish-arm64", "version": "1.0"},
    "boot": {"kernel": "pkg/Image", "cmdline": "pkg/cmdline.crosvm", "initrd": "pkg/initrd-crosvm-native.img", "disk": "disk.img"},
    "slots": {"display": {"contract": "mship.display", "version": "1.0"}, "bt": {"contract": "mship.bt", "version": "1.0", "required": false}},
    "handover": {"when_shown": ["display"], "while_running": ["bluetooth"]}}"#;

fn vm(r: &Path, id: &str, json: &str) {
    put(r, &format!("/var/lib/mothership/vms/{id}/vm.json"), json);
}

/// Its record, as an install leaves it.
fn record(r: &Path, id: &str) {
    let dir = r.join("var/lib/mothership/vms").join(id);
    put(&dir, package::FILE, r#"{"id": "x", "version": "1", "disks": {"disk.img": {}}}"#);
    installed::adopt(&r.join("var/lib/mothership/installed"), &dir, "test").unwrap();
}

/// The same phone, looked at again.
fn again(t: &tempfile::TempDir, old: &Ctx) -> Report {
    let mut c = Ctx::at_root(t.path());
    (c.parts, c.units, c.failed, c.status) = (old.parts.clone(), old.units.clone(), old.failed.clone(), old.status.clone());
    mship_check::report(&c)
}

fn get<'a>(r: &'a Report, id: &str) -> &'a Item {
    r.items.iter().find(|i| i.id == id).unwrap_or_else(|| panic!("no {id}"))
}

#[test]
fn the_three_failures_of_2026_12_28_are_told_before_they_happen() {
    let (t, c) = phone("{}");
    let r = mship_check::report(&c);
    for id in ["install.resize-f2fs", "assign.config-folder", "vm.pixelos.install", "vm.pixelos.files", "vm.pixelos.disk"] {
        assert_eq!(get(&r, id).state, State::Ok, "{id}: {:?}", get(&r, id));
    }
    std::fs::remove_file(t.path().join("usr/bin/resize.f2fs")).unwrap();
    std::fs::remove_dir_all(t.path().join("var/lib/mothership/config")).unwrap();
    let r = again(&t, &c);
    let f2fs = get(&r, "install.resize-f2fs");
    assert!(f2fs.blocks && f2fs.state == State::Missing);
    assert!(f2fs.fix.contains("mship-dev install"));
    assert!(f2fs.need.contains("resize.f2fs") && f2fs.stops.contains("PixelOS"));
    let dir = get(&r, "assign.config-folder");
    assert!(dir.blocks && dir.detail.contains("/var/lib/mothership/config is not there"));
    // a file its package didn't bring: it isn't started, and its page says so
    put(t.path(), "/var/lib/mothership/vms/pixelos/pkg/cmdline.crosvm", "another");
    let r = again(&t, &c);
    let i = get(&r, "vm.pixelos.install");
    assert!(i.blocks && i.detail.contains("pkg/cmdline.crosvm was changed"), "{i:?}");
    assert!(r.for_vm("pixelos").iter().any(|i| i.id == "vm.pixelos.install"));
}

#[test]
fn only_what_the_installed_vm_asks_for_blocks() {
    let (t, c) = phone(r#"{"hardware": {"audio": "sound isn't ported to this phone yet"}}"#);
    std::fs::remove_file(t.path().join("usr/local/bin/vhost-device-sound")).unwrap();
    // PixelOS as installed has no audio slot: it starts without the sound backend
    let r = again(&t, &c);
    let s = get(&r, "sound.device");
    assert!(s.state == State::Missing && !s.blocks && s.vms.is_empty());
    // with the slot it doesn't start
    vm(t.path(), "pixelos", &PIXEL.replace(r#""slots": {"#, r#""slots": {"audio": {"contract": "mship.audio", "version": "1.0", "required": false}, "#));
    let r = again(&t, &c);
    let s = get(&r, "sound.device");
    assert!(s.blocks && s.vms == ["pixelos"], "{s:?}");
    // and the sound card the phone doesn't have is no error
    let card = get(&r, "sound.card");
    assert!(card.state == State::NotHere && !card.blocks && card.detail.contains("isn't ported"));
}

#[test]
fn hardware_the_port_says_nothing_about_is_unknown_and_declared_hardware_is_missed() {
    let (_t, c) = phone("{}");
    assert_eq!(get(&mship_check::report(&c), "bluetooth.device").state, State::Unknown);
    let (_t, c) = phone(r#"{"hardware": {"bluetooth": true}}"#);
    let r = mship_check::report(&c);
    let b = get(&r, "bluetooth.device");
    assert!(b.state == State::Missing && b.blocks && b.vms == ["pixelos"]);
}

#[test]
fn the_users_choice_counts() {
    // the user took Bluetooth back from PixelOS: nothing it is given needs it
    let (t, c) = phone(r#"{"hardware": {"bluetooth": true}}"#);
    put(t.path(), "/var/lib/mothership/config/hardware.json", r#"{"bluetooth": "host", "wifi-5g": "/var/lib/mothership/vms/pixelos"}"#);
    let r = again(&t, &c);
    assert!(get(&r, "bluetooth.device").vms.is_empty() && !get(&r, "bluetooth.device").blocks);
    assert_eq!(get(&r, "wifi.service").vms, ["pixelos"]);
    put(t.path(), "/var/lib/mothership/config/hardware.json", "{ broken");
    assert!(get(&again(&t, &c), "assign.config").blocks);
}

#[test]
fn permissions_services_and_damaged_vms() {
    let (t, mut c) = phone("{}");
    // /dev/kvm there, but not for mship
    std::fs::set_permissions(t.path().join("dev/kvm"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let u = c.units.as_mut().unwrap();
    u.insert("mship-bt-bridge.service".into(), Unit { active: "activating".into(), sub: "auto-restart".into(), result: "exit-code".into(), ..running() });
    u.insert("mship-rtc.service".into(), Unit { active: "inactive".into(), sub: "dead".into(), oneshot: true, ..running() });
    u.insert("mship-usb.service".into(), Unit { active: "inactive".into(), sub: "dead".into(), ..running() });
    c.failed = vec!["mship-modem-link.service".into(), "mship-bt-bridge.service".into()];
    vm(t.path(), "broken", "{");
    vm(t.path(), "twin", &PIXEL.replace("PixelOS", "Twin"));
    let r = again(&t, &c);
    assert!(get(&r, "run.kvm").blocks && get(&r, "run.kvm").detail.contains("may not use it"));
    assert!(get(&r, "bluetooth.service").detail.contains("keeps failing"));
    assert_eq!(get(&r, "phone.clock-kept").state, State::Ok);
    assert_eq!(get(&r, "usb.service").state, State::Missing);
    // a port's own service is told too, and none twice
    assert_eq!(get(&r, "unit.mship-modem-link.service").state, State::Missing);
    assert!(!r.items.iter().any(|i| i.id == "unit.mship-bt-bridge.service"));
    assert!(get(&r, "vm.broken.manifest").blocks);
    assert!(get(&r, "vm.twin.files").blocks, "nothing but its vm.json is there");
}

#[test]
fn the_hardware_tests_result_is_read() {
    let (t, c) = phone("{}");
    assert!(mship_check::report(&c).tests.is_none());
    put(t.path(), mship_core::check::HANDLE_TESTS, r#"{"time": 1798450000, "classes": [{"class": "display", "result": "fail", "text": "no frame"}, {"class": "usb", "result": "new-word"}]}"#);
    let r = again(&t, &c);
    assert_eq!(r.failed_tests().map(|t| t.class.as_str()).collect::<Vec<_>>(), ["display"]);
}

#[test]
fn the_list_is_well_made() {
    let mut ids: Vec<&str> = CHECKS.iter().map(|k| k.id).collect();
    ids.sort();
    let n = ids.len();
    ids.dedup();
    assert_eq!(n, ids.len(), "an id twice");
    for k in CHECKS {
        assert!(AREAS.iter().any(|a| a.0 == k.area), "{}: area {}", k.id, k.area);
        assert!(k.stops.ends_with('.') && !k.title.is_empty(), "{}", k.id);
        assert!(k.hardware.is_none_or(|h| HARDWARE.contains(&h)), "{}: hardware", k.id);
        assert!(!k.fix.is_empty(), "{}: no fix", k.id);
    }
    println!("{n} checks");
}
