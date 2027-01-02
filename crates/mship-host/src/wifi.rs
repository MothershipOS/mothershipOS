//! The phone's Wi-Fi (NetworkManager), and lending its uplink to a VM as shared internet.

use std::collections::BTreeMap;
use std::path::Path;

use mship_core::status::{WifiNetwork, WifiStatus};

use crate::util::{Result, fail, load_value, run, save_json};

/// The phone's Wi-Fi station (mship_core::device::wifi_iface; "wlan0" when none is there yet).
pub fn iface() -> String {
    mship_core::device::wifi_iface().unwrap_or_else(|| "wlan0".into())
}
const OWNERS: &str = "/run/mothership/owners.json";

/// Split one `nmcli -t` line (':' separated, '\:' and '\\' escaped).
pub fn nm_split(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    fields.last_mut().unwrap().push(n);
                }
            }
            ':' => fields.push(String::new()),
            c => fields.last_mut().unwrap().push(c),
        }
    }
    fields
}

// ---------------------------------------------------------------- hardware owners
/// {device: "host" | "vm:<vm dir>"}
pub fn owners() -> BTreeMap<String, String> {
    let mut o: BTreeMap<String, String> = load_value(OWNERS)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    o.entry("wifi".into()).or_insert_with(|| "host".into());
    o
}

/// "host" | the VM's name as the user sees it
pub fn owner_name(owner: &str) -> String {
    match owner.strip_prefix("vm:") {
        None => owner.to_string(),
        Some(d) => {
            let conf = load_value(Path::new(d).join("vm.json")).unwrap_or_default();
            let id = Path::new(d).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            mship_core::vmconf::shown_name(Path::new("/"), &id, conf["name"].as_str())
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OwnerChange {
    pub device: String,
    pub owner: String,
    pub owner_name: String,
    pub previous: String,
}

/// Who uses a device; today only "wifi" (the uplink as a VM's shared internet: mship-net records it here).
pub fn owner_set(dev: &str, owner: &str) -> Result<OwnerChange> {
    if dev != "wifi" {
        return fail(format!("unknown device {dev}"));
    }
    let vm_ok = owner.strip_prefix("vm:").is_some_and(|d| Path::new(d).join("vm.json").is_file());
    if owner != "host" && !vm_ok {
        return fail("owner must be host or vm:<vm dir>");
    }
    let mut o = owners();
    let previous = o.insert(dev.into(), owner.into()).unwrap_or_else(|| "host".into());
    // older builds released the interface for a VM: make sure mothershipOS manages it
    run("nmcli", &["device", "set", &iface(), "managed", "yes"]);
    save_json(OWNERS, &o)?;
    Ok(OwnerChange { device: dev.into(), owner: owner.into(), owner_name: owner_name(owner), previous })
}

fn require_host() -> Result<()> {
    let o = owners();
    if o["wifi"] != "host" {
        return fail(format!("Wi-Fi is lent to {}; take it back first", owner_name(&o["wifi"])));
    }
    Ok(())
}

// ---------------------------------------------------------------- status and control
fn after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let i = text.find(key)? + key.len();
    text[i..].split_whitespace().next()
}

pub fn status() -> WifiStatus {
    let o = owners();
    let mut st = WifiStatus {
        radio: run("nmcli", &["-t", "radio", "wifi"]).stdout.trim() == "enabled",
        owner: o["wifi"].clone(),
        owner_name: owner_name(&o["wifi"]),
        present: Path::new("/sys/class/net").join(iface()).exists(),
        state: "unavailable".into(),
        ..Default::default()
    };
    for line in run("nmcli", &["-t", "-f", "DEVICE,STATE,CONNECTION", "device"]).stdout.lines() {
        let f = nm_split(line);
        if f.first().map(String::as_str) == Some(iface().as_str()) && f.len() >= 3 {
            st.state = f[1].clone();
            st.ssid = (!f[2].is_empty()).then(|| f[2].clone());
        }
    }
    if st.state == "connected" {
        st.ip = run("nmcli", &["-t", "-f", "IP4.ADDRESS", "device", "show", &iface()])
            .stdout
            .lines()
            .next()
            .and_then(|l| nm_split(l).get(1).map(|a| a.split('/').next().unwrap_or_default().to_string()));
        let link = run("iw", &["dev", &iface(), "link"]).stdout;
        st.signal = after(&link, "signal: ").and_then(|s| s.parse().ok());
        st.freq = after(&link, "freq: ").and_then(|s| s.parse().ok());
    }
    for line in run("nmcli", &["-t", "-f", "NAME,TYPE", "connection", "show"]).stdout.lines() {
        let f = nm_split(line);
        if f.get(1).map(String::as_str) == Some("802-11-wireless") {
            st.saved.push(f[0].clone());
        }
    }
    st
}

fn band(freq: &str) -> &'static str {
    match freq.chars().next() {
        Some('5') => "5 GHz",
        Some('6') => "6 GHz",
        _ => "2.4 GHz",
    }
}

/// Visible networks, one per SSID (the connected one, else the strongest), connected first, then by signal.
pub fn scan() -> Result<Vec<WifiNetwork>> {
    require_host()?;
    let out = run("nmcli", &["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY,FREQ", "device", "wifi", "list", "ifname", &iface(),
                              "--rescan", "yes"]).stdout;
    Ok(best_networks(&out, &status().saved))
}

/// `nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY,FREQ device wifi list` -> the network list. Pure.
pub fn best_networks(nmcli: &str, saved: &[String]) -> Vec<WifiNetwork> {
    let mut best: BTreeMap<String, WifiNetwork> = BTreeMap::new();
    for line in nmcli.lines() {
        let f = nm_split(line);
        if f.len() < 5 || f[1].is_empty() {
            continue;
        }
        let n = WifiNetwork {
            ssid: f[1].clone(),
            signal: f[2].parse().unwrap_or(0),
            security: if f[3] == "--" { String::new() } else { f[3].clone() },
            band: band(&f[4]).into(),
            active: f[0] == "*",
            saved: saved.contains(&f[1]),
        };
        let keep = best.get(&n.ssid).is_none_or(|b| n.active || (n.signal > b.signal && !b.active));
        if keep {
            best.insert(n.ssid.clone(), n);
        }
    }
    let mut nets: Vec<WifiNetwork> = best.into_values().collect();
    nets.sort_by_key(|n| (!n.active, -n.signal));
    nets
}

/// Connect to a network; `password` empty = a saved or open one.
pub fn connect(ssid: &str, password: &str) -> Result<WifiStatus> {
    require_host()?;
    let saved = status().saved.iter().any(|s| s == ssid);
    let by_profile = saved && password.is_empty();
    let o = if by_profile {
        run("nmcli", &["-w", "30", "connection", "up", "id", ssid])
    } else {
        if saved {
            run("nmcli", &["connection", "delete", "id", ssid]);
        }
        let ifc = iface();
        let mut args = vec!["-w", "30", "device", "wifi", "connect", ssid, "ifname", &ifc];
        if !password.is_empty() {
            args.extend(["password", password]);
        }
        run("nmcli", &args)
    };
    if !o.ok() {
        // what nmcli made for this attempt would count as saved, with the password that didn't work
        if !by_profile {
            run("nmcli", &["connection", "delete", "id", ssid]);
        }
        return fail(connect_error(&o.message()));
    }
    Ok(status())
}

/// Why `nmcli` couldn't connect, as a sentence for the screen (its last line is often only a hint). Pure.
fn connect_error(output: &str) -> String {
    if output.contains("Secrets were required") || output.contains("psk: property is invalid") || output.contains("wep-key") {
        return "Wrong password?".into();
    }
    let reason = output.lines().find_map(|l| l.trim().strip_prefix("Error: "));
    match reason {
        Some(r) if r.contains("No network with SSID") => "Can't find that network".into(),
        Some(r) => {
            let r = r.strip_prefix("Connection activation failed: ").unwrap_or(r);
            // "(5) IP configuration could not be reserved …"
            let r = r.split_once(") ").filter(|(n, _)| n.starts_with('(')).map_or(r, |(_, rest)| rest);
            let r = r.trim().trim_end_matches('.');
            if r.is_empty() { "Can't connect".into() } else { format!("Can't connect: {r}") }
        }
        None => "Can't connect".into(),
    }
}

pub fn disconnect() -> Result<WifiStatus> {
    require_host()?;
    run("nmcli", &["device", "disconnect", &iface()]);
    Ok(status())
}

pub fn forget(ssid: &str) -> WifiStatus {
    run("nmcli", &["connection", "delete", "id", ssid]);
    status()
}

pub fn radio(on: bool) -> Result<WifiStatus> {
    require_host()?;
    run("nmcli", &["radio", "wifi", if on { "on" } else { "off" }]);
    Ok(status())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_escapes() {
        assert_eq!(nm_split(r"wlp1s0:connected:My\:Net"), ["wlp1s0", "connected", "My:Net"]);
        assert_eq!(nm_split(r"a\\:b"), [r"a\", "b"]);
        assert_eq!(nm_split(":x:"), ["", "x", ""]);
    }

    #[test]
    fn a_failed_connect_says_why_in_a_sentence() {
        let hint = "\nHint: use 'journalctl -xe NM_CONNECTION=0000 + NM_DEVICE=wlan0' to get more details.";
        let secrets = format!("Error: Connection activation failed: (7) Secrets were required, but not provided.{hint}");
        assert_eq!(connect_error(&secrets), "Wrong password?");
        assert_eq!(connect_error("Error: 802-11-wireless-security.psk: property is invalid."), "Wrong password?");
        assert_eq!(connect_error("Error: No network with SSID 'Home' found."), "Can't find that network");
        let ip = format!("Error: Connection activation failed: (5) IP configuration could not be reserved.{hint}");
        assert_eq!(connect_error(&ip), "Can't connect: IP configuration could not be reserved");
        assert_eq!(connect_error(hint), "Can't connect");
        assert_eq!(connect_error(""), "Can't connect");
    }

    #[test]
    fn networks_best_per_ssid() {
        let out = " :Home:60:WPA2:2412 MHz\n*:Home:40:WPA2:5180 MHz\n :Cafe:80:--:2437 MHz\n :Home:90:WPA2:5200 MHz\n :::\n";
        let nets = best_networks(out, &["Cafe".into()]);
        assert_eq!(nets.len(), 2);
        assert_eq!((nets[0].ssid.as_str(), nets[0].signal, nets[0].active), ("Home", 40, true)); // connected wins
        assert_eq!(nets[0].band, "5 GHz");
        assert_eq!((nets[1].ssid.as_str(), nets[1].security.as_str(), nets[1].saved), ("Cafe", "", true));
    }
}
