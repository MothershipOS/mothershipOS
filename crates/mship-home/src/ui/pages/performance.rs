//! How busy the phone is and its CPU mode, with each cluster's governor and clock behind "Details"; and (Votes, for finding
//! faults) who wants the phone awake and how fast.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use mship_core::api::{Op, PowerState, SleepStats, Topic, Vote, VoteState};
use mship_core::status::{CpuPolicy, CpuStatus, Resources};
use mship_liquid::geom::{Color, Rect, rect, vec2};
use mship_liquid::scene::{Face, Ink};
use mship_liquid::series::Series;
use serde_json::Value;

use crate::gauge::{Busy, DEEP, Gauges, SELDOM, SLOW, Slow};
use crate::sample::{self, Cluster, Reading, Want};
use crate::ui::cards::{GAP, Moves, PAD, Row, Tail, busy, calm, card, choice, hair, heading, para, row, rows, slider};
use crate::ui::kit::{self, Act, Cx, Fx, Out, Tone, button};
use crate::ui::layout::{self, Line};
use crate::ui::page::Page;
use crate::ui::place::Place;
use crate::ui::shots::{Do, Shot};

/// the votes are asked for this often (s), as long as their page is seen
const EVERY: f64 = 2.0;
const PROFILES: &[(&str, &str)] = &[("cool", "Cool"), ("balanced", "Balanced"), ("performance", "Fast")];

fn mhz(khz: u64) -> String {
    if khz >= 1_000_000 { format!("{:.2} GHz", khz as f64 / 1e6) } else { format!("{} MHz", khz / 1000) }
}

/// Bytes a second.
fn rate(b: f64) -> String {
    match b {
        b if b < 1e3 => format!("{b:.0} B/s"),
        b if b < 1e6 => format!("{:.1} KB/s", b / 1e3),
        b if b < 1e9 => format!("{:.1} MB/s", b / 1e6),
        b => format!("{:.1} GB/s", b / 1e9),
    }
}

fn percent(p: Option<f32>) -> String {
    p.map_or("…".into(), |p| format!("{p:.0} %"))
}

/// kB as GB
fn gb(kb: u64) -> String {
    format!("{:.1}", kb as f64 / 1_048_576.0)
}

/// What stands beside the curves. It changes with every [`SLOW`], not with every measurement: it is to be read.
#[derive(Default)]
struct Shown {
    cpu: Option<f32>,
    gpu: Option<f32>,
    slow: Option<Arc<Slow>>,
}

/// A curve: what was measured, the value at its upper edge, and how far behind now it runs (s), so that the next measurement is
/// there before it is seen.
type Curve<'a> = (&'a Arc<Series>, f32, f64);

/// "cpu7-thermal" as "CPU 7": the zones of one thing together, the warmest of them; the CPU's first.
fn sensors(temps: &BTreeMap<String, f64>) -> Vec<(String, f64)> {
    let mut all: BTreeMap<(bool, String, u32), (String, f64)> = BTreeMap::new();
    for (zone, &c) in temps {
        let base = zone.split('-').next().unwrap_or(zone);
        let word = base.trim_end_matches(|c: char| c.is_ascii_digit());
        let number = &base[word.len()..];
        let name = format!("{} {number}", word.to_uppercase()).trim_end().to_string();
        let key = (word != "cpu", word.to_string(), number.parse().unwrap_or(0));
        let e = all.entry(key).or_insert((name, c));
        e.1 = e.1.max(c);
    }
    all.into_values().collect()
}

/// How far its curve runs behind: mothershipd counts at another moment than we do, and an older one only says it now and then.
pub fn gpu_behind(g: &Gauges) -> f64 {
    g.counted().map_or(SELDOM + 0.3, |hz| 3.0 * g.gpu.step().max(1.0 / hz as f64) + 0.05)
}

/// How often the GPU's work is counted, if that is less often than the CPU's.
pub fn gpu_rate(counted: Option<f32>, hz: f32) -> Option<String> {
    match counted {
        None => Some(format!("every {SELDOM:.0} s")),
        Some(n) if n < 0.8 * hz.min(30.0) => Some(format!("{n:.0} a second")),
        _ => None,
    }
}

/// What a governor does, said shortly.
fn governor_says(g: &str) -> &'static str {
    match g {
        "schedutil" => "follows the load, the usual one",
        "performance" => "always the highest clock",
        "powersave" => "always the lowest clock",
        "conservative" => "climbs and drops in small steps",
        "ondemand" => "jumps up when there is work",
        "userspace" => "a program sets the clock",
        _ => "",
    }
}

#[derive(Default)]
pub struct Performance {
    gauges: Option<Arc<Gauges>>,
    shown: Shown,
    /// the GPU's counter as a mothershipd says it that doesn't count for the curves: (t, ns)
    gpu_ns: Option<(f64, u64)>,
    /// when it is asked again
    ask: f64,
    venus_hz: Option<u64>,
    venus_seen: bool,
    next: f64,
    opened: bool,

    status: Option<CpuStatus>,
    /// topic `cpu` as it was last looked at
    topic: Option<CpuStatus>,
    status_error: Option<String>,
    /// the mode asked for, until mothershipd has it
    mode: Option<String>,
    mode_error: Option<String>,
    /// (policy, governor, cap) asked for
    set: Option<(String, String, u64)>,
    set_error: Option<(String, String)>,
    /// each cluster's cap as it was when nothing held it down
    own: HashMap<String, u64>,
    /// a clock slider under the finger: (policy, step)
    drag: Option<(String, usize)>,
    details: bool,
    moves: Moves,
}

impl Performance {
    pub fn new() -> Performance {
        Performance::default()
    }

    fn learn(&mut self, status: CpuStatus) {
        if !status.throttled {
            self.own.extend(status.policies.iter().map(|p| (p.policy.clone(), p.max)));
        }
        self.status = Some(status);
        self.status_error = None;
    }

    /// The cap that is the mode's or the user's, not the one the CPU guard holds the cluster at. None: nobody can tell.
    fn own_cap(&self, p: &CpuPolicy) -> Option<u64> {
        let held = self.status.as_ref().is_some_and(|s| s.throttled);
        p.set_max.or_else(|| (!held).then_some(p.max)).or_else(|| self.own.get(&p.policy).copied())
    }

    /// Governor and cap as they are, or as they were just asked for.
    fn chosen(&self, p: &CpuPolicy) -> Option<(String, u64)> {
        match &self.set {
            Some((policy, governor, max)) if *policy == p.policy => Some((governor.clone(), *max)),
            _ => Some((p.governor.clone(), self.own_cap(p)?)),
        }
    }

    fn policy(&self, name: &str) -> Option<&CpuPolicy> {
        self.status.as_ref()?.policies.iter().find(|p| p.policy == name)
    }

    fn cluster_name(&self, policy: &str) -> String {
        let found = self.shown.slow.as_ref().and_then(|r| r.clusters.iter().find(|c: &&Cluster| c.policy == policy));
        found.map_or(policy.into(), |c| c.label.clone())
    }

    /// Send a cluster's governor and cap, one of the two anew: never the cap that the guard holds it at.
    fn set_policy(&mut self, policy: &str, governor: Option<&str>, max: Option<u64>, fx: &mut Fx) {
        let Some(now) = self.policy(policy).and_then(|p| self.chosen(p)) else { return };
        let (governor, max) = (governor.map_or(now.0.clone(), String::from), max.unwrap_or(now.1));
        if (governor.as_str(), max) == (now.0.as_str(), now.1) {
            return;
        }
        self.set_error = None;
        self.set = Some((policy.into(), governor.clone(), max));
        fx.ask(Op::CpuSet { policy: policy.into(), governor, max_khz: max }, "set");
    }

    /// What mothershipd says when it doesn't count for the curves: a point every two seconds.
    fn resources(&mut self, r: Resources) {
        let Some(g) = &self.gauges else { return };
        if let Some((t, ns)) = self.gpu_ns.filter(|(t, _)| r.t > *t && r.t - t < 2.5 * SELDOM) {
            g.seldom(g.time(r.t), (100.0 * r.gpu_ns.saturating_sub(ns) as f64 / ((r.t - t) * 1e9)).min(100.0) as f32);
        }
        self.gpu_ns = Some((r.t, r.gpu_ns));
        self.venus(r.venus_hz);
    }

    fn venus(&mut self, hz: u64) {
        self.venus_hz = Some(hz);
        self.venus_seen |= hz != 0;
    }

    /// The numbers, anew.
    fn read(&mut self, now: f64) {
        let Some(g) = self.gauges.clone() else { return };
        let counted = g.counted().is_some();
        if counted {
            self.venus(g.video());
        }
        let over = if counted { SLOW } else { 1.5 * SELDOM };
        self.shown = Shown { cpu: Gauges::calm(&g.cpu, now, SLOW), gpu: Gauges::calm(&g.gpu, now, over), slow: g.slow() };
    }

    // ------------------------------------------------ drawing

    /// The three modes, what the chosen one does, and what is wrong.
    fn mode(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let text = |y: f32| rect(at.x + 6.0, y, at.w - 12.0, 0.0);
        if !cx.model.connected {
            let why = "mothershipd isn't running: the CPU mode can't be read or changed.";
            return para(cx, out, text(at.y), "mode", why, t.text.warn, 3) + GAP;
        }
        let Some(s) = &self.status else {
            return match &self.status_error {
                Some(e) => para(cx, out, text(at.y), "mode", &format!("The CPU mode can't be read: {e}"), t.text.warn, 3) + GAP,
                None => {
                    busy(cx, out, vec2(at.x + 24.0, at.y + 26.0));
                    52.0 + GAP
                }
            };
        };
        let shown = self.mode.clone().or_else(|| s.profile.clone()).unwrap_or_default();
        let chosen = PROFILES.iter().position(|(name, _)| *name == shown);
        let mut words: Vec<(&str, Act)> = PROFILES.iter().map(|(name, word)| (*word, Act::Of("mode", name.to_string()))).collect();
        if chosen.is_none() {
            words.push(("Custom", Act::Of("mode", "custom".into())));
        }
        let limit = s.limit.map(|l| format!("{l:.0} °C"));
        let says = match (self.mode.is_some(), shown.as_str(), &limit) {
            (true, ..) => "Switching…".into(),
            (_, "cool", Some(l)) => format!("Longest battery: low clocks, slows down above {l}."),
            (_, "balanced", Some(l)) => format!("Follows the load, slows down above {l}."),
            (_, "performance", _) => "Every core at full clock all the time. It runs hot.".into(),
            (_, _, Some(l)) => format!("Set by hand. It still slows down above {l}."),
            (_, _, None) => "Set by hand. Only the kernel slows it down when it is hot.".into(),
        };
        let hot = s.throttled.then(|| format!("Too warm at {:.0} °C: the clocks are held down for now.", s.hottest.unwrap_or(0.0)));

        let k = self.moves.to(cx, out, "mode", chosen.unwrap_or(PROFILES.len()) as f32);
        choice(cx, out, rect(at.x, at.y, at.w, 52.0), &words, k.min(words.len() as f32 - 1.0));
        let mut y = at.y + 52.0 + 10.0;
        y += para(cx, out, text(y), "mode", &says, t.text.dim, 3);
        if let Some(hot) = hot {
            y += para(cx, out, text(y + 4.0), "throttled", &hot, t.text.warn, 2) + 4.0;
        }
        if let Some(e) = &self.mode_error {
            y += para(cx, out, text(y + 4.0), "mode-error", &format!("The mode wasn't changed: {e}"), t.text.error, 3) + 4.0;
        }
        y + GAP - at.y
    }

    /// A small vessel for each core, the clusters apart, their names below.
    fn cores(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let Some(r) = self.shown.slow.as_ref().filter(|r| !r.clusters.is_empty()) else { return 0.0 };
        let all: usize = r.clusters.iter().map(|c| c.cpus.len()).sum();
        let apart = 12.0;
        let col = (at.w - apart * (r.clusters.len() - 1) as f32) / all.max(1) as f32;
        let tall = 44.0;
        let line = layout::height(&cx.m, Face::Small, t.text.small_dot);
        let centred = |out: &mut Out, who: &str, text: &str, mid: f32, y: f32, color: Color| {
            let l = Line::new(&cx.m, text, vec2(0.0, y), Face::Small, t.text.small_dot);
            let x = (mid - l.size.x / 2.0).min(at.right() - l.size.x).max(at.x);
            out.line("core", who, &Line { pos: vec2(x, y), ..l }, calm(color));
        };
        let mut x = at.x;
        for cluster in &r.clusters {
            for &cpu in &cluster.cpus {
                let mid = x + col / 2.0;
                let trough = rect(mid - 7.0, at.y, 14.0, tall);
                out.solid(trough, 7.0, t.text.bright.alpha(0.10));
                let load = r.cores.get(&cpu).copied();
                out.moving(|out| {
                    if let Some(l) = load.filter(|l| *l > 0.5) {
                        // low loads stay apart from each other: a flat puddle, not a whole drop
                        let h = (tall * l / 100.0).max(3.0);
                        out.solid(rect(trough.x, trough.bottom() - h, trough.w, h), (h / 2.0).min(7.0), t.text.normal.alpha(0.85));
                    }
                    let number = load.map_or("–".into(), |l| format!("{l:.0}"));
                    centred(out, &format!("load/{cpu}/{number}"), &number, mid, at.y + tall + 4.0, t.text.bright);
                });
                x += col;
            }
            let width = col * cluster.cpus.len() as f32;
            centred(out, &format!("name/{}", cluster.policy), &cluster.short, x - width / 2.0, at.y + tall + 4.0 + line, t.text.dim);
            x += apart;
        }
        tall + 4.0 + 2.0 * line
    }

    /// A card with a value, its curve and what else is to be said about it. What changes all the time is named after what it says:
    /// it is there at once, and doesn't flow.
    #[allow(clippy::too_many_arguments)]
    fn metric(&self, cx: &Cx, out: &mut Out, at: Rect, symbol: &str, name: &str, value: &str, sub: &str, curve: Option<Curve>, below: impl FnOnce(&mut Out, Rect) -> f32) -> f32 {
        let t = cx.theme;
        card(cx, out, at, |out, at| {
            let mid = at.y + 24.0;
            out.symbol(symbol, rect(at.x + 2.0, mid - 11.0, 22.0, 22.0), t.text.normal, 1.0);
            let l = Line::new(&cx.m, name, vec2(0.0, 0.0), Face::Bold, t.text.body_dot);
            out.line("metric", name, &Line { pos: vec2(at.x + 36.0, mid - l.size.y / 2.0), ..l }, cx.ink(t.text.normal));
            let v = Line::new(&cx.m, value, vec2(0.0, 0.0), Face::Bold, t.text.name_dot);
            let v = Line { pos: vec2(at.right() - v.size.x, mid - v.size.y / 2.0), ..v };
            out.moving(|out| out.line("metric-value", &format!("{name}/{value}"), &v, cx.ink(t.text.bright)));
            let r = rect(at.x, at.y + 50.0, at.w, 42.0);
            if let (Some(g), Some(curve)) = (&self.gauges, curve) {
                out.graph(cx, g, r, curve);
            }
            out.solid(rect(r.x, r.bottom() + 2.0, r.w, 1.0), 0.5, t.text.bright.alpha(0.12));
            let mut y = at.y + 100.0;
            if !sub.is_empty() {
                let mut h = 0.0;
                out.moving(|out| h = para(cx, out, rect(at.x, y, at.w, 0.0), &format!("{name}/{sub}"), sub, t.text.dim, 3));
                y += h;
            }
            let h = below(out, rect(at.x, y + 10.0, at.w, 0.0));
            if h > 0.0 {
                y += 10.0 + h;
            }
            y + 8.0 - at.y
        }) + GAP
    }

    fn metrics(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let at_y = |y: f32| rect(at.x, y, at.w, 0.0);
        let mut y = at.y;
        let r = self.shown.slow.as_deref();
        let g = self.gauges.as_deref();
        fn of(s: &Arc<Series>, top: f32, behind: f64) -> Option<Curve<'_>> {
            Some((s, top, behind))
        }
        let clocks = r.map_or(String::new(), |r| {
            r.clusters.iter().filter(|c| c.khz > 0).map(|c| format!("{} {}", c.short, mhz(c.khz))).collect::<Vec<_>>().join(" · ")
        });
        let cpu = percent(self.shown.cpu);
        y += self.metric(cx, out, at_y(y), "cpu", "CPU", &cpu, &clocks, g.and_then(|g| of(&g.cpu, 100.0, 3.0 * g.cpu.step())), |out, at| self.cores(cx, out, at));

        let m = r.map(|r| r.memory.clone()).unwrap_or_default();
        let used = m.total_kb.saturating_sub(m.available_kb);
        let value = if m.total_kb == 0 { "…".into() } else { format!("{} GB", gb(used)) };
        let sub = match m.total_kb {
            0 => String::new(),
            total => {
                let swapped = m.swap_total_kb.saturating_sub(m.swap_free_kb);
                let swap = if m.swap_total_kb == 0 { "no swap".into() } else { format!("swap {} of {} GB", gb(swapped), gb(m.swap_total_kb)) };
                // the VMs' RAM counts as cache to the kernel: what is available says more than what is free
                format!("of {} GB, {} GB available, {swap}", gb(total), gb(m.available_kb))
            }
        };
        y += self.metric(cx, out, at_y(y), "memory", "Memory", &value, &sub, g.and_then(|g| of(&g.memory, m.total_kb.max(1) as f32, 3.0 * g.memory.step())), |_, _| 0.0);

        let mut gpu: Vec<String> = vec![];
        if let Some(r) = r {
            if r.gpu_name != "GPU" {
                gpu.push(r.gpu_name.clone());
            }
            if r.gpu_hz > 0 {
                gpu.push(mhz(r.gpu_hz / 1000));
            }
        }
        // its load is mothershipd's to say
        let load = if cx.model.connected { percent(self.shown.gpu) } else { "–".into() };
        let counted = g.and_then(Gauges::counted);
        if let Some(often) = gpu_rate(counted, cx.theme.graph.hz).filter(|_| cx.model.connected && (counted.is_some() || self.gpu_ns.is_some())) {
            gpu.push(format!("measured {often}"));
        }
        y += self.metric(cx, out, at_y(y), "gpu", "GPU", &load, &gpu.join(" · "), g.and_then(|g| of(&g.gpu, 100.0, gpu_behind(g))), |_, _| 0.0);

        if let Some(p) = r.and_then(|r| r.power) {
            let sub = if p.charging { "into the battery: charging" } else { "from the battery" };
            let value = format!("{:.1} W", p.watts);
            y += self.metric(cx, out, at_y(y), "bolt", "Power", &value, sub, g.and_then(|g| of(&g.watts, g.top(&g.watts, 3.0), 3.0 * SLOW)), |_, _| 0.0);
        }

        let warm = r.map(|r| sample::warmest(&r.temps)).unwrap_or_default();
        let values: Vec<String> = warm.iter().map(|(_, c)| format!("{c:.0} °C")).collect();
        let names: Vec<String> = warm.iter().zip(&values).map(|((name, _), value)| format!("{name}/{value}")).collect();
        let list: Vec<(&str, Row)> = warm
            .iter()
            .zip(names.iter().zip(&values))
            .map(|(&(name, _), (who, value))| {
                let symbol = match name {
                    "CPU" => "cpu",
                    "GPU" => "gpu",
                    "Video" => "video",
                    _ => "battery",
                };
                (who.as_str(), Row { symbol, title: name, tail: Tail::Value(value), ..Row::default() })
            })
            .collect();
        y += rows(cx, out, at_y(y), "Temperature", &list);

        let (value, sub) = match r.and_then(|r| r.net) {
            Some((rx, tx)) => (rate(rx + tx), format!("↓ {} · ↑ {}", rate(rx), rate(tx))),
            None => ("…".into(), String::new()),
        };
        y += self.metric(cx, out, at_y(y), "network", "Network", &value, &sub, g.and_then(|g| of(&g.net, g.top(&g.net, 50e3), 3.0 * SLOW)), |_, _| 0.0);
        let (value, sub) = match r.and_then(|r| r.disk) {
            Some((rd, wr)) => (rate(rd + wr), format!("read {}, write {}", rate(rd), rate(wr))),
            None => ("…".into(), String::new()),
        };
        y += self.metric(cx, out, at_y(y), "disk", "Storage", &value, &sub, g.and_then(|g| of(&g.disk, g.top(&g.disk, 500e3), 3.0 * SLOW)), |_, _| 0.0);

        // a phone without a video decoder has no row for it
        let listed = cx.model.handles.as_ref().is_some_and(|l| l.handles.iter().any(|h| h.handle.class() == "video" && h.handle.present));
        if let Some(hz) = self.venus_hz.filter(|_| listed || self.venus_seen) {
            let value = if hz == 0 { "idle".into() } else { format!("{:.0} MHz", hz as f64 / 1e6) };
            let row = Row { symbol: "video", title: "Video decoder", tail: Tail::Value(&value), ..Row::default() };
            y += rows(cx, out, at_y(y), "", &[("venus", row)]);
        }
        y - at.y
    }

    fn busiest(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let all = self.shown.slow.as_ref().map_or(&[][..], |s| &s.busiest);
        let text = |(i, b): (usize, &Busy)| (format!("{i}/{}/{:.0}", b.pid, b.percent), format!("pid {}", b.pid), format!("{:.0} %", b.percent));
        let texts: Vec<(String, String, String)> = all.iter().enumerate().map(text).collect();
        let list: Vec<(&str, Row)> = texts
            .iter()
            .zip(all)
            .map(|((who, sub, value), b)| (who.as_str(), Row { title: &b.name, sub, tail: Tail::Value(value), calm: true, ..Row::default() }))
            .collect();
        rows(cx, out, at, "Busiest, % of one core", &list)
    }

    /// One cluster: its clock, its governor, its cap.
    fn cluster(&self, cx: &Cx, out: &mut Out, at: Rect, p: &CpuPolicy) -> f32 {
        let t = cx.theme;
        let mut y = at.y + heading(cx, out, at, &self.cluster_name(&p.policy));
        let held = self.status.as_ref().is_some_and(|s| s.throttled);
        let chosen = self.chosen(p);
        let asked = self.set.as_ref().is_some_and(|(policy, ..)| *policy == p.policy);
        let pick = Act::Of("governor", p.policy.clone());
        let slide = Act::Of("cap", p.policy.clone());
        let range = format!("the chip does {} to {}", mhz(p.hw_min), mhz(p.hw_max));
        let now = mhz(p.cur);
        let cap = match (&self.drag, &chosen) {
            (Some((policy, i)), _) if *policy == p.policy => p.freqs.get(*i).copied(),
            (_, Some((_, max))) => Some(*max),
            _ => None,
        };
        let under = match cap {
            None => "Too warm to tell what you set. Wait until it has cooled.".into(),
            Some(cap) if held && cap > p.max => format!("yours; held at {} while it is too warm", mhz(p.max)),
            _ => String::new(),
        };
        let value = cap.map_or(mhz(p.max), mhz);
        let governor = chosen.as_ref().map_or(p.governor.as_str(), |c| c.0.as_str());
        y += card(cx, out, rect(at.x, y, at.w, 0.0), |out, at| {
            let w = |y: f32| rect(at.x, y, at.w, 0.0);
            let mut y = at.y;
            y += row(cx, out, w(y), &format!("{}/now/{now}", p.policy), &Row { title: "Clock now", sub: &range, tail: Tail::Value(&now), ..Row::default() });
            hair(cx, out, w(y));
            let tail = if asked { Tail::Busy } else { Tail::ValueGo(governor) };
            let gov = Row { title: "Governor", tail, act: Some(&pick), dead: chosen.is_none(), ..Row::default() };
            y += row(cx, out, w(y), &format!("{}/governor", p.policy), &gov);
            hair(cx, out, w(y));
            let top = Row { title: "Highest clock", sub: &under, tail: Tail::Value(&value), dead: cap.is_none(), ..Row::default() };
            y += row(cx, out, w(y), &format!("{}/cap", p.policy), &top);
            if let Some(cap) = cap.filter(|_| p.freqs.len() > 1) {
                let i = p.freqs.iter().rposition(|f| *f <= cap).unwrap_or(0);
                slider(cx, out, rect(at.x, y - 4.0, at.w, 48.0), i as f32 / (p.freqs.len() - 1) as f32, &slide);
                y += 48.0;
            }
            y - at.y
        }) + GAP;
        if let Some((_, e)) = self.set_error.as_ref().filter(|(policy, _)| *policy == p.policy) {
            y += para(cx, out, rect(at.x + 6.0, y - 6.0, at.w - 12.0, 0.0), &p.policy, &format!("Not changed: {e}"), t.text.error, 3) + 6.0;
        }
        y - at.y
    }

    fn details(&self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let Some(s) = self.status.as_ref().filter(|_| cx.model.connected) else { return 0.0 };
        let toggle = Act::Page("details");
        let symbol = if self.details { "chevron-up" } else { "chevron-down" };
        let head = Row {
            symbol: "settings",
            title: "Details",
            sub: "governor and clock per cluster",
            tail: Tail::Round(symbol, &toggle),
            act: Some(&toggle),
            ..Row::default()
        };
        let mut y = at.y + rows(cx, out, at, "", &[("details", head)]);
        if !self.details {
            return y - at.y;
        }
        let note = "Changing these makes the mode Custom. The temperature limit stays.";
        y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "custom", note, cx.theme.text.dim, 3) + GAP;
        for p in &s.policies {
            y += self.cluster(cx, out, rect(at.x, y, at.w, 0.0), p);
        }
        let zones = sensors(&s.temps);
        let values: Vec<String> = zones.iter().map(|(_, c)| format!("{c:.0} °C")).collect();
        let names: Vec<String> = zones.iter().zip(&values).map(|((name, _), value)| format!("{name}/{value}")).collect();
        let list: Vec<(&str, Row)> = zones
            .iter()
            .zip(names.iter().zip(&values))
            .map(|((name, _), (who, value))| (who.as_str(), Row { title: name, tail: Tail::Value(value), calm: true, ..Row::default() }))
            .collect();
        y += rows(cx, out, rect(at.x, y, at.w, 0.0), "Sensors", &list);
        y - at.y
    }
}

impl Page for Performance {
    fn title(&self, _cx: &Cx) -> String {
        "Performance".into()
    }

    fn topics(&self) -> &'static [Topic] {
        &[Topic::Cpu]
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let at_y = |y: f32| rect(at.x, y, at.w, 0.0);
        // it is measured as long as this is drawn; what changes fast only while one of the curves is seen
        out.gauge(self.gauges.as_ref(), false);
        let mut y = at.y;
        y += self.mode(cx, out, at_y(y));
        y += self.metrics(cx, out, at_y(y));
        y += self.busiest(cx, out, at_y(y));
        y += self.details(cx, out, at_y(y));
        let note = format!(
            "While you look, CPU, memory and GPU are measured {:.0} times a second, power, network and storage {:.0} times, \
             temperatures and processes every {DEEP:.0} s. The curves show the last {:.0} s. What one VM uses is on its page.",
            t.graph.hz,
            1.0 / SLOW,
            t.graph.seconds
        );
        y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "note", &note, t.text.dim, 7);
        y - at.y
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if !std::mem::replace(&mut self.opened, true) {
            // what is left from the last visit says nothing about now
            self.topic = cx.model.cpu.clone();
            fx.ask(Op::CpuStatus, "status");
        } else if cx.model.cpu != self.topic {
            self.topic = cx.model.cpu.clone();
            if let Some(s) = self.topic.clone() {
                self.learn(s);
            }
        }
        let t = &cx.theme.graph;
        let fits = |g: &Arc<Gauges>| (g.cpu.step() * t.hz as f64 - 1.0).abs() < 1e-3 && g.seconds == t.seconds;
        if !self.gauges.as_ref().is_some_and(fits) {
            self.gauges = Some(Arc::new(Gauges::new(cx.now, t.hz, t.seconds, None)));
            // whether mothershipd counts by itself shows in a moment
            (self.gpu_ns, self.ask) = (None, cx.now + 1.0);
        }
        if cx.now >= self.ask {
            self.ask = cx.now + SELDOM;
            if self.status.is_none() && cx.model.connected {
                fx.ask(Op::CpuStatus, "status");
            }
            if cx.model.connected && self.gauges.as_ref().is_some_and(|g| g.counted().is_none()) {
                fx.ask(Op::Resources, "resources");
            }
        }
        if cx.now >= self.next {
            self.next = cx.now + SLOW;
            self.read(cx.now);
        }
        Some(self.next.min(self.ask))
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page("details") => self.details = !self.details,
            Act::Of("mode", name) if PROFILES.iter().any(|(p, _)| p == name) => {
                let now = self.mode.as_ref().or(self.status.as_ref().and_then(|s| s.profile.as_ref()));
                if cx.model.connected && now != Some(name) {
                    self.mode_error = None;
                    self.mode = Some(name.clone());
                    fx.ask(Op::CpuProfile { name: name.clone() }, "mode");
                }
            }
            Act::Of("governor", policy) => {
                let Some(p) = self.policy(policy) else { return };
                let Some((now, _)) = self.chosen(p) else { return };
                fx.sheet(Governors { policy: policy.clone(), label: self.cluster_name(policy), all: p.governors.clone(), now });
            }
            // what the sheet decided: "policy4 performance"
            Act::Of("governor-is", what) => {
                if let Some((policy, governor)) = what.split_once(' ') {
                    self.set_policy(policy, Some(governor), None, fx);
                }
            }
            _ => {}
        }
    }

    fn slide(&mut self, _cx: &Cx, a: &Act, k: f32, end: bool, fx: &mut Fx) {
        let Act::Of("cap", policy) = a else { return };
        let Some(freqs) = self.policy(policy).map(|p| p.freqs.clone()).filter(|f| !f.is_empty()) else { return };
        let i = (k.clamp(0.0, 1.0) * (freqs.len() - 1) as f32).round() as usize;
        if !end {
            self.drag = Some((policy.clone(), i));
            return;
        }
        self.drag = None;
        self.set_policy(policy, None, Some(freqs[i]), fx);
    }

    fn answer(&mut self, _cx: &Cx, name: &'static str, r: Result<Value, String>, _fx: &mut Fx) {
        fn of<T: serde::de::DeserializeOwned>(r: Result<Value, String>) -> Result<T, String> {
            serde_json::from_value(r?).map_err(|_| "mothershipd's answer can't be read".into())
        }
        match name {
            "resources" => {
                if let Ok(r) = of::<Resources>(r) {
                    self.resources(r);
                }
            }
            "status" => match of::<CpuStatus>(r) {
                Ok(s) => self.learn(s),
                Err(e) => self.status_error = Some(e),
            },
            "mode" => match of::<CpuStatus>(r) {
                Ok(s) => {
                    // an answer to an earlier tap doesn't undo a later one
                    if s.profile == self.mode {
                        self.mode = None;
                    }
                    self.learn(s);
                }
                Err(e) => {
                    self.mode = None;
                    self.mode_error = Some(e);
                }
            },
            "set" => {
                let asked = self.set.take();
                match of::<CpuStatus>(r) {
                    Ok(s) => self.learn(s),
                    Err(e) => self.set_error = asked.map(|(policy, ..)| (policy, e)),
                }
            }
            _ => {}
        }
    }
}

/// The sheet with a cluster's governors.
struct Governors {
    policy: String,
    label: String,
    all: Vec<String>,
    now: String,
}

impl Page for Governors {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y;
        y += heading(cx, out, at, "Governor");
        y += para(cx, out, rect(at.x + 6.0, y, at.w - 12.0, 0.0), "cluster", &self.label, t.text.dim, 2) + 10.0;
        for g in &self.all {
            let (symbol, color) = if *g == self.now { ("check", t.text.bright) } else { ("dot", t.text.normal) };
            y += kit::row(cx, out, rect(at.x, y, at.w, 0.0), symbol, g, governor_says(g), color, Some(Act::Of("is", g.clone()))) + 8.0;
        }
        y - 8.0 - at.y
    }

    fn act(&mut self, _cx: &Cx, a: &Act, fx: &mut Fx) {
        if let Act::Of("is", g) = a {
            fx.down(Act::Of("governor-is", format!("{} {g}", self.policy)));
            fx.close = true;
        }
    }
}

// ------------------------------------------------------------------ power votes

fn word<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(|s| s.replace('_', " "))).unwrap_or_default()
}

fn pairs<K: serde::Serialize, V: serde::Serialize>(m: &BTreeMap<K, V>) -> String {
    m.iter().map(|(k, v)| format!("{} {}", word(k), word(v))).collect::<Vec<_>>().join(", ")
}

/// What was set on a thing ("cpu.policy0", "gpu") in its unit.
fn applied(key: &str, value: Option<u64>) -> String {
    match value {
        None => "–".into(),
        Some(v) if key.starts_with("cpu") => mhz(v),
        Some(v) => format!("{} MHz", v / 1_000_000),
    }
}

fn ago(s: f64) -> String {
    let s = s.max(0.0) as u64;
    match s {
        0..120 => format!("{s} s ago"),
        120..7200 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}

/// The lines about one participant; `now`: unix time, when it is known.
fn about(v: &Vote, slept: Option<&SleepStats>, now: Option<f64>) -> Vec<String> {
    let demand = pairs(&v.demand);
    let mut lines = vec![
        format!("may sleep: {}", if v.may_sleep { "yes" } else { "no" }),
        format!("asks for: {}", if demand.is_empty() { "nothing" } else { &demand }),
    ];
    let age = now.zip(v.updated).map_or(String::new(), |(now, u)| format!(", updated {}", ago(now - u)));
    lines.push(format!("from {}, seq {}{age}", v.source, v.seq));
    if !v.reason.is_empty() {
        lines.push(format!("why: {}", v.reason));
    }
    if let Some(s) = slept {
        let wakes: Vec<String> = s.wakes.iter().map(|(r, n)| format!("{} {n}", r.name())).collect();
        let by = if wakes.is_empty() { String::new() } else { format!("; woken by {}", wakes.join(", ")) };
        lines.push(format!("slept {} times, {} s in all{by}", s.sleeps, s.asleep_ms / 1000));
    }
    lines
}

#[derive(Default)]
pub struct Votes {
    power: Option<PowerState>,
    /// topic `power` as it was last looked at
    topic: Option<PowerState>,
    /// (unix time, the program's time when it was read)
    clock: Option<(f64, f64)>,
    next: f64,
    /// the VM asked to sleep or to wake
    asked: Option<String>,
    error: Option<(String, String)>,
}

impl Votes {
    pub fn new() -> Votes {
        Votes::default()
    }

    fn verdict(cx: &Cx, out: &mut Out, at: Rect, p: &PowerState) -> f32 {
        let t = cx.theme;
        let (title, symbol) = if p.sleep.allowed { ("The phone may sleep", "sleep") } else { ("Kept awake", "wake") };
        card(cx, out, at, |out, at| {
            let mut y = at.y;
            y += row(cx, out, rect(at.x, y, at.w, 0.0), "verdict", &Row { symbol, title, ..Row::default() });
            for (i, b) in p.sleep.blockers.iter().enumerate() {
                y += para(cx, out, rect(at.x + 38.0, y - 6.0, at.w - 38.0, 0.0), &format!("blocker/{i}"), b, t.text.warn, 3);
            }
            if !p.sleep.blockers.is_empty() {
                y += 4.0;
            }
            y - at.y
        }) + GAP
    }

    /// What the host does with the votes.
    fn host(cx: &Cx, out: &mut Out, at: Rect, p: &PowerState) -> f32 {
        fn line<'a>(title: &'a str, value: &'a str) -> (&'a str, Row<'a>) {
            (title, Row { title, tail: Tail::Value(value), calm: true, ..Row::default() })
        }
        let g = &p.guard;
        let limit = g.limit.map_or("none".into(), |l| format!("{l:.0} °C"));
        let hottest = if g.hottest > 0.0 { format!("{:.0} °C", g.hottest) } else { "–".into() };
        let floors = pairs(&p.floors);
        let floors = if floors.is_empty() { "nothing".into() } else { floors };
        let guard = [line("Limit", &limit), line("Hottest", &hottest), line("Holding back", if g.throttled { "yes" } else { "no" })];
        let mut y = at.y + rows(cx, out, at, "Temperature guard", &guard);
        let mut set: Vec<(String, String)> = p.applied.iter().map(|(k, v)| (k.clone(), applied(k, *v))).collect();
        set.extend(g.caps.iter().map(|(k, v)| (format!("guard cap {k}"), mhz(*v))));
        let mut list = vec![("floors", Row { title: "Floors", sub: &floors, calm: true, ..Row::default() })];
        list.extend(set.iter().map(|(k, v)| line(k, v)));
        y += rows(cx, out, rect(at.x, y, at.w, 0.0), "Set on the phone", &list);
        y - at.y
    }

    fn participant(&self, cx: &Cx, out: &mut Out, at: Rect, id: &str, v: &Vote, p: &PowerState) -> f32 {
        let t = cx.theme;
        let name = v.name.as_deref().filter(|n| *n != id);
        // only VMs can be put to sleep from here: the phone itself sleeps by the sum of these votes
        let vm = cx.model.vm(id).is_some();
        let state = word(&v.state);
        let lines = about(v, p.slept.get(id), self.clock.map(|(unix, then)| unix + (cx.now - then)));
        card(cx, out, at, |out, at| {
            let head = Row { title: id, sub: name.unwrap_or(""), tail: Tail::Value(&state), ..Row::default() };
            let mut y = at.y + row(cx, out, rect(at.x, at.y, at.w, 0.0), id, &head) - 4.0;
            for (i, line) in lines.iter().enumerate() {
                y += para(cx, out, rect(at.x + 2.0, y, at.w - 4.0, 0.0), &format!("{id}/{i}"), line, t.text.dim, 4) + 2.0;
            }
            if let Some((_, e)) = self.error.as_ref().filter(|(of, _)| of == id) {
                y += para(cx, out, rect(at.x + 2.0, y + 2.0, at.w - 4.0, 0.0), &format!("{id}/error"), e, t.text.error, 3) + 2.0;
            }
            if vm {
                y += 10.0;
                if self.asked.as_deref() == Some(id) {
                    busy(cx, out, vec2(at.x + 24.0, y + 24.0));
                } else {
                    let (symbol, word, act) = if v.state == VoteState::Suspended {
                        ("wake", "Wake", Act::Of("vm-wake", id.into()))
                    } else {
                        ("sleep", "Sleep now", Act::Of("vm-sleep", id.into()))
                    };
                    button(cx, out, rect(at.x, y, (at.w - PAD).min(180.0), 48.0), symbol, word, Tone::Plain, act);
                }
                y += 48.0;
            }
            y + 8.0 - at.y
        }) + GAP
    }
}

impl Page for Votes {
    fn title(&self, _cx: &Cx) -> String {
        "Power votes".into()
    }

    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let text = rect(at.x + 6.0, at.y, at.w - 12.0, 0.0);
        if !cx.model.connected {
            return para(cx, out, text, "none", "mothershipd isn't connected (not running, or restarting).", t.text.warn, 3);
        }
        let Some(p) = &self.power else {
            busy(cx, out, vec2(at.x + 24.0, at.y + 24.0));
            return 48.0;
        };
        let at_y = |y: f32| rect(at.x, y, at.w, 0.0);
        let mut y = at.y;
        y += Votes::verdict(cx, out, at_y(y), p);
        y += heading(cx, out, at_y(y), "Who wants what");
        for (id, v) in &p.participants {
            y += self.participant(cx, out, at_y(y), id, v, p);
        }
        y += Votes::host(cx, out, at_y(y), p);
        if !p.contract.is_empty() {
            let l = Line::new(&cx.m, &format!("{} {}", p.contract, p.version), vec2(at.x + 6.0, y), Face::Small, t.text.small_dot);
            out.line("contract", "", &l, Ink { color: t.text.dim, glow: 0.0, wet: 0.0 });
            y += l.size.y;
        }
        y - at.y
    }

    fn tick(&mut self, cx: &Cx, fx: &mut Fx) -> Option<f64> {
        if cx.model.power != self.topic {
            self.topic = cx.model.power.clone();
            self.power = self.topic.clone();
        }
        if cx.now >= self.next {
            // for the ages, and what changes without a new topic
            self.next = cx.now + EVERY;
            fx.sample = Some(Want::Time);
            if cx.model.connected {
                fx.ask(Op::PowerGet, "power");
            }
        }
        Some(self.next)
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let (id, sleep) = match a {
            Act::Of("vm-sleep", id) => (id, true),
            Act::Of("vm-wake", id) => (id, false),
            _ => return,
        };
        let Some(v) = cx.model.vm(id) else { return };
        if self.asked.is_some() {
            return;
        }
        self.asked = Some(id.clone());
        self.error = None;
        let op = if sleep {
            Op::VmSleep { vm: id.clone(), by_guest: false, alarm_ms: None }
        } else {
            Op::VmWake { vm: id.clone(), reason: Default::default() }
        };
        fx.ask(op, "vm");
        fx.say(if sleep { format!("Putting {} to sleep…", v.name) } else { format!("Waking {}…", v.name) });
    }

    fn answer(&mut self, cx: &Cx, name: &'static str, r: Result<Value, String>, fx: &mut Fx) {
        match (name, r) {
            ("sample", Ok(r)) => {
                if let Ok(r) = serde_json::from_value::<Reading>(r) {
                    self.clock = Some((r.unix, cx.now));
                }
            }
            ("power", Ok(r)) => {
                if let Ok(p) = serde_json::from_value::<PowerState>(r) {
                    self.power = Some(p);
                }
            }
            ("vm", r) => {
                let id = self.asked.take();
                if let (Some(id), Err(e)) = (id, r) {
                    self.error = Some((id, e));
                }
                fx.ask(Op::PowerGet, "power");
            }
            _ => {}
        }
    }
}

pub fn shots() -> Vec<Shot> {
    use crate::sim::Sim;
    let up = || Do::Swipe(vec2(150.0, 640.0), vec2(0.0, -600.0), 0.1);
    // long enough for the curves to fill: the measuring starts with the page
    let perf = |name| Shot::new(name, Place::Performance).end(20.0);
    vec![
        perf("page-performance"),
        perf("page-performance-more").then(14.0, Do::Swipe(vec2(150.0, 640.0), vec2(0.0, -420.0), 0.4)).end(20.0),
        perf("page-performance-end").then(14.0, up()).then(15.0, up()).then(16.0, up()).end(20.0),
        perf("page-performance-hot").sim(Sim::new("states")),
        perf("page-performance-old").sim(Sim::new("old")),
        Shot::new("page-performance-details", Place::Performance)
            .then(2.0, Do::Act(Act::Page("details")))
            .then(2.5, up())
            .then(3.5, up())
            .then(4.5, up())
            .then(5.5, Do::Swipe(vec2(150.0, 250.0), vec2(0.0, 420.0), 0.6))
            .end(9.0),
        Shot::new("page-performance-governor", Place::Performance).then(2.0, Do::Act(Act::Of("governor", "policy4".into()))),
        Shot::new("page-performance-refused", Place::Performance).sim(Sim::new("errors")).then(2.0, Do::Tap(Act::Of("mode", "cool".into()))),
        Shot::new("page-performance-bare", Place::Performance).sim(Sim::new("bare")),
        Shot::new("page-performance-down", Place::Performance).sim(Sim::new("down")),
        Shot::new("page-votes", Place::Votes),
        Shot::new("page-votes-more", Place::Votes).then(2.0, up()).end(5.0),
        Shot::new("page-votes-down", Place::Votes).sim(Sim::new("down")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;
    use crate::ui::tests::{NIO, Run};
    use mship_liquid::scene::{Graph, Item};

    fn sets(r: &Run) -> usize {
        r.asked_for(|o| matches!(o, Op::CpuSet { .. }))
    }

    fn asked(r: &Run, op: &Op) -> usize {
        r.asked_for(|o| o == op)
    }

    fn profile(name: &str) -> Op {
        Op::CpuProfile { name: name.into() }
    }

    fn pick(name: &str) -> Act {
        Act::Of("mode", name.into())
    }

    fn open(scene: &str) -> Run {
        let mut r = Run::with(Sim::new(scene), NIO);
        r.go(Place::Performance);
        r
    }

    fn details(r: &mut Run) {
        r.tap(Act::Page("details"));
        r.pass(0.5);
    }

    fn governor(r: &mut Run, to: &str) {
        r.tap(Act::Of("governor", "policy4".into()));
        r.pass(1.0);
        r.tap(Act::Of("is", to.into()));
        r.pass(1.0);
    }

    fn cpu_set(governor: &str, max_khz: u64) -> Op {
        Op::CpuSet { policy: "policy4".into(), governor: governor.into(), max_khz }
    }

    #[test]
    fn a_mode_is_sent_once_and_the_one_it_is_in_sends_nothing() {
        let mut r = open("3");
        assert!(r.says("Balanced") && !r.says("Custom"));
        r.tap(pick("balanced"));
        assert_eq!(asked(&r, &profile("balanced")), 0, "it is that already");
        for (name, says) in [("cool", "above 70 °C"), ("performance", "full clock"), ("balanced", "above 80 °C")] {
            r.tap(pick(name));
            r.pass(0.5);
            assert_eq!(asked(&r, &profile(name)), 1);
            assert!(r.says(says), "{name}");
        }
    }

    #[test]
    fn a_refused_mode_goes_back_and_says_why() {
        let mut r = open("errors");
        r.tap(pick("cool"));
        r.pass(0.5);
        assert!(r.says("The mode wasn't") && r.says("above 80 °C"));
    }

    #[test]
    fn a_mode_shows_what_was_asked_while_it_is_asked() {
        let mut r = Run::with(Sim::new("slow"), NIO);
        r.pass(3.0);
        r.go(Place::Performance);
        r.pass(3.0);
        r.tap(pick("cool"));
        assert!(r.says("Switching…"));
        r.pass(3.5);
        assert!(!r.says("Switching…") && r.says("above 70 °C"));
    }

    /// What is kept as a picture in the last frame, and what moves over it.
    fn parts(r: &mut Run) -> (Vec<Item>, Vec<Item>) {
        let mut items = r.frame().scene.unwrap().items;
        let moving = items.iter().position(|i| *i == Item::Still).map_or(vec![], |n| items.split_off(n));
        (items, moving)
    }

    fn curves(items: &[Item]) -> Vec<Graph> {
        items.iter().filter_map(|i| if let Item::Graph(g) = i { Some(g.clone()) } else { None }).collect()
    }

    #[test]
    fn curves_fill_at_once_and_rates_need_two_readings() {
        let mut r = Run::new("3");
        r.act(Act::Go(Place::Performance));
        r.pass(0.05);
        assert!(r.says("…"), "one reading says nothing about rates");
        r.pass(3.0);
        assert!(r.says("KB/s") && r.says(" W") && r.says("available") && r.says("Adreno 650"));
        assert!(r.says("A55 ") && r.says("prime"), "each cluster's clock");
        assert!(r.says("crosvm") && r.says("pid 900"), "the busiest processes");
        assert_eq!(r.asked_for(|o| *o == Op::Resources), 0, "mothershipd counts by itself");
        let (kept, moving) = parts(&mut r);
        let graphs = curves(&moving);
        assert!(graphs.len() >= 2 && curves(&kept).is_empty());
        let cpu = &graphs[0].series;
        assert!(cpu.newest().0 > 80 && cpu.known(5..=80).count() == 76, "30 a second");
    }

    #[test]
    fn the_numbers_change_four_times_a_second_and_the_page_below_them_rests() {
        let mut r = open("3");
        r.pass(3.0);
        let (mut below, mut numbers) = (vec![], vec![]);
        for _ in 0..120 {
            r.pass(1.0 / 60.0);
            let (kept, moving) = parts(&mut r);
            below.push(kept);
            numbers.push(moving.iter().filter_map(|i| if let Item::Text(t) = i { Some(t.text.clone()) } else { None }).collect::<Vec<_>>());
        }
        below.dedup();
        numbers.dedup();
        let other = |w: &[Vec<Item>]| w[0].iter().zip(&w[1]).find(|(a, b)| a != b).map(|(a, b)| format!("{a:?}\n{b:?}"));
        assert!(below.len() <= 3, "the page itself was another one {} times:\n{}", below.len(), below.windows(2).filter_map(other).collect::<Vec<_>>().join("\n\n"));
        assert!((6..=10).contains(&numbers.len()), "{}", numbers.len());
    }

    #[test]
    fn an_older_mothershipd_is_asked_for_the_gpu_and_the_page_says_how_often() {
        let mut r = open("old");
        r.pass(8.0);
        assert!((3..=5).contains(&r.asked_for(|o| *o == Op::Resources)));
        assert!(r.says("measured every 2 s"));
        let gpu = r.app.gauge.as_ref().unwrap().0.gpu.clone();
        let (n, v) = gpu.newest();
        assert!(n > 100 && v.is_finite());
        // a straight line between two that were said
        let (a, b, c) = (gpu.get(n), gpu.get(n - 20), gpu.get(n - 40));
        assert!((a - b - (b - c)).abs() < 0.01, "{a} {b} {c}");
    }

    #[test]
    fn it_is_measured_only_while_a_curve_is_seen() {
        let mut r = open("3");
        r.pass(1.0);
        let measured = |r: &Run| r.app.gauge.as_ref().map(|g| g.1);
        assert_eq!(measured(&r), Some(true));
        details(&mut r);
        for _ in 0..8 {
            r.touch(vec2(150.0, 640.0), vec2(0.0, -600.0));
            r.pass(1.0);
        }
        assert_eq!(measured(&r), Some(false), "the page is open, but its curves are out of sight");
        for _ in 0..12 {
            r.touch(vec2(150.0, 200.0), vec2(0.0, 500.0));
            r.pass(1.0);
        }
        assert_eq!(measured(&r), Some(true));
        r.act(Act::Of("governor", "policy4".into()));
        r.pass(1.0);
        assert_eq!(measured(&r), None, "a sheet covers the page");
        r.act(Act::Back);
        r.pass(1.0);
        assert_eq!(measured(&r), Some(true));
        r.act(Act::Back);
        r.pass(1.0);
        assert_eq!(measured(&r), None);
        assert_eq!(asked(&r, &Op::Unsubscribe { topics: vec![Topic::Cpu] }), 1);
    }

    #[test]
    fn how_often_is_only_said_when_it_is_less_than_promised() {
        assert_eq!((gpu_rate(Some(30.0), 30.0), gpu_rate(Some(29.0), 60.0)), (None, None));
        assert_eq!(gpu_rate(Some(10.0), 30.0).as_deref(), Some("10 a second"));
        assert_eq!(gpu_rate(None, 30.0).as_deref(), Some("every 2 s"));
    }

    #[test]
    fn a_governor_keeps_the_cap_and_a_cap_keeps_the_governor() {
        let mut r = open("3");
        details(&mut r);
        governor(&mut r, "performance");
        assert_eq!((sets(&r), asked(&r, &cpu_set("performance", 2_419_200))), (1, 1));
        assert!(r.says("Custom") && r.says("Set by hand"));
        r.slide(Act::Of("cap", "policy4".into()), 1.0, 0.0);
        assert_eq!((sets(&r), asked(&r, &cpu_set("performance", 710_400))), (2, 1), "sent once, when the finger leaves");
    }

    #[test]
    fn while_the_guard_holds_the_clocks_its_cap_is_never_saved() {
        let mut r = open("states");
        assert!(r.says("Too warm"));
        details(&mut r);
        assert!(r.says("yours; held at"), "the user's cap and the guard's");
        governor(&mut r, "powersave");
        assert_eq!(asked(&r, &cpu_set("powersave", 2_419_200)), 1);
    }

    #[test]
    fn an_older_mothershipd_that_holds_the_clocks_leaves_nothing_to_change() {
        let mut p = Performance::new();
        let policy = CpuPolicy { policy: "policy0".into(), governor: "schedutil".into(), max: 1000, ..CpuPolicy::default() };
        p.learn(CpuStatus { throttled: true, policies: vec![policy.clone()], ..CpuStatus::default() });
        let mut fx = Fx::default();
        p.set_policy("policy0", Some("powersave"), None, &mut fx);
        assert!(fx.asks.is_empty() && p.own_cap(&policy).is_none());
        // it was seen cool once: that cap is the user's
        p.learn(CpuStatus { policies: vec![CpuPolicy { max: 2000, ..policy.clone() }], ..CpuStatus::default() });
        p.learn(CpuStatus { throttled: true, policies: vec![policy], ..CpuStatus::default() });
        p.set_policy("policy0", Some("powersave"), None, &mut fx);
        assert_eq!(fx.asks, [(Op::CpuSet { policy: "policy0".into(), governor: "powersave".into(), max_khz: 2000 }, "set")]);
    }

    #[test]
    fn a_phone_without_a_battery_has_no_power_card() {
        let mut r = open("bare");
        r.pass(3.0);
        assert!(!r.says("from the battery") && r.says("Network"));
    }

    #[test]
    fn without_mothershipd_the_phone_is_still_read() {
        let mut r = open("down");
        r.pass(3.0);
        assert!(r.says("mothershipd isn't") && r.says("Memory") && r.says("available"));
        assert_eq!(r.asked_for(|o| *o == Op::Resources), 0);
    }

    #[test]
    fn sensors_are_grouped_and_in_order() {
        let temps = [("cpu10-thermal", 1.0), ("cpu2-thermal", 2.0), ("gpu-top-thermal", 3.0), ("gpu-bottom-thermal", 4.0), ("aoss0-thermal", 5.0)];
        let temps = temps.into_iter().map(|(z, c)| (z.to_string(), c)).collect();
        let found = sensors(&temps);
        assert_eq!(found.iter().map(|(n, c)| (n.as_str(), *c)).collect::<Vec<_>>(), [("CPU 2", 2.0), ("CPU 10", 1.0), ("AOSS 0", 5.0), ("GPU", 4.0)]);
    }

    #[test]
    fn units() {
        assert_eq!((mhz(1_804_800), mhz(300_000)), ("1.80 GHz".into(), "300 MHz".into()));
        assert_eq!((rate(12.0), rate(1500.0), rate(2_500_000.0)), ("12 B/s".into(), "1.5 KB/s".into(), "2.5 MB/s".into()));
        assert_eq!((ago(3.0), ago(200.0), ago(8000.0)), ("3 s ago".into(), "3 min ago".into(), "2 h ago".into()));
        assert_eq!(applied("cpu.policy0", Some(1_804_800)), "1.80 GHz");
        assert_eq!((applied("gpu", Some(587_000_000)), applied("codec", None)), ("587 MHz".into(), "–".into()));
    }

    #[test]
    fn the_votes_say_who_wants_what_and_vms_can_be_put_to_sleep_and_woken() {
        let mut r = Run::open(Place::Votes);
        assert!(r.says("Who wants what") && r.says("mothershipOS") && r.says("pixelos") && r.says("may sleep"));
        assert!(!r.has(Act::Of("vm-sleep", "mothershipOS".into())));
        r.tap(Act::Of("vm-sleep", "pixelos".into()));
        r.pass(3.0);
        assert_eq!(asked(&r, &Op::VmSleep { vm: "pixelos".into(), by_guest: false, alarm_ms: None }), 1);
        assert!(r.has(Act::Of("vm-wake", "pixelos".into())), "it sleeps now");
        r.tap(Act::Of("vm-wake", "pixelos".into()));
        r.pass(3.0);
        assert_eq!(asked(&r, &Op::VmWake { vm: "pixelos".into(), reason: Default::default() }), 1);
    }

    #[test]
    fn a_refused_sleep_is_said_in_its_card() {
        let mut r = Run::with(Sim::new("errors"), NIO);
        r.go(Place::Votes);
        r.tap(Act::Of("vm-sleep", "pixelos".into()));
        r.pass(1.0);
        assert!(r.has(Act::Of("vm-sleep", "pixelos".into())), "it can be tried again");
    }

    #[test]
    fn the_votes_are_asked_while_open_and_say_when_there_is_no_mothershipd() {
        let mut r = Run::open(Place::Votes);
        r.pass(6.0);
        let gets = |r: &Run| r.asked_for(|o| *o == Op::PowerGet);
        assert!(gets(&r) >= 3);
        r.tap(Act::Back);
        r.pass(1.0);
        let n = gets(&r);
        r.pass(6.0);
        assert_eq!(gets(&r), n);
        let mut down = Run::with(Sim::new("down"), NIO);
        down.go(Place::Votes);
        assert!(down.says("isn't connected"));
    }

    #[test]
    fn the_lines_about_a_participant() {
        let vote = Vote {
            state: VoteState::ScreenOff,
            may_sleep: true,
            demand: Default::default(),
            reason: "music".into(),
            seq: 4,
            updated: Some(100.0),
            source: "guest".into(),
            name: None,
        };
        let slept = SleepStats { sleeps: 2, asleep_ms: 9000, ..Default::default() };
        let l = about(&vote, Some(&slept), Some(103.0));
        assert_eq!(l, ["may sleep: yes", "asks for: nothing", "from guest, seq 4, updated 3 s ago", "why: music", "slept 2 times, 9 s in all"]);
        assert_eq!(word(&vote.state), "screen off");
    }
}
