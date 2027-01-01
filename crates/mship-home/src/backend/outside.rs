//! What the UI wants from its surroundings ([`Wish`](crate::ui::Wish)): the on-screen keyboard, the GTK shell's pages, this
//! window in front.

use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use mship_core::sway::Sway;

const OSK: &str = "wvkbd-mobintl";
const SHELL: &str = "/usr/local/bin/mship-shell";

/// Show or hide the on-screen keyboard. It reserves its height: sway makes the window lower.
pub fn keyboard(show: bool) {
    let sig = if show { libc::SIGUSR2 } else { libc::SIGUSR1 };
    let me = unsafe { libc::getuid() };
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|p| p.parse::<i32>().ok()) else { continue };
        use std::os::unix::fs::MetadataExt;
        if e.metadata().is_ok_and(|m| m.uid() == me) && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == OSK) {
            unsafe { libc::kill(pid, sig) };
        }
    }
}

/// This window in front of a page or the terminal. Without sway (a PC) there is nothing in front.
pub fn front() {
    if let Ok(mut s) = Sway::session()
        && let Err(e) = s.command("workspace number 1")
    {
        log::warn!("sway: {e}");
    }
}

/// The GTK shell's pages that are open: `mship-shell --page`, one process for all of them.
#[derive(Default)]
pub struct Pages(Vec<(Child, OwnedFd)>);

impl Pages {
    pub fn open(&mut self, page: &str) {
        let shell = shell();
        let r = Command::new(&shell).args(["--page", page]).stdin(Stdio::null()).spawn().and_then(|c| {
            // readable when it ends: no thread and no signal handler for that
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, c.id(), 0) };
            if fd < 0 { Err(std::io::Error::last_os_error()) } else { Ok((c, unsafe { OwnedFd::from_raw_fd(fd as i32) })) }
        });
        match r {
            Ok(p) => self.0.push(p),
            Err(e) => log::error!("the page {page} doesn't open: {}", mship_core::programs::failed(&shell.to_string_lossy(), &e)),
        }
    }

    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.0.iter().map(|(_, fd)| fd.as_fd())
    }

    /// Collect those that ended.
    pub fn reap(&mut self) {
        self.0.retain_mut(|(c, _)| match c.try_wait() {
            Ok(None) => true,
            Ok(Some(s)) => {
                // one that ends well has gone back to our workspace itself (or handed its page to the running one)
                if !s.success() {
                    log::error!("mship-shell --page: {s}");
                    front();
                }
                false
            }
            Err(_) => false,
        });
    }
}

/// The phone's, or on a PC the one built next to this program.
fn shell() -> PathBuf {
    let beside = std::env::current_exe().ok().map(|p| p.with_file_name("mship-shell")).filter(|p| p.is_file());
    beside.unwrap_or_else(|| SHELL.into())
}
