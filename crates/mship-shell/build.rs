//! Compiles icons/ into the shell. An icon mothershipOS's sources name and icons/ lacks stops the build: names come from
//! the shell itself and, through mothershipd, from the other crates (handles, the self check's areas).

use std::path::{Path, PathBuf};
use std::{env, fs, process::Command};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn main() {
    let here = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let icons = here.join("icons");
    println!("cargo::rerun-if-changed={}", icons.display());
    let mut have: Vec<String> = fs::read_dir(&icons).unwrap().flatten().filter_map(|e| e.file_name().to_str()?.strip_suffix(".svg").map(String::from)).collect();
    have.sort();

    let mut missing = vec![];
    for c in fs::read_dir(here.parent().unwrap()).unwrap().flatten().map(|e| e.path().join("src")).filter(|p| p.is_dir()) {
        println!("cargo::rerun-if-changed={}", c.display());
        let mut files = vec![];
        rust_files(&c, &mut files);
        for f in files {
            let text = fs::read_to_string(&f).unwrap();
            for (at, _) in text.match_indices("-symbolic\"") {
                let start = text[..at].rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).map_or(0, |i| i + 1);
                let name = &text[start..at + "-symbolic".len()];
                if !text[..start].ends_with('"') {
                    missing.push(format!("{}: an icon's name put together at run time (…{name}): write it out", f.display()));
                } else if !have.iter().any(|h| h == name) {
                    missing.push(format!("{}: {name} is not in crates/mship-shell/icons", f.display()));
                }
            }
        }
    }
    assert!(missing.is_empty(), "icons the shell can't show:\n{}", missing.join("\n"));

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let files: String = have.iter().map(|n| format!("<file>{n}.svg</file>")).collect();
    let xml = out.join("icons.gresource.xml");
    fs::write(&xml, format!("<gresources><gresource prefix=\"/os/mothership/Shell/icons/scalable/actions\">{files}</gresource></gresources>")).unwrap();
    let ok = Command::new("glib-compile-resources").arg(format!("--sourcedir={}", icons.display())).arg(format!("--target={}", out.join("icons.gresource").display())).arg(&xml)
        .status().expect("glib-compile-resources (GLib's development tools)").success();
    assert!(ok, "glib-compile-resources failed");
    fs::write(out.join("icons.rs"), format!("pub const HAVE: &[&str] = &{have:?};\n")).unwrap();
}
