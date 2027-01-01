//! Touches and the mouse as one finger: the first one down counts until it is up, others are ignored.

use mship_liquid::geom::Vec2;

use crate::input::Input;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Touch(i32),
    Mouse,
}

#[derive(Debug, Default)]
pub struct Finger {
    down: Option<(Who, Vec2)>,
}

impl Finger {
    pub fn down(&mut self, who: Who, at: Vec2) -> Vec<Input> {
        match self.down {
            Some((w, _)) if w != who => vec![],
            // its end never came (the touchscreen was lent to a VM in between)
            Some(_) => {
                self.down = Some((who, at));
                vec![Input::Cancel, Input::Down(at)]
            }
            None => {
                self.down = Some((who, at));
                vec![Input::Down(at)]
            }
        }
    }

    pub fn moved(&mut self, who: Who, at: Vec2) -> Option<Input> {
        let (_, last) = self.down.as_mut().filter(|(w, l)| *w == who && *l != at)?;
        *last = at;
        Some(Input::Move(at))
    }

    pub fn up(&mut self, who: Who) -> Option<Input> {
        self.down.take_if(|(w, _)| *w == who).map(|(_, at)| Input::Up(at))
    }

    pub fn cancel(&mut self) -> Option<Input> {
        self.down.take().map(|_| Input::Cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_liquid::geom::vec2;

    #[test]
    fn only_the_first_finger_counts() {
        let mut f = Finger::default();
        let (a, b) = (vec2(1.0, 2.0), vec2(3.0, 4.0));
        assert_eq!(f.down(Who::Touch(0), a), [Input::Down(a)]);
        assert_eq!(f.down(Who::Touch(1), b), []);
        assert_eq!(f.down(Who::Mouse, b), []);
        assert_eq!(f.moved(Who::Touch(1), b), None);
        assert_eq!(f.moved(Who::Touch(0), a), None); // it didn't move
        assert_eq!(f.moved(Who::Touch(0), b), Some(Input::Move(b)));
        assert_eq!(f.up(Who::Touch(1)), None);
        // up is where it was last
        assert_eq!(f.up(Who::Touch(0)), Some(Input::Up(b)));
        assert_eq!(f.down(Who::Touch(1), a), [Input::Down(a)]);
        assert_eq!((f.cancel(), f.cancel(), f.up(Who::Touch(1))), (Some(Input::Cancel), None, None));
    }

    #[test]
    fn a_finger_whose_end_got_lost_starts_again() {
        let mut f = Finger::default();
        f.down(Who::Touch(0), vec2(1.0, 1.0));
        assert_eq!(f.down(Who::Touch(0), vec2(2.0, 2.0)), [Input::Cancel, Input::Down(vec2(2.0, 2.0))]);
    }
}
