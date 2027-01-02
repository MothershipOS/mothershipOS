//! The simulated reading of the phone itself ([`crate::sample`]): counters that only grow, at a pace that swings.

use std::sync::Arc;

use mship_core::device::{Cluster, cluster_label};

use super::Sim;
use crate::gauge::{DEEP, Digest, Gauges, SLOW};
use crate::sample::{self, Jiffies, Memory, Process, Reading, Want};

/// 2027-01-02 12:00 UTC
const UNIX: f64 = 1_798_891_200.0;
/// It knows what comes: measured this far ahead (s), so that nobody has to wake it 30 times a second.
const AHEAD: f64 = 0.6;
const CORES: &[&str] = &["A55", "A77", "A77"];

/// How much of something has gone by at `t`, when `base + swing * sin(t / period + phase)` goes by in a second.
fn gone(t: f64, base: f64, swing: f64, period: f64, phase: f64) -> u64 {
    (base * t + swing * period * (phase.cos() - (t / period + phase).cos())).max(0.0) as u64
}

/// Between 0 and 1, slowly.
fn swing(t: f64, period: f64) -> f64 {
    ((t / period).sin() + 1.0) / 2.0
}

/// 0..1, different for each slot and each `n`: what makes a curve look measured.
fn noise(slot: u32, n: u32) -> f32 {
    let x = (slot.wrapping_mul(0x9e37_79b9) ^ n.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0xc2b2_ae35);
    ((x ^ (x >> 15)) >> 8) as f32 / (1 << 24) as f32
}

/// What is being measured.
pub(super) struct Measured {
    g: Arc<Gauges>,
    graphs: bool,
    digest: Digest,
    /// until when: (fast, slow)
    until: (f64, f64),
    /// when temperatures and processes are read again
    deep: f64,
}

impl Measured {
    pub fn new(g: Arc<Gauges>, graphs: bool, now: f64) -> Measured {
        Measured { g, graphs, digest: Digest::default(), until: (now, now), deep: now }
    }

    pub fn of(&self) -> &Arc<Gauges> {
        &self.g
    }

    /// Nobody measured while no graph was seen.
    pub fn seen(mut self, graphs: bool, now: f64) -> Measured {
        if graphs && !self.graphs {
            self.until.0 = self.until.0.max(now);
        }
        self.graphs = graphs;
        self
    }
}

impl Sim {
    /// Fill the curves up to now, and a little more.
    pub(super) fn measure(&mut self, now: f64) {
        let Some(mut m) = self.measured.take() else { return };
        let g = m.g.clone();
        while m.until.1 <= now + AHEAD {
            let mut r = self.reading_at(Want::All, m.until.1);
            if m.until.1 < m.deep {
                (r.processes, r.temps) = Default::default();
            } else {
                m.deep = m.until.1 + DEEP - SLOW / 2.0;
            }
            m.digest.take(&g, m.until.1, r);
            m.until.1 += SLOW;
        }
        let vm = g.vm.as_ref().map(|id| self.vms.iter().position(|v| v.id == *id && v.running && !v.asleep));
        let counted = !self.old && !self.down;
        if m.graphs {
            g.count(if counted { 30.0 } else { 0.0 }, if self.vms.iter().any(|v| v.running) { 240_000_000 } else { 0 });
        }
        while m.graphs && m.until.0 <= now + AHEAD {
            let t = m.until.0;
            m.until.0 += g.cpu.step();
            let slot = g.cpu.at(t) as u32;
            // work comes in heaps
            let heap = |n: u32, period: f64| ((t / period + n as f64).sin().max(0.0) as f32).powi(3) * (0.6 + 0.4 * noise(slot / 4, n));
            let (cpu, gpu) = match vm {
                None => (16.0 + 46.0 * heap(1, 1.3) + 7.0 * noise(slot, 1), 7.0 + 58.0 * heap(2, 0.9) + 4.0 * noise(slot, 2)),
                Some(Some(i)) => {
                    let n = 7 + i as u32;
                    (24.0 + 120.0 * heap(n, 1.1) + 12.0 * noise(slot, n), 4.0 + 44.0 * heap(n + 1, 0.9) + 3.0 * noise(slot, n + 1))
                }
                Some(None) => (0.0, 0.0),
            };
            g.cpu.push(t, cpu);
            if counted {
                g.gpu.push(t, gpu);
            }
            // not every slot of ours is one of its
            let memory = self.memory_at(t);
            g.memory.push(t, memory.total_kb.saturating_sub(memory.available_kb) as f32);
        }
        self.measured = Some(m);
    }

    fn memory_at(&self, t: f64) -> Memory {
        let vm_kb: u64 = self.vms.iter().filter(|v| v.running).map(|v| if v.asleep { 300_000 } else { 900_000 }).sum();
        let available = 5_900_000u64.saturating_sub(vm_kb) + (500_000.0 * swing(t, 11.0)) as u64;
        Memory { total_kb: 7_968_000, available_kb: available, swap_total_kb: 4_194_304, swap_free_kb: 3_900_000 }
    }

    pub(super) fn reading(&self, want: Want) -> Reading {
        self.reading_at(want, self.now)
    }

    fn reading_at(&self, want: Want, t: f64) -> Reading {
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
                Jiffies { cpu: Some(i), busy, total: (t * 100.0) as u64, waiting: 0 }
            })
            .collect();
        let all = Jiffies { cpu: None, busy: each.iter().map(|j| j.busy).sum(), total: each.iter().map(|j| j.total).sum(), waiting: 0 };
        let swing = |period: f64| swing(t, period);
        let running = self.vms.iter().filter(|v| v.running);
        let memory = self.memory_at(t);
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
