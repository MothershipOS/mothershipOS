//! `boot-ok`: this start came up (mship-boot-ok.service, after multi-user). mship-init counts the starts in
//! /var/lib/mship-boot/attempts: after 3 that didn't come up it takes the images from before, or stays in the RAM host.

use std::io::Write;

use crate::Res;

const ATTEMPTS: &str = "/var/lib/mship-boot/attempts";

pub fn boot_ok() -> Res<()> {
    std::fs::create_dir_all("/var/lib/mship-boot").and_then(|()| std::fs::write(ATTEMPTS, "0\n")).map_err(|e| format!("{ATTEMPTS}: {e}"))?;
    if let Ok(mut k) = std::fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = writeln!(k, "mothership: BOOT_OK");
    }
    Ok(())
}
