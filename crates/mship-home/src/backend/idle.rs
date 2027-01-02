//! The screen timeout (Display's setting): how long nobody touched anything, and when the panel goes off.

use mship_core::status::PowerConf;

/// The setting is read again so long after a touch (s): it may have been the one that changed it.
const SETTLED: f64 = 2.0;
/// mothershipd didn't do it: asked again
const AGAIN: f64 = 10.0;

pub struct Idle {
    setting: fn() -> u64,
    last: f64,
    /// s, 0: never; None: not read since the last touch
    timeout: Option<u64>,
    asked: Option<f64>,
}

impl Idle {
    pub fn new(setting: fn() -> u64) -> Idle {
        Idle { setting, last: 0.0, timeout: None, asked: None }
    }

    /// A touch, a key, or the panel was lit or came back.
    pub fn touched(&mut self, now: f64) {
        (self.last, self.timeout, self.asked) = (now, None, None);
    }

    pub fn due(&self) -> Option<f64> {
        match (self.asked, self.timeout) {
            (Some(t), _) => Some(t + AGAIN),
            (None, None) => Some(self.last + SETTLED),
            (None, Some(0)) => None,
            (None, Some(s)) => Some(self.last + s as f64),
        }
    }

    /// Is it time to switch the panel off?
    pub fn over(&mut self, now: f64) -> bool {
        if self.due().is_none_or(|t| t > now) {
            return false;
        }
        // (also at the end: it may be longer now)
        self.timeout = Some((self.setting)());
        self.asked = None;
        let over = self.due().is_some_and(|t| t <= now);
        self.asked = over.then_some(now);
        over
    }
}

/// From mothershipd's file: whoever changed it, and also while mothershipd is away.
pub fn setting() -> u64 {
    let conf = std::fs::read_to_string("/etc/mothership/power.json").ok().and_then(|t| serde_json::from_str::<PowerConf>(&t).ok());
    conf.unwrap_or_default().screen_timeout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_goes_off_when_nobody_touched_it_for_so_long() {
        let mut i = Idle::new(|| 60);
        i.touched(100.0);
        assert_eq!((i.due(), i.over(102.0), i.due()), (Some(102.0), false, Some(160.0)));
        i.touched(150.0);
        assert!(!i.over(160.0) && !i.over(209.0) && i.over(210.0));
        // mothershipd didn't hear it: once more, but not at every turn
        assert!(!i.over(211.0) && i.over(220.0));
        // it did; the next touch begins anew
        i.touched(300.0);
        assert!(!i.over(302.0) && i.due() == Some(360.0));
    }

    #[test]
    fn never_is_never_and_a_longer_time_counts_at_the_end() {
        let mut i = Idle::new(|| 0);
        assert!(!i.over(5.0) && i.due().is_none());
        let mut i = Idle { setting: || 600, last: 0.0, timeout: Some(30), asked: None };
        assert_eq!((i.over(30.0), i.due()), (false, Some(600.0)));
    }
}
