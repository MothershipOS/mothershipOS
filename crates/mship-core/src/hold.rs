//! The home keys, held long enough.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// The home keys that are down, and since when all of them are.
pub struct Hold {
    keys: Vec<u16>,
    pub time: Duration,
    down: BTreeSet<u16>,
    since: Option<Instant>,
}

impl Hold {
    pub fn new(keys: Vec<u16>, time: Duration) -> Self {
        Self { keys, time, down: BTreeSet::new(), since: None }
    }

    pub fn event(&mut self, now: Instant, code: u16, value: i32) {
        if !self.keys.contains(&code) {
            return;
        }
        match value {
            1 => {
                if self.down.insert(code) && self.down.len() == self.keys.len() {
                    self.since = Some(now);
                }
            }
            0 => {
                self.down.remove(&code);
                self.since = None;
            }
            _ => {} // autorepeat
        }
    }

    /// Time left until it counts; None: not held, or done already.
    pub fn left(&self, now: Instant) -> Option<Duration> {
        self.since.map(|t| self.time.saturating_sub(now.duration_since(t)))
    }

    /// Held long enough: true once per hold.
    pub fn fired(&mut self, now: Instant) -> bool {
        let done = self.left(now).is_some_and(|l| l.is_zero());
        if done {
            self.since = None;
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: u16 = 115;
    const DOWN: u16 = 114;

    #[test]
    fn both_volume_keys_held() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut h = Hold::new(vec![UP, DOWN], Duration::from_secs(3));
        // one alone, however long
        h.event(at(0), UP, 1);
        assert!(!h.fired(at(9000)));
        // both: from the second one on, once
        h.event(at(9000), DOWN, 1);
        h.event(at(9500), UP, 2);
        assert!(!h.fired(at(11_900)));
        assert!(h.fired(at(12_000)));
        assert!(!h.fired(at(20_000)));
        // one released and pressed again: a new hold
        h.event(at(20_000), DOWN, 0);
        h.event(at(20_100), DOWN, 1);
        assert!(!h.fired(at(23_000)));
        assert!(h.fired(at(23_100)));
        // let go too early
        h.event(at(24_000), UP, 0);
        h.event(at(24_000), DOWN, 0);
        h.event(at(25_000), UP, 1);
        h.event(at(25_000), DOWN, 1);
        h.event(at(27_000), UP, 0);
        assert!(!h.fired(at(29_000)));
    }

    #[test]
    fn one_key() {
        let t = Instant::now();
        let mut h = Hold::new(vec![217], Duration::from_secs(3));
        h.event(t, UP, 1);
        assert!(h.left(t).is_none());
        h.event(t, 217, 1);
        assert!(h.fired(t + Duration::from_secs(3)));
    }
}
