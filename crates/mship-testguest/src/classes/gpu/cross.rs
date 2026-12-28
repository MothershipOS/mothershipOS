//! The cross-domain context without minigbm: the host's gralloc allocates, the guest learns the exact layout
//! (rutabaga's cross_domain_protocol.rs).

use super::virtgpu::{self as vg, step};
use crate::classes::display::drm::{Card, Map};

/// GBM-style use flags of the request
pub const SCANOUT: u32 = 1;
pub const RENDERING: u32 = 1 << 2;
pub const LINEAR: u32 = 1 << 4;

pub struct Cross {
    pub card: Card,
    ring: Map,
    ring_handle: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub stride: u32,
    pub offset: u32,
    pub modifier: u64,
    pub size: u64,
    pub blob_id: u32,
}

impl Cross {
    pub fn open(card: Card) -> Result<Cross, String> {
        step("CONTEXT_INIT cross-domain", vg::context(&card, vg::CROSS_DOMAIN, 2))?;
        let (h, res) = step("the cross-domain ring", vg::blob(&card, vg::MEM_GUEST, vg::MAPPABLE, 4096, 0, &[]))?;
        let ring = step("mapping the cross-domain ring", vg::map(&card, h, 4096))?;
        let c = Cross { card, ring, ring_handle: h };
        // CrossDomainInitV1: {cmd 1, ring_idx 0, cmd_size 20}, pad, query ring, channel ring, no channel
        c.send(&[1 | 20 << 16, 0, res, res, 0])?;
        Ok(c)
    }

    fn send(&self, w: &[u32]) -> Result<(), String> {
        let f = step("EXECBUFFER of a cross-domain command", vg::exec(&self.card, &vg::words(w), Some(0), &[self.ring_handle], None))?;
        super::native::finish(&f).map_err(|e| format!("cross-domain: {e}"))
    }

    pub fn layout(&mut self, w: u32, h: u32, format: u32, flags: u32) -> Result<Layout, String> {
        self.ring.bytes_mut()[..64].fill(0);
        self.send(&[2 | 24 << 16, 0, w, h, format, flags])?;
        let r = parse(&self.ring.bytes()[..64]);
        if r.size == 0 || r.stride == 0 {
            return Err(format!("the host's gralloc gave no layout for {w}x{h} (crosvm's log names the reason)"));
        }
        Ok(r)
    }

    /// The buffer of a layout: handle, resource, mapping.
    pub fn buffer(&self, l: &Layout) -> Result<(u32, u32, Map), String> {
        let (h, res) = step(format!("the blob of a cross-domain buffer ({} bytes)", l.size), vg::blob(&self.card, vg::MEM_HOST3D, vg::MAPPABLE | vg::SHAREABLE, l.size, l.blob_id as u64, &[]))?;
        Ok((h, res, step("mapping a cross-domain buffer", vg::map(&self.card, h, l.size as usize))?))
    }
}

/// CrossDomainImageRequirements: strides[4], offsets[4], modifier, size, blob_id, map_info, ...
fn parse(b: &[u8]) -> Layout {
    let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let q = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    Layout { stride: u(0), offset: u(16), modifier: q(32), size: q(40), blob_id: u(48) }
}
