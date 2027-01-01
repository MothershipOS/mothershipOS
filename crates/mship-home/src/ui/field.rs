//! A line that can be typed in.

use mship_liquid::font::{clean, measure};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::Face;

use super::kit::{Act, Cx, Out};
use super::layout::{Line, height};
use crate::input::{Input, Key};

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    text: Vec<char>,
    caret: usize,
    max: usize,
}

impl Field {
    pub fn new(text: &str, max: usize) -> Field {
        let text: Vec<char> = clean(text).chars().take(max).collect();
        Field { caret: text.len(), text, max }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    /// Typed text and the keys that change it or move in it; false: not for a field.
    pub fn input(&mut self, i: &Input) -> bool {
        match i {
            Input::Text(s) => {
                for c in clean(s).chars().filter(|c| !c.is_control()) {
                    if self.text.len() < self.max {
                        self.text.insert(self.caret, c);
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
        let cell = measure("x", face, dot, cx.m.scale).x;
        let fits = ((r.w - 4.0) / cell).floor().max(1.0) as usize;
        let from = if focused { self.caret.saturating_sub(fits.saturating_sub(1)) } else { 0 };
        let shown: String = self.text.iter().skip(from).take(fits).collect();
        let y = r.center().y - height(&cx.m, face, dot) / 2.0;
        if self.text.is_empty() {
            let l = super::layout::lines(&cx.m, hint, vec2(r.x + 2.0, r.center().y - height(&cx.m, face, t.text.body_dot) / 2.0), face, t.text.body_dot, r.w, 1);
            out.lines("field-hint", name, &l, mship_liquid::scene::Ink { color: t.text.dim, glow: 0.0, wet: 0.5 });
        }
        out.line("field", name, &Line::new(&cx.m, &shown, vec2(r.x, y), face, dot), cx.ink(t.text.bright));
        if focused {
            let x = r.x + (self.caret - from) as f32 * cell;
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
