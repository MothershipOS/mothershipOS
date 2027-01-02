//! The phone's displays: whose turn it is on them, and the panel switched on and off with its backlight. mship-screen has them and
//! does it ([`Owner`]); what it says is so: a phone whose screen flag, panel and backlight disagree is made to agree with it
//! ([`follow`]). The power key switches the panel (powerkey.rs), the home screen switches it off after the screen timeout.
//! Who draws on a display reads its touchscreen and keys too, so nothing has to be told not to listen while it is dark.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mship_core::backlight;
use mship_host::power as hpower;
use mship_host::util::Result;
use mship_screen::UI;
use mship_screen::client::Client;
use mship_screen::proto::State;

use crate::handover::Handover;

/// What the handover needs of the displays; a test has its own.
pub trait Screen: Send + Sync {
    /// The panel is this VM's (by name; None: the home screen's), and lit.
    fn panel_to(&self, vm: Option<&str>);
    /// The external display is this VM's, or nobody's.
    fn external_to(&self, vm: Option<&str>);
    /// The panel and its backlight, while no VM has it.
    fn power(&self, on: bool);
    fn state(&self) -> Option<State>;
}

/// The panel's connector (mship_core::device).
fn panel() -> String {
    mship_core::device::panel_output()
}

fn external() -> String {
    mship_core::device::output("display-ext")
}

/// mship-screen.
#[derive(Default)]
pub struct Owner {
    /// the power key during the timeout's fade
    one: Mutex<()>,
}

impl Owner {
    fn ask<T>(&self, what: impl FnOnce(&mut Client) -> std::result::Result<T, String>) -> Option<T> {
        let r = Client::connect().map_err(|e| format!("mship-screen: {e}")).and_then(|mut c| what(&mut c));
        r.map_err(|e| println!("{e}")).ok()
    }

    /// Lit by `light`, and its first picture there, before the backlight shows it.
    fn lit(&self, light: impl FnOnce(&mut Client) -> std::result::Result<(), String>) {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        backlight::panel_on(|| {
            self.ask(|c| {
                light(c)?;
                let end = Instant::now() + Duration::from_secs(2);
                // (a guest may take longer to its first picture than anybody wants to look at nothing)
                while Instant::now() < end && backlight::blanked() && !c.state()?.output(&panel()).is_some_and(|o| o.shown) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(())
            });
        });
    }
}

impl Screen for Owner {
    fn panel_to(&self, vm: Option<&str>) {
        self.lit(|c| c.front(&panel(), vm));
    }

    fn external_to(&self, vm: Option<&str>) {
        self.ask(|c| c.front(&external(), vm));
    }

    fn power(&self, on: bool) {
        if on {
            return self.lit(|c| c.power(&panel(), true));
        }
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        backlight::panel_off(|| {
            self.ask(|c| c.power(&panel(), false));
        });
    }

    fn state(&self) -> Option<State> {
        self.ask(Client::state)
    }
}

pub fn set(handover: &Handover, on: bool) -> Result<()> {
    if on {
        hpower::set_screen(true)?;
        handover.display().power(true);
        handover.screen(true);
    } else {
        handover.screen(false); // a VM that has the panel gives it back, for now
        handover.display().power(false);
        hpower::set_screen(false)?;
    }
    Ok(())
}

/// Is the panel lit, as far as it is the host's business? None: a VM has it, or nobody answers.
fn lit(s: &State) -> Option<bool> {
    s.output(&panel()).filter(|o| o.front.as_deref() == Some(UI)).map(|o| o.on)
}

/// Is the screen on? (the saved flag while a VM has it)
pub fn is_on(handover: &Handover) -> bool {
    handover.display().state().and_then(|s| lit(&s)).unwrap_or_else(hpower::screen_on)
}

pub fn toggle(handover: &Handover) -> Result<bool> {
    let on = !is_on(handover);
    set(handover, on)?;
    Ok(on)
}

/// What doesn't agree with the panel: (the saved flag, the backlight), each the value it should have.
fn disagree(on: bool, flag: bool, dark: bool) -> (Option<bool>, Option<bool>) {
    ((flag != on).then_some(on), (dark == on).then_some(on))
}

/// Follows mship-screen: what it did by itself (a VM whose presenter is gone, a key while mothershipd was away) is taken over,
/// and the flag and the backlight agree with the panel after any start of anything.
pub fn follow(handover: Arc<Handover>) {
    /// a switch that is under way, or the boot's fade (mship-system splash-in), isn't a disagreement
    const SETTLED: Duration = Duration::from_millis(1500);
    let one = move || -> std::result::Result<(), String> {
        let mut c = Client::connect().map_err(|e| e.to_string())?;
        let mut s = c.follow()?;
        loop {
            handover.adopt(&panel(), &external());
            if let Some(o) = s.output(&panel()).filter(|o| !o.on || o.shown)
                && lit(&s).is_some_and(|on| disagree(on, hpower::screen_on(), backlight::blanked()) != (None, None))
            {
                let on = o.on;
                std::thread::sleep(SETTLED);
                if Client::connect().map_err(|e| e.to_string())?.state().is_ok_and(|now| lit(&now) == Some(on)) {
                    let (flag, light) = disagree(on, hpower::screen_on(), backlight::blanked());
                    if let Some(on) = flag {
                        println!("screen: the panel is {}, and so is the screen now", if on { "on" } else { "off" });
                        if let Err(e) = hpower::set_screen(on) {
                            println!("screen: {e}");
                        }
                    }
                    if let Some(on) = light {
                        handover.display().power(on);
                    }
                }
            }
            s = c.next()?;
        }
    };
    let run = move || {
        let mut told = false;
        loop {
            let t = Instant::now();
            if let Err(e) = one()
                && (!told || t.elapsed() > Duration::from_secs(60))
            {
                println!("screen: {e}");
                told = true;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    };
    std::thread::Builder::new().name("screen".into()).spawn(run).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_and_backlight_follow_the_panel() {
        assert_eq!(disagree(true, true, false), (None, None));
        assert_eq!(disagree(false, false, true), (None, None));
        // a start with the screen on after it was off, and the other way round
        assert_eq!(disagree(true, false, true), (Some(true), Some(true)));
        assert_eq!(disagree(false, true, false), (Some(false), Some(false)));
        assert_eq!(disagree(true, false, false), (Some(true), None));
    }
}
