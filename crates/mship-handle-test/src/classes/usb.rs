//! mship.usb: docs/contracts/mship.usb-1.md
//!
//! The device is ours (usb/vhci.rs): it has a random serial number, keeps what the guest's kernel sends it and answers.
//! Without the kernel's USB/IP controller, whatever is plugged in is compared by its descriptors.

mod usbfs;
mod vhci;

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::touch::rig::fail;
use crate::{Case, Ctx, Level, Outcome};
use vhci::{Device, turned};

const AT: &str = "crates/mship-devices/src/bin/usb.rs (journalctl -u mship-usb)";
const SOCK: &str = "/run/mothership/usb.sock";
const SYS: &str = "/sys/bus/usb/devices";

pub fn cases() -> Vec<Case> {
    use Level::*;
    let c = |name, what, level, run| Case { name, what, level, run };
    vec![
        c("caps", "a VM's settings can't say what the USB port can do", Host, caps),
        c("list", "a plugged-in device is never offered to VMs", Host, list),
        c("billboard", "a dock's error notice goes to the VM instead of staying here", Host, billboard),
        c("usb: exchange", "a USB stick or keyboard does nothing in the VM", Data, exchange),
        c("hotplug", "a device plugged in later doesn't reach the VM, or doesn't leave it", Data, hotplug),
        c("release", "a USB stick is lost to the phone after the VM had it", Lifecycle, release),
        c("restart", "USB devices leave the VM when the service restarts", Lifecycle, restart),
    ]
}

type Res<T> = Result<T, String>;

/// Something no other device has.
fn token() -> String {
    let mut b = [0u8; 8];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b));
    format!("mship-{}", b.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn wait<T>(max: Duration, mut f: impl FnMut() -> Res<Option<T>>) -> Res<Option<T>> {
    let t = Instant::now();
    loop {
        if let Some(v) = f()? {
            return Ok(Some(v));
        }
        if t.elapsed() > max {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn handle(ctx: &mut dyn Ctx) -> Result<Value, Outcome> {
    match ctx.handles("usb").into_iter().next() {
        Some(h) => Ok(h),
        None => Err(ctx.unpublished("usb")),
    }
}

fn status() -> Res<Value> {
    let r = mship_core::ctl::request(SOCK, "status", Duration::from_secs(10)).map_err(|e| format!("{SOCK}: {e}"))?;
    serde_json::from_str(&r).map_err(|_| format!("{SOCK}: status answered {r}"))
}

/// A case that needs the made-up device: what to say without the controller for it.
fn no_controller() -> Outcome {
    Outcome::NotHere { why: "this kernel has no USB/IP controller (CONFIG_USBIP_VHCI_HCD) to plug a test device into".into() }
}

// ---------------------------------------------------------------- judging

fn judge_caps(c: &Value) -> Res<String> {
    let speed = c["max_speed"].as_str().is_some_and(|s| s == "high" || s == "super");
    if speed && c["ports"].as_u64().is_some_and(|p| p > 0) { Ok(c.to_string()) } else { Err(format!("caps must have max_speed (high, super) and ports, the handle has {c}")) }
}

/// The service's devices are the ones in sysfs: "path vid:pid".
fn judge_list(sysfs: &[String], status: &Value) -> Res<String> {
    let mut got: Vec<String> = status["devices"].as_object().ok_or("status has no devices")?.iter()
        .map(|(p, d)| format!("{p} {}:{}", d["vid"].as_str().unwrap_or("?"), d["pid"].as_str().unwrap_or("?"))).collect();
    got.sort();
    if got == sysfs { Ok(format!("{} devices: {}", got.len(), got.join(", "))) } else { Err(format!("sysfs has {sysfs:?}, mship-usb {got:?}")) }
}

/// Both directions: the device got the guest's token, the guest got the device's answer.
fn judge_exchange(sent: &str, device_got: &[u8], answer: &str) -> Res<()> {
    if !device_got.windows(sent.len()).any(|w| w == sent.as_bytes()) {
        return Err(format!("the guest sent {sent:?}, the device got {:?}", String::from_utf8_lossy(device_got)));
    }
    let want: String = hex(&turned(sent.as_bytes()));
    if answer != want {
        return Err(format!("the device answered {want}, the guest read {answer}"));
    }
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- the host alone

fn caps(ctx: &mut dyn Ctx) -> Outcome {
    match handle(ctx) {
        Ok(h) => judge_caps(&h["caps"]).map_or_else(|e| fail(e, "usb.rs serve: publish_handles without caps"), |e| Outcome::Pass { evidence: e }),
        Err(o) => o,
    }
}

fn sysfs_devices() -> Vec<String> {
    let rd = |p: &std::path::Path, k: &str| std::fs::read_to_string(p.join(k)).unwrap_or_default().trim().to_string();
    let mut v: Vec<String> = std::fs::read_dir(SYS).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        (n.contains('-') && !n.contains(':')).then(|| format!("{n} {}:{}", rd(&e.path(), "idVendor"), rd(&e.path(), "idProduct")))
    }).collect();
    v.sort();
    v
}

fn list(ctx: &mut dyn Ctx) -> Outcome {
    if let Err(o) = handle(ctx) {
        return o;
    }
    let dev = vhci::available().then(|| Device::plug(0, &token())).transpose();
    let r = dev.and_then(|d| {
        if let Some(d) = &d {
            wait(Duration::from_secs(3), || Ok(usbfs::find(&d.serial)))?.ok_or("the test device didn't appear in the host's sysfs")?;
        }
        judge_list(&sysfs_devices(), &status()?)
    });
    match r {
        Ok(e) => Outcome::Pass { evidence: e },
        Err(e) => fail(e, AT),
    }
}

fn billboard(ctx: &mut dyn Ctx) -> Outcome {
    if let Err(o) = handle(ctx) {
        return o;
    }
    if !vhci::available() {
        return no_controller();
    }
    let r = Device::plug(0x11, &token()).and_then(|d| {
        let path = wait(Duration::from_secs(3), || Ok(usbfs::find(&d.serial)))?.ok_or("the test device didn't appear in the host's sysfs")?;
        let path = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let s = status()?["devices"][&path].clone();
        if s["billboard"] == true && s["attached"] == false { Ok(path) } else { Err(format!("a Billboard device (class 0x11) at {path}: expected billboard true, attached false, status has {s}")) }
    });
    match r {
        Ok(p) => Outcome::Pass { evidence: format!("a device of class 0x11 at {p} is marked as Billboard and not lent") },
        Err(e) => fail(e, "usb.rs devices(), lendable()"),
    }
}

// ---------------------------------------------------------------- into the guest

fn guest_has(ctx: &mut dyn Ctx, serial: &str) -> Res<usize> {
    Ok(ctx.guest("usb.list", json!({}))?.as_array().map_or(0, |a| a.iter().filter(|d| d["serial"] == serial).count()))
}

/// Until the guest has the device exactly once (or no more).
fn until_guest(ctx: &mut dyn Ctx, serial: &str, there: bool, max: u64) -> Res<f32> {
    let t = Instant::now();
    match wait(Duration::from_secs(max), || Ok((guest_has(ctx, serial)? == there as usize).then_some(())))? {
        Some(()) => Ok(t.elapsed().as_secs_f32()),
        None => Err(format!("after {max} s the guest has the test device {} times, expected {}", guest_has(ctx, serial)?, there as usize)),
    }
}

fn talk(ctx: &mut dyn Ctx, d: &Device) -> Res<()> {
    let t = token();
    let r = ctx.guest("usb.exchange", json!({"serial": d.serial, "data": t}))?;
    judge_exchange(&t, &d.log().got, r["answer"].as_str().unwrap_or(""))
}

/// Attach, run, give back.
fn lent(ctx: &mut dyn Ctx, f: impl FnOnce(&mut dyn Ctx) -> Res<String>) -> Outcome {
    if let Err(o) = handle(ctx) {
        return o;
    }
    let r = ctx.attach("usb").and_then(|()| f(ctx));
    let _ = ctx.detach("usb");
    match r {
        Ok(evidence) => Outcome::Pass { evidence },
        Err(e) => fail(e, AT),
    }
}

/// Without a controller for our own device: what is plugged in, or what to do.
fn real(ctx: &mut dyn Ctx) -> Outcome {
    let h: Vec<Value> = match status() {
        Ok(s) => s["devices"].as_object().into_iter().flatten().map(|(_, d)| d.clone()).filter(|d| d["hub"] == false && d["billboard"] == false).collect(),
        Err(e) => return fail(e, AT),
    };
    if h.is_empty() {
        let ports = std::fs::read_dir(SYS).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with("usb"));
        return if ports {
            Outcome::Manual { todo: "Plug a USB stick or keyboard into the phone and run this again (the kernel has no USB/IP controller, CONFIG_USBIP_VHCI_HCD, to plug a test device into).".into() }
        } else {
            Outcome::NotHere { why: "no USB host port in this kernel, and no USB/IP controller (CONFIG_USBIP_VHCI_HCD) to plug a test device into".into() }
        };
    }
    lent(ctx, |ctx| {
        let missing = |ctx: &mut dyn Ctx| -> Res<Vec<String>> {
            let g = ctx.guest("usb.list", json!({}))?;
            Ok(h.iter().filter(|d| !g.as_array().is_some_and(|g| g.iter().any(|x| x["vid"] == d["vid"] && x["pid"] == d["pid"]))).map(|d| d["product"].to_string()).collect())
        };
        match wait(Duration::from_secs(8), || Ok(missing(ctx)?.is_empty().then_some(())))? {
            Some(()) => Ok(format!("{} plugged-in devices are in the guest (seen by their ids; no data was exchanged)", h.len())),
            None => Err(format!("not in the guest after 8 s: {:?}", missing(ctx)?)),
        }
    })
}

fn exchange(ctx: &mut dyn Ctx) -> Outcome {
    if !vhci::available() {
        return match handle(ctx) {
            Ok(_) => real(ctx),
            Err(o) => o,
        };
    }
    lent(ctx, |ctx| {
        let d = Device::plug(0, &token())?;
        let s = until_guest(ctx, &d.serial, true, 8)?;
        let g = ctx.guest("usb.list", json!({}))?;
        let g = g.as_array().and_then(|a| a.iter().find(|x| x["serial"] == d.serial)).cloned().unwrap_or_default();
        for (k, want) in [("vid", "1209"), ("pid", "0001"), ("product", "Handle test"), ("speed", "480")] {
            if g[k] != want {
                return Err(format!("the device's {k} is {want}, the guest sees {}", g[k]));
            }
        }
        talk(ctx, &d)?;
        Ok(format!("a device plugged in was in the guest after {s:.1} s, descriptors and speed unchanged; it got the guest's token and the guest its answer"))
    })
}

fn hotplug(ctx: &mut dyn Ctx) -> Outcome {
    if !vhci::available() {
        return no_controller();
    }
    lent(ctx, |ctx| {
        let (a, b) = (Device::plug(0, &token())?, Device::plug(0x11, &token())?);
        until_guest(ctx, &a.serial, true, 8)?;
        if guest_has(ctx, &b.serial)? > 0 {
            return Err("a Billboard device (class 0x11) was given to the guest".into());
        }
        let serial = a.serial.clone();
        drop(a);
        let gone = until_guest(ctx, &serial, false, 8).map_err(|e| format!("unplugged: {e}"))?;
        let c = Device::plug(0, &token())?;
        let back = until_guest(ctx, &c.serial, true, 8).map_err(|e| format!("another one plugged in: {e}"))?;
        talk(ctx, &c)?;
        Ok(format!("unplugged: gone from the guest after {gone:.1} s; the next one there after {back:.1} s and answers; the Billboard device stayed on the host"))
    })
}

fn release(ctx: &mut dyn Ctx) -> Outcome {
    if !vhci::available() {
        return no_controller();
    }
    lent(ctx, |ctx| {
        let d = Device::plug(0, &token())?;
        until_guest(ctx, &d.serial, true, 8)?;
        talk(ctx, &d)?;
        let before = d.log().configured;
        ctx.detach("usb")?;
        let gone = until_guest(ctx, &d.serial, false, 8).map_err(|e| format!("taken back: {e}"))?;
        // the host's again: nobody holds it, it was reset, and it answers the host
        wait(Duration::from_secs(5), || Ok((usbfs::find(&d.serial).is_some() && !usbfs::drivers(&d.serial).contains(&"usbfs".to_string()) && d.log().configured > before).then_some(())))?
            .ok_or(format!("5 s after the release: drivers {:?} (expected none for a vendor device), {} configurations set since (expected a reset)", usbfs::drivers(&d.serial), d.log().configured - before))?;
        let t = token();
        if usbfs::exchange(&d.serial, t.as_bytes())? != turned(t.as_bytes()) {
            return Err("taken back, the device answers the host wrongly".into());
        }
        ctx.attach("usb")?;
        until_guest(ctx, &d.serial, true, 8).map_err(|e| format!("lent again: {e}"))?;
        talk(ctx, &d)?;
        Ok(format!("taken back: gone from the guest after {gone:.1} s, reset, and it answers the host; lent again it answers the guest"))
    })
}

fn restart(ctx: &mut dyn Ctx) -> Outcome {
    if !vhci::available() {
        return no_controller();
    }
    lent(ctx, |ctx| {
        let d = Device::plug(0, &token())?;
        until_guest(ctx, &d.serial, true, 8)?;
        ctx.restart_service("usb")?;
        std::thread::sleep(Duration::from_secs(2));
        until_guest(ctx, &d.serial, true, 8).map_err(|e| format!("mship-usb restarted while the devices are lent: {e}"))?;
        talk(ctx, &d)?;
        ctx.detach("usb")?;
        until_guest(ctx, &d.serial, false, 8).map_err(|e| format!("taken back after the restart: {e}"))?;
        Ok("the service restarted: the device stayed in the guest once and answers; it could still be taken back".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_directions_count() {
        let t = "mship-1";
        let answer = hex(&turned(t.as_bytes()));
        assert!(judge_exchange(t, b"xxmship-1", &answer).is_ok());
        assert!(judge_exchange(t, b"", &answer).unwrap_err().contains("the device got"));
        assert!(judge_exchange(t, b"mship-1", &hex(t.as_bytes())).unwrap_err().contains("the guest read"));
    }

    #[test]
    fn lists_and_caps() {
        let s = json!({"devices": {"1-1": {"vid": "1209", "pid": "0001"}}});
        assert!(judge_list(&["1-1 1209:0001".into()], &s).is_ok());
        assert!(judge_list(&["1-1 1209:0001".into(), "1-2 046d:c52b".into()], &s).is_err());
        assert!(judge_list(&[], &json!({})).is_err());
        assert!(judge_caps(&json!({"max_speed": "high", "ports": 8})).is_ok());
        assert!(judge_caps(&Value::Null).is_err());
    }
}
