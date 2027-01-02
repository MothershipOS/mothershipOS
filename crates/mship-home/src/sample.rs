//! What the Performance page reads from the phone itself: what mothershipd doesn't report (the GPU's busy time and the video
//! decoder's clock it does, `resources`). [`read`] reads the files; the parsing is apart from it. A simulation gives its own
//! [`Reading`] ([`crate::daemon::Daemon::sample`]).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mship_core::device;
use serde::{Deserialize, Serialize};

/// What is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    All,
    /// only the clocks: to say how old something is
    Time,
}

/// A CPU's time counters; `cpu` None: all of them together.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Jiffies {
    pub cpu: Option<u32>,
    pub busy: u64,
    pub total: u64,
}

/// A core cluster and the clock its first core runs at.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cluster {
    /// "policy4"
    pub policy: String,
    pub cpus: Vec<u32>,
    /// "Performance cores (A77 ×3)"
    pub label: String,
    /// "A77", "prime"
    pub short: String,
    pub khz: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub total_kb: u64,
    pub available_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
}

/// What goes out of the battery, or into it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Power {
    pub watts: f32,
    pub charging: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    /// CPU time, clock ticks
    pub ticks: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    /// s on a clock that only goes forward
    pub t: f64,
    /// s since 1970
    pub unix: f64,
    pub cpus: Vec<Jiffies>,
    pub clusters: Vec<Cluster>,
    pub memory: Memory,
    pub gpu_name: String,
    pub gpu_hz: u64,
    /// None: no battery
    pub power: Option<Power>,
    /// zone type -> °C
    pub temps: BTreeMap<String, f64>,
    /// bytes received and sent over the phone's uplinks, since it started
    pub net: (u64, u64),
    /// bytes read from and written to its disks
    pub disk: (u64, u64),
    pub ticks_per_s: u64,
    pub processes: Vec<Process>,
}

// ------------------------------------------------ parsing

/// /proc/stat. Time of a guest is already in `user` and `nice`: only the first eight columns add up to the whole.
pub fn parse_stat(text: &str) -> Vec<Jiffies> {
    text.lines()
        .take_while(|l| l.starts_with("cpu"))
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let name = words.next()?;
            let v: Vec<u64> = words.take(8).filter_map(|x| x.parse().ok()).collect();
            let total: u64 = v.iter().sum();
            // idle and waiting for the disk
            let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
            Some(Jiffies { cpu: name.strip_prefix("cpu").and_then(|n| n.parse().ok()), busy: total - idle, total })
        })
        .collect()
}

/// /proc/meminfo
pub fn parse_meminfo(text: &str) -> Memory {
    let of = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok()).unwrap_or(0);
    Memory { total_kb: of("MemTotal"), available_kb: of("MemAvailable"), swap_total_kb: of("SwapTotal"), swap_free_kb: of("SwapFree") }
}

/// /proc/net/dev: (received, sent) over these interfaces together. The VMs' traffic goes out through them.
pub fn parse_net(text: &str, interfaces: &[&str]) -> (u64, u64) {
    let lines = text.lines().filter_map(|l| l.split_once(':')).filter(|(name, _)| interfaces.contains(&name.trim()));
    lines.fold((0, 0), |sum, (_, rest)| {
        let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        (sum.0 + v.first().copied().unwrap_or(0), sum.1 + v.get(8).copied().unwrap_or(0))
    })
}

/// /proc/diskstats: bytes (read, written) of the whole UFS disks (sda, not sda1).
pub fn parse_disks(text: &str) -> (u64, u64) {
    text.lines().fold((0, 0), |sum, l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() <= 9 || f[2].len() != 3 || !f[2].starts_with("sd") {
            return sum;
        }
        let bytes = |i: usize| f[i].parse::<u64>().unwrap_or(0) * 512;
        (sum.0 + bytes(5), sum.1 + bytes(9))
    })
}

/// /proc/<pid>/stat: its name and the CPU time it has had. The name may hold anything, brackets too.
pub fn parse_process(text: &str) -> Option<(String, u64)> {
    let (a, b) = (text.find('(')?, text.rfind(')')?);
    let f: Vec<&str> = text.get(b + 2..)?.split_whitespace().collect();
    let n = |i: usize| f.get(i)?.parse::<u64>().ok();
    Some((text.get(a + 1..b)?.to_string(), n(11)? + n(12)?))
}

/// The battery's power from what its driver says (µW, µA, µV; a positive current goes into it).
pub fn power_of(power_uw: Option<i64>, current_ua: Option<i64>, voltage_uv: Option<i64>) -> Power {
    let watts = match (power_uw, current_ua, voltage_uv) {
        (Some(p), ..) => p.unsigned_abs() as f64 / 1e6,
        (None, Some(i), Some(u)) => (i as f64 * u as f64).abs() / 1e12,
        _ => 0.0,
    };
    Power { watts: watts as f32, charging: current_ua.unwrap_or(0) > 0 }
}

/// The warmest zone of each kind there is, by the start of the zones' names.
pub fn warmest(temps: &BTreeMap<String, f64>) -> Vec<(&'static str, f64)> {
    let kinds = [("cpu", "CPU"), ("gpu", "GPU"), ("video", "Video"), ("battery", "Battery")];
    kinds
        .into_iter()
        .filter_map(|(start, word)| {
            let of_it = temps.iter().filter(|(zone, c)| zone.starts_with(start) && **c > -40.0 && **c < 150.0);
            of_it.map(|(_, c)| *c).reduce(f64::max).map(|c| (word, c))
        })
        .collect()
}

// ------------------------------------------------ reading

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn text(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn number(path: impl AsRef<Path>) -> Option<i64> {
    text(path).trim().parse().ok()
}

fn clusters() -> Vec<Cluster> {
    let found = device::clusters();
    let n = found.len();
    (0..n)
        .map(|i| {
            let c = &found[i];
            let prime = n >= 3 && i == n - 1 && c.cpus.len() <= 2;
            let first = c.cpus.first().copied().unwrap_or(0);
            Cluster {
                policy: c.policy.clone(),
                cpus: c.cpus.clone(),
                label: device::cluster_label(&found, i),
                short: if prime { "prime".into() } else { c.core.clone() },
                khz: number(format!("/sys/devices/system/cpu/cpu{first}/cpufreq/scaling_cur_freq")).unwrap_or(0).max(0) as u64,
            }
        })
        .collect()
}

fn temps() -> BTreeMap<String, f64> {
    let zones = std::fs::read_dir("/sys/class/thermal").into_iter().flatten().flatten();
    zones
        .filter(|z| z.file_name().to_string_lossy().starts_with("thermal_zone"))
        .filter_map(|z| Some((text(z.path().join("type")).trim().to_string(), number(z.path().join("temp"))? as f64 / 1000.0)))
        .collect()
}

fn processes() -> Vec<Process> {
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(|e| {
        let pid = e.file_name().to_str()?.parse().ok()?;
        let (name, ticks) = parse_process(&text(e.path().join("stat")))?;
        Some(Process { pid, name, ticks })
    })
    .collect()
}

/// The phone as it is now.
pub fn read(want: Want) -> Reading {
    let t = START.elapsed().as_secs_f64();
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    if want == Want::Time {
        return Reading { t, unix, ..Reading::default() };
    }
    let wifi = device::wifi_iface();
    let uplinks: Vec<&str> = wifi.iter().map(String::as_str).chain(["usb0"]).collect();
    let battery = device::power_supply("Battery");
    let power = battery.map(|b| power_of(number(b.join("power_now")), number(b.join("current_now")), number(b.join("voltage_now"))));
    Reading {
        t,
        unix,
        cpus: parse_stat(&text("/proc/stat")),
        clusters: clusters(),
        memory: parse_meminfo(&text("/proc/meminfo")),
        gpu_name: device::gpu_name(),
        gpu_hz: device::gpu_devfreq().and_then(|g| number(g.join("cur_freq"))).unwrap_or(0).max(0) as u64,
        power,
        temps: temps(),
        net: parse_net(&text("/proc/net/dev"), &uplinks),
        disk: parse_disks(&text("/proc/diskstats")),
        // SAFETY: asks the C library a constant
        ticks_per_s: unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64,
        processes: processes(),
    }
}

/// "2 January, 14:30" in the phone's time zone.
pub fn local_date(unix: u64) -> String {
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let secs = unix as libc::time_t;
    // SAFETY: `tm` is all numbers and a pointer that isn't read; localtime_r fills it or returns null
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return String::new();
    }
    let month = MONTHS.get(tm.tm_mon as usize).copied().unwrap_or("");
    format!("{} {month}, {:02}:{:02}", tm.tm_mday, tm.tm_hour, tm.tm_min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_processor_counters_of_all_and_of_each_core() {
        let v = parse_stat("cpu  100 0 50 800 50 0 0 0 40 0\ncpu0 60 0 20 400 20 0 0 0 30 0\ncpu3 40 0 30 400 30 0 0 0 10 0\nintr 12345\n");
        assert_eq!(v[0], Jiffies { cpu: None, busy: 150, total: 1000 }, "the guest's time is in `user` already");
        assert_eq!(v[1], Jiffies { cpu: Some(0), busy: 80, total: 500 });
        assert_eq!((v.len(), v[2].cpu), (3, Some(3)), "a core that is off has no line");
        assert!(parse_stat("").is_empty());
    }

    #[test]
    fn memory_and_swap() {
        let m = parse_meminfo("MemTotal:        7968000 kB\nMemFree:          100 kB\nMemAvailable:    3600000 kB\nSwapTotal:       4194304 kB\nSwapFree:        4000000 kB\n");
        assert_eq!(m, Memory { total_kb: 7_968_000, available_kb: 3_600_000, swap_total_kb: 4_194_304, swap_free_kb: 4_000_000 });
        assert_eq!(parse_meminfo("nonsense"), Memory::default());
    }

    #[test]
    fn only_the_uplinks_and_whole_disks_are_counted() {
        let net = "Inter-|   Receive |  Transmit\n face |bytes packets|bytes\n    lo: 9 1 0 0 0 0 0 0 9 1 0 0 0 0 0 0\n wlan0: 1000 5 0 0 0 0 0 0 200 3 0 0 0 0 0 0\n  usb0: 10 1 0 0 0 0 0 0 20 1 0 0 0 0 0 0\nmshnet0: 500 1 0 0 0 0 0 0 500 1 0 0 0 0 0 0\n";
        assert_eq!(parse_net(net, &["wlan0", "usb0"]), (1010, 220));
        let disks = "   8  0 sda 100 0 10 0 50 0 4 0 0 0 0\n   8  1 sda1 100 0 10 0 50 0 4 0 0 0 0\n   8 16 sdb 1 0 2 0 1 0 6 0 0 0 0\n 253  0 dm-0 1 0 99 0 1 0 99 0 0 0 0\n";
        assert_eq!(parse_disks(disks), (12 * 512, 10 * 512));
    }

    #[test]
    fn a_process_name_with_brackets_and_spaces() {
        let stat = "812 (Web (content) 2) S 1 812 812 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 1 0 100 0 0";
        assert_eq!(parse_process(stat), Some(("Web (content) 2".into(), 300)));
        assert_eq!(parse_process("812 (x) S 1"), None);
    }

    #[test]
    fn power_out_of_the_battery_and_into_it() {
        assert_eq!(power_of(Some(-1_900_000), Some(-450_000), None), Power { watts: 1.9, charging: false });
        assert_eq!(power_of(None, Some(1_000_000), Some(4_000_000)), Power { watts: 4.0, charging: true });
        assert_eq!(power_of(None, None, None), Power::default());
    }

    #[test]
    fn the_warmest_of_each_kind_and_no_senseless_ones() {
        let zones = [("cpu0-thermal", 41.0), ("cpu7-thermal", 55.0), ("gpu-top-thermal", 39.0), ("battery", -273.0), ("xo-therm", 99.0)];
        let temps = zones.into_iter().map(|(z, c)| (z.to_string(), c)).collect();
        assert_eq!(warmest(&temps), [("CPU", 55.0), ("GPU", 39.0)]);
    }

    #[test]
    fn a_date_has_a_day_a_month_and_a_time() {
        // 2027-01-15 12:00 UTC: January in every time zone
        let d = local_date(1_800_014_400);
        assert!(d.contains("January, ") && d.contains(':'), "{d}");
    }

    #[test]
    fn the_time_alone_reads_nothing_else() {
        let r = read(Want::Time);
        assert!(r.unix > 1.7e9 && r.cpus.is_empty() && r.processes.is_empty());
    }
}
