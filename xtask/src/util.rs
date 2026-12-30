//! Helpers of the tasks: paths, downloads, cargo.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use sha2::Digest;

/// mothershipOS (this repository)
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// The device built when `MSHIP_PORT` names none.
pub const DEFAULT_PORT: &str = "nio";

/// The device (its folder in devices/): `MSHIP_PORT` (e.g. `polaris`; its repository's name, `xiaomi_polaris`, works
/// too), else the nio.
pub fn port_name() -> String {
    let name = std::env::var("MSHIP_PORT").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| DEFAULT_PORT.into());
    match name.as_str() {
        "motorola_nio" => "nio".into(),
        "xiaomi_polaris" => "polaris".into(),
        _ => name,
    }
}

/// The device's folder (a submodule, its own repository): its part of the kernel, boot chain, firmware, rootfs
pub fn port() -> PathBuf {
    root().join("devices").join(port_name())
}

/// The stock kernel every device is built from: the pinned version, and the options every phone needs
pub fn kernel_dir() -> PathBuf {
    root().join("kernel")
}

/// The port's description (`port.json`: the names of its kernel fragment, boot image and firmware; docs/ports.md).
pub fn port_conf() -> Result<serde_json::Value> {
    let p = port().join("port.json");
    let text = std::fs::read_to_string(&p).with_context(|| format!("{}: no such device, or its submodule isn't checked out: git submodule update --init (MSHIP_PORT={})", p.display(), port_name()))?;
    serde_json::from_str(&text).with_context(|| p.display().to_string())
}

/// A string of port.json at a `/`-separated path.
pub fn port_str(path: &str) -> Result<String> {
    let c = port_conf()?;
    c.pointer(&format!("/{path}")).and_then(|v| v.as_str()).map(String::from).with_context(|| format!("port.json: no {path}"))
}

/// Where the port's boot build goes: target/ for the default port (the paths the tools and docs name), target/<port>/
/// for the others (a kernel tree each).
pub fn port_target() -> PathBuf {
    if port_name() == DEFAULT_PORT { target_dir() } else { target_dir().join(port_name()) }
}


pub fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("target"))
}

pub fn cargo(args: &[&str]) -> Result<()> {
    let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())).args(args).current_dir(root()).status()?;
    if !st.success() {
        bail!("cargo {} failed", args.join(" "));
    }
    Ok(())
}

pub fn sha256(path: &Path) -> Result<String> {
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// `url` saved as `dest` (once), checked against its pinned SHA-256.
pub fn fetch(url: &str, sum: &str, dest: &Path) -> Result<PathBuf> {
    fetch_checked(url, sum, dest, sha256)
}

/// `url` saved as `dest` (once), checked with `digest` against `sum`.
pub fn fetch_checked(url: &str, sum: &str, dest: &Path, digest: fn(&Path) -> Result<String>) -> Result<PathBuf> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d)?;
    }
    if !dest.exists() {
        println!("downloading {url}");
        let partial = dest.with_extension("partial");
        let mut body = ureq::get(url).call()?.into_body();
        std::io::copy(&mut body.as_reader(), &mut std::fs::File::create(&partial)?)?;
        std::fs::rename(&partial, dest)?;
    }
    let got = digest(dest)?;
    if got != sum {
        std::fs::remove_file(dest)?;
        bail!("{}: checksum {got}, expected {sum} (removed)", dest.display());
    }
    Ok(dest.to_path_buf())
}

/// Every file under `dir`.
pub fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            walk(&p, out)?;
        } else {
            out.push(p);
        }
    }
    Ok(())
}

/// Run a program in `dir`; an error names it.
pub fn run_in(dir: &Path, args: &[&str]) -> Result<()> {
    let st = Command::new(args[0]).args(&args[1..]).current_dir(dir).status().with_context(|| args[0].to_string())?;
    ensure!(st.success(), "{} failed (in {})", args.join(" "), dir.display());
    Ok(())
}
