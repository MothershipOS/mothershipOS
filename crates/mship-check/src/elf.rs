//! The shared libraries a program needs, read from its ELF file as the loader does (nothing is run): a program that
//! is there but lacks a library fails as "No such file or directory" too. Libraries a program loads itself later
//! (dlopen) can't be seen here.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::Ctx;

#[derive(Default)]
struct Dynamic {
    needed: Vec<String>,
    /// DT_RPATH / DT_RUNPATH
    paths: Vec<String>,
}

fn num(b: &[u8], at: usize, n: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(n)?)?;
    Some(s.iter().rev().fold(0, |v, x| v << 8 | *x as u64))
}

/// The dynamic section of a 64-bit little-endian ELF file (None: not one, e.g. a script).
fn dynamic(b: &[u8]) -> Option<Dynamic> {
    if b.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let (off, size, n) = (num(b, 32, 8)? as usize, num(b, 54, 2)? as usize, num(b, 56, 2)? as usize);
    // (type, file offset, address, file size)
    let seg: Vec<(u64, u64, u64, u64)> = (0..n)
        .map(|i| {
            let p = off.checked_add(i * size)?;
            Some((num(b, p, 4)?, num(b, p.checked_add(8)?, 8)?, num(b, p.checked_add(16)?, 8)?, num(b, p.checked_add(32)?, 8)?))
        })
        .collect::<Option<_>>()?;
    let mut d = Dynamic::default();
    let Some(dy) = seg.iter().find(|s| s.0 == 2) else { return Some(d) }; // static
    let (mut strtab, mut names) = (0, vec![]);
    for i in 0..dy.3 / 16 {
        let at = dy.1.checked_add(i * 16)? as usize;
        match (num(b, at, 8)?, num(b, at.checked_add(8)?, 8)?) {
            (0, _) => break,
            (5, v) => strtab = v,
            (t @ (1 | 15 | 29), v) => names.push((t, v)),
            _ => {}
        }
    }
    let load = seg.iter().find(|s| s.0 == 1 && strtab >= s.2 && strtab - s.2 < s.3)?;
    let base = strtab - load.2 + load.1;
    for (t, v) in names {
        let s = b.get(base.checked_add(v)? as usize..)?;
        let s = String::from_utf8_lossy(&s[..s.iter().position(|c| *c == 0)?]).into_owned();
        if t == 1 { d.needed.push(s) } else { d.paths.extend(s.split(':').map(String::from)) }
    }
    Some(d)
}

/// The loader's own folders: ld.so.conf's and the built-in ones.
fn system_dirs(c: &Ctx) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for f in c.names("/etc/ld.so.conf.d") {
        let t = c.text(&format!("/etc/ld.so.conf.d/{f}")).unwrap_or_default();
        v.extend(t.lines().map(str::trim).filter(|l| l.starts_with('/')).map(String::from));
    }
    v.extend(["/lib/aarch64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/lib", "/usr/lib", "/lib64", "/usr/local/lib"].map(String::from));
    v
}

/// The libraries `program` needs, directly or through another, that aren't in `libs` or the system's folders.
pub fn missing_libraries(c: &Ctx, program: &Path, libs: &[&str]) -> Vec<String> {
    let system = system_dirs(c);
    let (mut seen, mut gone) = (BTreeSet::new(), vec![]);
    let mut todo: Vec<PathBuf> = vec![program.to_path_buf()];
    while let Some(f) = todo.pop() {
        let Some(d) = std::fs::read(&f).ok().and_then(|b| dynamic(&b)) else { continue };
        let origin = c.shown(f.parent().unwrap_or(Path::new("/")));
        let own: Vec<String> = d.paths.iter().map(|p| p.replace("$ORIGIN", &origin).replace("${ORIGIN}", &origin)).collect();
        for n in d.needed {
            if !seen.insert(n.clone()) {
                continue;
            }
            let dirs = own.iter().map(String::as_str).chain(libs.iter().copied()).chain(system.iter().map(String::as_str));
            match dirs.map(|p| c.at(p).join(&n)).find(|p| p.is_file()) {
                Some(p) => todo.push(p),
                None => gone.push(n),
            }
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_a_program_needs() {
        // this test itself is a dynamic program on every build host
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let d = dynamic(&me).expect("an ELF file");
        assert!(d.needed.iter().any(|n| n.starts_with("libc.so")), "{:?}", d.needed);
        assert!(dynamic(b"#!/bin/sh\n").is_none());
        // cut short or damaged: no panic
        for n in [0, 5, 40, 64, 200, 5000] {
            let _ = dynamic(&me[..n]);
        }
        let mut bad = me[..4096].to_vec();
        bad[32..40].copy_from_slice(&[0xff; 8]);
        let _ = dynamic(&bad);
    }

    #[test]
    fn a_missing_library_is_named() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("opt")).unwrap();
        let p = t.path().join("opt/prog");
        std::fs::copy(std::env::current_exe().unwrap(), &p).unwrap();
        let c = Ctx::at_root(t.path());
        assert!(missing_libraries(&c, &p, &[]).iter().any(|n| n.starts_with("libc.so")));
    }
}
