//! Voltage and current of the coils, from the snapshots of the amplifiers' driver, and what follows from them.
//!
//! The words of one snapshot aren't one moment's: peak and RMS are true, a waveform isn't there. Resistance is voltage over
//! current of the last [`OVER_S`] seconds: one snapshot has 16 words of each, so at 2 a second that is still uncertain by some 2 %, or
//! 5 degrees (over 2 seconds it was 5 %). Nothing here switches or sets anything, and it is the only
//! reader: the driver limits how much of the bus it gets, and after an error it waits and goes on at half the rate.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::config::{Amplifiers, Samples, Speaker};
use crate::out::{Out, now};

/// Part of a degree by which copper's resistance rises.
const COPPER: f32 = 0.0039;
/// Seconds over which resistance is averaged.
const OVER_S: f32 = 10.0;
/// Shown from here on, as the mean of what there is.
const FROM_S: f32 = 3.0;

/// What one speaker's words give: name, unit, series, in the order of [`Coil::values`].
pub fn shown(s: &Speaker) -> Vec<(&'static str, &'static str, &'static [&'static str])> {
    let (v, i) = (s.voltage.is_some(), s.current.is_some());
    let level = match (&s.sent, &s.out) {
        (Some(_), Some(_)) => Some(&["in", "out"][..]),
        (Some(_), None) => Some(&["in"][..]),
        (None, _) => None,
    };
    [
        v.then_some(("voltage", "V", &["peak", "RMS"][..])),
        i.then_some(("current", "A", &["peak", "RMS"][..])),
        (v && i).then_some(("resistance", "ohm", &["resistance"][..])),
        (v && i).then_some(("coil, warmer than at first (estimate)", "degrees", &["warmer"][..])),
        level.map(|l| ("level at its DSP", "dBFS", l)),
        level.and(if s.out.is_some() { Some("DSP output against input") } else { v.then_some("voltage against DSP input") }).map(|n| (n, "dB", &["against input"][..])),
    ].into_iter().flatten().collect()
}

/// The hello's signals, in the order in which [`watch`] sends them.
pub fn signals(a: &Amplifiers) -> Vec<Value> {
    let mut v = vec![];
    for s in &a.speakers {
        v.extend(shown(s).into_iter().map(|(what, unit, series)| {
            json!({"name": format!("{} {what}", s.name), "of": s.of, "unit": unit, "series": series, "group": "protection", "limits": s.limits.get(what).cloned().unwrap_or_default()})
        }));
    }
    v.extend(a.values.iter().map(|p| json!({"name": p.name, "of": p.of, "unit": p.unit, "series": [p.name], "group": "protection", "limits": p.limits})));
    v.push(json!({"name": "Amplifier chip temperature", "unit": "degrees", "series": ["chip"], "group": "protection"}));
    v.push(json!({"name": "Amplifier reads", "unit": "per second", "series": ["reads"], "group": "program"}));
    v
}

#[derive(Debug, Default, PartialEq)]
pub struct Snapshot {
    pub t: i64,
    pub state: String,
    pub faults: Option<u32>,
    pub gain_db: Vec<f32>,
    pub chip: Option<f32>,
    pub words: Vec<(String, Vec<f32>)>,
    /// lines with one decimal number
    pub plain: Vec<(String, f64)>,
}

impl Snapshot {
    pub fn read(s: &str, samples: Samples) -> Result<Snapshot> {
        let mut x = Snapshot::default();
        let mut lines = 0;
        for l in s.lines() {
            let Some((k, v)) = l.split_once(':') else { continue };
            let v = v.trim();
            lines += 1;
            if let Ok(n) = v.parse() {
                x.plain.push((k.into(), n));
            }
            match k {
                "start_ns" => x.t = v.parse()?,
                "state" => x.state = v.into(),
                "faults" => x.faults = Some(v.parse()?),
                "gain_db" => x.gain_db = v.split_whitespace().map(str::parse).collect::<Result<_, _>>()?,
                "chip_millidegrees" => x.chip = v.parse::<f32>().ok().map(|c| c / 1000.0),
                _ => {
                    let Some(w) = v.split_whitespace().map(|w| match samples {
                        Samples::Hex32 => u32::from_str_radix(w, 16).ok().map(|w| w as i32 as f32 / 2_147_483_648.0),
                        Samples::Number => w.parse().ok(),
                    }).collect::<Option<Vec<f32>>>() else { continue };
                    match x.words.iter_mut().find(|o| o.0 == k) {
                        Some(o) => o.1.extend(w),
                        None => x.words.push((k.into(), w)),
                    }
                }
            }
        }
        ensure!(lines > 0, "no `name: values` in the snapshot");
        Ok(x)
    }

    /// Peak and mean square.
    fn of(&self, name: &Option<String>) -> Option<(f32, f32)> {
        let name = name.as_ref()?;
        let w = &self.words.iter().find(|w| w.0 == *name)?.1;
        (!w.is_empty()).then(|| (w.iter().fold(0.0, |a: f32, x| a.max(x.abs())), w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32))
    }
}

/// What is remembered of one speaker.
#[derive(Debug, Default, Clone)]
struct Coil {
    volt2: f32,
    ampere2: f32,
    sent2: f32,
    out2: f32,
    seconds: f32,
    /// silent for so long
    pause: f32,
    first: Option<f32>,
}

fn db(power: f32) -> f32 {
    10.0 * power.max(1e-12).log10()
}

impl Coil {
    fn values(&mut self, s: &Speaker, x: &Snapshot, dt: f32) -> Vec<Vec<f32>> {
        const NO: f32 = f32::NAN;
        let gain = s.gain.and_then(|g| x.gain_db.get(g)).copied().unwrap_or(s.volt_gain_db as f32);
        let volt = s.volt as f32 * 10f32.powf((gain - s.volt_gain_db as f32).min(0.0) / 20.0);
        let (v, i) = (x.of(&s.voltage), x.of(&s.current));
        let (sent, out) = (x.of(&s.sent), s.out.is_some().then(|| x.of(&s.out)));
        let mut r = NO;
        if let (Some(v), Some(i)) = (v, i) {
            let (v2, i2) = (v.1 * volt * volt, i.1 * (s.ampere * s.ampere) as f32);
            if i2.sqrt() > s.least_ampere as f32 {
                // after a long pause the coil has another temperature: begin again
                if self.pause > OVER_S {
                    self.seconds = 0.0;
                }
                self.pause = 0.0;
                self.seconds += dt;
                // the plain mean at first, then the sliding one
                let k = if self.seconds > 0.0 { (dt / self.seconds.min(OVER_S)).min(1.0) } else { 1.0 };
                self.volt2 += k * (v2 - self.volt2);
                self.ampere2 += k * (i2 - self.ampere2);
                if self.seconds > FROM_S {
                    r = (self.volt2 / self.ampere2).sqrt();
                    if self.seconds > OVER_S {
                        self.first.get_or_insert(r);
                    }
                }
            } else {
                self.pause += dt;
            }
        } else {
            *self = Coil { first: self.first, ..Default::default() };
        }
        let level = |p: Option<(f32, f32)>, by: f32| p.map_or(NO, |p| db(p.1 * by * by) + 3.01);
        let by = s.sent_factor as f32;
        let mut all = vec![];
        if s.voltage.is_some() {
            all.push(v.map_or(vec![NO; 2], |v| vec![v.0 * volt, v.1.sqrt() * volt]));
        }
        if s.current.is_some() {
            all.push(i.map_or(vec![NO; 2], |i| vec![i.0 * s.ampere as f32, i.1.sqrt() * s.ampere as f32]));
        }
        if s.voltage.is_some() && s.current.is_some() {
            all.push(vec![r]);
            all.push(vec![self.first.map_or(NO, |f| (r / f - 1.0) / COPPER)]);
        }
        if s.sent.is_some() {
            all.push(std::iter::once(level(sent, by)).chain(out.map(|o| level(o, 1.0))).collect());
        }
        // what comes out for what goes in: it falls when the limiter takes level away
        if s.sent.is_some() && (s.out.is_some() || s.voltage.is_some()) {
            let mut d = NO;
            if let (Some(a), Some(b)) = (sent, out.unwrap_or(v.map(|v| (v.0 * volt, v.1 * volt * volt)))) {
                // over 3 seconds: one snapshot's ratio is off by 3 dB either way
                let k = (dt / 3.0).min(1.0);
                self.sent2 += k * (a.1 * by * by - self.sent2);
                self.out2 += k * (b.1 - self.out2);
                // below -60 dB it is the noise of both
                if self.sent2 > 1e-6 {
                    d = db(self.out2 / self.sent2);
                }
            }
            all.push(vec![d]);
        }
        all
    }
}

/// `first`: the first of [`signals`] in the hello. `hz`: the rate wanted, in thousandths.
/// `open` gives what reads a snapshot's text.
pub fn watch(a: &Amplifiers, first: usize, hz: &AtomicU32, out: &Out, open: &dyn Fn() -> Result<Reader>) {
    while !out.over() {
        if let Err(e) = open().and_then(|r| follow(a, first, hz, out, r)) {
            out.state("amplifiers", format!("{e:#}"));
        }
        out.sleep(Duration::from_secs(5));
    }
}

pub type Reader = Box<dyn FnMut() -> std::io::Result<String>>;

pub fn file(path: &str) -> Result<Reader> {
    let f = File::open(path).with_context(|| format!("{path} (not in this kernel?)"))?;
    let mut b = vec![0u8; 16384];
    Ok(Box::new(move || f.read_at(&mut b, 0).map(|n| String::from_utf8_lossy(&b[..n]).into_owned())))
}

fn follow(a: &Amplifiers, first: usize, hz: &AtomicU32, out: &Out, mut read: Reader) -> Result<()> {
    let mut coils = vec![Coil::default(); a.speakers.len()];
    let (mut state, mut faults, mut last, mut rate) = (String::new(), None, None, 0.0f32);
    out.state("amplifiers", "on");
    while !out.over() {
        let started = Instant::now();
        let text = match read() {
            Ok(s) => s,
            Err(e) => {
                let half = (hz.load(Relaxed) / 2).max(500);
                hz.store(half, Relaxed);
                out.event("amplifier", "error", &format!("the amplifiers can't be read: {e}; again in 10 s, {} times a second", f64::from(half) / 1000.0));
                out.sleep(Duration::from_secs(10));
                last = None;
                continue;
            }
        };
        let x = Snapshot::read(&text, a.samples)?;
        let t = if x.t > 0 { x.t } else { now() };
        let dt = last.map_or(0.0, |l| (t - l) as f32 / 1e9).clamp(0.0, 1.0);
        last = Some(t);
        if x.state != state {
            out.state("protection", x.state.clone());
            state = x.state.clone();
        }
        if let Some(n) = x.faults.filter(|n| faults != Some(*n)) {
            out.state("faults", n);
            if faults.is_some_and(|f| n > f) {
                out.event("amplifier", "error", &format!("fault of the amplifiers: {n} since the start"));
            }
            faults = Some(n);
        }
        if dt > 0.0 {
            rate += (1.0 / dt - rate) * 0.1f32.max(dt);
            let mut i = first;
            for (s, c) in a.speakers.iter().zip(&mut coils) {
                for v in c.values(s, &x, dt) {
                    out.put(wire::floats(wire::VALUES, i, t, &v));
                    i += 1;
                }
            }
            for p in &a.values {
                let v = x.plain.iter().find(|v| v.0 == p.key).map_or(f64::NAN, |v| v.1 * p.step + p.add);
                out.put(wire::floats(wire::VALUES, i, t, &[v as f32]));
                i += 1;
            }
            out.put(wire::floats(wire::VALUES, i, t, &[x.chip.unwrap_or(f32::NAN)]));
            out.put(wire::floats(wire::VALUES, i + 1, t, &[rate]));
        }
        let every = Duration::from_secs_f64(1000.0 / f64::from(hz.load(Relaxed).max(1)));
        out.sleep(every.saturating_sub(started.elapsed()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speaker() -> Speaker {
        Speaker {
            name: "Loudspeaker".into(), of: "speaker".into(), gain: Some(1), sent: Some("in".into()), sent_factor: 16.0, out: Some("out".into()), current: Some("i".into()), voltage: Some("v".into()),
            ampere: 1.5, volt: 9.353, volt_gain_db: 15.0, least_ampere: 0.01, limits: Default::default(),
        }
    }

    #[test]
    fn a_coil_from_its_words() {
        let hex = |v: f32| format!("{:08x}", (v * 2_147_483_648.0) as i64 as i32);
        // 7 ohm: 0.7 V and 0.1 A
        let (v, i) = (0.7 / 9.353, 0.1 / 1.5);
        let text = format!(
            "start_ns: 77\nstate: Active\nfaults: 0\ngain_db: 7 15\nchip_millidegrees: 41500\ni: {} {}\nv: {} {}\nin: {}\nout: {}\ni: {}\n",
            hex(i), hex(-i), hex(v), hex(-v), hex(0.5 / 16.0), hex(0.25), hex(i)
        );
        let x = Snapshot::read(&text, Samples::Hex32).unwrap();
        assert_eq!((x.t, x.state.as_str(), x.faults, x.chip, x.words[0].1.len()), (77, "Active", Some(0), Some(41.5), 3));
        let mut c = Coil::default();
        let mut last = vec![];
        for _ in 0..600 {
            last = c.values(&speaker(), &x, 0.02);
        }
        let near = |a: f32, b: f32| (a - b).abs() < 0.02 * b.abs().max(1.0);
        assert!(near(last[0][0], 0.7) && near(last[1][1], 0.1) && near(last[2][0], 7.0) && near(last[3][0], 0.0), "{last:?}");
        assert!(near(last[5][0], -6.02), "{last:?}");
        assert!(Snapshot::read("nothing", Samples::Hex32).is_err());
    }

    #[test]
    fn as_much_as_the_driver_gives() {
        let x = Snapshot::read("i: 0.5 -0.5\nv: 0.5\nin: 0.1\ntemperature: 41.5\n", Samples::Number).unwrap();
        assert!(x.words[0].1 == [0.5, -0.5] && x.plain.contains(&("temperature".into(), 41.5)));
        // every mix sends as many values as the hello names
        for bits in 0..16 {
            let mut s = speaker();
            let drop = |bit: u32, f: &mut Option<String>| if bits & 1 << bit != 0 { *f = None };
            drop(0, &mut s.voltage);
            drop(1, &mut s.current);
            drop(2, &mut s.sent);
            drop(3, &mut s.out);
            let sent = Coil::default().values(&s, &x, 0.1);
            assert_eq!(shown(&s).iter().map(|x| x.2.len()).collect::<Vec<_>>(), sent.iter().map(Vec::len).collect::<Vec<_>>(), "{bits}");
        }
    }
}
