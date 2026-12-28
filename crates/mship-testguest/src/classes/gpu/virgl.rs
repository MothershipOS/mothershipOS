//! The virgl context without Mesa: a 2D resource of the host's GL, cleared by a VIRGL_CCMD_CLEAR (Mesa's
//! virgl_protocol.h) and read back.

use super::virtgpu::{self as vg, step};
use crate::classes::display::drm::{Card, Map, iowr};

pub struct Texture {
    pub handle: u32,
    pub res: u32,
    pub w: u32,
    pub h: u32,
    pub map: Map,
}

/// The file's virgl context, of the newer of the offered capsets.
pub fn context(c: &Card) -> Result<(), String> {
    let id = if vg::capsets(c) >> vg::VIRGL2 & 1 == 1 { vg::VIRGL2 } else { vg::VIRGL };
    step("CONTEXT_INIT virgl", vg::context(c, id, 0))
}

/// The host's GL renderer (virgl_caps_v2.renderer).
pub fn renderer(c: &Card) -> Result<String, String> {
    let mut b = [0u8; 1408];
    step("GET_CAPS of virgl2", vg::caps(c, vg::VIRGL2, &mut b))?;
    Ok(String::from_utf8_lossy(b[696..760].split(|x| *x == 0).next().unwrap_or(&[])).into())
}

impl Texture {
    /// XRGB8888, a render target the display can show.
    pub fn new(c: &Card, w: u32, h: u32) -> Result<Texture, String> {
        // PIPE_TEXTURE_2D, VIRGL_FORMAT_B8G8R8X8_UNORM, bind RENDER_TARGET | SCANOUT
        let size = w * h * 4;
        let mut r = vg::Create { target: 2, format: 2, bind: 1 << 1 | 1 << 18, w, h, depth: 1, array: 1, size, ..Default::default() };
        step(format!("RESOURCE_CREATE {w}x{h}"), iowr(c, 0x44, &mut r))?;
        let map = step("mapping a 2D resource", vg::map(c, r.handle, size as usize))?;
        Ok(Texture { handle: r.handle, res: r.res, w, h, map })
    }

    fn whole(&self) -> vg::Transfer {
        vg::Transfer { handle: self.handle, w: self.w, h: self.h, d: 1, ..Default::default() }
    }

    pub fn upload(&self, c: &Card) -> Result<(), String> {
        step("TRANSFER_TO_HOST", iowr(c, 0x47, &mut self.whole()))?;
        step("waiting for the upload", vg::wait(c, self.handle))
    }

    pub fn read_back(&self, c: &Card) -> Result<(), String> {
        step("TRANSFER_FROM_HOST", iowr(c, 0x46, &mut self.whole()))?;
        step("waiting for the read-back", vg::wait(c, self.handle))
    }

    pub fn clear(&self, c: &Card, rgb: [u8; 3]) -> Result<(), String> {
        let f = |v: u8| (v as f32 / 255.0).to_bits();
        let cmd = clear_commands(self.res, [f(rgb[0]), f(rgb[1]), f(rgb[2]), 1f32.to_bits()]);
        let fence = step("EXECBUFFER of a virgl clear", vg::exec(c, &vg::words(&cmd), None, &[self.handle], None))?;
        super::native::finish(&fence)
    }
}

fn clear_commands(res: u32, color: [u32; 4]) -> Vec<u32> {
    let cmd = |c: u32, obj: u32, len: u32| c | obj << 8 | len << 16;
    let mut v = vec![
        cmd(29, 0, 1), 1, // CREATE_SUB_CTX
        cmd(28, 0, 1), 1, // SET_SUB_CTX
        cmd(1, 8, 5), 1, res, 2, 0, 0, // CREATE_OBJECT surface 1: resource, format, level, layers
        cmd(5, 0, 3), 1, 0, 1, // SET_FRAMEBUFFER_STATE: 1 colour buffer, no depth, surface 1
        cmd(7, 0, 8), 1 << 2, // CLEAR colour 0
    ];
    v.extend(color);
    v.extend([0, 0x3ff0_0000, 0]); // depth 1.0 (a double), stencil 0
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn commands_have_their_lengths() {
        let v = super::clear_commands(5, [0; 4]);
        let (mut i, mut seen) = (0, vec![]);
        while i < v.len() {
            seen.push(v[i] & 0xff);
            i += 1 + (v[i] >> 16) as usize;
        }
        assert_eq!((i, seen), (v.len(), vec![29, 28, 1, 5, 7]));
    }
}
