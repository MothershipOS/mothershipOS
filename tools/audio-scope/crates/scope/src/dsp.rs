//! From samples to what is drawn: every millisecond's lowest, highest and RMS value, and a spectrum 50 times a second.

use std::f64::consts::TAU;

use wire::BANDS;

const N: usize = 4096;
/// Samples from one spectrum to the next.
const HOP: usize = 960;

pub struct Bins {
    per_bin: usize,
    n: usize,
    /// lowest, highest, sum of squares
    now: Vec<(f32, f32, f32)>,
}

impl Bins {
    pub fn new(rate: u32, channels: usize) -> Bins {
        Bins { per_bin: rate as usize / 1000, n: 0, now: vec![(f32::MAX, f32::MIN, 0.0); channels] }
    }

    /// Whole milliseconds, ready to send.
    pub fn push(&mut self, x: &[f32], done: &mut Vec<f32>) {
        for f in x.chunks_exact(self.now.len()) {
            for (b, x) in self.now.iter_mut().zip(f) {
                *b = (b.0.min(*x), b.1.max(*x), b.2 + x * x);
            }
            self.n += 1;
            if self.n == self.per_bin {
                for b in &mut self.now {
                    done.extend([b.0, b.1, (b.2 / self.per_bin as f32).sqrt()]);
                    *b = (f32::MAX, f32::MIN, 0.0);
                }
                self.n = 0;
            }
        }
    }

    pub fn waiting(&self) -> usize {
        self.n
    }

    pub fn restart(&mut self) {
        self.n = 0;
        self.now.fill((f32::MAX, f32::MIN, 0.0));
    }
}

pub struct Fft {
    window: Vec<f32>,
    turn: Vec<(f32, f32)>,
    /// per band its lines, or the place between two
    bands: Vec<(f32, usize, usize)>,
}

impl Fft {
    pub fn new(rate: u32) -> Fft {
        let line = N as f64 / f64::from(rate);
        let hz = |b: f64| wire::LOW_HZ * (wire::HIGH_HZ / wire::LOW_HZ).powf(b / BANDS as f64);
        let bands = (0..BANDS).map(|b| {
            let (from, to) = (hz(b as f64) * line, hz(b as f64 + 1.0) * line);
            let last = N / 2 - 1;
            (((from + to) / 2.0) as f32, (from.ceil() as usize).min(last), (to.ceil() as usize).min(last + 1))
        }).collect();
        Fft {
            window: (0..N).map(|i| (0.5 - 0.5 * (TAU * i as f64 / N as f64).cos()) as f32).collect(),
            turn: (0..N / 2).map(|i| { let (s, c) = (-TAU * i as f64 / N as f64).sin_cos(); (c as f32, s as f32) }).collect(),
            bands,
        }
    }

    /// [`N`] samples to a byte per band, the strongest line in each.
    fn bands(&self, x: impl Iterator<Item = f32>) -> [u8; BANDS] {
        let mut v = vec![(0.0f32, 0.0f32); N];
        for (i, (x, w)) in x.zip(&self.window).enumerate() {
            v[i.reverse_bits() >> (usize::BITS - N.trailing_zeros())] = (x * w, 0.0);
        }
        let mut len = 2;
        while len <= N {
            let (half, step) = (len / 2, N / len);
            for part in v.chunks_exact_mut(len) {
                let (a, b) = part.split_at_mut(half);
                for (k, (a, b)) in a.iter_mut().zip(b).enumerate() {
                    let t = self.turn[k * step];
                    let y = (b.0 * t.0 - b.1 * t.1, b.0 * t.1 + b.1 * t.0);
                    *b = (a.0 - y.0, a.1 - y.1);
                    *a = (a.0 + y.0, a.1 + y.1);
                }
            }
            len *= 2;
        }
        // a sine of amplitude 1 gives N/4 with this window
        let db = |i: usize| 10.0 * ((v[i].0 * v[i].0 + v[i].1 * v[i].1) / (N as f32 / 4.0).powi(2)).max(1e-15).log10();
        std::array::from_fn(|b| {
            let (at, from, to) = self.bands[b];
            wire::db_band(if to > from {
                (from..to).map(db).fold(f32::MIN, f32::max)
            } else {
                // narrower than a line: between the two around it
                let i = (at as usize).min(N / 2 - 2);
                db(i) + (at - i as f32) * (db(i + 1) - db(i))
            })
        })
    }
}

/// One source's spectra.
pub struct Spectra {
    channels: usize,
    /// the last [`N`] frames, interleaved
    last: Vec<f32>,
    since: usize,
}

impl Spectra {
    pub fn new(channels: usize) -> Spectra {
        Spectra { channels, last: vec![0.0; N * channels], since: 0 }
    }

    /// `done` gets how many of the frames in `x` had passed, and the bands of all channels.
    pub fn push(&mut self, fft: &Fft, x: &[f32], mut done: impl FnMut(usize, Vec<u8>)) {
        let (mut rest, mut passed) = (x, 0);
        while !rest.is_empty() {
            let n = (rest.len() / self.channels).min(HOP - self.since);
            let part = &rest[..n * self.channels];
            self.last.drain(..part.len());
            self.last.extend(part);
            rest = &rest[part.len()..];
            self.since += n;
            passed += n;
            if self.since == HOP {
                self.since = 0;
                done(passed, (0..self.channels).flat_map(|c| fft.bands(self.last.iter().skip(c).step_by(self.channels).copied())).collect());
            }
        }
    }

    pub fn restart(&mut self) {
        self.last.fill(0.0);
        self.since = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone() {
        let x: Vec<f32> = (0..9600).flat_map(|i| [(0.1 * (TAU * 1000.0 * i as f64 / 48000.0).sin()) as f32, 0.0]).collect();
        let (mut b, mut out) = (Bins::new(48_000, 2), vec![]);
        x.chunks(2 * 101).for_each(|c| b.push(c, &mut out));
        assert_eq!(out.len(), 200 * 6);
        assert!((out[0] + 0.1).abs() < 1e-3 && (out[1] - 0.1).abs() < 1e-3 && (out[2] - 0.0707).abs() < 1e-3 && out[3..6] == [0.0; 3]);
        let (f, mut s, mut last, mut times) = (Fft::new(48_000), Spectra::new(2), vec![], vec![]);
        s.push(&f, &x, |n, v| { last = v; times.push(n) });
        assert_eq!((times[0], times.len(), last.len()), (960, 10, 480));
        let (i, top) = last[..240].iter().enumerate().max_by_key(|b| b.1).unwrap();
        let hz = 20.0 * 1200f64.powf((i as f64 + 0.5) / 240.0);
        assert!((wire::band_db(*top) + 20.0).abs() < 1.6 && (hz / 1000.0 - 1.0).abs() < 0.03, "{hz} Hz {}", wire::band_db(*top));
        assert!(last[240..].iter().all(|b| *b == 0));
    }
}
