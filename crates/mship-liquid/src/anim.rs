//! Motion: a critically damped (or bouncier) spring, exact for any time step, so that a dropped frame changes nothing.

/// A value on a spring. It rests (and asks for no frames) once it is there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub fn at(value: f32) -> Spring {
        Spring { value, velocity: 0.0, target: value }
    }

    /// `dt` seconds later. `response`: about how long the way takes (s); `damping`: 1 without overshoot, less: bouncier.
    pub fn step(&mut self, dt: f32, response: f32, damping: f32) {
        if self.resting() {
            (self.value, self.velocity) = (self.target, 0.0);
            return;
        }
        let w = std::f32::consts::TAU / response.max(0.01);
        let z = damping.clamp(0.05, 1.0);
        let x = self.value - self.target;
        let v = self.velocity;
        let (nx, nv) = if z < 0.999 {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * dt).exp();
            let (s, c) = (wd * dt).sin_cos();
            let b = (v + z * w * x) / wd;
            let nx = e * (x * c + b * s);
            (nx, e * ((b * wd - z * w * x) * c - (x * wd + z * w * b) * s))
        } else {
            let e = (-w * dt).exp();
            let b = v + w * x;
            ((x + b * dt) * e, (v - b * w * dt) * e)
        };
        (self.value, self.velocity) = (self.target + nx, nv);
        if self.resting() {
            (self.value, self.velocity) = (self.target, 0.0);
        }
    }

    /// Close enough that nobody sees the rest.
    pub fn resting(&self) -> bool {
        (self.value - self.target).abs() < 0.001 && self.velocity.abs() < 0.01
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_way_at_any_frame_rate() {
        for damping in [1.0, 0.6] {
            let (mut a, mut b) = (Spring::at(0.0), Spring::at(0.0));
            (a.target, b.target) = (1.0, 1.0);
            (0..30).for_each(|_| a.step(1.0 / 90.0, 0.5, damping));
            (0..10).for_each(|_| b.step(1.0 / 30.0, 0.5, damping));
            assert!((a.value - b.value).abs() < 1e-3, "{a:?} {b:?}");
            (0..400).for_each(|_| a.step(1.0 / 90.0, 0.5, damping));
            assert!(a.resting() && a.value == 1.0);
        }
    }
}
