//! Reading an input device in the guest: opened once, its events collected on a thread until they are asked for.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub type Ev = (u16, u16, i32);

fn ioc_read(nr: u64, size: usize) -> libc::c_ulong {
    (2u64 << 30 | (size as u64) << 16 | (b'E' as u64) << 8 | nr) as libc::c_ulong
}

fn get(f: &File, nr: u64, buf: &mut [u8]) -> bool {
    unsafe { libc::ioctl(f.as_raw_fd(), ioc_read(nr, buf.len()) as _, buf.as_mut_ptr()) >= 0 }
}

fn bits(b: &[u8]) -> Vec<u16> {
    (0..b.len() * 8).filter(|i| b[i / 8] >> (i % 8) & 1 == 1).map(|i| i as u16).collect()
}

/// A device as the tests describe it.
#[derive(Debug, Clone, Default)]
pub struct Info {
    pub name: String,
    pub keys: Vec<u16>,
    /// code -> (value, minimum, maximum)
    pub abs: BTreeMap<u16, (i32, i32, i32)>,
}

fn info(f: &File) -> Info {
    let (mut name, mut keys, mut abs) = ([0u8; 128], [0u8; 96], [0u8; 8]);
    get(f, 0x06, &mut name);
    get(f, 0x21, &mut keys); // EVIOCGBIT(EV_KEY)
    get(f, 0x23, &mut abs); // EVIOCGBIT(EV_ABS)
    let axis = |c: u16| {
        let mut a = [0u8; 24];
        get(f, 0x40 + c as u64, &mut a);
        let n = |i: usize| i32::from_ne_bytes(a[i * 4..i * 4 + 4].try_into().unwrap());
        (c, (n(0), n(1), n(2)))
    };
    Info {
        name: String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap_or_default()).into_owned(),
        keys: bits(&keys),
        abs: bits(&abs).into_iter().map(axis).collect(),
    }
}

#[derive(Default)]
struct Got {
    events: Vec<Ev>,
    at: Option<Instant>,
}

/// A device's reader; its thread ends when the device goes or the reader is dropped.
#[derive(Default)]
pub struct Reader(Mutex<Option<Arc<Mutex<Got>>>>);

const SLOT: u16 = 0x2f;

impl Reader {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Open the best device by `rank` (None: not it, the highest wins) and collect from now on; an earlier reader is
    /// replaced. The answer describes the device and where its slots are.
    pub fn start(&self, what: &str, rank: impl Fn(&Info) -> Option<u32>) -> Result<Value, String> {
        *self.0.lock().unwrap() = None;
        let mut best: Option<(u32, Info, File, String)> = None;
        let mut seen = vec![];
        for e in std::fs::read_dir("/dev/input").map_err(|e| format!("/dev/input: {e}"))?.flatten() {
            let path = e.path();
            let Ok(f) = File::open(&path) else { continue };
            let i = info(&f);
            if i.name.is_empty() {
                continue;
            }
            seen.push(i.name.clone());
            if let Some(r) = rank(&i).filter(|r| best.as_ref().is_none_or(|b| *r > b.0)) {
                best = Some((r, i, f, path.to_string_lossy().into_owned()));
            }
        }
        let (_, i, mut f, path) = best.ok_or(format!("no {what} among the guest's input devices: {seen:?}"))?;
        let mut slots = vec![];
        if let Some((_, _, max)) = i.abs.get(&SLOT) {
            let n = (*max as usize + 1).min(32);
            let axis = |code: u32| {
                let mut b = vec![0u8; 4 + 4 * n];
                b[..4].copy_from_slice(&code.to_ne_bytes());
                get(&f, 0x0a, &mut b); // EVIOCGMTSLOTS
                b[4..].chunks_exact(4).map(|c| i32::from_ne_bytes(c.try_into().unwrap())).collect::<Vec<_>>()
            };
            slots = axis(0x35).into_iter().zip(axis(0x36)).collect();
        }
        let got = Arc::new(Mutex::new(Got::default()));
        let weak = Arc::downgrade(&got);
        *self.0.lock().unwrap() = Some(got);
        std::thread::spawn(move || {
            let mut b = [0u8; 24 * 64];
            loop {
                let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                unsafe { libc::poll(&mut p, 1, 500) };
                let Some(g) = weak.upgrade() else { return };
                if p.revents == 0 {
                    continue;
                }
                let Ok(n) = f.read(&mut b) else { return };
                let mut g = g.lock().unwrap();
                g.at = Some(Instant::now());
                g.events.extend(b[..n].chunks_exact(24).map(|e| {
                    (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]]))
                }));
            }
        });
        let abs: serde_json::Map<String, Value> = i.abs.iter().map(|(c, a)| (c.to_string(), json!([a.1, a.2]))).collect();
        Ok(json!({"name": i.name, "node": path, "keys": i.keys, "abs": abs, "slot": i.abs.get(&SLOT).map_or(0, |s| s.0), "slots": slots}))
    }

    /// What came since the last call, once nothing new has come for `quiet_ms`.
    pub fn take(&self, args: &Value) -> Result<Value, String> {
        let quiet = Duration::from_millis(args["quiet_ms"].as_u64().unwrap_or(150));
        let got = self.0.lock().unwrap().clone().ok_or("start first")?;
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            let last = got.lock().unwrap().at.filter(|a| *a > t).unwrap_or(t);
            if last.elapsed() >= quiet {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let events = std::mem::take(&mut got.lock().unwrap().events);
        if events.contains(&(0, 3, 0)) {
            return Err("the guest's kernel dropped events (SYN_DROPPED)".into());
        }
        Ok(json!({"events": events}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_bits() {
        let mut b = [0u8; 96];
        b[14] = 0b1100; // 114, 115
        b[41] = 1 << 2; // 330
        assert_eq!(bits(&b), [114, 115, 330]);
    }
}
