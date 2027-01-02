//! Atomic KMS on a borrowed display: one connector, its CRTC and primary plane.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};

use drm::buffer::{DrmFourcc, DrmModifier, PlanarBuffer};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{AtomicCommitFlags, Device as _, Mode, ResourceHandle, atomic, connector, crtc, framebuffer, plane, property};
use drm::{ClientCapability, Device as _};

/// dumb buffers for copied (shm) frames
const NBUF: usize = 3;
const PLANE_TYPE_PRIMARY: u64 = 1;

pub struct Card(pub OwnedFd);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl drm::control::Device for Card {}

/// A dmabuf as a framebuffer source.
pub struct Planes {
    pub size: (u32, u32),
    pub format: u32,
    pub modifier: u64,
    pub fds: Vec<(OwnedFd, u32, u32)>,
}

struct Spec {
    size: (u32, u32),
    format: DrmFourcc,
    modifier: DrmModifier,
    handles: [Option<drm::buffer::Handle>; 4],
    pitches: [u32; 4],
    offsets: [u32; 4],
}

impl PlanarBuffer for Spec {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn format(&self) -> DrmFourcc {
        self.format
    }
    fn modifier(&self) -> Option<DrmModifier> {
        Some(self.modifier)
    }
    fn pitches(&self) -> [u32; 4] {
        self.pitches
    }
    fn handles(&self) -> [Option<drm::buffer::Handle>; 4] {
        self.handles
    }
    fn offsets(&self) -> [u32; 4] {
        self.offsets
    }
}

pub(crate) struct Props {
    pub(crate) fb: property::Handle,
    pub(crate) crtc: property::Handle,
    pub(crate) src_x: property::Handle,
    pub(crate) src_y: property::Handle,
    pub(crate) src_w: property::Handle,
    pub(crate) src_h: property::Handle,
    pub(crate) crtc_x: property::Handle,
    pub(crate) crtc_y: property::Handle,
    pub(crate) crtc_w: property::Handle,
    pub(crate) crtc_h: property::Handle,
    pub(crate) active: property::Handle,
    pub(crate) mode_id: property::Handle,
    pub(crate) conn_crtc: property::Handle,
}

pub enum Commit {
    Ok,
    Failed(String),
    /// commits keep failing: give the lease back
    Drop,
}

pub struct Kms {
    pub card: Card,
    conn: connector::Handle,
    crtc: crtc::Handle,
    plane: plane::Handle,
    pub mode: Mode,
    mode_blob: u64,
    props: Props,
    dumb: Vec<(DumbBuffer, framebuffer::Handle)>,
    next: usize,
    pub flip_pending: bool,
    modeset_done: bool,
    fails: u32,
}

fn log(msg: impl AsRef<str>) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    eprintln!("{:02}:{:02}:{:02} {}", t / 3600 % 24, t / 60 % 60, t % 60, msg.as_ref());
}

pub(crate) fn prop(card: &Card, h: impl ResourceHandle, name: &str) -> io::Result<(property::Handle, u64)> {
    let props = card.get_properties(h)?;
    let (ids, vals) = props.as_props_and_values();
    for (id, v) in ids.iter().zip(vals) {
        if card.get_property(*id)?.name().to_bytes() == name.as_bytes() {
            return Ok((*id, *v));
        }
    }
    Err(io::Error::other(format!("no property {name}")))
}

pub(crate) fn raw(v: u64) -> property::Value<'static> {
    property::Value::UnsignedRange(v)
}

impl Props {
    pub(crate) fn of(card: &Card, conn: connector::Handle, crtc: crtc::Handle, plane: plane::Handle) -> io::Result<Props> {
        let p = |n: &str| prop(card, plane, n).map(|x| x.0);
        Ok(Props {
            fb: p("FB_ID")?,
            crtc: p("CRTC_ID")?,
            src_x: p("SRC_X")?,
            src_y: p("SRC_Y")?,
            src_w: p("SRC_W")?,
            src_h: p("SRC_H")?,
            crtc_x: p("CRTC_X")?,
            crtc_y: p("CRTC_Y")?,
            crtc_w: p("CRTC_W")?,
            crtc_h: p("CRTC_H")?,
            active: prop(card, crtc, "ACTIVE")?.0,
            mode_id: prop(card, crtc, "MODE_ID")?.0,
            conn_crtc: prop(card, conn, "CRTC_ID")?.0,
        })
    }

    /// The whole of `fb` at this place of the CRTC.
    pub(crate) fn show(&self, req: &mut atomic::AtomicModeReq, plane: plane::Handle, crtc: crtc::Handle, fb: framebuffer::Handle, (w, h): (u32, u32), at: (u32, u32, u32, u32)) {
        req.add_property(plane, self.fb, raw(u32::from(fb) as u64));
        req.add_property(plane, self.crtc, raw(u32::from(crtc) as u64));
        req.add_property(plane, self.src_x, raw(0));
        req.add_property(plane, self.src_y, raw(0));
        req.add_property(plane, self.src_w, raw((w as u64) << 16));
        req.add_property(plane, self.src_h, raw((h as u64) << 16));
        req.add_property(plane, self.crtc_x, raw(at.0 as u64));
        req.add_property(plane, self.crtc_y, raw(at.1 as u64));
        req.add_property(plane, self.crtc_w, raw(at.2 as u64));
        req.add_property(plane, self.crtc_h, raw(at.3 as u64));
    }
}

/// The mode for a display: `want` if it has it, else its preferred one (the size the launcher gives the guest's display); of
/// that size the highest refresh. Everybody takes the same one, so that no hand-over is a change of modes.
pub fn best(modes: &[Mode], want: Option<(u16, u16)>) -> Mode {
    let mut mode = modes.iter().find(|m| m.mode_type().contains(drm::control::ModeTypeFlags::PREFERRED)).copied().unwrap_or(modes[0]);
    if let Some(m) = want.and_then(|w| modes.iter().find(|m| m.size() == w)) {
        mode = *m;
    }
    for m in modes {
        if m.size() == mode.size() && m.vrefresh() > mode.vrefresh() {
            mode = *m;
        }
    }
    mode
}

impl Kms {
    pub fn open(fd: OwnedFd, want: Option<(u16, u16)>) -> Result<Kms, String> {
        let card = Card(fd);
        fn e(what: &'static str) -> impl Fn(io::Error) -> String {
            move |err| format!("lease: {what}: {err}")
        }
        let _ = card.set_client_capability(ClientCapability::UniversalPlanes, true);
        card.set_client_capability(ClientCapability::Atomic, true).map_err(e("no atomic KMS"))?;
        let res = card.resource_handles().map_err(e("resources"))?;
        let (Some(&conn), Some(&crtc)) = (res.connectors().first(), res.crtcs().first()) else { return Err("lease: missing objects".into()) };
        let plane = card
            .plane_handles()
            .map_err(e("planes"))?
            .into_iter()
            .find(|p| prop(&card, *p, "type").is_ok_and(|(_, v)| v == PLANE_TYPE_PRIMARY))
            .ok_or("lease: no primary plane")?;
        let c = card.get_connector(conn, false).map_err(e("connector"))?;
        let modes = c.modes();
        if modes.is_empty() {
            return Err("lease: no connector mode".into());
        }
        let mode = best(modes, want);
        let mode_blob = match card.create_property_blob(&mode).map_err(e("mode blob"))? {
            property::Value::Blob(b) => b,
            _ => return Err("lease: mode blob".into()),
        };
        let props = Props::of(&card, conn, crtc, plane).map_err(|err| format!("lease: {err}"))?;
        let (w, h) = mode.size();
        log(format!("lease: connector {conn:?} crtc {crtc:?} plane {plane:?}, mode {w}x{h}@{}", mode.vrefresh()));
        Ok(Kms { card, conn, crtc, plane, mode, mode_blob, props, dumb: vec![], next: 0, flip_pending: false, modeset_done: false, fails: 0 })
    }

    /// The next commit sets the mode too.
    pub fn sets_mode(&self) -> bool {
        !self.modeset_done
    }

    pub fn size(&self) -> (u32, u32) {
        let (w, h) = self.mode.size();
        (w as u32, h as u32)
    }

    /// Page-flip `fb` (w x h, scaled to fit the mode); the first commit (and after a power off) sets the mode.
    pub fn commit(&mut self, fb: framebuffer::Handle, w: u32, h: u32) -> Commit {
        let (mw, mh) = self.size();
        let pr = &self.props;
        let mut req = atomic::AtomicModeReq::new();
        let mut flags = AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK;
        if !self.modeset_done {
            req.add_property(self.crtc, pr.mode_id, property::Value::Blob(self.mode_blob));
            req.add_property(self.crtc, pr.active, raw(1));
            req.add_property(self.conn, pr.conn_crtc, raw(u32::from(self.crtc) as u64));
            flags |= AtomicCommitFlags::ALLOW_MODESET;
        }
        // aspect kept: a frame of another shape (a portrait guest on a landscape monitor) is scaled to fit and
        // centred, the rest black (the CRTC's background)
        pr.show(&mut req, self.plane, self.crtc, fb, (w, h), fit(w, h, mw, mh));
        if let Err(e) = self.card.atomic_commit(flags, req) {
            // the display was unplugged and plugged in again (or reset): first a full modeset again, then the lease
            // goes back so a fresh one starts from scratch (the launcher offers the display again)
            self.fails += 1;
            if self.fails < 3 || self.fails.is_multiple_of(100) {
                log(format!("kms: commit failed: {e}"));
            }
            if self.modeset_done {
                self.modeset_done = false;
            } else if self.fails >= 5 {
                self.fails = 0;
                return Commit::Drop;
            }
            return Commit::Failed(e.to_string());
        }
        self.fails = 0;
        self.modeset_done = true;
        self.flip_pending = true;
        Commit::Ok
    }

    /// A dmabuf as a framebuffer on the lease (no modifier: linear; the display rejects implicit ones).
    pub fn add_fb(&self, p: &Planes) -> io::Result<framebuffer::Handle> {
        let format = DrmFourcc::try_from(p.format).map_err(|_| io::Error::other(format!("format {:#x}", p.format)))?;
        let modifier = DrmModifier::from(if p.modifier == u64::from(DrmModifier::Invalid) { u64::from(DrmModifier::Linear) } else { p.modifier });
        let mut spec = Spec { size: p.size, format, modifier, handles: [None; 4], pitches: [0; 4], offsets: [0; 4] };
        for (i, (fd, offset, stride)) in p.fds.iter().enumerate().take(4) {
            spec.handles[i] = Some(self.card.prime_fd_to_buffer(fd.as_fd())?);
            spec.offsets[i] = *offset;
            spec.pitches[i] = *stride;
        }
        let r = self.card.add_planar_framebuffer(&spec, drm::control::FbCmd2Flags::MODIFIERS);
        // the framebuffer holds its own reference to the buffer
        for h in spec.handles.iter().flatten() {
            let _ = self.card.close_buffer(*h);
        }
        r
    }

    /// The same for a buffer that was made with this lease's own descriptor: (handle, offset, stride) of each plane.
    pub fn add_own(&self, size: (u32, u32), format: DrmFourcc, modifier: u64, planes: &[(u32, u32, u32)]) -> io::Result<framebuffer::Handle> {
        let mut spec = Spec { size, format, modifier: DrmModifier::from(modifier), handles: [None; 4], pitches: [0; 4], offsets: [0; 4] };
        for (i, (h, offset, stride)) in planes.iter().enumerate().take(4) {
            (spec.handles[i], spec.offsets[i], spec.pitches[i]) = (drm::control::from_u32(*h), *offset, *stride);
        }
        let known = spec.modifier != DrmModifier::Invalid;
        self.card.add_planar_framebuffer(&spec, if known { drm::control::FbCmd2Flags::MODIFIERS } else { drm::control::FbCmd2Flags::empty() })
    }

    /// Copy a CPU frame (XRGB/ARGB rows) into the next dumb buffer; its framebuffer.
    pub fn copy(&mut self, data: &[u8], w: u32, h: u32, stride: usize) -> Option<framebuffer::Handle> {
        let (mw, mh) = self.size();
        while self.dumb.len() < NBUF {
            let b = dumb(&self.card, (mw, mh)).map_err(|e| log(format!("kms: memory for copied frames: {e}"))).ok()?;
            self.dumb.push(b);
        }
        let (w, h) = (w.min(mw) as usize, h.min(mh) as usize);
        let i = self.next;
        self.next = (self.next + 1) % NBUF;
        let fb = self.dumb[i].1;
        let mut m = self.card.map_dumb_buffer(&mut self.dumb[i].0).ok()?;
        let pitch = m.as_ref().len() / mh as usize;
        let dst = m.as_mut();
        for y in 0..h {
            let s = &data.get(y * stride..y * stride + w * 4)?;
            dst[y * pitch..y * pitch + w * 4].copy_from_slice(s);
        }
        Some(fb)
    }

    /// Android's screen off: CRTC off (panel + backlight off); the next frame turns it on again.
    pub fn power_off(&mut self) {
        let pr = &self.props;
        let mut req = atomic::AtomicModeReq::new();
        req.add_property(self.plane, pr.fb, raw(0));
        req.add_property(self.plane, pr.crtc, raw(0));
        req.add_property(self.crtc, pr.active, raw(0));
        // blocking: after any flip
        if let Err(e) = self.card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
            log(format!("kms: panel off failed: {e}"));
        }
        self.modeset_done = false;
        // the flip that was under way has ended with this: its event isn't one of a frame shown later
        let mut p = libc::pollfd { fd: self.card.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if self.flip_pending && unsafe { libc::poll(&mut p, 1, 0) } == 1 {
            self.flips();
        }
        self.flip_pending = false;
    }

    /// The lease is over and the display already somebody else's: only what is ours goes.
    pub fn forget(self) {
        for (db, fb) in self.dumb {
            let _ = self.card.destroy_framebuffer(fb);
            let _ = self.card.destroy_dumb_buffer(db);
        }
    }

    /// The layouts of this format the plane can scan out; none: it doesn't say.
    pub fn modifiers(&self, format: DrmFourcc) -> Vec<u64> {
        let Ok((_, blob)) = prop(&self.card, self.plane, "IN_FORMATS") else { return vec![] };
        self.card.get_property_blob(blob).map(|b| in_formats(&b, format as u32)).unwrap_or_default()
    }

    pub fn rm_fb(&self, fb: framebuffer::Handle) {
        let _ = self.card.destroy_framebuffer(fb);
    }

    /// Page flips done since the last call.
    pub fn flips(&self) -> usize {
        self.flipped().len()
    }

    /// The same, each with its time by the kernel's monotonic clock.
    pub fn flipped(&self) -> Vec<std::time::Duration> {
        let time = |e| if let drm::control::Event::PageFlip(f) = e { Some(f.duration) } else { None };
        self.card.receive_events().map(|ev| ev.filter_map(time).collect()).unwrap_or_default()
    }
}

/// A black picture of our own.
pub(crate) fn dumb(card: &Card, (w, h): (u32, u32)) -> io::Result<(DumbBuffer, framebuffer::Handle)> {
    let mut db = card.create_dumb_buffer((w, h), DrmFourcc::Xrgb8888, 32)?;
    card.map_dumb_buffer(&mut db)?.as_mut().fill(0);
    let fb = card.add_framebuffer(&db, 24, 32)?;
    Ok((db, fb))
}

/// A w x h frame scaled to fit an mw x mh mode with its aspect kept and centred: (x, y, w, h) on the CRTC. Same shape
/// (within a pixel): the whole mode.
fn fit(w: u32, h: u32, mw: u32, mh: u32) -> (u32, u32, u32, u32) {
    if w == 0 || h == 0 || (w as u64 * mh as u64).abs_diff(h as u64 * mw as u64) <= w.max(h) as u64 {
        return (0, 0, mw, mh);
    }
    if w as u64 * mh as u64 > h as u64 * mw as u64 {
        let dh = (h as u64 * mw as u64 / w as u64) as u32;
        (0, (mh - dh) / 2, mw, dh)
    } else {
        let dw = (w as u64 * mh as u64 / h as u64) as u32;
        ((mw - dw) / 2, 0, dw, mh)
    }
}

/// struct drm_format_modifier_blob: the modifiers that go with `format`.
fn in_formats(b: &[u8], format: u32) -> Vec<u64> {
    let u32_at = |o: usize| b.get(o..o + 4).map(|v| u32::from_ne_bytes(v.try_into().unwrap()));
    let u64_at = |o: usize| b.get(o..o + 8).map(|v| u64::from_ne_bytes(v.try_into().unwrap()));
    let head = || Some([u32_at(8)?, u32_at(12)?, u32_at(16)?, u32_at(20)?].map(|v| v as usize));
    let Some([formats, at, mods, mods_at]) = head() else { return vec![] };
    let Some(i) = (0..formats.min(1024)).find(|i| u32_at(at + i * 4) == Some(format)) else { return vec![] };
    // struct drm_format_modifier: a mask of 64 formats from `offset` on, and the modifier
    (0..mods.min(1024)).map(|m| mods_at + m * 24)
        .filter(|o| u32_at(o + 8).is_some_and(|first| i.checked_sub(first as usize).is_some_and(|n| n < 64 && u64_at(*o).is_some_and(|mask| mask >> n & 1 == 1))))
        .filter_map(|o| u64_at(o + 16)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planes_layouts_of_one_format() {
        let mut b: Vec<u8> = vec![];
        let mut u32s = |v: &[u32]| v.iter().for_each(|x| b.extend(x.to_ne_bytes()));
        u32s(&[1, 0, 2, 24, 2, 32, 0x34325258, 0x34325241]);
        for (mask, offset, modifier) in [(0b11u64, 0u32, 0u64), (0b10, 0, 0x0500000000000001)] {
            b.extend(mask.to_ne_bytes());
            b.extend([offset, 0].map(u32::to_ne_bytes).concat());
            b.extend(modifier.to_ne_bytes());
        }
        assert_eq!(in_formats(&b, 0x34325258), [0]);
        assert_eq!(in_formats(&b, 0x34325241), [0, 0x0500000000000001]);
        assert!(in_formats(&b, 1).is_empty() && in_formats(&b[..40], 0x34325241).is_empty() && in_formats(&[], 1).is_empty());
    }

    #[test]
    fn a_picture_of_another_shape_keeps_it() {
        assert_eq!(fit(1080, 2160, 1080, 2160), (0, 0, 1080, 2160));
        assert_eq!(fit(1080, 2160, 1920, 1080), (690, 0, 540, 1080));
        assert_eq!(fit(1920, 1080, 1080, 2160), (0, 776, 1080, 607));
    }
}
