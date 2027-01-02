//! A line that can be typed in.

use mship_liquid::font::{caret, clean, dot_px, measure, place};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::Face;

use super::kit::{Act, Cx, Out};
use super::layout::{Line, height};
use crate::input::{Input, Key};

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// each letter with a number of its own: it keeps its drops whatever is typed around it
    text: Vec<(char, u32)>,
    next: u32,
    caret: usize,
    max: usize,
}

impl Field {
    pub fn new(text: &str, max: usize) -> Field {
        let text: Vec<(char, u32)> = clean(text).chars().take(max).zip(0..).collect();
        Field { caret: text.len(), next: text.len() as u32, text, max }
    }

    pub fn text(&self) -> String {
        self.text.iter().map(|l| l.0).collect()
    }

    /// Typed text and the keys that change it or move in it; false: not for a field.
    pub fn input(&mut self, i: &Input) -> bool {
        match i {
            Input::Text(s) => {
                for c in clean(s).chars().filter(|c| !c.is_control()) {
                    if self.text.len() < self.max {
                        self.text.insert(self.caret, (c, self.next));
                        self.next += 1;
                        self.caret += 1;
                    }
                }
            }
            Input::Key(Key::Backspace) if self.caret > 0 => {
                self.caret -= 1;
                self.text.remove(self.caret);
            }
            Input::Key(Key::Delete) if self.caret < self.text.len() => {
                self.text.remove(self.caret);
            }
            Input::Key(Key::Backspace | Key::Delete) => {}
            Input::Key(Key::Left) => self.caret = self.caret.saturating_sub(1),
            Input::Key(Key::Right) => self.caret = (self.caret + 1).min(self.text.len()),
            Input::Key(Key::Home) => self.caret = 0,
            Input::Key(Key::End) => self.caret = self.text.len(),
            _ => return false,
        }
        true
    }

    /// In `r`, in the middle of its height; the part around the caret when it is longer. `hint` while it is empty.
    /// The caret is still: one that blinks would be a frame every half second.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&self, cx: &Cx, out: &mut Out, r: Rect, name: &str, hint: &str, focused: bool, act: Act) {
        let t = cx.theme;
        let (face, dot) = (Face::Regular, t.text.name_dot);
        let wide = |t: &[(char, u32)]| measure(&t.iter().map(|l| l.0).collect::<String>(), face, dot, cx.m.scale).x;
        let room = r.w - 4.0;
        // the caret stays in sight: as much before it as fits, then what follows
        let mut from = 0;
        while focused && wide(&self.text[from..self.caret]) > room {
            from += 1;
        }
        let to = (from..=self.text.len()).rev().find(|e| wide(&self.text[from..*e]) <= room).unwrap_or(from);
        let shown: String = self.text[from..to].iter().map(|l| l.0).collect();
        let y = r.center().y - height(&cx.m, face, dot) / 2.0;
        if self.text.is_empty() {
            let l = super::layout::lines(&cx.m, hint, vec2(r.x + 2.0, r.center().y - height(&cx.m, face, t.text.body_dot) / 2.0), face, t.text.body_dot, r.w, 1);
            out.lines("field-hint", name, &l, mship_liquid::scene::Ink { color: t.text.dim, glow: 0.0, wet: 0.5 });
        }
        // a line by itself for each letter: as one line, each key would start the flow again, and who types fast would see
        // nothing until the end
        let px = dot_px(dot, cx.m.scale) / cx.m.scale;
        for ((c, x), (_, id)) in place(&shown, face).0.into_iter().zip(&self.text[from..to]).filter(|((c, _), _)| *c != ' ') {
            let c = c.to_string();
            let own = place(&c, face).0[0].1;
            out.line("field", &format!("{name}/{id}"), &Line::new(&cx.m, &c, vec2(r.x + (x - own) as f32 * px, y), face, dot), cx.ink(t.text.bright));
        }
        if focused {
            out.focus = Some(r);
            let x = r.x + caret(&shown, face, self.caret - from) as f32 * px;
            out.solid(rect(x - 1.0, r.center().y - 13.0, 2.5, 26.0), 1.25, t.text.bright);
        }
        out.hit(rect(r.x, r.center().y - r.h.max(t.layout.touch_min) / 2.0, r.w, r.h.max(t.layout.touch_min)), false, act);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_moving_and_deleting() {
        let mut f = Field::new("Pixel", 8);
        for i in [Input::Text("OS é more".into()), Input::Key(Key::Left), Input::Key(Key::Backspace)] {
            assert!(f.input(&i));
        }
        assert_eq!(f.text(), "PixelO ");
        f.input(&Input::Key(Key::Home));
        f.input(&Input::Key(Key::Backspace));
        f.input(&Input::Key(Key::Delete));
        assert_eq!(f.text(), "ixelO ");
        assert!(!f.input(&Input::Key(Key::Enter)) && !f.input(&Input::Key(Key::Back)));
    }
}
