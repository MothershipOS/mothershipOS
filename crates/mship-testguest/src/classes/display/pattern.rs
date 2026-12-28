//! The test picture: every 24 px cell has its own colour (from a random token), the corners are red, green, blue and
//! white. Any shift, skew, swapped channel or older frame differs from it somewhere. Drawn by the guest, checked by the
//! host: both sides compile this file (mship-handle-test includes it by path).
#![allow(dead_code)]

pub const CELL: u32 = 24;

/// Corner box size (a multiple of CELL).
pub fn corner(w: u32, h: u32) -> u32 {
    (w.min(h) / 8 / CELL).max(1) * CELL
}

/// Colour of the pixel at (x, y) of a w x h picture.
pub fn rgb(x: u32, y: u32, w: u32, h: u32, token: u64) -> [u8; 3] {
    let c = corner(w, h);
    // boxes start on the cell grid, so a cell has one colour
    let (r, b) = (x >= (w.saturating_sub(c)).next_multiple_of(CELL), y >= (h.saturating_sub(c)).next_multiple_of(CELL));
    let (l, t) = (x < c, y < c);
    match (l, r, t, b) {
        (true, _, true, _) => return [255, 0, 0],
        (_, true, true, _) => return [0, 255, 0],
        (true, _, _, true) => return [0, 0, 255],
        (_, true, _, true) => return [255, 255, 255],
        _ => {}
    }
    // splitmix64 of the cell
    let mut z = token ^ ((x / CELL) as u64) << 40 ^ ((y / CELL) as u64) << 8;
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    // never black: a dark panel can't pass by chance
    [z as u8 | 0x20, (z >> 8) as u8 | 0x20, (z >> 16) as u8 | 0x20]
}

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

pub fn fourcc_name(f: u32) -> String {
    f.to_le_bytes().iter().map(|b| if b.is_ascii_graphic() { *b as char } else { ' ' }).collect::<String>().trim_end().into()
}

/// Bytes per pixel of the packed RGB formats we can write and read; None: not one of them.
pub fn bpp(format: u32) -> Option<u32> {
    match &format.to_le_bytes() {
        b"XR24" | b"AR24" | b"XB24" | b"AB24" | b"BX24" | b"BA24" | b"RX24" | b"RA24" | b"XR30" | b"AR30" => Some(4),
        b"RG16" => Some(2),
        _ => None,
    }
}

/// A pixel's little-endian bytes in memory (the first bpp of them), alpha opaque.
pub fn encode(format: u32, [r, g, b]: [u8; 3]) -> [u8; 4] {
    match &format.to_le_bytes() {
        b"XB24" | b"AB24" => [r, g, b, 255],
        b"BX24" | b"BA24" => [255, r, g, b],
        b"RX24" | b"RA24" => [255, b, g, r],
        b"RG16" => {
            let v = (r as u16 >> 3) << 11 | (g as u16 >> 2) << 5 | b as u16 >> 3;
            [v as u8, (v >> 8) as u8, 0, 0]
        }
        b"XR30" | b"AR30" => {
            let up = |c: u8| (c as u32) << 2 | c as u32 >> 6;
            (3 << 30 | up(r) << 20 | up(g) << 10 | up(b)).to_le_bytes()
        }
        _ => [b, g, r, 255],
    }
}

pub fn decode(format: u32, p: &[u8]) -> [u8; 3] {
    match &format.to_le_bytes() {
        b"XB24" | b"AB24" => [p[0], p[1], p[2]],
        b"BX24" | b"BA24" => [p[1], p[2], p[3]],
        b"RX24" | b"RA24" => [p[3], p[2], p[1]],
        b"RG16" => {
            let v = u16::from_le_bytes([p[0], p[1]]);
            let (r, g, b) = ((v >> 11) as u8, (v >> 5 & 63) as u8, (v & 31) as u8);
            [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
        }
        b"XR30" | b"AR30" => {
            let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            [(v >> 22) as u8, (v >> 12) as u8, (v >> 2) as u8]
        }
        _ => [p[2], p[1], p[0]],
    }
}

/// Draw the picture into `buf` (rows `stride` bytes apart). Rows are written whole: the memory may be write-combined.
pub fn draw(buf: &mut [u8], w: u32, h: u32, stride: usize, format: u32, token: u64) {
    let n = bpp(format).unwrap_or(4) as usize;
    let mut row = vec![0u8; w as usize * n];
    for y in 0..h {
        if y % CELL == 0 {
            for x in 0..w {
                row[x as usize * n..][..n].copy_from_slice(&encode(format, rgb(x, y, w, h, token))[..n]);
            }
        }
        buf[y as usize * stride..][..row.len()].copy_from_slice(&row);
    }
}
