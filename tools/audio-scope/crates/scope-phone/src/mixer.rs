//! The sound card's numbers through its control device: read once, then whenever the kernel says that one changed.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::{Config, Control};
use crate::out::Out;

const fn iowr(nr: u8, size: usize) -> libc::c_ulong {
    (3 << 30) | ((size as libc::c_ulong) << 16) | ((b'U' as libc::c_ulong) << 8) | nr as libc::c_ulong
}

/// struct snd_ctl_elem_value: an id of 64 bytes, a flag, then the values.
const VALUE: usize = 1224;

fn read(f: &File, name: &str) -> std::io::Result<i64> {
    let mut b = [0u64; VALUE / 8];
    // SAFETY: any byte of a u64 is a valid u8, and the length is the array's
    let raw = unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr().cast::<u8>(), VALUE) };
    raw[4..8].copy_from_slice(&2u32.to_ne_bytes()); // iface: mixer
    let n = name.len().min(43);
    raw[16..16 + n].copy_from_slice(&name.as_bytes()[..n]);
    // SAFETY: the buffer has the size the request names
    if unsafe { libc::ioctl(f.as_raw_fd(), iowr(0x12, VALUE) as _, b.as_mut_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(b[9] as i64)
}

fn open(card: u32) -> Result<File> {
    let f = File::open(format!("/dev/snd/controlC{card}")).context("the sound card")?;
    let mut on = 1i32;
    // SAFETY: an int, as the request wants
    anyhow::ensure!(unsafe { libc::ioctl(f.as_raw_fd(), iowr(0x16, 4) as _, &mut on) } == 0, "no news from the sound card");
    Ok(f)
}

pub fn watch(c: &Config, out: &Out) {
    if c.controls.is_empty() {
        return;
    }
    let card = |k: &Control| k.card.unwrap_or(c.card);
    let mut cards: Vec<u32> = c.controls.iter().map(card).collect();
    cards.sort_unstable();
    cards.dedup();
    std::thread::scope(|s| {
        for n in cards {
            let of: Vec<&Control> = c.controls.iter().filter(|k| card(k) == n).collect();
            s.spawn(move || while !out.over() {
                if let Err(e) = once(n, &of, out) {
                    out.state("mixer", format!("card {n}: {e:#}"));
                }
                out.sleep(Duration::from_secs(2));
            });
        }
    });
}

fn once(card: u32, controls: &[&Control], out: &Out) -> Result<()> {
    let mut f = open(card)?;
    let mut last = vec![f64::NAN; controls.len()];
    let mut news = true;
    out.state("mixer", "on");
    while !out.over() {
        if news {
            for (k, last) in controls.iter().zip(&mut last) {
                match read(&f, &k.name) {
                    Ok(v) => {
                        let v = v as f64 * k.step + k.add;
                        if v != *last {
                            out.state(&format!("gain:{}:{}", k.of, k.label), v);
                            *last = v;
                        }
                    }
                    Err(e) if e.raw_os_error() == Some(libc::ENOENT) => (),
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd
        news = unsafe { libc::poll(&mut p, 1, 200) } > 0;
        if news {
            // which one it was doesn't matter: there are few
            let mut b = [0u8; 72 * 16];
            anyhow::ensure!(f.read(&mut b)? > 0, "the sound card is gone");
        }
    }
    Ok(())
}

/// One volume the card has, for the first description of a phone.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub name: String,
    /// "dB" if the driver says how its numbers become dB, else "steps"
    pub unit: &'static str,
    pub step: f64,
    pub add: f64,
    pub range: [f64; 2],
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The card's volumes: whole numbers named "... Volume", without those that would have to be asked from the hardware each time.
pub fn volumes(card: u32) -> Result<Vec<Found>> {
    let f = File::open(format!("/dev/snd/controlC{card}")).context("the sound card")?;
    let ask = |nr: u8, size: usize, b: *mut libc::c_void| {
        // SAFETY: every caller gives a buffer of at least the size in the request
        if unsafe { libc::ioctl(f.as_raw_fd(), iowr(nr, size) as _, b) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    };
    // struct snd_ctl_elem_list: offset, space, used, count, a pointer to ids of 64 bytes
    let mut list = [0u64; 10];
    ask(0x10, 80, list.as_mut_ptr().cast())?;
    let count = (list[1] >> 32) as usize;
    let mut ids = vec![0u64; count * 8];
    list = [0; 10];
    list[0] = (count as u64) << 32;
    list[2] = ids.as_mut_ptr() as u64;
    ask(0x10, 80, list.as_mut_ptr().cast())?;
    let used = (list[1] as u32 as usize).min(count);
    let mut all: Vec<Found> = vec![];
    for id in ids.as_chunks::<8>().0.iter().take(used) {
        // struct snd_ctl_elem_info: the id, type, access, count, owner, then min, max and step
        let mut info = [0u64; 34];
        info[..8].copy_from_slice(id);
        if ask(0x11, 272, info.as_mut_ptr().cast()).is_err() {
            continue;
        }
        let b: Vec<u8> = info.iter().flat_map(|x| x.to_ne_bytes()).collect();
        let name = String::from_utf8_lossy(&b[16..60]).trim_end_matches('\0').to_string();
        let (iface, index, kind, access) = (word(&b, 4), word(&b, 60), word(&b, 64), word(&b, 68));
        let (min, max) = (info[10] as i64, info[11] as i64);
        // mixer, the first of its name, an integer; readable, not volatile, not switched off
        if iface != 2 || index != 0 || kind != 2 || access & 0x105 != 1 || !name.contains("Volume") || min >= max || all.iter().any(|a| a.name == name) {
            continue;
        }
        let mut tlv = [0u32; 66];
        (tlv[0], tlv[1]) = (word(&b, 0), 256);
        let db = (access & 0x10 != 0 && ask(0x1a, 8, tlv.as_mut_ptr().cast()).is_ok()).then(|| decibel(&tlv[2..], min, max)).flatten();
        all.push(match db {
            Some((step, add)) => Found { name, unit: "dB", step, add, range: [min as f64 * step + add, max as f64 * step + add] },
            None => Found { name, unit: "steps", step: 1.0, add: 0.0, range: [min as f64, max as f64] },
        });
    }
    Ok(all)
}

/// The driver's own scale: what to multiply with, what to add.
fn decibel(t: &[u32], min: i64, max: i64) -> Option<(f64, f64)> {
    let whole = |x: f64| (x * 1e6).round() / 1e6;
    let low = f64::from(*t.get(2)? as i32) / 100.0;
    let step = match t[0] {
        // a list of scales: the first
        0 => return decibel(&t[2..], min, max),
        1 => f64::from(t[3] & 0xffff) / 100.0,
        4 | 5 => (f64::from(t[3] as i32) / 100.0 - low) / (max - min) as f64,
        _ => return None,
    };
    (step > 0.0).then(|| (whole(step), whole(low - min as f64 * step)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drivers_scale() {
        let low = -8400i32 as u32;
        assert_eq!(decibel(&[1, 8, low, 100, 0], 0, 124), Some((1.0, -84.0)));
        assert_eq!(decibel(&[4, 8, 0, 1500, 0], 0, 15), Some((1.0, 0.0)));
        assert_eq!(decibel(&[0, 16, 1, 8, low, 0x1_0032, 0], 4, 124), Some((0.5, -86.0)), "in a list, with a mute at the end");
        assert_eq!(decibel(&[2, 8, 0, 1, 0], 0, 15), None, "a linear one");
    }
}
