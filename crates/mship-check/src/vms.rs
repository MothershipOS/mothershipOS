//! Checks of each installed VM: its own vm.json says what it needs.

use mship_core::check::{Item, State};
use mship_core::{contracts, manifest};

use crate::ctx::{USER, Vm};
use crate::{Ctx, Found};

pub fn items(c: &Ctx) -> Vec<Item> {
    c.vms.iter().flat_map(|v| of(c, v)).collect()
}

fn of(c: &Ctx, v: &Vm) -> Vec<Item> {
    let name = v.manifest.as_ref().map_or(v.id.as_str(), |m| m.name()).to_string();
    let dir = c.shown(&v.path);
    let it = |what: &str, title: &str, stops: String, need: String, f: Found, blocks: bool, fix: String| Item {
        id: format!("vm.{}.{what}", v.id),
        area: "run".into(),
        title: format!("{name}: {title}"),
        stops,
        need,
        blocks: blocks && f.state == State::Missing,
        state: f.state,
        detail: f.detail,
        fix,
        vms: vec![v.id.clone()],
    };
    let cant = format!("{name} can't start.");
    let m = match &v.manifest {
        Ok(m) => m,
        Err(e) => return vec![it("manifest", "its description", cant, format!("{dir}/vm.json that can be read"), Found::missing(e), true, "install the VM again".into())],
    };
    let mut out = vec![];

    let ck = manifest::check(m, contracts::release());
    let f = if ck.runnable { Found::ok("understood") } else { Found::missing(ck.errors.join("; ")) };
    out.push(it("manifest", "fits this mothershipOS", cant.clone(), "everything its vm.json requires, in this release".into(), f, true, "update mothershipOS, or install the VM again".into()));
    if !ck.warnings.is_empty() {
        out.push(it("extras", "everything it asks for", format!("{name} starts, without some of its hardware."), "every slot of its vm.json served by this release".into(),
            Found::missing(ck.warnings.join("; ")), false, "update mothershipOS".into()));
    }

    // its files: what vm.json boot names. Android: the initrd for our crosvm, else Cuttlefish's crosvm (/opt/crosvm)
    let android = v.platform() == "cuttlefish-arm64";
    let boot = m.data.get("boot").and_then(|b| b.as_object());
    let mut files: Vec<String> = boot.into_iter().flatten().filter(|(k, _)| matches!(k.as_str(), "kernel" | "disk" | "cmdline")).filter_map(|(_, f)| f.as_str().map(String::from)).collect();
    let mut gone: Vec<String> = vec![];
    if android {
        if v.path.join("pkg/initrd-crosvm-native.img").exists() {
            files.push("pkg/initrd-crosvm-native.img".into());
        } else {
            files.push("pkg/initrd-crosvm.img".into());
            if !c.at("/opt/crosvm/bin/crosvm").exists() {
                gone.push("pkg/initrd-crosvm-native.img (or Cuttlefish's own crosvm, /opt/crosvm/bin/crosvm)".into());
            }
        }
    } else if boot.is_none_or(|b| !b.contains_key("kernel")) && !c.at("/usr/share/mothership/guest/Image").exists() {
        gone.push("a kernel (vm.json boot.kernel)".into());
    }
    gone.extend(files.iter().filter(|f| !std::fs::metadata(v.path.join(f)).is_ok_and(|m| m.len() > 0)).cloned());
    let f = if gone.is_empty() { Found::ok("all there") } else { Found::missing(format!("not there or empty: {}", gone.join(", "))) };
    out.push(it("files", "its files", cant.clone(), format!("{} in {dir}", files.join(", ")), f, true, "install the VM again".into()));

    // the user the VM runs as writes its disk
    if let Some(d) = m.file("disk")
        && let Ok(md) = std::fs::metadata(&d)
        && c.uid().is_some()
    {
        let d = c.shown(&d);
        let f = if c.usable(&md) { Found::ok(format!("{USER} can write it")) } else { Found::missing(format!("{d} can't be written by the user {USER}")) };
        out.push(it("disk", "writing to its disk", cant, format!("{d} writable by the user {USER}"), f, true, format!("chown -R {USER}: {dir}")));
    }

    // two VMs with one number can't run together (crosvm: the vsock address is in use)
    let cid = |v: &Vm| v.manifest.as_ref().ok().and_then(|m| m.data.get("cid")?.as_u64());
    let twins: Vec<&str> = c.vms.iter().filter(|o| o.id != v.id && cid(v).is_some() && cid(o) == cid(v)).map(|o| o.id.as_str()).collect();
    if !twins.is_empty() {
        out.push(it("number", "a number of its own", format!("{name} can't run at the same time as {}.", twins.join(", ")), "a \"cid\" in vm.json no other VM has".into(),
            Found::missing(format!("the same cid as {}", twins.join(", "))), false, "change \"cid\" in one VM's vm.json while it is stopped".into()));
    }
    out
}
