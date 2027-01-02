//! Where the time of a movement's pictures went, for the debug log: our own work, the GPU's, or a wait for the panel. Nothing
//! of it is measured without that log.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// A movement is over when nothing was begun for this long (refreshes).
const REST: f64 = 3.0;
/// One that doesn't end (a curve) is told in parts.
const MOST: usize = 120;
/// Late pictures told one by one.
const TOLD: usize = 8;

/// A finished picture, until its flip. Times in seconds, all of one clock.
pub struct Made {
    pub began: f64,
    pub done: f64,
    /// what of that the thread really ran (s); the rest it waited, or others had the core
    pub cpu: f64,
    pub fence: Option<OwnedFd>,
}

/// One that was seen.
#[derive(Clone, Copy)]
struct Seen {
    began: f64,
    done: f64,
    cpu: f64,
    /// the GPU was through
    ready: f64,
    flip: f64,
}

#[derive(Default)]
pub struct Moves {
    seen: Vec<Seen>,
    /// the flip and the GPU's end before the first of them
    before: Option<(f64, f64)>,
}

impl Moves {
    /// On the panel since `flip`. `ready`: when the GPU was through with it, if that is known.
    pub fn seen(&mut self, m: &Made, ready: Option<f64>, flip: f64, refresh: f64) {
        if self.last().is_some_and(|(f, _)| m.began - f > REST * refresh) || self.seen.len() >= MOST {
            self.tell(refresh);
        }
        self.seen.push(Seen { began: m.began, done: m.done, cpu: m.cpu, ready: ready.unwrap_or(m.done).max(m.done), flip });
    }

    fn last(&self) -> Option<(f64, f64)> {
        self.seen.last().map(|s| (s.flip, s.ready)).or(self.before)
    }

    /// Nothing is on its way and nothing is due soon.
    pub fn rest(&mut self, refresh: f64) {
        self.tell(refresh);
    }

    fn tell(&mut self, refresh: f64) {
        if let Some(s) = self.said(refresh) {
            log::debug!("{s}");
        }
        self.before = self.last();
        self.seen.clear();
    }

    /// Nothing for a single picture: that is no movement.
    fn said(&self, refresh: f64) -> Option<String> {
        let (first, last) = (self.seen.first()?, self.seen.last()?);
        if self.seen.len() < 3 {
            return None;
        }
        // the GPU takes one picture after the other
        let mut free = self.before.map_or(f64::MIN, |b| b.1);
        let each: Vec<[f64; 5]> = self
            .seen
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let gpu = s.ready - s.done.max(free);
                free = s.ready;
                let between = if i > 0 { s.flip - self.seen[i - 1].flip } else { f64::NAN };
                [between, s.done - s.began, s.cpu, gpu.max(0.0), s.flip - s.ready].map(|t| t * 1000.0)
            })
            .collect();
        let of = |k: usize| {
            let mut v: Vec<f64> = each.iter().map(|e| e[k]).filter(|t| !t.is_nan()).collect();
            v.sort_by(f64::total_cmp);
            format!("{:.1}/{:.1}", v[v.len() / 2], v[v.len() - 1])
        };
        let late: Vec<(usize, &[f64; 5])> = each.iter().enumerate().filter(|(_, e)| e[0] > 1500.0 * refresh).collect();
        let mut s = format!(
            "movement: {} pictures in {:.2} s, {} late; ms (median/longest): apart {}, drawing {} (CPU {}), GPU {}, ready and waiting {}",
            self.seen.len(),
            last.flip - first.flip,
            late.len(),
            of(0),
            of(1),
            of(2),
            of(3),
            of(4)
        );
        for (i, e) in late.iter().take(TOLD) {
            // (begun before the last flip: drawn ahead)
            let begun = (self.seen[*i].began - self.seen[i - 1].flip) * 1000.0;
            s += &format!("; no. {} {:.0} after the last: begun at {begun:.0}, drawing {:.0} (CPU {:.0}), GPU {:.0}, waiting {:.0}", i + 1, e[0], e[1], e[2], e[3], e[4]);
        }
        Some(s)
    }
}

#[repr(C)]
struct Export {
    flags: u32,
    fd: i32,
}

#[repr(C)]
struct SyncFile {
    name: [u8; 32],
    status: i32,
    flags: u32,
    fences: u32,
    pad: u32,
    info: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Fence {
    obj: [u8; 32],
    driver: [u8; 32],
    status: i32,
    flags: u32,
    ns: u64,
}

// (the C library's type for a request differs: glibc's is unsigned long)
const EXPORT_SYNC_FILE: u32 = 0xc008_6202;
const SYNC_FILE_INFO: u32 = 0xc038_3e04;
const SYNC_READ: u32 = 1;

/// What the GPU still does to this buffer.
pub fn fence(buffer: &OwnedFd) -> Option<OwnedFd> {
    let mut e = Export { flags: SYNC_READ, fd: -1 };
    // SAFETY: DMA_BUF_IOCTL_EXPORT_SYNC_FILE and its struct; a new descriptor that is ours
    unsafe { (libc::ioctl(buffer.as_raw_fd(), EXPORT_SYNC_FILE as _, &mut e) == 0 && e.fd >= 0).then(|| OwnedFd::from_raw_fd(e.fd)) }
}

/// When it was through (ns, the monotonic clock); None: not yet, or it isn't said.
pub fn through(fence: &OwnedFd) -> Option<u64> {
    let mut all = [Fence { obj: [0; 32], driver: [0; 32], status: 0, flags: 0, ns: 0 }; 8];
    let mut i = SyncFile { name: [0; 32], status: 0, flags: 0, fences: all.len() as u32, pad: 0, info: all.as_mut_ptr() as u64 };
    // SAFETY: SYNC_IOC_FILE_INFO and its structs; the kernel writes at most as many as we say there is room for
    let r = unsafe { libc::ioctl(fence.as_raw_fd(), SYNC_FILE_INFO as _, &mut i) };
    (r == 0 && i.status == 1).then(|| all.iter().take(i.fences as usize).map(|f| f.ns).max()).flatten().filter(|ns| *ns > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: f64 = 1.0 / 60.0;

    fn made(began: f64, done: f64) -> Made {
        Made { began, done, cpu: done - began, fence: None }
    }

    #[test]
    fn a_slow_picture_and_a_wait_can_be_told_apart() {
        let mut m = Moves::default();
        m.seen(&made(0.0, 0.005), Some(0.010), 0.0167, REFRESH);
        m.seen(&made(0.017, 0.022), Some(0.027), 0.0333, REFRESH);
        // the GPU took 25 ms
        m.seen(&made(0.034, 0.039), Some(0.064), 0.0667, REFRESH);
        // nobody did anything for 30 ms
        m.seen(&made(0.067, 0.072), Some(0.077), 0.1167, REFRESH);
        let s = m.said(REFRESH).unwrap();
        assert!(s.starts_with("movement: 4 pictures in 0.10 s, 2 late; "), "{s}");
        assert!(s.contains("no. 3 33 after the last: begun at 1, drawing 5 (CPU 5), GPU 25, waiting 3"), "{s}");
        assert!(s.contains("no. 4 50 after the last: begun at 0, drawing 5 (CPU 5), GPU 5, waiting 40"), "{s}");
    }

    #[test]
    fn the_gpus_time_of_a_picture_drawn_ahead_begins_when_the_last_is_through() {
        let mut m = Moves::default();
        for (began, done, ready, flip) in [(0.0, 0.005, 0.020, 0.033), (0.006, 0.011, 0.035, 0.050), (0.033, 0.038, 0.053, 0.067)] {
            m.seen(&made(began, done), Some(ready), flip, REFRESH);
        }
        assert!(m.said(REFRESH).unwrap().contains("GPU 15.0/15.0"), "{:?}", m.said(REFRESH));
    }

    #[test]
    fn a_rest_ends_a_movement_and_one_picture_is_none() {
        let mut m = Moves::default();
        m.seen(&made(0.0, 0.005), None, 0.0167, REFRESH);
        assert!(m.said(REFRESH).is_none());
        m.seen(&made(5.0, 5.005), None, 5.0167, REFRESH);
        assert_eq!(m.seen.len(), 1, "the one before is another movement's");
        m.rest(REFRESH);
        assert!(m.seen.is_empty());
    }
}
