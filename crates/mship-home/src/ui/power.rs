//! The phone's sheet: battery, settings, terminal, restart, power off. From the status line, the power key held, or a long press
//! on the settings button.

use mship_core::api::Op;
use mship_liquid::geom::{Rect, rect};
use mship_liquid::scene::Face;

use super::cards::{Asked, question};
use super::kit::{Act, Cx, Fx, Out, Tone, button, row};
use super::page::Page;
use super::place::Place;
use super::vmpage::{heading, paragraph};
use crate::model;

fn battery(s: &model::Status) -> String {
    let Some(b) = s.battery else { return "No battery".into() };
    let how = match (s.charging, s.full) {
        (_, true) => ", full",
        (true, _) => ", charging",
        _ if b <= 15 => ", low",
        _ => "",
    };
    format!("Battery {b} %{how}{}", s.temp.map_or(String::new(), |t| format!(", {t:.0} °C")))
}

/// the two large buttons
const TALL: f32 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum What {
    Restart,
    Off,
}

pub struct Power {
    /// restart and power off ask first
    asks: bool,
    asking: Option<What>,
}

impl Power {
    pub fn new(asks: bool) -> Power {
        Power { asks, asking: None }
    }

    fn does(&mut self, cx: &Cx, what: What, fx: &mut Fx) {
        let (op, word) = match what {
            What::Restart => (Op::Reboot, "Restarting…"),
            What::Off => (Op::PowerOff, "Powering off…"),
        };
        fx.ask(op, "");
        fx.say(if model::running(cx.model).is_empty() { word } else { "Shutting down the VMs…" });
        fx.close = true;
    }
}

/// Who is shut down before the phone is.
fn first(m: &model::Model) -> String {
    let running = model::running(m);
    match running.len() {
        0 => "No VM is running.".to_string(),
        1 => format!("{} is shut down first.", running[0]),
        n => format!("{} and {} are shut down first.", running[..n - 1].join(", "), running[n - 1]),
    }
}

impl Page for Power {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let first = first(cx.model);
        if let Some(what) = self.asking {
            let (symbol, verb, yes, title, tone) = match what {
                What::Restart => ("restart", "Restart", "reboot-yes", "Restart the phone?", Tone::Main),
                What::Off => ("power", "Power off", "off-yes", "Power the phone off?", Tone::Danger),
            };
            let (yes, no) = (Act::Page(yes), Act::Page("keep"));
            return question(cx, out, at, &Asked { symbol, title, text: &first, more: None, verb, tone, hold: false, yes, no });
        }
        let mut y = at.y + 4.0;
        y += heading(cx, out, "power", "Phone", rect(at.x, y, at.w, 0.0)) + 6.0;
        let line = |cx: &Cx, out: &mut Out, who: &str, s: &str, y: f32| paragraph(cx, out, who, s, rect(at.x + 4.0, y, at.w - 8.0, 0.0), Face::Regular, t.text.body_dot, t.text.dim, 5);
        let day = cx.model.day.to_string();
        if !day.is_empty() {
            y += line(cx, out, "phone-day", &day, y) + 2.0;
        }
        y += line(cx, out, "phone-battery", &battery(&cx.model.status), y) + 18.0;
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "settings", "Settings", "Wi-Fi, display, battery, performance", t.text.bright, Some(Act::Go(Place::Phone))) + 8.0;
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "terminal", "Terminal", "mothershipOS's own shell", t.text.bright, Some(Act::Go(Place::Terminal))) + 24.0;
        let w = (at.w - 12.0) / 2.0;
        let (restart, off) = (Act::Page("reboot"), Act::Page("off"));
        if !self.asks {
            out.sure(&restart);
            out.sure(&off);
        }
        button(cx, out, rect(at.x, y, w, TALL), "restart", "Restart", Tone::Plain, restart);
        button(cx, out, rect(at.x + w + 12.0, y, w, TALL), "power", "Power off", Tone::Danger, off);
        y += TALL + 12.0;
        y += line(cx, out, "power-first", &first, y);
        y + 4.0 - at.y
    }

    fn view(&self) -> u32 {
        self.asking.map_or(0, |a| 1 + a as u32)
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        match a {
            Act::Page(w @ ("reboot" | "off")) if self.asking.is_none() => {
                let what = if *w == "off" { What::Off } else { What::Restart };
                if self.asks { self.asking = Some(what) } else { self.does(cx, what, fx) }
            }
            Act::Page("reboot-yes") if self.asking == Some(What::Restart) => self.does(cx, What::Restart, fx),
            Act::Page("off-yes") if self.asking == Some(What::Off) => self.does(cx, What::Off, fx),
            Act::Page("keep") => self.asking = None,
            _ => {}
        }
    }

    fn back(&mut self, _cx: &Cx, _fx: &mut Fx) -> bool {
        self.asking.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tests::Run;

    #[test]
    fn a_choice_closes_the_sheet_and_says_what_happens() {
        for (scene, act, says) in [("3", "off", "Shutting down the VMs"), ("0", "off", "Powering off"), ("0", "reboot", "Restarting")] {
            let mut r = Run::new(scene);
            r.power();
            r.tap(Act::Page(act));
            r.pass(1.0);
            assert!(r.app.sheet.is_none() && r.says(says), "{scene} {act} {:?}", r.texts());
            let wanted = if act == "off" { Op::PowerOff } else { Op::Reboot };
            assert!(r.sent().contains(&wanted));
        }
    }

    #[test]
    fn from_a_touch_restart_and_power_off_ask_first_and_name_who_is_shut_down() {
        for (act, yes, wanted) in [("off", "off-yes", Op::PowerOff), ("reboot", "reboot-yes", Op::Reboot)] {
            let mut r = Run::new("3");
            r.tap(Act::Status);
            r.pass(1.0);
            r.tap(Act::Page(act));
            r.pass(0.5);
            assert!(r.says("PixelOS") && r.says("shut down first") && !r.sent().contains(&wanted) && r.app.sheet.is_some(), "{:?}", r.texts());
            r.tap(Act::Page("keep"));
            r.pass(0.5);
            r.tap(Act::Page(act));
            r.input(crate::input::Input::Key(crate::input::Key::Back));
            r.pass(0.5);
            assert!(r.has(Act::Page(act)) && !r.sent().contains(&wanted), "back is a no");
            r.tap(Act::Page(act));
            r.pass(0.5);
            r.tap(Act::Page(yes));
            r.pass(1.0);
            assert!(r.app.sheet.is_none() && r.sent().iter().filter(|o| **o == wanted).count() == 1);
        }
    }

    #[test]
    fn the_sheet_says_what_day_it_is() {
        let mut r = Run::new("3");
        r.power();
        assert!(r.says("Saturday, 2 January") && r.says("Battery"), "{:?}", r.texts());
    }

    #[test]
    fn settings_and_terminal_are_pages_and_the_sheet_goes() {
        for place in [Place::Terminal, Place::Phone] {
            let mut r = Run::new("3");
            r.tap(Act::Status);
            r.pass(1.0);
            r.tap(Act::Go(place.clone()));
            r.pass(1.0);
            assert!(r.place() == Some(place) && r.app.sheet.is_none());
            // the page is ours: no program is started for it
            assert!(r.app.wishes().is_empty());
        }
    }

    #[test]
    fn the_battery_in_words() {
        let s = |b, charging, full, temp| battery(&model::Status { battery: b, charging, full, temp, ..Default::default() });
        assert_eq!(s(Some(76), true, false, Some(31.2)), "Battery 76 %, charging, 31 °C");
        assert_eq!(s(Some(100), false, true, None), "Battery 100 %, full");
        assert_eq!(s(Some(12), false, false, None), "Battery 12 %, low");
        assert_eq!(s(None, false, false, None), "No battery");
    }

    #[test]
    fn who_is_shut_down_first_is_named() {
        let mut r = Run::new("8");
        r.power();
        let all = r.texts().join(" ");
        assert!(all.contains("are shut down first.") && all.contains("PixelOS") && all.contains("Debian") && !all.contains("Sailfish OS."), "{all}");
    }
}
