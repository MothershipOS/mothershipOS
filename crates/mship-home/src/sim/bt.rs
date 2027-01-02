//! The simulated Bluetooth: `bt.*`, with what mship-host's bt.rs makes of bluetoothctl. Its agent has no keyboard and no
//! display, so the API never shows a code: a device that wants one fails to pair.

use mship_core::api::Op;
use mship_core::status::{BtDevice, BtFound, BtStatus};
use serde_json::Value;

use super::{Do, Sim, to};
use crate::daemon::Ticket;

const SCAN_S: f64 = 10.0;
const PAIR_S: f64 = 3.0;
const CONNECT_S: f64 = 2.0;
const AUTH: &str = "org.bluez.Error.AuthenticationFailed";
const UNREACHABLE: &str = "org.bluez.Error.ConnectionAttemptFailed";
const FAILED: &str = "org.bluez.Error.Failed";

/// How a device takes a pairing or a connect.
#[derive(Debug, Clone, Copy, PartialEq)]
enum How {
    Fine,
    /// it wants a code entered
    Code,
    /// out of range, or switched off
    Gone,
}

#[derive(Debug, Clone)]
struct Dev {
    mac: String,
    /// None: it says no name, and BlueZ shows its address
    name: Option<String>,
    icon: &'static str,
    paired: bool,
    connected: bool,
    rssi: i32,
    how: How,
}

#[derive(Debug, Clone)]
pub(super) enum Later {
    Scanned(Ticket),
    Paired(Ticket, String),
    Connected(Ticket, String),
}

#[derive(Debug)]
pub(super) struct Bt {
    /// the phone has a controller
    there: bool,
    powered: bool,
    discoverable: bool,
    devices: Vec<Dev>,
}

fn mac(i: usize) -> String {
    format!("02:00:00:00:00:{i:02X}")
}

impl Bt {
    pub(super) fn new(bare: bool, many: bool) -> Bt {
        let dev = |i, name: Option<&str>, icon, paired, connected, rssi, how| Dev { mac: mac(i), name: name.map(String::from), icon, paired, connected, rssi, how };
        let mut devices = vec![
            dev(0x10, Some("Pocket Buds"), "audio-headset", true, true, -48, How::Fine),
            dev(0x11, Some("Desk Keyboard"), "input-keyboard", true, false, -61, How::Fine),
            dev(0x12, Some("Old Speaker"), "audio-card", true, false, -88, How::Gone),
            dev(0x20, Some("Living room speaker"), "audio-card", false, false, -55, How::Fine),
            dev(0x21, Some("Car Kit"), "audio-card", false, false, -67, How::Code),
            dev(0x22, Some("Travel Mouse"), "input-mouse", false, false, -71, How::Fine),
            dev(0x23, None, "", false, false, -59, How::Fine),
            dev(0x24, Some("Fitness band"), "phone", false, false, -80, How::Gone),
            dev(0x25, Some("Kitchen-TV with a name that goes on and on"), "video-display", false, false, -74, How::Fine),
            dev(0x26, Some("Zoë’s Kopfhörer"), "audio-headset", false, false, -63, How::Fine),
        ];
        if many {
            devices.extend((devices.len()..30).map(|i| {
                let name = format!("Gadget {:02}", i + 1);
                dev(0x40 + i, (i % 5 != 0).then_some(name.as_str()), "", false, false, -40 - (i as i32 * 17) % 55, How::Fine)
            }));
        }
        Bt { there: !bare, powered: true, discoverable: false, devices }
    }

    fn dev(&mut self, mac: &str) -> Option<&mut Dev> {
        self.devices.iter_mut().find(|d| d.mac == mac)
    }

    /// `lent`: a VM has the controller, and mothershipOS has none
    pub(super) fn status(&self, lent: bool) -> BtStatus {
        if !self.there || lent {
            return BtStatus::default();
        }
        let yes = |b: bool| Some(if b { "yes" } else { "no" }.to_string());
        let paired = self.devices.iter().filter(|d| d.paired).map(|d| BtDevice {
            mac: d.mac.clone(),
            name: d.name.clone(),
            alias: d.name.clone(),
            icon: (!d.icon.is_empty()).then(|| d.icon.into()),
            paired: yes(true),
            bonded: yes(true),
            trusted: yes(true),
            connected: yes(d.connected),
            rssi: None,
        });
        BtStatus {
            present: true,
            powered: yes(self.powered),
            discoverable: yes(self.discoverable),
            pairable: yes(self.discoverable),
            name: Some("mothershipOS".into()),
            alias: Some("mothershipOS".into()),
            address: Some(mac(1)),
            paired: paired.collect(),
        }
    }

    /// Not paired, named ones first, then by signal.
    fn found(&self) -> Vec<BtFound> {
        let mut found: Vec<BtFound> = self
            .devices
            .iter()
            .filter(|d| !d.paired && self.powered)
            .map(|d| BtFound {
                mac: d.mac.clone(),
                name: d.name.clone().unwrap_or_else(|| d.mac.replace(':', "-")),
                named: d.name.is_some(),
                rssi: Some(d.rssi),
            })
            .collect();
        found.sort_by_key(|d| (!d.named, -d.rssi.unwrap_or(-999)));
        found
    }
}

fn valid(mac: &str) -> Result<String, String> {
    let m = mac.to_uppercase();
    let ok = m.split(':').count() == 6 && m.split(':').all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
    if ok { Ok(m) } else { Err("bad Bluetooth address".into()) }
}

impl Sim {
    pub(super) fn bt_status(&self) -> BtStatus {
        self.bt.status(self.lent("bluetooth"))
    }

    fn bt_there(&self) -> bool {
        self.bt.there && !self.lent("bluetooth")
    }

    pub(super) fn bt_later(&mut self, what: Later) {
        match what {
            Later::Scanned(t) => {
                let found = if self.bt_there() { self.bt.found() } else { vec![] };
                self.answer(t, to(found));
            }
            Later::Paired(t, mac) => {
                let there = self.bt_there() && self.bt.powered;
                let r = match self.bt.dev(&mac) {
                    _ if !there => Err("org.bluez.Error.NotReady".to_string()),
                    None => Err("pairing failed".into()),
                    Some(d) => match d.how {
                        _ if d.paired => Ok(()),
                        How::Fine => {
                            (d.paired, d.connected) = (true, true);
                            Ok(())
                        }
                        How::Code => Err(AUTH.into()),
                        How::Gone => Err(UNREACHABLE.into()),
                    },
                };
                let r = r.and_then(|()| to(self.bt_status()));
                self.answer(t, r);
            }
            Later::Connected(t, mac) => {
                let there = self.bt_there() && self.bt.powered;
                let r = match self.bt.dev(&mac) {
                    Some(d) if there && d.how != How::Gone => {
                        d.connected = true;
                        Ok(())
                    }
                    Some(_) => Err(FAILED.to_string()),
                    None => Err("connect failed".into()),
                };
                let r = r.and_then(|()| to(self.bt_status()));
                self.answer(t, r);
            }
        }
    }

    /// None: it answers later.
    pub(super) fn bt_op(&mut self, t: Ticket, op: Op) -> Option<Result<Value, String>> {
        let there = self.bt_there();
        let later = |s: &mut Sim, mac: &str, takes: f64, what: fn(Ticket, String) -> Later| match valid(mac) {
            Ok(mac) => {
                s.plan(s.now + takes, Do::Bt(what(t, mac)));
                None
            }
            Err(e) => Some(Err(e)),
        };
        Some(match op {
            Op::BtStatus => to(self.bt_status()),
            Op::BtPower { on } => {
                if there {
                    self.bt.powered = on;
                    if !on {
                        self.bt.discoverable = false;
                        self.bt.devices.iter_mut().for_each(|d| d.connected = false);
                    }
                }
                to(self.bt_status())
            }
            Op::BtDiscoverable { on } => {
                if there && self.bt.powered {
                    self.bt.discoverable = on;
                }
                to(self.bt_status())
            }
            Op::BtScan => {
                self.plan(self.now + SCAN_S, Do::Bt(Later::Scanned(t)));
                return None;
            }
            Op::BtPair { mac } => {
                // one that wants a code, or isn't there, takes longer to say no
                let slow = self.bt.devices.iter().any(|d| d.mac.eq_ignore_ascii_case(&mac) && d.how != How::Fine);
                return later(self, &mac, if slow { PAIR_S + 2.0 } else { PAIR_S }, Later::Paired);
            }
            Op::BtConnect { mac } => return later(self, &mac, CONNECT_S, Later::Connected),
            // mothershipd refuses neither, whatever the device is
            Op::BtDisconnect { mac } => valid(&mac).and_then(|mac| {
                if let Some(d) = self.bt.dev(&mac) {
                    d.connected = false;
                }
                to(self.bt_status())
            }),
            Op::BtRemove { mac } => valid(&mac).and_then(|mac| {
                if let Some(d) = self.bt.dev(&mac) {
                    (d.paired, d.connected) = (false, false);
                }
                to(self.bt_status())
            }),
            _ => Err("not a Bluetooth request".into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::answers::{ask, of, wait};

    fn status(s: &mut Sim) -> BtStatus {
        of(ask(s, 30.0, Op::BtStatus).unwrap())
    }

    fn device(st: &BtStatus, name: &str) -> Option<BtDevice> {
        st.paired.iter().find(|d| d.name.as_deref() == Some(name)).cloned()
    }

    #[test]
    fn a_scan_takes_ten_seconds_and_names_come_first() {
        let mut s = Sim::new("3");
        let (r, at) = wait(&mut s, 1.0, Op::BtScan);
        let found: Vec<BtFound> = of(r);
        assert!(at >= 11.0 && found.len() == 7 && found[0].name == "Living room speaker");
        assert!(!found[found.len() - 1].named && found.iter().all(|d| d.mac.starts_with("02:00:")));
        assert_eq!(of::<Vec<BtFound>>(wait(&mut Sim::new("many"), 0.0, Op::BtScan).0).len(), 27);
    }

    #[test]
    fn pairing_connecting_and_removing_show_in_the_status() {
        let mut s = Sim::new("3");
        let pair = |i| Op::BtPair { mac: mac(i) };
        assert!(wait(&mut s, 1.0, pair(0x20)).0.is_ok());
        assert_eq!(device(&status(&mut s), "Living room speaker").unwrap().connected.as_deref(), Some("yes"));
        assert_eq!(wait(&mut s, 40.0, pair(0x21)).0, Err(AUTH.into()));
        assert_eq!(wait(&mut s, 50.0, pair(0x24)).0, Err(UNREACHABLE.into()));
        assert_eq!(wait(&mut s, 60.0, Op::BtConnect { mac: mac(0x12) }).0, Err(FAILED.into()));
        assert_eq!(wait(&mut s, 60.0, Op::BtConnect { mac: "x".into() }).0, Err("bad Bluetooth address".into()));
        assert!(wait(&mut s, 70.0, Op::BtConnect { mac: mac(0x11) }).0.is_ok());
        assert!(ask(&mut s, 80.0, Op::BtDisconnect { mac: mac(0x11) }).unwrap().is_ok());
        assert_eq!(device(&status(&mut s), "Desk Keyboard").unwrap().connected.as_deref(), Some("no"));
        assert!(ask(&mut s, 81.0, Op::BtRemove { mac: mac(0x11) }).unwrap().is_ok());
        assert!(device(&status(&mut s), "Desk Keyboard").is_none());
        assert!(ask(&mut s, 82.0, Op::BtDiscoverable { on: true }).unwrap().is_ok());
        assert_eq!(status(&mut s).discoverable.as_deref(), Some("yes"));
        let off: BtStatus = of(ask(&mut s, 83.0, Op::BtPower { on: false }).unwrap());
        assert!(off.powered.as_deref() == Some("no") && off.paired.iter().all(|d| d.connected.as_deref() == Some("no")));
        assert!(of::<Vec<BtFound>>(wait(&mut s, 90.0, Op::BtScan).0).is_empty());
        assert!(!of::<BtStatus>(ask(&mut Sim::new("bare"), 0.0, Op::BtStatus).unwrap()).present);
    }
}
