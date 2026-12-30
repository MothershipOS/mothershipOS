//! `abl-dtb [--diagnostic] [--dtbo <stock dtbo image>]`: the board DTB for a phone whose own boot loader hands the kernel its
//! device tree (kernel/dts of the port; the nio's ABL path), compiled and checked against the captured board facts
//! (port.json abl_dtb). For the device `MSHIP_PORT` names (default nio). What a phone boots is built with ./build.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use sha2::Digest;

use crate::util::*;

fn host_source() -> Result<serde_json::Value> {
    let lock: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(kernel_dir().join("sources.lock.json"))?)?;
    Ok(lock["linux"].clone())
}

/// The patches of this device's kernel, in name order; a device without the folder gets the stock kernel.
fn kernel_patches() -> Result<Vec<PathBuf>> {
    let dir = port().join("kernel/patches");
    if dir.is_dir() { patches(&dir) } else { Ok(vec![]) }
}

/// The patches of a directory (`*.patch`, in name order).
fn patches(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)?.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?;
    v.retain(|p| p.extension().is_some_and(|x| x == "patch"));
    v.sort();
    Ok(v)
}

/// Apply patches to a tree (`git apply`, which also works outside a repository).
///
/// The tree lives under `target/` (gitignored) inside the mothershipOS repository, so from within it
/// `git apply` discovers that enclosing repo. It then silently skips creating files on ignored paths
/// (new-file hunks) while still exiting 0 — a patch that only adds files appears to apply but does not.
/// `GIT_CEILING_DIRECTORIES` stops repo discovery above the tree, so `git apply` runs tree-local (its
/// intended "outside a repository" mode) and honours new-file hunks.
fn apply(tree: &Path, patches: &[PathBuf]) -> Result<()> {
    let ceiling = tree.parent().unwrap_or(tree);
    for p in patches {
        let st = Command::new("git").arg("apply").arg(p).current_dir(tree).env("GIT_CEILING_DIRECTORIES", ceiling).status()?;
        ensure!(st.success(), "{}: does not apply", p.display());
    }
    Ok(())
}

/// A Linux source tree: the pinned tarball (`src`: version, url, sha256) downloaded once, unpacked, with
/// `patches` applied in this order; a changed patch set unpacks it again.
fn kernel_tree(work: &Path, src: &serde_json::Value, patches: &[PathBuf]) -> Result<PathBuf> {
    let (version, url, sum) = (src["version"].as_str().context("version")?, src["url"].as_str().context("url")?, src["sha256"].as_str().context("sha256")?);
    let mut h = sha2::Sha256::new();
    for p in patches {
        h.update(std::fs::read(p)?);
    }
    let stamp: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let tree = work.join(format!("linux-{version}"));
    let applied = tree.join(".mothership-patches");
    if tree.join("Makefile").exists() && std::fs::read_to_string(&applied).is_ok_and(|s| s == stamp) {
        return Ok(tree);
    }
    let _ = std::fs::remove_dir_all(&tree);
    let archive = fetch(url, sum, &work.join(format!("linux-{version}.tar.xz")))?;
    println!("unpacking {}", archive.display());
    let staging = work.join("unpack");
    let _ = std::fs::remove_dir_all(&staging);
    tar::Archive::new(xz2::read::XzDecoder::new(std::fs::File::open(&archive)?)).unpack(&staging)?;
    std::fs::rename(staging.join(format!("linux-{version}")), &tree)?;
    std::fs::remove_dir_all(&staging)?;
    apply(&tree, patches)?;
    std::fs::write(&applied, stamp)?;
    Ok(tree)
}

fn dtb_reg(node: &fdt::node::FdtNode) -> Option<Vec<u32>> {
    let v = node.property("reg")?.value;
    Some(v.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap_or([0; 4]))).collect())
}

fn cells(fdt: &fdt::Fdt, path: &str, prop: &str) -> Result<Vec<u32>> {
    let n = fdt.find_node(path).with_context(|| format!("{path}: no node"))?;
    let v = n.property(prop).with_context(|| format!("{path}: no {prop}"))?.value;
    Ok(v.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap_or([0; 4]))).collect())
}

fn string(fdt: &fdt::Fdt, path: &str, prop: &str) -> Result<String> {
    let n = fdt.find_node(path).with_context(|| format!("{path}: no node"))?;
    n.property(prop).and_then(|p| p.as_str()).map(String::from).with_context(|| format!("{path}: no {prop}"))
}

/// The DTS of a DTB (dtc), without the subtrees and root properties an overlay may change.
fn real_nodes(dtb: &Path) -> Result<Vec<String>> {
    let o = Command::new("dtc").args(["-q", "-I", "dtb", "-O", "dts"]).arg(dtb).output()?;
    ensure!(o.status.success(), "dtc {}", dtb.display());
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let mut out = vec![];
    let mut skip = false;
    for l in text.lines() {
        if l == "\tabl-overlay-sink {" || l == "\t__symbols__ {" {
            skip = true;
            continue;
        }
        if skip {
            skip = l != "\t};";
            continue;
        }
        let root_prop = l.starts_with('\t') && !l.starts_with("\t\t") && l.ends_with(';') && !l.ends_with("};") && !l.contains('{');
        if !root_prop {
            out.push(l.to_string());
        }
    }
    Ok(out)
}

pub fn abl_dtb(args: &[String]) -> Result<PathBuf> {
    let diagnostic = args.iter().any(|a| a == "--diagnostic");
    let dtbo = args.iter().position(|a| a == "--dtbo").and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let work = port_target().join("host-kernel");
    let tree = kernel_tree(&work, &host_source()?, &kernel_patches()?)?;
    let base = port_str("abl_dtb/variant").context("this port has no ABL-path board DTB")?;
    let variant = if diagnostic { format!("{base}-diagnostic") } else { base.clone() };
    let out = port_target().join(if diagnostic { "abl-dtb-diagnostic" } else { "abl-dtb" });
    std::fs::create_dir_all(&out)?;
    let board = port().join("kernel/dts").join(format!("{variant}.dts"));
    let pp = out.join(format!("{variant}.dts.pp"));
    let dtb = out.join(format!("{variant}.dtb"));
    let o = Command::new("gcc")
        .args(["-E", "-nostdinc", "-undef", "-D__DTS__", "-x", "assembler-with-cpp", "-I"])
        .arg(tree.join("scripts/dtc/include-prefixes"))
        .arg("-I")
        .arg(tree.join("arch/arm64/boot/dts/qcom"))
        .arg(&board)
        .output()?;
    ensure!(o.status.success(), "preprocessing {}: {}", board.display(), String::from_utf8_lossy(&o.stderr));
    std::fs::write(&pp, &o.stdout)?;
    let o = Command::new("dtc").args(["-I", "dts", "-O", "dtb", "-o"]).arg(&dtb).arg(&pp).output()?;
    std::fs::write(out.join("dtc.log"), &o.stderr)?;
    ensure!(o.status.success(), "dtc {}", board.display());

    let bytes = std::fs::read(&dtb)?;
    let fdt = fdt::Fdt::new(&bytes).map_err(|e| anyhow::anyhow!("{}: {e:?}", dtb.display()))?;
    let evidence: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(port().join(port_str("abl_dtb/evidence")?))?)?;
    // fixed reservations: exactly the captured ones, no-map, not overlapping
    let rm = fdt.find_node("/reserved-memory").context("no /reserved-memory")?;
    let mut actual = vec![];
    for n in rm.children() {
        let Some(reg) = dtb_reg(&n) else { continue };
        ensure!(reg.len() == 4, "{}: expected one 64-bit address/size pair", n.name);
        ensure!(n.property("no-map").is_some(), "fixed reservation without no-map: {}", n.name);
        actual.push((reg, n.name.to_string()));
    }
    let expected: BTreeSet<Vec<u32>> = evidence["fixed_reserved_memory"]
        .as_array()
        .context("fixed_reserved_memory")?
        .iter()
        .map(|r| r["cells"].as_array().unwrap_or(&vec![]).iter().filter_map(|c| c.as_u64().map(|c| c as u32)).collect())
        .collect();
    let have: BTreeSet<Vec<u32>> = actual.iter().map(|(r, _)| r.clone()).collect();
    ensure!(have == expected && actual.len() == expected.len(), "fixed memory reservations differ from the captured board facts");
    let mut intervals: Vec<(u64, u64, &str)> =
        actual.iter().map(|(r, n)| (((r[0] as u64) << 32) | r[1] as u64, ((r[2] as u64) << 32) | r[3] as u64, n.as_str())).collect();
    intervals.sort();
    for (i, (start, size, node)) in intervals.iter().enumerate() {
        ensure!(*size != 0 && (i == 0 || intervals[i - 1].0 + intervals[i - 1].1 <= *start), "empty or overlapping fixed reservation: {node}");
    }
    for (prop, key) in [("qcom,msm-id", "msm_id"), ("qcom,board-id", "abl_base_board_id")] {
        let want: Vec<u32> = evidence[key].as_array().context(key)?.iter().filter_map(|v| v.as_u64().map(|v| v as u32)).collect();
        ensure!(cells(&fdt, "/", prop)? == want, "board selection IDs changed: {prop}");
    }
    // the bootloader's own demands, from the board facts (the nio's ABL: the model must name Qualcomm, bootargs present)
    if let Some(m) = evidence["abl_model_must_contain"].as_str() {
        ensure!(string(&fdt, "/", "model")?.contains(m), "the bootloader rejects a base DTB whose model lacks {m:?}");
    }
    if evidence["abl_requires_bootargs"].as_bool() == Some(true) {
        ensure!(!string(&fdt, "/chosen", "bootargs")?.is_empty(), "the bootloader asserts when /chosen/bootargs is missing");
    }
    let uart = string(&fdt, "/aliases", "serial0")?;
    let console = evidence["enabled_console_address"].as_u64().context("enabled_console_address")? as u32;
    ensure!(cells(&fdt, &uart, "reg")?.get(1) == Some(&console) && string(&fdt, &uart, "status")? == "okay", "console does not match the enabled downstream UART");
    if diagnostic {
        let path = "/reserved-memory/memory@af000000";
        ensure!(string(&fdt, path, "compatible")? == "ramoops", "diagnostic ramoops missing");
        ensure!(string(&fdt, "/chosen", "bootargs")?.contains("rdinit=/init"), "diagnostic bootargs missing rdinit=/init");
        for (prop, v) in [("console-size", 0x40000), ("pmsg-size", 0x40000), ("record-size", 0x3f800)] {
            ensure!(cells(&fdt, path, prop)? == [v], "ramoops layout changed: {prop}");
        }
        // the stock dtbo, applied as ABL does, may only change the sink subtree, root properties and symbols
        if let Some(dtbo) = &dtbo {
            let data = std::fs::read(dtbo)?;
            let be = |o: usize| u32::from_be_bytes(data[o..o + 4].try_into().unwrap()) as usize;
            ensure!(be(0) == 0xd7b7ab1e, "{}: not an Android dtbo image", dtbo.display());
            let (entry_size, count, entries) = (be(12), be(16), be(20));
            let before = real_nodes(&dtb)?;
            for i in 0..count {
                let (size, offset) = (be(entries + i * entry_size), be(entries + i * entry_size + 4));
                let overlay = out.join(format!("stock-dtbo-{i}.dtbo"));
                let merged = out.join(format!("stock-dtbo-{i}-applied.dtb"));
                std::fs::write(&overlay, &data[offset..offset + size])?;
                let st = Command::new("fdtoverlay").arg("-i").arg(&dtb).arg("-o").arg(&merged).arg(&overlay).status()?;
                ensure!(st.success(), "fdtoverlay entry {i}");
                ensure!(real_nodes(&merged)? == before, "stock dtbo entry {i} modifies real nodes");
            }
        }
    }
    let manifest = serde_json::json!({
        "artifact": dtb.to_string_lossy(), "linux": host_source()?["version"],
        "sha256": sha256(&dtb)?, "dts_sha256": sha256(&board)?,
        "fixed_reservations_checked": actual.len(), "stock_dtbo_overlay_checked": diagnostic && dtbo.is_some(),
    });
    std::fs::write(out.join("manifest.json"), serde_json::to_string_pretty(&manifest)? + "\n")?;
    println!("{}", serde_json::to_string_pretty(&manifest)?);
    Ok(dtb)
}
