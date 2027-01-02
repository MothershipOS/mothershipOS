//! mothershipOS developer tasks (`cargo xtask <task>`), in the build image (xtask/docker/Dockerfile: Ubuntu with the arm64
//! libraries the shell and the presenter link). What goes on a phone is built with `./build` (yocto/), and only with that.
//!
//! - `check`: clippy (warnings are errors) and the tests
//! - `handle-test`: the handle tests and their test VM, for `mship-dev handles` ([`handletest`])
//! - `abl-dtb`: the nio's ABL-path board DTB ([`abldtb`])
//! - `screen-vm`: run a program in a QEMU machine with a virtual display ([`screen_vm`])

use anyhow::{Result, bail};

mod abldtb;
mod handletest;
mod screen_vm;
mod util;
use util::*;

pub const TARGET: &str = "aarch64-unknown-linux-gnu";

/// crates that only link for the phone (GBM): checked there, not tested on the build host
const PHONE_ONLY: &[&str] = &["mship-presenter"];
/// in no image, and it needs GTK
const NOT_BUILT: &str = "mship-shell";

fn check() -> Result<()> {
    let mut host = vec!["clippy", "--workspace", "--all-targets", "--exclude", NOT_BUILT];
    for c in PHONE_ONLY {
        host.extend(["--exclude", c]);
    }
    host.extend(["--", "-D", "warnings"]);
    cargo(&host)?;
    let mut phone = vec!["clippy", "--target", TARGET];
    for c in PHONE_ONLY {
        phone.extend(["-p", c]);
    }
    phone.extend(["--", "-D", "warnings"]);
    cargo(&phone)?;
    let mut test = vec!["test", "--workspace", "--exclude", NOT_BUILT];
    for c in PHONE_ONLY {
        test.extend(["--exclude", c]);
    }
    cargo(&test)
}

fn main() -> Result<()> {
    let task = std::env::args().nth(1).unwrap_or_default();
    match task.as_str() {
        "check" => check(),
        "abl-dtb" => abldtb::abl_dtb(&std::env::args().skip(2).collect::<Vec<_>>()).map(|_| ()),
        "handle-test" => handletest::package(),
        "screen-vm" => screen_vm::screen_vm(&std::env::args().skip(2).collect::<Vec<_>>()),
        "" | "help" => {
            println!(
                "cargo xtask <task>\n  check        clippy (warnings are errors) and the tests\n  handle-test  the handle tests and their test VM (target/handle-test.tar; mship-dev handles install)\n  abl-dtb [--diagnostic] [--dtbo <img>]  the ABL-path board DTB, checked\n  screen-vm -- <command>  run it in a QEMU machine with a virtual display (vkms)\n\nWhat goes on a phone is built with ./build; one program to try out with cargo build, then mship-dev try."
            );
            Ok(())
        }
        other => bail!("unknown task {other:?} (cargo xtask help)"),
    }
}
