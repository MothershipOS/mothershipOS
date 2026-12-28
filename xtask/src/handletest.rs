//! `handle-test`: what `mship-dev handles install` puts on the phone, target/handle-test.tar: mship-handle-test and its
//! test VM (mship-testguest, static, as the only program of an initramfs and of an ext4 root, and a guest kernel).
//! The kernel: MSHIP_TEST_KERNEL, else the Ubuntu desktop VM's (built in ../ubuntu_26.04_desktop_VM: cargo xtask guest-kernel).

use crate::boot::Cpio;
use crate::util::*;
use crate::TARGET;
use anyhow::{Context, Result, ensure};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

pub fn package() -> Result<()> {
    let kernel = std::env::var_os("MSHIP_TEST_KERNEL").map(PathBuf::from)
        .unwrap_or_else(|| root().join("../ubuntu_26.04_desktop_VM/target/guest-kernel/build/arch/arm64/boot/Image"));
    ensure!(kernel.is_file(), "{}: no kernel for the test VM (cargo xtask guest-kernel in the Ubuntu VM's repository, or MSHIP_TEST_KERNEL)", kernel.display());
    cargo(&["build", "--release", "--target", TARGET, "-p", "mship-handle-test"])?;
    let dir = target_dir().join("testguest");
    // alone in its initramfs: static; other flags, so a target directory of its own
    let flags = std::env::var("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS").unwrap_or_default();
    let st = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())).current_dir(root())
        .args(["build", "--release", "--target", TARGET, "-p", "mship-testguest"]).env("CARGO_TARGET_DIR", &dir)
        .env("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS", format!("{flags} -C target-feature=+crt-static")).status()?;
    ensure!(st.success(), "mship-testguest: cargo build failed");
    let guest = std::fs::read(dir.join(TARGET).join("release/mship-testguest"))?;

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
    std::fs::copy(target_dir().join(TARGET).join("release/mship-handle-test"), out.join("mship-handle-test"))?;
    std::fs::copy(src.join("phone/on-phone.sh"), out.join("on-phone.sh"))?;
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
