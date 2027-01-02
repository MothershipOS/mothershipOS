//! A motion with an end: it starts fast and ends softly, exactly there after its time and never past it. It takes over the
//! speed of what it follows: a finger, or another motion it turns round.

use mship_liquid::scene::Next;

use super::kit::{Cx, Out};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glide {
    pub value: f32,
    from: f32,
    to: f32,
    /// at its start, a second
    speed: f32,
    time: f32,
    /// since its start; `time`: it is over
    at: f32,
}

impl Glide {
    pub fn at(value: f32) -> Glide {
        Glide { value, from: value, to: value, speed: 0.0, time: 0.0, at: 0.0 }
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn resting(&self) -> bool {
        self.at >= self.time
    }

    pub fn speed(&self) -> f32 {
        if self.resting() {
            return 0.0;
        }
        let u = self.at / self.time;
        (self.from - self.to) * (6.0 * u * u - 6.0 * u) / self.time + self.speed * (3.0 * u * u - 4.0 * u + 1.0)
    }

    /// There in `time` seconds: out of rest at once at full speed, else from the speed it has.
    pub fn go(&mut self, to: f32, time: f32) {
        let speed = if self.resting() { 3.0 * (to - self.value) / time.max(0.01) } else { self.speed() };
        self.toss(to, time, speed);
    }

    /// There, from this speed (a second).
    pub fn toss(&mut self, to: f32, time: f32, speed: f32) {
        let way = to - self.value;
        let mut time = time.max(0.01);
        // faster than it would have to be: sooner there, not past it
        if speed * way > 0.0 {
            time = time.min(3.0 * way / speed);
        }
        *self = if way == 0.0 { Glide::at(to) } else { Glide { value: self.value, from: self.value, to, speed, time, at: 0.0 } };
    }

    /// On to now, and the frames until it rests.
    pub fn step(&mut self, cx: &Cx, out: &mut Out) -> f32 {
        self.advance(cx.dt);
        if !self.resting() {
            out.due(Next::Now);
        }
        self.value
    }

    fn advance(&mut self, dt: f32) {
        if self.resting() {
            return;
        }
        self.at += dt;
        if self.resting() {
            *self = Glide::at(self.to);
            return;
        }
        let u = self.at / self.time;
        let (u2, u3) = (u * u, u * u * u);
        self.value = self.to + (self.from - self.to) * (2.0 * u3 - 3.0 * u2 + 1.0) + self.speed * self.time * (u3 - 2.0 * u2 + u);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_then_soft_in_its_time_and_never_past_its_end() {
        for speed in [None, Some(0.0), Some(-900.0), Some(-20000.0)] {
            let mut g = Glide::at(600.0);
            match speed {
                None => g.go(0.0, 0.3),
                Some(v) => g.toss(0.0, 0.3, v),
            }
            let (mut last, mut steps) = (g.value, vec![]);
            while !g.resting() {
                g.advance(1.0 / 60.0);
                assert!(g.value >= -0.001 && g.value <= last, "{speed:?} {g:?}");
                steps.push(last - g.value);
                last = g.value;
            }
            assert!(g.value == 0.0 && steps.len() <= 19, "{speed:?}: {} frames", steps.len());
            if speed.is_none() {
                assert!(steps[0] > 80.0 && steps.windows(2).all(|w| w[1] <= w[0] + 0.01), "{steps:?}");
            }
        }
    }

    #[test]
    fn turned_round_on_its_way_it_keeps_its_speed() {
        let mut g = Glide::at(0.0);
        g.go(100.0, 0.3);
        (0..5).for_each(|_| g.advance(1.0 / 60.0));
        let (v, was) = (g.speed(), g.value);
        g.go(0.0, 0.2);
        assert!((g.speed() - v).abs() < 0.5);
        g.advance(1.0 / 60.0);
        assert!(g.value > was && g.value < was + v / 60.0);
        (0..12).for_each(|_| g.advance(1.0 / 60.0));
        assert!(g.resting() && g.value == 0.0);
    }

    #[test]
    fn the_same_way_at_any_frame_rate() {
        let (mut a, mut b) = (Glide::at(0.0), Glide::at(0.0));
        a.go(1.0, 0.5);
        b.go(1.0, 0.5);
        (0..24).for_each(|_| a.advance(0.01));
        b.advance(0.24);
        assert!((a.value - b.value).abs() < 1e-4);
    }
}
