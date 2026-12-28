//! A Linux VM under crosvm (platform efi-virt-arm64): its own kernel, on the display its handles name.
//!
//! - display: the one the VM's display handles name (mship_core::device::vm_output, a VM's page › Hardware): the
//!   external display (USB-C DisplayPort, display-ext) while it holds that and a monitor is connected, else the
//!   panel (display). virtio-gpu starts without a display; the guest gets one at that display's mode (the monitor's
//!   preferred mode, or the panel's size and density) through `crosvm gpu add-displays` (the virtio-gpu display
//!   event, as a real hotplug), and a new one when the target changes (a handle given or taken, a monitor plugged or
//!   unplugged). crosvm draws into the VM's presenter, which leases that display (it follows the same handles).
//! - touch and the phone's buttons (power, volume, wake: a buttons device, not a keyboard) through mship-inputd,
//!   reaching the VM while it holds the panel; keyboard and mouse: a monitor's / dock's USB devices (hardware item
//!   usb, crosvm xHCI via crosvm.sock)
//! - kernel parameters: root=/dev/vda1 (unless boot.params names root=) rootfstype=ext4 rootwait console=hvc0
//!   <boot.params, default "ro quiet splash">
//! - network: one card (mship_core::vmnet), online while the VM holds the shared internet (mship-net)
//! - GPU: virtio-gpu DRM native context (the guest's Mesa freedreno drives the host Adreno through our
//!   virglrenderer's msm renderer, as PixelOS), cross-domain for buffer allocation; virgl too, for the 2D buffers of
//!   the boot splash and console
//! - boot: the VM's own kernel (vm.json boot.kernel, from its package; the Ubuntu VM's has every driver built in,
//!   mothershipOS's guest drivers too; no modules, no initrd), straight onto the disk's first partition
//! - sound: virtio-snd from vhost-device-sound (ALSA), played on the external display's audio (DisplayPort over
//!   USB-C: the card's MultiMedia2 routed to DISPLAY_PORT_RX); none on the panel yet
//! - battery: the phone's battery and charging state (mship.battery, read only): crosvm's goldfish battery, fed by
//!   mship-battery; the guest kernel's goldfish_battery driver makes it the power_supply devices `battery` and `ac`
//!   that UPower and GNOME read, as on hardware
//! - console: serial.log (hvc0)

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mship_core::api::Op;
use mship_core::uevent::{poll, read_uevent, uevents};

use crate::{CROSVM, GPU_LIBS, INPUTD, PRESENTER, Res, Vm, camera_nodes, daemon, env_or, err, log_file, net_args, signal, sway, video_decoder, wait_for};

/// The guest's buttons device (crosvm `--input custom`): power, volume, wake (mship-inputd sends these on keys.sock)
const BUTTONS: &str = r#"{"name": "mothership buttons", "serial_name": "mship-buttons",
 "events": [{"event_type": "EV_KEY", "event_type_code": 1,
             "supported_events": {"KEY_VOLUMEDOWN": 114, "KEY_VOLUMEUP": 115, "KEY_POWER": 116, "KEY_WAKEUP": 143}}]}"#;

const VHOST_SOUND: &str = "/usr/local/bin/vhost-device-sound";
/// where releases before 2026.1's VM packages put the guests' kernel (VMs installed then name none)
const OLD_GUEST_KERNEL: &str = "/usr/share/mothership/guest/Image";
/// The external display's audio for the VM's sound backend: a dmix on the DisplayPort PCM (device.json dp_audio:
/// {"card": "<ALSA card id>", "device": n, "mixer": [["<control>", "<value>"], ...]}: the routes `amixer cset` sets
/// first; without it the VM gets no DisplayPort audio).
fn asoundrc() -> Option<String> {
    let c = &mship_core::device::conf()["dp_audio"];
    let card = c["card"].as_str()?;
    let dev = c["device"].as_u64().unwrap_or(0);
    Some(format!("pcm.mship_dp_mix {{ type dmix; ipc_key 5678293; ipc_perm 0660; slave {{ pcm \"hw:CARD={card},DEV={dev}\"; rate 48000; channels 2; format S16_LE; period_size 1024; buffer_size 4096 }} }}
pcm.!default {{ type asym; playback.pcm {{ type plug; slave.pcm \"mship_dp_mix\" }} capture.pcm \"null\" }}
ctl.!default {{ type hw; card {card} }}
"))
}

/// A connector's sysfs file (e.g. "DP-1", "modes").
fn connector_file(conn: &str, file: &str) -> Option<String> {
    std::fs::read_dir("/sys/class/drm").ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("card") && n.ends_with(&format!("-{conn}")) { std::fs::read_to_string(e.path().join(file)).ok() } else { None }
    })
}

/// Keep the DP device open (silence into the dmix) while the VM runs: the sound backend opens and closes its streams
/// in quick succession, and a DisplayPort PCM reopened within ~0.5 s of its close fails (the DSP's AFE port start
/// times out); the clients then only come and go on the dmix. Reopened when it ends (a DP modeset stops it).
fn hold_dp(vm: &Arc<Vm>, audio: &Path) -> Arc<Mutex<Option<u32>>> {
    let cur = Arc::new(Mutex::new(None));
    let (me, cur2, home) = (vm.clone(), cur.clone(), audio.to_path_buf());
    std::thread::spawn(move || {
        while !me.stop.load(Ordering::Relaxed) {
            if mship_core::device::external_output().is_none() {
                std::thread::sleep(Duration::from_secs(2)); // no monitor: no DisplayPort audio to hold
                continue;
            }
            let log = std::fs::OpenOptions::new().append(true).create(true).open(me.path("sound.log"));
            let mut c = Command::new("aplay");
            c.args(["-q", "-D", "mship_dp_mix", "-t", "raw", "-f", "S16_LE", "-c", "2", "-r", "48000", "/dev/zero"])
                .env("HOME", &home)
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            if let Ok(l) = log {
                c.stderr(l);
            }
            if let Ok(mut child) = c.spawn() {
                *cur2.lock().unwrap() = Some(child.id());
                let _ = child.wait();
                *cur2.lock().unwrap() = None;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    cur
}

fn gpu(vm: &Vm, args: &[String]) -> bool {
    let sock = vm.dir.join("crosvm.sock");
    Command::new(CROSVM).arg("gpu").args(args).arg(&sock).env("LD_LIBRARY_PATH", GPU_LIBS)
        .stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// The guest display a target needs: (mode "W,H", dpi). The external display at its monitor's preferred mode, the
/// panel at its size and density.
fn display_for(target: &str) -> Option<(String, u32)> {
    if target == mship_core::device::panel_output() {
        let p = crate::panel();
        return Some((format!("{},{}", p.width, p.height), p.dpi));
    }
    let mode = connector_file(target, "modes")?.lines().next()?.to_string();
    let (w, h) = mode.split_once('x')?;
    Some((format!("{w},{h}"), 160))
}

/// The guest's display follows the VM's display handles: the display they name gets a guest display at its mode
/// (virtio-gpu tells the guest, which reconfigures as on a real hotplug); another target -> the old one out, a new one
/// in. With no target (the VM not shown) the guest keeps its display. Kernel uevents (a monitor's hotplug) and a
/// tick (the handles) wake it. While the VM holds display-ext, the external display is offered to its presenter
/// again whenever a monitor is connected and not leased.
fn follow_display(vm: &Arc<Vm>, vm_pid: u32) {
    let me = vm.clone();
    std::thread::spawn(move || {
        let ue = uevents().ok();
        let mut shown: Option<(String, u32)> = None;
        while signal(vm_pid, 0) && !me.stop.load(Ordering::Relaxed) {
            let target = mship_core::device::vm_output(&me.dir);
            let want = target.as_deref().and_then(display_for);
            if want.is_some() && want != shown && me.dir.join("crosvm.sock").exists() {
                if shown.is_some() && gpu(&me, &["remove-displays".into(), "--display-id=0".into()]) {
                    println!("{}: display removed", me.name);
                    shown = None;
                }
                if let Some((mode, dpi)) = &want
                    && shown.is_none()
                    && gpu(&me, &["add-displays".into(), format!("--gpu-display=mode=windowed[{mode}],dpi=[{dpi},{dpi}],refresh-rate=60")])
                {
                    println!("{}: display added ({mode} for {})", me.name, target.as_deref().unwrap_or(""));
                    shown = want.clone();
                }
            }
            let ext = mship_core::device::external_output();
            if ext.is_some() && target == ext && daemon(Op::HandoverStatus).is_some_and(|h| h["display-ext"] == me.dir_str().as_str()) {
                let log = std::fs::read_to_string(me.path("display.log")).unwrap_or_default();
                let last = log.lines().rev().find(|l| l.contains("lease granted") || l.contains("lease finished"));
                if !last.is_some_and(|l| l.contains("lease granted")) {
                    let e = ext.unwrap_or_default();
                    sway(&format!("lease_output {e} off"));
                    sway(&format!("lease_output {e} on"));
                }
            }
            match &ue {
                Some(fd) => {
                    use std::os::fd::AsRawFd;
                    poll(&[fd.as_raw_fd()], Some(Duration::from_secs(1)));
                    while read_uevent(fd.as_raw_fd()).is_some() {}
                    std::thread::sleep(Duration::from_millis(300)); // the connector's modes settle after its uevent
                }
                None => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    });
}

pub fn run(vm: &Arc<Vm>) -> Res<i32> {
    let d = vm.dir.clone();
    let ds = vm.dir_str();
    // first start of a new VM: cloud-init's NoCloud seed over HTTP on the host's address on the VM's internet card
    // (there once the shared internet is attached: the server waits for it)
    let mut ds_param = String::new();
    if d.join("seed").is_dir() && !d.join("seed/used").exists() {
        let (ip, _, _) = mship_core::vmnet::internet_addrs(vm.conf["cid"].as_u64().unwrap_or(4) as u32);
        crate::seed::serve(d.join("seed"), &format!("{ip}:8123"), vm.stop.clone())?;
        ds_param = format!(" ds=nocloud;s=http://{ip}:8123/");
    }
    let params = vm.conf["boot"]["params"].as_str().unwrap_or("ro quiet splash");
    // boot.params may name the root device itself (root=...); else the disk's first partition
    let root = if params.split_whitespace().any(|p| p.starts_with("root=")) { String::new() } else { "root=/dev/vda1 ".into() };
    for f in ["display.sock", "crosvm.sock", "sound.sock", "touch.sock", "keys.sock", "input.ctl"] {
        let _ = std::fs::remove_file(d.join(f));
    }
    let _ = std::fs::remove_file(d.join(mship_core::device::DISPLAY_HELD)); // mothershipd writes it as it lends
    // touch + volume keys + power key, reach the VM only while it holds the panel
    let (touch, keys, pwr) = crate::input_devices();
    let log = log_file(&d, "inputd")?;
    vm.helpers.spawn("inputd", Command::new(INPUTD).args([&ds, &touch, &keys, &pwr])
        .stdout(log.try_clone().map_err(err)?).stderr(log))?;
    wait_for(&d.join("keys.sock"), 30);
    // the phone's buttons as a phone's, not a keyboard: a guest takes a full keyboard for a hardware one (Sailfish
    // OS then hides its on-screen keyboard, and its mce reads the power key only from a buttons device)
    std::fs::write(d.join("buttons.json"), BUTTONS).map_err(err)?;
    // the presenter shows the VM on the display its handles name (MSHIP_VM_DIR); copy: it scans out its own GPU
    // copy of each frame (the guest's flips complete at once and it would draw into the buffer still on screen)
    let log = log_file(&d, "display")?;
    vm.helpers.spawn("presenter", Command::new(PRESENTER).arg(d.join("display.sock"))
        .env("MSHIP_VM_DIR", &ds)
        .env("MSHIP_VM_PRESENT", env_or("MSHIP_VM_PRESENT", "copy"))
        .stdout(log.try_clone().map_err(err)?).stderr(log))?;
    wait_for(&d.join("display.sock"), 30);

    // sound: the backend opens ALSA "default", which its own config makes the DisplayPort device. dmix: the backend
    // keeps a placeholder open per stream while it opens the real one; plug: the guest's rate, channels and format;
    // capture: none (DP has no input)
    let rc = asoundrc();
    let sound = env_or("MSHIP_VM_SOUND", "1") != "0" && rc.is_some();
    let audio = d.join("audio");
    let mut snd = vec![];
    let holder = if sound {
        std::fs::create_dir_all(&audio).map_err(err)?;
        std::fs::write(audio.join(".asoundrc"), rc.unwrap_or_default()).map_err(err)?;
        let log = log_file(&d, "sound")?;
        let dp = &mship_core::device::conf()["dp_audio"];
        for m in dp["mixer"].as_array().into_iter().flatten() {
            let (Some(name), Some(v)) = (m[0].as_str(), m[1].as_str()) else { continue };
            let _ = Command::new("amixer").args(["-q", "-c", dp["card"].as_str().unwrap_or_default(), "cset", &format!("name={name}"), v])
                .stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        let holder = hold_dp(vm, &audio);
        std::thread::sleep(Duration::from_secs(1));
        vm.helpers.spawn("sound", Command::new(VHOST_SOUND).args(["--socket", &format!("{ds}/sound.sock"), "--backend", "alsa"])
            .env("HOME", &audio).env("RUST_LOG", env_or("MSHIP_VM_SOUND_LOG", "warn"))
            .stdout(log.try_clone().map_err(err)?).stderr(log))?;
        // max-queue-size: the backend takes at most 64 entries a queue (crosvm offers 32768 by default)
        if wait_for(&d.join("sound.sock"), 30) {
            snd = vec!["--vhost-user".to_string(), format!("type=sound,socket={ds}/sound.sock,max-queue-size=64")];
        }
        Some(holder)
    } else {
        None
    };
    // on the way out: the sound stream first (DP audio left playing delays the DP pipe's shutdown), then the
    // presenter while it still holds its lease (it switches its pipe off on the way out, which it can't once the
    // lease is revoked); then the hardware goes back
    *vm.before_release.lock().unwrap() = Some(Box::new(move |vm: &Vm| {
        if let Some(pid) = holder.and_then(|h| *h.lock().unwrap()) {
            signal(pid, libc::SIGTERM);
        }
        vm.helpers.stop("sound", Duration::from_secs(1));
        vm.helpers.stop("presenter", Duration::from_secs(3));
    }));

    let mut args: Vec<String> = vec![
        "--log-level=info".into(), "run".into(), "--name".into(), vm.name.clone(), "--disable-sandbox".into(),
        "--params".into(), format!("{root}rootfstype=ext4 rootwait console=hvc0 {params}{ds_param}"),
        "--block".into(), format!("path={ds}/{}", vm.conf["boot"]["disk"].as_str().unwrap_or("hdd.raw")),
        format!("--serial=type=file,path={ds}/serial.log,hardware=virtio-console,num=1,console=true"),
        "--vsock".into(), format!("cid={}", vm.conf["cid"].as_u64().unwrap_or(4)),
        "--wayland-sock".into(), format!("{ds}/display.sock"),
        // virgl2: rutabaga starts virglrenderer's GL renderer only with it (the 2D buffers of the boot splash and the
        // console); the guest's Mesa still takes the DRM native context
        // no display until the VM holds one (follow_display)
        "--gpu".into(), "backend=virglrenderer,context-types=virgl:virgl2:drm:cross-domain,egl=true,gles=true,no-display=true".into(),
        "--socket".into(), format!("{ds}/crosvm.sock"),
        crate::panel_args(&ds, &crate::panel(), "60").1,
        format!("--input=custom[path={ds}/keys.sock,config-path={ds}/buttons.json]"),
    ];
    args.extend(net_args(vm)?);
    args.extend(vm.pool_args());
    args.extend(snd);
    // battery slot (mship.battery): goldfish battery our crosvm feeds from mship-battery
    if vm.conf["slots"]["battery"].is_object() {
        args.extend(["--battery".into(), "type=goldfish".into()]);
    }
    // HW video decode (mship.video): the host Venus decoder via virtio-media (built into the guest kernel)
    if env_or("MSHIP_VM_VIDEO", "1") != "0"
        && let Some(v) = video_decoder()
    {
        args.push(format!("--v4l2-proxy={v}"));
    }
    // cameras (mship.camera): one V4L2 capture device each, also via virtio-media
    if vm.conf["slots"]["camera"].is_object() {
        args.extend(camera_nodes(&vm.name).into_iter().map(|n| format!("--v4l2-proxy={n}")));
    }
    // the VM's own kernel (vm.json boot.kernel: its package ships it)
    let kernel = vm.conf["boot"]["kernel"].as_str().map(|k| vm.path(k)).unwrap_or_else(|| OLD_GUEST_KERNEL.into());
    if !kernel.exists() {
        return Err(format!("{}: no kernel (vm.json boot.kernel)", kernel.display()));
    }
    args.push(kernel.to_string_lossy().into());
    let mut child = crate::spawn_vmm(Command::new(CROSVM).args(&args).env("LD_LIBRARY_PATH", GPU_LIBS))?;
    println!("{}: crosvm {}", vm.name, child.id());
    // what is assigned to the VM (a VM's page › Hardware), once crosvm is up: its display handles then give it a
    // display (follow_display)
    let (me, pid) = (vm.clone(), child.id());
    std::thread::spawn(move || {
        if wait_for(&me.dir.join("crosvm.sock"), 300) && signal(pid, 0) {
            daemon(Op::HandoverGive { vm: me.dir_str(), items: vec![] });
        }
    });
    follow_display(vm, child.id());
    let status = child.wait().map_err(err)?;
    Ok(status.code().unwrap_or(1))
}
