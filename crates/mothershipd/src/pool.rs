//! The VM pool at run time (mship_core::pool): every VM may use every CPU and the pool's RAM; what each gets follows
//! whether it is awake (its power vote), not which VM is shown. You can work in one VM while another still answers
//! (Android's notifications): both awake VMs share alike; a VM whose screen is off or that sleeps yields.
//!
//! - CPU: each VM runs in its own cgroup (`vm-<name>`, under mothershipd's delegated cgroup; the daemon itself in
//!   `daemon`): cpu.weight 100 while awake (active, idle, or no vote yet), 20 while its screen is off or it sleeps.
//!   Weights only matter while the CPUs are short: an idle VM leaves its cores to the others either way.
//! - RAM: every pass ([`due`]: 2 s while memory is short, rarer else, at once when the kernel reports memory pressure) reads each awake or dozing VM's balloon stats and the host's available memory, and moves
//!   balloons ([`plan`]): a VM short of free memory is lent more (awake VMs first) from what the host can spare
//!   above its floor; an awake VM that pages in from swap counts as short whatever it reports available (Android's
//!   lmkd and zram keep "available" near 1 GB by swapping, so it never looked short while it paged 1 GB through zram
//!   and stuttered on every unlock); when the host runs short, VMs give back their spare memory (dozing first), and a dozing VM is
//!   squeezed further (its guest frees caches or ends background apps) before the host would swap. A frozen VM is
//!   left as it is (its guest cannot answer). OOM kills a whole VM (memory.oom.group), never part of one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use mship_core::api::{Vote, VoteState};
use mship_core::{crosvm, pool};
use mship_host::vm;
use serde_json::Value;

const CGROUP_FS: &str = "/sys/fs/cgroup";
const MB: u64 = 1 << 20;

/// MB the host keeps available (MemAvailable) before VMs give back memory
const HOST_FLOOR_MB: i64 = 768;
/// MB above that floor lending leaves with the host, and MB above it taking back restores: between the two nothing
/// moves. Each move of the balloon splits the guest's huge pages (it takes single 4 KB pages from all over its RAM),
/// and the host rarely has a free 2 MB block to mend them with: lending to the floor and taking it back is what costs
const LEND_ABOVE_MB: i64 = 128;
const TAKE_ABOVE_MB: i64 = 128;
/// MB of free memory an awake / a dozing guest is kept at, when the host can spare it
const WANT_AWAKE_MB: u64 = 1024;
const WANT_DOZING_MB: u64 = 384;
/// a dozing guest squeezed for a short host keeps this much free
const SQUEEZE_FLOOR_MB: u64 = 128;
/// spare memory over its want a guest keeps while the host has room (its caches are host RAM too)
const TRIM_MB: u64 = 1024;
/// the host is comfortable above this (no trimming)
const COMFORT_MB: i64 = 2048;
/// most a balloon moves in one pass
const STEP_MB: u64 = 512;
/// least it moves (smaller changes are noise: page reporting and caches move that much all the time)
const MIN_MOVE_MB: u64 = 64;
/// an awake guest that paged in this much from swap since the last pass is short of memory
const PAGING_MB: u64 = 16;

/// the next pass: memory is short or moved just now, a VM is awake, all of them doze or there is none
const SHORT: Duration = Duration::from_secs(2);
const AWAKE: Duration = Duration::from_secs(5);
const DOZING: Duration = Duration::from_secs(30);

const WEIGHT_AWAKE: u32 = 100;
const WEIGHT_DOZING: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Awake,
    Dozing,
    Frozen,
}

pub fn class(v: &Vote) -> Class {
    match v.state {
        VoteState::Suspended => Class::Frozen,
        VoteState::ScreenOff | VoteState::Sleeping => Class::Dozing,
        VoteState::Active | VoteState::Idle | VoteState::Unknown => Class::Awake,
    }
}

/// A guest as the planner sees it (MB).
#[derive(Debug, Clone, PartialEq)]
pub struct Guest {
    pub name: String,
    pub class: Class,
    /// the guest's available memory
    pub avail: u64,
    /// all its RAM (inside and outside the balloon)
    pub size: u64,
    pub balloon: u64,
    /// of its RAM outside the balloon, what the host doesn't back yet: lent, but it will only show in the host's
    /// available memory once the guest uses it
    pub untouched: u64,
    /// it paged in from swap since the last pass (PAGING_MB or more)
    pub paging: bool,
}

fn want(c: Class) -> u64 {
    if c == Class::Awake { WANT_AWAKE_MB } else { WANT_DOZING_MB }
}

/// When to look again, pure. A guest falls short from its want (1 GB) down, not from nothing, and pressure on the host
/// is a kick of its own: the longer waits lose no reaction to a real shortage.
fn due(host_avail: u64, guests: &[Guest], moved: bool) -> Duration {
    let live = || guests.iter().filter(|g| g.class != Class::Frozen);
    let lacks = |g: &Guest| g.balloon >= MIN_MOVE_MB && (g.paging || g.avail < want(g.class));
    if live().next().is_some() && (moved || (host_avail as i64) < HOST_FLOOR_MB || live().any(|g| g.class == Class::Awake && lacks(g))) {
        SHORT
    } else if live().any(|g| g.class == Class::Awake) {
        AWAKE
    } else {
        DOZING
    }
}

/// One pass, pure: `host_avail` the host's MemAvailable (MB) -> new balloon sizes (MB) of the guests that change.
pub fn plan(host_avail: u64, guests: &[Guest]) -> BTreeMap<String, u64> {
    let mut spare = host_avail as i64 - HOST_FLOOR_MB;
    let mut out = BTreeMap::new();
    let max_balloon = |g: &Guest| g.size.saturating_sub(pool::GUEST_MIN_MB);
    let take = |g: &Guest, mb: u64, out: &mut BTreeMap<String, u64>, spare: &mut i64| {
        let b = out.get(&g.name).copied().unwrap_or(g.balloon);
        let mb = mb.min(STEP_MB).min(max_balloon(g).saturating_sub(b));
        if mb >= MIN_MOVE_MB {
            out.insert(g.name.clone(), b + mb);
            *spare += mb as i64;
        }
    };
    let live: Vec<&Guest> = guests.iter().filter(|g| g.class != Class::Frozen).collect();
    if spare < 0 {
        spare -= TAKE_ABOVE_MB;
        // the host is short: spare memory back first, dozing VMs before awake ones
        let mut order = live.clone();
        order.sort_by_key(|g| (std::cmp::Reverse(g.class), std::cmp::Reverse(g.avail.saturating_sub(want(g.class)))));
        for g in &order {
            if spare < 0 {
                take(g, g.avail.saturating_sub(want(g.class)).min((-spare) as u64), &mut out, &mut spare);
            }
        }
        // still short: squeeze dozing VMs below their want
        for g in order.iter().filter(|g| g.class == Class::Dozing) {
            if spare < 0 {
                let taken = out.get(&g.name).map_or(0, |b| b - g.balloon);
                let left = g.avail.saturating_sub(taken);
                take(g, left.saturating_sub(SQUEEZE_FLOOR_MB).min((-spare) as u64), &mut out, &mut spare);
            }
        }
        return out;
    }
    // lend to VMs short of free memory, awake ones first, the neediest first
    let mut lendable = spare - LEND_ABOVE_MB;
    let mut order = live.clone();
    order.sort_by_key(|g| (g.class, !g.paging, std::cmp::Reverse(want(g.class).saturating_sub(g.avail))));
    for g in &order {
        let mut short = want(g.class).saturating_sub(g.avail);
        if g.paging && g.class == Class::Awake {
            short = short.max(STEP_MB);
        }
        // what it was lent and doesn't use yet counts for both: it has that memory, and the host will miss it
        let lend = short.saturating_sub(g.untouched).min(STEP_MB).min(g.balloon)
            .min((lendable - g.untouched as i64).max(0) as u64);
        if lend >= MIN_MOVE_MB {
            out.insert(g.name.clone(), g.balloon - lend);
            spare -= lend as i64;
            lendable -= lend as i64;
        }
    }
    // trim: a guest holding much more than it wants (mostly caches) gives some back before the host gets tight
    if spare < COMFORT_MB - HOST_FLOOR_MB {
        for g in &live {
            let over = g.avail.saturating_sub(want(g.class) + TRIM_MB);
            if over > 0 && !g.paging && !out.contains_key(&g.name) {
                take(g, over, &mut out, &mut spare);
            }
        }
    }
    out
}

#[derive(Default)]
struct Seen {
    weight: u32,
    /// its launcher, and the RAM (MB) of the crosvm that one runs
    size: Option<(i32, u64)>,
    /// the guest's swap_in counter (bytes) at the last pass
    swap_in: Option<u64>,
}

pub struct Pool {
    /// mothershipd's cgroup (delegated), with the daemon in `daemon` and each VM in `vm-<name>`
    base: Option<PathBuf>,
    seen: Mutex<BTreeMap<String, Seen>>,
    /// VMs whose launcher isn't in its cgroup yet
    starting: Mutex<BTreeSet<String>>,
}

/// The cgroup of a VM that starts, kept (still empty) until this is dropped: once the launcher is in it.
pub struct Place<'a> {
    pub dir: PathBuf,
    pool: &'a Pool,
    vm: String,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.pool.starting().remove(&self.vm);
    }
}

fn wr(p: impl AsRef<Path>, v: &str) -> std::io::Result<()> {
    std::fs::write(p, v)
}

impl Pool {
    /// Set up the cgroups (mothershipd.service has Delegate=yes); without them VMs still run, unweighted.
    pub fn new() -> Self {
        let base = Self::setup().map_err(|e| println!("pool: no cgroups ({e}): VMs run unweighted")).ok();
        Self { base, seen: Mutex::default(), starting: Mutex::default() }
    }

    fn starting(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.starting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn setup() -> std::io::Result<PathBuf> {
        let own = std::fs::read_to_string("/proc/self/cgroup")?;
        let rel = own.lines().find_map(|l| l.strip_prefix("0::")).ok_or(std::io::ErrorKind::NotFound)?;
        let base = Path::new(CGROUP_FS).join(rel.trim_start_matches('/'));
        if base.file_name().is_some_and(|n| n == "daemon") {
            return Ok(base.parent().unwrap().to_path_buf()); // set up already
        }
        // a cgroup with children holds no processes itself: the daemon (and whatever it started) moves to `daemon`
        let daemon = base.join("daemon");
        let _ = std::fs::create_dir(&daemon);
        for pid in std::fs::read_to_string(base.join("cgroup.procs"))?.lines() {
            let _ = wr(daemon.join("cgroup.procs"), pid);
        }
        wr(base.join("cgroup.subtree_control"), "+cpu +memory")?;
        // VMs of an earlier daemon are gone (the unit's processes stop with it): their empty cgroups go too
        for e in std::fs::read_dir(&base)?.flatten() {
            if e.file_name().to_string_lossy().starts_with("vm-") {
                let _ = std::fs::remove_dir(e.path());
            }
        }
        Ok(base)
    }

    /// The cgroup a VM's launcher starts in (created, awake), or None without cgroups.
    pub fn cgroup(&self, vm: &str) -> Option<Place<'_>> {
        let d = self.base.as_ref()?.join(format!("vm-{vm}"));
        self.starting().insert(vm.into()); // before it is there: a pass must not take it for an ended VM's
        let place = Place { dir: d.clone(), pool: self, vm: vm.into() };
        if let Err(e) = std::fs::create_dir(&d)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            println!("pool: {vm}: no cgroup: {e}");
            return None;
        }
        let _ = wr(d.join("memory.oom.group"), "1");
        let _ = wr(d.join("cpu.weight"), &WEIGHT_AWAKE.to_string());
        self.seen.lock().unwrap().insert(vm.into(), Seen { weight: WEIGHT_AWAKE, ..Default::default() });
        Some(place)
    }

    /// A pass: CPU weights and balloons from the power votes. When the next one is due.
    pub fn tick(&self, votes: &BTreeMap<String, Vote>) -> Duration {
        let running: BTreeMap<String, Class> = vm::running_dirs()
            .into_iter()
            .filter_map(|d| {
                let n = d.file_name()?.to_string_lossy().into_owned();
                Some((n.clone(), votes.get(&n).map(class).unwrap_or(Class::Awake)))
            })
            .collect();
        self.weights(&running);
        let mut guests: Vec<Guest> = Vec::new();
        {
            let mut seen = self.seen.lock().unwrap();
            for (n, c) in running.iter().filter(|(_, c)| **c != Class::Frozen) {
                let d = Path::new(vm::VMS).join(n);
                let s = seen.entry(n.clone()).or_default();
                let Some(launcher) = vm::pid(&d) else { continue };
                if s.size.is_none_or(|(l, _)| l != launcher) {
                    s.size = crosvm_mem_mb(&d).map(|mb| (launcher, mb));
                }
                let Some((_, size)) = s.size else { continue };
                let Some((mut g, swap_in)) = crosvm::balloon_stats(&vm::socket(&d)).ok().and_then(|v| parse_stats(n, *c, size, &v)) else { continue };
                g.paging = matches!((s.swap_in, swap_in), (Some(a), Some(b)) if b.saturating_sub(a) >= PAGING_MB * MB);
                s.swap_in = swap_in;
                g.untouched = (g.size.saturating_sub(g.balloon)).saturating_sub(backed_mb(&d).unwrap_or(u64::MAX));
                guests.push(g);
            }
        }
        let host_avail = pool::host_available_mb();
        let changes = plan(host_avail, &guests);
        let next = due(host_avail, &guests, !changes.is_empty());
        let mut seen = self.seen.lock().unwrap();
        for (n, mb) in changes {
            let g = guests.iter().find(|g| g.name == n).unwrap();
            if let Err(e) = crosvm::balloon(&vm::socket(&Path::new(vm::VMS).join(&n)), mb * MB) {
                println!("pool: {n}: balloon: {e}");
                continue;
            }
            println!("pool: {n} ({:?}, {} MB free{}): {:.1} -> {:.1} GB of {:.1} GB", g.class, g.avail,
                     if g.paging { ", paging" } else { "" },
                     (g.size - g.balloon) as f64 / 1024.0, (g.size - mb) as f64 / 1024.0, g.size as f64 / 1024.0);
        }
        seen.retain(|n, _| running.contains_key(n));
        drop(seen);
        self.tidy(&running);
        next
    }

    fn weights(&self, running: &BTreeMap<String, Class>) {
        let Some(base) = &self.base else { return };
        let mut seen = self.seen.lock().unwrap();
        for (n, c) in running {
            let w = if *c == Class::Dozing { WEIGHT_DOZING } else { WEIGHT_AWAKE };
            let s = seen.entry(n.clone()).or_default();
            if s.weight != w && wr(base.join(format!("vm-{n}")).join("cpu.weight"), &w.to_string()).is_ok() {
                s.weight = w;
            }
        }
    }

    /// Remove the cgroups of VMs that ended.
    fn tidy(&self, running: &BTreeMap<String, Class>) {
        self.tidy_with(running, |d| std::fs::read_to_string(d.join("cgroup.procs")).is_ok_and(|p| p.trim().is_empty()));
    }

    fn tidy_with(&self, running: &BTreeMap<String, Class>, empty: impl Fn(&Path) -> bool) {
        let Some(base) = &self.base else { return };
        let starting = self.starting(); // held: no start comes between the look and the removal
        for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(vm) = name.strip_prefix("vm-")
                && !running.contains_key(vm)
                && !starting.contains(vm)
                && empty(&e.path())
            {
                let _ = std::fs::remove_dir(e.path());
            }
        }
    }
}

/// The RAM (MB) of the crosvm running the VM in `d`: its `--mem size=N` (a guest's total may or may not exclude its
/// balloon: Linux's does unless deflate-on-OOM, Android's does not).
fn crosvm_mem_mb(d: &Path) -> Option<u64> {
    mship_core::vmm::of(d).into_iter().find_map(|p| {
        let raw = std::fs::read(format!("/proc/{p}/cmdline")).ok()?;
        let args: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
        let i = args.iter().position(|a| *a == b"--mem")?;
        let v = std::str::from_utf8(args.get(i + 1)?).ok()?;
        v.split(',').find_map(|kv| kv.strip_prefix("size="))?.parse().ok()
    })
}

/// What the host holds of a VM's RAM (MB), in memory or swapped out: the shared memory of the crosvm running it.
fn backed_mb(d: &Path) -> Option<u64> {
    mship_core::vmm::of(d).into_iter().filter_map(|p| shmem_mb(&std::fs::read_to_string(format!("/proc/{p}/status")).ok()?)).max()
}

fn shmem_mb(status: &str) -> Option<u64> {
    let kb = |k: &str| status.lines().find_map(|l| l.strip_prefix(k)?.split_whitespace().next()?.parse::<u64>().ok());
    Some((kb("RssShmem:")? + kb("VmSwap:").unwrap_or(0)) / 1024)
}

/// crosvm's balloon stats (the guest answers) -> the guest and its swap_in counter (bytes).
fn parse_stats(vm: &str, class: Class, size: u64, r: &Value) -> Option<(Guest, Option<u64>)> {
    let balloon = r["balloon_actual"].as_u64()? / MB;
    let s = &r["stats"];
    let avail = s["available_memory"].as_u64().or(s["free_memory"].as_u64())? / MB;
    Some((Guest { name: vm.into(), class, avail, size, balloon, untouched: 0, paging: false }, s["swap_in"].as_u64()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(name: &str, class: Class, avail: u64, balloon: u64) -> Guest {
        Guest { name: name.into(), class, avail, size: 6000, balloon, untouched: 0, paging: false }
    }

    #[test]
    fn a_starting_vms_cgroup_stays_until_its_launcher_is_in_it() {
        let base = std::env::temp_dir().join(format!("mship-pool-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let pool = Pool { base: Some(base.clone()), seen: Mutex::default(), starting: Mutex::default() };
        // unlike a cgroup, a plain directory must be emptied before rmdir
        let gone = |d: &Path| {
            let _ = std::fs::remove_file(d.join("memory.oom.group"));
            let _ = std::fs::remove_file(d.join("cpu.weight"));
            pool.tidy_with(&BTreeMap::new(), |_| true);
            !d.exists()
        };
        let place = pool.cgroup("a").unwrap();
        let d = place.dir.clone();
        assert!(!gone(&d), "removed before the launcher was in it");
        // started again after a kill: the ended VM's cgroup is still there
        assert!(!gone(&d));
        drop(place);
        assert!(gone(&d), "an ended VM's cgroup goes");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn an_awake_vm_that_pages_gets_memory_although_it_reports_enough() {
        // Android keeps ~1.2 GB "available" by swapping: paging decides
        let mut a = g("android", Class::Awake, 1200, 2800);
        assert!(plan(2600, std::slice::from_ref(&a)).is_empty());
        a.paging = true;
        assert_eq!(plan(2600, std::slice::from_ref(&a)).get("android"), Some(&(2800 - 512)));
        // and is not trimmed back while it pages (a tight host would trim 3000 MB available otherwise)
        let mut big = g("android", Class::Awake, 3000, 1000);
        big.paging = true;
        assert!(plan(1500, &[big]).get("android").is_none_or(|b| *b <= 1000));
    }

    #[test]
    fn lends_to_awake_vms_first() {
        // 1 GB to lend: the awake VM short of 800 MB gets it before the dozing one
        let p = plan(1792 + LEND_ABOVE_MB as u64, &[g("android", Class::Dozing, 100, 2000), g("ubuntu", Class::Awake, 224, 3000)]);
        assert_eq!(p.get("ubuntu"), Some(&(3000 - 512)));
        assert_eq!(p.get("android"), Some(&(2000 - 284)));
    }

    #[test]
    fn a_short_host_takes_spare_memory_dozing_first() {
        let p = plan(500, &[g("android", Class::Dozing, 900, 2000), g("ubuntu", Class::Awake, 3000, 0)]);
        // 268 MB short, and 128 to stay clear of the floor: the dozing VM's spare (516 MB over its want) covers it
        assert_eq!(p.get("android"), Some(&(2000 + 268 + 128)));
        assert_eq!(p.get("ubuntu"), None);
    }

    #[test]
    fn a_short_host_squeezes_dozing_vms_not_awake_ones() {
        let p = plan(200, &[g("android", Class::Dozing, 384, 2000), g("ubuntu", Class::Awake, 1024, 0)]);
        assert_eq!(p.get("android"), Some(&(2000 + 256)));
        assert_eq!(p.get("ubuntu"), None);
    }

    #[test]
    fn frozen_vms_are_left_alone() {
        assert!(plan(100, &[g("android", Class::Frozen, 3000, 0)]).is_empty());
    }

    #[test]
    fn trims_big_caches_only_when_the_host_is_tight() {
        let guests = [g("ubuntu", Class::Awake, 3000, 0)];
        assert!(plan(4000, &guests).is_empty());
        assert_eq!(plan(1500, &guests).get("ubuntu"), Some(&512));
    }

    #[test]
    fn never_balloons_below_the_minimum() {
        let p = plan(100, &[g("android", Class::Dozing, 5000, 4900)]);
        assert_eq!(p.get("android"), Some(&(6000 - pool::GUEST_MIN_MB)));
    }

    #[test]
    fn memory_it_was_lent_and_does_not_use_yet_counts() {
        let mut a = g("android", Class::Awake, 1200, 2800);
        a.paging = true;
        a.untouched = 512; // the last loan: nothing more until it is used
        assert!(plan(2600, std::slice::from_ref(&a)).is_empty());
        a.untouched = 200;
        assert_eq!(plan(2600, std::slice::from_ref(&a)).get("android"), Some(&(2800 - 312)));
        assert!(plan(1100, &[a]).is_empty()); // of the 332 above the floor, 200 are still to be used
        assert_eq!(shmem_mb("VmRSS:\t 4096 kB\nRssShmem:\t 3413000 kB\nVmSwap:\t 1024 kB\n"), Some(3334));
    }

    #[test]
    fn a_loan_is_not_taken_back() {
        // Android uses whatever it is lent and pages until it has 3900 MB; `room` is what the host can back
        for room in (4100..4800).step_by(50) {
            let (mut out, mut used, mut taken) = (3300u64, 3300u64, 0);
            for _ in 0..100 {
                let mut a = Guest { size: 3996, untouched: out - used, ..g("android", Class::Awake, 1400, 3996 - out) };
                a.paging = out < 3900;
                if let Some(b) = plan(room - used, &[a]).get("android") {
                    taken += u32::from(3996 - b < out);
                    out = 3996 - b;
                }
                used = (used + 60).min(out);
            }
            assert!(taken == 0 && out + 64 + 128 + HOST_FLOOR_MB as u64 >= room.min(3900 + 768), "room {room}: taken {taken}, at {out} MB");
        }
    }

    #[test]
    fn looks_often_only_while_memory_is_short() {
        let calm = g("android", Class::Awake, 1500, 2000);
        assert_eq!(due(2000, std::slice::from_ref(&calm), false), AWAKE);
        assert_eq!(due(2000, std::slice::from_ref(&calm), true), SHORT);
        assert_eq!(due(500, std::slice::from_ref(&calm), false), SHORT);
        assert_eq!(due(2000, &[Guest { paging: true, ..calm.clone() }], false), SHORT);
        assert_eq!(due(2000, &[g("android", Class::Awake, 700, 2000)], false), SHORT);
        assert_eq!(due(2000, &[g("android", Class::Awake, 700, 0)], false), AWAKE); // nothing left to lend it
        assert_eq!(due(2000, &[g("android", Class::Dozing, 300, 2000)], false), DOZING);
        assert_eq!(due(2000, &[g("android", Class::Frozen, 300, 2000)], false), DOZING);
        assert_eq!(due(500, &[], false), DOZING);
    }

    #[test]
    fn reads_crosvm_stats() {
        let v = serde_json::json!({"stats": {"swap_in": null, "free_memory": 524288000, "total_memory": 3221225472u64,
                                             "available_memory": 1073741824}, "balloon_actual": 3221225472u64});
        assert_eq!(parse_stats("x", Class::Awake, 6144, &v), Some((Guest { name: "x".into(), class: Class::Awake, avail: 1024,
                                                                      size: 6144, balloon: 3072, untouched: 0, paging: false }, None)));
    }
}
