//! The simulated Wi-Fi: `wifi.*` and `owner.set`, by the rules and with the words of mship-host's wifi.rs and the nmcli it runs.

use mship_core::api::Op;
use mship_core::status::{WifiNetwork, WifiStatus};
use mship_core::vmdata::VMS;
use serde_json::{Value, json};

use super::{Do, Sim, to};
use crate::daemon::Ticket;

/// right for every protected network
const PASSWORD: &str = "password";
const SCAN_S: f64 = 2.0;
const AUTO_S: f64 = 3.0;
const INTERRUPTED: &str = "Connection activation failed: The base network connection was interrupted.";
const NO_SECRETS: &str = "Connection activation failed: Secrets were required, but not provided.";
/// nmcli ends a saved network's failure with this, and mothershipd passes on the last line
const HINT: &str = "Hint: use 'journalctl -xe NM_CONNECTION=00000000-0000-0000-0000-000000000001 + NM_DEVICE=wlan0' to get more details.";

/// (name, signal %, security as nmcli says it, MHz). nmcli lists no hidden network, so there is none here.
const AIR: &[(&str, i32, &str, u32)] = &[
    ("Home", 90, "WPA2", 5180),
    ("Cafe Aurora", 72, "", 2437),
    ("Ünïcödé Café Ñandú", 70, "WPA2", 2412),
    ("Office 5G", 61, "WPA2 WPA3", 5500),
    ("Rooftop", 55, "WPA3", 5955),
    ("Campus", 47, "WPA2 802.1X", 5240),
    ("Library-Guest", 44, "", 5220),
    ("日本のネットワーク", 41, "WPA2", 2447),
    ("Apartment 4B - please do not use", 38, "WPA1 WPA2", 2412),
    ("old-router", 23, "WEP", 2462),
    ("Train WiFi", 12, "", 2437),
    ("Far away", 9, "WPA2", 2472),
];

#[derive(Debug, Clone)]
struct Net {
    ssid: String,
    signal: i32,
    security: String,
    freq: u32,
}

#[derive(Debug, Clone)]
pub(super) enum Later {
    Scanned(Ticket),
    /// a connect is over: who asked, the network, how it went
    Joined(Ticket, String, Result<(), String>),
    /// NetworkManager joins a saved network by itself
    Auto,
}

#[derive(Debug)]
pub(super) struct Wifi {
    radio: bool,
    /// "host" | "vm:<vm dir>": as owners.json, the internet lent to a VM sets it
    pub(super) owner: String,
    air: Vec<Net>,
    /// (name, its saved password works)
    saved: Vec<(String, bool)>,
    connected: Option<String>,
    joining: Option<(Ticket, String)>,
}

impl Wifi {
    pub(super) fn new(offline: bool, many: bool) -> Wifi {
        let net = |ssid: String, signal, security: &str, freq| Net { ssid, signal, security: security.into(), freq };
        let mut air: Vec<Net> = AIR.iter().map(|&(s, q, k, f)| net(s.into(), q, k, f)).collect();
        if many {
            let kinds = ["WPA2", "", "WPA3", "WPA2 WPA3", "WPA2"];
            air.extend((air.len()..60).map(|i| {
                let freq = [2412, 2437, 2462, 5180, 5500, 5955][i % 6];
                net(format!("Flat {:02} network", i + 1), 5 + (i as i32 * 37) % 60, kinds[i % kinds.len()], freq)
            }));
        }
        if offline {
            air.clear();
        }
        let saved = ["Home", "Office 5G", "Cabin"].map(|s| (s.to_string(), true)).to_vec();
        Wifi { radio: true, owner: "host".into(), connected: (!offline).then(|| "Home".into()), air, saved, joining: None }
    }

    fn net(&self, ssid: &str) -> Option<&Net> {
        self.air.iter().find(|n| self.radio && n.ssid == ssid)
    }

    fn saved(&self, ssid: &str) -> Option<bool> {
        self.saved.iter().find(|s| s.0 == ssid).map(|s| s.1)
    }

    fn save(&mut self, ssid: &str, works: bool) {
        self.saved.retain(|s| s.0 != ssid);
        self.saved.push((ssid.into(), works));
    }

    fn networks(&self) -> Vec<WifiNetwork> {
        let mut list: Vec<WifiNetwork> = self
            .air
            .iter()
            .filter(|_| self.radio)
            .map(|n| WifiNetwork {
                ssid: n.ssid.clone(),
                signal: n.signal,
                security: n.security.clone(),
                band: match n.freq / 1000 {
                    2 => "2.4 GHz",
                    5 if n.freq >= 5925 => "6 GHz",
                    _ => "5 GHz",
                }
                .into(),
                active: self.connected.as_ref() == Some(&n.ssid),
                saved: self.saved(&n.ssid).is_some(),
            })
            .collect();
        list.sort_by_key(|n| (!n.active, -n.signal));
        list
    }

    /// `owner_name`: the VM's name when one has the uplink
    pub(super) fn status(&self, owner_name: String) -> WifiStatus {
        let state = match (&self.joining, &self.connected) {
            _ if !self.radio => "unavailable",
            (Some(_), _) => "connecting (configuring)",
            (_, Some(_)) => "connected",
            _ => "disconnected",
        };
        let on = self.connected.as_ref().filter(|_| self.joining.is_none()).and_then(|s| self.net(s));
        WifiStatus {
            radio: self.radio,
            owner: self.owner.clone(),
            owner_name,
            present: true,
            state: state.into(),
            ssid: self.joining.as_ref().map(|j| j.1.clone()).or_else(|| self.connected.clone()),
            ip: on.map(|n| format!("192.0.2.{}", if n.ssid == "Home" { 23 } else { 100 + n.signal })),
            signal: on.map(|n| n.signal / 2 - 100),
            freq: on.map(|n| n.freq.into()),
            saved: self.saved.iter().map(|s| s.0.clone()).collect(),
        }
    }
}

impl Sim {
    /// "host" | the VM's name, as mship-host's owner_name
    fn owner_name(&self, owner: &str) -> String {
        match owner.strip_prefix("vm:") {
            None => owner.into(),
            Some(d) => {
                let id = d.rsplit('/').next().unwrap_or(d);
                self.vms.iter().find(|v| v.id == id).map_or(id, |v| v.name()).into()
            }
        }
    }

    pub(super) fn wifi_status(&self) -> WifiStatus {
        self.wifi.status(self.owner_name(&self.wifi.owner))
    }

    fn require_host(&self) -> Result<(), String> {
        match self.wifi.owner.as_str() {
            "host" => Ok(()),
            o => Err(format!("Wi-Fi is lent to {}; take it back first", self.owner_name(o))),
        }
    }

    /// A connect that is still at work gives way to what comes now.
    fn interrupt(&mut self) {
        if let Some((t, _)) = self.wifi.joining.take() {
            self.answer(t, Err(INTERRUPTED.into()));
        }
    }

    fn join(&mut self, t: Ticket, ssid: String, password: String) {
        if let Err(e) = self.require_host() {
            return self.answer(t, Err(e));
        }
        self.interrupt();
        let open = |n: &Net| n.security.is_empty();
        let secured = self.wifi.net(&ssid).map(|n| !open(n));
        // how long it takes, and how it ends
        let (takes, how) = match (self.wifi.saved(&ssid), password.as_str()) {
            (Some(works), "") => match secured {
                Some(_) if works => (2.0, Ok(())),
                _ => (4.0, Err(HINT.to_string())),
            },
            (saved, password) => {
                if saved.is_some() {
                    self.wifi.saved.retain(|s| s.0 != ssid);
                }
                match secured {
                    None => (1.0, Err(format!("No network with SSID '{ssid}' found."))),
                    Some(false) => (2.0, Ok(())),
                    Some(true) if !password.is_empty() && password.len() < 8 => {
                        return self.answer(t, Err("802-11-wireless-security.psk: property is invalid.".into()));
                    }
                    Some(true) => {
                        // nmcli keeps the new connection, whatever its password was worth
                        self.wifi.save(&ssid, password == PASSWORD);
                        if password == PASSWORD { (3.0, Ok(())) } else { (4.0, Err(NO_SECRETS.to_string())) }
                    }
                }
            }
        };
        self.wifi.connected = None;
        self.wifi.joining = Some((t, ssid.clone()));
        self.plan(self.now + takes, Do::Wifi(Later::Joined(t, ssid, how)));
    }

    pub(super) fn wifi_later(&mut self, what: Later) {
        match what {
            Later::Scanned(t) => {
                let r = self.require_host().and_then(|()| to(self.wifi.networks()));
                self.answer(t, r);
            }
            Later::Joined(t, ssid, how) => {
                if self.wifi.joining.as_ref().is_none_or(|j| j.0 != t) {
                    return; // something else came in between, and it has its answer
                }
                self.wifi.joining = None;
                let r = how.and_then(|()| {
                    self.wifi.save(&ssid, true);
                    self.wifi.connected = Some(ssid);
                    to(self.wifi_status())
                });
                self.answer(t, r);
            }
            Later::Auto => {
                if self.wifi.radio && self.wifi.connected.is_none() && self.wifi.joining.is_none() {
                    let best = self.wifi.networks().into_iter().find(|n| self.wifi.saved(&n.ssid) == Some(true));
                    self.wifi.connected = best.map(|n| n.ssid);
                }
            }
        }
    }

    /// None: it answers later.
    pub(super) fn wifi_op(&mut self, t: Ticket, op: Op) -> Option<Result<Value, String>> {
        Some(match op {
            Op::WifiStatus => to(self.wifi_status()),
            Op::WifiScan => match self.require_host() {
                Ok(()) => {
                    self.plan(self.now + SCAN_S, Do::Wifi(Later::Scanned(t)));
                    return None;
                }
                Err(e) => Err(e),
            },
            Op::WifiConnect { ssid, password } => {
                self.join(t, ssid, password);
                return None;
            }
            Op::WifiDisconnect => self.require_host().and_then(|()| {
                self.interrupt();
                self.wifi.connected = None;
                to(self.wifi_status())
            }),
            Op::WifiForget { ssid } => {
                self.wifi.saved.retain(|s| s.0 != ssid);
                if self.wifi.joining.as_ref().is_some_and(|j| j.1 == ssid) {
                    self.interrupt();
                }
                if self.wifi.connected.as_ref() == Some(&ssid) {
                    self.wifi.connected = None;
                }
                to(self.wifi_status())
            }
            Op::WifiRadio { on } => self.require_host().and_then(|()| {
                if !on {
                    self.interrupt();
                    self.wifi.connected = None;
                } else if !self.wifi.radio {
                    self.plan(self.now + AUTO_S, Do::Wifi(Later::Auto));
                }
                self.wifi.radio = on;
                to(self.wifi_status())
            }),
            Op::OwnerSet { device, owner } => {
                let vm = owner.strip_prefix("vm:").and_then(|d| d.strip_prefix(VMS)).map(|d| d.trim_matches('/'));
                if device != "wifi" {
                    Err(format!("unknown device {device}"))
                } else if owner != "host" && !vm.is_some_and(|id| self.vms.iter().any(|v| v.id == id)) {
                    Err("owner must be host or vm:<vm dir>".into())
                } else {
                    let previous = std::mem::replace(&mut self.wifi.owner, owner.clone());
                    Ok(json!({"device": device, "owner": owner, "owner_name": self.owner_name(&owner), "previous": previous}))
                }
            }
            _ => Err("not a Wi-Fi request".into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;
    use crate::sim::answers::{answer, ask, of, wait};

    fn connect(ssid: &str, password: &str) -> Op {
        Op::WifiConnect { ssid: ssid.into(), password: password.into() }
    }

    fn status(s: &mut Sim, now: f64) -> WifiStatus {
        of(ask(s, now, Op::WifiStatus).unwrap())
    }

    #[test]
    fn a_scan_takes_its_time_and_lists_the_connected_one_first() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let (r, at) = wait(&mut s, 1.0, Op::WifiScan);
        let nets: Vec<WifiNetwork> = of(r);
        assert!(at >= 1.0 + SCAN_S && nets.len() == 12 && nets[0].active && nets[0].ssid == "Home" && nets[0].saved);
        assert!(nets.iter().any(|n| n.security.is_empty()) && nets.iter().any(|n| n.security.contains("WPA3")));
        let mut many = Sim::new("many");
        assert_eq!(of::<Vec<WifiNetwork>>(wait(&mut many, 0.0, Op::WifiScan).0).len(), 60);
        let mut offline = Sim::new("offline");
        assert!(of::<Vec<WifiNetwork>>(wait(&mut offline, 0.0, Op::WifiScan).0).is_empty());
        assert_eq!(status(&mut offline, 30.0).state, "disconnected");
    }

    #[test]
    fn a_wrong_password_is_told_and_the_right_one_connects() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let t = s.request(connect("Rooftop", "guessing1"));
        s.poll(1.0);
        let st = status(&mut s, 1.5);
        assert_eq!((st.state.as_str(), st.ssid.as_deref(), st.ip), ("connecting (configuring)", Some("Rooftop"), None));
        assert_eq!(answer(&s.poll(5.0), t), Some(Err(NO_SECRETS.into())));
        assert!(status(&mut s, 5.0).saved.iter().any(|n| n == "Rooftop"), "as NetworkManager keeps it");
        assert_eq!(wait(&mut s, 6.0, connect("Rooftop", "")).0, Err(HINT.into()));
        assert!(wait(&mut s, 11.0, connect("Rooftop", "short")).0.unwrap_err().ends_with("property is invalid."));
        let (r, at) = wait(&mut s, 12.0, connect("Rooftop", PASSWORD));
        assert!((14.0..=16.0).contains(&at), "{at}");
        assert_eq!(of::<WifiStatus>(r).ssid.as_deref(), Some("Rooftop"));
        assert_eq!(status(&mut s, 20.0).state, "connected");
    }

    #[test]
    fn disconnecting_forgetting_and_the_radio_show_in_the_status() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        assert_eq!(of::<WifiStatus>(ask(&mut s, 1.0, Op::WifiDisconnect).unwrap()).state, "disconnected");
        assert_eq!(of::<WifiStatus>(ask(&mut s, 1.0, Op::WifiRadio { on: false }).unwrap()).state, "unavailable");
        assert!(of::<Vec<WifiNetwork>>(wait(&mut s, 2.0, Op::WifiScan).0).is_empty());
        assert!(ask(&mut s, 5.0, Op::WifiRadio { on: true }).unwrap().is_ok());
        s.poll(5.0 + AUTO_S);
        assert_eq!(status(&mut s, 9.0).ssid.as_deref(), Some("Home"));
        let st: WifiStatus = of(ask(&mut s, 9.0, Op::WifiForget { ssid: "Home".into() }).unwrap());
        assert!(st.ssid.is_none() && !st.saved.iter().any(|n| n == "Home"));
    }

    #[test]
    fn a_connect_gives_way_to_the_next_and_lent_wifi_is_not_ours_to_change() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let first = s.request(connect("Train WiFi", ""));
        s.poll(1.0);
        let second = s.request(connect("Cafe Aurora", ""));
        assert_eq!(answer(&s.poll(1.5), first), Some(Err(INTERRUPTED.into())));
        assert!(answer(&s.poll(9.0), second).unwrap().is_ok());
        let owner = format!("vm:{VMS}/pixelos");
        assert!(ask(&mut s, 10.0, Op::OwnerSet { device: "wifi".into(), owner }).unwrap().is_ok());
        assert_eq!(status(&mut s, 10.0).owner_name, "PixelOS");
        for op in [Op::WifiScan, Op::WifiDisconnect, Op::WifiRadio { on: false }, connect("Home", "")] {
            assert_eq!(ask(&mut s, 11.0, op).unwrap(), Err("Wi-Fi is lent to PixelOS; take it back first".into()));
        }
    }
}
