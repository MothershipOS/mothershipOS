//! The EL2 boot splash on the panel: the standalone `el2` binary (/bin/el2, static aarch64) draws the word
//! "HYP" in liquid ASCII that melts and is pulled back up as "EL2", on /dev/tty1 (the panel's fb console).
//! This replaces the old typed-log animation (anim.rs) as the earliest thing on the screen, a placeholder
//! until the real mothershipOS boot animation is ready.
//!
//! This is the boot AFTER the EL2 hand-off: a fresh kernel/process, so `/run/el2` from the bringup phase is
//! gone. The bringup phase is on screen for under 2 s, too short for HYP to melt (4.6 s), so it only holds a
//! still HYP. Here HYP is the first thing on the relit panel, in the same place, and the whole animation plays.
//!
//! `start()` forks a child that outlives the root switch (like the old splash backlight ramp) and never
//! blocks init. The child waits for the DRM fbdev to appear, launches `el2 start /dev/tty1` (which forks its
//! own draw daemon and returns at once), lights the backlight and asks for the rest of the steps; el2 gives
//! each the time it needs. `EL2_KEEP` leaves the finished EL2 on the panel, so it stays until something else
//! (the compositor) takes the display over, and the panel never falls back to an empty text console.
//!
//! Boot with `quiet loglevel=0` so kernel console messages don't draw over the splash on tty1.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const EL2: &str = "/bin/el2";
const TTY: &str = "/dev/tty1";

// ---------------------------------------------------------------- the backlight (raised once a frame is up)

fn backlight_dir() -> Option<PathBuf> {
    fs::read_dir("/sys/class/backlight").ok()?.flatten().map(|e| e.path()).filter(|b| b.join("brightness").exists()).min()
}

/// Raise the panel backlight from 0 to `pct`% of max over ~`ms`, evenly in perceived brightness (gamma 2.2) —
/// the same curve the boot-logo fade uses. Best-effort. el2 is a plain terminal program and does not touch the
/// backlight, so without this the panel would stay dark; try_root's splash_fade_in then sees it already up and
/// leaves it alone.
fn backlight_up(pct: u64, ms: u64) {
    let Some(bl) = backlight_dir() else { return };
    let max: f64 = fs::read_to_string(bl.join("max_brightness")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(4095.0);
    let target = max * pct as f64 / 100.0;
    let now: f64 = fs::read_to_string(bl.join("brightness")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0.0);
    let steps = 44u32;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let t = t * t * (3.0 - 2.0 * t); // ease in/out
        let v = ((target / max).powf(1.0 / 2.2) * t).powf(2.2) * max;
        if v > now {
            // never dip below what is already lit: that would be a blink
            let _ = fs::write(bl.join("brightness"), format!("{}", v.round() as u64));
        }
        std::thread::sleep(Duration::from_millis(ms / steps as u64));
    }
}

// ---------------------------------------------------------------- the el2 lifecycle

/// Run one el2 step. Each returns at once. Best-effort: if the binary is missing the splash is simply
/// skipped (the panel is left as the bootloader left it).
fn el2(args: &[&str]) {
    let _ = Command::new(EL2).args(args).env("EL2_KEEP", "1").status();
}

/// Fork a child that shows the el2 splash and drives it through the boot. Returns immediately; the child polls
/// for the framebuffer, draws HYP→EL2, and exits on its own. Never blocks init.
pub fn start() {
    // a phone whose boot image has no el2 keeps its boot logo, and main.rs raises the backlight
    if !Path::new(EL2).exists() {
        return;
    }
    match unsafe { libc::fork() } {
        0 => {
            // wait for the DRM fbdev to appear (display probes a few seconds in), up to ~20 s, so /dev/tty1 is
            // the panel console at its real geometry before el2 opens it
            for _ in 0..1000 {
                if Path::new("/dev/fb0").exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            el2(&["start", TTY]); // HYP
            // light the panel once HYP is on it
            std::thread::sleep(Duration::from_millis(100));
            backlight_up(55, 600);
            // the rest: it melts, rises as EL2, and ends with EL2 left on the panel
            el2(&["melt"]);
            el2(&["done"]);
            unsafe { libc::_exit(0) };
        }
        _ => {}
    }
}
