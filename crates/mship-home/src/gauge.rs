//! Measuring for the graphs of the Performance page and of a VM's page, for as long as one of them is seen. What changes fast is
//! read many times a second in a thread of its own, so that neither a picture that takes long nor a slow sensor moves a
//! measurement in time; the rest four times a second or less, in a second one. Both write into [`Gauges`], where the renderer
//! takes the curves ([`Series`]) and the page the numbers. When nobody looks there is no thread.
//!
//! - CPU: the idle time of all cores (/proc/uptime), less what was spent waiting for the disk; a VM's from its cgroup
//! - GPU: what mothershipd counts ([`mship_core::meter`]). One that is older says it every two seconds, if asked: then the page
//!   does ([`Gauges::seldom`])

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use mship_core::meter::{self, Counters, Rate, Source};
use mship_liquid::series::Series;

use crate::sample::{self, Cluster, Memory, Phone, Power, Process, Reading};

/// what changes slowly is read this often (s),
pub const SLOW: f64 = 0.25;
/// and what costs most (each process, each sensor) this often
pub const DEEP: f64 = 2.0;
/// what the GPU did is asked of an older mothershipd this often (s)
pub const SELDOM: f64 = 2.0;
/// a counter's rate is taken over this long (s): the idle time comes in steps of 10 ms
const OVER: f64 = 0.1;
/// how many of the busiest processes are listed
const BUSIEST: usize = 6;
/// each VM's cgroup is below it
const VMS: &str = "sys/fs/cgroup/system.slice/mothershipd.service";

#[derive(Debug, Clone, PartialEq)]
pub struct Busy {
    pub pid: u32,
    pub name: String,
    /// of one core
    pub percent: f64,
}

/// What is read slowly, and what two readings of it say.
#[derive(Debug, Clone, Default)]
pub struct Slow {
    pub clusters: Vec<Cluster>,
    pub memory: Memory,
    pub gpu_name: String,
    pub gpu_hz: u64,
    pub power: Option<Power>,
    pub temps: BTreeMap<String, f64>,
    /// each core's load (%)
    pub cores: BTreeMap<u32, f32>,
    /// received and sent, read and written: bytes a second, over the last second
    pub net: Option<(f64, f64)>,
    pub disk: Option<(f64, f64)>,
    pub busiest: Vec<Busy>,
}

/// What is measured, whoever does it: the threads here or a simulation.
#[derive(Debug)]
pub struct Gauges {
    /// a VM's; None: the phone's
    pub vm: Option<String>,
    /// how much time a graph shows (s)
    pub seconds: f32,
    /// %; a VM's is that of one core
    pub cpu: Arc<Series>,
    pub gpu: Arc<Series>,
    /// kB in use
    pub memory: Arc<Series>,
    pub watts: Arc<Series>,
    /// bytes a second, both ways together
    pub net: Arc<Series>,
    pub disk: Arc<Series>,
    slow: Mutex<Option<Arc<Slow>>>,
    /// the program's clock less CLOCK_MONOTONIC (s)
    offset: AtomicU64,
    /// how many times a second mothershipd counts for the GPU; 0: it doesn't
    counted: AtomicU32,
    video: AtomicU64,
    /// cores that are on
    online: AtomicU32,
    /// what part of their time is spent waiting for the disk
    waiting: AtomicU32,
}

impl Gauges {
    /// `hz`: how often the fast ones are measured; `now`: the program's clock.
    pub fn new(now: f64, hz: f32, seconds: f32, vm: Option<String>) -> Gauges {
        let series = |step: f64| Arc::new(Series::new(now, step, ((seconds as f64 + 1.5 * SELDOM) / step) as usize + 8));
        let fast = || series(1.0 / hz.max(1.0) as f64);
        Gauges {
            vm,
            seconds,
            cpu: fast(),
            gpu: fast(),
            memory: fast(),
            watts: series(SLOW),
            net: series(SLOW),
            disk: series(SLOW),
            slow: Mutex::new(None),
            offset: AtomicU64::new(0f64.to_bits()),
            counted: AtomicU32::new(0),
            video: AtomicU64::new(0),
            online: AtomicU32::new(1),
            waiting: AtomicU32::new(0),
        }
    }

    pub fn slow(&self) -> Option<Arc<Slow>> {
        self.slow.lock().unwrap().clone()
    }

    /// CLOCK_MONOTONIC (s) on the program's clock.
    pub fn time(&self, monotonic: f64) -> f64 {
        monotonic + f64::from_bits(self.offset.load(Ordering::Relaxed))
    }

    /// How many times a second the GPU's work is counted. None: nobody does, it has to be asked for.
    pub fn counted(&self) -> Option<f32> {
        Some(f32::from_bits(self.counted.load(Ordering::Relaxed))).filter(|hz| *hz > 0.0)
    }

    pub fn count(&self, hz: f32, video: u64) {
        self.counted.store(hz.to_bits(), Ordering::Relaxed);
        self.video.store(video, Ordering::Relaxed);
    }

    /// The video decoder's clock, as it was counted (Hz).
    pub fn video(&self) -> u64 {
        self.video.load(Ordering::Relaxed)
    }

    /// The GPU's load (%) from a mothershipd that only says it when asked: a line between what it said, nothing more.
    pub fn seldom(&self, t: f64, load: f32) {
        self.gpu.join(t, load, (1.5 * SELDOM / self.gpu.step()) as u32);
    }

    /// A number that can be read: the mean of the last `over` seconds.
    pub fn calm(s: &Series, now: f64, over: f64) -> Option<f32> {
        let slot = |t: f64| s.at(t).max(0.0) as u32;
        let (sum, n) = s.known(slot(now - over) + 1..=slot(now)).fold((0.0, 0), |(sum, n), v| (sum + v, n + 1));
        (n > 0).then(|| sum / n as f32)
    }

    /// The highest that is seen, for a graph that has its own scale; not less than `floor`: noise doesn't fill it.
    pub fn top(&self, s: &Series, floor: f32) -> f32 {
        let newest = s.newest().0;
        s.known(newest.saturating_sub((self.seconds as f64 / s.step()) as u32 + 1)..=newest).fold(floor, f32::max)
    }
}

// ------------------------------------------------ fast

/// What is read many times a second. Nothing here allocates, but for looking for mothershipd's file.
pub struct Fast {
    g: Arc<Gauges>,
    cpu: Option<Source>,
    cpu_rate: Rate,
    meminfo: Option<Source>,
    /// for the log: the time some of its readings took (s), and how many
    pub memory_cost: (f64, u32),
    path: PathBuf,
    counters: Option<Counters>,
    /// when to look for the file again
    look: f64,
    gpu_rate: Rate,
    /// its last reading, and how long after the one before such a one comes (s)
    gpu: Option<(f64, f64)>,
    /// puts its readings into the middle of our slots
    phase: f64,
    key: Option<u64>,
    buf: Box<[u8]>,
}

impl Fast {
    /// `root`: "/", or a test's.
    pub fn new(g: Arc<Gauges>, root: &Path) -> Fast {
        let cpu = match &g.vm {
            None => Source::open(root.join("proc/uptime")),
            Some(vm) => Source::open(root.join(VMS).join(format!("vm-{vm}/cpu.stat"))),
        };
        Fast {
            cpu,
            cpu_rate: Rate::new(OVER, 0.5),
            meminfo: g.vm.is_none().then(|| Source::open(root.join("proc/meminfo"))).flatten(),
            memory_cost: (0.0, 0),
            path: root.join(meter::COUNTERS.trim_start_matches('/')),
            counters: None,
            look: 0.0,
            gpu_rate: Rate::new(OVER, 1.5 * SELDOM),
            gpu: None,
            phase: 0.0,
            key: g.vm.as_deref().map(meter::key),
            buf: vec![0; 4096].into(),
            g,
        }
    }

    /// Measure, at `t` on the program's clock.
    pub fn sample(&mut self, t: f64) {
        if let Some(v) = self.cpu(t) {
            self.g.cpu.push(t, v);
        }
        // once a second: what is there to look for, and what memory costs
        let look = t >= self.look;
        let before = if look { cost() } else { 0.0 };
        if let Some((all, free)) = self.meminfo.as_ref().and_then(|s| s.read(&mut self.buf)).and_then(meter::memory) {
            self.g.memory.push(t, all.saturating_sub(free) as f32);
        }
        if look {
            self.memory_cost = (self.memory_cost.0 + cost() - before, self.memory_cost.1 + 1);
            self.look = t + 1.0;
            if self.counters.as_ref().is_none_or(|c| !c.current(&self.path)) {
                self.counters = Counters::open(&self.path);
                self.gpu = None;
                self.gpu_rate.clear();
                if self.counters.is_none() {
                    self.g.count(0.0, 0);
                    self.look = t + 0.2;
                }
            }
        }
        self.gpu();
    }

    fn cpu(&mut self, t: f64) -> Option<f32> {
        let text = self.cpu.as_ref()?.read(&mut self.buf)?;
        if self.g.vm.is_some() {
            // µs of one core
            let us = meter::after(text, b"usage_usec ").and_then(meter::number)?;
            return self.cpu_rate.push(t, us).map(|r| (r / 1e4) as f32);
        }
        // hundredths of a second of all cores
        let idle = self.cpu_rate.push(t, meter::idle(text)?)? / 100.0;
        let online = self.g.online.load(Ordering::Relaxed).max(1) as f64;
        let waiting = f32::from_bits(self.g.waiting.load(Ordering::Relaxed)) as f64;
        Some((100.0 * (1.0 - idle / online - waiting)).clamp(0.0, 100.0) as f32)
    }

    /// What mothershipd counted since the last time.
    fn gpu(&mut self) {
        let (Some(counters), series) = (&mut self.counters, &self.g.gpu) else { return };
        while let Some(c) = counters.next() {
            let t = self.g.time(c.at as f64 / 1e9);
            let ns = self.key.map_or(Some(c.gpu), |k| c.vm(k));
            let load = ns.and_then(|ns| self.gpu_rate.push(t, ns)).map(|r| (r / 1e7).min(100.0) as f32);
            let gap = match self.gpu {
                Some((last, _)) => t - last,
                None => {
                    // both keep a steady pace: a reading stays in the middle of a slot
                    self.phase = (0.5 - series.at(t).rem_euclid(1.0)) * series.step();
                    series.step()
                }
            };
            // it counts less often when that costs much: then there is a line over the slots in between, too
            let usual = self.gpu.map_or(gap, |(_, usual)| usual);
            if let Some(load) = load {
                series.join(t + self.phase, load, (2.5 * usual.clamp(series.step(), SELDOM) / series.step()) as u32 + 1);
            }
            let usual = usual + (gap.min(2.0 * SELDOM) - usual) * 0.2;
            self.gpu = Some((t, usual));
            self.g.count((1.0 / usual.max(1e-3)) as f32, c.video);
        }
    }
}

// ------------------------------------------------ slow

/// Makes rates of readings, and hands on what they say.
#[derive(Debug)]
pub struct Digest {
    last: Option<Reading>,
    /// when the processes were last read, and how they were
    processes: (f64, HashMap<u32, (String, u64)>),
    waiting: Rate,
    /// over a second, for the numbers: received, sent, read, written
    calm: [Rate; 4],
    /// for the graphs: network, disk
    now: [Rate; 2],
    out: Slow,
}

impl Default for Digest {
    fn default() -> Digest {
        let gap = 4.0 * SLOW;
        Digest {
            last: None,
            processes: (f64::NEG_INFINITY, HashMap::new()),
            waiting: Rate::new(SLOW, gap),
            calm: [0; 4].map(|_| Rate::new(1.0, gap)),
            now: [0; 2].map(|_| Rate::new(SLOW / 2.0, gap)),
            out: Slow::default(),
        }
    }
}

impl Digest {
    /// `t`: the program's clock. Of a reading that isn't deep the last deep one's temperatures and processes stay.
    pub fn take(&mut self, g: &Gauges, t: f64, r: Reading) {
        let out = &mut self.out;
        out.cores = self.last.as_ref().filter(|o| r.t - o.t < 4.0 * SLOW).map_or(BTreeMap::new(), |old| loads(&old.cpus, &r.cpus));
        let online = r.cpus.iter().filter(|c| c.cpu.is_some()).count().max(1);
        g.online.store(online as u32, Ordering::Relaxed);
        let waited = r.cpus.iter().find(|c| c.cpu.is_none()).map_or(0, |c| c.waiting);
        let waiting = self.waiting.push(t, waited).map_or(0.0, |w| w / r.ticks_per_s.max(1) as f64 / online as f64);
        g.waiting.store((waiting as f32).to_bits(), Ordering::Relaxed);

        let [rx, tx, rd, wr] = &mut self.calm;
        out.net = rx.push(t, r.net.0).zip(tx.push(t, r.net.1));
        out.disk = rd.push(t, r.disk.0).zip(wr.push(t, r.disk.1));
        let [net, disk] = &mut self.now;
        for (rate, series, both) in [(net, &g.net, r.net.0 + r.net.1), (disk, &g.disk, r.disk.0 + r.disk.1)] {
            if let Some(v) = rate.push(t, both) {
                series.push(t, v as f32);
            }
        }
        if let Some(p) = r.power {
            g.watts.push(t, p.watts);
        }
        if !r.processes.is_empty() {
            let (then, before) = &self.processes;
            let all = (r.t - then) * r.ticks_per_s.max(1) as f64;
            // too long ago to say anything about now
            out.busiest = if r.t - then <= 2.5 * DEEP { busiest(before, &r.processes, all.max(1.0)) } else { vec![] };
            self.processes = (r.t, r.processes.iter().map(|p| (p.pid, (p.name.clone(), p.ticks))).collect());
            out.temps = r.temps.clone();
        }
        out.clusters = r.clusters.clone();
        out.memory = r.memory.clone();
        out.gpu_name = r.gpu_name.clone();
        out.gpu_hz = r.gpu_hz;
        out.power = r.power;
        *g.slow.lock().unwrap() = Some(Arc::new(out.clone()));
        self.last = Some(r);
    }
}

fn loads(old: &[sample::Jiffies], new: &[sample::Jiffies]) -> BTreeMap<u32, f32> {
    new.iter()
        .filter_map(|n| {
            let o = old.iter().find(|o| o.cpu == n.cpu)?;
            let load = 100.0 * n.busy.saturating_sub(o.busy) as f32 / n.total.saturating_sub(o.total).max(1) as f32;
            Some((n.cpu?, load.min(100.0)))
        })
        .collect()
}

/// `all`: how many ticks one core had in between.
fn busiest(before: &HashMap<u32, (String, u64)>, now: &[Process], all: f64) -> Vec<Busy> {
    let mut v: Vec<(f64, &Process)> = now
        .iter()
        .filter_map(|p| {
            // a pid that went to another program starts anew
            let (_, ticks) = before.get(&p.pid).filter(|(name, _)| *name == p.name)?;
            Some((100.0 * p.ticks.saturating_sub(*ticks) as f64 / all, p))
        })
        .collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.into_iter().take(BUSIEST).map(|(percent, p)| Busy { pid: p.pid, name: p.name.clone(), percent }).collect()
}

// ------------------------------------------------ the threads

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// a graph is seen
    Graphs,
    /// the page is, but none of its graphs
    Page,
    Over,
}

#[derive(Debug)]
struct Gate {
    mode: Mutex<Mode>,
    turned: Condvar,
}

impl Gate {
    /// Sleep until `at` (CLOCK_MONOTONIC, s). False: it is over.
    fn sleep(&self, at: f64) -> bool {
        let mut mode = self.mode.lock().unwrap();
        loop {
            let left = at - monotonic();
            if *mode == Mode::Over || left <= 0.0 {
                return *mode != Mode::Over;
            }
            mode = self.turned.wait_timeout(mode, Duration::from_secs_f64(left)).unwrap().0;
        }
    }

    /// Sleep until a graph is seen. False: it is over.
    fn graphs(&self) -> bool {
        *self.turned.wait_while(self.mode.lock().unwrap(), |m| *m == Mode::Page).unwrap() == Mode::Graphs
    }

    fn turn(&self, to: Mode) {
        *self.mode.lock().unwrap() = to;
        self.turned.notify_all();
    }
}

fn monotonic() -> f64 {
    meter::monotonic_ns() as f64 / 1e9
}

/// The measuring; it ends when this is dropped.
#[derive(Debug)]
pub struct Running {
    g: Arc<Gauges>,
    gate: Arc<Gate>,
}

impl Running {
    /// `now`: the program's clock.
    pub fn start(g: Arc<Gauges>, graphs: bool, now: f64) -> Running {
        g.offset.store((now - monotonic()).to_bits(), Ordering::Relaxed);
        let gate = Arc::new(Gate { mode: Mutex::new(if graphs { Mode::Graphs } else { Mode::Page }), turned: Condvar::new() });
        let (a, b) = ((g.clone(), gate.clone()), (g.clone(), gate.clone()));
        let fast = std::thread::Builder::new().name("gauge".into()).spawn(move || fast(a.0, &a.1));
        // a VM has nothing that is read slowly here
        let slow = g.vm.is_none().then(|| std::thread::Builder::new().name("gauge-slow".into()).spawn(move || slow(&b.0, &b.1)));
        for e in [Some(fast), slow].into_iter().flatten().filter_map(Result::err) {
            log::warn!("measuring: {e}");
        }
        Running { g, gate }
    }

    pub fn of(&self) -> &Arc<Gauges> {
        &self.g
    }

    /// Whether a graph is seen, or only the page.
    pub fn graphs(&self, seen: bool) {
        self.gate.turn(if seen { Mode::Graphs } else { Mode::Page });
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.gate.turn(Mode::Over);
    }
}

/// The CPU time this thread has had (s).
fn cost() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// The next middle of a slot, on CLOCK_MONOTONIC. What a busy phone missed is not made up for.
fn next(g: &Gauges, s: &Series) -> f64 {
    let offset = g.time(0.0);
    let slot = (s.at(monotonic() + offset) + 0.5).max(1.0) as u32;
    s.begins(slot) + 0.5 * s.step() - offset
}

fn fast(g: Arc<Gauges>, gate: &Gate) {
    let mut f = Fast::new(g.clone(), Path::new("/"));
    let (begin, mut n, mut late) = (monotonic(), 0u32, 0u32);
    while gate.graphs() {
        let at = next(&g, &g.cpu);
        if !gate.sleep(at) {
            break;
        }
        let now = monotonic();
        late += u32::from(now - at > 0.5 * g.cpu.step());
        f.sample(g.time(now));
        n += 1;
    }
    let (s, cost) = ((monotonic() - begin).max(1e-3), cost());
    log::info!(
        "graphs: measured {n} times in {s:.1} s ({:.1} a second, {late} late), {:.0} µs each ({:.0} of them memory), {:.2} % of a core; the GPU {:.0} times a second",
        n as f64 / s,
        cost / n.max(1) as f64 * 1e6,
        f.memory_cost.0 / f.memory_cost.1.max(1) as f64 * 1e6,
        cost / s * 100.0,
        g.counted().unwrap_or(0.0)
    );
}

fn slow(g: &Gauges, gate: &Gate) {
    let mut phone = Phone::new();
    let mut digest = Digest::default();
    let (begin, mut n, mut deep) = (monotonic(), 0u32, 0.0);
    loop {
        let now = monotonic();
        let all = now >= deep;
        if all {
            // rather a little early than a whole step late
            deep = now + DEEP - SLOW / 2.0;
        }
        digest.take(g, g.time(now), phone.read(all));
        n += 1;
        if !gate.sleep(next(g, &g.net)) {
            break;
        }
    }
    let (s, cost) = ((monotonic() - begin).max(1e-3), cost());
    log::info!("graphs: the slow part {n} times in {s:.1} s, {:.1} ms each, {:.2} % of a core", cost / n.max(1) as f64 * 1e3, cost / s * 100.0);
}
