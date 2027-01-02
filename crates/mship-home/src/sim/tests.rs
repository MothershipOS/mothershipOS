//! Every request there is, asked of the simulation.

use std::collections::BTreeMap;

use mship_core::api::*;
use mship_core::check::Report;
use mship_core::handle::GroupState;
use mship_core::status::*;
use mship_core::vmdata::VMS;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::Sim;
use super::answers::{answer, of, wait};
use crate::daemon::Daemon;

/// what mothershipd answers with `{}`
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

type Names = BTreeMap<String, String>;

/// mship-host's answer to `owner.set`
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    #[serde(rename = "device")]
    _device: String,
    #[serde(rename = "owner")]
    _owner: String,
    #[serde(rename = "owner_name")]
    _owner_name: String,
    #[serde(rename = "previous")]
    _previous: String,
}

fn is<T: DeserializeOwned>(v: Value) -> Result<(), String> {
    serde_json::from_value::<T>(v).map(drop).map_err(|e| e.to_string())
}

/// One line per request: the pattern, one that works in scene "3", the type of mothershipd's answer, and whether it changes
/// something. The match made of it has no `_`: a new request doesn't compile until it has its line.
macro_rules! every {
    ($($pat:pat, $op:expr, $answer:ty, $changes:literal;)*) => {
        fn all() -> Vec<(Op, bool)> {
            vec![$(($op, $changes)),*]
        }
        fn typed(op: &Op, v: Value) -> Result<(), String> {
            match op { $($pat => is::<$answer>(v),)* }
        }
    };
}

fn vm(id: &str) -> String {
    id.into()
}

fn path(id: &str) -> String {
    format!("{VMS}/{id}")
}

fn mac(i: usize) -> String {
    format!("02:00:00:00:00:{i:02X}")
}

every! {
    Op::Hello, Op::Hello, Hello, false;
    Op::Subscribe { .. }, Op::Subscribe { topics: vec![Topic::Cpu] }, Vec<Topic>, false;
    Op::Unsubscribe { .. }, Op::Unsubscribe { topics: vec![Topic::Cpu] }, Vec<Topic>, false;
    Op::PowerGet, Op::PowerGet, PowerState, false;
    Op::SetVote { .. }, Op::SetVote { participant: "x".into(), vote: serde_json::from_value(json!({"state": "active"})).unwrap() }, Empty, true;
    Op::CpuGuard, Op::CpuGuard, GuardState, false;
    Op::Resources, Op::Resources, Resources, false;
    Op::CheckRun, Op::CheckRun, Report, false;
    Op::VmList, Op::VmList, VmList, false;
    Op::VmStart { .. }, Op::VmStart { vm: vm("sailfish") }, (), true;
    Op::VmRepair { .. }, Op::VmRepair { vm: vm("sailfish") }, (), true;
    Op::VmRemove { .. }, Op::VmRemove { vm: vm("sailfish") }, (), true;
    Op::VmSize { .. }, Op::VmSize { vm: vm("sailfish") }, VmSize, false;
    Op::VmMemory { .. }, Op::VmMemory { vm: vm("sailfish"), mb: Some(2048) }, Empty, true;
    Op::VmRename { .. }, Op::VmRename { vm: vm("sailfish"), name: "Boat".into() }, (), true;
    Op::VmStop { .. }, Op::VmStop { vm: vm("pixelos") }, (), true;
    Op::VmShow { .. }, Op::VmShow { vm: vm("pixelos") }, ShowResult, true;
    Op::VmScreen { .. }, Op::VmScreen { vm: vm("ubuntu") }, ShowResult, true;
    Op::VmSleep { .. }, Op::VmSleep { vm: vm("pixelos"), by_guest: false, alarm_ms: None }, (), true;
    Op::VmWake { .. }, Op::VmWake { vm: vm("ubuntu"), reason: WakeReason::User }, Empty, true;
    Op::VmDisplay { .. }, Op::VmDisplay { vm: vm("pixelos"), on: false }, Empty, true;
    Op::HandlesList, Op::HandlesList, HandleList, false;
    Op::HandoverStatus, Op::HandoverStatus, Names, false;
    Op::HandoverStates, Op::HandoverStates, BTreeMap<String, GroupState>, false;
    Op::HandoverAssoc, Op::HandoverAssoc, Names, false;
    Op::HandoverGive { .. }, Op::HandoverGive { vm: path("pixelos"), items: vec![], when: None }, Names, true;
    Op::HandoverTake { .. }, Op::HandoverTake { items: vec![] }, Names, true;
    Op::HandoverRelease { .. }, Op::HandoverRelease { vm: path("pixelos") }, Names, true;
    Op::HandoverToggle, Op::HandoverToggle, Names, true;
    Op::HandoverScreen { .. }, Op::HandoverScreen { on: false }, Names, true;
    Op::HandoverAssign { .. }, Op::HandoverAssign { item: "bluetooth".into(), owner: vm("pixelos") }, Names, true;
    Op::WifiStatus, Op::WifiStatus, WifiStatus, false;
    Op::WifiScan, Op::WifiScan, Vec<WifiNetwork>, true;
    Op::WifiConnect { .. }, Op::WifiConnect { ssid: "Cafe Aurora".into(), password: String::new() }, WifiStatus, true;
    Op::WifiDisconnect, Op::WifiDisconnect, WifiStatus, true;
    Op::WifiForget { .. }, Op::WifiForget { ssid: "Cabin".into() }, WifiStatus, true;
    Op::WifiRadio { .. }, Op::WifiRadio { on: false }, WifiStatus, true;
    Op::OwnerSet { .. }, Op::OwnerSet { device: "wifi".into(), owner: "host".into() }, Owner, true;
    Op::SshStatus, Op::SshStatus, SshStatus, false;
    Op::SshSet { .. }, Op::SshSet { key: "listen".into(), value: "usb".into() }, SshStatus, true;
    Op::SshPasswd { .. }, Op::SshPasswd { user: "mship".into(), password: "password".into() }, (), true;
    Op::SshAddKey { .. }, Op::SshAddKey { user: "root".into(), key: "ssh-ed25519 AAAAExample tablet".into() }, SshStatus, true;
    Op::CpuStatus, Op::CpuStatus, CpuStatus, false;
    Op::CpuProfile { .. }, Op::CpuProfile { name: "cool".into() }, CpuStatus, true;
    Op::CpuSet { .. }, Op::CpuSet { policy: "policy0".into(), governor: "schedutil".into(), max_khz: 1_171_200 }, CpuStatus, true;
    Op::RegionStatus, Op::RegionStatus, RegionStatus, false;
    Op::RegionCountries, Op::RegionCountries, Vec<Country>, false;
    Op::RegionCountry { .. }, Op::RegionCountry { code: "DE".into() }, RegionStatus, true;
    Op::RegionTimezone { .. }, Op::RegionTimezone { tz: "Europe/Berlin".into() }, RegionStatus, true;
    Op::RegionClock24 { .. }, Op::RegionClock24 { on: false }, RegionStatus, true;
    Op::ScreenSet { .. }, Op::ScreenSet { on: false }, (), true;
    Op::ScreenToggle, Op::ScreenToggle, bool, true;
    Op::ScreenStatus, Op::ScreenStatus, bool, false;
    Op::PowerStatus, Op::PowerStatus, PowerStatus, false;
    Op::PowerSet { .. }, Op::PowerSet { key: "sleep".into(), value: "off".into() }, PowerStatus, true;
    Op::BatteryStatus, Op::BatteryStatus, BatteryStatus, false;
    Op::BatterySet { .. }, Op::BatterySet { key: "end_threshold".into(), value: "80".into() }, BatteryStatus, true;
    Op::BrightnessSet { .. }, Op::BrightnessSet { percent: 30 }, u32, true;
    Op::BtStatus, Op::BtStatus, BtStatus, false;
    Op::BtPower { .. }, Op::BtPower { on: false }, BtStatus, true;
    Op::BtDiscoverable { .. }, Op::BtDiscoverable { on: true }, BtStatus, true;
    Op::BtScan, Op::BtScan, Vec<BtFound>, true;
    Op::BtPair { .. }, Op::BtPair { mac: mac(0x20) }, BtStatus, true;
    Op::BtConnect { .. }, Op::BtConnect { mac: mac(0x11) }, BtStatus, true;
    Op::BtDisconnect { .. }, Op::BtDisconnect { mac: mac(0x10) }, BtStatus, true;
    Op::BtRemove { .. }, Op::BtRemove { mac: mac(0x12) }, BtStatus, true;
    Op::StoreList, Op::StoreList, StoreList, false;
    Op::StoreStatus, Op::StoreStatus, StoreStatus, false;
    Op::StoreSet { .. }, Op::StoreSet { url: "https://vms.example.org".into() }, StoreStatus, true;
    Op::StoreInstall { .. }, Op::StoreInstall { vm: vm("debian") }, StoreStatus, true;
    Op::PowerOff, Op::PowerOff, Empty, true;
    Op::Reboot, Op::Reboot, Empty, true;
}

fn asked(scene: &str, op: &Op) -> Result<Value, String> {
    let mut s = Sim::new(scene);
    s.poll(0.0);
    wait(&mut s, 1.0, op.clone()).0
}

#[test]
fn every_request_is_answered_as_the_phone_would() {
    for (op, _) in all() {
        let r = asked("3", &op);
        if op.root_only() {
            assert_eq!(r, Err("this is for root".into()));
            continue;
        }
        let v = r.unwrap_or_else(|e| panic!("{op:?}: {e}"));
        typed(&op, v.clone()).unwrap_or_else(|e| panic!("{op:?}: {e}: {v}"));
    }
}

#[test]
fn every_scene_answers_every_request_in_the_right_type() {
    for scene in ["0", "bare", "offline", "many", "slow", "states"] {
        for (op, _) in all() {
            match asked(scene, &op) {
                Ok(v) => typed(&op, v).unwrap_or_else(|e| panic!("{scene} {op:?}: {e}")),
                Err(e) => assert!(!e.is_empty(), "{scene} {op:?}"),
            }
        }
    }
}

#[test]
fn errors_refuses_what_changes_something_and_answers_the_rest() {
    for (op, changes) in all() {
        let r = asked("errors", &op);
        assert_eq!(r.is_err(), changes, "{op:?}: {r:?}");
    }
    // and nothing happened
    let mut s = Sim::new("errors");
    s.poll(0.0);
    assert!(wait(&mut s, 1.0, Op::WifiDisconnect).0.is_err() && wait(&mut s, 2.0, Op::VmStop { vm: vm("pixelos") }).0.is_err());
    assert_eq!(of::<WifiStatus>(wait(&mut s, 3.0, Op::WifiStatus).0).state, "connected");
    assert!(of::<VmList>(wait(&mut s, 9.0, Op::VmList).0).vms[0].running);
}

#[test]
fn slow_takes_three_seconds_for_everything() {
    let mut s = Sim::new("slow");
    s.poll(0.0);
    let t = s.request(Op::BrightnessSet { percent: 10 });
    assert_eq!(answer(&s.poll(1.0), t), None);
    assert_eq!(answer(&s.poll(3.9), t), None);
    assert_eq!(s.host().brightness, 60, "nothing happens before");
    assert_eq!(answer(&s.poll(4.0), t), Some(Ok(json!(10))));
}
