//! The phone's own: battery, screen and sleep, brightness, CPU, SSH, the host status and the counters, by the rules and
//! with the words of mship-host.

use std::collections::BTreeMap;

use mship_core::api::{Op, Topic};
use mship_core::status::*;
use mship_core::vmdata::VMS;
use serde_json::{Value, json};

use super::{Do, SHOWN_S, Sim, to};

/// s for one percent of battery
const DRAIN_S: f64 = 120.0;
const CHARGE_S: f64 = 30.0;
/// how often mothershipd reads what moves by itself
pub(super) const READ_S: f64 = 4.0;
/// (policy, its cores, frequencies in kHz)
const CLUSTERS: &[(&str, &str, &[u64])] = &[
    ("policy0", "0 1 2 3", &[300_000, 691_200, 1_171_200, 1_516_800, 1_804_800]),
    ("policy4", "4 5 6", &[710_400, 1_056_000, 1_478_400, 1_862_400, 2_419_200]),
    ("policy7", "7", &[844_800, 1_401_600, 1_900_800, 2_304_000, 2_745_600, 3_091_200]),
];
const GOVERNORS: &[&str] = &["conservative", "ondemand", "userspace", "powersave", "performance", "schedutil"];

#[derive(Debug)]
struct Battery {
    there: bool,
    /// % at `since`
    percent: u32,
    since: f64,
    plugged: bool,
    conf: BatteryConf,
}

impl Battery {
    fn limit(&self) -> u32 {
        self.conf.end_threshold
    }

    fn charges(&self, percent: u32) -> bool {
        self.plugged && self.conf.charging && percent < self.limit()
    }

    fn percent(&self, t: f64) -> u32 {
        let gone = (t - self.since).max(0.0);
        if !self.plugged {
            self.percent.saturating_sub((gone / DRAIN_S) as u32)
        } else if self.charges(self.percent) {
            (self.percent + (gone / CHARGE_S) as u32).min(self.limit())
        } else {
            self.percent // it runs from the charger
        }
    }

    /// What follows counts from here.
    fn mark(&mut self, t: f64) {
        (self.percent, self.since) = (self.percent(t), t);
    }

    fn due(&self, now: f64) -> Option<f64> {
        let p = self.percent(now);
        let moves = if self.plugged { self.charges(p) } else { p > 0 };
        let step = if self.plugged { CHARGE_S } else { DRAIN_S };
        (self.there && moves).then(|| self.since + (((now - self.since) / step).floor() + 1.0) * step)
    }
}

#[derive(Debug)]
struct Policy {
    governor: String,
    max: u64,
}

#[derive(Debug)]
pub(super) struct Phone {
    battery: Battery,
    power: PowerConf,
    pub(super) screen_on: bool,
    /// the wake gestures of the touchscreen
    gestures: bool,
    brightness: u32,
    ssh: SshConf,
    keys: BTreeMap<String, Vec<String>>,
    profile: String,
    limit: Option<f64>,
    policies: Vec<Policy>,
    /// scene `states`: too warm, and held below its caps
    hot: bool,
}

impl Phone {
    pub(super) fn new(bare: bool, hot: bool) -> Phone {
        let mut p = Phone {
            battery: Battery { there: !bare, percent: 76, since: 0.0, plugged: false, conf: BatteryConf::default() },
            power: PowerConf::default(),
            screen_on: true,
            gestures: !bare,
            brightness: 60,
            ssh: SshConf::default(),
            keys: BTreeMap::from([("root".into(), vec![]), ("mship".into(), vec!["user@laptop".into()])]),
            profile: String::new(),
            limit: None,
            policies: vec![],
            hot,
        };
        p.set_profile("balanced");
        p
    }

    pub(super) fn set_battery(&mut self, t: f64, percent: u32, plugged: bool) {
        (self.battery.percent, self.battery.since, self.battery.plugged) = (percent, t, plugged);
    }

    pub(super) fn plug(&mut self, t: f64, on: bool) {
        self.battery.mark(t);
        self.battery.plugged = on;
    }

    pub(super) fn battery_due(&self, now: f64) -> Option<f64> {
        self.battery.due(now)
    }

    fn battery_status(&self, now: f64) -> BatteryStatus {
        let b = &self.battery;
        if !b.there {
            return BatteryStatus { present: false, ..Default::default() };
        }
        let percent = b.percent(now);
        let status = match (b.plugged, b.charges(percent)) {
            (false, _) => "Discharging",
            (true, true) => "Charging",
            (true, false) if percent == 100 => "Full",
            (true, false) => "Not charging",
        };
        let voltage = 3.6 + 0.8 * f64::from(percent) / 100.0;
        let current = match status {
            "Charging" => 1850.0,
            "Discharging" => -420.0,
            _ => 0.0,
        };
        BatteryStatus {
            present: true,
            capacity: Some(percent.into()),
            status: Some(status.into()),
            health: Some("Good".into()),
            voltage,
            current,
            power: voltage * current / 1000.0,
            temp: if b.plugged { 33.5 } else { 31.0 },
            full_design_mah: 5000,
            end_threshold: Some(b.limit().into()),
            behaviour: Some(if b.conf.charging { "auto" } else { "inhibit-charge" }.into()),
            charger: Some(Charger {
                online: b.plugged,
                kind: Some(if b.plugged { "PD" } else { "Unknown" }.into()),
                input_limit_ma: if b.plugged { 3000 } else { 0 },
                voltage: if b.plugged { 9.0 } else { 0.0 },
                charge_current_ma: if status == "Charging" { 3000 } else { 0 },
                charge_type: Some(if status == "Charging" { "Fast" } else { "N/A" }.into()),
            }),
            conf: b.conf.clone(),
        }
    }

    fn set_profile(&mut self, name: &str) -> bool {
        let fastest = CLUSTERS.iter().filter_map(|c| c.2.last()).max().copied().unwrap_or(0);
        let at_most = |f: &[u64], khz: u64| f.iter().copied().rfind(|f| *f <= khz).unwrap_or(f[0]);
        let (governor, limit) = match name {
            "cool" => ("conservative", Some(70.0)),
            "balanced" => ("schedutil", Some(80.0)),
            "performance" => ("performance", None),
            _ => return false,
        };
        self.policies = CLUSTERS
            .iter()
            .map(|&(policy, _, f)| {
                let top = f[f.len() - 1];
                let max = match name {
                    "cool" => at_most(f, fastest / 2),
                    "balanced" if policy == "policy7" => at_most(f, top * 92 / 100),
                    _ => top,
                };
                Policy { governor: governor.into(), max }
            })
            .collect();
        (self.profile, self.limit) = (name.into(), limit);
        true
    }

    /// `at`: which reading; the numbers move from one to the next
    fn cpu(&self, at: u64) -> CpuStatus {
        let swing = |i: usize| ((at as f64 / 2.0 + i as f64).sin() + 1.0) / 2.0;
        let base = if self.hot { 79.0 } else { 38.0 };
        let mut temps: BTreeMap<String, f64> = (0..8).map(|i| (format!("cpu{i}-thermal"), (base + 7.0 * swing(i) + i as f64 / 4.0).round())).collect();
        temps.extend([("gpu-top-thermal", 8), ("gpu-bottom-thermal", 9)].map(|(z, i)| (z.to_string(), (base - 2.0 + 5.0 * swing(i)).round())));
        let hottest = temps.values().copied().reduce(f64::max);
        let throttled = self.hot && self.limit.is_some();
        let policies = CLUSTERS.iter().zip(&self.policies).enumerate().map(|(i, (&(policy, cpus, f), p))| {
            // the guard holds the big cores two steps down
            let mut reached: Vec<u64> = f.iter().copied().filter(|f| *f <= p.max).collect();
            if throttled && i > 0 {
                reached.truncate(reached.len().saturating_sub(2).max(1));
            }
            let max = reached.last().copied().unwrap_or(f[0]);
            let cur = match p.governor.as_str() {
                "performance" => max,
                "powersave" => f[0],
                _ => reached.get((swing(i) * (reached.len() as f64 - 1.0)).round() as usize).copied().unwrap_or(f[0]),
            };
            CpuPolicy {
                policy: policy.into(),
                cpus: cpus.into(),
                governor: p.governor.clone(),
                governors: GOVERNORS.iter().map(|g| g.to_string()).collect(),
                cur,
                max,
                set_max: Some(p.max),
                hw_min: f[0],
                hw_max: f[f.len() - 1],
                freqs: f.to_vec(),
            }
        });
        CpuStatus { profile: Some(self.profile.clone()), policies: policies.collect(), temps, hottest, limit: self.limit, throttled }
    }
}

/// An OpenSSH public key line, as mship-host takes it.
fn valid_key(key: &str) -> bool {
    let mut words = key.splitn(3, ' ');
    let (kind, data) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let known = ["ssh-ed25519", "ssh-rsa", "ssh-dss"].contains(&kind) || kind.starts_with("ecdsa-sha2-") || kind.starts_with("sk-");
    known && !data.is_empty() && data.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c)) && !key.contains('\n')
}

fn truthy(v: &str) -> bool {
    matches!(v, "on" | "yes" | "true" | "1")
}

impl Sim {
    fn addresses(&self) -> Vec<String> {
        if !self.phone.ssh.enabled {
            return vec![];
        }
        let mut a = vec!["10.42.0.2 (USB)".to_string()];
        if let Some(ip) = self.wifi_status().ip.filter(|_| self.phone.ssh.listen == "all") {
            a.push(format!("{ip} (Wi-Fi)"));
        }
        a
    }

    fn ssh_status(&self) -> SshStatus {
        let print = |kind: &str, sum: &str| format!("{kind} SHA256:{}", sum.repeat(43 / sum.len() + 1).chars().take(43).collect::<String>());
        SshStatus {
            conf: self.phone.ssh.clone(),
            active: self.phone.ssh.enabled,
            keys: self.phone.keys.clone(),
            hostkeys: vec![print("ECDSA", "ExampleHostKey1/"), print("ED25519", "ExampleHostKey2+"), print("RSA", "ExampleHostKey3/")],
            addresses: self.addresses(),
        }
    }

    pub(super) fn host(&self) -> HostStatus {
        HostStatus {
            wifi: self.wifi_status(),
            owners: BTreeMap::from([("wifi".to_string(), self.wifi.owner.clone())]),
            cpu: self.phone.cpu(0),
            brightness: self.phone.brightness,
            battery: self.phone.battery_status(self.now),
            ssh: SshSummary {
                enabled: self.phone.ssh.enabled,
                active: self.phone.ssh.enabled,
                listen: self.phone.ssh.listen.clone(),
                addresses: self.addresses(),
            },
        }
    }

    /// Topic `cpu` as it is read now.
    pub(super) fn cpu(&self) -> CpuStatus {
        self.phone.cpu((self.now / READ_S) as u64)
    }

    /// When the next reading of topic `cpu` is due.
    pub(super) fn cpu_due(&self) -> Option<f64> {
        (self.seen && self.subscribed.contains(&Topic::Cpu)).then(|| ((self.now / READ_S).floor() + 1.0) * READ_S)
    }

    fn resources(&self) -> Resources {
        let t = self.now;
        // a slow swing between 0 and 1, different for each VM
        let swing = |i: usize| ((t / 7.0 + i as f64).sin() + 1.0) / 2.0;
        let vms: Vec<_> = self
            .vms
            .iter()
            .enumerate()
            .filter(|(_, v)| v.running)
            .map(|(i, v)| VmResources {
                dir: format!("{VMS}/{}", v.id),
                name: v.name().into(),
                ticks: if v.asleep { 1000 } else { (t * (8.0 + 2.0 * i as f64) + 40.0 * swing(i)) as u64 },
                pss_kb: 900_000 + 300_000 * i as u64 + (60_000.0 * swing(i)) as u64,
                gpu_ns: if v.asleep { 0 } else { (t * 5e7 + 2e7 * swing(i)) as u64 },
            })
            .collect();
        let gpu = vms.iter().map(|v| v.gpu_ns).sum::<u64>() + (t * 2e7) as u64;
        Resources { t, gpu_ns: gpu, venus_hz: if vms.is_empty() { 0 } else { 240_000_000 }, vms }
    }

    fn power_status(&self) -> PowerStatus {
        let p = &self.phone;
        let hold: Vec<&str> = [(!p.power.sleep).then_some("sleep disabled in Settings"), p.screen_on.then_some("screen on")].into_iter().flatten().collect();
        PowerStatus {
            conf: p.power.clone(),
            screen: if p.screen_on { "on" } else { "off" }.into(),
            sleepd: if hold.is_empty() { "sleep allowed".into() } else { format!("sleep blocked: mothershipOS: {}", hold.join(", ")) },
            suspends: 3,
            wake_gestures: p.gestures.then(|| "double-tap".to_string()).into_iter().collect(),
        }
    }

    fn set_screen(&mut self, on: bool) {
        self.phone.screen_on = on;
        if !on {
            self.screen_off();
            // a PC has no power key to bring it back with
            self.plan(self.now + SHOWN_S, Do::ScreenOn);
        }
    }

    pub(super) fn phone_op(&mut self, op: Op) -> Result<Value, String> {
        let done = || Ok(json!({}));
        match op {
            Op::BatteryStatus => to(self.phone.battery_status(self.now)),
            Op::BatterySet { key, value } => {
                let b = &mut self.phone.battery;
                b.mark(self.now);
                let mut conf = b.conf.clone();
                match key.as_str() {
                    "end_threshold" => match value.parse::<u32>() {
                        Ok(v) if (50..=100).contains(&v) => conf.end_threshold = v,
                        _ => return Err("charge limit must be 50-100 %".into()),
                    },
                    "charging" => conf.charging = truthy(&value),
                    _ => return Err(format!("unknown battery setting {key}")),
                }
                if !b.there {
                    return Err("no battery with charge control".into());
                }
                b.conf = conf;
                to(self.phone.battery_status(self.now))
            }
            Op::BrightnessSet { percent } => {
                self.phone.brightness = percent.clamp(1, 100);
                to(self.phone.brightness)
            }
            Op::ScreenStatus => to(self.phone.screen_on),
            Op::ScreenSet { on } => {
                self.set_screen(on);
                to(())
            }
            Op::ScreenToggle => {
                let on = !self.phone.screen_on;
                self.set_screen(on);
                to(on)
            }
            Op::PowerStatus => to(self.power_status()),
            Op::PowerSet { key, value } => {
                let num = || value.parse::<i64>().map(|v| v.max(0) as u64).map_err(|_| format!("{key}: not a number"));
                let c = &mut self.phone.power;
                match key.as_str() {
                    "screen_timeout" => c.screen_timeout = num()?,
                    "sleep_delay" => c.sleep_delay = num()?,
                    "sleep" => c.sleep = truthy(&value),
                    "stay_awake_usb" => c.stay_awake_usb = truthy(&value),
                    "double_tap_wake" => c.double_tap_wake = truthy(&value),
                    _ => return Err(format!("unknown power setting {key}")),
                }
                to(self.power_status())
            }
            Op::SshStatus => to(self.ssh_status()),
            Op::SshSet { key, value } => {
                let c = &mut self.phone.ssh;
                match key.as_str() {
                    "listen" if matches!(value.as_str(), "usb" | "all") => c.listen = value,
                    "listen" => return Err("listen must be usb or all".into()),
                    "enabled" => c.enabled = truthy(&value),
                    "password-auth" => c.password_auth = truthy(&value),
                    "root-login" => c.root_login = truthy(&value),
                    _ => return Err(format!("unknown ssh setting {key}")),
                }
                to(self.ssh_status())
            }
            // the password is looked at and forgotten
            Op::SshPasswd { user, password } => match () {
                _ if !self.phone.keys.contains_key(&user) => Err("user must be mship or root".into()),
                _ if password.chars().count() < 4 => Err("password too short".into()),
                _ => to(()),
            },
            Op::SshAddKey { user, key } => {
                let Some(keys) = self.phone.keys.get_mut(&user) else { return Err("user must be mship or root".into()) };
                let key = key.trim();
                if !valid_key(key) {
                    return Err("not an OpenSSH public key".into());
                }
                let words: Vec<&str> = key.split_whitespace().collect();
                keys.push(if words.len() > 2 { words[words.len() - 1].into() } else { words[0].chars().take(16).collect() });
                to(self.ssh_status())
            }
            Op::CpuStatus => to(self.cpu()),
            Op::CpuGuard => {
                let c = self.cpu();
                let caps = c.policies.iter().map(|p| (p.policy.clone(), p.max)).collect();
                to(GuardState { limit: c.limit, hottest: c.hottest.unwrap_or(0.0), throttled: c.throttled, caps })
            }
            Op::CpuProfile { name } => {
                if !self.phone.set_profile(&name) {
                    return Err(format!("unknown profile {name}"));
                }
                to(self.cpu())
            }
            Op::CpuSet { policy, governor, max_khz } => {
                let Some(i) = CLUSTERS.iter().position(|c| c.0 == policy) else { return Err(format!("no {policy}")) };
                let f = CLUSTERS[i].2;
                let p = &mut self.phone.policies[i];
                if GOVERNORS.contains(&governor.as_str()) {
                    p.governor = governor; // the kernel keeps the old one for a name it doesn't know
                }
                p.max = max_khz.clamp(f[0], f[f.len() - 1]);
                self.phone.profile = "custom".into();
                to(self.cpu())
            }
            Op::Resources => to(self.resources()),
            Op::PowerOff | Op::Reboot => {
                self.stop_all();
                done()
            }
            _ => Err("not a request about the phone".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{Daemon, Incoming};
    use crate::sim::answers::{ask, of};

    fn battery(s: &mut Sim, now: f64) -> BatteryStatus {
        of(ask(s, now, Op::BatteryStatus).unwrap())
    }

    #[test]
    fn a_charge_limit_stops_the_charging_there() {
        let mut s = Sim::new("3").battery(78, true);
        let set = |key: &str, value: &str| Op::BatterySet { key: key.into(), value: value.into() };
        assert!(ask(&mut s, 0.0, set("end_threshold", "80")).unwrap().is_ok());
        assert_eq!(ask(&mut s, 0.0, set("end_threshold", "20")).unwrap(), Err("charge limit must be 50-100 %".into()));
        let b = battery(&mut s, 1000.0);
        assert_eq!((b.capacity, b.status.as_deref(), b.conf.end_threshold), (Some(80), Some("Not charging"), 80));
        assert!(ask(&mut s, 1000.0, set("end_threshold", "100")).unwrap().is_ok());
        assert_eq!(battery(&mut s, 1000.0 + CHARGE_S).capacity, Some(81));
        let b: BatteryStatus = of(ask(&mut s, 1030.0, set("charging", "off")).unwrap());
        assert_eq!((b.status.as_deref(), b.behaviour.as_deref()), (Some("Not charging"), Some("inhibit-charge")));
        assert!(!battery(&mut Sim::new("bare"), 0.0).present);
        assert!(ask(&mut Sim::new("bare"), 0.0, set("charging", "off")).unwrap().is_err());
    }

    #[test]
    fn the_cpu_topic_moves_only_while_someone_subscribes() {
        let mut s = Sim::new("3");
        s.seen(true);
        s.poll(0.0);
        assert!(s.poll(8.0).iter().all(|i| !matches!(i, Incoming::Topic(Topic::Cpu, _))));
        s.request(Op::Subscribe { topics: vec![Topic::Cpu] });
        let first: Vec<CpuStatus> = s.poll(9.0).into_iter().filter_map(|i| match i {
            Incoming::Topic(Topic::Cpu, v) => serde_json::from_value(v).ok(),
            _ => None,
        }).collect();
        assert_eq!((first.len(), s.due()), (1, Some(12.0)));
        let next = s.poll(12.0);
        assert!(next.iter().any(|i| matches!(i, Incoming::Topic(Topic::Cpu, v) if v["temps"] != serde_json::to_value(&first[0].temps).unwrap())));
        s.request(Op::Unsubscribe { topics: vec![Topic::Cpu] });
        s.poll(13.0);
        assert!(s.cpu_due().is_none() && s.poll(30.0).iter().all(|i| !matches!(i, Incoming::Topic(Topic::Cpu, _))));
    }

    #[test]
    fn settings_show_in_the_next_status() {
        let mut s = Sim::new("3");
        s.poll(0.0);
        let c: CpuStatus = of(ask(&mut s, 1.0, Op::CpuProfile { name: "cool".into() }).unwrap());
        assert_eq!((c.profile.as_deref(), c.limit, c.policies[2].max), (Some("cool"), Some(70.0), 1_401_600));
        assert!(ask(&mut s, 1.0, Op::CpuSet { policy: "policy4".into(), governor: "performance".into(), max_khz: 1_478_400 }).unwrap().is_ok());
        let c: CpuStatus = of(ask(&mut s, 2.0, Op::CpuStatus).unwrap());
        assert_eq!((c.profile.as_deref(), c.policies[1].cur), (Some("custom"), 1_478_400));

        let set = |key: &str, value: &str| Op::SshSet { key: key.into(), value: value.into() };
        assert!(ask(&mut s, 3.0, set("listen", "usb")).unwrap().is_ok());
        assert_eq!(of::<SshStatus>(ask(&mut s, 3.0, Op::SshStatus).unwrap()).addresses, ["10.42.0.2 (USB)"]);
        let add = |key: &str| Op::SshAddKey { user: "mship".into(), key: key.into() };
        assert_eq!(ask(&mut s, 4.0, add("hello")).unwrap(), Err("not an OpenSSH public key".into()));
        let st: SshStatus = of(ask(&mut s, 4.0, add("ssh-ed25519 AAAAExample tablet")).unwrap());
        assert_eq!(st.keys["mship"], ["user@laptop", "tablet"]);
        assert_eq!(ask(&mut s, 4.0, Op::SshPasswd { user: "mship".into(), password: "abc".into() }).unwrap(), Err("password too short".into()));

        let t: PowerStatus = of(ask(&mut s, 5.0, Op::PowerSet { key: "screen_timeout".into(), value: "300".into() }).unwrap());
        assert_eq!(t.conf.screen_timeout, 300);
        assert!(ask(&mut s, 6.0, Op::ScreenSet { on: false }).unwrap().is_ok());
        assert_eq!(of::<PowerStatus>(ask(&mut s, 6.0, Op::PowerStatus).unwrap()).screen, "off");
        s.poll(6.0 + SHOWN_S);
        assert!(of::<bool>(ask(&mut s, 10.0, Op::ScreenStatus).unwrap()));
        assert_eq!(of::<u32>(ask(&mut s, 10.0, Op::BrightnessSet { percent: 250 }).unwrap()), 100);
        assert_eq!(s.host().brightness, 100);
    }
}
