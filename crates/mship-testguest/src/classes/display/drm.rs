//! DRM/KMS by plain ioctls (no libdrm: the test guest is one static binary). The host side reads the panel back with
//! the same file (mship-handle-test includes it by path).
#![allow(dead_code)]

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const fn code(dir: u32, nr: u32, size: usize) -> u32 {
    dir << 30 | (size as u32) << 16 | 0x64 << 8 | nr
}

/// _IOWR('d', nr, T)
pub fn iowr<T>(f: &impl AsRawFd, nr: u32, arg: &mut T) -> io::Result<()> {
    call(f, code(3, nr, size_of::<T>()), arg)
}

/// _IOW('d', nr, T)
pub fn iow<T>(f: &impl AsRawFd, nr: u32, arg: &mut T) -> io::Result<()> {
    call(f, code(1, nr, size_of::<T>()), arg)
}

fn call<T>(f: &impl AsRawFd, req: u32, arg: &mut T) -> io::Result<()> {
    loop {
        if unsafe { libc::ioctl(f.as_raw_fd(), req as _, arg as *mut T) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
            return Err(e);
        }
    }
}

macro_rules! uapi {
    ($($name:ident { $($f:ident: $t:ty),* $(,)? } $size:literal)*) => { $(
        #[repr(C)]
        #[derive(Clone, Copy)]
        pub struct $name { $(pub $f: $t),* }
        impl Default for $name {
            fn default() -> Self { unsafe { std::mem::zeroed() } }
        }
        const _: () = assert!(size_of::<$name>() == $size);
    )* };
}

uapi! {
    CardRes { fbs: u64, crtcs: u64, connectors: u64, encoders: u64, n_fbs: u32, n_crtcs: u32, n_connectors: u32, n_encoders: u32,
        min_w: u32, max_w: u32, min_h: u32, max_h: u32 } 64
    Mode { clock: u32, hdisplay: u16, hsync_start: u16, hsync_end: u16, htotal: u16, hskew: u16, vdisplay: u16, vsync_start: u16,
        vsync_end: u16, vtotal: u16, vscan: u16, vrefresh: u32, flags: u32, kind: u32, name: [u8; 32] } 68
    Crtc { connectors: u64, n_connectors: u32, id: u32, fb: u32, x: u32, y: u32, gamma: u32, mode_valid: u32, mode: Mode } 104
    Encoder { id: u32, kind: u32, crtc: u32, possible_crtcs: u32, clones: u32 } 20
    Connector { encoders: u64, modes: u64, props: u64, values: u64, n_modes: u32, n_props: u32, n_encoders: u32, encoder: u32,
        id: u32, kind: u32, index: u32, connection: u32, mm_w: u32, mm_h: u32, subpixel: u32, pad: u32 } 80
    PlaneRes { ids: u64, n: u32, pad: u32 } 16
    GetPlane { id: u32, crtc: u32, fb: u32, possible_crtcs: u32, gamma: u32, n_formats: u32, formats: u64 } 32
    Fb2 { id: u32, w: u32, h: u32, format: u32, flags: u32, handles: [u32; 4], pitches: [u32; 4], offsets: [u32; 4], pad: u32,
        modifiers: [u64; 4] } 104
    ObjProps { props: u64, values: u64, n: u32, id: u32, kind: u32, pad: u32 } 32
    GetProp { values: u64, enums: u64, id: u32, flags: u32, name: [u8; 32], n_values: u32, n_enums: u32 } 64
    DumbNew { h: u32, w: u32, bpp: u32, flags: u32, handle: u32, pitch: u32, size: u64 } 32
    DumbMap { handle: u32, pad: u32, offset: u64 } 16
    Flip { crtc: u32, fb: u32, flags: u32, seq: u32, user: u64 } 24
    Dirty { fb: u32, flags: u32, color: u32, n: u32, clips: u64 } 24
    Prime { handle: u32, flags: u32, fd: i32 } 12
    Close { handle: u32, pad: u32 } 8
    Cap { cap: u64, value: u64 } 16
}

pub const OBJ_CRTC: u32 = 0xcccc_cccc;
pub const OBJ_PLANE: u32 = 0xeeee_eeee;

fn cstr(b: &[u8]) -> String {
    String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or(&[])).into()
}

/// A connector's name as sysfs and mship-screen spell it.
pub fn connector_name(kind: u32, index: u32) -> String {
    let t = match kind {
        1 => "VGA", 2 => "DVI-I", 3 => "DVI-D", 4 => "DVI-A", 7 => "LVDS", 10 => "DP", 11 => "HDMI-A", 14 => "eDP", 15 => "Virtual",
        16 => "DSI", 17 => "DPI", 18 => "Writeback", 20 => "USB", _ => "Unknown",
    };
    format!("{t}-{index}")
}

impl Mode {
    /// The exact refresh rate in Hz.
    pub fn hz(&self) -> f64 {
        let n = self.htotal as f64 * self.vtotal as f64 * (self.vscan.max(1)) as f64;
        if n == 0.0 { 0.0 } else { self.clock as f64 * 1000.0 / n }
    }
}

pub struct Card(pub File);

impl AsRawFd for Card {
    fn as_raw_fd(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

impl Card {
    pub fn open(path: &str) -> io::Result<Card> {
        let c = Card(File::options().read(true).write(true).open(path)?);
        let _ = iow(&c, 0x0d, &mut Cap { cap: 2, value: 1 }); // universal planes
        let _ = iow(&c, 0x0d, &mut Cap { cap: 3, value: 1 }); // atomic: its plane properties
        Ok(c)
    }

    /// Only look: the first to open a card becomes its master, and would keep the compositor off the display.
    pub fn drop_master(&self) {
        unsafe { libc::ioctl(self.as_raw_fd(), (0x64 << 8 | 0x1f) as _, 0) };
    }

    pub fn resources(&self) -> io::Result<(Vec<u32>, Vec<u32>)> {
        let mut r = CardRes::default();
        iowr(self, 0xa0, &mut r)?;
        let (mut crtcs, mut conns) = (vec![0u32; r.n_crtcs as usize], vec![0u32; r.n_connectors as usize]);
        let mut r2 = CardRes { crtcs: crtcs.as_mut_ptr() as u64, connectors: conns.as_mut_ptr() as u64, n_crtcs: r.n_crtcs, n_connectors: r.n_connectors, ..Default::default() };
        iowr(self, 0xa0, &mut r2)?;
        crtcs.truncate(r2.n_crtcs as usize);
        conns.truncate(r2.n_connectors as usize);
        Ok((crtcs, conns))
    }

    /// A connector with its modes. `probe`: ask the driver again (else what it knows already).
    pub fn connector(&self, id: u32, probe: bool) -> io::Result<(Connector, Vec<Mode>)> {
        // one mode's room: n_modes 0 would probe
        let mut one = [Mode::default()];
        let mut c = Connector { id, n_modes: !probe as u32, modes: if probe { 0 } else { one.as_mut_ptr() as u64 }, ..Default::default() };
        iowr(self, 0xa7, &mut c)?;
        let n = c.n_modes;
        let mut modes = vec![Mode::default(); n as usize];
        if n > 0 {
            c = Connector { id, n_modes: n, modes: modes.as_mut_ptr() as u64, ..Default::default() };
            iowr(self, 0xa7, &mut c)?;
            modes.truncate(c.n_modes as usize);
        }
        Ok((c, modes))
    }

    pub fn encoder_crtc(&self, encoder: u32) -> io::Result<u32> {
        let mut e = Encoder { id: encoder, ..Default::default() };
        iowr(self, 0xa6, &mut e)?;
        Ok(e.crtc)
    }

    pub fn crtc(&self, id: u32) -> io::Result<Crtc> {
        let mut c = Crtc { id, ..Default::default() };
        iowr(self, 0xa1, &mut c)?;
        Ok(c)
    }

    pub fn set_crtc(&self, crtc: u32, fb: u32, connector: u32, mode: Option<&Mode>) -> io::Result<()> {
        let conns = [connector];
        let mut c = Crtc { id: crtc, fb, ..Default::default() };
        if let Some(m) = mode {
            (c.connectors, c.n_connectors, c.mode_valid, c.mode) = (conns.as_ptr() as u64, 1, 1, *m);
        }
        iowr(self, 0xa2, &mut c)
    }

    pub fn planes(&self) -> io::Result<Vec<GetPlane>> {
        let mut r = PlaneRes::default();
        iowr(self, 0xb5, &mut r)?;
        let mut ids = vec![0u32; r.n as usize];
        let mut r = PlaneRes { ids: ids.as_mut_ptr() as u64, n: r.n, pad: 0 };
        iowr(self, 0xb5, &mut r)?;
        ids.truncate(r.n as usize);
        ids.iter().map(|id| self.plane(*id)).collect()
    }

    pub fn plane(&self, id: u32) -> io::Result<GetPlane> {
        let mut p = GetPlane { id, ..Default::default() };
        iowr(self, 0xb6, &mut p)?;
        p.formats = 0;
        Ok(p)
    }

    pub fn plane_formats(&self, id: u32) -> io::Result<Vec<u32>> {
        let n = self.plane(id)?.n_formats;
        let mut f = vec![0u32; n as usize];
        let mut p = GetPlane { id, n_formats: n, formats: f.as_mut_ptr() as u64, ..Default::default() };
        iowr(self, 0xb6, &mut p)?;
        Ok(f)
    }

    /// An object's properties by name.
    pub fn props(&self, id: u32, kind: u32) -> io::Result<Vec<(String, u64)>> {
        let mut o = ObjProps { id, kind, ..Default::default() };
        iowr(self, 0xb9, &mut o)?;
        let (mut p, mut v) = (vec![0u32; o.n as usize], vec![0u64; o.n as usize]);
        let mut o = ObjProps { props: p.as_mut_ptr() as u64, values: v.as_mut_ptr() as u64, n: o.n, id, kind, pad: 0 };
        iowr(self, 0xb9, &mut o)?;
        p.iter().zip(v).take(o.n as usize).map(|(p, v)| {
            let mut g = GetProp { id: *p, ..Default::default() };
            iowr(self, 0xaa, &mut g)?;
            Ok((cstr(&g.name), v))
        }).collect()
    }

    pub fn fb(&self, id: u32) -> io::Result<Fb2> {
        let mut f = Fb2 { id, ..Default::default() };
        iowr(self, 0xce, &mut f)?;
        Ok(f)
    }

    /// A linear framebuffer; no modifier flag: virtio-gpu takes none.
    pub fn add_fb(&self, handle: u32, w: u32, h: u32, stride: u32, format: u32) -> io::Result<u32> {
        let mut f = Fb2 { w, h, format, handles: [handle, 0, 0, 0], pitches: [stride, 0, 0, 0], ..Default::default() };
        iowr(self, 0xb8, &mut f)?;
        Ok(f.id)
    }

    pub fn rm_fb(&self, mut id: u32) {
        let _ = iowr(self, 0xaf, &mut id);
    }

    pub fn flip(&self, crtc: u32, fb: u32) -> io::Result<()> {
        iowr(self, 0xb0, &mut Flip { crtc, fb, flags: 1, ..Default::default() })
    }

    /// The next page flip event: (seconds by the kernel's clock, sequence). Err: none within `ms`.
    pub fn flip_event(&self, ms: i32) -> io::Result<(f64, u32)> {
        if !readable(self, ms)? {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no page flip event"));
        }
        // struct drm_event_vblank: type, length, user_data, tv_sec, tv_usec, sequence, crtc_id
        let mut b = [0u8; 32];
        let n = io::Read::read(&mut &self.0, &mut b)?;
        if n < 32 {
            return Err(io::Error::other("short drm event"));
        }
        let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        Ok((u(16) as f64 + u(20) as f64 / 1e6, u(24)))
    }

    pub fn export(&self, handle: u32) -> io::Result<OwnedFd> {
        let mut p = Prime { handle, flags: (libc::O_CLOEXEC | libc::O_RDWR) as u32, fd: -1 };
        iowr(self, 0x2d, &mut p)?;
        Ok(unsafe { OwnedFd::from_raw_fd(p.fd) })
    }

    pub fn import(&self, fd: &impl AsRawFd) -> io::Result<u32> {
        let mut p = Prime { fd: fd.as_raw_fd(), ..Default::default() };
        iowr(self, 0x2e, &mut p)?;
        Ok(p.handle)
    }

    pub fn close(&self, handle: u32) {
        let _ = iow(self, 0x09, &mut Close { handle, pad: 0 });
    }

    /// (handle, pitch, mapping)
    pub fn dumb(&self, w: u32, h: u32, bpp: u32) -> io::Result<(u32, u32, Map)> {
        let mut d = DumbNew { w, h, bpp, ..Default::default() };
        iowr(self, 0xb2, &mut d)?;
        let mut m = DumbMap { handle: d.handle, ..Default::default() };
        iowr(self, 0xb3, &mut m)?;
        Ok((d.handle, d.pitch, Map::new(self, m.offset, d.size as usize, true)?))
    }
}

pub fn readable(f: &impl AsRawFd, ms: i32) -> io::Result<bool> {
    let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    match unsafe { libc::poll(&mut p, 1, ms) } {
        -1 => Err(io::Error::last_os_error()),
        n => Ok(n > 0),
    }
}

pub struct Map {
    p: *mut u8,
    n: usize,
}

unsafe impl Send for Map {}

impl Map {
    pub fn new(f: &impl AsRawFd, offset: u64, n: usize, write: bool) -> io::Result<Map> {
        let prot = libc::PROT_READ | if write { libc::PROT_WRITE } else { 0 };
        let p = unsafe { libc::mmap(std::ptr::null_mut(), n, prot, libc::MAP_SHARED, f.as_raw_fd(), offset as _) };
        if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Map { p: p.cast(), n }) }
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.p, self.n) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.p, self.n) }
    }

    /// A 32-bit word another processor (the host, the GPU) writes.
    pub fn word(&self, offset: usize) -> u32 {
        assert!(offset + 4 <= self.n && offset.is_multiple_of(4));
        unsafe { self.p.add(offset).cast::<u32>().read_volatile() }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.p.cast(), self.n) };
    }
}
