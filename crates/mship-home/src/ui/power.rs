//! The phone's sheet: battery, settings, terminal, restart, power off. From the status line, the power key held, or a long press
//! on the settings button.

use mship_core::api::Op;
use mship_liquid::geom::{Rect, rect};
use mship_liquid::scene::Face;

use super::Wish;
use super::kit::{Act, Cx, Fx, Out, Tone, button, row};
use super::sheet::Page;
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

pub struct Power;

impl Page for Power {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y + 4.0;
        y += heading(cx, out, "power", "Phone", rect(at.x, y, at.w, 0.0)) + 6.0;
        let line = |cx: &Cx, out: &mut Out, who: &str, s: &str, y: f32| paragraph(cx, out, who, s, rect(at.x + 4.0, y, at.w - 8.0, 0.0), Face::Regular, t.text.body_dot, t.text.dim, 5);
        y += line(cx, out, "phone-battery", &battery(&cx.model.status), y) + 18.0;
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "settings", "Settings", "Wi-Fi, display, battery, performance", t.text.bright, Some(Act::Page("settings"))) + 8.0;
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "terminal", "Terminal", "mothershipOS's own shell", t.text.bright, Some(Act::Page("terminal"))) + 24.0;
        let running = model::running(cx.model);
        let first = match running.len() {
            0 => "No VM is running.".to_string(),
            1 => format!("{} is shut down first.", running[0]),
            n => format!("{} and {} are shut down first.", running[..n - 1].join(", "), running[n - 1]),
        };
        let w = (at.w - 12.0) / 2.0;
        button(cx, out, rect(at.x, y, w, TALL), "restart", "Restart", Tone::Plain, Act::Page("reboot"));
        button(cx, out, rect(at.x + w + 12.0, y, w, TALL), "power", "Power off", Tone::Danger, Act::Page("off"));
        y += TALL + 12.0;
        y += line(cx, out, "power-first", &first, y);
        y + 4.0 - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let (op, word) = match a {
            Act::Page("reboot") => (Op::Reboot, "Restarting…"),
            Act::Page("off") => (Op::PowerOff, "Powering off…"),
            Act::Page(p @ ("terminal" | "settings")) => {
                fx.wish(Wish::Page(if *p == "settings" { "phone" } else { "terminal" }.into()));
                fx.close = true;
                return;
            }
            _ => return,
        };
        fx.ask(op, "");
        fx.say(if model::running(cx.model).is_empty() { word } else { "Shutting down the VMs…" });
        fx.close = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::vmpage::tests::{NIO, Run};

    #[test]
    fn a_choice_closes_the_sheet_and_says_what_happens() {
        for (scene, act, says) in [("3", "off", "Shutting down the VMs"), ("0", "off", "Powering off"), ("0", "reboot", "Restarting")] {
            let mut r = Run::new(scene, NIO);
            r.power();
            r.tap(Act::Page(act));
            r.pass(1.0);
            assert!(r.app.sheet.is_none() && r.says(says), "{scene} {act} {:?}", r.texts());
            let wanted = if act == "off" { Op::PowerOff } else { Op::Reboot };
            assert!(r.sent().contains(&wanted));
        }
    }

    #[test]
    fn settings_and_terminal_are_pages_of_the_old_shell() {
        for (row, page) in [("terminal", "terminal"), ("settings", "phone")] {
            let mut r = Run::new("3", NIO);
            r.tap(Act::Status);
            r.pass(1.0);
            r.tap(Act::Page(row));
            assert_eq!(r.app.wishes(), [Wish::Page(page.into())]);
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
        let mut r = Run::new("8", NIO);
        r.power();
        let all = r.texts().join(" ");
        assert!(all.contains("are shut down first.") && all.contains("PixelOS") && all.contains("Debian") && !all.contains("Sailfish OS."), "{all}");
    }
}
