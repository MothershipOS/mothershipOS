//! The simulated reading of the phone itself ([`crate::sample`]): counters that only grow, at a pace that swings.

use mship_core::device::{Cluster, cluster_label};

use super::Sim;
use crate::sample::{self, Jiffies, Memory, Process, Reading, Want};

/// 2027-01-02 12:00 UTC
const UNIX: f64 = 1_798_891_200.0;
const CORES: &[&str] = &["A55", "A77", "A77"];

/// How much of something has gone by at `t`, when `base + swing * sin(t / period + phase)` goes by in a second.
fn gone(t: f64, base: f64, swing: f64, period: f64, phase: f64) -> u64 {
    (base * t + swing * period * (phase.cos() - (t / period + phase).cos())).max(0.0) as u64
}

impl Sim {
    pub(super) fn reading(&self, want: Want) -> Reading {
        let t = self.now;
        let unix = UNIX + t;
        if want == Want::Time {
            return Reading { t, unix, ..Reading::default() };
        }
        let cpu = self.cpu();
        let cpus = |list: &str| list.split_whitespace().filter_map(|c| c.parse().ok()).collect::<Vec<u32>>();
        let core = |i: usize| CORES.get(i).copied().unwrap_or("core");
        let found: Vec<Cluster> = cpu
            .policies
            .iter()
            .enumerate()
            .map(|(i, p)| Cluster { policy: p.policy.clone(), cpus: cpus(&p.cpus), core: core(i).into(), freqs: p.freqs.clone() })
            .collect();
        let clusters = found.iter().zip(&cpu.policies).enumerate().map(|(i, (c, p))| sample::Cluster {
            policy: c.policy.clone(),
            cpus: c.cpus.clone(),
            label: cluster_label(&found, i),
            short: if i == 2 { "prime".into() } else { c.core.clone() },
            khz: p.cur,
        });
        // 100 ticks a second
        let each: Vec<Jiffies> = (0..8u32)
            .map(|i| {
                let busy = gone(t, 30.0 - 2.5 * f64::from(i), 9.0, 5.0 + f64::from(i % 3), f64::from(i) * 1.7);
                Jiffies { cpu: Some(i), busy, total: (t * 100.0) as u64 }
            })
            .collect();
        let all = Jiffies { cpu: None, busy: each.iter().map(|j| j.busy).sum(), total: each.iter().map(|j| j.total).sum() };
        let swing = |period: f64| ((t / period).sin() + 1.0) / 2.0;
        let running = self.vms.iter().filter(|v| v.running);
        let vm_kb: u64 = running.clone().map(|v| if v.asleep { 300_000 } else { 900_000 }).sum();
        let available = 5_900_000u64.saturating_sub(vm_kb) + (500_000.0 * swing(11.0)) as u64;
        let memory = Memory { total_kb: 7_968_000, available_kb: available, swap_total_kb: 4_194_304, swap_free_kb: 3_900_000 };
        let battery = self.host().battery;
        let power = battery.present.then(|| {
            let watts = battery.power.abs() as f32 * (0.8 + 0.4 * swing(6.0) as f32);
            sample::Power { watts, charging: battery.current > 0.0 }
        });
        let warm = cpu.temps.values().copied().reduce(f64::max).unwrap_or(40.0);
        let mut temps = cpu.temps.clone();
        temps.insert("video-thermal".into(), warm - 4.0);
        if battery.present {
            temps.insert("battery".into(), battery.temp);
        }
        let own = [(1, "systemd", 0.1), (402, "mothershipd", 1.2), (415, "NetworkManager", 0.4), (433, "pipewire", 2.5)];
        let more = [(470, "mship-audio", 1.8), (512, "mship-home", 6.0), (88, "kworker/u16:2", 0.7)];
        let vmms = running.enumerate().map(|(i, v)| {
            let name = if v.id == "pixelos" { "crosvm".into() } else { format!("crosvm {}", v.id) };
            (900 + i as u32, name, if v.asleep { 0.0 } else { 34.0 / (i + 1) as f64 })
        });
        let fixed = own.into_iter().chain(more).map(|(pid, name, load)| (pid, name.to_string(), load));
        let processes = fixed.chain(vmms).map(|(pid, name, load)| {
            let ticks = gone(t, load, load * 0.5, 4.0, f64::from(pid));
            Process { pid, name, ticks }
        });
        Reading {
            t,
            unix,
            cpus: [all].into_iter().chain(each).collect(),
            clusters: clusters.collect(),
            memory,
            gpu_name: "Adreno 650".into(),
            gpu_hz: if swing(9.0) > 0.6 { 400_000_000 } else { 257_000_000 },
            power,
            temps,
            net: (gone(t, 180_000.0, 170_000.0, 7.0, 0.3), gone(t, 22_000.0, 20_000.0, 5.0, 2.0)),
            disk: (gone(t, 600_000.0, 590_000.0, 9.0, 4.0), gone(t, 250_000.0, 240_000.0, 4.0, 1.0)),
            ticks_per_s: 100,
            processes: processes.collect(),
        }
    }
}
