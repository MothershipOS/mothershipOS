//! Scenes for `examples/shot.rs`, each beside the page it shows: a page's file has `pub fn shots() -> Vec<Shot>`.

use mship_liquid::geom::Vec2;

use super::kit::Act;
use super::place::Place;
use crate::input::Key;
use crate::sim::Sim;

/// What the finger and the keyboard do.
pub enum Do {
    Tap(Act),
    /// done without a finger
    Act(Act),
    /// a slider, by the finger, to 0..1
    Slide(Act, f32),
    /// from, by, how long
    Swipe(Vec2, Vec2, f64),
    Key(Key),
    Type(&'static str),
}

/// A picture: what the simulation has, what is done when (s), and when it is taken.
pub struct Shot {
    pub name: &'static str,
    pub sim: Sim,
    pub plan: Vec<(f64, Do)>,
    pub end: f64,
}

impl Shot {
    /// `place` opens after 0.5 s in the scene "3", the picture is taken after 3 s.
    pub fn new(name: &'static str, place: Place) -> Shot {
        Shot { name, sim: Sim::new("3"), plan: vec![(0.5, Do::Act(Act::Go(place)))], end: 3.0 }
    }

    pub fn sim(self, sim: Sim) -> Shot {
        Shot { sim, ..self }
    }

    /// At `t` (after 1.5 s the page is there and at rest); the picture is taken 2 s later.
    pub fn then(mut self, t: f64, what: Do) -> Shot {
        self.plan.push((t, what));
        self.end = self.end.max(t + 2.0);
        self
    }

    pub fn end(self, end: f64) -> Shot {
        Shot { end, ..self }
    }
}
