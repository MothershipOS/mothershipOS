//! `handle-test`: what `mship-dev handles install` puts on the phone, target/handle-test.tar: mship-handle-test and its
//! test VM (mship-testguest, as the only program of an initramfs and of an ext4 root, and a guest kernel).
//! The kernel: MSHIP_TEST_KERNEL, else target/test-kernel/Image, made by crates/mship-handle-test/vm/kernel/build.sh. The Linux
//! VMs' own kernel has only 8 consoles, so the cases of the sensors (hvc13, hvc18, hvc19) can't run on it.
//! The programs: MSHIP_TEST_BIN, a folder with both built elsewhere (statically: target-feature=+crt-static), else built here.

use crate::util::*;
use crate::TARGET;
use anyhow::{Context, Result, ensure};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

/// A newc cpio archive.
struct Cpio {
    out: Vec<u8>,
    ino: u32,
}

impl Cpio {
    fn new() -> Self {
        Cpio { out: vec![], ino: 1 }
    }

    fn pad(&mut self) {
        while !self.out.len().is_multiple_of(4) {
            self.out.push(0);
        }
    }

    fn entry(&mut self, name: &str, mode: u32, data: &[u8]) {
        let fields = [self.ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, 0];
        self.ino += 1;
        self.out.extend(b"070701");
        for f in fields {
            self.out.extend(format!("{f:08x}").as_bytes());
        }
        self.out.extend(name.as_bytes());
        self.out.push(0);
        self.pad();
        self.out.extend(data);
        self.pad();
    }

    fn dir(&mut self, name: &str) {
        self.entry(name, 0o040755, &[]);
    }

    fn file(&mut self, name: &str, mode: u32, data: &[u8]) {
        self.entry(name, 0o100000 | mode, data);
    }

    fn finish(mut self) -> Vec<u8> {
        self.entry("TRAILER!!!", 0, &[]);
        self.out
    }
}

/// The two programs, cross-built: their folder.
fn build() -> Result<PathBuf> {
    let dir = target_dir().join("testguest");
    let flags = std::env::var("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS").unwrap_or_default();
    let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())).current_dir(root())
        .args(["build", "--release", "--target", TARGET, "-p", "mship-testguest", "-p", "mship-handle-test"]).env("CARGO_TARGET_DIR", &dir)
        .env("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS", format!("{flags} -C target-feature=+crt-static")).status()?;
    ensure!(st.success(), "cargo build failed");
    Ok(dir.join(TARGET).join("release"))
}

pub fn package() -> Result<()> {
    let kernel = std::env::var_os("MSHIP_TEST_KERNEL").map(PathBuf::from)
        .unwrap_or_else(|| target_dir().join("test-kernel/Image"));
    ensure!(kernel.is_file(), "{}: no kernel for the test VM (crates/mship-handle-test/vm/kernel/build.sh ../ubuntu_26.04_desktop_VM target/test-kernel, or MSHIP_TEST_KERNEL)", kernel.display());
    // the kernel's name for the clock chip's driver; without it every alarm case fails as if the phone were at fault
    ensure!(std::fs::read(&kernel)?.windows(9).any(|w| w == b"rtc-pl031"), "{}: a kernel without the VM's clock (rtc-pl031), made before build.sh had it: build it again", kernel.display());
    // static, both: the guest is alone in its initramfs, and the tests don't depend on what the phone's images have. Other
    // flags, so a target directory of its own
    let bin = match std::env::var_os("MSHIP_TEST_BIN") {
        Some(d) => PathBuf::from(d),
        None => build()?,
    };
    let guest = std::fs::read(bin.join("mship-testguest"))?;

    let work = target_dir().join("handle-test");
    let _ = std::fs::remove_dir_all(&work);
    let (vm, ird) = (work.join("out/handle-test"), work.join("root"));
    std::fs::create_dir_all(vm.join("pkg"))?;
    let mut c = Cpio::new();
    for d in ["dev", "proc", "sys", "tmp", "run"] {
        c.dir(d);
        std::fs::create_dir_all(ird.join(d))?;
    }
    c.file("init", 0o755, &guest);
    let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(vm.join("pkg/initrd-crosvm-native.img"))?, flate2::Compression::best());
    gz.write_all(&c.finish())?;
    gz.finish()?;
    // the Linux platform boots without an initrd: the same tree as an ext4 root
    std::fs::write(ird.join("init"), &guest)?;
    std::fs::set_permissions(ird.join("init"), std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let img = vm.join("linux.img");
    std::fs::File::create(&img)?.set_len(24 << 20)?;
    run_in(&work, &["mkfs.ext4", "-q", "-F", "-L", "handle-test", "-d", &ird.to_string_lossy(), "-E", "root_owner=0:0", &img.to_string_lossy()])?;
    let src = root().join("crates/mship-handle-test");
    for f in ["vm.json", "vm-linux.json", "mothership-package.json"] {
        std::fs::copy(src.join("vm").join(f), vm.join(f)).context(f)?;
    }
    std::fs::copy(src.join("vm/cmdline.crosvm"), vm.join("pkg/cmdline.crosvm"))?;
    std::fs::copy(&kernel, vm.join("pkg/Image"))?;
    let out = work.join("out");
    std::fs::copy(bin.join("mship-handle-test"), out.join("mship-handle-test"))?;
    let mut files = vec![];
    walk(&out, &mut files)?;
    files.sort();
    let sums = files.iter().map(|f| Ok(format!("{}  {}\n", sha256(f)?, f.strip_prefix(&out)?.display()))).collect::<Result<String>>()?;
    std::fs::write(out.join("SHA256SUMS"), sums)?;
    let tar = target_dir().join("handle-test.tar");
    run_in(&out, &["tar", "--owner=0", "--group=0", "-cf", &tar.to_string_lossy(), "."])?;
    println!("{}", tar.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Cpio;

    #[test]
    fn cpio_newc() {
        let mut c = Cpio::new();
        c.file("init", 0o755, b"abc");
        let out = c.finish();
        assert!(out.starts_with(b"070701"));
        assert_eq!(out.len() % 4, 0);
        assert!(out.windows(10).any(|w| w == b"TRAILER!!!"));
    }
}
