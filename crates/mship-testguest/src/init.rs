//! Process 1 of the test VM.

use std::ffi::CString;
use std::time::Duration;

/// A line in the kernel log (hvc0: the VM's kernel.log on the host).
pub fn kmsg(s: &str) {
    let _ = std::fs::write("/dev/kmsg", format!("<4>mship-testguest: {s}\n"));
}

fn mount(kind: &str, on: &str, data: &str) {
    let _ = std::fs::create_dir_all(on);
    let c = |s: &str| CString::new(s).unwrap();
    let (kind, on, data) = (c(kind), c(on), c(data));
    unsafe { libc::mount(kind.as_ptr(), on.as_ptr(), kind.as_ptr(), 0, data.as_ptr().cast()) };
}

fn lo_up() {
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        let mut r: libc::ifreq = std::mem::zeroed();
        r.ifr_name[0] = b'l' as libc::c_char;
        r.ifr_name[1] = b'o' as libc::c_char;
        r.ifr_ifru.ifru_flags = (libc::IFF_UP | libc::IFF_RUNNING) as i16;
        libc::ioctl(s, libc::SIOCSIFFLAGS as _, &r);
        libc::close(s);
    }
}

pub fn power_off() -> ! {
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

pub fn run() -> ! {
    mount("devtmpfs", "/dev", "");
    mount("proc", "/proc", "");
    mount("sysfs", "/sys", "");
    mount("devpts", "/dev/pts", "ptmxmode=0666");
    mount("tmpfs", "/dev/shm", "");
    mount("tmpfs", "/tmp", "");
    mount("tmpfs", "/run", "");
    mount("debugfs", "/sys/kernel/debug", "");
    lo_up();
    let up = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    kmsg(&format!("up after {} s", up.split_whitespace().next().unwrap_or("?")));
    loop {
        // no threads here: the child of a fork may do anything
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe { libc::setsid() };
            crate::transport::serve_console();
            let e = crate::transport::serve_vsock();
            kmsg(&format!("vsock: {e:?}"));
            // a console may still be served; without one the next server may have more luck
            std::thread::sleep(Duration::from_secs(if e.is_err() { 30 } else { 0 }));
            std::process::exit(1);
        }
        loop {
            let mut st = 0;
            let p = unsafe { libc::waitpid(-1, &mut st, 0) };
            if p == pid || p < 0 {
                if !(libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0) {
                    kmsg(&format!("the server ended (status {st:#x}): starting it again"));
                    std::thread::sleep(Duration::from_millis(300));
                }
                break;
            }
        }
    }
}
