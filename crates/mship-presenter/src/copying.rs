//! When to show a GPU copy of the guest's frames instead of its own buffers: a guest that draws into the buffer on screen
//! flashes half-drawn frames. One that waits for its flips does so only when a frame took so long that it stopped waiting
//! (its kernel and crosvm wait a bounded time), so a single hit says nothing, and copying always ends again.

use std::time::{Duration, Instant};

/// this many buffers drawn into while on screen, within WINDOW
const HITS: usize = 3;
const WINDOW: Duration = Duration::from_secs(1);
/// how long to copy: longer each time it comes back
const FIRST: Duration = Duration::from_secs(10);
const LONGEST: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub enum Copying {
    /// MSHIP_VM_PRESENT=copy / zerocopy
    Always,
    Never,
    Auto(Auto),
}

#[derive(Debug, Default)]
pub struct Auto {
    hits: Vec<Instant>,
    until: Option<Instant>,
    last: Option<(Instant, Duration)>,
}

impl Copying {
    pub fn on(&self) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto(a) => a.until.is_some(),
        }
    }

    pub fn watches(&self) -> bool {
        matches!(self, Self::Auto(a) if a.until.is_none())
    }

    /// The guest drew into the buffer on screen: how long its frames are copied now, if that begins.
    pub fn hit(&mut self, now: Instant) -> Option<Duration> {
        let Self::Auto(a) = self else { return None };
        if a.until.is_some() {
            return None;
        }
        a.hits.retain(|t| now - *t < WINDOW);
        a.hits.push(now);
        if a.hits.len() < HITS {
            return None;
        }
        a.hits.clear();
        let long = match a.last {
            Some((end, d)) if now.saturating_duration_since(end) < LONGEST => (d * 4).min(LONGEST),
            _ => FIRST,
        };
        a.until = Some(now + long);
        a.last = Some((now + long, long));
        Some(long)
    }

    /// Back to zero copy? True once, when the time is over.
    pub fn over(&mut self, now: Instant) -> bool {
        let Self::Auto(a) = self else { return false };
        a.until.take_if(|t| now >= *t).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn slow_frames_now_and_then_change_nothing() {
        let (mut c, t) = (Copying::Auto(Auto::default()), Instant::now());
        for i in 0..100 {
            assert_eq!(c.hit(t + i * 600 * MS), None);
            assert!(!c.on());
        }
    }

    #[test]
    fn it_ends_and_comes_back_for_longer() {
        let (mut c, mut t) = (Copying::Auto(Auto::default()), Instant::now());
        let begin = |c: &mut Copying, t: Instant| (0..3).filter_map(|i| c.hit(t + i * 16 * MS)).next();
        for secs in [10, 40, 160, 600, 600] {
            assert_eq!(begin(&mut c, t), Some(Duration::from_secs(secs)));
            assert!(c.on() && !c.over(t + 1000 * MS));
            t += Duration::from_secs(secs + 1);
            assert!(c.over(t) && !c.on() && !c.over(t));
        }
        // long fine since: as at first
        assert_eq!(begin(&mut c, t + LONGEST), Some(FIRST));
    }

    #[test]
    fn asked_for_is_fixed() {
        let t = Instant::now();
        for (mut c, on) in [(Copying::Always, true), (Copying::Never, false)] {
            for _ in 0..5 {
                assert_eq!(c.hit(t), None);
            }
            assert!(!c.over(t) && c.on() == on);
        }
    }
}
