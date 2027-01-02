//! Measuring many times a second without being the load itself: files that stay open and are read into one buffer, numbers
//! taken from the bytes, rates over a short window. Nothing here allocates once it is set up.
//!
//! - [`Source`]: a file of /proc, /sys or a cgroup that is read again and again
//! - [`Rate`]: how fast a counter grows, over the last tenth of a second or so
//! - [`Counters`]: what only root can read, as mothershipd hands it on: a small mapped file, written only while somebody
//!   subscribes to the topic `meter`

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, fence};

/// where mothershipd writes [`Counters`]
pub const COUNTERS: &str = "/run/mothership/meter";

/// CLOCK_MONOTONIC in ns: what the kernel's own times and [`Counters`] go by.
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// A file whose text is made anew each time it is read from its start.
#[derive(Debug)]
pub struct Source(File);

impl Source {
    pub fn open(path: impl AsRef<Path>) -> Option<Source> {
        File::open(path).ok().map(Source)
    }

    /// What it says now: its first page or less. None: it is gone (the process, the cgroup), or says nothing.
    pub fn read<'a>(&self, buf: &'a mut [u8]) -> Option<&'a [u8]> {
        let n = self.piece(buf, 0)?;
        (n > 0).then_some(&buf[..n])
    }

    /// All it says now, as far as `buf` goes: the kernel gives a long list page by page.
    pub fn all<'a>(&self, buf: &'a mut [u8]) -> Option<&'a [u8]> {
        let mut n = 0;
        while n < buf.len() {
            match self.piece(&mut buf[n..], n as u64)? {
                0 => break,
                k => n += k,
            }
        }
        (n > 0).then_some(&buf[..n])
    }

    fn piece(&self, buf: &mut [u8], at: u64) -> Option<usize> {
        loop {
            match self.0.read_at(buf, at) {
                Ok(n) => return Some(n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    /// A file that is one number.
    pub fn number(&self) -> Option<u64> {
        number(self.read(&mut [0; 32])?)
    }
}

/// The first number in it. None: there is none, or it is too large.
pub fn number(s: &[u8]) -> Option<u64> {
    let from = s.iter().position(u8::is_ascii_digit)?;
    s[from..].iter().take_while(|c| c.is_ascii_digit()).try_fold(0u64, |n, c| n.checked_mul(10)?.checked_add((c - b'0') as u64))
}

/// What stands after `key` at the start of a line.
pub fn after<'a>(s: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    s.split(|c| *c == b'\n').find_map(|l| l.strip_prefix(key))
}

/// /proc/uptime: the idle time of all cores added up, in hundredths of a second. The kernel counts it in ns for a core whose
/// tick is stopped, else in ticks; waiting for a disk is not in it, and a core that is off adds nothing.
pub fn idle(uptime: &[u8]) -> Option<u64> {
    let s = &uptime[uptime.iter().position(|c| *c == b' ')? + 1..];
    let dot = s.iter().position(|c| *c == b'.')?;
    number(&s[..dot])?.checked_mul(100)?.checked_add(number(s.get(dot + 1..dot + 3)?)?)
}

/// /proc/meminfo: (all of it, what is free for programs), in kB.
pub fn memory(meminfo: &[u8]) -> Option<(u64, u64)> {
    Some((number(after(meminfo, b"MemTotal:")?)?, number(after(meminfo, b"MemAvailable:")?)?))
}

/// The fdinfo of a DRM client of the msm driver: its id, and for how long the GPU worked for it (ns).
pub fn client(fdinfo: &[u8]) -> Option<(u64, u64)> {
    let driver = after(fdinfo, b"drm-driver:")?;
    if driver.trim_ascii() != b"msm" {
        return None;
    }
    Some((number(after(fdinfo, b"drm-client-id:")?)?, after(fdinfo, b"drm-engine-gpu:").and_then(number).unwrap_or(0)))
}

const WINDOW: usize = 32;

/// How fast a counter grows.
#[derive(Debug, Clone)]
pub struct Rate {
    /// at least this long (s): a counter in steps of 10 ms says nothing over less
    over: f64,
    /// readings further apart than this say nothing about now
    gap: f64,
    /// (when, the counter), a ring
    last: [(f64, u64); WINDOW],
    next: usize,
    n: usize,
}

impl Rate {
    pub fn new(over: f64, gap: f64) -> Rate {
        Rate { over, gap, last: [(0.0, 0); WINDOW], next: 0, n: 0 }
    }

    fn back(&self, i: usize) -> (f64, u64) {
        self.last[(self.next + WINDOW - 1 - i) % WINDOW]
    }

    /// A reading at `t` (s). Its growth per second since the last reading that is old enough; None: there is none yet.
    pub fn push(&mut self, t: f64, counter: u64) -> Option<f64> {
        if self.n > 0 {
            let (before, had) = self.back(0);
            // a counter that goes back is another one: its program was started again
            if t - before > self.gap || t < before || counter < had {
                self.n = 0;
            }
        }
        self.last[self.next] = (t, counter);
        self.next = (self.next + 1) % WINDOW;
        self.n = (self.n + 1).min(WINDOW);
        // the clock's own small steps don't make a window one reading longer
        let (from, had) = (1..self.n).map(|i| self.back(i)).find(|(at, _)| t - at >= self.over - 1e-4)?;
        Some((counter - had) as f64 / (t - from))
    }

    pub fn clear(&mut self) {
        self.n = 0;
    }
}

/// the VMs that find a place in [`Counters`]
pub const VMS: usize = 16;
/// readings kept: at 60 a second a reader may be half a second late
const KEPT: usize = 32;
const MAGIC: u64 = u64::from_le_bytes(*b"MSHMETR1");
/// its number, when, the GPU's time, the video decoder's clock, then each VM's name as a hash and its GPU's time
const WORDS: usize = 4 + 2 * VMS;
/// the magic, and the number of the newest reading
const HEAD: usize = 2;
const SIZE: usize = (HEAD + KEPT * WORDS) * 8;

/// One reading of what only root sees: counters, whoever reads makes rates of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    /// [`monotonic_ns`]
    pub at: u64,
    /// how long the GPU worked, for everybody (ns, from some beginning)
    pub gpu: u64,
    /// the video decoder's clock now (Hz); 0: it rests, or there is none
    pub video: u64,
    /// (a VM's [`key`], the GPU's time for it); 0: an empty place
    pub vms: [(u64, u64); VMS],
}

impl Counted {
    pub fn vm(&self, key: u64) -> Option<u64> {
        self.vms.iter().find(|v| v.0 == key).map(|v| v.1)
    }
}

/// A VM's directory name as a number, never 0 (FNV-1a).
pub fn key(vm: &str) -> u64 {
    vm.bytes().fold(0xcbf2_9ce4_8422_2325, |h: u64, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)).max(1)
}

#[derive(Debug)]
struct Map(*mut libc::c_void);

// SAFETY: the memory is only used through atomics
unsafe impl Send for Map {}
unsafe impl Sync for Map {}

impl Map {
    fn new(f: &File, write: bool) -> std::io::Result<Map> {
        let prot = if write { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
        // SAFETY: a new mapping of a file that is SIZE long and never gets shorter
        let p = unsafe { libc::mmap(std::ptr::null_mut(), SIZE, prot, libc::MAP_SHARED, f.as_raw_fd(), 0) };
        if p == libc::MAP_FAILED { Err(std::io::Error::last_os_error()) } else { Ok(Map(p)) }
    }

    fn words(&self) -> &[AtomicU64] {
        // SAFETY: mapped for as long as self lives, aligned to a page
        unsafe { std::slice::from_raw_parts(self.0.cast(), SIZE / 8) }
    }

    fn reading(&self, n: u64) -> &[AtomicU64] {
        let at = HEAD + (n % KEPT as u64) as usize * WORDS;
        &self.words()[at..at + WORDS]
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: what mmap gave
        unsafe { libc::munmap(self.0, SIZE) };
    }
}

/// mothershipd's side of the file. It goes when this is dropped.
#[derive(Debug)]
pub struct Writer {
    map: Map,
    n: u64,
    path: PathBuf,
}

impl Writer {
    /// A new file in place of the one that may be there. `group`: who may read it beside root.
    pub fn create(path: &Path, group: Option<u32>) -> std::io::Result<Writer> {
        let new = path.with_extension("new");
        let _ = std::fs::remove_file(&new);
        // a new one or none: what somebody put there isn't followed
        let f = File::options().read(true).write(true).create_new(true).mode(0o640).open(&new)?;
        f.set_len(SIZE as u64)?;
        if group.is_some() {
            std::os::unix::fs::fchown(&f, None, group)?;
        }
        let map = Map::new(&f, true)?;
        map.words()[0].store(MAGIC, Ordering::Release);
        std::fs::rename(&new, path)?;
        Ok(Writer { map, n: 0, path: path.into() })
    }

    pub fn push(&mut self, c: &Counted) {
        self.n += 1;
        let w = self.map.reading(self.n);
        // no number while it is written: who reads it now gets nothing
        w[0].store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        w[1].store(c.at, Ordering::Relaxed);
        w[2].store(c.gpu, Ordering::Relaxed);
        w[3].store(c.video, Ordering::Relaxed);
        for (w, (key, gpu)) in w[4..].chunks_exact(2).zip(c.vms) {
            w[0].store(key, Ordering::Relaxed);
            w[1].store(gpu, Ordering::Relaxed);
        }
        w[0].store(self.n, Ordering::Release);
        self.map.words()[1].store(self.n, Ordering::Release);
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What mothershipd counted, read by everybody in its group.
#[derive(Debug)]
pub struct Counters {
    map: Map,
    /// the last one taken
    n: u64,
    file: (u64, u64),
}

impl Counters {
    /// None: there is no such file, or not one of this kind (an older mothershipd).
    pub fn open(path: &Path) -> Option<Counters> {
        let f = File::open(path).ok()?;
        let m = f.metadata().ok()?;
        if m.len() != SIZE as u64 {
            return None;
        }
        let map = Map::new(&f, false).ok()?;
        if map.words()[0].load(Ordering::Acquire) != MAGIC {
            return None;
        }
        // what was counted before we came is not now
        let n = map.words()[1].load(Ordering::Acquire);
        Some(Counters { map, n, file: (m.dev(), m.ino()) })
    }

    /// Whether the path still is this file: each subscription and each mothershipd makes a new one.
    pub fn current(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == self.file)
    }

    /// The next reading not taken yet, the oldest first.
    pub fn next(&mut self) -> Option<Counted> {
        let newest = self.map.words()[1].load(Ordering::Acquire);
        // the oldest may be written over at this moment
        self.n = self.n.max(newest.saturating_sub(KEPT as u64 - 2));
        while self.n < newest {
            self.n += 1;
            let w = self.map.reading(self.n);
            let before = w[0].load(Ordering::Acquire);
            let word = |i: usize| w[i].load(Ordering::Relaxed);
            let mut c = Counted { at: word(1), gpu: word(2), video: word(3), vms: [(0, 0); VMS] };
            for (v, w) in c.vms.iter_mut().zip(w[4..].chunks_exact(2)) {
                *v = (w[0].load(Ordering::Relaxed), w[1].load(Ordering::Relaxed));
            }
            fence(Ordering::Acquire);
            if before == self.n && w[0].load(Ordering::Relaxed) == self.n {
                return Some(c);
            }
        }
        None
    }
}
