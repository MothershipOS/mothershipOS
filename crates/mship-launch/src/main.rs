//! mship-launch: run a VM from its directory (`mship-launch <vm dir>`, or $MSHIP_VM_DIR). mothershipd starts it as
//! the session user in the session's environment (vm.json "launcher"); it is the VM's process (run.pid) until the
//! VM ends.
//!
//! By the manifest's platform: cuttlefish-arm64 ([`android`]: PixelOS on the panel) or efi-virt-arm64 ([`linux`]:
//! a desktop Linux on the external display). Both run crosvm with the VM's presenter (mship-presenter: the display
//! through a DRM lease), lend the VM its assigned hardware once crosvm's window is up, and give it back on the way
//! out (other VMs keep theirs).

mod android;
mod linux;
mod seed;
mod slots;

use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mship_core::api::{Op, When};
use serde_json::{Value, json};

pub const PRESENTER: &str = "/usr/local/bin/mship-presenter";
pub const INPUTD: &str = "/usr/local/bin/mship-inputd";
pub const CROSVM: &str = "/opt/mship-gpu/bin/crosvm";
pub const GPU_LIBS: &str = "/opt/mship-gpu/lib";

pub type Res<T> = Result<T, String>;

pub fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// An environment override (MSHIP_VM_*), else the default.
pub fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.into())
}

/// The panel a VM's display takes (mship_core::device); a 1080x1920 one when none is found.
pub fn panel() -> mship_core::device::Panel {
    mship_core::device::panel().unwrap_or(mship_core::device::Panel {
        output: "DSI-1".into(), card: "/dev/dri/card0".into(), width: 1080, height: 1920, refresh_hz: 60, dpi: 400, scale: 2.0,
    })
}

/// The kernel's verdict on this phone's CPUs. It is about the CPUs, whatever the host's own kpti= says: "Not affected"
/// only when every core is (its CSV3, or a core known to be safe).
const MELTDOWN: &str = "/sys/devices/system/cpu/vulnerabilities/meltdown";

/// A guest's kernel parameters on this phone. On CPUs that Meltdown doesn't affect, kpti=0: the guest would turn page
/// table isolation on for KASLR alone, at a cost for every system call. On others the guest decides (it isolates). A
/// kpti= of the package's doesn't count: a package is the same on every phone.
pub fn guest_params(package: &str) -> String {
    on_cpus(package, &std::fs::read_to_string(MELTDOWN).unwrap_or_default())
}

/// crosvm gives the VM a clock whose alarm wakes it (crosvm patch 0015) if its vm.json has the slot mship.alarm.
pub fn alarm_env(conf: &serde_json::Value) -> Option<(&'static str, &'static str)> {
    conf["slots"].as_object()?.values().any(|x| x["contract"] == "mship.alarm").then_some(("MSHIP_RTC_ALARM", "1"))
}

fn on_cpus(package: &str, meltdown: &str) -> String {
    let safe = meltdown.trim() == "Not affected";
    package.split_whitespace().filter(|w| !w.starts_with("kpti=")).chain(safe.then_some("kpti=0")).collect::<Vec<_>>().join(" ")
}

/// The touch device's name in the guest (mship.touch): the same on every phone.
pub const TOUCH_NAME: &str = "mship-touch";
/// The buttons device's name in the guest (mship.keys).
pub const KEYS_NAME: &str = "mship-keys";

/// mship-inputd's devices, as event nodes (comma-separated): the touchscreen, the volume keys' devices, and what wakes
/// the phone (power key, wake gesture). MSHIP_VM_TOUCH / MSHIP_VM_KEYS / MSHIP_VM_POWER override them.
pub fn input_devices() -> (String, String, String) {
    use mship_core::device;
    let touch = env_or("MSHIP_VM_TOUCH", &device::touchscreen().map(|t| t.node).unwrap_or_default());
    let keys = env_or("MSHIP_VM_KEYS", &device::nodes(&device::volume_keys()));
    let power = env_or("MSHIP_VM_POWER", &device::nodes(&device::power_keys()));
    (touch, keys, power)
}

/// The phone's vibration motor for mship-inputd, if the VM has the slot mship.vibrator; else empty.
pub fn vibrator(conf: &Value) -> String {
    let slot = conf["slots"].as_object().is_some_and(|s| s.values().any(|x| x["contract"] == "mship.vibrator"));
    let node = || env_or("MSHIP_VM_VIBRATOR", &mship_core::device::vibrator().map(|v| v.node).unwrap_or_default());
    if slot { node() } else { String::new() }
}

/// crosvm's display for the panel.
pub fn display_arg(p: &mship_core::device::Panel, hz: &str) -> String {
    format!("displays=[[mode=windowed[{},{}],dpi=[{dpi},{dpi}],refresh-rate={hz}]]", p.width, p.height, dpi = p.dpi)
}

/// The guest's touchscreen (mship.touch): crosvm's own multi-touch device ends one past the last pixel and has no
/// ABS_MT_TOOL_TYPE, so its guest never saw that a contact was cancelled.
fn touch_config(p: &mship_core::device::Panel) -> Value {
    let (x, y) = (p.width - 1, p.height - 1);
    let axes = [("ABS_MT_SLOT", 0x2f, 10), ("ABS_MT_TRACKING_ID", 0x39, 0xffff), ("ABS_MT_TOOL_TYPE", 0x37, 2),
                ("ABS_MT_POSITION_X", 0x35, x), ("ABS_MT_POSITION_Y", 0x36, y), ("ABS_X", 0, x), ("ABS_Y", 1, y)];
    let codes: serde_json::Map<String, Value> = axes.iter().map(|(n, c, _)| (n.to_string(), json!(c))).collect();
    json!({
        "name": TOUCH_NAME, "serial_name": TOUCH_NAME, "properties": {"INPUT_PROP_DIRECT": 1},
        "events": [{"event_type": "EV_KEY", "event_type_code": 1, "supported_events": {"BTN_TOUCH": 330}},
                   {"event_type": "EV_ABS", "event_type_code": 3, "supported_events": codes}],
        "axis_info": axes.iter().map(|(n, c, max)| json!({"axis": n, "axis_code": c, "min": 0, "max": max})).collect::<Vec<_>>(),
    })
}

/// The guest's buttons device (mship.keys): the phone's buttons as a phone's, not a keyboard. A guest takes a full
/// keyboard for a hardware one (Android and Sailfish OS then hide their on-screen keyboard, and Sailfish's mce reads
/// the power key only from a buttons device).
fn buttons_config(name: &str) -> Value {
    json!({
        "name": name, "serial_name": "mship-buttons",
        "events": [{"event_type": "EV_KEY", "event_type_code": 1,
                    "supported_events": {"KEY_VOLUMEDOWN": 114, "KEY_VOLUMEUP": 115, "KEY_POWER": 116, "KEY_WAKEUP": 143}}],
    })
}

/// crosvm's `--input`s for the panel's touchscreen, the phone's buttons and its vibration motor (if mship-inputd has it),
/// their descriptions written into the VM's directory. mship-inputd serves the sockets there.
pub fn input_args(dir: &Path, p: &mship_core::device::Panel, buttons: &str) -> Res<Vec<String>> {
    let arg = |sock: &str, file: &str, conf: Value| {
        let path = dir.join(file);
        std::fs::write(&path, conf.to_string()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok::<_, String>(format!("--input=custom[path={},config-path={}]", dir.join(sock).display(), path.display()))
    };
    let mut args = vec![arg("touch.sock", "touch.json", touch_config(p))?, arg("keys.sock", "buttons.json", buttons_config(buttons))?];
    if dir.join("vibrator.sock").exists() {
        args.push(arg("vibrator.sock", "vibrator.json", mship_core::vibrator::config())?);
    }
    Ok(args)
}

/// The VM's camera slot (mship.camera): mship-camera's nodes for it, in camera order (the guest sees them as V4L2
/// capture devices through virtio-media, in this order).
pub fn camera_nodes(vm: &str) -> Vec<String> {
    let run = format!("/run/user/{}", unsafe { libc::getuid() });
    camera_nodes_of(vm, Path::new("/run/mothership/camera"), Path::new("/run/mothership/camera.sock"), Path::new(&run), Duration::from_secs(2))
}

/// mship-camera makes a new VM's nodes when it next looks for VMs, every 10 s or when it is asked something: so it is
/// asked first. Without an answer in time the VM starts with the nodes there are.
fn camera_nodes_of(vm: &str, nodes: &Path, ctl: &Path, run: &Path, timeout: Duration) -> Vec<String> {
    if let Err(e) = mship_core::ctl::request_from(run, ctl, "status", timeout) {
        eprintln!("cameras: mship-camera doesn't answer ({e}); a new VM may have none until its next start");
    }
    let mut links: Vec<PathBuf> = std::fs::read_dir(nodes.join(vm))
        .into_iter().flatten().flatten().map(|e| e.path()).collect();
    links.sort();
    links.iter().filter_map(|l| std::fs::canonicalize(l).ok()).map(|p| p.to_string_lossy().into_owned()).collect()
}

pub const VHOST_SOUND: &str = "/usr/local/bin/vhost-device-sound";
/// Entries of the sound device's virtqueues, for its backend and crosvm (which offers 32768 by default): a guest period
/// takes three, and all streams of a direction share a queue. A backend without `--queue-size` (it stands 64) refuses the
/// option and ends: the VM starts without sound.
pub const SOUND_QUEUE: &str = "1024";

/// mship.audio 1.0: the guest's streams, in stream (= guest PCM device) order: direction, the VM's node suffix,
/// description. Outputs play into the VM's sink `mship-vm-<vm>.<suffix>`, inputs record from its source of that name.
pub const AUDIO_STREAMS: &[(&str, &str, &str)] = &[
    ("out", "speaker", "speaker"),
    ("out", "earpiece", "earpiece"),
    ("out", "headset", "headset"),
    ("in", "mic", "microphone"),
    ("in", "backmic", "back microphone"),
    ("in", "headsetmic", "headset microphone"),
];
/// the headset jack: headphone switch on the headset output (stream 2), mic switch on the headset mic (stream 5)
const AUDIO_JACKS: &str = "2:hp,5:mic";

/// The backend's ALSA PCMs (mship_pcm<stream>): each stream into / from its own PipeWire node of the VM.
fn audio_asoundrc(base: &str) -> String {
    AUDIO_STREAMS.iter().enumerate()
        .map(|(i, (_, suffix, _))| format!("pcm.mship_pcm{i} {{ type plug; slave.pcm \"pipewire:NODE={base}.{suffix}\" }}\n"))
        .collect()
}

/// In a child before its program starts.
fn prctl(option: libc::c_int, value: libc::c_ulong) -> std::io::Result<()> {
    if unsafe { libc::prctl(option, value, 0, 0, 0) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// `cmd` ends with this launcher, however that ends (`sig`; the kernel sends it when the thread that spawns `cmd` ends, so
/// that thread has to live as long), and listens to signals: on_signals blocks them here, and a child inherits that.
pub fn ends_with_us(cmd: &mut Command, sig: libc::c_int) -> &mut Command {
    let me = std::process::id() as i32;
    unsafe {
        cmd.pre_exec(move || {
            prctl(libc::PR_SET_PDEATHSIG, sig as libc::c_ulong)?;
            // the launcher died before the prctl
            if libc::getppid() != me {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        })
    }
}

/// Run pw-loopback with `args` while the VM runs: it ends with PipeWire (a session restart), and the VM's stream then
/// has nothing to play into or record from (it never falls back to another node) until it is back. The kernel ends it
/// with this launcher.
fn supervise_loopback(vm: &Vm, args: Vec<String>, runtime: &str, log: &std::fs::File) -> Res<()> {
    let (stop, rt, lb_log) = (vm.stop.clone(), runtime.to_string(), log.try_clone().map_err(err)?);
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let mut cmd = Command::new("pw-loopback");
            let child = ends_with_us(&mut cmd, libc::SIGKILL).args(&args).env("XDG_RUNTIME_DIR", &rt)
                .stdin(Stdio::null()).stdout(Stdio::null())
                .stderr(lb_log.try_clone().map(Stdio::from).unwrap_or(Stdio::null())).spawn();
            let Ok(mut child) = child else {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            let _ = child.wait();
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    Ok(())
}

/// The VM's audio slot (mship.audio 1.x): a virtio-snd device (vhost-device-sound) with one stream per phone audio
/// device (AUDIO_STREAMS) and the headset jack, so the guest routes like on the phone. Each stream plays into / records
/// from its own PipeWire node of the VM, `mship-vm-<vm>.<device>` (pw-loopbacks, helpers of this VM); mship-audio links
/// them to the phone's devices the VM holds (speaker, earpiece, headset, microphone), to silence otherwise, and tells
/// the backend the jack state (`<vm dir>/audio/jacks`). The streams never fall back to other nodes. The crosvm
/// arguments for the device; none without the slot or when its backend does not come up.
pub fn audio_slot(vm: &Vm) -> Res<Vec<String>> {
    let slot = vm.conf["slots"].as_object().is_some_and(|s| s.values().any(|x| x["contract"] == "mship.audio"));
    if !slot || env_or("MSHIP_VM_SOUND", "1") == "0" {
        return Ok(vec![]);
    }
    let base = format!("mship-vm-{}", vm.name);
    let home = vm.dir.join("audio");
    std::fs::create_dir_all(&home).map_err(err)?;
    std::fs::write(home.join(".asoundrc"), audio_asoundrc(&base)).map_err(err)?;
    std::fs::write(home.join("jacks"), "hp=0 mic=0\n").map_err(err)?;
    let _ = std::fs::remove_file(home.join("controls")); // the call controls, set by the guest: not the last run's
    let sock = vm.dir.join("sound.sock");
    let _ = std::fs::remove_file(&sock);
    let runtime = format!("/run/user/{}", unsafe { libc::getuid() });
    // what the phone's audio shows it as; quotes and backslashes would end the string it goes into
    let title = mship_core::vmconf::shown_name(Path::new("/"), &vm.name, vm.conf["name"].as_str()).replace(['"', '\\'], "");
    let log = log_file(&vm.dir, "sound")?;
    for (dir, suffix, what) in AUDIO_STREAMS {
        let node = format!("{base}.{suffix}");
        let args = if *dir == "out" {
            // a sink; its output `.out` is linked by mship-audio. Passive output: the phone's device only runs while
            // the guest plays into it
            vec![
                "-n".to_string(), node.clone(),
                "--capture-props".into(), format!("{{ media.class=Audio/Sink node.name={node} node.description=\"{title} {what}\" \
                                                  node.virtual=true priority.session=0 priority.driver=0 }}"),
                "--playback-props".into(), format!("{{ node.name={node}.out node.description=\"{title} {what}\" \
                                                   node.autoconnect=false node.dont-reconnect=true node.passive=true }}"),
            ]
        } else {
            // a mono source; its input `-in` is linked by mship-audio. Passive input: the phone's mic only runs while
            // the guest records
            vec![
                "-n".to_string(), node.clone(), "-c".into(), "1".into(), "-m".into(), "[ MONO ]".into(),
                "--capture-props".into(), format!("{{ node.name={node}-in node.description=\"{title} {what}\" \
                                                  node.autoconnect=false node.dont-reconnect=true node.passive=true }}"),
                "--playback-props".into(), format!("{{ media.class=Audio/Source node.name={node} node.description=\"{title} {what}\" \
                                                   node.virtual=true priority.session=0 priority.driver=0 }}"),
            ]
        };
        supervise_loopback(vm, args, &runtime, &log)?;
    }
    let streams: Vec<&str> = AUDIO_STREAMS.iter().map(|(d, _, _)| *d).collect();
    let mut sound = Command::new(VHOST_SOUND);
    // no huge pages: it touches a few kB of its heap and of the guest's RAM, each of which would become 2 MB
    unsafe { sound.pre_exec(|| prctl(libc::PR_SET_THP_DISABLE, 1)) };
    vm.helpers.spawn("sound", sound
        .args(["--socket", &sock.to_string_lossy(), "--backend", "alsa", "--queue-size", SOUND_QUEUE])
        .env("HOME", &home).env("XDG_RUNTIME_DIR", &runtime)
        .env("MSHIP_SOUND_STREAMS", streams.join(","))
        .env("MSHIP_SOUND_JACKS", AUDIO_JACKS)
        .env("MSHIP_SOUND_CONTROLS", "1")
        // the targets are per stream, in the ALSA configuration
        .env("PIPEWIRE_PROPS", format!("{{ node.dont-fallback=true node.dont-reconnect=true application.name=\"{title}\" }}"))
        .env("RUST_LOG", env_or("MSHIP_VM_SOUND_LOG", "warn"))
        .stdout(log.try_clone().map_err(err)?).stderr(log))?;
    if !wait_for(&sock, 30) {
        println!("{}: no sound device (vhost-device-sound did not start: sound.log)", vm.name);
        return Ok(vec![]);
    }
    let jack = serve_jack_switches(vm, &home.join("jacks"))?;
    Ok(vec![
        "--vhost-user".into(), format!("type=sound,socket={},max-queue-size={SOUND_QUEUE}", sock.display()),
        format!("--input=switches[path={}]", jack.display()),
    ])
}

/// The headset jack as input switches (SW_HEADPHONE_INSERT, SW_MICROPHONE_INSERT) of a virtio-input switches device,
/// as on a phone: the guest's virtio-snd jacks are phantom jacks (ALSA controls, no input device), and Android's wired
/// accessory handling (and a Linux desktop's) wants the switches. crosvm connects to `<vm dir>/jack.sock`; the state
/// follows `jacks` (`hp=0|1 mic=0|1`, written by mship-audio).
fn serve_jack_switches(vm: &Vm, jacks: &Path) -> Res<PathBuf> {
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    const EV_SYN: u16 = 0;
    const EV_SW: u16 = 5;
    const SW_HEADPHONE_INSERT: u16 = 2;
    const SW_MICROPHONE_INSERT: u16 = 4;
    let path = vm.dir.join("jack.sock");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(err)?;
    let (stop, jacks) = (vm.stop.clone(), jacks.to_path_buf());
    let changes = mship_core::uevent::inotify(&[(&jacks, libc::IN_CLOSE_WRITE)]).map_err(err)?;
    let read = move || -> (bool, bool) {
        let s = std::fs::read_to_string(&jacks).unwrap_or_default();
        (s.contains("hp=1"), s.contains("mic=1"))
    };
    let event = |t: u16, c: u16, v: u32| -> [u8; 8] {
        let mut e = [0u8; 8];
        e[..2].copy_from_slice(&t.to_le_bytes());
        e[2..4].copy_from_slice(&c.to_le_bytes());
        e[4..].copy_from_slice(&v.to_le_bytes());
        e
    };
    std::thread::spawn(move || {
        // crosvm connects once at start (again after a reconnect); the state is sent on connect and on every change
        for conn in listener.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut sent: Option<(bool, bool)> = None;
            while !stop.load(Ordering::Relaxed) {
                let now = read();
                if sent != Some(now) {
                    let mut buf = Vec::with_capacity(24);
                    buf.extend(event(EV_SW, SW_HEADPHONE_INSERT, now.0 as u32));
                    buf.extend(event(EV_SW, SW_MICROPHONE_INSERT, now.1 as u32));
                    buf.extend(event(EV_SYN, 0, 0));
                    if c.write_all(&buf).is_err() {
                        break;
                    }
                    sent = Some(now);
                }
                mship_core::uevent::poll(&[changes.as_raw_fd()], None);
                mship_core::uevent::drain(changes.as_raw_fd());
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
        }
    });
    Ok(path)
}

/// The host's hardware video decoder (mship.video): the V4L2 device named "*-decoder" (e.g. qcom-venus-decoder), or
/// device.json video.decoder; by name, as its /dev/videoN index changes between boots.
pub fn video_decoder() -> Option<String> {
    video_node("decoder")
}

/// The host's hardware video encoder (mship.video): "*-encoder", or device.json video.encoder.
pub fn video_encoder() -> Option<String> {
    video_node("encoder")
}

fn video_node(kind: &str) -> Option<String> {
    let want = mship_core::device::conf()["video"][kind].as_str().map(String::from);
    let mut nodes: Vec<_> = std::fs::read_dir("/sys/class/video4linux").ok()?.flatten().collect();
    nodes.sort_by_key(|v| v.file_name());
    nodes.into_iter().find_map(|v| {
        let name = std::fs::read_to_string(v.path().join("name")).ok()?;
        let name = name.trim();
        let hit = match &want { Some(w) => name == w, None => name.ends_with(&format!("-{kind}")) };
        hit.then(|| format!("/dev/{}", v.file_name().to_string_lossy()))
    })
}

pub fn wait_for(path: &Path, tries: u32) -> bool {
    for _ in 0..tries {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    path.exists()
}

/// A log file for a helper: the previous run's kept as <name>.prev.log.
/// The vsock CID mothershipd gave the VM at this start.
fn cid(vm: &Vm) -> Res<u32> {
    Ok(mship_core::vmnet::cid(&vm.name).ok_or_else(|| format!("{}: no network (mothershipd brings it up at start)", vm.name))?)
}

/// crosvm's `--net` for each of the VM's network cards, in order (mship_core::vmnet: blank until a handle is attached).
/// The VM's network cards (mship_core::vmnet), at fixed PCI addresses in the platform's card order: the guest kernel
/// names them (eth0, eth1, ...) by PCI address, and the cards must keep their order whatever else the VM has (more
/// consoles moved them before: Cuttlefish's mobile data card, eth0, became the internet card). 00:1c.0 up: crosvm
/// places devices with an address first, the others after.
pub fn net_args(vm: &Vm) -> Res<Vec<String>> {
    let net = mship_core::vmnet::load(&vm.name).ok_or_else(|| format!("{}: no network (mothershipd brings it up at start)", vm.name))?;
    Ok(net.nics.iter().enumerate()
        .flat_map(|(i, n)| ["--net".to_string(), format!("tap-name={},mac={},pci-address=00:{:02x}.0", n.tap, n.mac, 0x1c + i)])
        .collect())
}

pub fn log_file(d: &Path, name: &str) -> Res<File> {
    let p = d.join(format!("{name}.log"));
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::rename(&p, d.join(format!("{name}.prev.log")));
    }
    File::create(&p).map_err(|e| format!("{}: {e}", p.display()))
}

/// A console log may grow to LOG_MAX (Android's logcat writes over 1 MB a minute while it is busy); then its oldest
/// LOG_CUT goes.
const LOG_MAX: u64 = 64 << 20;
const LOG_CUT: u64 = 32 << 20;

/// Cut the oldest LOG_CUT off a file that reached LOG_MAX, in place and without copying (the filesystem drops the
/// blocks): crosvm keeps its file open and appends to it.
fn cut_oldest(path: &Path) -> std::io::Result<bool> {
    if std::fs::metadata(path)?.len() < LOG_MAX {
        return Ok(false);
    }
    let f = std::fs::OpenOptions::new().write(true).open(path)?;
    match unsafe { libc::fallocate(f.as_raw_fd(), libc::FALLOC_FL_COLLAPSE_RANGE, 0, LOG_CUT as libc::off_t) } {
        0 => Ok(true),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Keep the newest part of the console logs until `stop`.
pub fn keep_newest(logs: Vec<PathBuf>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            for l in &logs {
                if let Err(e) = cut_oldest(l) {
                    println!("{}: {e}", l.display());
                }
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

/// Where a reader at `pos` continues in a file of `len` bytes: LOG_CUT earlier for each time its oldest part was cut.
fn after_cut(mut pos: u64, len: u64) -> u64 {
    while pos > len && pos >= LOG_CUT {
        pos -= LOG_CUT;
    }
    pos.min(len)
}

/// Follow a file's new lines until `stop`. It exists and is only appended to, but for its oldest part (`keep_newest`).
pub fn follow(path: PathBuf, stop: Arc<AtomicBool>, mut f: impl FnMut(&str) + Send + 'static) -> Res<()> {
    let written = mship_core::uevent::inotify(&[(&path, libc::IN_MODIFY)]).map_err(err)?;
    let mut file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    file.seek(SeekFrom::End(0)).map_err(err)?;
    let mut r = BufReader::new(file);
    std::thread::spawn(move || {
        let mut line = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            match r.read_until(b'\n', &mut line) {
                Ok(n) if n > 0 => {
                    if line.ends_with(b"\n") {
                        f(String::from_utf8_lossy(&line).trim_end());
                        line.clear();
                    }
                }
                _ => {
                    if let (Ok(pos), Ok(m)) = (r.stream_position(), r.get_ref().metadata())
                        && pos > m.len()
                    {
                        let _ = r.seek(SeekFrom::Start(after_cut(pos, m.len())));
                        continue;
                    }
                    mship_core::uevent::poll(&[written.as_raw_fd()], None);
                    mship_core::uevent::drain(written.as_raw_fd());
                }
            }
        }
    });
    Ok(())
}

/// mothershipd, best effort (the VM runs without it, only without its hardware).
pub fn daemon(op: Op) -> Option<Value> {
    match mship_core::client::call(op) {
        Ok(v) => Some(v),
        Err(e) => {
            println!("mothershipd: {e}");
            None
        }
    }
}

pub fn sway(cmd: &str) {
    if let Err(e) = mship_core::sway::Sway::session().and_then(|mut s| s.command(cmd)) {
        println!("sway: {e}");
    }
}

/// crosvm and its children inherit this. Its GPU device keeps an eventfd per fence and a dma-buf per exported buffer:
/// an Android desktop needs well over the usual soft limit of 1024 (at the limit the renderer can't export a buffer,
/// the guest's mapping fails and Mesa takes SurfaceFlinger down with it). The hard limit stays the cap.
fn raise_file_limit() {
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < l.rlim_max {
            l.rlim_cur = l.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

pub fn signal(pid: u32, sig: i32) -> bool {
    unsafe { libc::kill(pid as i32, sig) == 0 }
}

/// The VM's helper processes, stopped when the VM ends. Spawned from the main thread ([`ends_with_us`]).
#[derive(Default)]
pub struct Helpers(Mutex<Vec<(String, Child)>>);

impl Helpers {
    pub fn spawn(&self, name: &str, cmd: &mut Command) -> Res<u32> {
        // SIGTERM: the presenter switches its screen off on the way out
        let c = ends_with_us(cmd, libc::SIGTERM).stdin(Stdio::null()).spawn()
            .map_err(|e| format!("{name}: {}", mship_core::programs::failed(&cmd.get_program().to_string_lossy(), &e)))?;
        let pid = c.id();
        self.0.lock().unwrap().push((name.into(), c));
        Ok(pid)
    }

    /// SIGTERM `name` and wait for it (at most `wait`).
    pub fn stop(&self, name: &str, wait: Duration) {
        let mut v = self.0.lock().unwrap();
        for (_, c) in v.iter_mut().filter(|(n, _)| n == name) {
            signal(c.id(), libc::SIGTERM);
            let t = std::time::Instant::now();
            while t.elapsed() < wait {
                if c.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        v.retain(|(n, _)| n != name);
    }

    pub fn stop_all(&self) {
        let names: Vec<String> = self.0.lock().unwrap().iter().map(|(n, _)| n.clone()).collect();
        for n in names {
            self.stop(&n, Duration::from_secs(1));
        }
    }
}

pub type Cleanup = Box<dyn FnOnce(&Vm) + Send>;

/// What every VM run shares.
pub struct Vm {
    pub dir: PathBuf,
    pub name: String,
    pub conf: Value,
    pub helpers: Helpers,
    /// set when the VM ends: helper threads stop
    pub stop: Arc<AtomicBool>,
    /// held while cleaning up: a second caller waits for the first to finish
    cleaned: Mutex<bool>,
    /// the profile's own cleanup, before the hardware is given back
    pub before_release: Mutex<Option<Cleanup>>,
}

impl Vm {
    /// crosvm's CPU, memory and balloon arguments (mship_core::pool): vCPUs mirroring the host's CPUs, the pool's RAM
    /// (the user's memory limit, resources.cpus / resources.memory_mb cap them; MSHIP_VM_MEM overrides the RAM), part of it outside the
    /// balloon at boot. mothershipd lends the rest through the balloon (crosvm.sock); page reporting returns what
    /// the guest frees (in 2 MB blocks, so the huge pages stay whole).
    ///
    /// Also what makes a VM run near native: guest RAM in huge pages (--hugepages; dist/rootfs tmpfiles allows shmem
    /// THP), so KVM maps it in 2 MB blocks; and a GIC ITS, so virtio-pci devices use MSI-X: edge interrupts injected
    /// in the kernel and spread over the vCPUs, instead of shared level lines on vCPU 0 whose every interrupt also
    /// exits to crosvm for the ISR read (the GPU's fence round trip 245 -> 200 us, disk 4k reads 15k -> 30k IOPS).
    pub fn pool_args(&self) -> Vec<String> {
        use mship_core::pool;
        let cap = |k: &str| self.conf["resources"][k].as_u64();
        let size = std::env::var("MSHIP_VM_MEM").ok().and_then(|m| m.parse().ok())
            .unwrap_or_else(|| pool::vm_size_mb(pool::host_total_mb(), pool::memory_limit(&self.name).or(cap("memory_mb"))));
        let mut a = pool::crosvm_cpu_args(&pool::host_cpus(), cap("cpus").map(|c| c as usize));
        a.extend([
            "--mem".into(), format!("size={size}"),
            "--init-mem".into(), pool::vm_boot_mb(size).to_string(),
            "--balloon-page-reporting".into(),
            "--hugepages".into(),
            "--irqchip".into(), "kernel[allow-vgic-its]".into(),
        ]);
        a
    }

    pub fn path(&self, f: &str) -> PathBuf {
        self.dir.join(f)
    }

    pub fn dir_str(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }

    /// Lend the VM what is assigned to it, while it still runs: what doesn't need its screen or its drivers as soon as
    /// crosvm is up, the rest once crosvm has connected its display (the guest's first frame: a first boot takes
    /// minutes on a slower phone). What was refused is tried again then, or once after LEND_AGAIN: a VM may never show
    /// anything.
    pub fn lend_when_shown(self: &Arc<Self>, vm_pid: u32) {
        let me = self.clone();
        std::thread::spawn(move || {
            lend_as_it_comes_up(LEND_STEP, LEND_AGAIN,
                || signal(vm_pid, 0) && !me.stop.load(Ordering::Relaxed),
                || me.path("crosvm.sock").exists(),
                || std::fs::read_to_string(me.path("display.log")).is_ok_and(|l| l.contains("crosvm window")),
                |when| { daemon(Op::HandoverGive { vm: me.dir_str(), items: vec![], when: Some(when) }); });
        });
    }

    /// The VM ended (or the launcher was stopped): the profile's cleanup, the hardware back, the helpers stopped.
    pub fn cleanup(&self) {
        let mut cleaned = self.cleaned.lock().unwrap();
        if std::mem::replace(&mut *cleaned, true) {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(f) = self.before_release.lock().unwrap().take() {
            f(self);
        }
        // the VMM (our child) ends with us: a launcher stopped while its guest ignores the power button must not
        // leave crosvm running. Known by its program: crosvm renames its process to the VM's name (--name)
        let me = std::process::id().to_string();
        let children: Vec<u32> = std::fs::read_dir("/proc").into_iter().flatten().flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter(|p| std::fs::read_to_string(format!("/proc/{p}/stat")).ok()
                .and_then(|s| s.rsplit_once(')').map(|(_, r)| r.split_whitespace().nth(1).map(String::from)))
                .flatten().as_deref() == Some(me.as_str()))
            .filter(|p| mship_core::vmm::is_vmm(*p))
            .collect();
        for p in &children {
            signal(*p, libc::SIGTERM);
        }
        for _ in 0..50 {
            if !children.iter().any(|p| signal(*p, 0)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        for p in children.iter().filter(|p| signal(**p, 0)) {
            signal(*p, libc::SIGKILL);
        }
        daemon(Op::HandoverRelease { vm: self.dir_str() }); // only this VM's: other VMs keep theirs
        self.helpers.stop_all();
        let _ = std::fs::remove_file(self.path("crosvm.sock"));
        let _ = std::fs::remove_file(self.path("run.pid"));
    }
}

const LEND_STEP: Duration = Duration::from_millis(500);
const LEND_AGAIN: Duration = Duration::from_secs(15);

/// [`Vm::lend_when_shown`]: `give` is called when the VM is up, once more after `again` and at its first frame.
fn lend_as_it_comes_up(step: Duration, again: Duration, runs: impl Fn() -> bool, up: impl Fn() -> bool, shown: impl Fn() -> bool, mut give: impl FnMut(When)) {
    let mut first: Option<std::time::Instant> = None;
    let mut retried = false;
    while runs() {
        if shown() {
            return give(When::Shown);
        }
        match first {
            None if up() => {
                first = Some(std::time::Instant::now());
                give(When::Running);
            }
            Some(t) if !retried && t.elapsed() >= again => {
                retried = true;
                give(When::Running);
            }
            _ => {}
        }
        std::thread::sleep(step);
    }
}

/// Start the VMM from the main thread (which then waits for it): the kernel kills it if the launcher dies without its
/// cleanup, so a VM never runs on without one.
pub fn spawn_vmm(cmd: &mut Command) -> Res<std::process::Child> {
    ends_with_us(cmd, libc::SIGKILL).spawn().map_err(|e| mship_core::programs::failed(&cmd.get_program().to_string_lossy(), &e))
}

/// SIGTERM/SIGINT/SIGHUP (vm.stop, the session ending): clean up, exit 143. Blocked here, before any thread starts,
/// and taken by one thread with sigwait.
fn on_signals(vm: Arc<Vm>) {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            let mut sig = 0;
            libc::sigwait(&set, &mut sig);
            println!("signal {sig}: stopping");
            vm.cleanup();
            std::process::exit(143);
        });
    }
}

fn run() -> Res<i32> {
    let dir =std::env::args().nth(1).or_else(|| std::env::var("MSHIP_VM_DIR").ok()).ok_or("usage: mship-launch <vm dir>")?;
    let dir = Path::new(&dir).canonicalize().map_err(|e| format!("{dir}: {e}"))?;
    // mothershipd looked already; a start by hand is held to the same
    mship_core::installed::verify(&dir)?;
    let m = mship_core::manifest::load(&dir).map_err(err)?;
    let platform = m.platform().0.to_string();
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    // one instance: a second start would remove the running one's sockets and take its hardware back on exit
    if mship_core::vmm::launcher(&dir).is_some_and(|p| p != std::process::id() as i32) {
        return Err(format!("{name} is already running"));
    }
    std::fs::write(dir.join("run.pid"), format!("{}\n", std::process::id())).map_err(err)?;
    let vm = Arc::new(Vm {
        dir,
        name,
        conf: Value::Object(m.data.clone()),
        helpers: Helpers::default(),
        stop: Arc::new(AtomicBool::new(false)),
        cleaned: Mutex::new(false),
        before_release: Mutex::new(None),
    });
    // vm.json "env" (debugging, e.g. MSHIP_VM_DISPLAY_STATS): for crosvm and the helpers too; set before any thread
    if let Some(env) = vm.conf["env"].as_object() {
        for (k, v) in env {
            unsafe { std::env::set_var(k, v.as_str().unwrap_or_default()) };
        }
    }
    raise_file_limit();
    on_signals(vm.clone());
    let r = match platform.as_str() {
        "cuttlefish-arm64" => android::run(&vm),
        "efi-virt-arm64" => linux::run(&vm),
        p => Err(format!("no launcher for platform {p}")),
    };
    vm.cleanup();
    r
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("mship-launch: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gone(pid: u32) -> bool {
        (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.contains(") Z "))
        })
    }

    #[test]
    fn helpers_listen_to_sigterm_and_end_with_the_launcher() {
        let h = Arc::new(Helpers::default());
        let h2 = h.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let (end, ends) = std::sync::mpsc::channel::<()>();
        // a thread stands for the launcher, with the signals blocked as on_signals does
        let launcher = std::thread::spawn(move || {
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigfillset(&mut set);
                libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
            }
            let ids = ["a", "b"].map(|n| h2.spawn(n, Command::new("sleep").arg("60")).unwrap());
            tx.send(ids).unwrap();
            let _ = ends.recv();
        });
        let [a, b] = rx.recv().unwrap();
        signal(a, libc::SIGTERM);
        assert!(gone(a), "SIGTERM is blocked in a helper");
        assert!(signal(b, 0));
        drop(end);
        launcher.join().unwrap();
        assert!(gone(b), "a helper outlives its launcher");
        h.stop_all();
    }

    #[test]
    fn the_guests_input_devices_are_the_contracts() {
        let p = mship_core::device::Panel { output: "DSI-1".into(), card: String::new(), width: 1080, height: 2160, refresh_hz: 60, dpi: 400, scale: 2.0 };
        let t = touch_config(&p);
        let max = |code: u64| t["axis_info"].as_array().unwrap().iter().find(|a| a["axis_code"] == code).map(|a| a["max"].as_u64().unwrap());
        assert_eq!([0x35, 0x36, 0x37].map(max), [Some(1079), Some(2159), Some(2)]);
        // an axis that isn't among the events is dropped by the guest's kernel, one without a range has none
        let codes = t["events"][1]["supported_events"].as_object().unwrap();
        assert_eq!(codes.len(), t["axis_info"].as_array().unwrap().len());
        assert!(codes.values().all(|c| max(c.as_u64().unwrap()).is_some()));
        let b = buttons_config(KEYS_NAME);
        let mut keys: Vec<u64> = b["events"][0]["supported_events"].as_object().unwrap().values().map(|v| v.as_u64().unwrap()).collect();
        keys.sort();
        assert_eq!((b["name"].as_str(), keys), (Some("mship-keys"), vec![114, 115, 116, 143]));
    }

    #[test]
    fn the_vibrator_only_where_it_is() {
        let d = std::env::temp_dir().join(format!("mship-launch-vibrator-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = mship_core::device::Panel { output: "DSI-1".into(), card: String::new(), width: 1080, height: 2160, refresh_hz: 60, dpi: 400, scale: 2.0 };
        let without = input_args(&d, &p, KEYS_NAME).unwrap();
        std::fs::write(d.join("vibrator.sock"), "").unwrap(); // mship-inputd has the motor
        let with = input_args(&d, &p, KEYS_NAME).unwrap();
        let conf: Value = serde_json::from_slice(&std::fs::read(d.join("vibrator.json")).unwrap()).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!((without.len(), with.len()), (2, 3));
        assert_eq!((conf["name"].as_str(), &conf["events"][0]["supported_events"]), (Some("mship-vibrator"), &json!({"SND_VIBRATE": 7})));
        assert_eq!(vibrator(&json!({"slots": {}})), "");
    }

    #[test]
    fn hardware_follows_the_vm_as_it_comes_up() {
        let t = |ms| Duration::from_millis(ms);
        // the VM lives for `life` steps, its VMM is up at step `up`, its first frame comes at `shown`
        let given = |life: u32, up: u32, shown: Option<u32>| {
            let (step, mut got) = (std::cell::Cell::new(0), vec![]);
            lend_as_it_comes_up(t(2), t(100), || { step.set(step.get() + 1); step.get() <= life }, || step.get() >= up, || shown.is_some_and(|s| step.get() >= s), |w| got.push(w));
            got
        };
        assert_eq!(given(100, 3, Some(6)), [When::Running, When::Shown]);
        assert_eq!(given(100, 3, None), [When::Running, When::Running], "without a screen: one retry, then no more");
        assert_eq!(given(2, 3, None), [], "died before it was up");
        assert_eq!(given(100, 3, Some(2)), [When::Shown]);
    }

    #[test]
    fn a_reader_goes_on_where_it_was_after_a_cut() {
        assert_eq!(after_cut(100, 100), 100);
        assert_eq!(after_cut(LOG_MAX, LOG_MAX - LOG_CUT + 10), LOG_CUT); // 10 bytes new since the cut
        assert_eq!(after_cut(100, 7), 7); // another file under the name: from its end
    }

    #[test]
    fn page_table_isolation_follows_the_phones_cpus() {
        assert_eq!(on_cpus("audit=1 loglevel=5\n", "Not affected\n"), "audit=1 loglevel=5 kpti=0");
        for affected in ["Mitigation: PTI\n", "Vulnerable\n", ""] {
            assert_eq!(on_cpus("audit=1 kpti=0 loglevel=5", affected), "audit=1 loglevel=5");
        }
    }

    #[test]
    fn a_followed_log_is_followed_on_after_a_cut() {
        use std::io::Write;
        let p = std::env::temp_dir().join(format!("mship-launch-follow-{}", std::process::id()));
        std::fs::File::create(&p).unwrap().set_len(LOG_MAX).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        follow(p.clone(), stop.clone(), move |l| tx.send(l.to_string()).unwrap()).unwrap();
        // what a cut leaves: the file is LOG_CUT shorter, and the guest writes on at its end
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.set_len(LOG_MAX - LOG_CUT).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        f.write_all(b"mode=ON\n").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "mode=ON");
        stop.store(true, Ordering::Relaxed);
        f.write_all(b"\n").unwrap();
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_new_vm_has_its_cameras_and_no_camera_service_holds_it_up() {
        use std::os::unix::net::UnixDatagram;
        let d = std::env::temp_dir().join(format!("mship-launch-cam-{}", std::process::id()));
        let (nodes, ctl) = (d.join("camera"), d.join("camera.sock"));
        std::fs::create_dir_all(nodes.join("old")).unwrap();
        let (a, b) = (d.join("video1"), d.join("video2"));
        [&a, &b].iter().for_each(|f| std::fs::write(f, "").unwrap());
        std::os::unix::fs::symlink(&a, nodes.join("old/0-back")).unwrap();
        let list = |v: &[&PathBuf]| v.iter().map(|p| std::fs::canonicalize(p).unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let ask = |vm: &str| {
            let t = std::time::Instant::now();
            let n = camera_nodes_of(vm, &nodes, &ctl, &d, Duration::from_millis(300));
            assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
            n
        };
        // no service at all
        assert_eq!(ask("old"), list(&[&a]));
        assert!(ask("new").is_empty());
        // one that is hung: it takes no requests, and in the end its queue is full
        let hung = UnixDatagram::bind(&ctl).unwrap();
        assert_eq!(ask("old"), list(&[&a]));
        let full = UnixDatagram::unbound().unwrap();
        full.set_nonblocking(true).unwrap();
        while full.send_to(b"status", &ctl).is_ok() {}
        assert_eq!(ask("old"), list(&[&a]));
        drop(hung);
        std::fs::remove_file(&ctl).unwrap();
        // one that answers has made the new VM's nodes by then
        let s = UnixDatagram::bind(&ctl).unwrap();
        let (dir, x, y) = (nodes.join("new"), a.clone(), b.clone());
        let t = std::thread::spawn(move || {
            let mut m = [0u8; 64];
            let (n, from) = s.recv_from(&mut m).unwrap();
            assert_eq!(&m[..n], b"status");
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(&y, dir.join("1-back")).unwrap();
            std::os::unix::fs::symlink(&x, dir.join("0-front")).unwrap();
            s.send_to(b"{}", from.as_pathname().unwrap()).unwrap();
        });
        assert_eq!(ask("new"), list(&[&a, &b]));
        t.join().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_log_under_the_limit_stays() {
        let p = std::env::temp_dir().join(format!("mship-launch-log-{}", std::process::id()));
        std::fs::write(&p, b"line\n").unwrap();
        assert!(!cut_oldest(&p).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), b"line\n");
        std::fs::remove_file(&p).unwrap();
    }
}
