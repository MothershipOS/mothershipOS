//! Restart, power off, and the terminal: the power key held, or a long press on the settings button.

use mship_core::api::Op;
use mship_liquid::geom::{Rect, rect};
use mship_liquid::scene::Face;

use super::Wish;
use super::kit::{Act, Cx, Fx, Out, Tone, button, row};
use super::sheet::Page;
use super::vmpage::{heading, paragraph};
use crate::model;

/// the two large buttons
const TALL: f32 = 60.0;

pub struct Power;

impl Page for Power {
    fn draw(&mut self, cx: &Cx, out: &mut Out, at: Rect) -> f32 {
        let t = cx.theme;
        let mut y = at.y + 4.0;
        y += heading(cx, out, "power", "Power", rect(at.x, y, at.w, 0.0)) + 8.0;
        let running = model::running(cx.model);
        let first = match running.len() {
            0 => "No VM is running.".to_string(),
            1 => format!("{} is shut down first.", running[0]),
            _ => format!("Shut down first: {}.", running.join(", ")),
        };
        y += paragraph(cx, out, "power-first", &first, rect(at.x + 4.0, y, at.w - 8.0, 0.0), Face::Regular, t.text.body_dot, t.text.dim, 5) + 20.0;
        button(cx, out, rect(at.x, y, at.w, TALL), "restart", "Restart", Tone::Plain, Act::Page("reboot"));
        y += TALL + 12.0;
        button(cx, out, rect(at.x, y, at.w, TALL), "power", "Power off", Tone::Danger, Act::Page("off"));
        y += TALL + 24.0;
        out.solid(rect(at.x + 12.0, y - 12.5, at.w - 24.0, 1.0), 0.5, t.text.dim.alpha(0.25));
        y += row(cx, out, rect(at.x, y, at.w, 0.0), "terminal", "Terminal", "mothershipOS's own shell", t.text.normal, Some(Act::Page("terminal")));
        y + 4.0 - at.y
    }

    fn act(&mut self, cx: &Cx, a: &Act, fx: &mut Fx) {
        let (op, word) = match a {
            Act::Page("reboot") => (Op::Reboot, "Restarting…"),
            Act::Page("off") => (Op::PowerOff, "Powering off…"),
            Act::Page("terminal") => {
                fx.wish(Wish::Page("terminal".into()));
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
    fn the_terminal_is_a_page_of_the_old_shell() {
        let mut r = Run::new("3", NIO);
        r.power();
        r.tap(Act::Page("terminal"));
        assert_eq!(r.app.wishes(), [Wish::Page("terminal".into())]);
    }

    #[test]
    fn who_is_shut_down_first_is_named() {
        let mut r = Run::new("8", NIO);
        r.power();
        let all = r.texts().join(" ");
        assert!(all.contains("Shut down first") && all.contains("PixelOS") && all.contains("Debian") && !all.contains("Sailfish OS."), "{all}");
    }
}
