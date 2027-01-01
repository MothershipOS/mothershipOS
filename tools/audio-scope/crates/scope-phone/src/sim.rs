//! A phone that isn't there: music on the loudspeaker, a tone now and then on the earpiece, a microphone that hears both. For
//! trying the page and the commands; every name says that it is simulated.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::amplifiers::Reader;
use crate::config::{Config, Kind};
use crate::out::{Out, now};

const N: usize = 480;

pub struct Sim {
    /// per source: volume, muted
    pub volume: Mutex<Vec<(f32, bool)>>,
    /// a test sound: output, samples, how far
    test: Mutex<Option<(usize, Vec<f32>, usize)>>,
    /// the loudspeaker's level now, mean square; its coil's warmth, degrees
    coil: Mutex<(f32, f32)>,
}

/// -1 to 1
fn noise(x: &mut u64) -> f32 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    (*x >> 40) as f32 / (1u64 << 23) as f32 - 1.0
}

impl Sim {
    pub fn new(c: &Config) -> Sim {
        Sim { volume: Mutex::new(c.sources.iter().map(|s| (if s.kind == Kind::Output { 0.5 } else { 1.0 }, false)).collect()), test: Mutex::default(), coil: Mutex::default() }
    }

    pub fn play(&self, of: usize, sound: Vec<f32>) {
        *self.test.lock().expect("ok") = Some((of, sound, 0));
    }

    pub fn stop(&self) {
        *self.test.lock().expect("ok") = None;
    }

    pub fn graph(&self, c: &Config, out: &Out) {
        let v = self.volume.lock().expect("ok");
        let mut nodes: Vec<Value> = c.sources.iter().zip(&*v).enumerate().map(|(i, (s, v))| json!({
            "id": 30 + i, "name": s.node, "whose": s.name, "class": if s.kind == Kind::Output { "Audio/Sink" } else { "Audio/Source" }, "state": "running", "volumes": [v.0, v.0], "soft": [v.0, v.0], "mute": v.1
        })).collect();
        nodes.push(json!({"id": 50, "name": "vm.demo", "whose": "a VM (simulated)", "class": "Stream/Output/Audio", "media": "music", "state": "running", "volumes": [0.8, 0.8], "soft": [0.8, 0.8], "mute": false}));
        out.json(wire::GRAPH, &json!({"nodes": nodes, "links": [[50, 30, "active"]]}));
    }

    pub fn amplifier(self: &Arc<Self>) -> Reader {
        let me = self.clone();
        let mut x = 88_172_645_463_325_252u64;
        Box::new(move || {
            let (p, warm) = *me.coil.lock().expect("ok");
            let hex = |v: f32| format!("{:08x} ", (f64::from(v.clamp(-0.9999, 0.9999)) * 2_147_483_648.0) as i64 as i32);
            let (mut i, mut v, mut si, mut so) = (String::new(), String::new(), String::new(), String::new());
            // the limiter takes away above -14 dB
            let out = p / (1.0 + p / 0.04).powf(0.6);
            let volt = out.sqrt() * 8.0;
            let ohm = 7.2 * (1.0 + 0.0039 * warm);
            for _ in 0..24 {
                let a = noise(&mut x) * 1.7;
                v += &hex(volt * a / 9.353);
                i += &hex((volt * a / ohm + 0.0008 * noise(&mut x)) / 1.5);
                si += &hex(p.sqrt() * a / 16.0);
                so += &hex(out.sqrt() * a);
            }
            std::thread::sleep(Duration::from_millis(3));
            let chip = 41_000 + (noise(&mut x) * 2000.0) as i32;
            Ok(format!("start_ns: {}\nstate: Active\nfaults: 0\ngain_db: 7 15\nchip_millidegrees: {chip}\nboost_millivolts: {}\nloudspeaker_i: {i}\nloudspeaker_v: {v}\nloudspeaker_in_16th: {si}\nloudspeaker_out: {so}\n", now(), 8400 + (volt * 100.0) as i32))
        })
    }

    /// The outputs' own sound at one moment.
    fn own(k: usize, s: f64) -> f64 {
        let tau = std::f64::consts::TAU;
        if k == 0 {
            // four notes a second, and a pause every 16 s
            let beat = s * 4.0;
            let note = [220.0, 277.18, 329.63, 440.0, 392.0, 329.63, 277.18, 246.94][beat as usize % 8];
            let e = (-beat.fract() * 3.0).exp() * if s % 16.0 > 13.0 { 0.0 } else { 0.5 };
            (1..6).map(|h| (tau * note * f64::from(h) * s).sin() / f64::from(h * h)).sum::<f64>() * e
        } else if s % 10.0 < 2.0 {
            0.1 * (tau * 1000.0 * s).sin()
        } else {
            0.0
        }
    }

    /// The test sound's next block, if it is for this output.
    fn test(&self, i: usize, out: &Out) -> [f32; N] {
        let mut b = [0.0; N];
        let mut g = self.test.lock().expect("ok");
        if let Some((of, s, at)) = &mut *g
            && *of == i
        {
            let part = &s[*at..(*at + N).min(s.len())];
            b[..part.len()].copy_from_slice(part);
            *at += part.len();
            if *at == s.len() {
                *g = None;
                out.event("test", "info", "test sound over");
            }
        }
        b
    }

    pub fn run(&self, c: &Config, out: &Out, mics: &AtomicBool) {
        for p in &c.pcms {
            out.state(&p.key(), "RUNNING");
        }
        for k in &c.controls {
            out.state(&format!("gain:{}:{}", k.of, k.label), if k.of == "earpiece" { 7.0 } else { 15.0 });
        }
        self.graph(c, out);
        let (mut next, mut at, mut x) = (Instant::now(), 0usize, 88_172_645_463_325_252u64);
        let mut echo = vec![0.0f32; 4800];
        let outputs: Vec<usize> = (0..c.sources.len()).filter(|i| c.sources[*i].kind == Kind::Output).collect();
        while !out.over() {
            next += Duration::from_millis(10);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            let t = now() - 10_000_000;
            let volumes = self.volume.lock().expect("ok").clone();
            let mut heard = [0.0f32; N];
            for (k, &i) in outputs.iter().enumerate() {
                let test = self.test(i, out);
                let gain = if volumes[i].1 { 0.0 } else { volumes[i].0 };
                let (mut v, mut power) = (Vec::with_capacity(2 * N), 0.0);
                for (j, test) in test.iter().enumerate() {
                    let x = Self::own(k, (at + j) as f64 / 48_000.0) as f32 + test;
                    v.extend([x, x * 0.8]);
                    heard[j] += x * gain * if k == 0 { 0.2 } else { 0.05 };
                    power += (x * gain).powi(2) / N as f32;
                }
                if k == 0 {
                    let mut c = self.coil.lock().expect("ok");
                    c.0 += 0.2 * (power - c.0);
                    c.1 += (400.0 * c.0 - c.1) * 0.0007;
                }
                out.put(wire::floats(wire::AUDIO, i, t, &v));
            }
            let v: Vec<f32> = heard.iter().enumerate().flat_map(|(j, h)| {
                // 10 ms later
                let late = echo[(at + j + 4800 - 480) % 4800];
                echo[(at + j) % 4800] = *h;
                [late + 0.002 * noise(&mut x), 0.0]
            }).collect();
            for i in (0..c.sources.len()).filter(|i| mics.load(Relaxed) && c.sources[*i].kind == Kind::Mic) {
                out.put(wire::floats(wire::AUDIO, i, t, &v));
            }
            for i in 0..c.pcms.len() {
                out.put(wire::floats(wire::VALUES, i, t, &[20.0 + 8.0 * ((at / N) as f32 * 0.9).sin()]));
            }
            at += N;
            if at.is_multiple_of(48_000 * 45) {
                out.event("xrun", "error", "Loudspeaker: the stream broke off and started again (XRUN), simulated");
            }
        }
    }
}
