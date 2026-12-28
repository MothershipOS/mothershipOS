//! Finding a known tone, and one recording inside another.

pub const RATE: usize = 48_000;
/// 20 ms: tones at multiples of 50 Hz don't leak into each other
pub const WINDOW: usize = RATE / 50;

/// Two tones (left, right) for one run: multiples of 50 Hz between 600 and 2950, at least 300 apart and not an octave.
pub fn token(seed: u64) -> [f64; 2] {
    let a = 600 + (seed % 48) * 50;
    let mut n = seed / 48;
    loop {
        let b = 600 + (n % 48) * 50;
        if a.abs_diff(b) >= 300 && a != 2 * b && b != 2 * a {
            return [a as f64, b as f64];
        }
        n += 7;
    }
}

/// The amplitude (0..1) of `hz` in `x`.
pub fn amplitude(x: &[f32], hz: f64) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    let w = std::f64::consts::TAU * hz / RATE as f64;
    let (c, mut a, mut b) = (2.0 * w.cos(), 0.0f64, 0.0f64);
    for s in x {
        (a, b) = (f64::from(*s) + c * a - b, a);
    }
    (a * a + b * b - c * a * b).max(0.0).sqrt() * 2.0 / x.len() as f64
}

/// The amplitude of `hz` in each 20 ms window.
pub fn track(x: &[f32], hz: f64) -> Vec<f64> {
    x.chunks_exact(WINDOW).map(|w| amplitude(w, hz)).collect()
}

/// The loudest frequency between 100 Hz and 6 kHz (for a failure's text), None in silence.
pub fn loudest(x: &[f32]) -> Option<(f64, f64)> {
    let mid = x.len() / 2;
    let part = &x[mid.saturating_sub(RATE / 10)..(mid + RATE / 10).min(x.len())];
    (10..600).map(|n| f64::from(n) * 10.0).map(|hz| (hz, amplitude(part, hz)))
        .max_by(|a, b| a.1.total_cmp(&b.1)).filter(|p| p.1 > 1e-6)
}

/// The longest stretch of windows in which the tone stands: (first, last, holes inside it). A window counts when the
/// tone has at least half of its usual amplitude.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub first: usize,
    pub last: usize,
    pub holes: usize,
    pub amplitude: f64,
}

impl Span {
    pub fn ms(&self) -> usize {
        (self.last - self.first + 1) * 20
    }
}

/// Where `hz` stands in `x`; None when it isn't there. `sent`: the amplitude it was played with: a tone 70 dB below
/// that, or one that doesn't stand out of its neighbourhood (someone else's music), is not it.
pub fn find(x: &[f32], hz: f64, sent: f64) -> Option<Span> {
    let t = track(x, hz);
    let floor = sent * 0.0003;
    // the neighbourhood: 150 Hz beside it, where neither tone of a token is a multiple away
    let beside: Vec<f64> = track(x, hz - 150.0).iter().zip(track(x, hz + 150.0)).map(|(a, b)| a.max(b)).collect();
    let mut on: Vec<f64> = t.iter().zip(&beside).filter(|(a, b)| **a > floor && **a > 4.0 * **b).map(|(a, _)| *a).collect();
    if on.len() < 3 {
        return None;
    }
    on.sort_by(f64::total_cmp);
    let usual = on[on.len() / 2];
    let is = |a: f64| a >= usual / 2.0;
    let first = t.iter().position(|a| is(*a))?;
    let last = t.iter().rposition(|a| is(*a))?;
    Some(Span { first, last, holes: t[first..=last].iter().filter(|a| !is(**a)).count(), amplitude: usual })
}

/// The highest normalized correlation (0..1) of `part` with any place of `whole`.
pub fn correlation(part: &[f32], whole: &[f32]) -> f64 {
    let n = part.len();
    let mean = |x: &[f32]| x.iter().map(|s| f64::from(*s)).sum::<f64>() / x.len().max(1) as f64;
    let m = mean(part) as f32;
    let p: Vec<f32> = part.iter().map(|s| s - m).collect();
    let pp: f64 = p.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
    if n == 0 || whole.len() < n || pp <= 0.0 {
        return 0.0;
    }
    let (mut sum, mut sq) = (0.0f64, 0.0f64);
    for s in &whole[..n] {
        sum += f64::from(*s);
        sq += f64::from(*s) * f64::from(*s);
    }
    let mut best = 0.0f64;
    for at in 0..=whole.len() - n {
        if at > 0 {
            let (out, inn) = (f64::from(whole[at - 1]), f64::from(whole[at + n - 1]));
            sum += inn - out;
            sq += inn * inn - out * out;
        }
        let var = sq - sum * sum / n as f64;
        if var <= 1e-12 {
            continue;
        }
        // p has no mean, so the whole's needs no removing
        let dot: f32 = p.iter().zip(&whole[at..at + n]).map(|(a, b)| a * b).sum();
        best = best.max(f64::from(dot) / (pp * var).sqrt());
    }
    best
}

pub fn db(ratio: f64) -> f64 {
    20.0 * ratio.max(1e-9).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, a: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (a * (std::f64::consts::TAU * hz * i as f64 / RATE as f64).sin()) as f32).collect()
    }

    #[test]
    fn tokens_are_apart() {
        for s in 0..5000 {
            let [a, b] = token(s * 7919);
            assert!((a - b).abs() >= 300.0 && (600.0..=2950.0).contains(&a) && (600.0..=2950.0).contains(&b));
        }
    }

    #[test]
    fn finds_the_tone_and_its_place() {
        let mut x = vec![0f32; WINDOW * 10];
        x.extend(sine(1000.0, 0.01, WINDOW * 40));
        x.extend(vec![0f32; WINDOW * 10]);
        let s = find(&x, 1000.0, 0.01).unwrap();
        assert!((s.first, s.last, s.holes) == (10, 49, 0) && (s.amplitude - 0.01).abs() < 1e-4, "{s:?}");
        // the wrong tone, silence, and the tone at the wrong pitch (44.1 kHz data played at 48 kHz)
        assert_eq!(find(&x, 1450.0, 0.01), None);
        assert_eq!(find(&vec![0f32; WINDOW * 50], 1000.0, 0.01), None);
        assert_eq!(find(&sine(1000.0 * 48.0 / 44.1, 0.01, WINDOW * 40), 1000.0, 0.01), None);
        // a gap
        x[WINDOW * 20..WINDOW * 23].fill(0.0);
        assert_eq!(find(&x, 1000.0, 0.01).unwrap().holes, 3);
    }

    #[test]
    fn correlates() {
        let mut s = 1u32;
        let mut noise = |n: usize| -> Vec<f32> {
            (0..n).map(|_| { s = s.wrapping_mul(1664525).wrapping_add(1013904223); (s >> 16) as f32 / 65536.0 - 0.5 }).collect()
        };
        let (a, b) = (noise(6000), noise(6000));
        let part: Vec<f32> = a[3000..4000].iter().map(|s| s * 0.3 + 0.1).collect();
        assert!(correlation(&part, &a) > 0.99);
        assert!(correlation(&part, &b) < 0.3);
        assert_eq!(correlation(&[0.0; 1000], &a), 0.0);
    }
}
