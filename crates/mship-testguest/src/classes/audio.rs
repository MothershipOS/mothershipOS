//! mship.audio, the guest side of its tests (docs/contracts/mship.audio-1.md): the virtio-snd PCMs with the kernel's
//! own ALSA interface (no alsa-lib in the test guest), the jack as ALSA controls and as input switches.
//!
//! - `audio.devices`: the PCMs, the jack controls, the jack switches
//! - `audio.start {device, dir: "out"|"in", rate, channels, ms, tones: [hz per channel], level, keep}`: plays the tones
//!   (0 Hz: silence) or records, on its own thread; `{id}`
//! - `audio.mark {id}`: the frames done so far
//! - `audio.result {id, stop}`: waits for the end (`stop`: ends it now): `{frames, wall_ms, xruns, error, levels,
//!   samples}`. `levels`: the highest value of each 20 ms recorded; `samples`: the first `keep` ones of channel 1
//! - `audio.switches`: the jack switches alone

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// <sound/asound.h>, <linux/input.h> (64-bit)
mod abi {
    pub const PCM_INFO: u32 = 0x8120_4101;
    pub const HW_REFINE: u32 = 0xc260_4110;
    pub const HW_PARAMS: u32 = 0xc260_4111;
    pub const SW_PARAMS: u32 = 0xc088_4113;
    pub const PREPARE: u32 = 0x4140;
    pub const START: u32 = 0x4142;
    pub const DROP: u32 = 0x4143;
    pub const DRAIN: u32 = 0x4144;
    pub const WRITEI: u32 = 0x4018_4150;
    pub const READI: u32 = 0x8018_4151;
    pub const ELEM_LIST: u32 = 0xc050_5510;
    pub const ELEM_READ: u32 = 0xc4c8_5512;
    pub const EVIOCGSW: u32 = 0x8008_451b;
    pub const EVIOCGBIT_SW: u32 = 0x8008_4525;
    pub const EVIOCGNAME: u32 = 0x8040_4506;
    /// struct snd_pcm_hw_params: masks at 4 (32 bytes each), intervals at 260 (12 bytes each, from parameter 8)
    pub const ACCESS: usize = 0;
    pub const FORMAT: usize = 1;
    pub const SUBFORMAT: usize = 2;
    pub const CHANNELS: usize = 10;
    pub const RATE: usize = 11;
    pub const PERIOD_SIZE: usize = 13;
    pub const BUFFER_SIZE: usize = 17;
    pub const RW_INTERLEAVED: u32 = 3;
    pub const S16_LE: u32 = 2;
}

fn ioctl(f: &File, req: u32, arg: *mut u8) -> Result<(), i32> {
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg) };
    if r < 0 { Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0)) } else { Ok(()) }
}

fn os(e: i32) -> String {
    std::io::Error::from_raw_os_error(e).to_string()
}

fn cstr(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).into_owned()
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap())
}

fn put(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_ne_bytes());
}

fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_ne_bytes());
}

/// The PCMs of /dev/snd: (card, device, "out" | "in", path).
fn pcms() -> Vec<(u32, u32, &'static str, PathBuf)> {
    let mut v: Vec<_> = std::fs::read_dir("/dev/snd").into_iter().flatten().flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            let (card, rest) = n.strip_prefix("pcmC")?.split_once('D')?;
            let dir = match rest.chars().last()? { 'p' => "out", 'c' => "in", _ => return None };
            Some((card.parse().ok()?, rest[..rest.len() - 1].parse().ok()?, dir, e.path()))
        })
        .collect();
    v.sort();
    v
}

fn open(p: &Path) -> Result<File, String> {
    std::fs::OpenOptions::new().read(true).write(true).open(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// The jack controls ("... Jack") of every card: name, PCM device, on.
fn jacks() -> Vec<Value> {
    let mut out = vec![];
    let mut ctls: Vec<_> = std::fs::read_dir("/dev/snd").into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.to_string_lossy().contains("/controlC")).collect();
    ctls.sort();
    for c in ctls {
        let Ok(f) = open(&c) else { continue };
        let mut ids = vec![0u8; 64 * 512];
        let mut list = [0u8; 80];
        put(&mut list, 4, 512);
        put64(&mut list, 16, ids.as_mut_ptr() as u64);
        if ioctl(&f, abi::ELEM_LIST, list.as_mut_ptr()).is_err() {
            continue;
        }
        for id in ids.chunks(64).take(u32_at(&list, 8) as usize) {
            let name = cstr(&id[16..60]);
            if !name.ends_with("Jack") {
                continue;
            }
            let mut v = vec![0u8; 1224];
            v[..64].copy_from_slice(id);
            let on = ioctl(&f, abi::ELEM_READ, v.as_mut_ptr()).ok().map(|_| v[72] != 0);
            out.push(json!({"name": name, "device": u32_at(id, 8), "on": on}));
        }
    }
    out
}

/// The input device with headphone and microphone insert switches.
fn switches() -> Value {
    const HEADPHONE: u32 = 2;
    const MICROPHONE: u32 = 4;
    for e in std::fs::read_dir("/dev/input").into_iter().flatten().flatten() {
        if !e.file_name().to_string_lossy().starts_with("event") {
            continue;
        }
        let Ok(f) = File::open(e.path()) else { continue };
        let (mut has, mut is, mut name) = ([0u8; 8], [0u8; 8], [0u8; 64]);
        if ioctl(&f, abi::EVIOCGBIT_SW, has.as_mut_ptr()).is_err() || ioctl(&f, abi::EVIOCGSW, is.as_mut_ptr()).is_err() {
            continue;
        }
        let (has, is) = (u64::from_le_bytes(has), u64::from_le_bytes(is));
        if has >> HEADPHONE & 1 == 1 && has >> MICROPHONE & 1 == 1 {
            let _ = ioctl(&f, abi::EVIOCGNAME, name.as_mut_ptr());
            return json!({"name": cstr(&name), "headphone": is >> HEADPHONE & 1 == 1, "microphone": is >> MICROPHONE & 1 == 1});
        }
    }
    Value::Null
}

fn devices() -> Value {
    let list: Vec<Value> = pcms().into_iter()
        .map(|(card, device, dir, path)| {
            // the info is asked without waiting for a stream someone else has open
            let info = std::os::unix::fs::OpenOptionsExt::custom_flags(std::fs::OpenOptions::new().read(true).write(true), libc::O_NONBLOCK)
                .open(&path).map_err(|e| e.to_string())
                .and_then(|f| {
                    let mut i = [0u8; 288];
                    ioctl(&f, abi::PCM_INFO, i.as_mut_ptr()).map_err(os)?;
                    Ok(cstr(&i[80..160]))
                });
            let (name, error) = match info { Ok(n) => (n, None), Err(e) => (String::new(), Some(e)) };
            json!({"card": card, "device": device, "dir": dir, "name": name, "error": error})
        })
        .collect();
    json!({"pcms": list, "jacks": jacks(), "switches": switches()})
}

/// Set a stream up: S16_LE, interleaved; its (period, buffer) in frames.
fn setup(f: &File, rate: u32, channels: u32, out: bool) -> Result<(usize, usize), String> {
    let mut p = [0u8; 608];
    let mask = |p: &mut [u8], n: usize, bit: u32| put(p, 4 + n * 32, 1 << bit);
    let iv = |n: usize| 260 + (n - 8) * 12;
    for m in 0..3 {
        p[4 + m * 32..4 + (m + 1) * 32].fill(0);
    }
    mask(&mut p, abi::ACCESS, abi::RW_INTERLEAVED);
    mask(&mut p, abi::FORMAT, abi::S16_LE);
    mask(&mut p, abi::SUBFORMAT, 0);
    for n in 8..20 {
        put(&mut p, iv(n), 0);
        put(&mut p, iv(n) + 4, u32::MAX);
    }
    for (n, v) in [(abi::CHANNELS, channels), (abi::RATE, rate)] {
        put(&mut p, iv(n), v);
        put(&mut p, iv(n) + 4, v);
        put(&mut p, iv(n) + 8, 1 << 2); // integer
    }
    put(&mut p, 512, u32::MAX);
    ioctl(f, abi::HW_REFINE, p.as_mut_ptr()).map_err(|e| format!("{rate} Hz, {channels} channels, S16: {}", os(e)))?;
    // about 10 ms periods, 80 ms of buffer, within what the device has
    let period = (rate / 100).clamp(u32_at(&p, iv(abi::PERIOD_SIZE)), u32_at(&p, iv(abi::PERIOD_SIZE) + 4));
    put(&mut p, iv(abi::PERIOD_SIZE), period);
    put(&mut p, iv(abi::PERIOD_SIZE) + 4, period + period / 4);
    put(&mut p, 512, u32::MAX);
    ioctl(f, abi::HW_REFINE, p.as_mut_ptr()).map_err(|e| format!("period of {period} frames: {}", os(e)))?;
    let (lo, hi) = (u32_at(&p, iv(abi::BUFFER_SIZE)), u32_at(&p, iv(abi::BUFFER_SIZE) + 4));
    let want = (rate * 8 / 100).clamp(lo, hi);
    put(&mut p, iv(abi::BUFFER_SIZE), want.saturating_sub(period).max(lo));
    put(&mut p, iv(abi::BUFFER_SIZE) + 4, (want + period).min(hi));
    put(&mut p, 512, u32::MAX);
    ioctl(f, abi::HW_PARAMS, p.as_mut_ptr()).map_err(|e| format!("hw_params: {}", os(e)))?;
    let (period, buffer) = (u32_at(&p, iv(abi::PERIOD_SIZE)) as usize, u32_at(&p, iv(abi::BUFFER_SIZE)) as usize);
    let mut s = [0u8; 136];
    put(&mut s, 4, 1); // period_step
    put64(&mut s, 16, period as u64); // avail_min
    put64(&mut s, 32, if out { u64::MAX >> 1 } else { 1 }); // start_threshold: playback starts when we say
    put64(&mut s, 40, buffer as u64); // stop_threshold: an underrun stops it, and is counted
    ioctl(f, abi::SW_PARAMS, s.as_mut_ptr()).map_err(|e| format!("sw_params: {}", os(e)))?;
    ioctl(f, abi::PREPARE, std::ptr::null_mut()).map_err(|e| format!("prepare: {}", os(e)))?;
    Ok((period, buffer))
}

struct Job {
    id: u64,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    thread: std::thread::JoinHandle<Value>,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(vec![]);
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Ask {
    path: PathBuf,
    out: bool,
    rate: u32,
    channels: u32,
    frames: u64,
    tones: Vec<f64>,
    level: f64,
    keep: usize,
}

impl Ask {
    fn from(a: &Value) -> Result<Self, String> {
        let device = a["device"].as_u64().ok_or("which PCM device?")? as u32;
        let dir = a["dir"].as_str().unwrap_or("out");
        let rate = a["rate"].as_u64().unwrap_or(48000) as u32;
        let path = pcms().into_iter().find(|p| p.1 == device && p.2 == dir).map(|p| p.3)
            .ok_or_else(|| format!("no PCM {device} ({dir}) in the guest"))?;
        Ok(Self {
            path, out: dir == "out", rate, channels: a["channels"].as_u64().unwrap_or(2) as u32,
            frames: a["ms"].as_u64().unwrap_or(500) * u64::from(rate) / 1000,
            tones: a["tones"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect(),
            level: a["level"].as_f64().unwrap_or(0.01).clamp(0.0, 0.1),
            keep: a["keep"].as_u64().unwrap_or(0) as usize,
        })
    }
}

/// Fill `buf` (interleaved) with the tones from frame `at` on, faded in over 5 ms (no click).
fn tone(buf: &mut [i16], at: u64, a: &Ask) {
    let ch = a.channels as usize;
    for (n, f) in buf.chunks_mut(ch).enumerate() {
        let t = at + n as u64;
        let fade = (t as f64 / (f64::from(a.rate) * 0.005)).min(1.0);
        for (c, s) in f.iter_mut().enumerate() {
            let hz = a.tones.get(c).copied().unwrap_or(0.0);
            let x = (std::f64::consts::TAU * hz * t as f64 / f64::from(a.rate)).sin();
            *s = (x * fade * a.level * 32767.0).round() as i16;
        }
    }
}

fn stream(a: &Ask, stop: &AtomicBool, done: &AtomicU64) -> Value {
    let mut xruns = 0u32;
    let mut levels: Vec<i32> = vec![];
    let mut samples: Vec<i16> = vec![];
    let mut at = 0u64;
    let mut wall = Duration::ZERO;
    let mut run = || -> Result<(), String> {
        let f = open(&a.path)?;
        let (period, buffer) = setup(&f, a.rate, a.channels, a.out)?;
        let ch = a.channels as usize;
        let mut buf = vec![0i16; period * ch];
        let bin = (a.rate / 50) as u64;
        let mut started: Option<Instant> = None;
        let begin = Instant::now();
        while at < a.frames && !stop.load(Ordering::Relaxed) {
            let n = (period as u64).min(a.frames - at) as usize;
            if a.out {
                tone(&mut buf[..n * ch], at, a);
                if started.is_none() && at as usize + n > buffer {
                    ioctl(&f, abi::START, std::ptr::null_mut()).map_err(|e| format!("start: {}", os(e)))?;
                    started = Some(Instant::now());
                }
            } else if started.is_none() {
                started = Some(Instant::now());
            }
            let mut x = [0u8; 24];
            put64(&mut x, 8, buf.as_mut_ptr() as u64);
            put64(&mut x, 16, n as u64);
            match ioctl(&f, if a.out { abi::WRITEI } else { abi::READI }, x.as_mut_ptr()) {
                Ok(()) => {}
                Err(libc::EPIPE) => {
                    xruns += 1;
                    if xruns > 50 {
                        return Err("more than 50 underruns".into());
                    }
                    ioctl(&f, abi::PREPARE, std::ptr::null_mut()).map_err(|e| format!("prepare after an underrun: {}", os(e)))?;
                    if a.out {
                        // the queue is empty: it starts again with the next buffers
                        ioctl(&f, abi::WRITEI, x.as_mut_ptr()).map_err(|e| format!("write after an underrun: {}", os(e)))?;
                        let _ = ioctl(&f, abi::START, std::ptr::null_mut());
                    } else {
                        continue;
                    }
                }
                Err(e) => return Err(format!("{} after {at} frames: {}", if a.out { "write" } else { "read" }, os(e))),
            }
            let got = i64::from_ne_bytes(x[..8].try_into().unwrap()).max(0) as usize;
            if !a.out {
                for (k, fr) in buf[..got * ch].chunks(ch).enumerate() {
                    let i = ((at + k as u64) / bin) as usize;
                    if levels.len() <= i {
                        levels.resize(i + 1, 0);
                    }
                    levels[i] = levels[i].max(fr.iter().map(|s| i32::from(*s).abs()).max().unwrap_or(0));
                    if samples.len() < a.keep {
                        samples.push(fr[0]);
                    }
                }
            }
            at += got as u64;
            done.store(at, Ordering::Relaxed);
        }
        if a.out {
            if started.is_none() {
                ioctl(&f, abi::START, std::ptr::null_mut()).map_err(|e| format!("start: {}", os(e)))?;
                started = Some(Instant::now());
            }
            let end = if stop.load(Ordering::Relaxed) { abi::DROP } else { abi::DRAIN };
            ioctl(&f, end, std::ptr::null_mut()).map_err(|e| format!("drain: {}", os(e)))?;
        } else {
            let _ = ioctl(&f, abi::DROP, std::ptr::null_mut());
        }
        wall = started.unwrap_or(begin).elapsed();
        Ok(())
    };
    let error = run().err();
    let hex: String = samples.iter().map(|s| format!("{:04x}", *s as u16)).collect();
    json!({"frames": at, "wall_ms": wall.as_secs_f64() * 1000.0, "xruns": xruns, "error": error, "levels": levels, "samples": hex})
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let id = args["id"].as_u64();
    match command {
        "devices" => Ok(devices()),
        "switches" => Ok(json!({"switches": switches(), "jacks": jacks()})),
        "start" => {
            let ask = Ask::from(args)?;
            let (id, stop, done) = (NEXT.fetch_add(1, Ordering::Relaxed), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
            let (s, d) = (stop.clone(), done.clone());
            let thread = std::thread::spawn(move || stream(&ask, &s, &d));
            JOBS.lock().unwrap().push(Job { id, stop, done, thread });
            Ok(json!({"id": id}))
        }
        "mark" => {
            let jobs = JOBS.lock().unwrap();
            let j = jobs.iter().find(|j| Some(j.id) == id).ok_or("audio.mark: no such stream")?;
            Ok(json!({"frames": j.done.load(Ordering::Relaxed)}))
        }
        "result" => {
            let j = {
                let mut jobs = JOBS.lock().unwrap();
                let n = jobs.iter().position(|j| Some(j.id) == id).ok_or("audio.result: no such stream")?;
                jobs.swap_remove(n)
            };
            if args["stop"] == true {
                j.stop.store(true, Ordering::Relaxed);
            }
            let end = Instant::now() + Duration::from_secs(10);
            while !j.thread.is_finished() {
                if Instant::now() > end {
                    // it hangs in the kernel: say how far it came (the thread is left behind)
                    j.stop.store(true, Ordering::Relaxed);
                    return Err(format!("the stream does not end: stuck after {} frames", j.done.load(Ordering::Relaxed)));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            j.thread.join().map_err(|_| "the stream's thread failed".into())
        }
        _ => Err(format!("audio.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_per_channel() {
        let a = Ask { path: "/".into(), out: true, rate: 48000, channels: 2, frames: 0, tones: vec![1000.0, 0.0], level: 0.1, keep: 0 };
        let mut b = vec![0i16; 960];
        tone(&mut b, 4800, &a);
        assert!(b.iter().step_by(2).any(|s| *s > 3000) && b.iter().step_by(2).all(|s| *s <= 3277));
        assert!(b.iter().skip(1).step_by(2).all(|s| *s == 0));
        // 1000 Hz at 48 kHz: the same again every 48 frames
        assert_eq!(b[0], b[96]);
    }

    /// The structures and ioctls against a real sound card, silently: `MSHIP_TEST_PCM=3 cargo test -- --ignored`
    #[test]
    #[ignore = "needs a sound card"]
    fn a_real_pcm() {
        println!("{}", devices());
        let dev: u64 = std::env::var("MSHIP_TEST_PCM").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        for rate in [44100, 48000] {
            let id = run("start", &json!({"device": dev, "dir": "out", "rate": rate, "ms": 1500, "tones": [0, 0]})).unwrap();
            let r = run("result", &id).unwrap();
            println!("{r}");
            assert_eq!(r["error"], Value::Null);
            assert_eq!(r["frames"], 1500 * rate / 1000);
            let wall = r["wall_ms"].as_f64().unwrap();
            assert!((1400.0..1650.0).contains(&wall), "{wall}");
        }
    }
}
