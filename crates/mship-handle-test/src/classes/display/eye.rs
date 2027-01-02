//! What the panel really shows, read from the kernel beside whoever drives it: a CRTC's plane, its framebuffer's pixels
//! and who made it. Works while the display is leased (GETFB2 needs CAP_SYS_ADMIN, not DRM master); nothing in the
//! product takes part.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::drm::{self, Card, Map};
use super::pattern;

/// The presenter's name in the kernel's list of framebuffers (`allocated by = `, 15 characters).
pub const PRESENTER: &str = "mship-presenter";
/// mship-screen's, which puts black (or its note) on a display between two who draw on it: not the home screen's picture.
pub const OWNER: &str = "mship-screen";

/// One picture being scanned out.
#[derive(Debug, Clone, PartialEq)]
pub struct Scan {
    pub fb: u32,
    pub w: u32,
    pub h: u32,
    pub format: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    /// the part of the picture shown, and where on the panel (x, y, w, h)
    pub src: [u32; 4],
    pub dst: [u32; 4],
    /// who made the framebuffer (a process name)
    pub by: String,
    pub mode: (u32, u32),
}

pub trait Eye: Send {
    /// The output's largest plane now; None: nothing is scanned out (the CRTC is off).
    fn scan(&mut self) -> Result<Option<Scan>, String>;
    /// The output's own mode: (width, height, Hz), also while it is off.
    fn native_mode(&mut self) -> Result<(u32, u32, f64), String>;
    /// The memory of that picture, from its first row on.
    fn pixels(&mut self, s: &Scan) -> Result<Vec<u8>, String>;
    /// The CRTC's checksum of a frame that went to the panel. Err: this kernel or display engine has none.
    fn crc(&mut self) -> Result<Vec<u32>, String>;
    /// The backlight: (level, of), 0 while it is off. None: this panel has none.
    fn backlight(&mut self) -> Option<(u32, u32)>;
    /// `systemctl restart mothershipd`, until it runs again.
    fn restart_mothershipd(&mut self) -> Result<(), String>;
    fn sleep(&mut self, t: Duration) {
        std::thread::sleep(t);
    }
}

pub struct Panel {
    card: Card,
    minor: String,
    output: String,
    /// its CRTC as last found
    crtc: Option<(u32, usize)>,
}

fn read(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

impl Panel {
    pub fn open(output: &str) -> Result<Panel, String> {
        let card = std::fs::read_dir("/sys/class/drm").map_err(|e| format!("/sys/class/drm: {e}"))?.flatten()
            .find_map(|e| e.file_name().to_str()?.strip_suffix(&format!("-{output}")).filter(|c| c.starts_with("card")).map(String::from))
            .ok_or_else(|| format!("no output {output} on this phone"))?;
        let path = format!("/dev/dri/{card}");
        let c = Card::open(&path).map_err(|e| format!("{path}: {e}"))?;
        c.drop_master();
        Ok(Panel { card: c, minor: card[4..].into(), output: output.into(), crtc: None })
    }

    fn debugfs(&self) -> PathBuf {
        format!("/sys/kernel/debug/dri/{}", self.minor).into()
    }

    /// The output's CRTC and its index; None while it is off.
    fn find_crtc(&self) -> std::io::Result<Option<(u32, usize)>> {
        let (crtcs, conns) = self.card.resources()?;
        for c in conns {
            let (c, _) = self.card.connector(c, false)?;
            if drm::connector_name(c.kind, c.index) != self.output || c.encoder == 0 {
                continue;
            }
            let id = self.card.encoder_crtc(c.encoder)?;
            return Ok(crtcs.iter().position(|x| *x == id && id != 0).map(|i| (id, i)));
        }
        Ok(None)
    }

    fn look(&mut self) -> std::io::Result<Option<Scan>> {
        self.crtc = self.find_crtc()?;
        let Some((crtc, _)) = self.crtc else { return Ok(None) };
        let props = self.card.props(crtc, drm::OBJ_CRTC)?;
        let mode = self.card.crtc(crtc)?;
        if mode.mode_valid == 0 || props.iter().any(|p| p.0 == "ACTIVE" && p.1 == 0) {
            return Ok(None);
        }
        let mut best: Option<(u32, [u32; 4], [u32; 4])> = None;
        for p in self.card.planes()? {
            if p.crtc != crtc || p.fb == 0 {
                continue;
            }
            let props = self.card.props(p.id, drm::OBJ_PLANE)?;
            let get = |k: &str| props.iter().find(|x| x.0 == k).map_or(0, |x| x.1);
            let src = ["SRC_X", "SRC_Y", "SRC_W", "SRC_H"].map(|k| (get(k) >> 16) as u32);
            let dst = ["CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"].map(|k| get(k) as u32);
            if best.as_ref().is_none_or(|b| (dst[2] as u64 * dst[3] as u64) > b.2[2] as u64 * b.2[3] as u64) {
                best = Some((p.fb, src, dst));
            }
        }
        let Some((fb, src, dst)) = best else { return Ok(None) };
        let f = self.card.fb(fb)?;
        self.close(&f);
        Ok(Some(Scan {
            fb,
            w: f.w,
            h: f.h,
            format: f.format,
            modifier: if f.flags & 2 != 0 { f.modifiers[0] } else { 0 },
            stride: f.pitches[0],
            offset: f.offsets[0],
            src,
            dst,
            by: maker(&read(self.debugfs().join("state")).unwrap_or_default(), fb).unwrap_or_else(|| "unknown (no debugfs)".into()),
            mode: (mode.mode.hdisplay as u32, mode.mode.vdisplay as u32),
        }))
    }

    fn close(&self, f: &drm::Fb2) {
        let mut h: Vec<u32> = f.handles.into_iter().filter(|h| *h != 0).collect();
        h.sort();
        h.dedup();
        h.into_iter().for_each(|h| self.card.close(h));
    }
}

/// The process that made a framebuffer, from debugfs dri/N/state.
fn maker(state: &str, fb: u32) -> Option<String> {
    let mut l = state.lines().map(str::trim).skip_while(|l| *l != format!("fb={fb}"));
    l.next()?;
    l.take_while(|l| !l.starts_with("fb=")).find_map(|l| l.strip_prefix("allocated by = ").map(String::from))
}

impl Eye for Panel {
    fn scan(&mut self) -> Result<Option<Scan>, String> {
        let mut last = String::new();
        // a framebuffer can go between two of the questions
        for _ in 0..5 {
            match self.look() {
                Ok(s) => return Ok(s),
                Err(e) => last = e.to_string(),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(format!("reading {}'s plane: {last}", self.output))
    }

    fn native_mode(&mut self) -> Result<(u32, u32, f64), String> {
        for c in self.card.resources().map_err(|e| e.to_string())?.1 {
            let (c, modes) = self.card.connector(c, false).map_err(|e| e.to_string())?;
            if drm::connector_name(c.kind, c.index) == self.output {
                let m = modes.iter().find(|m| m.kind & 8 != 0).or(modes.first()).ok_or_else(|| format!("{} has no mode", self.output))?;
                return Ok((m.hdisplay as u32, m.vdisplay as u32, m.hz()));
            }
        }
        Err(format!("no output {}", self.output))
    }

    fn pixels(&mut self, s: &Scan) -> Result<Vec<u8>, String> {
        if s.modifier != 0 {
            return Err(format!("the framebuffer is compressed or tiled (modifier {:#x}): not readable by the CPU", s.modifier));
        }
        let e = |what: &'static str| move |e: std::io::Error| format!("the framebuffer's {what}: {e}");
        let f = self.card.fb(s.fb).map_err(e("handles"))?;
        if f.handles[0] == 0 {
            return Err("the kernel gives no handle of the framebuffer: run as root".into());
        }
        let fd = self.card.export(f.handles[0]);
        self.close(&f);
        let fd = fd.map_err(e("dma-buf"))?;
        let len = s.offset as usize + s.stride as usize * s.h as usize;
        // DMA_BUF_IOCTL_SYNC: start (0) / end (4) of a read (1)
        let sync = |flags: u64| unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(&fd), 0x4008_6200u32 as _, &flags) };
        let m = Map::new(&fd, 0, len, false).map_err(e("mapping"))?;
        sync(1);
        let v = m.bytes()[s.offset as usize..].to_vec();
        sync(5);
        Ok(v)
    }

    fn crc(&mut self) -> Result<Vec<u32>, String> {
        let Some((_, i)) = self.crtc.or(self.find_crtc().ok().flatten()) else { return Err("the display is off".into()) };
        let dir = self.debugfs().join(format!("crtc-{i}/crc"));
        std::fs::write(dir.join("control"), "auto").map_err(|e| format!("{}/control: {e}", dir.display()))?;
        // opening it switches the checksums on
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::File::options().read(true).custom_flags(libc::O_NONBLOCK).open(dir.join("data")).map_err(|e| format!("{}/data: {e}", dir.display()))?;
        let (mut text, end) = (String::new(), std::time::Instant::now() + Duration::from_secs(2));
        // the first frames may be older than the picture that was asked for
        while text.matches('\n').count() < 4 {
            let left = end.saturating_duration_since(std::time::Instant::now()).as_millis() as i32;
            if left == 0 {
                return Err("no checksum came in 2 s".into());
            }
            drm::readable(&f, left).map_err(|e| e.to_string())?;
            let mut b = [0u8; 256];
            match std::io::Read::read(&mut f, &mut b) {
                Ok(n) => text.push_str(&String::from_utf8_lossy(&b[..n])),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(2)),
                Err(e) => return Err(e.to_string()),
            }
        }
        // "frame crc crc ...": without the frame's number
        Ok(text.lines().nth(3).unwrap_or("").split_whitespace().skip(1).filter_map(|w| u32::from_str_radix(w.trim_start_matches("0x"), 16).ok()).collect())
    }

    fn backlight(&mut self) -> Option<(u32, u32)> {
        let p = mship_core::device::backlight()?;
        let n = |f: &str| read(p.join(f))?.parse::<u32>().ok();
        let off = n("bl_power").is_some_and(|v| v != 0);
        Some((if off { 0 } else { n("brightness")? }, n("max_brightness")?))
    }

    fn restart_mothershipd(&mut self) -> Result<(), String> {
        let run = |a: &[&str]| std::process::Command::new("systemctl").args(a).output().map_err(|e| format!("systemctl: {e}"));
        let o = run(&["restart", "mothershipd"])?;
        if !o.status.success() {
            return Err(format!("systemctl restart mothershipd: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        for _ in 0..100 {
            if mship_core::client::Client::connect_to(mship_core::api::SOCKET).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("mothershipd doesn't answer 10 s after its restart".into())
    }
}

/// GPU time the VM in this directory has used, in ns (its crosvm's DRM fdinfo).
pub fn gpu_ns(vm: &Path) -> Option<u64> {
    let mut clients = std::collections::BTreeMap::new();
    for pid in mship_core::vmm::of(vm) {
        for f in std::fs::read_dir(format!("/proc/{pid}/fdinfo")).ok()?.flatten() {
            if let Some((id, ns)) = read(f.path()).and_then(|s| gpu_time(&s)) {
                clients.insert(id, ns);
            }
        }
    }
    (!clients.is_empty()).then(|| clients.values().sum())
}

/// (client, GPU time) of a DRM fdinfo.
fn gpu_time(s: &str) -> Option<(u64, u64)> {
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.split_whitespace().next()?.parse().ok());
    Some((get("drm-client-id:")?, get("drm-engine-gpu:")?))
}

// ------------------------------------------------------------------ the verdict on a picture

/// The test picture as the guest drew it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drawn {
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub token: u64,
}

fn near(a: [u8; 3], b: [u8; 3], tol: u8) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= tol)
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Whether the picture on the panel is `d`. Ok: what was compared. Err: how it differs. `older`: a token that was shown before.
pub fn compare(s: &Scan, data: &[u8], d: &Drawn, older: Option<u64>) -> Result<String, String> {
    let bpp = pattern::bpp(s.format).ok_or_else(|| format!("the panel scans out {}, which this test can't read", pattern::fourcc_name(s.format)))? as usize;
    if s.stride < s.w * bpp as u32 || data.len() < s.stride as usize * (s.h as usize - 1) + s.w as usize * bpp {
        return Err(format!("the framebuffer is too small for {}x{}, stride {}", s.w, s.h, s.stride));
    }
    let at = |stride: usize, x: u32, y: u32| data.get(y as usize * stride + x as usize * bpp..).filter(|p| p.len() >= bpp).map(|p| pattern::decode(s.format, p));
    let exact = (s.w, s.h) == (d.w, d.h);
    let tol = if bpp == 2 { 8 } else if exact { 2 } else { 6 };
    // cell centres, where scaling mixes nothing
    let c = pattern::CELL;
    let centres: Vec<(u32, u32)> = (0..d.h.div_ceil(c)).flat_map(|j| (0..d.w.div_ceil(c)).map(move |i| (i, j)))
        .map(|(i, j)| ((i * c + c / 2).min(d.w - 1), (j * c + c / 2).min(d.h - 1))).collect();
    // guest pixel -> framebuffer pixel
    let to = |x: u32, y: u32| (((x as u64 * 2 + 1) * s.w as u64 / (d.w as u64 * 2)) as u32, ((y as u64 * 2 + 1) * s.h as u64 / (d.h as u64 * 2)) as u32);
    let hits = |stride: usize, want: &dyn Fn(u32, u32) -> [u8; 3]| {
        centres.iter().filter(|(x, y)| {
            let (fx, fy) = to(*x, *y);
            at(stride, fx, fy).is_some_and(|p| near(p, want(*x, *y), tol))
        }).count()
    };
    let right = |x: u32, y: u32| pattern::rgb(x, y, d.w, d.h, d.token);
    let mut wrong = (0u64, None);
    let mut check = |x: u32, y: u32, got: Option<[u8; 3]>, want: [u8; 3]| {
        if !got.is_some_and(|g| near(g, want, tol)) {
            wrong.0 += 1;
            wrong.1.get_or_insert((x, y, got, want));
        }
    };
    let total = if exact {
        for y in 0..d.h {
            for x in 0..d.w {
                check(x, y, at(s.stride as usize, x, y), right(x, y));
            }
        }
        d.w as u64 * d.h as u64
    } else {
        for (x, y) in &centres {
            let (fx, fy) = to(*x, *y);
            check(*x, *y, at(s.stride as usize, fx, fy), right(*x, *y));
        }
        centres.len() as u64
    };
    let Some((x, y, got, want)) = wrong.1 else {
        return Ok(format!("{} {} match, corners and colours right ({}, stride {})", total, if exact { "pixels" } else { "cells of a scaled picture" }, pattern::fourcc_name(s.format), s.stride));
    };
    let most = |n: usize| n * 100 >= centres.len() * 95;
    let first = at(s.stride as usize, 0, 0).unwrap_or_default();
    if most(hits(s.stride as usize, &|_, _| first)) {
        return Err(format!("the panel shows one colour ({}), not the guest's picture", hex(first)));
    }
    if let Some(o) = older
        && most(hits(s.stride as usize, &|x, y| pattern::rgb(x, y, d.w, d.h, o)))
    {
        return Err("the panel shows the guest's picture from before: the newest frame didn't get there".into());
    }
    if most(hits(s.stride as usize, &|x, y| {
        let [r, g, b] = right(x, y);
        [b, g, r]
    })) {
        return Err("red and blue are swapped".into());
    }
    if most(hits(s.stride as usize, &|x, y| pattern::rgb(x, d.h - 1 - y, d.w, d.h, d.token))) {
        return Err("the picture is upside down".into());
    }
    if exact {
        let tight = s.w * bpp as u32;
        let mut strides: Vec<u32> = [1, 64, 128, 256, 512, 1024, 4096].iter().map(|a| tight.next_multiple_of(*a)).chain([d.stride]).collect();
        strides.dedup();
        for st in strides {
            // rows further down don't fit when the true stride is the longer one
            let n = centres.iter().filter(|(x, y)| *y < d.h / 2 && at(st as usize, *x, *y).is_some_and(|p| near(p, right(*x, *y), tol))).count();
            if st != s.stride && n * 100 >= centres.iter().filter(|c| c.1 < d.h / 2).count() * 95 {
                return Err(format!("the picture is skewed: the panel reads rows of {} bytes, the memory has rows of {st} (the guest said {})", s.stride, d.stride));
            }
        }
    }
    Err(format!("{} of {total} compared pixels are wrong, the first at {x},{y}: expected {}, the panel has {}", wrong.0, hex(want), got.map_or("nothing".into(), hex)))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn scan(w: u32, h: u32, stride: u32) -> Scan {
        Scan { fb: 1, w, h, format: pattern::fourcc(b"XR24"), modifier: 0, stride, offset: 0, src: [0, 0, w, h], dst: [0, 0, w, h], by: PRESENTER.into(), mode: (w, h) }
    }

    fn drawn(w: u32, h: u32, stride: u32, token: u64) -> (Vec<u8>, Drawn) {
        let mut v = vec![0; stride as usize * h as usize];
        pattern::draw(&mut v, w, h, stride as usize, pattern::fourcc(b"XR24"), token);
        (v, Drawn { w, h, stride, token })
    }

    #[test]
    fn a_right_picture() {
        let (v, d) = drawn(1080, 2160, 4352, 7);
        assert!(compare(&scan(1080, 2160, 4352), &v, &d, None).unwrap().contains("2332800 pixels"));
    }

    #[test]
    fn each_fault_has_its_name() {
        let (v, d) = drawn(1080, 2160, 4320, 7);
        let e = |s: &Scan, v: &[u8], d: &Drawn| compare(s, v, d, Some(6)).unwrap_err();
        // the fault this started with: 4320 against 4352
        let mut long = v.clone();
        long.resize(4352 * 2160, 0);
        assert!(e(&scan(1080, 2160, 4352), &long, &d).contains("rows of 4352 bytes, the memory has rows of 4320"));
        let (v2, d2) = drawn(1080, 2160, 4352, 7);
        assert!(e(&scan(1080, 2160, 4320), &v2, &d2).contains("skewed"));
        assert!(e(&scan(1080, 2160, 4320), &vec![0; v.len()], &d).contains("one colour (#000000)"));
        assert!(e(&Scan { format: pattern::fourcc(b"XB24"), ..scan(1080, 2160, 4320) }, &v, &d).contains("swapped"));
        assert!(e(&scan(1080, 2160, 4320), &v, &Drawn { token: 8, ..d }).contains("are wrong"));
        assert!(compare(&scan(1080, 2160, 4320), &v, &Drawn { token: 8, ..d }, Some(7)).unwrap_err().contains("from before"));
        let flipped: Vec<u8> = v.chunks(4320).rev().flatten().copied().collect();
        assert!(e(&scan(1080, 2160, 4320), &flipped, &d).contains("upside down"));
        // one wrong pixel in a corner
        let mut one = v.clone();
        one[4320 * 2160 - 2] = 0;
        assert!(e(&scan(1080, 2160, 4320), &one, &d).contains("1 of 2332800 compared pixels are wrong, the first at 1079,2159"));
    }

    #[test]
    fn a_scaled_copy() {
        let (v, d) = drawn(1000, 2000, 4000, 7);
        let (w, h) = (1080u32, 2160u32);
        let mut big = vec![0; 4352 * h as usize];
        for y in 0..h {
            for x in 0..w {
                let o = (y * 2000 / h * 4000 + x * 1000 / w * 4) as usize;
                big[(y * 4352 + x * 4) as usize..][..4].copy_from_slice(&v[o..o + 4]);
            }
        }
        assert!(compare(&scan(w, h, 4352), &big, &d, None).unwrap().contains("scaled"));
        assert!(compare(&scan(w, h, 4352), &big, &Drawn { token: 9, ..d }, None).is_err());
    }

    #[test]
    fn who_made_it() {
        let s = "plane[59]: plane-0\n\tcrtc=crtc-0\n\tfb=127\n\t\tallocated by = mship-home\n\t\trefcount=2\nplane[65]: plane-1\n\tcrtc=(null)\n\tfb=12\n\t\tallocated by = mship-presenter\n";
        assert_eq!((maker(s, 127).as_deref(), maker(s, 12).as_deref(), maker(s, 1)), (Some("mship-home"), Some("mship-presenter"), None));
    }

    #[test]
    fn fdinfo() {
        assert_eq!(gpu_time("drm-driver:\tmsm\ndrm-client-id:\t7\ndrm-engine-gpu:\t123 ns\n"), Some((7, 123)));
        assert_eq!(gpu_time("pos:\t0\n"), None);
    }

    /// The ioctls of both sides on a real card, without crosvm: the test guest draws, the eye reads its plane. In a VM with
    /// virtio-gpu, as root: `mship-testguest serve /run/guest & MSHIP_EYE=Virtual-1:/run/guest <this test>`.
    #[test]
    #[ignore = "needs a DRM card of its own"]
    fn a_real_card() {
        let v = std::env::var("MSHIP_EYE").expect("MSHIP_EYE=<output>:<socket>");
        let (output, socket) = v.split_once(':').unwrap();
        let ask = |c: &str, a: serde_json::Value| crate::guest::call(&crate::guest::Addr::Unix(socket.into()), c, a, Duration::from_secs(30));
        let mut e = Panel::open(output).unwrap();
        let i = ask("display.info", serde_json::json!({})).unwrap();
        println!("guest: {i}; native mode {:?}", e.native_mode());
        let mut token = 1000;
        for a in ["{\"path\":\"dumb\"}", "{\"path\":\"dumb\",\"w\":1074,\"h\":2154}", "{\"path\":\"guest-blob\"}", "{\"path\":\"guest-blob\",\"stride\":4352}", "{\"path\":\"guest-blob\",\"stride\":4608}"] {
            token += 1;
            let mut args: serde_json::Value = serde_json::from_str(a).unwrap();
            args["token"] = token.into();
            let r = match ask("display.show", args) {
                Ok(r) => r,
                Err(x) => {
                    println!("{a}: refused: {x}");
                    continue;
                }
            };
            let n = |k: &str| r[k].as_u64().unwrap() as u32;
            let d = Drawn { w: n("w"), h: n("h"), stride: n("stride"), token };
            let s = e.scan().unwrap().expect("scanned out");
            let data = e.pixels(&s).unwrap();
            println!("{a}: {s:?}\n  {}", compare(&s, &data, &d, Some(token - 1)).unwrap());
            assert!(compare(&s, &data, &Drawn { token: token + 1, ..d }, None).is_err());
            // the memory read with another row length is seen as such
            let skew = Scan { stride: s.stride + 64, h: s.h / 2, ..s.clone() };
            println!("  read wrongly: {}", compare(&skew, &data, &Drawn { h: d.h / 2, ..d }, None).unwrap_err());
        }
        let f = ask("display.flip", serde_json::json!({"path": "dumb", "token": 5, "n": 30})).unwrap();
        assert_eq!(f["times"].as_array().unwrap().len(), 30);
        ask("display.off", serde_json::json!({})).unwrap();
        assert_eq!(e.scan().unwrap(), None);
        println!("checksums: {:?}", e.crc());
    }
}
