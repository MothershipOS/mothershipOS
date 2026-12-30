//! mship-system: the mothershipOS system jobs (root), one per systemd unit.
//!
//! - `net`: host networking for the VMs at boot ([`net`])
//! - `rtc restore|save|show`: wall time = PMIC RTC + a saved offset ([`rtc`])
//! - `timesync`: the clock from a public server's HTTP Date header, then the RTC offset saved ([`timesync`])
//! - `gpu-noevict`: keep GPU buffers out of swap
//! - `swap`: the swap file, made at the first start ([`swap`])
//! - `gadget-rebind <udc>`, `typec-host <port-partner>`: the USB-C port, from udev ([`usb`])
//! - `boot-ok`: this start came up ([`boot`])
//! - `splash-out`, `splash-in`: the boot logo's fade out and the shell's fade in, around the compositor ([`splash`])
//! - `session-setup`: the host session's phone-specific sway settings, found on the hardware ([`session`])
//! - `vm-install <repository | package> [--name <id>] [--from <id>] [--sha256 <sum>]`: install or update a VM from its repository
//!   (built on the phone) or a prebuilt package; `vm-repair <id>`: an installed one made what its package says again
//!   ([`vminstall`]; `vm-disks <id>` is a step of both)
//! - `vm-remove <id>`: a VM and everything kept for it deleted; without an id: removals that were cut off, finished
//!   ([`vmremove`])

mod boot;
mod net;
mod rtc;
mod session;
mod splash;
mod swap;
mod timesync;
mod usb;
mod vminstall;
mod vmremove;

use std::process::ExitCode;

pub type Res<T> = Result<T, String>;

/// Run a system tool; Err with its stderr if it failed.
pub fn run(cmd: &str, args: &[&str]) -> Res<()> {
    let o = std::process::Command::new(cmd).args(args).output().map_err(|e| mship_core::programs::failed(cmd, &e))?;
    if o.status.success() { Ok(()) } else { Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())) }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn set_clock(t: i64) -> Res<()> {
    let ts = libc::timespec { tv_sec: t, tv_nsec: 0 };
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(format!("set clock: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

fn vm_install(source: &str, mut flags: &[&str]) -> Res<()> {
    let (mut name, mut from, mut sum) = (None, None, None);
    while let [k, v, rest @ ..] = flags {
        match *k {
            "--name" => name = Some(*v),
            "--from" => from = Some(*v),
            "--sha256" => sum = Some(*v),
            _ => break,
        }
        flags = rest;
    }
    if let [f, ..] = flags {
        return Err(format!("vm-install: {f}?"));
    }
    vminstall::install(source, name, from, sum)
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let r = match a.as_slice() {
        ["net"] => net::up(),
        ["rtc", cmd] => rtc::main(cmd),
        ["timesync"] => timesync::sync(),
        // with swap present, msm may evict GEM buffers to it; KVM faulting on an evicted buffer a VM has mapped
        // kills the VM ("vcpu hit unknown error: Bad address")
        ["gpu-noevict"] => std::fs::write("/sys/module/msm/parameters/enable_eviction", "N").map_err(|e| format!("msm eviction: {e}")),
        ["swap"] => swap::make(),
        ["boot-ok"] => boot::boot_ok(),
        ["session-setup"] => session::setup(),
        ["splash-out"] => splash::fade_out(),
        ["splash-in"] => splash::fade_in(),
        ["vm-install", source, flags @ ..] => vm_install(source, flags),
        ["vm-repair", id] => vminstall::repair(id),
        ["vm-remove"] => vmremove::finish_all(),
        ["vm-remove", id] => vmremove::remove(id),
        ["vm-disks", id] => vminstall::disks(id),
        ["gadget-rebind", udc] => usb::gadget_rebind(udc),
        ["typec-host", partner] => usb::typec_host(partner),
        _ => Err("usage: mship-system net | rtc restore|save|show | timesync | gpu-noevict | swap | vm-install <repository|package> [--name <id>] [--from <id>] [--sha256 <sum>] | vm-repair <id> | vm-remove [<id>] | boot-ok | session-setup | splash-out | splash-in | gadget-rebind <udc> | typec-host <port-partner>".into()),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mship-system: {e}");
            ExitCode::FAILURE
        }
    }
}
