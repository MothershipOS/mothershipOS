//! A list under the finger: it follows, flies on after a flick, and has a soft end.

use mship_liquid::anim::Spring;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scroll {
    /// dp from the top; outside 0..max while it is pulled over its end
    pub pos: f32,
    pub max: f32,
    vel: f32,
    held: bool,
    /// on its way there by itself
    to: Option<f32>,
}

/// how much of the finger's way is left beyond the end
const GIVE: f32 = 0.45;

impl Scroll {
    /// The finger takes hold; true: it caught a flying list, which is all this touch does.
    pub fn hold(&mut self) -> bool {
        let flies = self.vel.abs() > 60.0;
        (self.held, self.vel, self.to) = (true, 0.0, None);
        flies
    }

    /// The finger moved the content down by `d`.
    pub fn drag(&mut self, d: f32) {
        let over = if self.pos < 0.0 { -self.pos } else { (self.pos - self.max).max(0.0) };
        let out = (self.pos <= 0.0 && d > 0.0) || (self.pos >= self.max && d < 0.0);
        self.pos -= d * if out { GIVE / (1.0 + over / 90.0) } else { 1.0 };
    }

    /// The finger left with this speed (dp/s, down).
    pub fn fling(&mut self, v: f32) {
        self.held = false;
        self.vel = if v.abs() < 40.0 { 0.0 } else { (-v).clamp(-6000.0, 6000.0) };
    }

    pub fn wheel(&mut self, d: f32) {
        self.pos = (self.pos + d).clamp(0.0, self.max);
        (self.vel, self.to) = (0.0, None);
    }

    /// Flow there.
    pub fn glide(&mut self, to: f32) {
        self.to = Some(to);
    }

    pub fn moving(&self) -> bool {
        !self.held && (self.to.is_some() || self.vel != 0.0 || self.pos < 0.0 || self.pos > self.max)
    }

    pub fn step(&mut self, dt: f32, friction: f32) {
        if self.held || dt <= 0.0 {
            return;
        }
        let end = self.to.unwrap_or(self.pos).clamp(0.0, self.max);
        if self.pos == end {
            self.to = None;
        }
        if self.pos != end {
            let mut s = Spring { value: self.pos, velocity: self.vel, target: end };
            s.step(dt, 0.4, 1.0);
            // half a pixel more or less is nothing to see
            if (s.value - end).abs() < 0.2 && s.velocity.abs() < 4.0 {
                s = Spring::at(end);
                self.to = None;
            }
            (self.pos, self.vel) = (s.value, s.velocity);
        } else if self.vel != 0.0 {
            let k = (-friction.max(0.1) * dt).exp();
            self.pos += self.vel * (1.0 - k) / friction.max(0.1);
            self.vel *= k;
            if self.vel.abs() < 8.0 {
                self.vel = 0.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flick_flies_on_and_ends_inside() {
        for v in [-300.0, -2000.0, 2500.0, -9000.0] {
            let mut s = Scroll { max: 500.0, pos: 250.0, ..Default::default() };
            s.hold();
            s.fling(v);
            let mut n = 0;
            while s.moving() {
                s.step(1.0 / 60.0, 2.2);
                n += 1;
                assert!(n < 600, "it never stops: {s:?}");
                assert!(s.pos > -200.0 && s.pos < 700.0, "{s:?}");
            }
            assert!((0.0..=500.0).contains(&s.pos) && s.pos != 250.0, "{s:?}");
        }
    }

    #[test]
    fn it_glides_to_a_place_and_rests_there_unless_a_finger_takes_it() {
        let mut s = Scroll { max: 500.0, ..Default::default() };
        s.glide(300.0);
        (0..10).for_each(|_| s.step(1.0 / 60.0, 2.2));
        assert!(s.pos > 0.0 && s.pos < 300.0 && s.moving());
        (0..120).for_each(|_| s.step(1.0 / 60.0, 2.2));
        assert!(s.pos == 300.0 && !s.moving(), "{s:?}");
        s.glide(900.0);
        (0..120).for_each(|_| s.step(1.0 / 60.0, 2.2));
        assert!(s.pos == 500.0 && !s.moving(), "{s:?}");
        s.glide(0.0);
        s.step(1.0 / 60.0, 2.2);
        s.hold();
        s.fling(0.0);
        assert!(!s.moving());
    }

    #[test]
    fn pulled_over_its_end_it_resists_and_comes_back() {
        let mut s = Scroll { max: 0.0, ..Default::default() };
        s.hold();
        (0..40).for_each(|_| s.drag(10.0));
        assert!(s.pos < -60.0 && s.pos > -200.0, "{s:?}");
        s.fling(0.0);
        (0..120).for_each(|_| s.step(1.0 / 60.0, 2.2));
        assert!(s.pos == 0.0 && !s.moving(), "{s:?}");
    }
}
