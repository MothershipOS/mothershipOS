//! Touches and the mouse as fingers: the first one down is the finger until it is up, further touches are passed on as
//! [`Input::Extra`].

use mship_liquid::geom::Vec2;

use crate::input::{Input, Touch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Touch(i32),
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    Mouse,
}

#[derive(Debug, Default)]
pub struct Finger {
    down: Option<(Who, Vec2)>,
    /// the other touches, by number, where they are
    more: Vec<(i32, Vec2)>,
}

impl Finger {
    pub fn down(&mut self, who: Who, at: Vec2) -> Vec<Input> {
        if let Who::Touch(id) = who
            && let Some(i) = self.more.iter().position(|m| m.0 == id)
        {
            // its end never came
            self.more.remove(i);
        }
        match self.down {
            Some((w, _)) if w != who => {
                let Who::Touch(id) = who else { return vec![] };
                self.more.push((id, at));
                vec![Input::Extra(id, Touch::Down, at)]
            }
            // its end never came (the touchscreen was lent to a VM in between)
            Some(_) => {
                (self.down, self.more) = (Some((who, at)), vec![]);
                vec![Input::Cancel, Input::Down(at)]
            }
            None => {
                self.down = Some((who, at));
                vec![Input::Down(at)]
            }
        }
    }

    pub fn moved(&mut self, who: Who, at: Vec2) -> Option<Input> {
        if let Some((_, last)) = self.down.as_mut().filter(|(w, _)| *w == who) {
            return (std::mem::replace(last, at) != at).then_some(Input::Move(at));
        }
        let Who::Touch(id) = who else { return None };
        let (_, last) = self.more.iter_mut().find(|(i, l)| *i == id && *l != at)?;
        *last = at;
        Some(Input::Extra(id, Touch::Move, at))
    }

    pub fn up(&mut self, who: Who) -> Option<Input> {
        if let Some((_, at)) = self.down.take_if(|(w, _)| *w == who) {
            return Some(Input::Up(at));
        }
        let Who::Touch(id) = who else { return None };
        let i = self.more.iter().position(|m| m.0 == id)?;
        Some(Input::Extra(id, Touch::Up, self.more.remove(i).1))
    }

    pub fn cancel(&mut self) -> Option<Input> {
        let any = self.down.take().is_some() | !std::mem::take(&mut self.more).is_empty();
        any.then_some(Input::Cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_liquid::geom::vec2;

    #[test]
    fn the_first_finger_is_the_finger_until_it_is_up() {
        let mut f = Finger::default();
        let (a, b) = (vec2(1.0, 2.0), vec2(3.0, 4.0));
        assert_eq!(f.down(Who::Touch(0), a), [Input::Down(a)]);
        assert_eq!(f.down(Who::Touch(1), b), [Input::Extra(1, Touch::Down, b)]);
        assert_eq!(f.down(Who::Mouse, b), []);
        assert_eq!(f.moved(Who::Mouse, a), None);
        assert_eq!(f.moved(Who::Touch(0), a), None); // it didn't move
        assert_eq!(f.moved(Who::Touch(0), b), Some(Input::Move(b)));
        assert_eq!(f.moved(Who::Touch(1), a), Some(Input::Extra(1, Touch::Move, a)));
        // up is where it was last; the second one stays what it is
        assert_eq!(f.up(Who::Touch(0)), Some(Input::Up(b)));
        assert_eq!(f.moved(Who::Touch(1), b), Some(Input::Extra(1, Touch::Move, b)));
        assert_eq!(f.down(Who::Touch(2), a), [Input::Down(a)]);
        assert_eq!(f.up(Who::Touch(1)), Some(Input::Extra(1, Touch::Up, b)));
        assert_eq!(f.down(Who::Touch(1), b), [Input::Extra(1, Touch::Down, b)]);
        assert_eq!((f.cancel(), f.cancel(), f.up(Who::Touch(1)), f.up(Who::Touch(2))), (Some(Input::Cancel), None, None, None));
    }

    #[test]
    fn a_finger_whose_end_got_lost_starts_again() {
        let mut f = Finger::default();
        f.down(Who::Touch(0), vec2(1.0, 1.0));
        assert_eq!(f.down(Who::Touch(0), vec2(2.0, 2.0)), [Input::Cancel, Input::Down(vec2(2.0, 2.0))]);
    }
}
