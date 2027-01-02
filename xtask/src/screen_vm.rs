//! `screen-vm`: a QEMU/KVM machine in which the screen programs run on a virtual display (vkms), so that nothing touches the
//! PC's session or DRM card. The guest is the PC's own / (read-only, over 9p) with the PC's kernel; QEMU and the kernel
//! image are unpacked from the distribution's packages into ~/.cache/mothership/screen-vm, without installing anything.
//! The guest has no network card.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::util::*;

const USAGE: &str = "cargo xtask screen-vm [--keep-log] [--timeout <s>] [--out <dir>] [--fetch] -- <command> [args]";

/// always unpacked
const QEMU: &[&str] = &["qemu-system-x86", "qemu-system-data", "seabios"];
/// what QEMU links and a desktop may not have; unpacked only if not installed
const LIBS: &[&str] = &["libaio1t64", "libpmem1", "libslirp0", "libdaxctl1", "libndctl6"];

struct Opts {
    keep_log: bool,
    fetch_only: bool,
    timeout: Duration,
    out: Option<PathBuf>,
    command: Vec<String>,
}

fn parse(args: &[String]) -> Result<Opts> {
    let mut o = Opts { keep_log: false, fetch_only: false, timeout: Duration::from_secs(180), out: None, command: vec![] };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--keep-log" => o.keep_log = true,
            "--fetch" => o.fetch_only = true,
            "--timeout" => o.timeout = Duration::from_secs(it.next().and_then(|s| s.parse().ok()).context(USAGE)?),
            "--out" => o.out = Some(it.next().context(USAGE)?.into()),
            "--" => {
                o.command = it.cloned().collect();
                break;
            }
            _ => bail!("{a}: {USAGE}"),
        }
    }
    ensure!(o.fetch_only || !o.command.is_empty(), "{USAGE}");
    Ok(o)
}

/// One argument for sh.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The files of modules.dep to insmod for `wanted`, every dependency before what needs it.
fn load_order(modules_dep: &str, wanted: &[&str]) -> Result<Vec<String>> {
    let name = |path: &str| path.rsplit('/').next().unwrap().split('.').next().unwrap().replace('-', "_");
    let lines: Vec<(&str, &str)> = modules_dep.lines().filter_map(|l| l.split_once(':')).collect();
    fn add(path: &str, lines: &[(&str, &str)], out: &mut Vec<String>) {
        if out.iter().any(|p| p == path) {
            return;
        }
        for dep in lines.iter().find(|(p, _)| *p == path).map(|(_, d)| d.split_whitespace()).into_iter().flatten() {
            add(dep, lines, out);
        }
        out.push(path.into());
    }
    let mut out = vec![];
    for w in wanted {
        let (path, _) = lines.iter().find(|(p, _)| name(p) == *w).with_context(|| format!("modules.dep: no module {w}"))?;
        add(path, &lines, &mut out);
    }
    Ok(out)
}

fn cache() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME isn't set")?).join(".cache"),
    };
    Ok(base.join("mothership/screen-vm"))
}

fn installed(package: &str) -> bool {
    Command::new("dpkg-query")
        .args(["-W", "-f=${db:Status-Status}", package])
        .output()
        .is_ok_and(|o| o.stdout.starts_with(b"installed"))
}

/// `packages` downloaded and unpacked (not installed) into `into`, which only appears when all of it is there.
fn unpack(cache: &Path, into: &Path, packages: &[&str]) -> Result<()> {
    let tmp = cache.join(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let (debs, root) = (tmp.join("debs"), tmp.join("root"));
    std::fs::create_dir_all(&debs)?;
    std::fs::create_dir_all(&root)?;
    let done = (|| {
        let mut get = vec!["apt-get", "download", "-q"];
        get.extend(packages);
        run_in(&debs, &get)?;
        for deb in std::fs::read_dir(&debs)? {
            let deb = deb?.path();
            run_in(&tmp, &["dpkg", "-x", deb.to_str().context("path")?, "root"])?;
        }
        let _ = std::fs::remove_dir_all(into);
        std::fs::rename(&root, into).with_context(|| into.display().to_string())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    done
}

struct Rig {
    qemu_root: PathBuf,
    kernel: PathBuf,
    version: String,
}

/// What the machine is made of, downloaded the first time.
fn fetch_rig() -> Result<Rig> {
    let cache = cache()?;
    let version = std::fs::read_to_string("/proc/sys/kernel/osrelease")?.trim().to_string();
    let qemu_root = cache.join("qemu");
    if !qemu_root.join("usr/bin/qemu-system-x86_64").exists() {
        let mut packages = QEMU.to_vec();
        packages.extend(LIBS.iter().filter(|p| !installed(p)));
        println!("screen-vm: fetching {} from the distribution's archive into {}", packages.join(" "), qemu_root.display());
        unpack(&cache, &qemu_root, &packages)?;
    }
    let kernel = cache.join(format!("vmlinuz-{version}"));
    if !kernel.exists() {
        let package = format!("linux-image-{version}");
        println!("screen-vm: fetching {package} into {} (only its kernel is kept)", cache.display());
        let all = cache.join(format!("kernel-{}", std::process::id()));
        unpack(&cache, &all, &[&package])?;
        let moved = std::fs::rename(all.join(format!("boot/vmlinuz-{version}")), &kernel);
        std::fs::remove_dir_all(&all)?;
        moved.context("the package has no vmlinuz")?;
    }
    Ok(Rig { qemu_root, kernel, version })
}

/// The initramfs: busybox, the modules that reach the PC's /, and `/init`.
fn initramfs(dir: &Path, version: &str, init: &str) -> Result<PathBuf> {
    let tree = dir.join("initramfs");
    for d in ["bin", "modules", "proc", "dev", "newroot"] {
        std::fs::create_dir_all(tree.join(d))?;
    }
    std::fs::copy("/usr/bin/busybox", tree.join("bin/busybox")).context("/usr/bin/busybox (static; package busybox-static)")?;
    let modules = PathBuf::from("/lib/modules").join(version);
    let mut load = String::new();
    for (i, m) in load_order(&std::fs::read_to_string(modules.join("modules.dep"))?, &["9pnet_virtio", "9p"])?.iter().enumerate() {
        // numbered: the names don't matter to insmod, the order does
        let to = tree.join(format!("modules/{i}.ko"));
        let from = modules.join(m);
        if m.ends_with(".zst") {
            let st = Command::new("zstd").args(["-q", "-d", "-o"]).arg(&to).arg(&from).status().context("zstd")?;
            ensure!(st.success(), "zstd -d {}", from.display());
        } else {
            std::fs::copy(&from, &to)?;
        }
        load += &format!("insmod /modules/{i}.ko\n");
    }
    let init_path = tree.join("init");
    std::fs::write(&init_path, init.replace("@INSMOD@\n", &load))?;
    std::fs::set_permissions(&init_path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let cpio = dir.join("initramfs.cpio");
    run_in(&tree, &["sh", "-c", "find . | /usr/bin/busybox cpio -o -H newc > ../initramfs.cpio 2>/dev/null"])?;
    Ok(cpio)
}

/// The initramfs' /init: the PC's / read-only with writable places over it, then the rig and the command in a chroot.
/// Ports: vport0p1 is the command's output, vport0p2 its exit code.
const INIT: &str = r#"#!/bin/busybox sh
b=/bin/busybox
$b --install -s /bin
export PATH=/bin
mount -t proc proc /proc
mount -t devtmpfs dev /dev
@INSMOD@
r=/newroot
mount -t 9p -o ro,trans=virtio,version=9p2000.L,msize=524288,cache=loose root $r || poweroff -f
mount -t proc proc $r/proc
mount -t sysfs sys $r/sys
mount -t debugfs debug $r/sys/kernel/debug
mount -t configfs config $r/sys/kernel/config
mount -t devtmpfs dev $r/dev
mkdir -p $r/dev/pts $r/dev/shm
mount -t devpts devpts $r/dev/pts
for d in /dev/shm /run /tmp /var/tmp /var/lib /var/log /var/cache /root /mnt; do mount -t tmpfs tmpfs $r$d; done
mkdir -p $r/run/user/0
chmod 700 $r/run/user/0
@OUT@
cat > $r/run/screen-vm.sh <<'@END@'
@SCRIPT@
@END@
mkfifo /output
echo 'rig: root ready' > /dev/kmsg
cat /output > /dev/vport0p1 &
reader=$!
chroot $r /bin/sh /run/screen-vm.sh < /dev/null > /output 2>&1
status=$?
# what the command left behind would keep the output open
for p in /proc/[0-9]*; do
    p=${p#/proc/}
    [ $p = 1 ] || [ $p = $reader ] || kill -9 $p 2>/dev/null
done
wait $reader
echo $status > /dev/vport0p2
sync
poweroff -f
"#;

/// In the chroot: vkms as the only card, then the command. With configfs the card is put together here, with a second
/// CRTC and connector for an external screen, disconnected at the start.
const SCRIPT: &str = r#"export PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root XDG_RUNTIME_DIR=/run/user/0 LANG=C.UTF-8 MSHIP_SOFTWARE_GL=1
rig() { echo "rig: $*" > /dev/kmsg; }
ip link set lo up
rig modprobe
modprobe vkms create_default_dev=0 enable_writeback=1 enable_cursor=1 enable_overlay=1 2>/dev/null || modprobe vkms enable_writeback=1
rig configfs
v=/sys/kernel/config/vkms
if [ -d $v ]; then
    d=$v/screen
    mkdir $d
    for i in 0 1; do
        mkdir $d/crtcs/crtc$i $d/encoders/encoder$i $d/connectors/connector$i
        echo 1 > $d/crtcs/crtc$i/writeback
        ln -s $d/crtcs/crtc$i $d/encoders/encoder$i/possible_crtcs/
        ln -s $d/encoders/encoder$i $d/connectors/connector$i/possible_encoders/
        # plane types: 0 overlay, 1 primary, 2 cursor
        for t in 0 1 2; do
            mkdir $d/planes/plane$i$t
            echo $t > $d/planes/plane$i$t/type
            ln -s $d/crtcs/crtc$i $d/planes/plane$i$t/possible_crtcs/
        done
    done
    # 1 connected, 2 disconnected
    echo 2 > $d/connectors/connector1/status
    echo 1 > $d/enabled
    export MSHIP_EXTERNAL_STATUS=$d/connectors/connector1/status
fi
# udev (libinput asks it what a device is); it refuses to run in a chroot unless told
export SYSTEMD_IGNORE_CHROOT=1
rig udev
/usr/lib/systemd/systemd-udevd --daemon > /dev/null 2>&1 && udevadm trigger --subsystem-match=drm --subsystem-match=input && udevadm settle --timeout=5
rig command
"#;

/// Kills QEMU on every way out.
struct Machine(Child);

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn boot(rig: &Rig, dir: &Path, o: &Opts) -> Result<i32> {
    let worktree = root();
    let out = match &o.out {
        Some(out) => {
            std::fs::create_dir_all(out)?;
            Some(out.canonicalize()?)
        }
        None => None,
    };
    let text = |p: &Path| p.to_str().map(String::from).with_context(|| format!("{}: not UTF-8", p.display()));
    let mut script = String::from(SCRIPT);
    let mut mount_out = String::new();
    if let Some(out) = &out {
        // at the same path inside, so that the command's arguments mean the same
        let at = quote(&text(out)?);
        mount_out = format!("mkdir -p $r{at}\nmount -t 9p -o trans=virtio,version=9p2000.L,msize=524288,cache=mmap out $r{at}");
        script += &format!("export MSHIP_OUT={at}\n");
    }
    let command: Vec<String> = o.command.iter().map(|a| quote(a)).collect();
    script += &format!("cd {} || exit 125\nexec {}", quote(&text(&worktree)?), command.join(" "));
    let initrd = initramfs(dir, &rig.version, &INIT.replace("@OUT@", &mount_out).replace("@SCRIPT@", &script))?;

    let (log, status) = (dir.join("console.log"), dir.join("status"));
    let lib = rig.qemu_root.join("usr/lib/x86_64-linux-gnu");
    // an option's value: QEMU splits at commas, a doubled one is a comma
    let value = |p: &Path| Ok::<_, anyhow::Error>(text(p)?.replace(',', ",,"));
    let mut q = Command::new("setpriv");
    // QEMU dies with this process, however it ends
    q.args(["--pdeathsig", "KILL", "--"]).arg(rig.qemu_root.join("usr/bin/qemu-system-x86_64")).env("LD_LIBRARY_PATH", lib);
    q.arg("-L").arg(rig.qemu_root.join("usr/share/qemu")).arg("-L").arg(rig.qemu_root.join("usr/share/seabios"));
    q.args(["-nodefaults", "-no-user-config", "-no-reboot", "-display", "none", "-vga", "none", "-nic", "none"]);
    q.args(["-machine", "q35,i8042=off", "-accel", "kvm", "-cpu", "host", "-smp", "4", "-m", "3G"]);
    q.arg("-kernel").arg(&rig.kernel).arg("-initrd").arg(initrd);
    q.args(["-append", "console=ttyS0 panic=-1 loglevel=6 fbcon=map:9"]);
    q.arg("-serial").arg(format!("file:{}", value(&log)?));
    // a hardware watchdog as phones have one (modprobe i6300esb); it does nothing before somebody opens it
    q.args(["-device", "i6300esb", "-action", "watchdog=reset"]);
    q.args(["-device", "virtio-serial-pci"]);
    // into our pipe (the stdio chardev drops the port when stdin ends)
    q.args(["-chardev", "file,id=output,path=/dev/stdout", "-device", "virtserialport,chardev=output,nr=1"]);
    q.arg("-chardev").arg(format!("file,id=status,path={}", value(&status)?));
    q.args(["-device", "virtserialport,chardev=status,nr=2"]);
    q.args(["-fsdev", "local,id=root,path=/,security_model=none,readonly=on,multidevs=remap"]);
    q.args(["-device", "virtio-9p-pci,fsdev=root,mount_tag=root"]);
    if let Some(out) = &out {
        q.arg("-fsdev").arg(format!("local,id=out,path={},security_model=none", value(out)?));
        q.args(["-device", "virtio-9p-pci,fsdev=out,mount_tag=out"]);
    }
    let start = Instant::now();
    let mut machine = Machine(q.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().context("setpriv qemu-system-x86_64")?);
    let mut from = machine.0.stdout.take().context("stdout")?;
    let copy = std::thread::spawn(move || {
        let (mut buf, mut to) = ([0; 4096], std::io::stdout());
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 || to.write_all(&buf[..n]).and_then(|()| to.flush()).is_err() {
                break;
            }
        }
    });
    let exit = loop {
        if let Some(st) = machine.0.try_wait()? {
            break Some(st);
        }
        if start.elapsed() > o.timeout {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(machine);
    let _ = copy.join();
    let code = std::fs::read_to_string(&status).ok().and_then(|s| s.trim().parse().ok());
    match (code, exit) {
        (Some(code), _) => Ok(code),
        (None, None) => {
            eprintln!("screen-vm: time limit of {} s, machine killed", o.timeout.as_secs());
            Ok(124)
        }
        (None, Some(st)) => bail!("the machine ended without an exit code (QEMU: {st})"),
    }
}

pub fn screen_vm(args: &[String]) -> Result<()> {
    let o = parse(args)?;
    let rig = fetch_rig()?;
    if o.fetch_only {
        return Ok(());
    }
    std::fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").context("/dev/kvm")?;
    let dir = cache()?.join(format!("run-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let result = boot(&rig, &dir, &o);
    let keep = o.keep_log || !matches!(result, Ok(c) if c != 124);
    if keep {
        let _ = std::fs::remove_dir_all(dir.join("initramfs"));
        let _ = std::fs::remove_file(dir.join("initramfs.cpio"));
        eprintln!("screen-vm: the machine's console: {}", dir.join("console.log").display());
    } else {
        std::fs::remove_dir_all(&dir)?;
    }
    match result? {
        0 => Ok(()),
        code => std::process::exit(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_argument_stays_one_word_for_sh() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's $HOME"), r"'it'\''s $HOME'");
    }

    #[test]
    fn modules_are_loaded_after_what_they_need() {
        let dep = "k/9p.ko.zst: k/9pnet.ko.zst k/netfs.ko.zst\nk/netfs.ko.zst:\nk/9pnet.ko.zst: k/netfs.ko.zst\nk/9pnet_virtio.ko.zst: k/9pnet.ko.zst k/netfs.ko.zst\n";
        let order = load_order(dep, &["9pnet_virtio", "9p"]).unwrap();
        assert_eq!(order, ["k/netfs.ko.zst", "k/9pnet.ko.zst", "k/9pnet_virtio.ko.zst", "k/9p.ko.zst"]);
        assert!(load_order(dep, &["vkms"]).is_err());
    }

    #[test]
    fn the_command_is_what_follows_the_dashes() {
        let args: Vec<String> = ["--timeout", "5", "--", "ls", "--out"].map(String::from).into();
        let o = parse(&args).unwrap();
        assert_eq!((o.timeout.as_secs(), o.command), (5, vec!["ls".to_string(), "--out".to_string()]));
        assert!(parse(&["--keep-log".into()]).is_err());
    }
}
