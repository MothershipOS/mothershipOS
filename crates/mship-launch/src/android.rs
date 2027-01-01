//! PixelOS (Cuttlefish arm64, custom_mothership_vm) under crosvm, on the panel.
//!
//! - GPU: virtio-gpu DRM native context (the guest's Mesa freedreno/turnip drives the host Adreno through
//!   virglrenderer's msm renderer), cross-domain for gralloc
//! - display: crosvm draws into the VM's presenter, which shows it on the panel through a DRM lease (vm.json
//!   "display_mode": "lease"); Android's display power switches the leased CRTC (the guest kernel log's
//!   VIRTUAL_DEVICE_DISPLAY_POWER_MODE_CHANGED, kept in GUEST_POWER; SIGHUP: look at it)
//! - input: touch, volume keys and power key through mship-inputd, only while lent (handover -> input.ctl)
//! - wake gestures: the guest's MSHIP_TOUCH_WAKE_GESTURES lines in its kernel log -> wake.gestures (mothershipd, mship-inputd)
//! - battery: goldfish battery fed from mship-battery; usb: crosvm xHCI via crosvm.sock (mship-usb)
//! - sound (mship.audio): virtio-snd into the VM's PipeWire sink; mship-audio routes it to the speaker while lent
//! - console slots (bluetooth hvc5, GNSS hvc6, NFC hvc12, sensors hvc13 or hvc18 + hvc19): the launcher's relays to the device services (`slots`),
//!   hot-pluggable; network: four cards (mship_core::vmnet: mobile data, ethernet, Wi-Fi, native Wi-Fi), each given
//!   its network by its handle's service while attached
//! - logs: kernel.log (hvc0), logcat.log (hvc2), serial.log (the UART: the kernel's first messages, until hvc0 is up);
//!   each keeps its newest part (`keep_newest`)

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use mship_core::gesture;
use mship_core::handle::GUEST_POWER;

use crate::{CROSVM, GPU_LIBS, INPUTD, PRESENTER, Res, Vm, audio_slot, camera_nodes, env_or, err, follow, keep_newest, log_file, signal, video_decoder, video_encoder, wait_for};

/// Cuttlefish services the guest connects to on the host: accepted and drained (6900 = lights)
const STUB_PORTS: &[u32] = &[6900];

fn vsock_stub(port: u32) {
    std::thread::spawn(move || {
        let Ok(l) = vsock::VsockListener::bind_with_cid_port(libc::VMADDR_CID_ANY, port) else {
            println!("vsock {port}: cannot listen");
            return;
        };
        for c in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut c = c;
                let _ = std::io::copy(&mut c, &mut std::io::sink());
            });
        }
    });
}

/// hvc<N> = virtio-console num N+1 (Cuttlefish layout: 0 kernel, 1 shell, 2 logcat, 3-19 host channels). `slots`: the
/// hot-pluggable slots by console (the launcher's relays to the device services, `slots`).
fn hvc(vm: &Vm, n: u32, slots: &BTreeMap<u32, String>) -> String {
    let d = vm.dir_str();
    match n {
        0 => format!("--serial=type=file,path={d}/kernel.log,hardware=virtio-console,num=1"),
        1 => format!("--serial=type=file,path={d}/console.log,hardware=virtio-console,num=2"),
        2 => format!("--serial=type=file,path={d}/logcat.log,hardware=virtio-console,num=3"),
        n => match slots.get(&n) {
            Some(path) => format!("--serial=type=unix-stream,path={path},input-unix-stream,hardware=virtio-console,num={}", n + 1),
            None => format!("--serial=type=sink,hardware=virtio-console,num={}", n + 1),
        },
    }
}

/// The guest's consoles in files, one boot each
const LOGS: [&str; 4] = ["kernel", "console", "logcat", "serial"];

/// The console slots of cuttlefish-arm64 (docs/platforms/cuttlefish-arm64-1.md): (console, slot name, contract, the
/// device service's socket for the VM: `<dir>/<vm><suffix>`). A slot exists when the VM's manifest has its contract.
const CONSOLE_SLOTS: &[(u32, &str, &str, &str, &str)] = &[
    (5, "bt", "mship.bt", "/run/mothership/bt", ".sock"),           // the Bluetooth HAL's H4 stream -> mship-bt-bridge
    (6, "gnss", "mship.gnss", "/run/mothership/gnss", ".sock"),     // the GNSS HAL's NMEA (/dev/gnss0) -> mship-gnss
    (12, "nfc", "mship.nfc", "/run/mothership/nfc", ".sock"),       // the NFC HAL's NCI -> mship-nfc
    // the goldfish sensors HAL -> mship-sensors: one console for control and events (Android 16: /dev/hvc13), or a
    // control and a data console (Android 17: /dev/hvc18, /dev/hvc19); every VM gets all three, its HAL opens its own
    (13, "sensors", "mship.sensors", "/run/mothership/sensors", ".sock"),
    (18, "sensors-ctl", "mship.sensors", "/run/mothership/sensors", ".ctl.sock"),
    (19, "sensors-data", "mship.sensors", "/run/mothership/sensors", ".data.sock"),
];

/// A line of the guest's kernel log about its screen (mship.display-power): every mode but OFF is on, the reserved
/// DOZE ones too.
fn display_on(line: &str) -> Option<bool> {
    let mode = line.split_once("VIRTUAL_DEVICE_DISPLAY_POWER_MODE_CHANGED")?.1.split_once("mode=")?.1;
    match mode.split_whitespace().next()? {
        "OFF" => Some(false),
        "ON" | "DOZE" | "DOZE_SUSPEND" | "ON_SUSPEND" => Some(true),
        _ => None,
    }
}

pub fn run(vm: &Arc<Vm>) -> Res<i32> {
    let d = &vm.dir;
    // crosvm appends to its console files: one boot per file, the previous one kept (logcat.log grew to 5 GB)
    for name in LOGS {
        drop(log_file(d, name)?);
    }
    keep_newest(LOGS.iter().map(|n| d.join(format!("{n}.log"))).collect(), vm.stop.clone());
    for port in STUB_PORTS {
        vsock_stub(*port);
    }
    let file = |key: &str| vm.conf["boot"][key].as_str().map(|f| d.join(f)).ok_or(format!("vm.json names no boot.{key}"));
    let (kernel, initrd, cmdline, disk) = (file("kernel")?, file("initrd")?, file("cmdline")?, file("disk")?);
    // guest frame rate = the panel's (e.g. 90 Hz); 60 on a 90 Hz panel shows frames 2-1-2-1 vblanks (judder)
    let panel = crate::panel();
    let hz = env_or("MSHIP_VM_REFRESH", &panel.refresh_hz.to_string());

    // input: touch + volume keys + power key, reach the VM only while lent
    for f in ["touch.sock", "keys.sock", "vibrator.sock", "input.ctl"] {
        let _ = std::fs::remove_file(d.join(f));
    }
    let (touch, keys, pwr) = crate::input_devices();
    let log = log_file(d, "inputd")?;
    vm.helpers.spawn("inputd", Command::new(INPUTD).args([&vm.dir_str(), &touch, &keys, &pwr, &crate::vibrator(&vm.conf)])
        .stdout(log.try_clone().map_err(err)?).stderr(log))?;
    wait_for(&d.join("input.ctl"), 30); // its last socket

    // the display goes to the panel through a DRM lease, never as a sway window
    let _ = std::fs::remove_file(d.join("display.sock"));
    let log = log_file(d, "display")?;
    // zero copy: the guest's buffers are scanned out directly. Its page flips complete when the frame is on screen
    // (fenced flushes: guest/drivers/virtio_gpu, crosvm patch 0009, the presenter's frame callbacks), so it never
    // draws into the frame being scanned out. MSHIP_VM_PRESENT=copy: a GPU copy per frame instead
    let _ = std::fs::remove_file(d.join(mship_core::device::DISPLAY_HELD)); // mothershipd writes it as it lends
    // the presenter shows the VM on the display its handles name (MSHIP_VM_DIR's display.held)
    let presenter = vm.helpers.spawn("presenter", Command::new(PRESENTER).arg(d.join("display.sock"))
        .env("MSHIP_VM_DIR", d.as_os_str())
        .stdout(log.try_clone().map_err(err)?).stderr(log))?;
    wait_for(&d.join("display.sock"), 30);
    // Android's display power -> the panel (ranchu logs it to the guest kernel log, console=hvc0, loglevel 5)
    std::fs::write(d.join("kernel.log"), b"").map_err(err)?;
    let _ = std::fs::remove_file(d.join(gesture::FILE)); // on until this boot's guest says otherwise
    let _ = std::fs::remove_file(d.join(GUEST_POWER));
    let dir = d.to_path_buf();
    follow(d.join("kernel.log"), vm.stop.clone(), move |l| {
        if let Some(on) = gesture::from_guest(l)
            && let Err(e) = gesture::save(&dir, on)
        {
            println!("{}: {e}", gesture::FILE);
        }
        if let Some(on) = display_on(l) {
            let f = dir.join(GUEST_POWER);
            if let Err(e) = std::fs::write(f.with_extension("new"), if on { "on" } else { "off" }).and_then(|_| std::fs::rename(f.with_extension("new"), &f)) {
                println!("{GUEST_POWER}: {e}");
            }
            signal(presenter, libc::SIGHUP);
        }
    })?;

    for f in ["console.sock", "crosvm.sock"] {
        let _ = std::fs::remove_file(d.join(f));
    }
    // the slots the manifest declares, relayed by the launcher for the VM's whole life (hot: services may come later)
    let has = |contract: &str| vm.conf["slots"].as_object().is_some_and(|s| s.values().any(|x| x["contract"] == contract));
    let mut slots = BTreeMap::new();
    for (n, name, contract, dir, suffix) in CONSOLE_SLOTS {
        if has(contract) {
            slots.insert(*n, crate::slots::slot(vm, name, &format!("{dir}/{}{suffix}", vm.name))?);
        }
    }
    let ds = vm.dir_str();
    let mut args: Vec<String> = vec![
        "--log-level=info".into(), "run".into(), "--name".into(), vm.name.clone(), "--disable-sandbox".into(),
        "--initrd".into(), initrd.to_string_lossy().into(),
        // the guest image is the same on every phone: the panel's density comes from here (init imports
        // androidboot.* from the command line; Cuttlefish's init sets ro.sf.lcd_density from it)
        "--params".into(), format!("{} androidboot.lcd_density={}{}",
            crate::guest_params(&std::fs::read_to_string(&cmdline).map_err(|e| format!("{}: {e}", cmdline.display()))?),
            env_or("MSHIP_VM_DENSITY", &panel.dpi.to_string()),
            // for a test: Android never suspends itself (mship.power)
            if env_or("MSHIP_VM_STAY_AWAKE", "") == "1" { " androidboot.mship_stay_awake=1" } else { "" }),
        "--block".into(), format!("path={}", disk.display()),
        // earlycon only: as a console (console=true) every byte of the kernel log would cost two exits to crosvm, for a
        // second copy of kernel.log
        format!("--serial=type=file,path={ds}/serial.log,hardware=serial,num=1,earlycon=true"),
    ];
    args.extend((0..20).map(|n| hvc(vm, n, &slots)));
    args.extend(["--vsock".into(), format!("cid={}", crate::cid(vm)?)]);
    // battery slot (mship.battery): goldfish battery our crosvm feeds from mship-battery
    args.extend(["--battery".into(), "type=goldfish".into()]);
    // HW video decode (mship.video): the host Venus decoder via virtio-media
    if env_or("MSHIP_VM_VIDEO", "true") == "true"
        && let Some(v) = video_decoder()
    {
        args.push(format!("--v4l2-proxy={v}"));
    }
    // cameras (mship.camera): one V4L2 capture device each, also via virtio-media
    if vm.conf["slots"]["camera"].is_object() {
        args.extend(camera_nodes(&vm.name).into_iter().map(|n| format!("--v4l2-proxy={n}")));
    }
    // HW video encode (mship.video): the host Venus encoder, after the cameras (the guest's camera HAL numbers
    // its cameras by /dev/videoN and skips memory-to-memory devices, so the cameras keep their ids)
    if env_or("MSHIP_VM_VIDEO", "true") == "true"
        && let Some(v) = video_encoder()
    {
        args.push(format!("--v4l2-proxy={v}"));
    }
    args.extend(["--socket".into(), format!("{ds}/crosvm.sock")]);
    args.extend(audio_slot(vm)?);
    args.extend(vm.pool_args());
    // the VM's network cards: mobile data, ethernet, Wi-Fi, native Wi-Fi (blank until their handles are attached)
    args.extend(crate::net_args(vm)?);
    let displays = crate::display_arg(&panel, &hz);
    args.extend(crate::input_args(d, &panel, crate::KEYS_NAME)?);
    args.extend([
        "--wayland-sock".into(), format!("{ds}/display.sock"),
        // drm = the msm native context (Mesa); cross-domain = gralloc: the guest's minigbm asks the host to allocate, our
        // crosvm allocates with minigbm's msm backend and returns the exact layout + modifier
        "--gpu".into(), format!("backend=virglrenderer,context-types=drm:cross-domain,egl=true,gles=true{},{displays}", env_or("MSHIP_VM_GPU_EXTRA", "")),
        kernel.to_string_lossy().into(),
    ]);
    let mut cmd = Command::new(CROSVM);
    cmd.args(&args).env("LD_LIBRARY_PATH", GPU_LIBS).env("EGL_PLATFORM", "surfaceless").envs(crate::alarm_env(&vm.conf))
        // the guest's Mesa compiles the shaders; the host's has nothing to cache
        .env("MESA_SHADER_CACHE_DISABLE", "true");
    let mut child = crate::spawn_vmm(&mut cmd)?;
    println!("{}: crosvm {}", vm.name, child.id());
    vm.lend_when_shown(child.id());
    let status = child.wait().map_err(err)?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_but_off_is_on() {
        let l = |m: &str| display_on(&format!("[   12.3] VIRTUAL_DEVICE_DISPLAY_POWER_MODE_CHANGED display=0 mode={m}\r"));
        assert_eq!(["OFF", "ON", "DOZE", "DOZE_SUSPEND", "ON_SUSPEND", "NEW"].map(l), [Some(false), Some(true), Some(true), Some(true), Some(true), None]);
        assert_eq!(display_on("mode=OFF"), None);
    }
}
