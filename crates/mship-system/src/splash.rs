//! The boot logo's fade out and the home screen's fade in: the logo was faded in by mship-init (initramfs) to the saved
//! brightness.
//! - `splash-out` (before mship-screen starts): the backlight to 0, before the panel is taken from the boot logo
//! - `splash-in` (after mship-home started): once its first picture is on the panel (at most 15 s), the backlight to the
//!   saved brightness. Nothing where the panel is off or a VM's: a home screen that is started again lights nobody's pocket.

use std::path::Path;
use std::time::{Duration, Instant};

use mship_core::{backlight, device};
use mship_screen::client::Client;
use mship_screen::proto::State;

use crate::Res;

pub fn fade_out() -> Res<()> {
    // started again: the logo is long gone, and somebody may be looking at a VM
    if Path::new("/run/mothership/screen.json").exists() {
        return Ok(());
    }
    backlight::fade(0, 450).map_err(|e| format!("backlight: {e}"))
}

#[derive(Debug, PartialEq)]
enum Panel {
    /// the home screen is to come
    Waits,
    Shown,
    NotOurs,
}

fn panel(s: &State, output: &str) -> Panel {
    match s.output(output) {
        Some(o) if !o.on || o.front.as_deref() != Some(mship_screen::UI) => Panel::NotOurs,
        Some(o) if o.shown => Panel::Shown,
        _ => Panel::Waits,
    }
}

pub fn fade_in() -> Res<()> {
    let (t, output) = (Instant::now(), device::panel_output());
    while t.elapsed() < Duration::from_secs(15) {
        match Client::connect().map_err(|e| e.to_string()).and_then(|mut c| c.state()).map(|s| panel(&s, &output)) {
            Ok(Panel::NotOurs) => return Ok(()),
            Ok(Panel::Shown) => break,
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    if !backlight::blanked() && backlight::get() > 0 {
        return Ok(()); // lit: the home screen was only started again
    }
    backlight::unblank_dark().and_then(|_| backlight::fade(backlight::saved(), 600)).map_err(|e| format!("backlight: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_screen::proto::Output;

    #[test]
    fn only_a_home_screen_that_is_to_be_seen_is_waited_for() {
        let of = |front: &str, shown: bool, on: bool| State {
            outputs: vec![Output { name: "DSI-1".into(), connected: true, front: Some(front.into()), lent: None, shown, on }], inside: false,
        };
        for (s, want) in [
            (of(".home", false, true), Panel::Waits), (of(".home", true, true), Panel::Shown),
            (of(".home", false, false), Panel::NotOurs), (of("pixel", true, true), Panel::NotOurs),
        ] {
            assert_eq!(panel(&s, "DSI-1"), want, "{s:?}");
        }
        assert_eq!(panel(&State { outputs: vec![], inside: false }, "DSI-1"), Panel::Waits);
    }
}
