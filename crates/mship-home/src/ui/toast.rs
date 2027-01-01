//! A message that flows in above the buttons and out again. The next one takes its place: its letters flow.

use mship_liquid::anim::Spring;
use mship_liquid::geom::{Rect, vec2};
use mship_liquid::scene::{Face, Layer, Next};

use super::kit::{Act, CLEAR, Cx, Out, mix};
use super::layout::{self, Line};

pub struct Toast {
    text: String,
    error: bool,
    /// how long it is to be read, and until when: that begins when it is first seen
    time: f64,
    until: Option<f64>,
    s: Spring,
}

impl Toast {
    pub fn says(&self, text: &str) -> bool {
        self.text == text
    }

    pub fn show(was: Option<Toast>, text: String, error: bool, time: f32) -> Toast {
        let mut s = was.map_or(Spring::at(0.0), |t| t.s);
        s.target = 1.0;
        // a long one takes longer to read
        let time = time as f64 + text.len() as f64 * 0.025;
        Toast { text, error, time, until: None, s }
    }

    pub fn leave(&mut self) {
        self.until = Some(0.0);
    }

    pub fn over(&self, now: f64) -> bool {
        self.until.is_some_and(|t| now >= t)
    }

    pub fn gone(&self) -> bool {
        self.s.target == 0.0 && self.s.value < 0.01
    }

    pub fn draw(&mut self, cx: &Cx, out: &mut Out) {
        let t = cx.theme;
        let until = *self.until.get_or_insert(cx.now + self.time);
        if cx.now >= until {
            self.s.target = 0.0;
        } else {
            out.due(Next::At(until));
        }
        let leaving = self.s.target == 0.0;
        let k = out.spring(cx, &mut self.s, t.motion.spring_time, if leaving { 1.0 } else { t.motion.spring_damping });
        let wide = cx.m.size.x - 2.0 * t.layout.margin - 44.0;
        let ls = layout::lines(&cx.m, &self.text, vec2(0.0, 0.0), Face::Regular, t.text.body_dot, wide, 4);
        let (w, h) = (ls.iter().map(|l| l.size.x).fold(0.0, f32::max) + 44.0, ls.iter().map(|l| l.size.y).sum::<f32>() + 26.0);
        // a drop that rises from below and spreads
        let foot = cx.m.size.y - 22.0 - t.layout.round_button - 18.0;
        let mid = vec2(cx.m.size.x / 2.0, mix(cx.m.size.y + h, foot - h / 2.0, k));
        let w = mix(h, w, k.clamp(0.0, 1.1)).min(cx.m.size.x - 16.0);
        let r = Rect { x: mid.x - w / 2.0, y: mid.y - h / 2.0, w, h };
        let glass = if self.error { t.glass.failed } else { t.glass.sheet };
        out.glass(r, (h / 2.0).min(26.0), CLEAR, glass, cx.press(&Act::Toast));
        let show = ((k - 0.5) * 2.0).clamp(0.0, 1.0);
        if show < 1.0 {
            out.push(Layer { clip: Some(r), opacity: show, ..Layer::default() });
        }
        for (i, l) in ls.iter().enumerate() {
            let l = Line { pos: l.pos + vec2(mid.x - l.size.x / 2.0, r.y + 13.0), ..l.clone() };
            out.line("toast", &i.to_string(), &l, cx.ink(if self.error { t.text.error } else { t.text.bright }));
        }
        if show < 1.0 {
            out.pop();
        }
        out.hit(r, false, Act::Toast);
    }
}
