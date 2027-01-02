//! Measured values on their way to a graph: who measures writes them in place, from its own thread, and the renderer takes them
//! from there. The scene stays the same scene, so nobody has to ask the UI again for a curve to glide on.
//!
//! Time is cut into slots of equal length. A value and the slot it was measured in are one 64-bit word, so a reader never gets
//! the one with the other's; a slot nothing was measured in is a hole.

use std::sync::atomic::{AtomicU64, Ordering};

/// so many slots without a value are passed over with a line between the two real ones around them; more are a hole
const LATE: u32 = 3;
/// the slot before the first
const NONE: u64 = pack(0, f32::NAN);

#[derive(Debug)]
pub struct Series {
    /// when slot 1 begins (s, the clock the scene is drawn with)
    start: f64,
    /// a slot's length (s)
    step: f64,
    newest: AtomicU64,
    values: Box<[AtomicU64]>,
}

const fn pack(slot: u32, value: f32) -> u64 {
    (slot as u64) << 32 | value.to_bits() as u64
}

fn unpack(word: u64) -> (u32, f32) {
    ((word >> 32) as u32, f32::from_bits(word as u32))
}

impl Series {
    /// `kept`: how many slots it remembers; a few more than are seen, for the curve's neighbours.
    pub fn new(start: f64, step: f64, kept: usize) -> Series {
        Series { start, step, newest: AtomicU64::new(NONE), values: (0..kept.max(LATE as usize + 2)).map(|_| AtomicU64::new(NONE)).collect() }
    }

    pub fn step(&self) -> f64 {
        self.step
    }

    pub fn kept(&self) -> usize {
        self.values.len()
    }

    /// The slot this moment lies in, as a fraction: n.0 is when slot n begins. Before the first: less than 1.
    pub fn at(&self, t: f64) -> f64 {
        (t - self.start) / self.step + 1.0
    }

    /// When a slot begins.
    pub fn begins(&self, slot: u32) -> f64 {
        self.start + (slot as f64 - 1.0) * self.step
    }

    /// Measured at `t`, best in the middle of a slot. Of two in one slot the first stays; NaN: it was tried, and there is none. One writer only.
    pub fn push(&self, t: f64, value: f32) {
        self.join(t, value, LATE);
    }

    /// The same for something that is measured less often than there are slots: up to `late` of them without a value are still
    /// the line from the last one to this.
    pub fn join(&self, t: f64, value: f32, late: u32) {
        let late = late.min(self.values.len() as u32 - 2);
        let (last, before) = self.newest();
        let slot = self.at(t);
        if !(slot >= 1.0 && slot < u32::MAX as f64) || slot as u32 <= last {
            return;
        }
        let slot = slot as u32;
        let missed = slot - last - 1;
        if last > 0 && (1..=late).contains(&missed) && before.is_finite() && value.is_finite() {
            for i in 1..=missed {
                self.put(last + i, before + (value - before) * i as f32 / (missed + 1) as f32);
            }
        }
        self.put(slot, value);
        self.newest.store(pack(slot, value), Ordering::Release);
    }

    fn put(&self, slot: u32, value: f32) {
        self.values[slot as usize % self.values.len()].store(pack(slot, value), Ordering::Release);
    }

    /// The last slot something was written for, and what: NaN when it could not be measured. Slot 0: nothing yet.
    pub fn newest(&self) -> (u32, f32) {
        unpack(self.newest.load(Ordering::Acquire))
    }

    /// What was measured in a slot. NaN: nothing, not yet, or it is forgotten.
    pub fn get(&self, slot: u32) -> f32 {
        let (of, value) = unpack(self.values[slot as usize % self.values.len()].load(Ordering::Acquire));
        if of == slot && slot > 0 { value } else { f32::NAN }
    }

    /// The values of `slots`, without the holes.
    pub fn known(&self, slots: std::ops::RangeInclusive<u32>) -> impl Iterator<Item = f32> + '_ {
        slots.map(|s| self.get(s)).filter(|v| v.is_finite())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &Series, slots: std::ops::RangeInclusive<u32>) -> Vec<Option<f32>> {
        slots.map(|n| Some(s.get(n)).filter(|v| v.is_finite())).collect()
    }

    #[test]
    fn a_few_slots_late_is_a_line_and_more_are_a_hole() {
        let s = Series::new(100.0, 0.5, 20);
        assert_eq!(s.newest().0, 0);
        s.push(99.0, 9.0); // before it began
        s.push(100.0, 1.0);
        s.push(100.4, 7.0); // the same slot
        s.push(102.0, 5.0); // three missed
        s.push(104.6, 2.0); // four missed
        s.push(104.0, 3.0); // from the past
        let (x, n) = (Some, None);
        assert_eq!(all(&s, 1..=10), [x(1.0), x(2.0), x(3.0), x(4.0), x(5.0), n, n, n, n, x(2.0)]);
        assert_eq!(s.newest(), (10, 2.0));
        assert_eq!((s.begins(10), s.at(104.5)), (104.5, 10.0));
        assert_eq!(s.known(1..=10).count(), 6);
    }

    #[test]
    fn no_line_to_or_from_what_could_not_be_measured() {
        let s = Series::new(0.0, 1.0, 8);
        for (t, v) in [(0.0, 1.0), (1.0, f32::NAN), (3.0, 3.0)] {
            s.push(t, v);
        }
        assert_eq!(all(&s, 1..=4), [Some(1.0), None, None, Some(3.0)]);
    }

    #[test]
    fn what_is_measured_seldom_is_joined_as_far_as_it_says() {
        let s = Series::new(0.0, 1.0, 40);
        s.push(0.0, 0.0);
        s.join(20.0, 20.0, 25);
        s.join(39.0, 0.0, 5);
        assert_eq!((s.get(11), s.get(21), s.known(22..=39).count()), (10.0, 20.0, 0));
    }

    #[test]
    fn what_is_forgotten_is_a_hole_and_not_a_later_value() {
        let s = Series::new(0.0, 1.0, 5);
        (0..12).for_each(|i| s.push(i as f64, i as f32));
        assert_eq!(all(&s, 6..=13), [None, None, Some(7.0), Some(8.0), Some(9.0), Some(10.0), Some(11.0), None]);
    }

    #[test]
    fn a_reader_beside_the_writer_never_gets_another_slots_value() {
        let s = Series::new(0.0, 1.0, 7);
        std::thread::scope(|scope| {
            scope.spawn(|| (0..200_000u32).for_each(|i| s.push(i as f64, (i + 1) as f32)));
            loop {
                let (n, v) = s.newest();
                assert!(n == 0 || v == n as f32);
                for slot in n.saturating_sub(6)..=n {
                    let v = s.get(slot);
                    assert!(v.is_nan() || v == slot as f32, "{v} in {slot}");
                }
                if n == 200_000 {
                    break;
                }
            }
        });
    }
}
