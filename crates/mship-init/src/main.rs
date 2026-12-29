//! mship-init: /init of the phone's initramfs (the FIT u-boot boots at EL2; built static). As PID 1:
//!
//! 1. the usual mounts, then the dev link: a USB gadget "m" (NCM network 10.42.0.2/24, gateway 10.42.0.1, and an
//!    ACM serial shell) with telnet on :2323 (busybox: the shells of the RAM host)
//! 2. the persistent root: the partition named mship-root, mounted read-only, with a boot counter
//!    (/var/lib/mship-boot/attempts, reset by mship-boot-ok.service): after 3 unfinished boots, or with `mship.ram`
//!    on the command line, the phone stays in this RAM host. Otherwise switch_root to systemd, with the kernel's
//!    modules (shipped in this initramfs, built with the kernel) on a tmpfs at the root's /usr/lib/modules/<release>:
//!    whatever the root disk has there is never used, so kernel and modules always match.
//!    A phone without that partition: on its data partition (userdata) the images in `mship-images` (images.rs), else the
//!    folder `mship-root`.
//! 3. the RAM host: a root shell on the serial console (uart12), after a KVM report
//!
//! Not as PID 1 (the RAM host's diagnostics): `mship-init kvm` (KVM API and VM creation),
//! `mship-init reboot [MODE]` (sync and restart; MODE, e.g. bootloader, goes to reboot-mode).

mod images;

use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Duration;

const REVISION: &str = "6-rust";
const GADGET: &str = "/sys/kernel/config/usb_gadget/m";
const NEWROOT: &str = "/newroot";
/// where the data partition is mounted when the root is a directory on it
const DATA: &str = "/newdata";

fn log(msg: &str) {
    if let Ok(mut k) = fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = writeln!(k, "mothership: {msg}");
    }
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn mount(src: &str, target: &str, fstype: &str, flags: libc::c_ulong, data: Option<&str>) -> std::io::Result<()> {
    let data = data.map(cstr);
    let r = unsafe {
        libc::mount(cstr(src).as_ptr(), cstr(target).as_ptr(), cstr(fstype).as_ptr(), flags, data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr().cast()))
    };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

fn write(path: impl AsRef<Path>, value: &str) -> std::io::Result<()> {
    fs::write(path, value)
}

// ---------------------------------------------------------------- network (ioctls: no ip tool needed)

fn ifreq(name: &str) -> libc::ifreq {
    let mut r: libc::ifreq = unsafe { std::mem::zeroed() };
    for (d, s) in r.ifr_name.iter_mut().zip(name.bytes()) {
        *d = s as libc::c_char;
    }
    r
}

fn sockaddr_in(ip: [u8; 4]) -> libc::sockaddr {
    let a = libc::sockaddr_in { sin_family: libc::AF_INET as u16, sin_port: 0, sin_addr: libc::in_addr { s_addr: u32::from_ne_bytes(ip) }, sin_zero: [0; 8] };
    unsafe { std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(a) }
}

fn link_up(s: i32, name: &str) {
    let mut r = ifreq(name);
    unsafe {
        if libc::ioctl(s, libc::SIOCGIFFLAGS, &mut r) == 0 {
            r.ifr_ifru.ifru_flags |= libc::IFF_UP as i16;
            libc::ioctl(s, libc::SIOCSIFFLAGS, &r);
        }
    }
}

fn dev_link_network() {
    let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if s < 0 {
        return;
    }
    link_up(s, "lo");
    link_up(s, "usb0");
    let mut r = ifreq("usb0");
    r.ifr_ifru.ifru_addr = sockaddr_in([10, 42, 0, 2]);
    unsafe { libc::ioctl(s, libc::SIOCSIFADDR, &r) };
    r.ifr_ifru.ifru_netmask = sockaddr_in([255, 255, 255, 0]);
    unsafe { libc::ioctl(s, libc::SIOCSIFNETMASK, &r) };
    let mut rt: libc::rtentry = unsafe { std::mem::zeroed() };
    rt.rt_dst = sockaddr_in([0, 0, 0, 0]);
    rt.rt_genmask = sockaddr_in([0, 0, 0, 0]);
    rt.rt_gateway = sockaddr_in([10, 42, 0, 1]);
    rt.rt_flags = libc::RTF_UP | libc::RTF_GATEWAY;
    rt.rt_metric = 2001; // metric + 1: behind Wi-Fi, as in the root's 10-usb0.network (the route survives the switch)
    unsafe {
        libc::ioctl(s, libc::SIOCADDRT, &rt);
        libc::close(s);
    }
}

// ---------------------------------------------------------------- the dev link

/// The USB gadget (NCM + ACM), its network, telnet and the ACM shell: the pids of the helpers.
fn dev_link() -> Vec<i32> {
    let _ = mount("configfs", "/sys/kernel/config", "configfs", 0, None);
    let mut udc = None;
    for _ in 0..40 {
        udc = fs::read_dir("/sys/class/udc").ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned());
        if udc.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(udc) = udc else {
        log("USB_UDC_MISSING");
        return vec![];
    };
    let g = Path::new(GADGET);
    for d in ["strings/0x409", "configs/c.1/strings/0x409", "functions/ncm.usb0", "functions/acm.usb0"] {
        let _ = fs::create_dir_all(g.join(d));
    }
    let settings = [
        ("idVendor", "0x1d6b"),
        ("idProduct", "0x0104"),
        ("strings/0x409/manufacturer", "mothership"),
        ("strings/0x409/product", "mothershipOS"),
        ("functions/ncm.usb0/host_addr", "ae:65:c1:c0:ad:eb"),
        ("functions/ncm.usb0/dev_addr", "12:1d:5a:79:eb:49"),
        ("configs/c.1/strings/0x409/configuration", "c"),
    ];
    for (f, v) in settings {
        let _ = write(g.join(f), v);
    }
    for f in ["ncm.usb0", "acm.usb0"] {
        let _ = std::os::unix::fs::symlink(g.join("functions").join(f), g.join("configs/c.1").join(f));
    }
    if write(g.join("UDC"), &udc).is_ok() {
        log(&format!("USB_GADGET_BOUND udc={udc}"));
    }
    std::thread::sleep(Duration::from_secs(1));
    dev_link_network();
    let mut helpers = vec![];
    if let Ok(c) = Command::new("/bin/busybox").args(["telnetd", "-F", "-l", "/bin/sh", "-p", "2323"]).spawn() {
        helpers.push(c.id() as i32);
    }
    // a shell on the ACM serial port, again whenever it ends
    match unsafe { libc::fork() } {
        0 => loop {
            if Path::new("/dev/ttyGS0").exists() {
                let _ = shell_on("/dev/ttyGS0").and_then(|mut c| c.wait());
            }
            std::thread::sleep(Duration::from_secs(1));
        },
        pid if pid > 0 => helpers.push(pid),
        _ => {}
    }
    helpers
}

/// An interactive busybox shell with `tty` as its controlling terminal.
fn shell_on(tty: &str) -> std::io::Result<std::process::Child> {
    let f = fs::OpenOptions::new().read(true).write(true).open(tty)?;
    let (i, o, e) = (f.try_clone()?, f.try_clone()?, f);
    let mut c = Command::new("/bin/sh");
    c.arg("-i").stdin(i).stdout(o).stderr(e);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY, 0);
            Ok(())
        });
    }
    c.spawn()
}

// ---------------------------------------------------------------- the persistent root

fn find_partition(name: &str) -> Option<String> {
    fs::read_dir("/sys/class/block").ok()?.flatten().find_map(|e| {
        let u = fs::read_to_string(e.path().join("uevent")).ok()?;
        u.lines().any(|l| l == format!("PARTNAME={name}")).then(|| e.file_name().to_string_lossy().into_owned())
    })
}

/// Remove the initramfs's files (they would hold RAM): everything on the root device, not mounts below it.
fn free_initramfs(dir: &Path, dev: u64) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.dev() != dev {
            continue;
        }
        if m.is_dir() {
            free_initramfs(&p, dev);
            let _ = fs::remove_dir(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
}

fn kernel_release() -> String {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut u) };
    unsafe { std::ffi::CStr::from_ptr(u.release.as_ptr()) }.to_string_lossy().into_owned()
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for e in fs::read_dir(from)?.flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let t = e.file_type()?;
        if t.is_dir() {
            fs::create_dir_all(&dst)?;
            copy_tree(&src, &dst)?;
        } else if t.is_file() {
            fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// The kernel's modules from this initramfs onto a tmpfs at the new root's /usr/lib/modules/<release> (its
/// directory created while the root is still writable), or at /usr/lib/modules of a root that never is.
fn modules(release: &str, read_only: bool) -> Result<(), String> {
    let from = Path::new("/lib/modules").join(release);
    if !from.is_dir() {
        return Err(format!("no {}", from.display()));
    }
    let all = Path::new(NEWROOT).join("usr/lib/modules");
    let to = all.join(release);
    let to_s = if read_only { &all } else { &to }.to_string_lossy().into_owned();
    mount("mship-modules", &to_s, "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, Some("mode=0755")).map_err(|e| format!("tmpfs on {to_s}: {e}"))?;
    fs::create_dir_all(&to).and_then(|()| copy_tree(&from, &to)).map_err(|e| format!("copy to {to_s}: {e}"))?;
    mount("none", &to_s, "", libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV, None).map_err(|e| format!("read-only {to_s}: {e}"))
}

/// The boot logo fades in: the backlight starts at 0 (the DT's default-brightness) and a child process ramps it to the
/// saved brightness (the root's /etc/mothership/display.json, percent; 50 if none) in perceived brightness. The child
/// opens the backlight before the root switch moves /sys away, so it outlives it; mship-system splash-out/-in
/// (the compositor's unit) fade the logo out and the shell in.
fn splash_fade_in() {
    let pct = fs::read_to_string(Path::new(NEWROOT).join("etc/mothership/display.json"))
        .ok()
        .and_then(|s| {
            let i = s.find("\"brightness\"")?;
            let digits: String = s[i + 12..].chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().ok()
        })
        .unwrap_or(50)
        .clamp(1, 100);
    // the panel's backlight, the first one (mship_core::device's default; no device.json in the initramfs). Wait for
    // it (the display comes up before this, at ~6 s on the nio): at most 2 s here, the switch must not wait
    let first = || fs::read_dir("/sys/class/backlight").ok()?.flatten().map(|e| e.path()).min();
    let mut bl = None;
    for _ in 0..40 {
        bl = first().filter(|b| b.join("brightness").exists());
        if bl.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(f) = bl.as_ref().and_then(|b| fs::OpenOptions::new().write(true).open(b.join("brightness")).ok()) else {
        return log("SPLASH no backlight yet (the shell's fade brings it up)");
    };
    // a bootloader that leaves the panel lit: dipping it to 0 for the fade would flicker
    if fs::read_to_string(bl.as_ref().unwrap().join("brightness")).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0) > 0 {
        return log("SPLASH backlight already up -- leaving it");
    }
    let max: f64 = fs::read_to_string(bl.as_ref().unwrap().join("max_brightness")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(4095.0);
    let target = max * pct as f64 / 100.0;
    if unsafe { libc::fork() } != 0 {
        return; // the parent switches root; the child fades
    }
    let (steps, ms) = (44u32, 700u64);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let t = t * t * (3.0 - 2.0 * t);
        // even in perceived brightness: L = (raw / max)^(1 / 2.2)
        let v = ((target / max).powf(1.0 / 2.2) * t).powf(2.2) * max;
        let _ = std::os::unix::fs::FileExt::write_at(&f, format!("{}", v.round() as u64).as_bytes(), 0);
        std::thread::sleep(Duration::from_millis(ms / steps as u64));
    }
    unsafe { libc::_exit(0) };
}

/// Switch to the images or mship-root unless disabled or failing; returns only if the phone stays in the RAM host.
fn try_root(helpers: &[i32]) {
    if fs::read_to_string("/proc/cmdline").is_ok_and(|c| c.split_whitespace().any(|w| w == "mship.ram")) {
        return log("ROOT_SKIP cmdline");
    }
    let _ = fs::create_dir_all(NEWROOT);
    // the partition named mship-root; a phone without one: the images or the directory mship-root on the data partition
    let part = find_partition("mship-root");
    let in_data = part.is_none();
    let Some(d) = part.or_else(|| find_partition("userdata")) else { return log("ROOT_NOT_FOUND") };
    let undo = || unsafe {
        libc::umount(cstr(NEWROOT).as_ptr()); // the images' mounts are undone already
        if in_data {
            libc::umount(cstr(DATA).as_ptr());
        }
    };
    // the images' mounts: dropped (undone) with every return below, kept with the switch
    let mut image_mounts = None;
    let mounted = if in_data {
        let _ = fs::create_dir_all(DATA);
        mount(&format!("/dev/{d}"), DATA, "ext4", libc::MS_NOATIME, None).map_err(|e| e.to_string()).and_then(|()| match images::find(DATA) {
            // images that can't be used: the RAM host, never an older root instead
            Some(dir) => images::mount_root(&dir, NEWROOT).map(|m| image_mounts = Some(m)),
            None => mount(&format!("{DATA}/mship-root"), NEWROOT, "", libc::MS_BIND, None).map_err(|e| format!("no mship-images, mship-root: {e}")),
        })
    } else {
        mount(&format!("/dev/{d}"), NEWROOT, "ext4", 0, None).map_err(|e| e.to_string())
    };
    if let Err(e) = mounted {
        undo();
        return log(&format!("ROOT_MOUNT_FAIL /dev/{d} ({e})"));
    }
    if !Path::new(NEWROOT).join("usr/lib/systemd/systemd").exists() {
        drop(image_mounts);
        undo();
        return log("ROOT_NO_INIT");
    }
    let attempts = Path::new(NEWROOT).join("var/lib/mship-boot/attempts");
    let n: u32 = fs::read_to_string(&attempts).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    if n >= 3 {
        let _ = write(&attempts, "0\n");
        unsafe { libc::sync() };
        drop(image_mounts);
        undo();
        return log(&format!("ROOT_FALLBACK attempts={n} -> staying in RAM host"));
    }
    let _ = fs::create_dir_all(attempts.parent().unwrap());
    let _ = write(&attempts, &format!("{}\n", n + 1));
    let release = kernel_release();
    let from_images = image_mounts.is_some();
    if let Some(m) = image_mounts {
        m.keep();
    }
    if !from_images {
        let _ = fs::create_dir_all(Path::new(NEWROOT).join("usr/lib/modules").join(&release));
    }
    unsafe { libc::sync() };
    // read-only until systemd-remount-fs; the data partition stays writable (its other mounts share the superblock)
    if !in_data {
        let _ = mount("none", NEWROOT, "", libc::MS_REMOUNT | libc::MS_RDONLY, None);
    }
    match modules(&release, from_images) {
        Ok(()) => log(&format!("MODULES {release} (from the boot image)")),
        Err(e) => log(&format!("MODULES_FAIL {release}: {e}")),
    }
    splash_fade_in();
    log(&format!("ROOT_SWITCH /dev/{d}{} attempt={}", if from_images { " (images)" } else { "" }, n + 1));
    // the USB serial and the telnet port go to the new root's services
    for p in helpers {
        unsafe { libc::kill(*p, libc::SIGKILL) };
    }
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        if let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>()
            && pid != 1
            && fs::read_link(e.path().join("fd/0")).is_ok_and(|l| l.to_string_lossy().contains("ttyGS0"))
        {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    unsafe { libc::umount(cstr("/tmp").as_ptr()) };
    for m in ["dev", "proc", "sys"] {
        let _ = mount(&format!("/{m}"), &format!("{NEWROOT}/{m}"), "", libc::MS_MOVE, None);
    }
    // switch_root: drop the initramfs, make the new root /, start systemd
    let dev = fs::metadata("/").map(|m| m.dev()).unwrap_or(0);
    free_initramfs(Path::new("/"), dev);
    unsafe {
        libc::chdir(cstr(NEWROOT).as_ptr());
        libc::mount(cstr(".").as_ptr(), cstr("/").as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null());
        libc::chroot(cstr(".").as_ptr());
        libc::chdir(cstr("/").as_ptr());
    }
    let e = Command::new("/usr/lib/systemd/systemd").exec();
    log(&format!("ROOT_EXEC_FAIL ({e})"));
}

// ---------------------------------------------------------------- the RAM host

/// The kernel log (what `dmesg` shows)
pub(crate) fn kernel_log() -> String {
    let n = unsafe { libc::klogctl(10, std::ptr::null_mut(), 0) }; // SYSLOG_ACTION_SIZE_BUFFER
    let mut buf = vec![0u8; n.max(1 << 16) as usize];
    let got = unsafe { libc::klogctl(3, buf.as_mut_ptr().cast(), buf.len() as i32) }; // SYSLOG_ACTION_READ_ALL
    String::from_utf8_lossy(&buf[..got.max(0) as usize]).into_owned()
}

/// Where this init's own text and the RAM host's console shell go. With a `console=tty<n>`, /dev/console is whatever
/// terminal is on the panel, and the panel belongs to the boot logo: use a terminal that is not shown instead
/// (its text: `cat /dev/vcs2` from the USB or telnet shell). A serial console is used as it is.
fn text_console() -> &'static str {
    let active = fs::read_to_string("/sys/class/tty/console/active").unwrap_or_default();
    // the last one listed is /dev/console
    let on_panel = active.split_whitespace().last().and_then(|c| c.strip_prefix("tty")).is_some_and(|n| n.parse::<u8>().is_ok());
    if on_panel { "/dev/tty2" } else { "/dev/console" }
}

/// Point stdin, stdout and stderr (and so those of every child) at `text_console()`.
fn use_text_console() {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(c) = fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(text_console()) {
        use std::os::fd::AsRawFd;
        for fd in 0..3 {
            unsafe { libc::dup2(c.as_raw_fd(), fd) };
        }
    }
}

fn ram_host() -> ! {
    use_text_console();
    let klog = kernel_log();
    let el: Vec<&str> = klog.lines().filter(|l| { let l = l.to_lowercase(); l.contains("started at el") || l.contains("hyp mode") || l.contains("kvm [") }).take(3).collect();
    let kvm: Vec<&str> = klog.lines().filter(|l| l.to_lowercase().contains("kvm")).take(5).collect();
    println!("\n==================================================================");
    println!(" mothershipOS -- RAM host");
    println!("------------------------------------------------------------------");
    println!(" CurrentEL (from kernel): {}", el.join(" | "));
    println!(" /dev/kvm: {}", if Path::new("/dev/kvm").exists() { "present" } else { "ABSENT" });
    println!(" KVM dmesg: {}", kvm.join(" | "));
    kvm_probe();
    println!("==================================================================");
    println!(" Dropping to root shell on the serial console.\n");
    loop {
        let _ = shell_on(text_console()).and_then(|mut c| c.wait());
        std::thread::sleep(Duration::from_secs(1));
    }
}

// ---------------------------------------------------------------- the hardware watchdog

// The APSS hardware watchdog (qcom-wdt @0x17980000, ~32 s to bite) runs from the bootloader through the
// bringup hand-off; once control reaches mship, nothing keeps petting it, so the phone resets ~32 s later
// unless we take over. The kernel's qcom-wdt driver owns /dev/watchdog but sets no max_hw_heartbeat_ms, so
// the watchdog core runs NO auto-ping worker -- after qcom-wdt's single ping at probe nothing feeds it, and
// its /dev/watchdog keepalive ioctl does not reliably reset the counter here either. The bringup kernel pets
// it the direct, proven way: writing 1 to the WDT_RST register (phys 0x17980004) on a timer. We do exactly
// the same from userspace via /dev/mem (measured to keep the phone alive indefinitely), and also feed
// /dev/watchdog as a secondary.
// SAFETY: this only ever FEEDS the watchdog; it never disables it (never writes WDT_EN=0, never closes
// /dev/watchdog with the magic 'V'). The hardware stays armed; if this thread ever stops, the phone resets.
const WDIOC_KEEPALIVE: libc::c_ulong = 0x8004_5705; // _IOR('W', 5, int)
/// The SoCs whose watchdog is fed here. Elsewhere it is left alone: nio's boot loader turns it off.
const WDT_FED: &[&str] = &["qcom,apss-wdt-sdm845"];
const WDT_RST: usize = 0x04; // writing 1 here resets (pets) the bark/bite counter
const WDT_STS: usize = 0x0c; // status register; read back to flush the pet write to hardware

/// The watchdog's registers from its device tree node (`compatible`, `reg`), if it is one to feed. Never a fixed address:
/// at another SoC's there is something else, or nothing, and the phone hangs before it has USB.
fn wdt_base(compatible: &[u8], reg: &[u8]) -> Option<libc::off_t> {
    compatible.split(|b| *b == 0).any(|c| WDT_FED.iter().any(|w| w.as_bytes() == c)).then_some(())?;
    // #address-cells = 2 in the SoC's node
    libc::off_t::try_from(u64::from_be_bytes(reg.get(..8)?.try_into().ok()?)).ok().filter(|a| *a != 0)
}

fn wdt_to_feed() -> Option<libc::off_t> {
    fs::read_dir("/proc/device-tree/soc@0").ok()?.flatten().map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("watchdog@")))
        .find_map(|p| wdt_base(&fs::read(p.join("compatible")).ok()?, &fs::read(p.join("reg")).ok()?))
}

/// Pet the APSS hardware watchdog forever on a background thread, by writing 1 to WDT_RST (exactly the
/// pet the bringup kernel uses) via /dev/mem, plus the /dev/watchdog keepalive. After each write we read a
/// WDT register back: the /dev/mem mapping buffers writes, and the readback forces the pet through to the
/// hardware (without it the register write does not take effect and the phone still bites ~32 s in).
/// Best-effort and non-blocking. This only ever FEEDS the watchdog; it never disables it.
fn watchdog_pet() {
    let Some(wdt) = wdt_to_feed() else { return log("WATCHDOG none to feed on this phone") };
    std::thread::spawn(move || {
        // Primary: map the WDT register block through /dev/mem (STRICT_DEVMEM allows this MMIO; it is not RAM).
        let base: *mut u8 = {
            let memfd = unsafe { libc::open(cstr("/dev/mem").as_ptr(), libc::O_RDWR | libc::O_SYNC | libc::O_CLOEXEC) };
            if memfd < 0 {
                std::ptr::null_mut()
            } else {
                let m = unsafe { libc::mmap(std::ptr::null_mut(), 0x1000, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, memfd, wdt) };
                unsafe { libc::close(memfd) };
                if m == libc::MAP_FAILED { std::ptr::null_mut() } else { m as *mut u8 }
            }
        };
        // Secondary: the watchdog device node (appears when qcom-wdt probes). Opened O_WRONLY|O_CLOEXEC and
        // never closed (closing it would stop the watchdog with NOWAYOUT off).
        let mut wdfd = -1;
        for _ in 0..100 {
            wdfd = unsafe { libc::open(cstr("/dev/watchdog").as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
            if wdfd >= 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if base.is_null() && wdfd < 0 {
            let _ = fs::write("/run/wdstatus", "FAIL: no /dev/mem and no /dev/watchdog -- cannot pet\n");
            return log("WATCHDOG cannot pet (no /dev/mem, no /dev/watchdog) -- phone will reset");
        }
        let _ = fs::write("/run/wdstatus", &format!("petting: /dev/mem={} /dev/watchdog={}\n", !base.is_null(), wdfd >= 0));
        log(&format!("WATCHDOG petting APSS wdt every 1 s (reg={}, /dev/watchdog={})", if base.is_null() { "no" } else { "yes" }, if wdfd < 0 { "no" } else { "yes" }));
        // The pet loop does NO heap allocation (no format!/fs::write): it must never block or deadlock,
        // including across the raw fork()s this process does later, or the APSS watchdog bites.
        let nap = libc::timespec { tv_sec: 1, tv_nsec: 0 };
        loop {
            if !base.is_null() {
                unsafe { std::ptr::write_volatile(base.wrapping_add(WDT_RST) as *mut u32, 1) }; // direct WDT_RST (the bringup pet)
                unsafe { libc::msync(base.cast(), 0x1000, libc::MS_SYNC) }; // force the MMIO write back to hardware
                let _ = unsafe { std::ptr::read_volatile(base.wrapping_add(WDT_STS) as *const u32) }; // and read it back
            }
            if wdfd >= 0 {
                let mut arg: libc::c_int = 0;
                unsafe { libc::ioctl(wdfd, WDIOC_KEEPALIVE, &mut arg) };
            }
            unsafe { libc::nanosleep(&nap, std::ptr::null_mut()) };
        }
    });
}

// ---------------------------------------------------------------- the sensor DSP (earliest bring-up)

/// Kick the sensor DSP (SLPI) at the lowest feasible boot point so it is already booting while the rest of init
/// runs; the root's mship-sensors then finds it up and attaches its file server instead of waiting on a cold
/// start. Best-effort and guarded: it only writes `start` to a remoteproc whose name is SLPI-class AND is
/// `offline`, so it does nothing on a dtb where SLPI is disabled (the clean-gpu dtb) -- the SLPI remoteproc node
/// only exists when the sensors dtb variant (clean-gpu-sensors-...dtb) is booted. Firmware must be present for the
/// PIL load to succeed; if it is not, the DSP simply stays offline and mship-sensors retries later (harmless).
fn sensors_warmup() {
    let Ok(dir) = fs::read_dir("/sys/class/remoteproc") else { return };
    for e in dir.flatten() {
        let p = e.path();
        let name = fs::read_to_string(p.join("name")).unwrap_or_default();
        let name = name.trim();
        if !(name.contains("slpi") || name == "dsps" || name.contains("sdsp")) {
            continue;
        }
        // its firmware is on the root on some phones: the root's service starts it there
        let fw = fs::read_to_string(p.join("firmware")).unwrap_or_default();
        if !["", ".zst", ".xz"].iter().any(|x| Path::new(&format!("/lib/firmware/{}{x}", fw.trim())).is_file()) {
            continue;
        }
        if fs::read_to_string(p.join("state")).map(|s| s.trim() == "offline").unwrap_or(false) {
            match fs::write(p.join("state"), "start") {
                Ok(()) => log(&format!("SENSORS warm-up: started remoteproc {name} early")),
                Err(e) => log(&format!("SENSORS warm-up: {name} start failed ({e}) -- root mship-sensors will retry")),
            }
        }
    }
}

fn init() -> ! {
    for d in ["/proc", "/sys", "/dev", "/tmp", "/run", "/sbin", "/usr/bin", "/usr/sbin"] {
        let _ = fs::create_dir_all(d);
    }
    // busybox's applets for the RAM host's shells
    let _ = Command::new("/bin/busybox").args(["--install", "-s"]).status();
    let _ = mount("proc", "/proc", "proc", 0, None);
    let _ = mount("sysfs", "/sys", "sysfs", 0, None);
    let _ = mount("devtmpfs", "/dev", "devtmpfs", 0, None);
    // the log of boot stage 1 (EL2 phones), where the root's services find it: /dev moves to the new root, this doesn't
    if Path::new("/stage1-handoff").exists() {
        match fs::copy("/stage1-handoff", "/dev/stage1-handoff") {
            Ok(_) => drop(fs::remove_file("/stage1-handoff")),
            Err(e) => log(&format!("STAGE1_LOG_FAIL {e}")),
        }
    }
    use_text_console(); // nothing but the boot logo is on the panel
    watchdog_pet(); // feed the APSS hardware watchdog from here on, or the phone resets in ~25 s
    let _ = mount("tmpfs", "/tmp", "tmpfs", 0, None);
    let _ = fs::create_dir_all("/dev/pts");
    let _ = mount("devpts", "/dev/pts", "devpts", 0, None);
    let _ = mount("pstore", "/sys/fs/pstore", "pstore", 0, None);
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    log(&format!("INIT_REACHED revision={REVISION} kernel={}", release.trim()));
    // the sensor DSP (SLPI) at the lowest feasible point: kick it off now so it is warm by the time the root's
    // mship-sensors attaches. A strict no-op unless an SLPI-class remoteproc is present and offline (so it does
    // nothing on the SLPI-disabled clean-gpu dtb) -- see MOTHERSHIP_BOOT_ANIM_SENSORS.md.
    sensors_warmup();
    let helpers = dev_link();
    let _ = fs::create_dir_all("/sys/fs/cgroup");
    let _ = mount("none", "/sys/fs/cgroup", "cgroup2", 0, None);
    try_root(&helpers);
    ram_host()
}

// ---------------------------------------------------------------- diagnostics

const KVM_GET_API_VERSION: libc::c_ulong = 0xAE00;
const KVM_CREATE_VM: libc::c_ulong = 0xAE01;
const KVM_API_VERSION: i32 = 12;

fn kvm_probe() -> u8 {
    let kvm = unsafe { libc::open(cstr("/dev/kvm").as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if kvm < 0 {
        println!("KVM_OPEN_FAILED ({})", std::io::Error::last_os_error());
        return 1;
    }
    let version = unsafe { libc::ioctl(kvm, KVM_GET_API_VERSION, 0) };
    println!("KVM_API_VERSION={version} expected={KVM_API_VERSION}");
    if version != KVM_API_VERSION {
        return 1;
    }
    let vm = unsafe { libc::ioctl(kvm, KVM_CREATE_VM, 0) };
    if vm < 0 {
        println!("KVM_CREATE_VM_FAILED ({})", std::io::Error::last_os_error());
        return 1;
    }
    println!("KVM_CREATE_VM_OK; guest execution remains untested");
    unsafe {
        libc::close(vm);
        libc::close(kvm);
    }
    0
}

fn restart(mode: Option<&str>) -> u8 {
    unsafe { libc::sync() };
    let r = match mode {
        Some(m) => unsafe {
            libc::syscall(libc::SYS_reboot, libc::LINUX_REBOOT_MAGIC1, libc::LINUX_REBOOT_MAGIC2, libc::LINUX_REBOOT_CMD_RESTART2, cstr(m).as_ptr())
        },
        None => (unsafe { libc::reboot(libc::LINUX_REBOOT_CMD_RESTART) }) as libc::c_long,
    };
    println!("REBOOT_FAILED ({}, {r})", std::io::Error::last_os_error());
    1
}

fn main() -> ExitCode {
    if std::process::id() == 1 {
        init();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    ExitCode::from(match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["kvm"] => kvm_probe(),
        ["reboot"] => restart(None),
        ["reboot", mode] => restart(Some(mode)),
        _ => {
            eprintln!("usage: mship-init kvm | reboot [MODE]   (as PID 1: the initramfs init)");
            2
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_watchdog_of_a_known_soc_is_fed() {
        let reg = |a: u64| [a.to_be_bytes(), 0x1000u64.to_be_bytes()].concat();
        assert_eq!(wdt_base(b"qcom,apss-wdt-sdm845\0qcom,kpss-wdt\0", &reg(0x1798_0000)), Some(0x1798_0000));
        assert_eq!(wdt_base(b"qcom,apss-wdt-sm8250\0qcom,kpss-wdt\0", &reg(0x17c1_0000)), None); // nio
        assert_eq!(wdt_base(b"qcom,apss-wdt-sdm845\0", &[0; 4]), None);
    }
}
