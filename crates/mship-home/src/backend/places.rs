//! Where a picture is between the GPU and the panel, and when the next one is begun.
//!
//! The panel takes one picture at a time: the next goes to it when the last one's flip is through. A picture that is ready
//! within a refresh is begun at the flip: nothing on it is older than it has to be. One that isn't would only reach every
//! second refresh that way. Then the next one is begun while the last is still on its way, and waits here for the flip. A
//! movement is short (a sheet: 0.3 s), so what the last one needed holds for the next too, from its first picture on.

/// Pictures in a row that were ready within a refresh before we stop drawing ahead.
const CHEAP: u32 = 8;

/// At most three: on the panel, on its way there, finished and waiting for that one's flip.
pub struct Places<B> {
    shown: Option<B>,
    next: Option<B>,
    waiting: Option<B>,
    ahead: Ahead,
}

#[derive(Default)]
struct Ahead {
    /// (at the start too: nobody knows yet what a picture costs)
    on: bool,
    /// when the last flip was (s), and when the picture on its way was begun, if that was not ahead
    flip: Option<f64>,
    began: Option<f64>,
    /// the last one took little of our own time
    quick: bool,
    cheap: u32,
    /// how often one was too late all the same
    again: u32,
}

impl<B> Default for Places<B> {
    fn default() -> Places<B> {
        Places { shown: None, next: None, waiting: None, ahead: Ahead { on: true, ..Ahead::default() } }
    }
}

impl<B> Places<B> {
    /// A picture may be begun. `free`: the GPU has a buffer left for it while two are held.
    pub fn can(&self, free: impl Fn() -> bool) -> bool {
        self.waiting.is_none() && (self.next.is_none() || self.ahead.on && free())
    }

    /// The panel takes a commit.
    pub fn idle(&self) -> bool {
        self.next.is_none()
    }

    /// A picture was begun at `began` and is finished at `now`, but for the GPU's part; `refresh`: how long one takes (s).
    pub fn drawn(&mut self, began: f64, now: f64, refresh: f64) {
        let a = &mut self.ahead;
        if self.next.is_none() && a.flip.is_none_or(|f| began - f > refresh) {
            // nothing moved before it
            a.again = a.again.saturating_sub(1);
        }
        a.began = (!a.on).then_some(began);
        a.quick = now - began < refresh / 3.0;
        if now - began > refresh / 2.0 {
            // the GPU hardly does its part in what is left
            (a.on, a.cheap) = (true, 0);
        }
    }

    /// The one on the panel.
    pub fn shown(&self) -> Option<&B> {
        self.shown.as_ref()
    }

    /// Finished, and the last one isn't through yet.
    pub fn wait(&mut self, b: B) {
        self.waiting = Some(b);
    }

    /// The one that waits, when the panel takes it.
    pub fn due(&mut self) -> Option<B> {
        if self.next.is_none() { self.waiting.take() } else { None }
    }

    /// The panel has taken it.
    pub fn sent(&mut self, b: B) {
        self.next = Some(b);
    }

    /// What was on its way is on the panel. What was there before is the GPU's again. `ready`: the GPU is through with it.
    pub fn flipped(&mut self, now: f64, refresh: f64, ready: impl Fn(&B) -> bool) {
        self.arrived();
        let a = &mut self.ahead;
        let last = a.flip.replace(now);
        if a.on {
            // the one that waits was begun at the last flip: it would have made it without waiting
            a.cheap = if a.quick && self.waiting.as_ref().is_some_and(ready) { a.cheap + 1 } else { 0 };
            if a.cheap >= CHEAP << a.again.min(4) {
                (a.on, a.cheap) = (false, 0);
            }
        } else if let (Some(last), Some(began)) = (last, a.began.take())
            // only one that had the whole refresh says something
            && (0.0..refresh / 4.0).contains(&(began - last))
            && now - last > 1.5 * refresh
        {
            (a.on, a.cheap, a.again) = (true, 0, a.again + 1);
        }
    }

    /// The panel was dark or is lit anew: no flip comes for what was on its way, and what waited is no longer true.
    pub fn lit(&mut self) {
        self.arrived();
        self.waiting = None;
        (self.ahead.flip, self.ahead.began) = (None, None);
    }

    /// Switched off: what waits must not light it again.
    pub fn dark(&mut self) {
        self.waiting = None;
    }

    /// The surface goes, and all of its buffers.
    pub fn clear(&mut self) {
        *self = Places::default();
    }

    fn arrived(&mut self) {
        self.shown = self.next.take().or(self.shown.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: f64 = 1.0 / 60.0;

    fn yes() -> bool {
        true
    }

    /// A panel of 60 Hz and pictures of `cpu` and `gpu` seconds each, for `s` seconds: (pictures a second, how old the last
    /// ones were when they were seen, in refreshes). Like the backend's loop, in a time of its own.
    fn run(p: &mut Places<(f64, f64)>, from: f64, s: f64, cpu: impl Fn(f64) -> f64, gpu: f64) -> (f64, f64) {
        let (mut t, mut flip, mut gpu_free, mut seen) = (from, None::<(f64, f64)>, from, vec![]);
        // committed at `t` and ready at `ready`: the refresh after both
        let after = |t: f64, ready: f64| ((t.max(ready) / REFRESH).floor() + 1.0) * REFRESH;
        while t < from + s {
            if let Some((at, began)) = flip.filter(|f| f.0 <= t) {
                p.flipped(at, REFRESH, |b| b.1 <= at);
                seen.push((at, began));
                flip = None;
            }
            if let Some(b) = p.due() {
                flip = Some((after(t, b.1), b.0));
                p.sent(b);
            }
            if !p.can(yes) {
                t = flip.expect("something is on its way").0;
                continue;
            }
            let began = t;
            t += cpu(t);
            // the GPU works while we do, one picture after the other
            gpu_free = f64::max(gpu_free, t) + gpu;
            p.drawn(began, t, REFRESH);
            // its flip may have come meanwhile
            if let Some((at, began)) = flip.filter(|f| f.0 <= t) {
                p.flipped(at, REFRESH, |b| b.1 <= at);
                seen.push((at, began));
                flip = None;
            }
            if p.idle() {
                flip = Some((after(t, gpu_free), began));
                p.sent((began, gpu_free));
            } else {
                p.wait((began, gpu_free));
            }
        }
        if let Some((at, _)) = flip {
            p.flipped(at, REFRESH, |_| true);
        }
        let late = seen.iter().rev().take(10).map(|(at, began)| (at - began) / REFRESH).sum::<f64>() / 10.0;
        (seen.len() as f64 / s, late)
    }

    #[test]
    fn a_picture_that_takes_longer_than_a_refresh_still_reaches_each_one_it_can() {
        // 13 ms of CPU and 8 of GPU: every refresh, though each of them takes 21
        let (rate, _) = run(&mut Places::default(), 0.0, 4.0, |_| 0.013, 0.008);
        assert!(rate > 58.0, "{rate}");
        // 20 ms of CPU: as many as it can draw
        let (rate, _) = run(&mut Places::default(), 0.0, 4.0, |_| 0.020, 0.002);
        assert!((47.0..=50.5).contains(&rate), "{rate}");
    }

    #[test]
    fn a_cheap_picture_is_never_older_than_a_refresh() {
        let (rate, late) = run(&mut Places::default(), 0.0, 4.0, |_| 0.003, 0.004);
        assert!(rate > 58.0 && late < 1.01, "{rate} {late}");
        // one that took long, in the middle: soon as before
        let (rate, late) = run(&mut Places::default(), 0.0, 4.0, |t| if (1.0..1.04).contains(&t) { 0.025 } else { 0.003 }, 0.004);
        assert!(rate > 57.0 && late < 1.01, "{rate} {late}");
    }

    #[test]
    fn what_is_dear_for_the_gpu_alone_doesnt_stumble_all_the_time() {
        // ready in 2 + 16: too late at each try without drawing ahead
        let (rate, _) = run(&mut Places::default(), 0.0, 10.0, |_| 0.002, 0.016);
        assert!(rate > 58.0, "{rate}");
    }

    #[test]
    fn a_short_movement_has_its_pictures_from_the_start() {
        // a sheet, 18 refreshes: the first one ever, then the next
        let mut p = Places::default();
        for from in [0.0, 2.0] {
            let (rate, _) = run(&mut p, from, 0.3, |_| 0.013, 0.008);
            assert!((rate * 0.3).round() >= 16.0, "{}", rate * 0.3);
            p.lit();
        }
        // it is the GPU that takes long
        let mut p = Places::default();
        for from in [0.0, 2.0] {
            let (rate, _) = run(&mut p, from, 0.3, |_| 0.002, 0.016);
            assert!((rate * 0.3).round() >= 16.0, "{}", rate * 0.3);
            p.lit();
        }
        // cheap all along: not drawn ahead any more in the second one
        let mut p = Places::default();
        run(&mut p, 0.0, 0.3, |_| 0.003, 0.004);
        p.lit();
        let (rate, late) = run(&mut p, 2.0, 0.3, |_| 0.003, 0.004);
        assert!((rate * 0.3).round() >= 16.0 && late < 1.01, "{} {late}", rate * 0.3);
    }

    #[test]
    fn one_after_the_other_and_no_more_than_three() {
        let mut p: Places<u32> = Places::default();
        p.ahead.on = true;
        p.sent(1);
        // two are held then: is there a third buffer?
        assert!(!p.can(|| false) && p.can(yes) && !p.idle());
        p.wait(2);
        assert!(!p.can(yes), "one waits already");
        assert_eq!(p.due(), None, "the panel still has the first");
        p.flipped(0.1, REFRESH, |_| true);
        assert_eq!((p.shown, p.due()), (Some(1), Some(2)));
        p.sent(2);
        assert_eq!(p.shown, Some(1), "on the panel until the flip");
        p.flipped(0.2, REFRESH, |_| true);
        assert_eq!((p.shown, p.next, p.waiting), (Some(2), None, None));
        // a flip that belongs to nothing of ours takes nothing away
        p.flipped(0.3, REFRESH, |_| true);
        assert_eq!(p.shown, Some(2));
    }

    #[test]
    fn what_waited_never_reaches_a_panel_that_was_switched_off() {
        let mut p: Places<u32> = Places::default();
        let fill = |p: &mut Places<u32>| {
            p.ahead.on = true;
            p.sent(1);
            p.wait(2);
        };
        fill(&mut p);
        p.dark();
        p.flipped(0.1, REFRESH, |_| true);
        assert_eq!(p.due(), None);
        fill(&mut p);
        p.lit();
        assert_eq!((p.shown, p.due(), p.idle(), p.can(|| false)), (Some(1), None, true, true));
        fill(&mut p);
        p.clear();
        assert_eq!((p.shown, p.next, p.waiting), (None, None, None));
    }
}
