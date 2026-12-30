//! The DRM native context (mship.gpu context type `drm`) without Mesa: the guest's command buffers for the host's msm
//! driver, through virglrenderer's msm renderer (Mesa's drm_hw.h and msm_proto.h give the wire format). The GPU work is
//! the Adreno's 2D engine filling rectangles (Mesa's fd6_blitter / turnip's r2d_*).

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::virtgpu::{self as vg, step};
use crate::classes::display::drm::{Card, Map, readable};
use crate::classes::display::pattern;

const SHMEM: usize = 0x4000;
/// ccmds
const IOCTL_SIMPLE: u32 = 2;
const GEM_NEW: u32 = 3;
const GEM_SUBMIT: u32 = 7;

const fn msm_iowr(nr: u32, size: u32) -> u32 {
    3 << 30 | size << 16 | 0x64 << 8 | (0x40 + nr)
}

/// The host GPU as the capset tells it (struct virgl_renderer_capset_drm).
#[derive(Debug, Clone, Copy)]
pub struct GpuCaps {
    pub wire: u32,
    pub context_type: u32,
    pub va_start: u64,
    pub va_size: u64,
    pub gpu_id: u32,
    pub chip_id: u64,
}

pub fn gpu_caps(c: &Card) -> Result<GpuCaps, String> {
    let mut b = [0u8; 136];
    step("GET_CAPS of the drm capset", vg::caps(c, vg::DRM, &mut b))?;
    Ok(parse_caps(&b))
}

fn parse_caps(b: &[u8; 136]) -> GpuCaps {
    let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let q = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    // 24: has_cached_coherent, 28: priorities, 32: va_start, 40: va_size, 48: gpu_id, 52: gmem_size, 56: gmem_base, 64: chip_id
    GpuCaps { wire: u(0), context_type: u(16), va_start: q(32), va_size: q(40), gpu_id: u(48), chip_id: q(64) }
}

pub struct Bo {
    pub handle: u32,
    pub res: u32,
    pub iova: u64,
    pub size: u64,
    pub map: Map,
}

pub struct Native {
    pub card: Card,
    pub caps: GpuCaps,
    shmem: Map,
    rsp: usize,
    seq: u32,
    next_va: u64,
    queue: u32,
    fence: u32,
}

impl Native {
    pub fn open(card: Card) -> Result<Native, String> {
        let caps = gpu_caps(&card)?;
        if caps.context_type != 1 || caps.wire != 2 {
            return Err(format!("the drm capset is not msm wire format 2: {caps:x?}"));
        }
        step("CONTEXT_INIT drm", vg::context(&card, vg::DRM, 64))?;
        let (h, _) = step("the context's shared memory (blob 0)", vg::blob(&card, vg::MEM_HOST3D, vg::MAPPABLE, SHMEM as u64, 0, &[]))?;
        let shmem = step("mapping the context's shared memory", vg::map(&card, h, SHMEM))?;
        let rsp = shmem.word(4) as usize;
        if !(8..SHMEM / 2).contains(&rsp) {
            return Err(format!("the context's shared memory has a bad header (response offset {rsp}): the host's writes don't reach the guest"));
        }
        let va = caps.va_start.next_multiple_of(1 << 20) + (1 << 24);
        let mut n = Native { card, caps, shmem, rsp, seq: 0, next_va: va, queue: 0, fence: 0 };
        // struct drm_msm_submitqueue {flags, prio, id}
        let out = n.ioctl(msm_iowr(0x0a, 12), &vg::words(&[0, 0, 0]))?;
        n.queue = u32::from_le_bytes(out[8..12].try_into().unwrap());
        Ok(n)
    }

    /// The header of a ccmd: struct vdrm_ccmd_req {cmd, len, seqno, rsp_off}.
    fn header(&mut self, cmd: u32, len: usize) -> [u32; 4] {
        self.seq += 1;
        [cmd, len as u32, self.seq, 0]
    }

    /// Until the host has processed everything sent.
    fn sync(&self) -> Result<(), String> {
        let end = Instant::now() + Duration::from_secs(2);
        while (self.shmem.word(0).wrapping_sub(self.seq) as i32) < 0 {
            if Instant::now() > end {
                return Err(format!("the host processed command {} of {} in 2 s", self.shmem.word(0), self.seq));
            }
            std::thread::sleep(Duration::from_micros(100));
        }
        Ok(())
    }

    /// Errors of commands that have no answer (struct msm_shmem.async_error).
    fn async_error(&self) -> u32 {
        if self.rsp > 8 { self.shmem.word(8) } else { 0 }
    }

    fn ioctl(&mut self, req: u32, arg: &[u8]) -> Result<Vec<u8>, String> {
        let len = 20 + arg.len();
        let mut m = vg::words(&self.header(IOCTL_SIMPLE, len));
        m.extend(req.to_le_bytes());
        m.extend(arg);
        // the renderer checks the answer's size against the room the guest gives (vdrm_ccmd_rsp.len)
        let room = (8 + arg.len()).next_multiple_of(8);
        self.shmem.bytes_mut()[self.rsp..][..4].copy_from_slice(&(room as u32).to_le_bytes());
        step(format!("EXECBUFFER of ioctl {req:#x}"), vg::exec(&self.card, &m, Some(0), &[], None))?;
        self.sync()?;
        let ret = self.shmem.word(self.rsp + 4) as i32;
        if ret != 0 {
            return Err(format!("the host's ioctl {req:#x}: {ret}"));
        }
        Ok(self.shmem.bytes()[self.rsp + 8..][..arg.len()].to_vec())
    }

    /// The host GPU's own counter (19.2 MHz).
    pub fn timestamp(&mut self) -> Result<u64, String> {
        // struct drm_msm_param {pipe, param, value, len, pad}
        let out = self.ioctl(msm_iowr(0, 24), &vg::words(&[0x10, 5, 0, 0, 0, 0]))?;
        Ok(u64::from_le_bytes(out[8..16].try_into().unwrap()))
    }

    pub fn bo(&mut self, size: u64, scanout: bool) -> Result<Bo, String> {
        static ID: AtomicU32 = AtomicU32::new(1);
        let (id, size) = (ID.fetch_add(1, Ordering::Relaxed), size.next_multiple_of(4096));
        let iova = self.next_va;
        if iova + size > self.caps.va_start + self.caps.va_size {
            return Err("out of GPU address space".into());
        }
        self.next_va = (iova + size).next_multiple_of(1 << 20);
        // struct msm_ccmd_gem_new_req {hdr, iova, size, flags, blob_id}; flags: write-combined, scanout
        let mut m = vg::words(&self.header(GEM_NEW, 40));
        m.extend(iova.to_le_bytes());
        m.extend(size.to_le_bytes());
        m.extend(vg::words(&[0x20000 | scanout as u32, id]));
        let flags = vg::MAPPABLE | if scanout { vg::SHAREABLE } else { 0 };
        let (handle, res) = step(format!("a {size} byte native buffer (scanout {scanout})"), vg::blob(&self.card, vg::MEM_HOST3D, flags, size, id as u64, &m))?;
        let map = step("mapping a native buffer", vg::map(&self.card, handle, size as usize))?;
        Ok(Bo { handle, res, iova, size, map })
    }

    /// Run a command stream; its completion as a fence fd. `bos`: the buffers it uses beside `cs`.
    pub fn submit(&mut self, cs: &Bo, words: usize, bos: &[&Bo], after: Option<&OwnedFd>) -> Result<OwnedFd, String> {
        self.fence += 1;
        let all: Vec<&Bo> = std::iter::once(cs).chain(bos.iter().copied()).collect();
        let len = 36 + 16 * all.len() + 32;
        let mut m = vg::words(&self.header(GEM_SUBMIT, len));
        // flags (pipe 3D0, no implicit sync), queue_id, nr_bos, nr_cmds, fence
        m.extend(vg::words(&[0x8000_0010, self.queue, all.len() as u32, 1, self.fence]));
        for b in &all {
            // struct drm_msm_gem_submit_bo {flags read|write, handle (a guest resource id here), presumed}
            m.extend(vg::words(&[3, b.res, 0, 0]));
        }
        // struct drm_msm_gem_submit_cmd {type buf, submit_idx, submit_offset, size, pad, nr_relocs, relocs}
        m.extend(vg::words(&[1, 0, 0, words as u32 * 4, 0, 0, 0, 0]));
        let e = self.async_error();
        // ring 1: the submitqueue's timeline (its priority 0, plus 1)
        let f = step("EXECBUFFER of a GPU submit", vg::exec(&self.card, &m, Some(1), &[], after))?;
        self.sync()?;
        if self.async_error() != e {
            return Err("the host refused the GPU submit (msm_shmem.async_error rose)".into());
        }
        Ok(f)
    }
}

/// Wait for a fence.
pub fn finish(f: &OwnedFd) -> Result<(), String> {
    match readable(f, 2000) {
        Ok(true) => Ok(()),
        Ok(false) => Err("the fence did not signal in 2 s".into()),
        Err(e) => Err(format!("the fence: {e}")),
    }
}

// ------------------------------------------------------------------ the command stream (PM4)

fn odd_parity(mut v: u32) -> u32 {
    v ^= v >> 16;
    v ^= v >> 8;
    v ^= v >> 4;
    (!0x6996u32 >> (v & 0xf)) & 1
}

/// Write registers from `reg` on.
fn pkt4(cs: &mut Vec<u32>, reg: u32, v: &[u32]) {
    let n = v.len() as u32;
    cs.push(4 << 28 | n | odd_parity(n) << 7 | reg << 8 | odd_parity(reg) << 27);
    cs.extend(v);
}

fn pkt7(cs: &mut Vec<u32>, op: u32, v: &[u32]) {
    let n = v.len() as u32;
    cs.push(7 << 28 | n | odd_parity(n) << 15 | op << 16 | odd_parity(op) << 23);
    cs.extend(v);
}

const WAIT_FOR_IDLE: u32 = 0x26;
const EVENT_WRITE: u32 = 0x46;
const SET_MARKER: u32 = 0x65;
const BLIT: u32 = 0x2c;

pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub rgb: [u8; 3],
}

/// The number of colour cache units, which RB_CCU_CNTL needs; None: not an Adreno this stream is written for (a6xx).
fn ccus(gpu_id: u32, chip_id: u64) -> Option<u32> {
    let id = if gpu_id > 0 { gpu_id } else { ((chip_id >> 24 & 0xff) * 100 + (chip_id >> 16 & 0xff) * 10 + (chip_id >> 8 & 0xff)) as u32 };
    match id {
        615..=620 => Some(1),
        630 | 635 | 640 | 643 => Some(2),
        650 => Some(3),
        680 => Some(4),
        _ => None,
    }
}

/// Fill rectangles of a linear XRGB8888 image (memory: B G R X) at `dst`, then write `value` to `done`. (The word after
/// it is the colour cache's flush's.)
pub fn fill(caps: &GpuCaps, dst: u64, stride: u32, rects: &[Rect], done: u64, value: u32) -> Result<Vec<u32>, String> {
    let n = ccus(caps.gpu_id, caps.chip_id).ok_or_else(|| format!("no 2D command stream for this GPU (id {}, chip {:#x})", caps.gpu_id, caps.chip_id))?;
    if !stride.is_multiple_of(64) || !dst.is_multiple_of(64) {
        return Err(format!("the 2D engine needs 64 byte alignment (stride {stride})"));
    }
    let mut cs = vec![];
    // without bit 30 (TIMESTAMP): with it the GPU writes its clock there, not `v`
    let ts = |cs: &mut Vec<u32>, event: u32, at: u64, v: u32| pkt7(cs, EVENT_WRITE, &[event, at as u32, (at >> 32) as u32, v]);
    pkt7(&mut cs, EVENT_WRITE, &[0x19]); // PC_CCU_INVALIDATE_COLOR
    pkt7(&mut cs, WAIT_FOR_IDLE, &[]);
    pkt4(&mut cs, 0x8e07, &[((n * 0x10000) >> 12) << 23]); // RB_CCU_CNTL: sysmem, the colour cache after the depth cache
    pkt7(&mut cs, SET_MARKER, &[12]); // RM6_BLIT2DSCALE
    // solid colour, FMT6_8_8_8_8_UNORM, every channel, R2D_UNORM8
    let cntl = 1 << 7 | 0x30 << 8 | 0xf << 20;
    pkt4(&mut cs, 0x8c01, &[0]); // RB_A2D_PIXEL_CNTL
    pkt4(&mut cs, 0x8c00, &[cntl]); // RB_A2D_BLT_CNTL
    pkt4(&mut cs, 0x8400, &[cntl]); // GRAS_A2D_BLT_CNTL
    pkt4(&mut cs, 0xacc0, &[0x30 << 3 | 0xf << 12]); // SP_A2D_OUTPUT_INFO
    // RB_A2D_DEST_BUFFER_INFO (linear, swap WXYZ = BGRA), _BASE, _PITCH
    pkt4(&mut cs, 0x8c17, &[0x30 | 1 << 10, dst as u32, (dst >> 32) as u32, stride >> 6]);
    // the Adreno 630's blits need another RB_DBG_ECO_CNTL
    let eco = caps.gpu_id == 630;
    if eco {
        pkt7(&mut cs, WAIT_FOR_IDLE, &[]);
        pkt4(&mut cs, 0x8e04, &[0x0510_0000]);
    }
    for r in rects {
        pkt4(&mut cs, 0x8c2c, &[r.rgb[0] as u32, r.rgb[1] as u32, r.rgb[2] as u32, 255]); // RB_A2D_CLEAR_COLOR
        pkt4(&mut cs, 0x8405, &[r.x | r.y << 16, (r.x + r.w - 1) | (r.y + r.h - 1) << 16]); // GRAS_A2D_DEST_TL, _BR
        pkt7(&mut cs, EVENT_WRITE, &[0x3f]); // DEBUG_LABEL
        pkt7(&mut cs, WAIT_FOR_IDLE, &[]); // some a6xx need it before each blit
        pkt7(&mut cs, BLIT, &[3]); // BLIT_OP_SCALE
    }
    if eco {
        pkt7(&mut cs, WAIT_FOR_IDLE, &[]);
        pkt4(&mut cs, 0x8e04, &[0x0410_0000]);
    }
    ts(&mut cs, 0x1d, done + 4, 0); // PC_CCU_FLUSH_COLOR_TS
    ts(&mut cs, 0x04, done, value); // CACHE_FLUSH_TS
    pkt7(&mut cs, WAIT_FOR_IDLE, &[]);
    Ok(cs)
}

/// The test picture as rectangles, a cell each.
pub fn cells(w: u32, h: u32, token: u64) -> Vec<Rect> {
    let c = pattern::CELL;
    (0..h).step_by(c as usize)
        .flat_map(|y| (0..w).step_by(c as usize).map(move |x| Rect { x, y, w: c.min(w - x), h: c.min(h - y), rgb: pattern::rgb(x, y, w, h, token) }))
        .collect()
}

impl Native {
    /// Draw rectangles into `dst` with the GPU: the fence, and the stream's buffer, whose [`Native::done_word`] is
    /// `value` once it is done.
    pub fn draw(&mut self, dst: &Bo, stride: u32, rects: &[Rect], value: u32, after: Option<&OwnedFd>) -> Result<(OwnedFd, Bo), String> {
        let words = fill(&self.caps, dst.iova, stride, rects, 0, value)?.len();
        let mut cs = self.bo(words as u64 * 4 + 4096, false)?;
        let at = cs.size - 64;
        let w = fill(&self.caps, dst.iova, stride, rects, cs.iova + at, value)?;
        cs.map.bytes_mut()[..w.len() * 4].copy_from_slice(&vg::words(&w));
        cs.map.bytes_mut()[at as usize..][..4].fill(0);
        let f = self.submit(&cs, w.len(), &[dst], after)?;
        Ok((f, cs))
    }

    pub fn done_word(cs: &Bo) -> u32 {
        cs.map.word(cs.size as usize - 64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A630: GpuCaps = GpuCaps { wire: 2, context_type: 1, va_start: 0x1_0000_0000, va_size: 1 << 32, gpu_id: 630, chip_id: 0x0603_0002 };

    #[test]
    fn packets_have_odd_parity() {
        let p = |op, n: usize| {
            let mut v = vec![];
            pkt7(&mut v, op, &vec![0; n]);
            v[0]
        };
        // CP_WAIT_FOR_IDLE, CP_SET_MARKER, CP_BLIT, CP_EVENT_WRITE with 1 and 4 words, as Mesa's pm4_pkt7_hdr makes them
        assert_eq!([p(0x26, 0), p(0x65, 1), p(0x2c, 1), p(0x46, 1), p(0x46, 4)], [0x7026_8000, 0x70e5_0001, 0x702c_0001, 0x7046_0001, 0x7046_0004]);
        for r in [0x8e07, 0x8c01, 0x8c17, 0xacc0] {
            let mut v = vec![];
            pkt4(&mut v, r, &[0]);
            assert_eq!((v[0] >> 8 & 0x3ffff, v[0] & 0x7f, v[0] >> 28), (r, 1, 4));
            assert_eq!((v[0] >> 8 & 0xf_ffff).count_ones() % 2, 1);
        }
    }

    #[test]
    fn stream_for_the_panel() {
        let cs = fill(&A630, 0x1_0100_0000, 4352, &cells(1080, 2160, 7), 0x1_0200_0000, 9).unwrap();
        assert!(cs.contains(&0x1000_0000)); // RB_CCU_CNTL of 2 units in sysmem mode
        assert_eq!(cs.iter().filter(|w| **w == 0x702c_0001).count(), 45 * 90);
        assert!(fill(&A630, 0x1_0100_0000, 4328, &[], 0, 0).is_err());
        assert!(fill(&GpuCaps { gpu_id: 0, chip_id: 0x4305_0a01, ..A630 }, 0, 64, &[], 0, 0).unwrap_err().contains("no 2D"));
    }

    #[test]
    fn capset_layout() {
        let mut b = [0u8; 136];
        b[0] = 2;
        b[16] = 1;
        b[36] = 1; // va_start = 1 << 32
        b[48..52].copy_from_slice(&630u32.to_le_bytes());
        b[64..72].copy_from_slice(&0x0603_0002u64.to_le_bytes());
        let c = parse_caps(&b);
        assert_eq!((c.wire, c.context_type, c.va_start, c.gpu_id, c.chip_id), (2, 1, 1 << 32, 630, 0x0603_0002));
    }
}
