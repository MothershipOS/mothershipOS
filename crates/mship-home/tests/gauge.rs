//! Measuring for the curves ([`mship_home::gauge`]): on files of a phone that isn't there, and once on this machine's own.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mship_core::meter::{Counted, VMS, Writer, key};
use mship_home::gauge::{Digest, Fast, Gauges, Running, SELDOM, SLOW};
use mship_home::sample::{Jiffies, Power, Process, Reading};

thread_local!(static ASKED: Cell<u64> = const { Cell::new(0) });

/// Counts what this thread asks for.
struct Counting;

// SAFETY: the system's own, counted
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ASKED.with(|a| a.set(a.get() + 1));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const VM: &str = "sys/fs/cgroup/system.slice/mothershipd.service/vm-pixelos";

/// A phone's files.
struct Phone(PathBuf);

impl Phone {
    fn new(name: &str) -> Phone {
        let p = Phone(std::env::temp_dir().join(format!("mship-gauge-{}-{name}", std::process::id())));
        let _ = std::fs::remove_dir_all(&p.0);
        for d in ["proc", "run/mothership", VM] {
            std::fs::create_dir_all(p.0.join(d)).unwrap();
        }
        p.idle(0.0);
        p.write("proc/meminfo", "MemTotal:        8000000 kB\nMemFree:          100000 kB\nMemAvailable:    5000000 kB\n");
        p.vm(0);
        p
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.0.join(file), text).unwrap();
    }

    /// The idle time of all cores (s), in the kernel's steps.
    fn idle(&self, s: f64) {
        self.write("proc/uptime", &format!("1000.00 {:.2}\n", (s * 100.0 + 1e-6).floor() / 100.0));
    }

    fn vm(&self, us: u64) {
        self.write(&format!("{VM}/cpu.stat"), &format!("usage_usec {us}\nuser_usec 1\nsystem_usec 1\n"));
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// When the `i`th measurement is due: in the middle of its slot.
fn at(i: u32) -> f64 {
    (i as f64 + 0.5) / 30.0
}

fn gauges(vm: Option<&str>) -> Arc<Gauges> {
    Arc::new(Gauges::new(0.0, 30.0, 10.0, vm.map(String::from)))
}

/// A reading of eight cores at `t`, each busy and waiting for that part of its time.
fn reading(t: f64, busy: f64, waiting: f64) -> Reading {
    let core = |cpu, n: f64| {
        let ticks = |part: f64| (t * 100.0 * n * part).round() as u64;
        Jiffies { cpu, busy: ticks(busy), total: ticks(1.0), waiting: ticks(waiting) }
    };
    let cpus = std::iter::once(core(None, 8.0)).chain((0..8).map(|i| core(Some(i), 1.0))).collect();
    Reading { t, cpus, ticks_per_s: 100, ..Reading::default() }
}

#[test]
fn the_load_of_all_cores_from_their_idle_time_without_an_allocation() {
    let p = Phone::new("cpu");
    let g = gauges(None);
    let mut d = Digest::default();
    d.take(&g, 0.0, reading(0.0, 0.2, 0.05));
    d.take(&g, SLOW, reading(SLOW, 0.2, 0.05));
    let mut f = Fast::new(g.clone(), &p.0);
    p.idle(at(0) * 6.0);
    f.sample(at(0));
    let mut without = 0;
    for i in 1..90 {
        // a quarter of the cores' time isn't idle: a fifth is work, the rest is waiting for the disk
        p.idle(at(i) * 8.0 * 0.75);
        let before = ASKED.get();
        f.sample(at(i));
        without += u32::from(ASKED.get() == before);
    }
    // the others looked for mothershipd's file, which isn't there: five times a second
    assert!(without >= 70, "{without} of 89 measurements allocated nothing");
    let known: Vec<f32> = g.cpu.known(1..=90).collect();
    // a window of 0.1 s has to fill first
    assert_eq!(known.len(), 87);
    assert!(known.iter().all(|v| (v - 20.0).abs() < 3.0), "{known:?}");
    let mean = known.iter().sum::<f32>() / known.len() as f32;
    assert!((mean - 20.0).abs() < 0.5, "{mean}");
    assert!((Gauges::calm(&g.cpu, at(89), SLOW).unwrap() - 20.0).abs() < 2.0);
    // ten times a second
    assert_eq!(g.memory.newest().1, 3_000_000.0);
    assert!((28..=31).contains(&g.memory.newest().0), "{}", g.memory.newest().0);
    assert!(g.memory.known(1..=28).count() >= 27);
}

#[test]
fn a_core_that_is_off_is_not_taken_for_a_busy_one() {
    let p = Phone::new("off");
    let g = gauges(None);
    let mut half = reading(1.0, 0.0, 0.0);
    half.cpus.truncate(5);
    Digest::default().take(&g, 1.0, half);
    let mut f = Fast::new(g.clone(), &p.0);
    for i in 0..10 {
        p.idle(at(i) * 4.0);
        f.sample(at(i));
    }
    assert!(g.cpu.newest().1 < 3.0, "{}", g.cpu.newest().1);
}

#[test]
fn what_a_vm_uses_is_that_of_one_core_and_a_pause_is_a_hole() {
    let p = Phone::new("vm");
    let g = gauges(Some("pixelos"));
    let mut f = Fast::new(g.clone(), &p.0);
    let mut sample = |i: u32| {
        // two and a half cores
        p.vm((at(i) * 2.5e6) as u64);
        f.sample(at(i));
    };
    (0..20).for_each(&mut sample);
    // more than half a second in which nobody measured
    (40..60).for_each(&mut sample);
    assert!(g.cpu.known(5..=20).all(|v| (v - 250.0).abs() < 0.1));
    assert_eq!((g.cpu.known(21..=43).count(), g.cpu.known(44..=60).count()), (0, 17));
    assert_eq!(g.memory.newest().0, 0, "its memory is not to be had this way");
    // one that doesn't run: no value, not a zero
    std::fs::remove_dir_all(p.0.join(VM)).unwrap();
    let g = gauges(Some("pixelos"));
    Fast::new(g.clone(), &p.0).sample(at(1));
    assert_eq!(g.cpu.newest().0, 0);
}

fn counted(at: f64, gpu: u64, vm: u64) -> Counted {
    let mut vms = [(0, 0); VMS];
    vms[3] = (key("pixelos"), vm);
    Counted { at: (at * 1e9) as u64, gpu, video: 240_000_000, vms }
}

#[test]
fn what_mothershipd_counts_becomes_the_gpus_load() {
    let p = Phone::new("gpu");
    let (all, one) = (gauges(None), gauges(Some("pixelos")));
    assert_eq!(all.counted(), None);
    let mut w = Writer::create(&p.0.join("run/mothership/meter"), None).unwrap();
    let mut f = [Fast::new(all.clone(), &p.0), Fast::new(one.clone(), &p.0)];
    f.iter_mut().for_each(|f| f.sample(at(0)));
    let mut without = 0;
    for i in 1..60 {
        // its own pace is the same, a little off ours; 60 % in all, 15 % for the VM
        let t = at(i) + 0.016;
        w.push(&counted(t, (t * 6e8) as u64, (t * 1.5e8) as u64));
        let before = ASKED.get();
        f.iter_mut().for_each(|f| f.sample(at(i) + 0.02));
        without += u32::from(ASKED.get() == before);
    }
    assert!(without >= 56, "{without} of 59: once a second it makes sure that it is still the same file");
    for (g, want) in [(&all, 60.0), (&one, 15.0)] {
        let known: Vec<f32> = g.gpu.known(8..=60).collect();
        assert!(known.len() >= 50 && known.iter().all(|v| (v - want).abs() < 0.1), "{known:?}");
        assert!((g.counted().unwrap() - 30.0).abs() < 1.0);
        assert_eq!(g.video(), 240_000_000);
    }
    // it counts ten times a second now, for that costs it less: a line, no holes
    for i in 1..30 {
        let t = at(59) + i as f64 * 0.1;
        w.push(&counted(t, (t * 6e8) as u64, 0));
        f[0].sample(t);
    }
    assert!((all.counted().unwrap() - 10.0).abs() < 1.0);
    let newest = all.gpu.newest().0;
    assert_eq!(all.gpu.known(70..=newest).count() as u32, newest - 69);
    // it ends: nobody counts
    drop(w);
    f[0].sample(at(59) + 5.0);
    assert_eq!(all.counted(), None);
}

#[test]
fn an_older_mothershipds_answers_are_joined_by_a_line_and_longer_silence_is_a_hole() {
    let g = gauges(None);
    for (i, load) in [(0, 10.0), (1, 30.0), (2, 20.0)] {
        g.seldom(0.01 + i as f64 * SELDOM, load);
    }
    assert!((g.gpu.get(31) - 20.0).abs() < 0.01 && (g.gpu.get(91) - 25.0).abs() < 0.01);
    g.seldom(0.01 + 5.0 * SELDOM, 50.0);
    assert_eq!(g.gpu.known(122..=300).count(), 0);
}

#[test]
fn the_slow_readings_become_rates() {
    let g = gauges(None);
    let mut d = Digest::default();
    let proc = |pid, name: &str, ticks| Process { pid, name: name.into(), ticks };
    let slow = |i: u32| {
        let t = (i as f64 + 0.5) * SLOW;
        Reading { net: (4000 * i as u64, 0), disk: (0, 1000 * i as u64), power: Some(Power { watts: 2.5, charging: false }), ..reading(t, 0.5, 0.0) }
    };
    for i in 0..9 {
        let r = match i {
            0 => Reading { processes: vec![proc(1, "a", 100), proc(2, "b", 100), proc(3, "c", 500)], ..slow(i) },
            8 => Reading { processes: vec![proc(1, "a", 200), proc(2, "b", 500), proc(3, "other", 900)], temps: [("gpu".to_string(), 44.0)].into(), ..slow(i) },
            _ => slow(i),
        };
        d.take(&g, r.t, r);
    }
    let s = g.slow().unwrap();
    assert_eq!((s.net, s.disk), (Some((16000.0, 0.0)), Some((0.0, 4000.0))));
    assert!(s.cores.len() == 8 && s.cores.values().all(|l| (l - 50.0).abs() < 3.0));
    // a pid that went to another program isn't counted
    assert_eq!(s.busiest.iter().map(|b| (b.name.as_str(), b.percent)).collect::<Vec<_>>(), [("b", 200.0), ("a", 50.0)]);
    assert_eq!(s.temps["gpu"], 44.0);
    assert_eq!((g.net.newest(), g.watts.newest()), ((9, 16000.0), (9, 2.5)));
    assert_eq!((g.top(&g.net, 50e3), g.top(&g.net, 1.0)), (50e3, 16000.0));
    // nobody looked for a while: nothing can be said about now, and there is a hole
    let late = slow(119);
    d.take(&g, late.t, Reading { processes: vec![proc(1, "a", 900)], ..late });
    let s = g.slow().unwrap();
    assert!(s.net.is_none() && s.cores.is_empty() && s.busiest.is_empty());
    d.take(&g, slow(120).t, slow(120));
    assert!(g.net.known(80..=119).count() == 0 && g.net.newest().1.is_finite());
}

/// Needs Linux's own /proc, and a machine that gives a thread a moment now and then.
#[test]
fn this_machine_is_measured_while_somebody_looks_and_not_any_longer() {
    let threads = || {
        let all = std::fs::read_dir("/proc/self/task").unwrap().flatten();
        all.filter(|t| std::fs::read_to_string(t.path().join("comm")).is_ok_and(|c| ["gauge", "gauge-slow"].contains(&c.trim()))).count()
    };
    let wait = |what: &str, f: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(60);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let g = Arc::new(Gauges::new(5.0, 30.0, 10.0, None));
    let run = Running::start(g.clone(), true, 5.0);
    wait("a second of measurements", &|| g.cpu.newest().0 > 30 && g.slow().is_some_and(|s| s.net.is_some()));
    assert!(g.cpu.known(1..=31).all(|v| (0.0..=100.0).contains(&v)));
    assert!(g.memory.newest().1 > 0.0);
    // the curves are out of sight: the page is still read
    run.graphs(false);
    std::thread::sleep(Duration::from_millis(100));
    let (before, slow) = (g.cpu.newest().0, g.net.newest().0);
    wait("the slow part goes on", &|| g.net.newest().0 > slow + 2);
    assert_eq!(g.cpu.newest().0, before);
    run.graphs(true);
    wait("seen again", &|| g.cpu.newest().0 > before + 5);
    drop(run);
    wait("its threads end", &|| threads() == 0);
}
