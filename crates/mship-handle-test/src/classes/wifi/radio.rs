//! The host's view of the radio: what it can do, what it hears, its own connection, and the band interfaces' wiring.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::classes::net_shared::util::{sh, until};

/// One of the radio's valid interface combinations.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Combination {
    /// how many interfaces may be stations
    pub stations: u32,
    pub channels: u32,
}

/// `iw phy <phy> info`, "valid interface combinations".
pub fn combinations(info: &str) -> Vec<Combination> {
    let Some((_, rest)) = info.split_once("valid interface combinations:") else { return vec![] };
    // the block's lines are indented deeper than its heading, with an empty line between two combinations; each starts with "* "
    let block: String = rest.lines().skip(1).filter(|l| !l.trim().is_empty()).take_while(|l| l.starts_with("\t\t")).map(|l| format!("{} ", l.trim())).collect();
    let number = |s: &str, key: &str| -> u32 {
        s.split_once(key).and_then(|(_, r)| r.trim_start().trim_start_matches("<=").trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()).unwrap_or(0)
    };
    block.split("* ").filter(|c| c.contains("#{"))
        .map(|c| {
            let stations = c.split("#{").skip(1)
                .filter_map(|l| l.split_once('}'))
                .filter(|(types, _)| types.split(',').any(|t| t.trim() == "managed"))
                .map(|(_, r)| number(r, ""))
                .max().unwrap_or(0);
            Combination { stations: stations.min(number(c, "total")), channels: number(c, "#channels").max(1) }
        })
        .collect()
}

/// The band a frequency belongs to, as the handles name them.
pub fn band(mhz: u32) -> &'static str {
    match mhz {
        0..3000 => "2g",
        3000..5950 => "5g",
        _ => "6g",
    }
}

/// band -> enabled channels in MHz (`iw phy <phy> channels`)
pub fn channels(text: &str) -> BTreeMap<&'static str, BTreeSet<u32>> {
    let mut m = BTreeMap::<_, BTreeSet<u32>>::new();
    for l in text.lines().map(str::trim).filter(|l| l.starts_with("* ") && l.contains("MHz") && !l.contains("disabled")) {
        if let Some(f) = l.split_whitespace().nth(1).and_then(|f| f.parse::<f64>().ok()) {
            m.entry(band(f as u32)).or_default().insert(f as u32);
        }
    }
    m
}

/// `iw dev <if> scan [dump]`: BSSID -> MHz
pub fn heard(text: &str) -> BTreeMap<String, u32> {
    let (mut m, mut bss) = (BTreeMap::new(), String::new());
    for l in text.lines() {
        if let Some(b) = l.strip_prefix("BSS ") {
            bss = b.chars().take(17).collect::<String>().to_lowercase();
        } else if let Some(f) = l.trim().strip_prefix("freq: ").and_then(|f| f.trim().parse::<f64>().ok()) {
            m.insert(bss.clone(), f as u32);
        }
    }
    m
}

/// The band interface and the VM's card, joined or not.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wiring {
    pub tap_up: bool,
    pub iface_up: bool,
    pub tap_to_iface: bool,
    pub iface_to_tap: bool,
    /// packets the tap's redirect has taken
    pub redirected: u64,
}

impl Wiring {
    pub fn joined(&self) -> bool {
        self.tap_up && self.iface_up && self.tap_to_iface && self.iface_to_tap
    }

    pub fn apart(&self) -> bool {
        !(self.tap_up || self.iface_up || self.tap_to_iface || self.iface_to_tap)
    }
}

/// (redirects to `to`, packets) of `tc -s filter show dev <x> ingress`
pub fn redirect(text: &str, to: &str) -> (bool, u64) {
    let on = text.lines().any(|l| l.contains("mirred") && l.to_lowercase().contains("egress redirect") && l.contains(&format!("device {to})")));
    let n = text.lines().find_map(|l| l.trim().strip_prefix("Sent ")?.split_whitespace().nth(2)?.parse().ok()).unwrap_or(0);
    (on, n)
}

pub struct Phone {
    pub iface: String,
    phy: String,
}

impl Phone {
    pub fn new() -> Option<Self> {
        let iface = mship_core::device::wifi_iface()?;
        let phy = std::fs::read_to_string(format!("/sys/class/net/{iface}/phy80211/name")).ok()?.trim().to_string();
        Some(Self { iface, phy })
    }
}

fn up(dev: &str) -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{dev}/flags")).is_ok_and(|f| u32::from_str_radix(f.trim().trim_start_matches("0x"), 16).unwrap_or(0) & 1 != 0)
}

impl super::Radio for Phone {
    fn combinations(&mut self) -> Result<Vec<Combination>, String> {
        sh("iw", &["phy", &self.phy, "info"]).map(|t| combinations(&t))
    }

    fn channels(&mut self) -> Result<BTreeMap<&'static str, BTreeSet<u32>>, String> {
        sh("iw", &["phy", &self.phy, "channels"]).map(|t| channels(&t))
    }

    /// A passive scan of the host's own station (it sends nothing); when the driver is busy, what the host heard last.
    fn hear(&mut self, mhz: &BTreeSet<u32>) -> Result<BTreeMap<String, u32>, String> {
        let freqs: Vec<String> = mhz.iter().map(u32::to_string).collect();
        let args: Vec<&str> = ["15", "iw", "dev", &self.iface, "scan", "freq"].into_iter().chain(freqs.iter().map(String::as_str)).chain(["passive"]).collect();
        let mut all = sh("timeout", &args).map(|t| heard(&t)).unwrap_or_default();
        if all.is_empty() {
            all = heard(&sh("iw", &["dev", &self.iface, "scan", "dump"])?);
        }
        all.retain(|_, f| mhz.contains(f));
        Ok(all)
    }

    fn connection(&mut self) -> Option<String> {
        let t = sh("iw", &["dev", &self.iface, "link"]).ok()?;
        t.lines().any(|l| l.starts_with("Connected to")).then(|| t.lines().find_map(|l| l.trim().strip_prefix("SSID: ")).unwrap_or("").to_string())
    }

    fn reconnect(&mut self, wait: Duration) -> bool {
        // NetworkManager's own choice among the networks the user saved; nothing is configured
        let _ = sh("timeout", &["20", "nmcli", "device", "connect", &self.iface]);
        until(wait, || self.connection().is_some())
    }

    fn wiring(&mut self, tap: &str, iface: &str) -> Wiring {
        let show = |d: &str| sh("tc", &["-s", "filter", "show", "dev", d, "ingress"]).unwrap_or_default();
        let (tap_to_iface, redirected) = redirect(&show(tap), iface);
        Wiring { tap_up: up(tap), iface_up: up(iface), tap_to_iface, iface_to_tap: redirect(&show(iface), tap).0, redirected }
    }

    fn own_mac(&mut self) -> String {
        self.mac(&self.iface.clone())
    }

    fn mac(&mut self, iface: &str) -> String {
        std::fs::read_to_string(format!("/sys/class/net/{iface}/address")).unwrap_or_default().trim().to_string()
    }

    fn sniff(&mut self, tap: &str) -> Box<dyn FnMut(&[u8], Duration) -> usize> {
        let fd = packet_socket(tap);
        Box::new(move |payload, limit| {
            use std::os::fd::AsRawFd;
            let Some(fd) = &fd else { return 0 };
            let (end, mut n, mut b) = (Instant::now() + limit, 0, [0u8; 2048]);
            loop {
                let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
                let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                if left <= 0 || unsafe { libc::poll(&mut p, 1, left) } <= 0 {
                    return n;
                }
                let k = unsafe { libc::recv(fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0) }.max(0) as usize;
                n += b[..k].windows(payload.len()).any(|w| w == payload) as usize;
            }
        })
    }

    fn bridge(&mut self, socket: &str) -> Result<serde_json::Value, String> {
        let r = mship_core::ctl::request(socket, "status", Duration::from_secs(3)).map_err(|e| format!("{socket}: {e}"))?;
        serde_json::from_str(&r).map_err(|e| format!("{r}: {e}"))
    }
}

/// Every frame on an interface (before tc takes them).
fn packet_socket(dev: &str) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    unsafe {
        let p = (libc::ETH_P_ALL as u16).to_be();
        let fd = libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, p as i32);
        if fd < 0 {
            return None;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let mut sa: libc::sockaddr_ll = std::mem::zeroed();
        sa.sll_family = libc::AF_PACKET as u16;
        sa.sll_protocol = p;
        sa.sll_ifindex = libc::if_nametoindex(std::ffi::CString::new(dev).ok()?.as_ptr()) as i32;
        (libc::bind(fd.as_raw_fd(), (&sa as *const libc::sockaddr_ll).cast(), std::mem::size_of_val(&sa) as u32) == 0).then_some(fd)
    }
}
