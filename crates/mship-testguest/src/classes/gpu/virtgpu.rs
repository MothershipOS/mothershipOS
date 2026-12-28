//! virtio-gpu's render ioctls (include/uapi/drm/virtgpu_drm.h): contexts, blobs, command buffers, fences.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd};

use crate::classes::display::drm::{Card, Map, iowr};

macro_rules! uapi {
    ($($name:ident { $($f:ident: $t:ty),* $(,)? } $size:literal)*) => { $(
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        pub struct $name { $(pub $f: $t),* }
        const _: () = assert!(size_of::<$name>() == $size);
    )* };
}

uapi! {
    MapReq { offset: u64, handle: u32, pad: u32 } 16
    Exec { flags: u32, size: u32, command: u64, bos: u64, n_bos: u32, fence: i32, ring: u32, stride: u32, n_in: u32, n_out: u32,
        r#in: u64, out: u64 } 64
    Param { param: u64, value: u64 } 16
    Create { target: u32, format: u32, bind: u32, w: u32, h: u32, depth: u32, array: u32, last_level: u32, samples: u32, flags: u32,
        handle: u32, res: u32, size: u32, stride: u32 } 56
    Info { handle: u32, res: u32, size: u32, blob_mem: u32 } 16
    Transfer { handle: u32, x: u32, y: u32, z: u32, w: u32, h: u32, d: u32, level: u32, offset: u32, stride: u32, layer_stride: u32 } 44
    Wait { handle: u32, flags: u32 } 8
    GetCaps { id: u32, version: u32, addr: u64, size: u32, pad: u32 } 24
    Blob { mem: u32, flags: u32, handle: u32, res: u32, size: u64, pad: u32, cmd_size: u32, cmd: u64, id: u64 } 48
    CtxInit { n: u32, pad: u32, params: u64 } 16
}

pub const VIRGL: u32 = 1;
pub const VIRGL2: u32 = 2;
pub const CROSS_DOMAIN: u32 = 5;
pub const DRM: u32 = 6;

pub const MEM_GUEST: u32 = 1;
pub const MEM_HOST3D: u32 = 2;
pub const MAPPABLE: u32 = 1;
pub const SHAREABLE: u32 = 2;

/// Call `f` with what it does, for the error.
pub fn step<T>(what: impl std::fmt::Display, r: io::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("{what}: {e}"))
}

/// The virtio-gpu device's nodes: (card, render node).
pub fn nodes() -> Result<(String, String), String> {
    let find = |p: &str| {
        let mut v: Vec<String> = std::fs::read_dir("/dev/dri").ok()?.flatten().map(|e| e.path().to_string_lossy().into_owned())
            .filter(|n| n.rsplit('/').next().is_some_and(|n| n.starts_with(p))).collect();
        v.sort();
        v.into_iter().next()
    };
    Ok((find("card").ok_or("no /dev/dri/card*: the guest has no virtio-gpu")?, find("renderD").ok_or("no /dev/dri/renderD*: virtio-gpu without 3D")?))
}

pub fn param(c: &Card, id: u64) -> u64 {
    let mut v = 0u64;
    // the kernel writes the low 32 bits
    let _ = iowr(c, 0x43, &mut Param { param: id, value: &mut v as *mut u64 as u64 });
    v
}

/// The capability sets the device offers, as a mask of their ids.
pub fn capsets(c: &Card) -> u64 {
    param(c, 7)
}

pub fn caps(c: &Card, id: u32, buf: &mut [u8]) -> io::Result<()> {
    let r = iowr(c, 0x49, &mut GetCaps { id, addr: buf.as_mut_ptr() as u64, size: buf.len() as u32, ..Default::default() });
    if r.is_ok() { r } else { iowr(c, 0x49, &mut GetCaps { id, version: 1, addr: buf.as_mut_ptr() as u64, size: buf.len() as u32, pad: 0 }) }
}

/// The file's context, of one type.
pub fn context(c: &Card, capset: u32, rings: u64) -> io::Result<()> {
    let p = [Param { param: 1, value: capset as u64 }, Param { param: 2, value: rings }];
    iowr(c, 0x4b, &mut CtxInit { n: if rings > 0 { 2 } else { 1 }, pad: 0, params: p.as_ptr() as u64 })
}

pub fn blob(c: &Card, mem: u32, flags: u32, size: u64, id: u64, cmd: &[u8]) -> io::Result<(u32, u32)> {
    let mut b = Blob { mem, flags, size, id, cmd_size: cmd.len() as u32, cmd: if cmd.is_empty() { 0 } else { cmd.as_ptr() as u64 }, ..Default::default() };
    iowr(c, 0x4a, &mut b)?;
    Ok((b.handle, b.res))
}

pub fn map(c: &Card, handle: u32, size: usize) -> io::Result<Map> {
    let mut m = MapReq { handle, ..Default::default() };
    iowr(c, 0x41, &mut m)?;
    Map::new(c, m.offset, size, true)
}

pub fn wait(c: &Card, handle: u32) -> io::Result<()> {
    iowr(c, 0x48, &mut Wait { handle, flags: 0 })
}

/// Send a command buffer; its completion as a fence fd. `ring`: None = the context's only timeline (virgl).
pub fn exec(c: &Card, cmd: &[u8], ring: Option<u32>, bos: &[u32], after: Option<&OwnedFd>) -> io::Result<OwnedFd> {
    use std::os::fd::AsRawFd;
    let mut e = Exec {
        flags: 2 | if ring.is_some() { 4 } else { 0 } | after.is_some() as u32,
        size: cmd.len() as u32,
        command: cmd.as_ptr() as u64,
        bos: if bos.is_empty() { 0 } else { bos.as_ptr() as u64 },
        n_bos: bos.len() as u32,
        fence: after.map_or(-1, |f| f.as_raw_fd()),
        ring: ring.unwrap_or(0),
        ..Default::default()
    };
    iowr(c, 0x42, &mut e)?;
    Ok(unsafe { OwnedFd::from_raw_fd(e.fence) })
}

pub fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}
