//! What the performance graphs need from root, many times a second: how long the GPU worked, in all and for each VM. Counted
//! only while a client subscribes to the topic `meter`, and handed on in a small mapped file ([`mship_core::meter`]): no
//! message, no process and no allocation for a reading.
//!
//! The GPU's time stands in the fdinfo of every DRM client. Those files stay open; which there are is asked once a second, from
//! the driver's own list of its clients.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mship_core::api::Topic;
use mship_core::meter::{self, Counted, Source, VMS, Writer};
use serde_json::{Value, json};

use crate::hub::Hub;

/// readings a second
const HZ: f64 = 30.0;
/// The driver goes through all buffers of a client for its fdinfo. However many there are, this much of one core is enough:
/// then there are fewer readings.
const SHARE: f64 = 0.03;
const SCAN: Duration = Duration::from_secs(1);
/// without the driver's list every process has to be looked at
const SCAN_ALL: Duration = Duration::from_secs(5);

struct Client {
    info: Source,
    pid: u32,
    /// its VM's place in the reading
    vm: Option<usize>,
    /// its counter when it was last read: one that comes late brings nothing of its past
    ns: u64,
}

/// The GPU's clients.
struct Clients {
    root: PathBuf,
    open: BTreeMap<u64, Client>,
    counted: Counted,
    buf: Box<[u8]>,
}

/// The driver's list (debugfs, dri/*/clients): each client's number and process. The process name in front may have blanks in
/// it, but its column has a fixed width.
fn listed(text: &str) -> impl Iterator<Item = (u64, u32)> + '_ {
    text.lines().skip(1).filter_map(|l| {
        let pid = l.get(20..)?.split_whitespace().next()?.parse().ok()?;
        Some((l.split_whitespace().last()?.parse().ok()?, pid))
    })
}

/// The VM whose cgroup this is (/proc/<pid>/cgroup).
fn vm_of(cgroup: &str) -> Option<&str> {
    cgroup.trim().split('/').find_map(|d| d.strip_prefix("vm-")).filter(|v| !v.is_empty())
}

impl Clients {
    fn new(root: &Path) -> Clients {
        Clients {
            root: root.into(),
            open: BTreeMap::new(),
            counted: Counted { at: 0, gpu: 0, video: 0, vms: [(0, 0); VMS] },
            buf: vec![0; 4096].into(),
        }
    }

    /// Who is there now, and what else changes slowly. How long until it is worth asking again.
    fn scan(&mut self) -> Duration {
        self.counted.video = mship_host::resources::video_clock();
        let dirs = std::fs::read_dir(self.root.join("sys/kernel/debug/dri")).into_iter().flatten().flatten();
        let lists: Vec<String> = dirs.filter_map(|d| std::fs::read_to_string(d.path().join("clients")).ok()).collect();
        if lists.is_empty() {
            let all = std::fs::read_dir(self.root.join("proc")).into_iter().flatten().flatten();
            let pids: Vec<u32> = all.filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
            pids.into_iter().for_each(|p| self.look(p));
            return SCAN_ALL;
        }
        let now: BTreeMap<u64, u32> = lists.iter().flat_map(|l| listed(l)).collect();
        self.open.retain(|id, _| now.contains_key(id));
        let new: BTreeSet<u32> = now.iter().filter(|(id, _)| !self.open.contains_key(id)).map(|(_, pid)| *pid).collect();
        new.into_iter().for_each(|p| self.look(p));
        SCAN
    }

    /// The clients a process has open.
    fn look(&mut self, pid: u32) {
        let dir = self.root.join(format!("proc/{pid}"));
        for fd in std::fs::read_dir(dir.join("fd")).into_iter().flatten().flatten() {
            if !std::fs::read_link(fd.path()).is_ok_and(|l| l.starts_with("/dev/dri/")) {
                continue;
            }
            let Some(info) = Source::open(dir.join("fdinfo").join(fd.file_name())) else { continue };
            let Some((id, ns)) = info.read(&mut self.buf).and_then(meter::client) else { continue };
            // a second descriptor of the same client, in this process or another
            if !self.open.contains_key(&id) {
                let cgroup = std::fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
                let vm = vm_of(&cgroup).and_then(|v| self.place(meter::key(v)));
                self.open.insert(id, Client { info, pid, vm, ns });
            }
        }
    }

    /// A VM's place in the reading; None: all are taken by VMs that still run.
    fn place(&mut self, key: u64) -> Option<usize> {
        let vms = &self.counted.vms;
        let i = vms.iter().position(|v| v.0 == key).or_else(|| vms.iter().position(|v| v.0 == 0)).or_else(|| {
            (0..VMS).find(|i| self.open.values().all(|c| c.vm != Some(*i)))
        })?;
        if self.counted.vms[i].0 != key {
            self.counted.vms[i] = (key, 0);
        }
        Some(i)
    }

    /// What the GPU did since the last reading, added up.
    fn read(&mut self) -> &Counted {
        let Clients { open, counted, buf, .. } = self;
        open.retain(|id, c| match c.info.read(buf).and_then(meter::client) {
            Some((i, ns)) if i == *id => {
                let more = ns.saturating_sub(c.ns);
                c.ns = ns;
                counted.gpu += more;
                if let Some(vm) = c.vm {
                    counted.vms[vm].1 += more;
                }
                true
            }
            // closed
            _ => false,
        });
        counted.at = meter::monotonic_ns();
        counted
    }
}

fn cpu_time() -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// How many steps of the grid until the next reading, if one costs this much (s).
fn stride(cost: f64) -> u32 {
    (cost * HZ / SHARE).ceil().clamp(1.0, 2.0 * HZ) as u32
}

/// Count until nobody wants it any more.
fn count(hub: &Hub, root: &Path, mut out: Writer) {
    let (begin, used) = (Instant::now(), cpu_time());
    let mut clients = Clients::new(root);
    let mut scan = begin;
    let (mut step, mut n, mut cost) = (0u64, 0u64, 0.0);
    while hub.wanted(Topic::Meter) {
        let now = Instant::now();
        if now >= scan {
            scan = now + clients.scan();
        }
        let before = cpu_time();
        out.push(clients.read());
        n += 1;
        let took = (cpu_time() - before).as_secs_f64();
        cost = if n == 1 { took } else { cost + (took - cost) * 0.1 };
        // on the grid; what a busy phone missed is not made up for
        let at = (begin.elapsed().as_secs_f64() * HZ) as u64;
        step = (step + stride(cost) as u64).max(at + 1);
        std::thread::sleep((begin + Duration::from_secs_f64(step as f64 / HZ)).saturating_duration_since(Instant::now()));
    }
    let (s, cpu) = (begin.elapsed().as_secs_f64(), (cpu_time() - used).as_secs_f64());
    println!(
        "meter: {n} readings in {s:.1} s ({:.1} a second), {:.0} µs each, {:.1} % of a core with the search; {} GPU clients in {} processes",
        n as f64 / s,
        cost * 1e6,
        cpu / s * 100.0,
        clients.open.len(),
        clients.open.values().map(|c| c.pid).collect::<BTreeSet<_>>().len()
    );
}

/// The thread: asleep until somebody subscribes.
pub fn serve(hub: &Hub, root: &Path, path: &Path, group: Option<u32>) -> ! {
    loop {
        hub.wait_wanted(Topic::Meter);
        once(hub, root, path, group);
    }
}

/// One time that somebody looks.
fn once(hub: &Hub, root: &Path, path: &Path, group: Option<u32>) {
    match Writer::create(path, group) {
        Ok(w) => {
            hub.set(Topic::Meter, json!({ "file": path }));
            count(hub, root, w);
            hub.set(Topic::Meter, Value::Null);
        }
        Err(e) => {
            println!("{}: {e}", path.display());
            // the same would happen at once again
            while hub.wanted(Topic::Meter) {
                std::thread::sleep(SCAN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Client as Listener;
    use mship_core::meter::Counters;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    const HEAD: &str = "             command  tgid dev master a   uid      magic                                                             name                   id\n";

    /// A phone with GPU clients: (number, process, its cgroup, ns).
    struct Phone(PathBuf);

    impl Phone {
        fn new(name: &str, clients: &[(u64, u32, &str, u64)]) -> Phone {
            let p = Phone(std::env::temp_dir().join(format!("mship-meter-{}-{name}", std::process::id())));
            let _ = std::fs::remove_dir_all(&p.0);
            std::fs::create_dir_all(&p.0).unwrap();
            for &(id, pid, cgroup, ns) in clients {
                let dir = p.0.join(format!("proc/{pid}"));
                std::fs::create_dir_all(dir.join("fd")).unwrap();
                std::fs::create_dir_all(dir.join("fdinfo")).unwrap();
                std::fs::write(dir.join("cgroup"), format!("0::/system.slice/{cgroup}\n")).unwrap();
                std::os::unix::fs::symlink("/dev/dri/renderD128", dir.join(format!("fd/{id}"))).unwrap();
                std::os::unix::fs::symlink("/dev/null", dir.join(format!("fd/{}", id + 100))).unwrap();
                p.worked(id, pid, ns);
            }
            p.list(clients);
            p
        }

        fn worked(&self, id: u64, pid: u32, ns: u64) {
            let text = format!("pos:\t0\ndrm-driver:\tmsm\ndrm-client-id:\t{id}\ndrm-engine-gpu:\t{ns} ns\n");
            std::fs::write(self.0.join(format!("proc/{pid}/fdinfo/{id}")), text).unwrap();
        }

        fn list(&self, clients: &[(u64, u32, &str, u64)]) {
            let dir = self.0.join("sys/kernel/debug/dri/0");
            std::fs::create_dir_all(&dir).unwrap();
            let line = |c: &(u64, u32, &str, u64)| format!("{:>20} {:5}   0   n    n  1000          0 {:>64} {:>20}\n", "a b c", c.1, "<unset>", c.0);
            std::fs::write(dir.join("clients"), HEAD.to_string() + &clients.iter().map(line).collect::<String>()).unwrap();
        }
    }

    impl Drop for Phone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_gpus_time_is_added_up_for_all_and_for_each_vm() {
        let all = [(3, 10, "mship-home.service", 500), (4, 11, "mothershipd.service/vm-android", 1000), (5, 11, "mothershipd.service/vm-android", 70)];
        let p = Phone::new("all", &all);
        let mut c = Clients::new(&p.0);
        assert_eq!(c.scan(), SCAN);
        assert_eq!(c.open.len(), 3);
        // what was before doesn't count
        let android = meter::key("android");
        let read = |c: &mut Clients| (c.read().gpu, c.counted.vm(android));
        assert_eq!(read(&mut c), (0, Some(0)));
        p.worked(3, 10, 600);
        p.worked(4, 11, 1010);
        p.worked(5, 11, 71);
        assert_eq!(read(&mut c), (111, Some(11)));
        // one goes: what it did stays
        p.list(&all[..2]);
        c.scan();
        p.worked(4, 11, 1020);
        assert_eq!((c.open.len(), read(&mut c)), (2, (121, Some(21))));
    }

    #[test]
    fn without_the_drivers_list_each_process_is_looked_at_less_often() {
        let p = Phone::new("no-list", &[(3, 10, "mship-home.service", 500)]);
        std::fs::remove_dir_all(p.0.join("sys")).unwrap();
        let mut c = Clients::new(&p.0);
        assert_eq!((c.scan(), c.open.len()), (SCAN_ALL, 1));
    }

    #[test]
    fn a_new_vm_takes_the_place_of_one_that_is_gone() {
        let p = Phone::new("places", &[]);
        let mut c = Clients::new(&p.0);
        assert!((0..VMS as u64).all(|i| c.place(i + 1) == Some(i as usize)));
        assert_eq!((c.place(3), c.place(99)), (Some(2), Some(0)));
        assert_eq!(c.counted.vms[0], (99, 0));
    }

    #[test]
    fn readings_that_cost_much_are_fewer() {
        assert_eq!([0.0, 0.0001, 0.0009].map(stride), [1; 3]);
        assert_eq!((stride(0.0015), stride(0.0095), stride(5.0)), (2, 10, 60));
    }

    #[test]
    fn the_lists_of_the_kernel() {
        assert_eq!(vm_of("0::/system.slice/mothershipd.service/vm-android\n"), Some("android"));
        assert_eq!(vm_of("0::/system.slice/mothershipd.service/daemon\n"), None);
        let text = format!("{HEAD}{:>20} {:5}   0   y    y     0          1 {:>64} {:>20}\n", "my 7 vm", 1234, "a 5 b", 42);
        assert_eq!(listed(&text).collect::<Vec<_>>(), [(42, 1234)]);
        assert_eq!(listed("").count(), 0);
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn it_counts_while_somebody_subscribes_and_ends_with_the_connection() {
        let p = Phone::new("ends", &[(3, 10, "mship-home.service", 500)]);
        let path = p.0.join("meter");
        let hub: Arc<Hub> = Arc::default();
        let asleep = {
            let (hub, root, path) = (hub.clone(), p.0.clone(), path.clone());
            std::thread::spawn(move || {
                let before = cpu_time();
                hub.wait_wanted(Topic::Meter);
                let slept = cpu_time() - before;
                once(&hub, &root, &path, None);
                slept
            })
        };
        // somebody who wants something else doesn't start it
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let c = Arc::new(Listener::new(ours, 1000));
        hub.add(c.clone());
        hub.topics(&c, |t| t.extend([Topic::Power]));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!path.exists() && !asleep.is_finished());
        hub.topics(&c, |t| t.extend([Topic::Meter]));
        until("the file", || hub.get(Topic::Meter) != Value::Null);
        let r = std::sync::Mutex::new(Counters::open(&path).unwrap());
        until("a reading", || r.lock().unwrap().next().is_some());
        hub.drop_client(&c);
        let slept = asleep.join().unwrap();
        assert!(slept < Duration::from_millis(5), "{slept:?}");
        assert!(!path.exists() && hub.get(Topic::Meter) == Value::Null);
    }
}
