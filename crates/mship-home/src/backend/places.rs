//! Where a picture is between the GPU and the panel, and when the next one is begun.
//!
//! The panel takes one picture at a time: the next goes to it when the last one's flip is through. A picture that is ready
//! within a refresh is begun at the flip: nothing on it is older than it has to be. One that isn't would only reach every
//! second refresh that way. Then the next one is begun while the last is still on its way, and waits here for the flip. A
//! movement is short (a sheet: 0.3 s), so what the last one needed holds for the next too, from its first picture on.

/// Pictures in a row that were ready within a refresh before we stop drawing ahead.
const CHEAP: u32 = 8;
/// A flip that is this late (s) doesn't come any more: the next picture goes on without it. The first one since the panel is lit
/// may have to wait for the panel itself.
const LOST: f64 = 0.25;
const LOST_FIRST: f64 = 0.5;
/// ... or this long, when the GPU isn't through with the picture.
const LOST_GPU: f64 = 2.0;

/// At most three: on the panel, on its way there, finished and waiting for that one's flip.
pub struct Places<B> {
    shown: Option<B>,
    next: Option<B>,
    waiting: Option<B>,
    /// when the one on its way went (s), and when we ask where its flip is
    sent: f64,
    ask: f64,
    /// no flip yet since the panel is lit
    fresh: bool,
    /// it was drawn while another was on its way; the same of the one that waits
    early: bool,
    behind: bool,
    /// flips in a row that never came
    row: u32,
    ahead: Ahead,
}

/// A flip that didn't come.
#[derive(Debug, PartialEq)]
pub struct Loss {
    /// since the picture went (s)
    pub long: f64,
    /// the first picture since the panel is lit
    pub first: bool,
    pub early: bool,
    /// how many in a row, with this one
    pub row: u32,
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
        Places { shown: None, next: None, waiting: None, sent: 0.0, ask: 0.0, fresh: true, early: false, behind: false, row: 0, ahead: Ahead { on: true, ..Ahead::default() } }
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
        // (one drawn ahead says nothing of the one that is still on its way)
        if self.next.is_none() {
            a.began = (!a.on).then_some(began);
        }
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
        self.behind = self.next.is_some();
        self.waiting = Some(b);
    }

    /// The one that waits, when the panel takes it.
    pub fn due(&mut self) -> Option<B> {
        if self.next.is_none() { self.waiting.take() } else { None }
    }

    /// The panel has taken it.
    pub fn sent(&mut self, b: B, now: f64) {
        self.next = Some(b);
        self.early = std::mem::take(&mut self.behind);
        (self.sent, self.ask) = (now, now + if self.fresh { LOST_FIRST } else { LOST });
    }

    /// When to ask for a flip that should have come, while the panel is lit.
    pub fn overdue(&self) -> Option<f64> {
        self.next.is_some().then_some(self.ask)
    }

    /// The flip isn't there at `now`, and nobody else would wake us: go on without it, if it is overdue. The picture is to be drawn anew. Should the flip come after
    /// all, it is taken for the next one's: the commit after that is refused once and tried again.
    pub fn lost(&mut self, now: f64, ready: impl Fn(&B) -> bool) -> Option<Loss> {
        let next = self.next.as_ref().filter(|_| now >= self.ask)?;
        let long = now - self.sent;
        if long < LOST_GPU && !ready(next) {
            self.ask = now + LOST;
            return None;
        }
        self.row += 1;
        self.arrived();
        self.waiting = None;
        (self.ahead.flip, self.ahead.began) = (None, None);
        Some(Loss { long, first: self.fresh, early: self.early, row: self.row })
    }

    /// What was on its way is on the panel. What was there before is the GPU's again. `ready`: the GPU is through with it.
    pub fn flipped(&mut self, now: f64, refresh: f64, ready: impl Fn(&B) -> bool) {
        self.arrived();
        (self.fresh, self.row) = (false, 0);
        let a = &mut self.ahead;
        let last = a.flip.replace(now);
        // only one that had the whole refresh says something
        if let (Some(last), Some(began)) = (last, a.began.take())
            && (0.0..refresh / 4.0).contains(&(began - last))
            && now - last > 1.5 * refresh
        {
            (a.on, a.cheap, a.again) = (true, 0, a.again + 1);
        } else if a.on {
            // the one that waits was begun at the last flip: it would have made it without waiting
            a.cheap = if a.quick && self.waiting.as_ref().is_some_and(ready) { a.cheap + 1 } else { 0 };
            if a.cheap >= CHEAP << a.again.min(4) {
                (a.on, a.cheap) = (false, 0);
            }
        }
    }

    /// The panel was dark or is lit anew: no flip comes for what was on its way, and what waited is no longer true.
    pub fn lit(&mut self) {
        self.arrived();
        self.waiting = None;
        self.fresh = true;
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
                p.sent(b, t);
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
                p.sent((began, gpu_free), t);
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
    fn a_dear_picture_now_and_then_among_cheap_ones_is_late_once_or_twice_and_then_no_more() {
        // the Performance page: curves that glide, and four times a second new numbers
        let mut p = Places::default();
        let cost = |t: f64| if (t / REFRESH).round() as u32 % 15 == 7 { 0.0115 } else { 0.0035 };
        let first = run(&mut p, 0.0, 2.0, cost, 0.006).0 * 2.0;
        assert!(first >= 116.0, "{first}");
        let then = run(&mut p, 2.0, 2.0, cost, 0.006).0 * 2.0;
        assert!(then >= 118.0, "{then}");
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
    fn a_flip_that_never_comes_holds_up_nothing_for_long() {
        let mut p: Places<u32> = Places::default();
        p.sent(1, 1.0);
        p.wait(2);
        // the first one since the panel is lit
        assert_eq!((p.overdue(), p.lost(1.4, |_| true)), (Some(1.5), None));
        assert_eq!(p.lost(1.5, |_| true), Some(Loss { long: 0.5, first: true, early: false, row: 1 }));
        assert!(p.idle() && p.can(yes) && p.due().is_none() && p.overdue().is_none(), "drawn anew");
        p.sent(3, 2.0);
        p.flipped(2.01, REFRESH, |_| true);
        assert_eq!((p.overdue(), p.lost(9.0, |_| true)), (None, None));
        p.sent(4, 3.0);
        // the GPU is at it
        assert_eq!((p.lost(3.25, |_| false), p.overdue()), (None, Some(3.5)));
        assert_eq!(p.lost(3.5, |_| true), Some(Loss { long: 0.5, first: false, early: false, row: 1 }));
        // but not for ever
        p.sent(5, 4.0);
        p.wait(6);
        assert!(p.lost(5.9, |_| false).is_none() && p.lost(6.2, |_| false).is_some_and(|l| l.row == 2));
        // one drawn while another was on its way
        p.sent(7, 7.0);
        p.wait(8);
        p.flipped(7.01, REFRESH, |_| true);
        let b = p.due().unwrap();
        p.sent(b, 7.01);
        assert!(p.lost(7.3, |_| true).is_some_and(|l| l.early && l.row == 1));
    }

    /// The backend's loop and a panel, in any order: switched off and on, its flips late, lost or told after the panel was off,
    /// a commit refused. As long as it is lit and something moves, pictures come.
    #[test]
    fn whatever_the_panel_does_a_movement_goes_on() {
        for seed in 1..400u64 {
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut dice = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let mut p: Places<(f64, f64)> = Places::default();
            let (mut t, mut on, mut wait) = (0.0, true, 0.0);
            // the kernel: what is under way until when, whether it tells it, and what it has told
            let mut busy: Option<(f64, bool)> = None;
            let mut told: Vec<f64> = vec![];
            let (mut last, mut swallowed, mut many) = (0.0, 0, false);
            let mut switch = 0.3;
            while t < 20.0 {
                if let Some((at, tells)) = busy.filter(|b| b.0 <= t) {
                    told.extend(tells.then_some(at));
                    busy = None;
                }
                // news
                if t >= switch {
                    on = !on;
                    switch = t + if on { 0.2 + dice(300) as f64 / 100.0 } else { dice(50) as f64 / 100.0 };
                    if on {
                        // what was told is drained, sometimes too early
                        if dice(4) > 0 {
                            told.clear();
                            busy = None;
                        }
                        p.lit();
                        last = t;
                    } else {
                        p.dark();
                    }
                }
                let mut send = |p: &mut Places<(f64, f64)>, t: f64, busy: &mut Option<(f64, bool)>, wait: &mut f64| {
                    if let Some(b) = p.due().filter(|_| on) {
                        if busy.is_some() || dice(200) == 0 {
                            *wait = t + 0.05;
                        } else {
                            let tells = dice(25) > 0;
                            swallowed += u32::from(!tells);
                            *busy = Some((((t.max(b.1) / REFRESH).floor() + 1.0) * REFRESH, tells));
                            p.sent(b, t);
                            last = t;
                        }
                    }
                };
                send(&mut p, t, &mut busy, &mut wait);
                if on && t >= wait && p.can(yes) {
                    let began = t;
                    t += if t as u64 % 2 == 0 { 0.003 } else { 0.013 };
                    p.drawn(began, t, REFRESH);
                    p.wait((began, t + 0.006));
                    send(&mut p, t, &mut busy, &mut wait);
                }
                assert!(!on || t - last < if many { 2.0 } else { 0.75 }, "seed {seed}: nothing since {last:.3}, at {t:.3}");
                // asleep: until the kernel tells something, the power key, a time of our own
                let own = p.overdue().filter(|_| on);
                let retry = (on && wait > t).then_some(wait);
                let soon = (on && wait <= t && p.can(yes)).then_some(t);
                let kernel = busy.filter(|b| b.1).map(|b| b.0);
                let wake = [own, retry, soon, kernel, Some(switch), told.first().map(|_| t)].into_iter().flatten().reduce(f64::min).unwrap();
                t = t.max(wake);
                if let Some((at, tells)) = busy.filter(|b| b.0 <= t) {
                    told.extend(tells.then_some(at));
                    busy = None;
                }
                if let Some(at) = told.drain(..).next_back() {
                    p.flipped(at, REFRESH, |b| b.1 <= t);
                    many = false;
                } else if on && let Some(l) = p.lost(t, |b| b.1 <= t) {
                    many = l.row >= 3;
                    if many {
                        wait = t + 1.0;
                    }
                }
            }
            assert!(swallowed > 3, "{swallowed}");
        }
    }

    #[test]
    fn one_after_the_other_and_no_more_than_three() {
        let mut p: Places<u32> = Places::default();
        p.ahead.on = true;
        p.sent(1, 0.0);
        // two are held then: is there a third buffer?
        assert!(!p.can(|| false) && p.can(yes) && !p.idle());
        p.wait(2);
        assert!(!p.can(yes), "one waits already");
        assert_eq!(p.due(), None, "the panel still has the first");
        p.flipped(0.1, REFRESH, |_| true);
        assert_eq!((p.shown, p.due()), (Some(1), Some(2)));
        p.sent(2, 0.1);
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
            p.sent(1, 0.0);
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
