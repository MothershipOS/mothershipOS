//! mship.display, the guest side of its tests: put the test picture (pattern.rs) on the scanout through each kind of
//! buffer a guest may use, and time page flips. The host reads the panel back.

pub mod drm;
pub mod pattern;

use std::any::Any;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::gpu::cross::{self, Cross};
use super::gpu::native::{self, Native};
use super::gpu::virtgpu::{self as vg, step};
use super::gpu::{render, virgl};
use drm::{Card, Connector, Crtc, Mode};
use pattern::fourcc;

/// The KMS device and what it shows. It stays open between commands: closing it gives the screen to the console.
struct Kms {
    card: Card,
    /// the picture on the screen, and the other one of `flip`
    shown: Vec<Picture>,
    crtc: u32,
}

/// A framebuffer and what it lives in (mappings, contexts, the device files they belong to).
struct Picture {
    fb: u32,
    w: u32,
    h: u32,
    stride: u32,
    _keep: Vec<Box<dyn Any + Send>>,
}

static KMS: Mutex<Option<Kms>> = Mutex::new(None);

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let mut g = KMS.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        let n = vg::nodes()?.0;
        *g = Some(Kms { card: step(&n, Card::open(&n))?, shown: vec![], crtc: 0 });
    }
    let k = g.as_mut().unwrap();
    match command {
        "info" => k.info(),
        "show" => k.show(args),
        "flip" => k.flip(args),
        "off" => {
            if k.crtc != 0 {
                step("SETCRTC off", k.card.set_crtc(k.crtc, 0, 0, None))?;
            }
            k.shown.clear();
            Ok(json!({}))
        }
        _ => Err(format!("display.{command}: not a command")),
    }
}

fn num(args: &Value, k: &str) -> Option<u32> {
    args[k].as_u64().map(|v| v as u32)
}

impl Kms {
    /// The connected scanout: its connector, preferred mode and CRTC. A display may be plugged in after boot (efi-virt-arm64),
    /// so wait for it.
    fn scanout(&self) -> Result<(Connector, Mode, Crtc), String> {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let (crtcs, conns) = step("GETRESOURCES", self.card.resources())?;
            for c in &conns {
                let (c, modes) = step("GETCONNECTOR", self.card.connector(*c, true))?;
                if c.connection != 1 || modes.is_empty() {
                    continue;
                }
                let mode = modes.iter().find(|m| m.kind & 8 != 0).unwrap_or(&modes[0]);
                // virtio-gpu: connector n belongs to CRTC n
                let crtc = match self.card.encoder_crtc(c.encoder) {
                    Ok(id) if id != 0 => id,
                    _ => *crtcs.get(conns.iter().position(|x| *x == c.id).unwrap_or(0)).ok_or("no CRTC")?,
                };
                return Ok((c, *mode, step("GETCRTC", self.card.crtc(crtc))?));
            }
            if Instant::now() > end {
                return Err(format!("no connected display in the guest ({} connectors)", conns.len()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn plane_formats(&self, crtc: u32) -> Result<Vec<u32>, String> {
        let crtcs = step("GETRESOURCES", self.card.resources())?.0;
        let bit = crtcs.iter().position(|c| *c == crtc).unwrap_or(0);
        for p in step("GETPLANERESOURCES", self.card.planes())? {
            let kind = step("plane properties", self.card.props(p.id, drm::OBJ_PLANE))?.into_iter().find(|p| p.0 == "type").map(|p| p.1);
            if p.possible_crtcs >> bit & 1 == 1 && kind == Some(1) {
                return step("GETPLANE", self.card.plane_formats(p.id));
            }
        }
        Err("the CRTC has no primary plane".into())
    }

    fn info(&self) -> Result<Value, String> {
        let (c, m, crtc) = self.scanout()?;
        Ok(json!({
            "connector": drm::connector_name(c.kind, c.index), "w": m.hdisplay, "h": m.vdisplay, "hz": m.hz(),
            "active": crtc.mode_valid == 1,
            "formats": self.plane_formats(crtc.id)?.into_iter().map(pattern::fourcc_name).collect::<Vec<_>>(),
            // the guest kernel fences every primary flush (guest/drivers/virtio_gpu/0001 and the Linux guests' own patch), not only dumb and
            // imported guest blobs'
            "flush_fence": std::fs::read_to_string("/sys/module/virtio_gpu/parameters/flush_fence").is_ok_and(|v| matches!(v.trim(), "Y" | "1")),
        }))
    }

    /// {path, token, format?, stride?, w?, h?}: draw and show. The picture that was there goes.
    fn show(&mut self, args: &Value) -> Result<Value, String> {
        let (c, mut mode, crtc) = self.scanout()?;
        let (w, h) = (num(args, "w").unwrap_or(mode.hdisplay as u32), num(args, "h").unwrap_or(mode.vdisplay as u32));
        if (w, h) != (mode.hdisplay as u32, mode.vdisplay as u32) {
            // a mode of the guest's own: the same timings around a smaller picture
            (mode.hdisplay, mode.vdisplay, mode.kind) = (w as u16, h as u16, 1 << 5);
        }
        let p = self.picture(args, w, h)?;
        step(format!("SETCRTC {w}x{h}, stride {}", p.stride), self.card.set_crtc(crtc.id, p.fb, c.id, Some(&mode)))?;
        let _ = self.dirty(p.fb);
        self.crtc = crtc.id;
        let r = json!({"w": w, "h": h, "stride": p.stride});
        for old in std::mem::replace(&mut self.shown, vec![p]) {
            self.card.rm_fb(old.fb);
        }
        Ok(r)
    }

    fn dirty(&self, fb: u32) -> std::io::Result<()> {
        drm::iowr(&self.card, 0xb1, &mut drm::Dirty { fb, ..Default::default() })
    }

    /// {path, token, n}: `n` page flips between two pictures (`token`, `token + 1`), each after the event of the one
    /// before. The events' times, in seconds; the last picture's token.
    fn flip(&mut self, args: &Value) -> Result<Value, String> {
        let token = args["token"].as_u64().ok_or("token?")?;
        let n = args["n"].as_u64().unwrap_or(60);
        self.show(args)?;
        let mut second = args.clone();
        second["token"] = json!(token + 1);
        let (w, h) = (self.shown[0].w, self.shown[0].h);
        let p = self.picture(&second, w, h)?;
        self.shown.push(p);
        let mut times = vec![];
        for i in 0..n {
            let fb = self.shown[(i as usize + 1) % 2].fb;
            step("PAGE_FLIP", self.card.flip(self.crtc, fb))?;
            step("a page flip's event", self.card.flip_event(1000))?;
            times.push(monotonic());
        }
        Ok(json!({"times": times, "last": token + n % 2}))
    }

    /// A buffer of the kind `args.path` names, with the test picture in it, as a framebuffer.
    fn picture(&self, args: &Value, w: u32, h: u32) -> Result<Picture, String> {
        let path = args["path"].as_str().unwrap_or("dumb");
        let token = args["token"].as_u64().ok_or("token?")?;
        let format = match args["format"].as_str().map(str::as_bytes) {
            None => fourcc(b"XR24"),
            Some(&[a, b, c, d]) => fourcc(&[a, b, c, d]),
            Some(f) => return Err(format!("format {}?", String::from_utf8_lossy(f))),
        };
        let bpp = pattern::bpp(format).ok_or_else(|| format!("no pattern for {}", pattern::fourcc_name(format)))?;
        let tight = w * bpp;
        let stride = num(args, "stride").unwrap_or(tight);
        if stride < tight {
            return Err(format!("stride {stride} is less than a row"));
        }
        let size = stride as u64 * h as u64;
        let mut keep: Vec<Box<dyn Any + Send>> = vec![];
        // (handle on the KMS device, stride)
        let (handle, stride) = match path {
            // the kernel's own buffers: what a console, a boot splash and wl_shm compositors use
            "dumb" => {
                let (handle, pitch, mut m) = step("CREATE_DUMB", self.card.dumb(w, h, bpp * 8))?;
                pattern::draw(m.bytes_mut(), w, h, pitch as usize, format, token);
                keep.push(Box::new(m));
                (handle, pitch)
            }
            // a 2D resource of the host's GL, uploaded (Mesa virgl's scanout)
            "resource" => {
                let c = render()?;
                virgl::context(&c)?;
                let mut t = virgl::Texture::new(&c, w, h)?;
                pattern::draw(t.map.bytes_mut(), w, h, tight as usize, format, token);
                t.upload(&c)?;
                let handle = self.adopt(&c, t.handle)?;
                keep.extend([Box::new(t) as Box<dyn Any + Send>, Box::new(c)]);
                (handle, tight)
            }
            // guest memory the host scans out or copies (udmabuf)
            "guest-blob" => {
                let size = size.next_multiple_of(4096);
                let (handle, _) = step("a guest blob", vg::blob(&self.card, vg::MEM_GUEST, vg::MAPPABLE | vg::SHAREABLE, size, 0, &[]))?;
                let mut m = step("mapping a guest blob", vg::map(&self.card, handle, size as usize))?;
                pattern::draw(m.bytes_mut(), w, h, stride as usize, format, token);
                keep.push(Box::new(m));
                (handle, stride)
            }
            // a host GPU buffer of the native context, drawn by the CPU or the GPU
            "native" | "native-gpu" => {
                let mut n = Native::open(render()?)?;
                let mut bo = n.bo(size, true)?;
                if path == "native" {
                    pattern::draw(bo.map.bytes_mut(), w, h, stride as usize, format, token);
                } else {
                    if format != fourcc(b"XR24") {
                        return Err("the GPU draws XR24 only".into());
                    }
                    bo.map.bytes_mut().fill(0);
                    let (f, cs) = n.draw(&bo, stride, &native::cells(w, h, token), 1, None)?;
                    native::finish(&f)?;
                    keep.push(Box::new(cs));
                }
                let handle = self.adopt(&n.card, bo.handle)?;
                keep.extend([Box::new(bo) as Box<dyn Any + Send>, Box::new(n)]);
                (handle, stride)
            }
            // the native context on the KMS file itself (one process that renders and shows)
            "native-same-fd" => {
                let own = Card(step("the card's second reference", self.card.0.try_clone())?);
                let mut n = Native::open(own)?;
                let mut bo = n.bo(size, true)?;
                pattern::draw(bo.map.bytes_mut(), w, h, stride as usize, format, token);
                let handle = bo.handle;
                keep.extend([Box::new(bo) as Box<dyn Any + Send>, Box::new(n)]);
                (handle, stride)
            }
            // the host's gralloc (minigbm's cross_domain backend); the host chooses the stride
            "cross-domain" => {
                let mut x = Cross::open(render()?)?;
                let l = x.layout(w, h, format, cross::SCANOUT | cross::RENDERING | cross::LINEAR)?;
                if l.offset != 0 || l.modifier != 0 {
                    return Err(format!("asked for a linear buffer, the host's gralloc gave {l:x?}"));
                }
                if l.stride < tight || l.stride as u64 * h as u64 > l.size {
                    return Err(format!("the host's layout doesn't hold {w}x{h}: {l:x?}"));
                }
                let (handle, _, mut m) = x.buffer(&l)?;
                pattern::draw(m.bytes_mut(), w, h, l.stride as usize, format, token);
                let handle = self.adopt(&x.card, handle)?;
                keep.extend([Box::new(m) as Box<dyn Any + Send>, Box::new(x)]);
                (handle, l.stride)
            }
            _ => return Err(format!("path {path}?")),
        };
        let fb = step(format!("ADDFB2 {w}x{h} {} stride {stride}", pattern::fourcc_name(format)), self.card.add_fb(handle, w, h, stride, format));
        // the framebuffer holds the buffer
        self.card.close(handle);
        Ok(Picture { fb: fb?, w, h, stride, _keep: keep })
    }

    /// A buffer of a render node's, shared to the KMS device as every compositor does.
    fn adopt(&self, from: &Card, handle: u32) -> Result<u32, String> {
        let fd = step("sharing a buffer (PRIME)", from.export(handle))?;
        step("importing a buffer on the KMS device", self.card.import(&fd))
    }
}

fn monotonic() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

#[cfg(test)]
mod tests {
    use super::pattern::*;

    #[test]
    fn formats_round_trip() {
        for f in [b"XR24", b"AR24", b"XB24", b"AB24", b"BX24", b"BA24", b"RX24", b"RA24", b"RG16", b"XR30"] {
            for c in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [0x21, 0x84, 0xf7]] {
                let got = decode(fourcc(f), &encode(fourcc(f), c));
                let tol = if f == b"RG16" { 8 } else { 1 };
                assert!(got.iter().zip(c).all(|(a, b)| a.abs_diff(b) <= tol), "{f:?} {c:?} {got:?}");
            }
        }
        assert_eq!(encode(fourcc(b"XR24"), [1, 2, 3]), [3, 2, 1, 255]);
        assert_eq!(encode(fourcc(b"XB24"), [1, 2, 3]), [1, 2, 3, 255]);
    }

    #[test]
    fn corners_and_cells() {
        let (w, h) = (1080, 2160);
        assert_eq!([rgb(0, 0, w, h, 5), rgb(w - 1, 0, w, h, 5), rgb(0, h - 1, w, h, 5), rgb(w - 1, h - 1, w, h, 5)],
            [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]]);
        assert_eq!(rgb(480, 480, w, h, 5), rgb(503, 503, w, h, 5));
        assert_ne!(rgb(480, 480, w, h, 5), rgb(504, 480, w, h, 5));
        assert_ne!(rgb(480, 480, w, h, 5), rgb(480, 480, w, h, 6));
    }
}
