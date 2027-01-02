//! The home screen: status line, title, the pills, the two round buttons.

use mship_liquid::geom::{Rect, Vec2, rect, vec2};
use mship_liquid::scene::{Face, Ink, Layer, Next};

use super::Wall;
use super::kit::{Act, Cx, Out, button, round_button};
use super::layout::{self, Line};
use super::pill::{self, Pill};
use super::scroll::Scroll;
use crate::model::{Model, State};

#[derive(Default)]
pub struct Home {
    pub pills: Vec<Pill>,
    pub scroll: Scroll,
    /// whose pill asks "Stop?", and since when
    asking: Option<(String, f64)>,
    /// the first list is simply there; later ones grow in
    filled: bool,
}

pub fn clock(w: Wall, h24: bool) -> String {
    if h24 { format!("{:02}:{:02}", w.hour, w.minute) } else { format!("{}:{:02}", (w.hour + 11) % 12 + 1, w.minute) }
}

fn summary(m: &Model) -> String {
    let n = m.vms.len();
    let asleep = m.vms.iter().filter(|v| v.state == State::Asleep).count();
    let stopping = m.vms.iter().filter(|v| v.state == State::Stopping).count();
    let on = m.vms.iter().filter(|v| v.running && !matches!(v.state, State::Asleep | State::Stopping)).count();
    let all: Vec<_> = [(on, "running"), (asleep, "asleep"), (stopping, "stopping")].into_iter().filter(|(k, _)| *k > 0).collect();
    let mut s = match (n, &all[..]) {
        _ if !m.connected => return "mothershipd isn't running".into(),
        _ if !m.known => return "one moment…".into(),
        (0, ..) => return "no VMs yet".into(),
        (1, []) => "1 VM, off".into(),
        (1, [(_, is), ..]) => format!("1 VM, {is}"),
        (_, []) => format!("{n} VMs, all off"),
        (_, [(k, is)]) => format!("{n} VMs, {k} {is}"),
        (_, all) => all.iter().map(|(k, is)| format!("{k} {is}")).collect::<Vec<_>>().join(", "),
    };
    match m.updates {
        0 => {}
        1 => s += ", 1 update",
        u => s += &format!(", {u} updates"),
    }
    s
}

/// how long a pill asks
const ASK_S: f64 = 3.0;

impl Home {
    /// "Stop?" on this pill, on no other.
    pub fn ask(&mut self, id: &str, now: f64) {
        if !self.asks(id) {
            self.asking = Some((id.into(), now));
        }
    }

    pub fn asks(&self, id: &str) -> bool {
        self.asking.as_ref().is_some_and(|(a, _)| a == id)
    }

    /// True: it did ask.
    pub fn unask(&mut self) -> bool {
        self.asking.take().is_some()
    }

    /// Pills for the VMs there are now.
    pub fn sync(&mut self, cx: &Cx) {
        let l = layout::home(&cx.m, cx.theme, cx.model.vms.len());
        self.pills.retain(|p| cx.model.vm(&p.id).is_some());
        for (i, v) in cx.model.vms.iter().enumerate() {
            let y = l.pills[i].y;
            match self.pills.iter_mut().find(|p| p.id == v.id) {
                Some(p) => {
                    p.update(v, cx.theme, cx.now);
                    p.y.target = y;
                }
                None => self.pills.push(Pill::new(v, cx.theme, y, self.filled, cx.now)),
            }
        }
        self.filled |= cx.model.known;
        // it stopped by itself, or nobody answers
        self.asking.take_if(|(id, t)| cx.now >= *t + ASK_S || !cx.model.vm(id).is_some_and(pill::stops));
        self.scroll.max = l.scroll;
    }

    pub fn place(&self, cx: &Cx, id: &str) -> Option<Rect> {
        let p = self.pills.iter().find(|p| p.id == id)?;
        let l = &cx.theme.layout;
        Some(rect(l.margin, p.y.value - self.scroll.pos, cx.m.size.x - 2.0 * l.margin, l.pill_height))
    }

    pub fn draw(&mut self, cx: &Cx, out: &mut Out) {
        let (t, m) = (cx.theme, &cx.m);
        let l = layout::home(m, t, cx.model.vms.len());
        self.scroll.step(cx.dt, t.motion.scroll_friction);
        if self.scroll.moving() {
            out.due(Next::Now);
        }
        let up = vec2(0.0, -self.scroll.pos);

        // what scrolls fades out below the status line, and before it gets to the round buttons, whose strip stays free. A layer has one length for
        // both edges: each pill goes into the one whose edge it is near
        let scrolls = l.scroll > 0.0 || self.scroll.pos != 0.0;
        let (low, fade) = (l.add.y - 2.0, 44.0);
        let layer = |top: f32, bottom: f32, feather: f32| Layer { clip: Some(rect(0.0, top, m.size.x, bottom - top)), feather, ..Layer::default() };
        if scrolls {
            out.push(layer(l.status.bottom(), m.size.y + 100.0, 18.0));
        }
        let title = Line::new(m, "mothershipOS", l.title + up, Face::Bold, t.text.title_dot);
        out.line("title", "", &title, cx.ink(t.text.bright));
        let sub = Line::new(m, &summary(cx.model), l.subtitle + up, Face::Regular, t.text.state_dot);
        out.line("subtitle", "", &sub, Ink { color: t.text.dim, glow: 0.0, wet: 0.6 });

        // from top to bottom, whatever order they came in
        self.pills.sort_by(|a, b| a.y.value.total_cmp(&b.y.value));
        let mut lower = false;
        if let Some((_, t)) = &self.asking {
            out.due(Next::At(t + ASK_S));
        }
        for p in &mut self.pills {
            let Some(v) = cx.model.vm(&p.id) else { continue };
            let y = out.spring(cx, &mut p.y, t.motion.spring_time, 1.0);
            let r = rect(t.layout.margin, y, m.size.x - 2.0 * t.layout.margin, t.layout.pill_height).moved(up);
            if scrolls && !lower && r.bottom() + 12.0 > low - fade {
                lower = true;
                out.pop();
                out.push(layer(-fade, low, fade));
            }
            let asked = self.asking.as_ref().is_some_and(|(id, _)| *id == p.id);
            p.draw(cx, out, v, r, asked);
        }
        if cx.model.vms.is_empty() && cx.model.connected && cx.model.known {
            let r = rect(l.empty.x, l.empty.y, l.empty.w, 84.0);
            button(cx, out, r.moved(up), "plus", "Add your first VM", super::kit::Tone::Main, Act::Add);
        }
        if scrolls {
            out.pop();
        }

        round_button(cx, out, l.settings, "settings", Act::Settings);
        round_button(cx, out, l.add, "plus", Act::Add);
    }

    /// From the right: time, battery, Wi-Fi. Above everything, also above a sheet; a touch opens the phone's sheet.
    pub fn status(&self, cx: &Cx, out: &mut Out, wall: Wall, touch: bool) {
        let (t, s) = (cx.theme, &cx.model.status);
        let r = layout::home(&cx.m, t, 0).status;
        let place = out.items.len();
        let ink = t.text.bright;
        let mid = r.center().y;
        let line = Line::new(&cx.m, &clock(wall, s.clock24), Vec2::default(), Face::Regular, t.text.body_dot);
        let mut x = r.right() - line.size.x;
        if !s.clock24 {
            let half = Line::new(&cx.m, if wall.hour < 12 { "am" } else { "pm" }, Vec2::default(), Face::Small, t.text.small_dot);
            x -= half.size.x + 4.0;
            // on the digits' line
            let low = mid + line.size.y / 2.0 - half.size.y;
            out.line("clock-half", "", &Line { pos: vec2(r.right() - half.size.x, low), ..half }, Ink { color: ink, glow: 0.0, wet: 0.5 });
        }
        out.line("clock", "", &Line { pos: vec2(x, mid - line.size.y / 2.0), ..line }, cx.ink(ink));
        if let Some(b) = s.battery {
            // lying, like Android's: a shell, what is in it, its pole
            let (w, h) = (26.0, 13.0);
            x -= 10.0 + w + 2.5;
            let shell = rect(x, mid - h / 2.0, w, h);
            let color = if s.charging { t.text.normal } else if b <= 5 { t.text.error } else if b <= 15 { t.text.warn } else { ink };
            out.solid(shell, 4.0, ink.alpha(0.28));
            out.solid(rect(shell.right() + 1.0, mid - 2.5, 1.8, 5.0), 0.9, ink.alpha(0.45));
            let inner = shell.grown(-1.5);
            out.solid(Rect { w: (inner.w * b as f32 / 100.0).max(3.0), ..inner }, 2.7, color);
            let text = Line::new(&cx.m, &format!("{b}"), Vec2::default(), Face::Small, t.text.small_dot);
            x -= text.size.x + 6.0;
            out.line("battery", "", &Line { pos: vec2(x, mid - text.size.y / 2.0), ..text }, Ink { color: if b <= 15 && !s.charging { color } else { ink }, glow: 0.0, wet: 0.5 });
            if s.charging {
                x -= 13.0;
                out.symbol("bolt", rect(x, mid - 7.0, 14.0, 14.0), t.text.normal, 1.0);
            }
        }
        if let Some(w) = s.wifi {
            x -= 8.0 + 17.0;
            out.symbol(&format!("wifi-{}", w.min(4)), rect(x, mid - 8.5, 17.0, 17.0), ink, 1.0);
        }
        // the light of a finger lies behind it
        let p = cx.press(&Act::Status).map_or(0.0, |p| p.1);
        if p > 0.0 {
            out.solid(rect(x - 12.0, mid - 15.0, r.right() + 12.0 - x + 12.0, 30.0), 15.0, t.text.bright.alpha(0.16 * p));
            if let Some(i) = out.items.pop() {
                out.items.insert(place, i);
            }
        }
        if touch {
            let h = t.layout.touch_min.max(r.h);
            out.hit(rect(x - 12.0, (mid - h / 2.0).max(0.0), cx.m.size.x - x + 12.0, h), false, Act::Status);
        }
    }
}
