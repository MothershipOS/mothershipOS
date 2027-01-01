//! Logs, in a folder of this PC only: `scope.frames`, the page's frames as they came (`scope serve --log` shows them again), and
//! `events.jsonl`.
//!
//! Of a microphone only its level (every 20 ms) and ten coarse spectra a second are written: nobody can be understood from that.
//! Sound itself is written only while "record sound" is on.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{BufWriter, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::store::{Frame, parts};

/// A microphone's level is written once per so many milliseconds, and every so many of its spectra.
const LEVEL_MS: usize = 20;
const SPECTRA: u32 = 5;
/// Recording ends by itself.
const RECORD_S: f64 = 600.0;

/// A microphone's last milliseconds: when they began, how many, and peak and power per channel.
struct Level {
    t: i64,
    n: usize,
    now: Vec<(f32, f32)>,
}

struct Wav {
    f: BufWriter<File>,
    bytes: u32,
}

pub struct Log {
    pub dir: PathBuf,
    frames: BufWriter<File>,
    events: File,
    bytes: u64,
    spectra: BTreeMap<u16, u32>,
    levels: BTreeMap<u16, Level>,
    recording: Option<(BTreeMap<usize, Wav>, std::time::Instant)>,
    recorded: u32,
}

fn create(p: &Path) -> Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(p).with_context(|| p.display().to_string())
}

pub fn home() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share"))).context("no home")?;
    Ok(base.join("audio-scope"))
}

impl Log {
    pub fn start(home: &Path, name: &str, before: &[Frame]) -> Result<Log> {
        let dir = home.join(name);
        ensure!(!dir.ancestors().any(|d| d.join(".git").exists()), "{} is in a repository", dir.display());
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let mut l = Log { frames: BufWriter::new(create(&dir.join("scope.frames"))?), events: create(&dir.join("events.jsonl"))?, dir, bytes: 0, spectra: BTreeMap::new(), levels: BTreeMap::new(), recording: None, recorded: 0 };
        // what holds now: the hello and the states, not the past
        before.iter().try_for_each(|f| l.frame(f))?;
        Ok(l)
    }

    pub fn json(&self) -> Value {
        json!({"folder": self.dir, "bytes": self.bytes, "recording_sound": self.recording.is_some()})
    }

    pub fn frame(&mut self, f: &[u8]) -> Result<()> {
        self.bytes += f.len() as u64;
        self.frames.write_all(f)?;
        Ok(())
    }

    /// `mic`: how many channels, if it is a microphone's sound.
    pub fn put(&mut self, f: &[u8], mic: Option<usize>) -> Result<()> {
        let (h, p) = parts(f);
        if h.kind == wire::EVENT {
            let mut v: Value = serde_json::from_slice(p)?;
            v["t_ns"] = json!(h.t);
            writeln!(self.events, "{v}")?;
        }
        let Some(channels) = mic else { return self.frame(f) };
        if h.kind == wire::SPECTRUM {
            let n = self.spectra.entry(h.source).or_default();
            *n += 1;
            return if *n % SPECTRA == 0 { self.frame(f) } else { Ok(()) };
        }
        for (k, bin) in wire::to_floats(p).chunks_exact(3 * channels).enumerate() {
            let l = self.levels.entry(h.source).or_insert_with(|| Level { t: h.t + k as i64 * 1_000_000, n: 0, now: vec![(0.0, 0.0); channels] });
            for (l, b) in l.now.iter_mut().zip(bin.chunks_exact(3)) {
                *l = (l.0.max(b[1]).max(-b[0]), l.1 + b[2] * b[2]);
            }
            l.n += 1;
            if l.n == LEVEL_MS {
                let one: Vec<f32> = l.now.iter().flat_map(|l| [-l.0, l.0, (l.1 / LEVEL_MS as f32).sqrt()]).collect();
                let t = l.t;
                self.levels.remove(&h.source);
                self.frame(&wire::floats(wire::BINS, h.source as usize, t, &one.repeat(LEVEL_MS)))?;
            }
        }
        Ok(())
    }

    /// `x`: the frames of one block, interleaved.
    pub fn sound(&mut self, source: usize, rate: u32, channels: usize, id: &str, x: &[f32]) -> Result<()> {
        let Some((files, since)) = &mut self.recording else { return Ok(()) };
        if since.elapsed().as_secs_f64() > RECORD_S {
            return self.record(false);
        }
        if let std::collections::btree_map::Entry::Vacant(e) = files.entry(source) {
            let mut f = BufWriter::new(create(&self.dir.join(format!("sound-{}-{id}.wav", self.recorded)))?);
            f.write_all(&header(rate, channels, 0))?;
            e.insert(Wav { f, bytes: 0 });
        }
        let w = files.get_mut(&source).expect("just made");
        for x in x {
            w.f.write_all(&((x * 32768.0).round() as i16).to_le_bytes())?;
        }
        w.bytes += 2 * x.len() as u32;
        Ok(())
    }

    pub fn record(&mut self, on: bool) -> Result<()> {
        if on {
            if self.recording.is_none() {
                self.recorded += 1;
                self.recording = Some((BTreeMap::new(), std::time::Instant::now()));
            }
        } else if let Some((files, _)) = self.recording.take() {
            for mut w in files.into_values() {
                // the lengths are known now
                for (at, n) in [(4, w.bytes + 36), (40, w.bytes)] {
                    w.f.seek(std::io::SeekFrom::Start(at))?;
                    w.f.write_all(&n.to_le_bytes())?;
                }
                w.f.flush()?;
            }
        }
        Ok(())
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        let _ = self.record(false);
        let _ = self.frames.flush();
    }
}

fn header(rate: u32, channels: usize, bytes: u32) -> Vec<u8> {
    let c = channels as u32;
    let mut h = b"RIFF".to_vec();
    h.extend((bytes + 36).to_le_bytes());
    h.extend(b"WAVEfmt \x10\0\0\0\x01\0");
    h.extend((c as u16).to_le_bytes());
    h.extend(rate.to_le_bytes());
    h.extend((rate * c * 2).to_le_bytes());
    h.extend((c as u16 * 2).to_le_bytes());
    h.extend(16u16.to_le_bytes());
    h.extend(b"data");
    h.extend(bytes.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{store, tone};

    fn frames(p: &Path) -> Vec<(wire::Head, Vec<u8>)> {
        let b = std::fs::read(p).unwrap();
        let mut r = &b[..];
        std::iter::from_fn(|| (!r.is_empty()).then(|| wire::read(&mut r).unwrap())).collect()
    }

    #[test]
    fn a_microphone_leaves_levels_only() {
        let d = tempfile::tempdir().unwrap();
        let mut s = store();
        s.log = Some(Log::start(d.path(), "one", &s.all()).unwrap());
        for source in [0, 1] {
            tone(&mut s, source, if source == 0 { 2 } else { 1 }, 6_000_000_000, 20, 0.5);
        }
        assert!(!d.path().join("one/sound-1-m.wav").exists(), "no sound without the button");
        s.log.as_mut().unwrap().record(true).unwrap();
        tone(&mut s, 1, 1, 6_200_000_000, 10, 0.5);
        s.log = None;
        let all = frames(&d.path().join("one/scope.frames"));
        assert_eq!(all[0].0.kind, wire::HELLO);
        let of = |source, kind| all.iter().filter(|f| f.0.source == source && f.0.kind == kind).collect::<Vec<_>>();
        assert_eq!((of(0, wire::SPECTRUM).len(), of(1, wire::SPECTRUM).len()), (10, 3));
        for f in of(1, wire::BINS) {
            let v = wire::to_floats(&f.1);
            assert!(v.len() == 60 && v.chunks(3).all(|b| b == &v[..3] && b[0] == -b[1]), "20 ms, all the same");
        }
        let wav = std::fs::read(d.path().join("one/sound-1-m.wav")).unwrap();
        assert_eq!((wav.len(), u32::from_le_bytes(wav[40..44].try_into().unwrap())), (44 + 9600, 9600));
    }

    #[test]
    fn not_in_a_repository() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join(".git")).unwrap();
        assert!(Log::start(&d.path().join("x"), "one", &[]).is_err());
    }
}
