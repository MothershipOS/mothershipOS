//! When the UI is asked for a frame, when one is drawn, and how long the program sleeps in between: nothing moves, nothing
//! runs.

use mship_liquid::scene::Next;

#[derive(Debug)]
pub struct Pace {
    /// something came: input, the daemon, the theme, another size
    woken: bool,
    /// something may look different, and nothing else is to be done about it (the terminal's output)
    stirred: bool,
    /// the last scene isn't on the screen yet
    owed: bool,
    /// the renderer's own motion
    flowing: bool,
    next: Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    Draw,
    /// nothing new to see, but ask again at the next refresh
    Beat,
    Nothing,
}

impl Pace {
    pub fn new() -> Pace {
        Pace { woken: true, stirred: false, owed: true, flowing: false, next: Next::Now }
    }

    pub fn wake(&mut self) {
        self.woken = true;
    }

    /// Like [`Pace::wake`], but only when the screen takes a picture: a program that writes without end costs no more than that.
    pub fn stir(&mut self) {
        self.stirred = true;
    }

    /// The picture on the screen no longer fits (another size or theme): draw even when the scene is the same.
    pub fn spoil(&mut self) {
        (self.woken, self.owed) = (true, true);
    }

    /// Ask the UI for a frame now? `can`: the screen takes a picture (the last one is through). Without it only what came
    /// is passed on, so that the daemon's socket is read while nobody sees us.
    pub fn due(&self, can: bool, now: f64) -> bool {
        self.woken || can && (self.stirred || self.owed || self.flowing || !matches!(self.next, Next::Idle) && self.left(now) == Some(0.0))
    }

    /// The renderer's own motion is all there is: the last scene is drawn once more, at a later time, and the UI isn't asked.
    pub fn glides(&self, can: bool, now: f64) -> bool {
        can && self.flowing && !self.woken && !self.stirred && !self.owed && self.left(now) != Some(0.0)
    }

    /// The UI was asked. `changed`: its scene isn't the last one's.
    pub fn asked(&mut self, can: bool, changed: bool, next: Next, now: f64) -> Do {
        (self.woken, self.stirred) = (false, false);
        self.owed |= changed;
        // a time that is over already would never let us sleep
        self.next = if matches!(next, Next::At(t) if t <= now) { Next::Now } else { next };
        match (can, self.owed || self.flowing, self.next) {
            (true, true, _) => Do::Draw,
            (true, false, Next::Now) => Do::Beat,
            _ => Do::Nothing,
        }
    }

    /// The UI was asked and nobody sees the screen: nothing is drawn, whatever was owed. The next scene is a new one.
    pub fn unseen(&mut self, next: Next) -> Do {
        (self.woken, self.stirred, self.owed, self.flowing) = (false, false, false, false);
        // without a picture there is no refresh to wait for
        self.next = if next == Next::Now { Next::Idle } else { next };
        Do::Nothing
    }

    /// `flowing`: what the renderer said.
    pub fn drawn(&mut self, flowing: bool) {
        (self.owed, self.flowing) = (false, flowing);
    }

    fn left(&self, now: f64) -> Option<f64> {
        match self.next {
            Next::Now => Some(0.0),
            Next::At(t) => Some((t - now).max(0.0)),
            Next::Idle => None,
        }
    }

    /// How long to sleep at most (s); None: until something comes.
    pub fn sleep(&self, can: bool, now: f64) -> Option<f64> {
        if self.due(can, now) {
            return Some(0.0);
        }
        // while the screen takes nothing its answer wakes us
        if can { self.left(now) } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_moves_nothing_runs() {
        let mut p = Pace::new();
        assert!(p.due(true, 0.0));
        assert_eq!(p.asked(true, true, Next::Idle, 0.0), Do::Draw);
        p.drawn(false);
        assert!(!p.due(true, 1.0) && p.sleep(true, 1.0).is_none() && p.sleep(false, 1.0).is_none());
        // something comes but changes nothing: no picture
        p.wake();
        assert_eq!((p.sleep(true, 2.0), p.asked(true, false, Next::Idle, 2.0)), (Some(0.0), Do::Nothing));
        assert_eq!(p.sleep(true, 2.0), None);
    }

    #[test]
    fn a_motion_goes_on_at_every_refresh() {
        let mut p = Pace::new();
        p.asked(true, true, Next::Now, 0.0);
        p.drawn(false);
        // the picture isn't through yet: wait for that, not for the clock
        assert_eq!((p.due(false, 0.01), p.sleep(false, 0.01)), (false, None));
        assert!(p.due(true, 0.01));
        // the scene rests for one frame in between (a wait before a motion)
        assert_eq!(p.asked(true, false, Next::Now, 0.01), Do::Beat);
        // text that still flows is drawn although the scene is the same
        p.drawn(true);
        assert_eq!(p.asked(true, false, Next::Idle, 0.02), Do::Draw);
        p.drawn(false);
        assert_eq!(p.sleep(true, 0.02), None);
    }

    #[test]
    fn what_only_flows_is_drawn_without_a_question_until_something_comes() {
        let mut p = Pace::new();
        p.asked(true, true, Next::At(5.0), 0.0);
        p.drawn(true);
        assert!(p.due(true, 0.02) && p.glides(true, 0.02));
        // the last picture isn't through yet
        assert!(!p.glides(false, 0.02) && p.sleep(false, 0.02).is_none());
        // the clock's minute, a touch or mothershipd, the terminal, another theme: all of them ask in the same turn
        assert!(!p.glides(true, 5.0));
        for come in [Pace::wake, Pace::stir, Pace::spoil] {
            come(&mut p);
            assert!(p.due(true, 1.0) && !p.glides(true, 1.0));
            assert_eq!(p.asked(true, false, Next::At(5.0), 1.0), Do::Draw);
            p.drawn(true);
            assert!(p.glides(true, 1.0));
        }
        // the UI moves something itself: a sheet
        p.asked(true, true, Next::Now, 1.0);
        p.drawn(true);
        assert!(!p.glides(true, 1.0));
        p.asked(true, true, Next::Idle, 1.1);
        p.drawn(false);
        assert!(!p.due(true, 1.2) && !p.glides(true, 1.2));
    }

    #[test]
    fn what_came_while_nobody_looked_is_drawn_later() {
        let mut p = Pace::new();
        p.asked(true, true, Next::Idle, 0.0);
        p.drawn(false);
        p.wake();
        assert!(p.due(false, 1.0));
        assert_eq!(p.asked(false, true, Next::Idle, 1.0), Do::Nothing);
        // asleep until the screen takes a picture again
        assert_eq!((p.due(false, 2.0), p.sleep(false, 2.0)), (false, None));
        assert!(p.due(true, 3.0));
        assert_eq!(p.asked(true, false, Next::Idle, 3.0), Do::Draw);
    }

    #[test]
    fn a_flood_of_output_asks_once_for_each_picture() {
        let mut p = Pace::new();
        p.asked(true, true, Next::Idle, 0.0);
        p.drawn(false);
        // the last picture isn't through: that wakes us, not the output
        (0..9).for_each(|_| p.stir());
        assert_eq!((p.due(false, 0.01), p.sleep(false, 0.01)), (false, None));
        assert_eq!((p.due(true, 0.02), p.asked(true, true, Next::Idle, 0.02)), (true, Do::Draw));
        p.drawn(false);
        assert_eq!(p.sleep(true, 0.02), None);
    }

    #[test]
    fn nobody_sees_the_screen() {
        let mut p = Pace::new();
        p.asked(true, true, Next::Now, 0.0);
        p.drawn(true);
        // another size on top: owed, but not now
        p.spoil();
        assert_eq!(p.unseen(Next::Idle), Do::Nothing);
        assert_eq!((p.due(true, 1.0), p.sleep(true, 1.0)), (false, None));
        // back again: the backend calls the first scene changed
        p.wake();
        assert_eq!(p.asked(true, true, Next::Idle, 2.0), Do::Draw);
    }

    #[test]
    fn the_clock_wakes_at_its_time() {
        let mut p = Pace::new();
        p.asked(true, true, Next::At(60.0), 0.0);
        p.drawn(false);
        assert_eq!(p.sleep(true, 20.0), Some(40.0));
        assert!(!p.due(true, 59.9) && p.due(true, 60.0));
        // a time in the past doesn't spin: one question a refresh
        assert_eq!(p.asked(true, false, Next::At(59.0), 60.0), Do::Beat);
    }
}
