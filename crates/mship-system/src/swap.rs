//! `swap`: the swap file (mship-swapfile.service makes it at the first start): room for two VMs side by side on a phone
//! with 7.5 GB. RAM stays first: swappiness 10.

use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use crate::{Res, run};

const FILE: &str = "/var/lib/mothership/swapfile";
const SIZE: i64 = 4 << 30;

pub fn make() -> Res<()> {
    // under its name only when it is whole
    let new = format!("{FILE}.new");
    let e = |e: std::io::Error| {
        let _ = std::fs::remove_file(&new);
        format!("{new}: {e}")
    };
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new).map_err(e)?;
    if unsafe { libc::fallocate(f.as_raw_fd(), 0, 0, SIZE) } != 0 {
        return Err(e(std::io::Error::last_os_error()));
    }
    f.sync_all().map_err(e)?;
    run("mkswap", &[&new])?;
    std::fs::rename(&new, FILE).map_err(e)
}
