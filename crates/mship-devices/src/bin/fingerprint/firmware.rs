//! The secure world's programs for the reader, taken from the phone's own stock partitions into RAM before the driver
//! asks for them (`mship-fingerprint firmware`, run by the port's unit that loads the driver). They are signed for this
//! phone and proprietary, so no image has them. The port says in fingerprint.json `firmware` where each lies:
//! `{"<name>.mbn": {"partition": "x"}}` the whole partition; `{"<name>.mdt": {"partition": "x"}}` the signed ELF in it,
//! split as Qualcomm's loader wants it (.mdt: headers and hashes; .bNN: one segment each); with `"file": "a/b.mdt"` a
//! split image out of the partition's file system. Partitions are only ever read.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use mship_devices::log;
use serde_json::Value;

const DIR: &str = "/run/mothership/firmware";
/// the kernel's own additional folder for firmware, looked into first
const SEARCH: &str = "/sys/module/firmware_class/parameters/path";
/// early in the boot udev may not have named the partitions yet
const WAIT: Duration = Duration::from_secs(20);
/// a partition taken whole is one signed ELF, far smaller than this
const WHOLE_MAX: u64 = 16 << 20;

#[derive(Debug, PartialEq)]
struct Segment {
    offset: usize,
    size: usize,
    /// Qualcomm's segment type (p_flags 24..26): 7 the headers, 2 the signed hashes
    kind: u32,
}

/// The program headers of a little-endian ELF file.
fn segments(b: &[u8]) -> Result<Vec<Segment>, String> {
    let short = || "its ELF headers are cut off".to_string();
    let u16_at = |o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes(x.try_into().unwrap()) as usize).ok_or_else(short);
    let u32_at = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).ok_or_else(short);
    let u64_at = |o: usize| b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()) as usize).ok_or_else(short);
    if b.get(..4) != Some(b"\x7fELF") || b.get(5) != Some(&1) {
        return Err("not a little-endian ELF file".into());
    }
    let wide = match b.get(4) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err("not a 32 or 64 bit ELF file".into()),
    };
    let at = if wide { u64_at(32)? } else { u32_at(28)? as usize };
    let (size, count) = if wide { (u16_at(54)?, u16_at(56)?) } else { (u16_at(42)?, u16_at(44)?) };
    if count < 2 || count > 99 {
        return Err(format!("{count} segments"));
    }
    (0..count).map(|i| {
        let h = i.checked_mul(size).and_then(|o| o.checked_add(at)).filter(|o| *o < b.len()).ok_or_else(short)?;
        let (offset, filesz, flags) = if wide { (u64_at(h + 8)?, u64_at(h + 32)?, u32_at(h + 4)?) }
                                      else { (u32_at(h + 4)? as usize, u32_at(h + 16)? as usize, u32_at(h + 24)?) };
        Ok(Segment { offset, size: filesz, kind: (flags >> 24) & 7 })
    }).collect()
}

/// A signed ELF as Qualcomm's loader takes it: (extension, contents).
fn split(b: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let s = segments(b)?;
    if (s[0].kind, s[1].kind) != (7, 2) {
        return Err("not a signed image (headers, then hashes expected)".into());
    }
    let parts: Vec<&[u8]> = s.iter().map(|p| p.offset.checked_add(p.size).and_then(|e| b.get(p.offset..e)).ok_or("a segment runs past its end"))
        .collect::<Result<_, _>>()?;
    let mut out = vec![("mdt".to_string(), [parts[0], parts[1]].concat())];
    out.extend(parts.iter().enumerate().map(|(i, p)| (format!("b{i:02}"), p.to_vec())));
    Ok(out)
}

/// A split image out of a folder, whole: every part the headers list, with the size they say.
fn collect(mdt: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let read = |p: PathBuf| std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()));
    let head = read(mdt.to_path_buf())?;
    let s = segments(&head)?;
    let mut out = vec![("mdt".to_string(), head)];
    for (i, p) in s.iter().enumerate() {
        let part = read(mdt.with_extension(format!("b{i:02}")))?;
        if part.len() != p.size {
            return Err(format!("{}: part {i} has {} bytes, its headers say {}", mdt.display(), part.len(), p.size));
        }
        out.push((format!("b{i:02}"), part));
    }
    Ok(out)
}

/// How a stock partition is mounted, by its file system's magic. "ro" alone isn't enough for ext4: it still replays its
/// journal then, which writes to a partition that must never change. FAT has none.
fn mount_options(head: &[u8]) -> Result<&'static str, String> {
    if head.get(1080..1082) == Some(&[0x53, 0xef]) {
        Ok("ro,norecovery,noexec,nosuid,nodev")
    } else if head.get(54..57) == Some(b"FAT") || head.get(82..85) == Some(b"FAT") {
        Ok("ro,noexec,nosuid,nodev")
    } else {
        Err("neither ext4 nor FAT".into())
    }
}

/// Name and place of what the port wants, checked.
#[derive(Debug, PartialEq)]
struct Want {
    name: String,
    whole: bool,
    partition: String,
    file: Option<PathBuf>,
}

fn wants(conf: &Value) -> Result<Vec<Want>, String> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let all = conf["firmware"].as_object().ok_or("no \"firmware\"")?;
    all.iter().map(|(k, v)| {
        let bad = || format!("firmware.{k}: \"<name>.mbn\" or \"<name>.mdt\" with a \"partition\" (and a \"file\" for a .mdt in its file system)");
        let (name, ext) = k.rsplit_once('.').ok_or_else(bad)?;
        let partition = v["partition"].as_str().filter(|p| ok(p)).ok_or_else(bad)?;
        let file = match &v["file"] {
            Value::Null => None,
            f => Some(f.as_str().filter(|f| ext == "mdt" && f.ends_with(".mdt") && !f.starts_with('/') && !f.contains("..")).map(PathBuf::from).ok_or_else(bad)?),
        };
        if !ok(name) || !matches!(ext, "mbn" | "mdt") {
            return Err(bad());
        }
        Ok(Want { name: name.into(), whole: ext == "mbn", partition: partition.into(), file })
    }).collect()
}

fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let o = Command::new(cmd).args(args).output().map_err(|e| mship_core::programs::failed(cmd, &e))?;
    if o.status.success() { Ok(()) } else { Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())) }
}

/// The files of one entry.
fn fetch(w: &Want, end: Instant) -> Result<Vec<(String, Vec<u8>)>, String> {
    let dev = format!("/dev/disk/by-partlabel/{}", w.partition);
    while !Path::new(&dev).exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut f = std::fs::File::open(&dev).map_err(|e| format!("{dev}: {e}"))?;
    let Some(file) = &w.file else {
        let size = f.seek(SeekFrom::End(0)).map_err(|e| format!("{dev}: {e}"))?;
        if size > WHOLE_MAX {
            return Err(format!("{dev}: {size} bytes, too large for one image"));
        }
        let mut b = vec![];
        f.rewind().and_then(|_| f.read_to_end(&mut b)).map_err(|e| format!("{dev}: {e}"))?;
        let parts = split(&b).map_err(|e| format!("{dev}: {e}"))?;
        return Ok(if w.whole { vec![("mbn".into(), b)] } else { parts });
    };
    let mut head = [0u8; 2048];
    f.read_exact(&mut head).map_err(|e| format!("{dev}: {e}"))?;
    drop(f);
    let options = mount_options(&head).map_err(|e| format!("{dev}: {e}"))?;
    let at = Path::new(DIR).join(".mnt");
    std::fs::create_dir_all(&at).map_err(|e| format!("{}: {e}", at.display()))?;
    run("mount", &["-o", options, &dev, &at.to_string_lossy()])?;
    let r = collect(&at.join(file));
    run("umount", &[&at.to_string_lossy()])?;
    let _ = std::fs::remove_dir(&at);
    r.map_err(|e| format!("{}: {e}", w.partition))
}

/// All of it or an error: the driver isn't loaded then. (With a part missing the secure world would be left half set up,
/// and the driver can't be loaded twice in a boot.)
pub fn prepare(conf: &Value) -> Result<(), String> {
    let wants = wants(conf)?;
    let other = std::fs::read_to_string(SEARCH).map_err(|e| format!("{SEARCH}: {e}"))?;
    if !matches!(other.trim(), "" | DIR) {
        return Err(format!("{SEARCH} is already {}", other.trim()));
    }
    let end = Instant::now() + WAIT;
    let mut n = 0;
    std::fs::create_dir_all(DIR).map_err(|e| format!("{DIR}: {e}"))?;
    for w in &wants {
        for (ext, data) in fetch(w, end)? {
            let to = format!("{DIR}/{}.{ext}", w.name);
            std::fs::write(&to, data).map_err(|e| format!("{to}: {e}"))?;
            n += 1;
        }
    }
    // no newline: it would be part of the path
    std::fs::write(SEARCH, DIR).map_err(|e| format!("{SEARCH}: {e}"))?;
    log(format!("{n} firmware files from the phone's own partitions in {DIR}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A signed image as the phone has it: headers, hashes, a program, an empty segment; padded as in its partition.
    fn image(wide: bool) -> Vec<u8> {
        let mut b = vec![0u8; 400];
        b[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1 + wide as u8, 1]);
        let (eh, ph) = if wide { (64, 56) } else { (52, 32) };
        let mut put = |o: usize, v: u32, n: usize| b[o..o + n].copy_from_slice(&v.to_le_bytes()[..n]);
        put(if wide { 32 } else { 28 }, eh as u32, 4);
        put(if wide { 54 } else { 42 }, ph as u32, 2);
        put(if wide { 56 } else { 44 }, 4, 2);
        for (i, (off, size, kind)) in [(0u32, 300u32, 7u32), (300, 10, 2), (320, 20, 0), (340, 0, 0)].into_iter().enumerate() {
            let h = eh + i * ph;
            put(h + if wide { 8 } else { 4 }, off, 4);
            put(h + if wide { 32 } else { 16 }, size, 4);
            put(h + if wide { 4 } else { 24 }, kind << 24, 4);
        }
        b[300..310].fill(0xaa);
        b[320..340].fill(0xbb);
        b
    }

    #[test]
    fn a_signed_image_is_split_as_the_loader_wants_it() {
        for wide in [false, true] {
            let b = image(wide);
            let p = split(&b).unwrap();
            assert_eq!(p.iter().map(|x| (x.0.as_str(), x.1.len())).collect::<Vec<_>>(), [("mdt", 310), ("b00", 300), ("b01", 10), ("b02", 20), ("b03", 0)]);
            assert_eq!(p[0].1, [&b[..300], &b[300..310]].concat());
            assert_eq!(p[3].1, vec![0xbb; 20]);
            assert!(split(&b[..330]).unwrap_err().contains("past its end"));
            assert!(split(&b[..100]).is_err());
        }
        assert!(split(&[0; 4096]).is_err());
        let mut unsigned = image(true);
        unsigned[64 + 56 + 7] = 0;
        assert!(split(&unsigned).unwrap_err().contains("not a signed image"));
    }

    #[test]
    fn a_split_image_is_taken_whole_or_not_at_all() {
        let d = std::env::temp_dir().join(format!("mship-fp-fw-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let parts = split(&image(false)).unwrap();
        for (ext, data) in &parts {
            std::fs::write(d.join(format!("app.{ext}")), data).unwrap();
        }
        assert_eq!(collect(&d.join("app.mdt")).unwrap(), parts);
        std::fs::write(d.join("app.b02"), b"short").unwrap();
        assert!(collect(&d.join("app.mdt")).unwrap_err().contains("part 2 has 5 bytes"));
        std::fs::remove_file(d.join("app.b02")).unwrap();
        assert!(collect(&d.join("app.mdt")).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn no_file_system_is_mounted_so_that_it_writes() {
        let mut h = [0u8; 2048];
        assert!(mount_options(&h).is_err());
        h[82..85].copy_from_slice(b"FAT");
        assert!(mount_options(&h).unwrap().starts_with("ro,noexec"));
        h[1080..1082].copy_from_slice(&[0x53, 0xef]);
        assert!(mount_options(&h).unwrap().starts_with("ro,norecovery,"));
    }

    #[test]
    fn the_ports_answer() {
        let of = |v: Value| wants(&json!({"firmware": v}));
        assert_eq!(of(json!({"a.mdt": {"partition": "modem_a", "file": "image/b.mdt"}})).unwrap(),
                   [Want { name: "a".into(), whole: false, partition: "modem_a".into(), file: Some("image/b.mdt".into()) }]);
        for bad in [json!({"a": {"partition": "x"}}), json!({"a.mbn": {}}), json!({"a.mbn": {"partition": "../x"}}), json!({"../a.mbn": {"partition": "x"}}),
                    json!({"a.mbn": {"partition": "x", "file": "b.mbn"}}), json!({"a.mdt": {"partition": "x", "file": "/b.mdt"}}),
                    json!({"a.mdt": {"partition": "x", "file": "../b.mdt"}})] {
            assert!(of(bad.clone()).is_err(), "{bad}");
        }
        assert!(wants(&json!({})).is_err());
        let nio = concat!(env!("CARGO_MANIFEST_DIR"), "/../../devices/nio/rootfs/etc/mothership/fingerprint.json");
        if let Ok(t) = std::fs::read_to_string(nio) {
            assert_eq!(wants(&serde_json::from_str(&t).unwrap()).unwrap().len(), 5);
        }
    }
}
