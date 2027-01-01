//! Sound in and out through PipeWire's own command, `pw-cat`: what the outputs get, the microphones, the test sounds.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use crate::config::{Config, Kind, Source};
use crate::out::{Out, now};

pub fn command(c: &Config, program: &str) -> Command {
    let mut all = c.run_as.iter().map(String::as_str).chain([program]);
    let mut p = Command::new(all.next().expect("the program"));
    p.args(all).stderr(Stdio::null());
    p
}

/// Ends it at once, with what it started (it may run through another program).
pub fn end(c: &mut Child) {
    // SAFETY: only a signal, to the group that was made for it
    unsafe { libc::kill(-(c.id() as i32), libc::SIGKILL) };
    let _ = c.wait();
}

pub fn grouped(p: &mut Command) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    p.process_group(0).spawn()
}

/// When the blocks' samples were there. A block can only be read late, never early, so the earliest ones count; the leak
/// follows the sound card's clock.
#[derive(Default)]
pub struct Clock {
    next: Option<f64>,
}

impl Clock {
    /// The first sample's time, ns, of `ns` of sound that were read at `t`.
    pub fn block(&mut self, t: i64, ns: f64) -> i64 {
        let start = t as f64 - ns;
        let at = match self.next {
            Some(n) if (start - n).abs() < 1e8 => {
                let late = start - n;
                n + if late < 0.0 { late } else { late * 0.0002 }
            }
            _ => start,
        };
        self.next = Some(at + ns);
        at as i64
    }
}

/// Follows one source until the connection is over. An output is only listened to while something else plays: listening alone
/// doesn't switch it on. A microphone is switched on, while `mics` is set.
pub fn listen(c: &Config, i: usize, out: &Arc<Out>, mics: &Arc<AtomicBool>) {
    let s = &c.sources[i];
    let key = format!("listen:{}", s.id);
    let mut told = String::new();
    let mut tell = |now: &str| {
        if told != now {
            out.state(&key, now);
            told = now.into();
        }
    };
    if s.node.is_empty() {
        return tell("no PipeWire node for it");
    }
    while !out.over() {
        if s.kind == Kind::Mic && !mics.load(Relaxed) {
            tell("off");
            out.sleep(Duration::from_millis(100));
            continue;
        }
        tell("on");
        let wanted = || s.kind == Kind::Output || mics.load(Relaxed);
        if let Err(e) = one(c, i, out, &wanted) {
            tell(&format!("{e:#}"));
            out.sleep(Duration::from_secs(1));
        }
    }
}

fn one(c: &Config, i: usize, out: &Arc<Out>, wanted: &dyn Fn() -> bool) -> Result<()> {
    let s = &c.sources[i];
    let own = if s.kind == Kind::Output { "stream.capture.sink = true node.passive = true" } else { "" };
    let mut p = command(c, "pw-cat");
    p.args(["-r", "-a", "--format", "f32", "--target", &s.node, "--rate", &s.rate.to_string(), "--channels", &s.channels.len().to_string()])
        .args(["--latency", &s.block.to_string(), "-P"])
        // without the last two it would listen to another device when this one isn't there
        .arg(format!("{{ {own} node.name = \"audio-scope.{}\" media.name = \"audio-scope\" node.dont-fallback = true node.dont-reconnect = true }}", s.id))
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = grouped(&mut p).context("pw-cat")?;
    let mut r = child.stdout.take().expect("piped");
    use std::os::fd::AsRawFd;
    let fd = r.as_raw_fd();
    let result = (|| {
        let frame = s.channels.len() * 4;
        let mut clock = Clock::default();
        let (mut b, mut have) = (vec![0u8; frame * 4096], 0);
        while !out.over() && wanted() {
            let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd
            if unsafe { libc::poll(&mut p, 1, 200) } == 0 {
                continue;
            }
            let n = r.read(&mut b[have..])?;
            let t = now();
            ensure!(n > 0, "{} isn't there", s.node);
            have += n;
            let whole = have / frame * frame;
            if whole > 0 {
                let at = clock.block(t, (whole / frame) as f64 * 1e9 / f64::from(s.rate));
                out.put(wire::frame(wire::AUDIO, i, at, &b[..whole]));
                b.copy_within(whole..have, 0);
                have -= whole;
            }
        }
        Ok(())
    })();
    end(&mut child);
    result
}

// ---------------------------------------------------------------- test sounds

const RATE: f64 = 48_000.0;

/// A test sound, mono, its peaks at `db` of full scale. It comes up over 0.3 s, so that one that is too loud can be stopped.
pub fn make(what: &str, hz: f64, seconds: f64, db: f64, clip: Option<&str>) -> Result<Vec<f32>> {
    ensure!((-90.0..=0.0).contains(&db), "level {db} dB: -90 to 0");
    ensure!((0.05..=60.0).contains(&seconds), "{seconds} s: 0.05 to 60");
    ensure!((20.0..=20_000.0).contains(&hz), "{hz} Hz: 20 to 20000");
    let n = (seconds * RATE) as usize;
    let tau = std::f64::consts::TAU;
    let mut v: Vec<f64> = match what {
        "tone" => (0..n).map(|i| (tau * hz * i as f64 / RATE).sin()).collect(),
        // 50 Hz to 20 kHz, the same time for every octave
        "sweep" => {
            let k = (20_000.0f64 / 50.0).ln();
            (0..n).map(|i| (tau * 50.0 * seconds / k * ((i as f64 / n as f64 * k).exp() - 1.0)).sin()).collect()
        }
        "pink" => {
            let (mut x, mut b) = (0x9e37_79b9_7f4a_7c15u64, [0.0f64; 3]);
            (0..n).map(|_| {
                (x ^= x << 13, x ^= x >> 7, x ^= x << 17);
                let w = (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0;
                b = [0.99765 * b[0] + w * 0.0990460, 0.963 * b[1] + w * 0.2965164, 0.57 * b[2] + w * 1.0526913];
                b.iter().sum::<f64>() + w * 0.1848
            }).collect()
        }
        "clip" => wav(&std::fs::read(clip.context("there is no clip for this phone")?)?)?.into_iter().take(n).collect(),
        w => bail!("no sound {w:?}: tone, sweep, pink, clip"),
    };
    let most = v.iter().fold(1e-9f64, |a, x| a.max(x.abs()));
    let (by, fade) = (10f64.powf(db / 20.0) / most, 0.01 * RATE);
    let n = v.len();
    v.iter_mut().enumerate().for_each(|(i, x)| *x *= by * (i as f64 / (0.3 * RATE)).min((n - 1 - i) as f64 / fade).min(1.0));
    Ok(v.into_iter().map(|x| x as f32).collect())
}

/// 16 bit at 48 kHz, the channels averaged.
fn wav(b: &[u8]) -> Result<Vec<f64>> {
    ensure!(b.len() > 44 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE", "not a WAV file");
    let (mut at, mut channels) = (12, 0);
    while at + 8 <= b.len() {
        let n = u32::from_le_bytes(b[at + 4..at + 8].try_into()?) as usize;
        let d = &b[at + 8..(at + 8).saturating_add(n).min(b.len())];
        match &b[at..at + 4] {
            b"fmt " => {
                ensure!(d.len() >= 16 && d[14] == 16 && d[4..8] == 48_000u32.to_le_bytes(), "the clip isn't 16 bit at 48 kHz");
                channels = d[2] as usize;
            }
            b"data" => {
                ensure!(channels > 0, "no format before the sound");
                return Ok(d.chunks_exact(2 * channels).map(|f| f.chunks(2).map(|s| f64::from(i16::from_le_bytes([s[0], s[1]]))).sum::<f64>() / channels as f64 / 32768.0).collect());
            }
            _ => (),
        }
        at += 8 + n + n % 2;
    }
    bail!("no sound in the clip")
}

/// Plays until the end, or until `stop`.
pub fn play(c: &Config, s: &Source, sound: &[f32], stop: &AtomicBool) -> Result<()> {
    ensure!(s.kind == Kind::Output, "{} isn't an output", s.name);
    let mut p = command(c, "pw-cat");
    p.args(["-p", "-a", "--format", "f32", "--target", &s.node, "--rate", "48000", "--channels", "2", "--latency", "960", "-P"])
        .arg("{ node.name = \"audio-scope.test\" media.name = \"audio-scope test sound\" node.dont-fallback = true node.dont-reconnect = true }")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    let mut child = grouped(&mut p).context("pw-cat")?;
    let mut w = child.stdin.take().expect("piped");
    use std::os::fd::AsRawFd;
    // enough for a busy moment, short enough to keep the time
    // SAFETY: only a size
    unsafe { libc::fcntl(w.as_raw_fd(), libc::F_SETPIPE_SZ, 32768) };
    let result = (|| {
        for b in sound.chunks(480) {
            if stop.load(Relaxed) {
                end(&mut child);
                return Ok(());
            }
            let b: Vec<u8> = b.iter().flat_map(|x| [x.to_le_bytes(), x.to_le_bytes()]).flatten().collect();
            w.write_all(&b).with_context(|| format!("{} doesn't play", s.name))?;
        }
        drop(w);
        while child.try_wait()?.is_none() {
            if stop.load(Relaxed) {
                end(&mut child);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    })();
    if result.is_err() {
        end(&mut child);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_blocks_do_not_shake_the_time() {
        let mut c = Clock::default();
        let ns = 1e7;
        let mut last = c.block(1_000_000_000, ns);
        for i in 1..1000i64 {
            // up to 5 ms late
            let t = c.block(1_000_000_000 + i * 10_000_000 + (i * 7919 % 5_000_000), ns);
            // the first ones find the earliest
            assert!(i < 100 || (t - last - 10_000_000).abs() < 500_000, "{i}: {}", t - last);
            last = t;
        }
        assert!((last - (990_000_000 + 999 * 10_000_000)).abs() < 1_500_000);
        let t = c.block(60_000_000_000, ns);
        assert_eq!(t, 59_990_000_000, "a gap");
    }

    #[test]
    fn never_louder_than_said() {
        for what in ["tone", "sweep", "pink"] {
            let v = make(what, 1000.0, 1.0, -20.0, None).unwrap();
            let most = v.iter().fold(0.0f32, |a, x| a.max(x.abs()));
            assert!((0.09..=0.10001).contains(&most) && v[0] == 0.0 && v.len() == 48_000, "{what} {most}");
        }
        assert!(make("tone", 1000.0, 1.0, 3.0, None).is_err() && make("tone", 1000.0, 1.0, f64::NAN, None).is_err());
    }
}
