//! One frame format on every way: phone to PC (TCP), PC to page (WebSocket, several frames per message), and the log file.
//!
//! ```text
//! 0  u32  bytes after this header        little-endian throughout
//! 4  u8   kind
//! 5  u8   flags (0)
//! 6  u16  source: index into the hello's `sources` (AUDIO, BINS, SPECTRUM) or `signals` (VALUES), else 0
//! 8  i64  time, ns of the phone's CLOCK_MONOTONIC: of the first sample, or when it was read
//! 16      payload
//! ```
//!
//! | kind | payload |
//! |---|---|
//! | HELLO | JSON: `version`, `phone`, `real_ns` (wall clock at the time), `sources`, `signals`; always the first frame |
//! | AUDIO | f32, channels interleaved |
//! | VALUES | f32, one per series of the signal; NaN: not known |
//! | STATE | JSON: `key`, `value` (text or number): holds until the next one of the same key |
//! | EVENT | JSON: `type`, `level` ("info", "warning", "error"), `text` |
//! | GRAPH | JSON: `nodes`, `links`: all of PipeWire's audio at this time |
//! | STATS | JSON: what the phone's program did and dropped |
//! | COMMAND | JSON, to the phone |
//! | PING, PONG | 8 bytes, sent back as they are |
//! | BINS | PC to page: f32 min, max, rms per channel, then the next millisecond |
//! | SPECTRUM | PC to page: per channel [`BANDS`] bytes, [`band_db`], over the 85 ms that end at the time |

use std::io::{Read, Write};

use anyhow::{Result, ensure};

pub const VERSION: u32 = 1;
pub const HEAD: usize = 16;
/// Longer than any frame gets.
pub const MOST: usize = 4 << 20;

pub const HELLO: u8 = 0;
pub const AUDIO: u8 = 1;
pub const VALUES: u8 = 2;
pub const STATE: u8 = 3;
pub const EVENT: u8 = 4;
pub const GRAPH: u8 = 5;
pub const STATS: u8 = 6;
pub const COMMAND: u8 = 16;
pub const PING: u8 = 17;
pub const PONG: u8 = 18;
pub const BINS: u8 = 32;
pub const SPECTRUM: u8 = 33;

/// Bands of a spectrum, evenly over the octaves from [`LOW_HZ`] to [`HIGH_HZ`].
pub const BANDS: usize = 240;
pub const LOW_HZ: f64 = 20.0;
pub const HIGH_HZ: f64 = 24_000.0;

/// dB of full scale (a full-scale sine: 0) of a spectrum's byte.
pub fn band_db(b: u8) -> f32 {
    f32::from(b) * 0.6 - 140.0
}

pub fn db_band(db: f32) -> u8 {
    ((db + 140.0) / 0.6).round().clamp(0.0, 255.0) as u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub kind: u8,
    pub source: u16,
    pub t: i64,
}

pub fn frame(kind: u8, source: usize, t: i64, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEAD + payload.len());
    v.extend((payload.len() as u32).to_le_bytes());
    v.extend([kind, 0]);
    v.extend((source as u16).to_le_bytes());
    v.extend(t.to_le_bytes());
    v.extend(payload);
    v
}

pub fn json(kind: u8, t: i64, v: &serde_json::Value) -> Vec<u8> {
    frame(kind, 0, t, v.to_string().as_bytes())
}

pub fn floats(kind: u8, source: usize, t: i64, v: &[f32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(v.len() * 4);
    v.iter().for_each(|x| b.extend(x.to_le_bytes()));
    frame(kind, source, t, &b)
}

pub fn to_floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

pub fn read(r: &mut impl Read) -> Result<(Head, Vec<u8>)> {
    let mut h = [0u8; HEAD];
    r.read_exact(&mut h)?;
    let n = u32::from_le_bytes(h[..4].try_into()?) as usize;
    ensure!(n <= MOST, "a frame of {n} bytes");
    let mut p = vec![0; n];
    r.read_exact(&mut p)?;
    Ok((Head { kind: h[4], source: u16::from_le_bytes([h[6], h[7]]), t: i64::from_le_bytes(h[8..].try_into()?) }, p))
}

pub fn send(w: &mut impl Write, kind: u8, t: i64, payload: &[u8]) -> std::io::Result<()> {
    w.write_all(&frame(kind, 0, t, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let f = floats(AUDIO, 3, -5, &[0.5, f32::MAX]);
        assert_eq!((f.len(), f[0], f[4], f[6]), (24, 8, 1, 3));
        let (h, p) = read(&mut &f[..]).unwrap();
        assert_eq!((h, to_floats(&p)), (Head { kind: AUDIO, source: 3, t: -5 }, vec![0.5, f32::MAX]));
        assert!(read(&mut &[255u8; 20][..]).is_err(), "a length out of the blue");
        assert!((band_db(db_band(-31.0)) + 31.0).abs() < 0.31 && db_band(-500.0) == 0 && db_band(99.0) == 255);
    }
}
