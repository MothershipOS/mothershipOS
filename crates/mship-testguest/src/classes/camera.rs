//! mship.camera, the guest side of its tests (docs/contracts/mship.camera-1.md): the cameras as any V4L2 program has
//! them (MMAP buffers), and what each frame looks like. The frames stay here; the host gets their figures.
//!
//! - `camera.list`: the capture devices: node, name, formats, sizes and rates, the format it starts in, controls
//! - `camera.start {node, width, height, fps, fourcc, frames, stride, scanlines}`: streams on its own thread, `{id, format}` with the
//!   format the camera took; without a size: the one it is in
//! - `camera.frames {id, from}`: the frames since number `from`, and whether it still streams
//! - `camera.control {node, name}`: a control's value now
//! - `camera.stop {id}`: stops; `{frames, error}`
//!
//! A frame: `seq`, `ts` (ms, the buffer's own), `bytes`, `min`/`max`/`mean` luma, `u`/`v` means, `hash` over all of
//! it, `skew` (the shift between neighbouring lines that fits best: 0 unless the stride is wrong, 999 when none does; null in a picture
//! without texture), `r`/`g`/`b` means.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// <linux/videodev2.h> (64-bit)
mod v4l2 {
    pub const QUERYCAP: u32 = 0x8068_5600;
    pub const ENUM_FMT: u32 = 0xc040_5602;
    pub const G_FMT: u32 = 0xc0d0_5604;
    pub const S_FMT: u32 = 0xc0d0_5605;
    pub const REQBUFS: u32 = 0xc014_5608;
    pub const QUERYBUF: u32 = 0xc058_5609;
    pub const QBUF: u32 = 0xc058_560f;
    pub const DQBUF: u32 = 0xc058_5611;
    pub const STREAMON: u32 = 0x4004_5612;
    pub const STREAMOFF: u32 = 0x4004_5613;
    pub const G_PARM: u32 = 0xc0cc_5615;
    pub const S_PARM: u32 = 0xc0cc_5616;
    pub const ENUM_FRAMESIZES: u32 = 0xc02c_564a;
    pub const ENUM_FRAMEINTERVALS: u32 = 0xc034_564b;
    pub const G_CTRL: u32 = 0xc008_561b;
    pub const S_CTRL: u32 = 0xc008_561c;
    pub const QUERYCTRL: u32 = 0xc044_5624;
    pub const CAPTURE: u32 = 1;
    pub const MMAP: u32 = 1;
    pub const CAP_VIDEO_CAPTURE: u32 = 1;
    pub const CAP_M2M: u32 = 0x8000 | 0x4000;
    pub const BUF_FLAG_ERROR: u32 = 0x40;
    pub const CTRL_INACTIVE: u32 = 0x10;
    pub const CTRL_DISABLED: u32 = 0x1;
    pub const CID_SCANLINES: u32 = 0x0098_f906;
    pub const CONTROLS: &[(&str, u32)] = &[("orientation", 0x009a_0922), ("rotation", 0x009a_0923), ("focus_auto", 0x009a_090c),
        ("focus_absolute", 0x009a_090a), ("auto_focus_start", 0x009a_091c), ("auto_focus_status", 0x009a_091e), ("flash_led_mode", 0x009c_0901)];
}

const BUFFERS: u32 = 4;

fn ioctl(f: &File, req: u32, arg: &mut [u8]) -> std::io::Result<()> {
    let r = unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg.as_mut_ptr()) };
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

fn at(b: &[u8], o: usize) -> u32 {
    u32::from_ne_bytes(b[o..o + 4].try_into().unwrap())
}

fn put(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_ne_bytes());
}

fn cstr(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).into_owned()
}

fn fourcc(v: u32) -> String {
    String::from_utf8_lossy(&v.to_le_bytes()).into_owned()
}

fn code(s: &str) -> u32 {
    let mut b = [b' '; 4];
    b.iter_mut().zip(s.bytes()).for_each(|(a, c)| *a = c);
    u32::from_le_bytes(b)
}

fn open(node: &str) -> Result<File, String> {
    std::os::unix::fs::OpenOptionsExt::custom_flags(std::fs::OpenOptions::new().read(true).write(true), libc::O_NONBLOCK)
        .open(node).map_err(|e| format!("{node}: {e}"))
}

/// A picture's layout in a buffer.
#[derive(Debug, Clone, PartialEq)]
struct Format {
    width: usize,
    height: usize,
    fourcc: String,
    stride: usize,
    size: usize,
    /// where NV12's chroma starts
    chroma: usize,
}

impl Format {
    fn parse(f: &[u8], scanlines: usize) -> Self {
        let (width, height, stride) = (at(f, 8) as usize, at(f, 12) as usize, at(f, 24) as usize);
        Format { width, height, fourcc: fourcc(at(f, 16)), stride, size: at(f, 28) as usize, chroma: stride * height.next_multiple_of(scanlines.max(1)) }
    }

    fn json(&self) -> Value {
        json!({"width": self.width, "height": self.height, "fourcc": self.fourcc, "stride": self.stride, "size": self.size})
    }

    /// One luma sample: Y, or (XR24) G.
    fn luma(&self, b: &[u8], x: usize, y: usize) -> u8 {
        if self.fourcc == "NV12" { b[y * self.stride + x] } else { b[y * self.stride + x * 4 + 1] }
    }

    /// The lines the figures are taken from, for NV12 also their chroma.
    fn lines(&self) -> Vec<usize> {
        let mut l: Vec<usize> = (0..self.height).step_by((self.height / 90).max(1))
            .chain((1..self.height).step_by((self.height / 60).max(1)).flat_map(|y| [y - 1, y])).collect();
        l.sort();
        l.dedup();
        l
    }

    /// Those lines of a frame, at their places in `to`. A camera's buffer isn't cached: looking at it where it is, byte
    /// by byte, takes longer than a frame lasts, and the camera seems slow.
    fn copy(&self, from: &[u8], to: &mut Vec<u8>) {
        to.resize(from.len(), 0);
        let mut line = |at: usize| to[at..at + self.stride].copy_from_slice(&from[at..at + self.stride]);
        for y in self.lines() {
            line(y * self.stride);
            if self.fourcc == "NV12" {
                line(self.chroma + y / 2 * self.stride);
            }
        }
    }

    fn fits(&self, len: usize) -> bool {
        let bpp = if self.fourcc == "NV12" { 1 } else { 4 };
        let need = if self.fourcc == "NV12" { self.chroma + self.stride * self.height.div_ceil(2) } else { self.stride * self.height };
        self.width > 0 && self.height > 1 && self.stride >= self.width * bpp && need <= len
    }
}

fn hash(b: &[u8]) -> u64 {
    b.chunks_exact(8).fold(0xcbf2_9ce4_8422_2325u64, |h, c| (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(29))
}

/// How far each line is shifted against the one before, where that fits best (up to 128 pixels either way; 999: no
/// shift fits although the picture is smooth along its lines, so they don't belong together). None without texture.
fn skew(f: &Format, b: &[u8]) -> Option<i32> {
    let r = (f.width / 8).min(128);
    if r < 16 {
        return None;
    }
    let (mut cost, mut along, mut n) = (vec![0u64; 2 * r + 1], 0u64, 0u64);
    let step = (f.width / 200).max(1);
    for (i, y) in (1..f.height).step_by((f.height / 60).max(1)).enumerate() {
        // other columns on each line: an edge between two fixed ones would never be seen
        for x in (r + i % step..f.width - r).step_by(step) {
            let a = f.luma(b, x, y - 1);
            along += u64::from(a.abs_diff(f.luma(b, x + 1, y - 1)));
            for (k, c) in cost.iter_mut().enumerate() {
                *c += u64::from(a.abs_diff(f.luma(b, x + k - r, y)));
            }
            n += 1;
        }
    }
    let best = (0..cost.len()).min_by_key(|k| (cost[*k], k.abs_diff(r)))?;
    let per = |c: u64| c as f64 / n.max(1) as f64;
    if per(cost[best]) > 4.0 * per(along) + 6.0 {
        return Some(999);
    }
    // the shifts must differ clearly: noise or an even wall fits everywhere the same
    let mean = per(cost.iter().sum::<u64>()) / cost.len() as f64;
    (mean > 1.3 * per(cost[best]) && mean > 2.0).then_some(best as i32 - r as i32)
}

fn figures(f: &Format, b: &[u8]) -> Value {
    if !f.fits(b.len()) {
        return json!({"bad": format!("{} bytes don't hold {:?}", b.len(), f)});
    }
    let (sx, sy) = ((f.width / 160).max(1), (f.height / 90).max(1));
    let nv12 = f.fourcc == "NV12";
    let (mut lo, mut hi, mut n) = (255u8, 0u8, 0u64);
    let mut sum = [0u64; 3];
    for y in (0..f.height).step_by(sy) {
        for x in (0..f.width).step_by(sx) {
            let l = f.luma(b, x, y);
            (lo, hi) = (lo.min(l), hi.max(l));
            let p = if nv12 {
                let c = f.chroma + y / 2 * f.stride + x / 2 * 2;
                [l, b[c], b[c + 1]]
            } else {
                let p = y * f.stride + x * 4;
                [b[p + 2], b[p + 1], b[p]]
            };
            p.iter().zip(&mut sum).for_each(|(v, s)| *s += u64::from(*v));
            n += 1;
        }
    }
    let m = sum.map(|s| s as f64 / n as f64);
    let mut v = json!({"min": lo, "max": hi, "mean": m[usize::from(!nv12)], "skew": skew(f, b)});
    if nv12 {
        // BT.601, limited range
        let (y, u, w) = (1.164 * (m[0] - 16.0), m[1] - 128.0, m[2] - 128.0);
        v["u"] = json!(m[1]);
        v["v"] = json!(m[2]);
        v["rgb"] = json!([y + 1.596 * w, y - 0.392 * u - 0.813 * w, y + 2.017 * u]);
    } else {
        v["rgb"] = json!(m);
    }
    v
}

fn list() -> Value {
    let mut nodes: Vec<(u32, String)> = std::fs::read_dir("/dev").into_iter().flatten().flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix("video")?.parse().ok()?, e.path().to_string_lossy().into_owned()))).collect();
    nodes.sort();
    Value::Array(nodes.into_iter().filter_map(|(_, node)| describe(&node)).collect())
}

/// A capture device (decoders and encoders are not listed).
fn describe(node: &str) -> Option<Value> {
    let f = open(node).ok()?;
    let mut cap = [0u8; 104];
    ioctl(&f, v4l2::QUERYCAP, &mut cap).ok()?;
    let caps = at(&cap, 88);
    if caps & v4l2::CAP_VIDEO_CAPTURE == 0 || caps & v4l2::CAP_M2M != 0 {
        return None;
    }
    let mut formats = vec![];
    let mut sizes = vec![];
    for i in 0..16 {
        let mut d = [0u8; 64];
        put(&mut d, 0, i);
        put(&mut d, 4, v4l2::CAPTURE);
        if ioctl(&f, v4l2::ENUM_FMT, &mut d).is_err() {
            break;
        }
        let pix = at(&d, 44);
        formats.push(fourcc(pix));
        if i > 0 {
            continue;
        }
        for i in 0..64 {
            let mut s = [0u8; 44];
            put(&mut s, 0, i);
            put(&mut s, 4, pix);
            if ioctl(&f, v4l2::ENUM_FRAMESIZES, &mut s).is_err() {
                break;
            }
            let (kind, w, h) = (at(&s, 8), at(&s, 12), at(&s, 16));
            let mut fps = vec![];
            for i in 0..32 {
                let mut r = [0u8; 52];
                for (o, v) in [(0, i), (4, pix), (8, w), (12, h)] {
                    put(&mut r, o, v);
                }
                if ioctl(&f, v4l2::ENUM_FRAMEINTERVALS, &mut r).is_err() || at(&r, 16) != 1 {
                    break;
                }
                fps.push(f64::from(at(&r, 24)) / f64::from(at(&r, 20).max(1)));
            }
            sizes.push(json!({"width": w, "height": h, "fps": fps, "discrete": kind == 1}));
        }
    }
    let mut fmt = [0u8; 208];
    put(&mut fmt, 0, v4l2::CAPTURE);
    let now = ioctl(&f, v4l2::G_FMT, &mut fmt).ok().map(|()| Format::parse(&fmt, 1).json());
    let mut controls = serde_json::Map::new();
    for (name, id) in v4l2::CONTROLS {
        let mut q = [0u8; 68];
        put(&mut q, 0, *id);
        if ioctl(&f, v4l2::QUERYCTRL, &mut q).is_err() || at(&q, 56) & v4l2::CTRL_DISABLED != 0 {
            continue;
        }
        let mut c = [0u8; 8];
        put(&mut c, 0, *id);
        let value = ioctl(&f, v4l2::G_CTRL, &mut c).ok().map(|()| at(&c, 4) as i32);
        controls.insert((*name).into(), json!({"value": value, "active": at(&q, 56) & v4l2::CTRL_INACTIVE == 0}));
    }
    Some(json!({"node": node, "name": cstr(&cap[16..48]), "formats": formats, "sizes": sizes, "now": now, "fps": rate(&f), "controls": controls}))
}

fn rate(f: &File) -> Option<f64> {
    let mut p = [0u8; 204];
    put(&mut p, 0, v4l2::CAPTURE);
    ioctl(f, v4l2::G_PARM, &mut p).ok()?;
    Some(f64::from(at(&p, 16)) / f64::from(at(&p, 12).max(1)))
}

struct Mapped(*mut u8, usize);
unsafe impl Send for Mapped {}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.0.cast(), self.1) };
    }
}

/// An open camera in its format, its buffers queued.
struct Camera {
    f: File,
    format: Format,
    bufs: Vec<Mapped>,
    /// the lines of the last frame that are looked at (Format::copy)
    seen: Vec<u8>,
}

impl Camera {
    fn open(a: &Value) -> Result<Self, String> {
        let node = a["node"].as_str().ok_or("which camera?")?;
        let f = open(node)?;
        let step = |what: &str, r: std::io::Result<()>| r.map_err(|e| format!("{node}: {what}: {e}"));
        let scanlines = a["scanlines"].as_u64().unwrap_or(1);
        let mut c = [0u8; 8];
        put(&mut c, 0, v4l2::CID_SCANLINES);
        put(&mut c, 4, scanlines as u32);
        step("the nv12 scanlines control", ioctl(&f, v4l2::S_CTRL, &mut c))?;
        let mut fmt = [0u8; 208];
        put(&mut fmt, 0, v4l2::CAPTURE);
        step("G_FMT", ioctl(&f, v4l2::G_FMT, &mut fmt))?;
        for (key, o) in [("width", 8), ("height", 12)] {
            if let Some(v) = a[key].as_u64() {
                put(&mut fmt, o, v as u32);
            }
        }
        put(&mut fmt, 16, code(a["fourcc"].as_str().unwrap_or("NV12")));
        put(&mut fmt, 24, a["stride"].as_u64().unwrap_or(0) as u32);
        put(&mut fmt, 28, 0);
        step("S_FMT", ioctl(&f, v4l2::S_FMT, &mut fmt))?;
        let format = Format::parse(&fmt, scanlines as usize);
        if let Some(fps) = a["fps"].as_f64() {
            let mut p = [0u8; 204];
            put(&mut p, 0, v4l2::CAPTURE);
            put(&mut p, 12, 1000);
            put(&mut p, 16, (fps * 1000.0).round() as u32);
            step("S_PARM", ioctl(&f, v4l2::S_PARM, &mut p))?;
        }
        let mut r = [0u8; 20];
        for (o, v) in [(0, BUFFERS), (4, v4l2::CAPTURE), (8, v4l2::MMAP)] {
            put(&mut r, o, v);
        }
        step("REQBUFS", ioctl(&f, v4l2::REQBUFS, &mut r))?;
        let mut me = Camera { f, format, bufs: vec![], seen: vec![] };
        for i in 0..at(&r, 0) {
            let mut b = Self::buffer(i);
            step("QUERYBUF", ioctl(&me.f, v4l2::QUERYBUF, &mut b))?;
            let len = at(&b, 72) as usize;
            let p = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, me.f.as_raw_fd(), at(&b, 64) as libc::off_t)
            };
            if p == libc::MAP_FAILED {
                return Err(format!("{node}: mmap: {}", std::io::Error::last_os_error()));
            }
            me.bufs.push(Mapped(p.cast(), len));
            step("QBUF", ioctl(&me.f, v4l2::QBUF, &mut Self::buffer(i)))?;
        }
        step("STREAMON", ioctl(&me.f, v4l2::STREAMON, &mut v4l2::CAPTURE.to_ne_bytes()))?;
        Ok(me)
    }

    fn buffer(i: u32) -> [u8; 88] {
        let mut b = [0u8; 88];
        for (o, v) in [(0, i), (4, v4l2::CAPTURE), (60, v4l2::MMAP)] {
            put(&mut b, o, v);
        }
        b
    }

    /// The next frame's figures, None if none came within 50 ms.
    fn frame(&mut self) -> Result<Option<Value>, String> {
        let mut p = libc::pollfd { fd: self.f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, 50) } <= 0 {
            return Ok(None);
        }
        let mut b = Self::buffer(0);
        match ioctl(&self.f, v4l2::DQBUF, &mut b) {
            Err(e) if e.raw_os_error() == Some(libc::EAGAIN) => return Ok(None),
            r => r.map_err(|e| format!("DQBUF: {e}"))?,
        }
        let (i, used) = (at(&b, 0), at(&b, 8) as usize);
        let m = self.bufs.get(i as usize).ok_or("a buffer that isn't ours")?;
        let data = unsafe { std::slice::from_raw_parts(m.0, m.1) };
        let mut v = if at(&b, 12) & v4l2::BUF_FLAG_ERROR != 0 { json!({"bad": "marked as an error"}) } else if self.format.fits(data.len()) {
            self.format.copy(data, &mut self.seen);
            figures(&self.format, &self.seen)
        } else {
            figures(&self.format, data)
        };
        let sec = i64::from_ne_bytes(b[24..32].try_into().unwrap());
        let usec = i64::from_ne_bytes(b[32..40].try_into().unwrap());
        v["seq"] = json!(at(&b, 56));
        v["ts"] = json!(sec as f64 * 1000.0 + usec as f64 / 1000.0);
        v["bytes"] = json!(used);
        v["hash"] = json!(format!("{:016x}", hash(&self.seen)));
        ioctl(&self.f, v4l2::QBUF, &mut Self::buffer(i)).map_err(|e| format!("QBUF: {e}"))?;
        Ok(Some(v))
    }
}

struct Job {
    id: u64,
    stop: Arc<AtomicBool>,
    frames: Arc<Mutex<Vec<Value>>>,
    thread: std::thread::JoinHandle<Option<String>>,
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(vec![]);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn start(a: Value) -> Result<Value, String> {
    let (stop, frames) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(vec![])));
    let (s, out) = (stop.clone(), frames.clone());
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let begin = Instant::now();
        let mut cam = match Camera::open(&a) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Err(e.clone()));
                return Some(e);
            }
        };
        let _ = tx.send(Ok(json!({"format": cam.format.json(), "fps": rate(&cam.f)})));
        let most = a["frames"].as_u64().unwrap_or(1000) as usize;
        let mut error = None;
        while !s.load(Ordering::Relaxed) && out.lock().unwrap().len() < most {
            match cam.frame() {
                Ok(Some(mut v)) => {
                    v["after_ms"] = json!(begin.elapsed().as_millis() as u64);
                    out.lock().unwrap().push(v);
                }
                Ok(None) => {}
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }
        let _ = ioctl(&cam.f, v4l2::STREAMOFF, &mut v4l2::CAPTURE.to_ne_bytes());
        error
    });
    let mut v = rx.recv_timeout(Duration::from_secs(8)).map_err(|_| "opening the camera hangs")??;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    v["id"] = json!(id);
    JOBS.lock().unwrap().push(Job { id, stop, frames, thread });
    Ok(v)
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let id = args["id"].as_u64();
    match command {
        "list" => Ok(list()),
        "start" => start(args.clone()),
        "frames" => {
            let jobs = JOBS.lock().unwrap();
            let j = jobs.iter().find(|j| Some(j.id) == id).ok_or("camera.frames: no such stream")?;
            let all = j.frames.lock().unwrap();
            let from = (args["from"].as_u64().unwrap_or(0) as usize).min(all.len());
            Ok(json!({"frames": all[from..], "streams": !j.thread.is_finished()}))
        }
        "control" => {
            let name = args["name"].as_str().unwrap_or_default();
            let id = v4l2::CONTROLS.iter().find(|c| c.0 == name).ok_or_else(|| format!("{name}: no such control"))?.1;
            let mut c = [0u8; 8];
            put(&mut c, 0, id);
            ioctl(&open(args["node"].as_str().unwrap_or_default())?, v4l2::G_CTRL, &mut c).map_err(|e| format!("{name}: {e}"))?;
            Ok(json!({"value": at(&c, 4) as i32}))
        }
        "stop" => {
            let j = {
                let mut jobs = JOBS.lock().unwrap();
                let n = jobs.iter().position(|j| Some(j.id) == id).ok_or("camera.stop: no such stream")?;
                jobs.swap_remove(n)
            };
            j.stop.store(true, Ordering::Relaxed);
            let end = Instant::now() + Duration::from_secs(5);
            while !j.thread.is_finished() {
                if Instant::now() > end {
                    return Err("the stream doesn't stop (STREAMOFF hangs)".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let error = j.thread.join().map_err(|_| "the stream's thread failed")?;
            Ok(json!({"frames": *j.frames.lock().unwrap(), "error": error}))
        }
        _ => Err(format!("camera.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture with texture (diagonal bars and a disc), laid out with `stride`.
    fn picture(w: usize, h: usize, fourcc: &str, stride: usize, scanlines: usize) -> (Format, Vec<u8>) {
        let f = Format { width: w, height: h, fourcc: fourcc.into(), stride, size: 0, chroma: stride * h.next_multiple_of(scanlines) };
        let nv12 = fourcc == "NV12";
        let mut b = vec![0u8; if nv12 { f.chroma + stride * h.next_multiple_of(scanlines) / 2 } else { stride * h }];
        let mut noise = 0x2545_f491_4f6c_dd1du64;
        for y in 0..h {
            for x in 0..w {
                noise ^= noise << 13;
                noise ^= noise >> 7;
                noise ^= noise << 17;
                let on = (x * 7 / w + y * 3 / h) % 2 == 0;
                let l = if on { 180 } else { 60 } + (noise >> 32) as u8 % 7;
                if nv12 {
                    b[y * stride + x] = l;
                    let c = f.chroma + y / 2 * stride + x / 2 * 2;
                    (b[c], b[c + 1]) = (100, 150);
                } else {
                    b[y * stride + x * 4..][..4].copy_from_slice(&[l / 2, l, l / 3, 0]);
                }
            }
        }
        (f, b)
    }

    #[test]
    fn a_wrong_stride_shows() {
        for cc in ["NV12", "XR24"] {
            let bpp = if cc == "NV12" { 1 } else { 4 };
            // 1080 wide: not 64-aligned
            let (f, b) = picture(1080, 720, cc, 1088 * bpp, 1);
            assert_eq!(figures(&f, &b)["skew"], 0, "{cc}");
            // read as if the lines had no padding
            let wrong = Format { stride: 1080 * bpp, chroma: 1080 * 720, ..f };
            assert_eq!(figures(&wrong, &b)["skew"], 8, "{cc}");
            // a padding of 72 (1152 bytes a line)
            let (f, b) = picture(1080, 720, cc, 1152 * bpp, 1);
            let wrong = Format { stride: 1080 * bpp, chroma: 1080 * 720, ..f };
            assert_eq!(figures(&wrong, &b)["skew"], 72, "{cc}");
        }
        // an even wall says nothing
        let (f, mut b) = picture(1280, 720, "NV12", 1280, 1);
        b.fill(90);
        assert_eq!(figures(&f, &b)["skew"], Value::Null);
    }

    /// A dark room: the lean of a dim picture under noise shows, noise alone doesn't lean.
    #[test]
    fn a_dim_picture_leans_only_when_it_is_leaned() {
        let (w, h) = (1600, 1200);
        for (light, leans) in [(14, true), (0, false)] {
            for lean in [0usize, 4, 8, 37] {
                let f = Format { width: w, height: h, fourcc: "NV12".into(), stride: w, size: 0, chroma: w * h };
                let mut b = vec![128u8; w * h * 3 / 2];
                let mut noise = 0x2545_f491_4f6c_dd1du64;
                for y in 0..h {
                    for x in 0..w {
                        noise ^= noise << 13;
                        noise ^= noise >> 7;
                        noise ^= noise << 17;
                        let at = (x + y * lean) % w;
                        b[y * w + x] = 17 + if (at * 9 / w + y * 3 / h) % 2 == 0 { light } else { 0 } + ((noise >> 32) % 4) as u8;
                    }
                }
                let want = if leans { json!(-(lean as i32)) } else { Value::Null };
                assert_eq!(figures(&f, &b)["skew"], want, "light {light}, leaned by {lean}");
            }
        }
    }

    #[test]
    fn the_copied_lines_are_enough() {
        for (w, h, cc, stride, scanlines) in [(640, 480, "NV12", 704, 32), (1280, 720, "XR24", 5120, 1), (3968, 2980, "NV12", 3968, 1), (320, 50, "NV12", 320, 1)] {
            let (f, b) = picture(w, h, cc, stride, scanlines);
            let mut c = vec![];
            f.copy(&b, &mut c);
            assert_eq!(figures(&f, &c), figures(&f, &b), "{w}x{h} {cc}");
            assert!(f.lines().len() <= 400 && *f.lines().last().unwrap() < h);
        }
    }

    #[test]
    fn figures_of_a_frame() {
        let (f, b) = picture(640, 480, "NV12", 704, 32);
        let v = figures(&f, &b);
        assert_eq!((v["u"].as_f64(), v["v"].as_f64()), (Some(100.0), Some(150.0)));
        // chroma looked for right after the lines, not after the padded ones: another colour
        let (f, b) = picture(640, 472, "NV12", 704, 32);
        let wrong = Format { chroma: 704 * 472, ..f.clone() };
        assert_ne!(figures(&wrong, &b)["u"], figures(&f, &b)["u"]);
        let (f, b) = picture(640, 480, "XR24", 2560, 1);
        let v = figures(&f, &b);
        assert!(v["rgb"][1].as_f64() > v["rgb"][2].as_f64() && v["rgb"][2].as_f64() > v["rgb"][0].as_f64(), "{v}");
        assert!(figures(&f, &b[..1000])["bad"].is_string());
    }
}
