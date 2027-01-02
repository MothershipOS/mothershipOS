//! A line that can be typed in.

use mship_liquid::font::{caret, clean, dot_px, measure, place};
use mship_liquid::geom::{Rect, rect, vec2};
use mship_liquid::scene::Face;

use super::kit::{Act, Cx, Out};
use super::layout::{Line, height};
use crate::input::{Edit, Input, Key, Step};

/// besides a space, where a word ends: paths, names of hosts, addresses
const BETWEEN: [char; 7] = [' ', '/', '.', '-', '_', '@', ':'];

#[derive(Clone, PartialEq)]
pub struct Field {
    /// each letter with a number of its own: it keeps its drops whatever is typed around it
    text: Vec<(char, u32)>,
    next: u32,
    caret: usize,
    max: usize,
    /// a password: a dot for each letter
    pub masked: bool,
}

/// What is typed is nobody's business: it may be a password.
impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Field({} letters)", self.text.len())
    }
}

impl Field {
    pub fn new(text: &str, max: usize) -> Field {
        let text: Vec<(char, u32)> = clean(text).chars().take(max).zip(0..).collect();
        Field { caret: text.len(), next: text.len() as u32, text, max, masked: false }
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
            Input::Edit(Edit::Move(step, _)) => self.caret = self.reach(*step),
            Input::Edit(Edit::Delete(step)) => {
                let to = self.reach(*step);
                self.text.drain(self.caret.min(to)..self.caret.max(to));
                self.caret = self.caret.min(to);
            }
            Input::Edit(Edit::To(at, _)) => self.caret = (*at).min(self.text.len()),
            _ => return false,
        }
        true
    }

    /// Where the caret is after this step.
    fn reach(&self, step: Step) -> usize {
        let len = self.text.len();
        match step {
            Step::Chars(n) => (self.caret as i64 + n as i64).clamp(0, len as i64) as usize,
            // nobody learns where the words of a password end
            Step::Words(n) if self.masked && n != 0 => {
                if n < 0 {
                    0
                } else {
                    len
                }
            }
            Step::Words(n) => {
                let between = |i: usize| BETWEEN.contains(&self.text[i].0);
                let mut at = self.caret;
                for _ in 0..(n.unsigned_abs() as usize).min(len) {
                    if n < 0 {
                        while at > 0 && between(at - 1) {
                            at -= 1;
                        }
                        while at > 0 && !between(at - 1) {
                            at -= 1;
                        }
                    } else {
                        while at < len && between(at) {
                            at += 1;
                        }
                        while at < len && !between(at) {
                            at += 1;
                        }
                    }
                }
                at
            }
            Step::Start => 0,
            Step::End => len,
        }
    }

    /// In `r`, in the middle of its height; the part around the caret when it is longer. `hint` while it is empty.
    /// The caret is still: one that blinks would be a frame every half second.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&self, cx: &Cx, out: &mut Out, r: Rect, name: &str, hint: &str, focused: bool, act: Act) {
        let t = cx.theme;
        let (face, dot) = (Face::Regular, t.text.name_dot);
        let shown = |t: &[(char, u32)]| t.iter().map(|l| if self.masked { '•' } else { l.0 }).collect::<String>();
        let wide = |t: &[(char, u32)]| measure(&shown(t), face, dot, cx.m.scale).x;
        let room = r.w - 4.0;
        // the caret stays in sight: as much before it as fits, then what follows
        let mut from = 0;
        while focused && wide(&self.text[from..self.caret]) > room {
            from += 1;
        }
        let to = (from..=self.text.len()).rev().find(|e| wide(&self.text[from..*e]) <= room).unwrap_or(from);
        let shown = shown(&self.text[from..to]);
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
            out.before = (!self.masked).then(|| self.text[..self.caret].iter().map(|l| l.0).collect());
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
    fn a_password_is_neither_drawn_nor_printed() {
        let mut f = Field::new("hunter2", 20);
        f.masked = true;
        let (m, t) = (Default::default(), mship_liquid::theme::Theme::default());
        let screen = crate::ui::Screen { px: (1080, 2160), top_inset_px: 0 };
        let cx = Cx { model: &m, theme: &t, m: super::super::layout::Metrics::new(screen, &t), now: 0.0, dt: 0.0, presses: &[], touch: Default::default() };
        let mut out = Out::default();
        f.draw(&cx, &mut out, rect(0.0, 0.0, 300.0, 50.0), "pw", "", true, Act::Nothing);
        let all: String = out.items.iter().filter_map(|i| if let mship_liquid::scene::Item::Text(t) = i { Some(t.text.clone()) } else { None }).collect();
        assert_eq!(all, "•".repeat(7));
        assert!(f.text() == "hunter2" && !format!("{f:?}").contains("hunter"));
    }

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

    #[test]
    fn the_cursor_goes_by_letters_and_words_and_stops_at_the_ends() {
        let mut f = Field::new("ssh me@host.example  now", 40);
        let mut at = |e: Edit| {
            assert!(f.input(&Input::Edit(e)));
            (f.caret, f.text())
        };
        assert_eq!(at(Edit::Move(Step::Chars(-3), false)).0, 21);
        assert_eq!(at(Edit::Move(Step::Words(-1), false)).0, 12);
        assert_eq!(at(Edit::Move(Step::Words(-2), true)).0, 4);
        assert_eq!(at(Edit::Move(Step::Words(1), false)).0, 6);
        assert_eq!(at(Edit::Move(Step::Chars(i32::MIN), false)).0, 0);
        assert_eq!(at(Edit::Move(Step::Chars(i32::MAX), false)).0, 24);
        assert_eq!(at(Edit::Delete(Step::Words(-1))), (21, "ssh me@host.example  ".into()));
        assert_eq!(at(Edit::Delete(Step::Words(-1))), (12, "ssh me@host.".into()));
        assert_eq!(at(Edit::To(99, false)).0, 12);
        assert_eq!(at(Edit::To(4, false)).0, 4);
        assert_eq!(at(Edit::Delete(Step::Words(i32::MIN))), (0, "me@host.".into()));
        assert_eq!(at(Edit::Move(Step::End, false)).0, 8);
        assert_eq!(at(Edit::Move(Step::Start, false)).0, 0);
        assert!(!f.input(&Input::Edit(Edit::Paste)));
        let mut p = Field::new("one two three", 20);
        p.masked = true;
        p.input(&Input::Edit(Edit::Move(Step::Chars(-2), false)));
        p.input(&Input::Edit(Edit::Delete(Step::Words(-1))));
        assert_eq!((p.caret, p.text().as_str()), (0, "ee"));
    }
}
