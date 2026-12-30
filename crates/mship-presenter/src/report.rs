//! What the presenter tells about its frames, and the per-second stats (MSHIP_VM_DISPLAY_STATS=1).

use std::time::Instant;

use crate::log;

#[derive(Default)]
pub struct Stats {
    pub on: bool,
    t0: Option<Instant>,
    pub commits: u32,
    flips: u32,
    pub dropped: u32,
    /// copy mode: guest frames copied, their GPU time (total, max), frames that found every copy slot busy
    pub copies: u32,
    pub copy_us: u64,
    pub copy_max_us: u64,
    pub no_slot: u32,
    /// zero copy: frames given to the display with their drawing not finished (the display driver waits for it), and
    /// buffers drawn into while on screen (seen as glitches)
    pub unfinished: u32,
    pub overdrawn: u32,
}

/// What the log says about the frames: the stats, and each change of how they arrive once.
#[derive(Default)]
pub struct Report {
    pub stats: Stats,
    path: String,
    frame_kind: String,
    warned: bool,
}

impl Report {
    pub fn new(stats: bool) -> Self {
        Report { stats: Stats { on: stats, ..Default::default() }, ..Default::default() }
    }

    /// Logs a guest frame's kind once, when it changes (how frames arrive is visible in display.log).
    pub fn log_frame_kind(&mut self, kind: String) {
        if self.frame_kind != kind {
            log(format!("guest frames: {kind}"));
            self.frame_kind = kind;
        }
    }

    /// Log which way frames go, when it changes.
    pub fn log_path(&mut self, p: &str) {
        let kind = p.split_whitespace().nth(1).unwrap_or("").to_string();
        if self.path != kind {
            self.path = kind;
            log(p);
        }
    }

    pub fn warn_once(&mut self, msg: &str) {
        if !self.warned {
            self.warned = true;
            log(msg);
        }
    }
}

impl Stats {
    pub fn flip(&mut self) {
        self.flips += 1;
        self.tick();
    }

    fn tick(&mut self) {
        if !self.on {
            return;
        }
        let t0 = *self.t0.get_or_insert_with(Instant::now);
        if t0.elapsed().as_secs() < 1 {
            return;
        }
        if self.commits + self.flips > 0 {
            let copies = if self.copies > 0 {
                format!(", copies {} (avg {:.1} ms, max {:.1} ms), no free slot {}", self.copies, self.copy_us as f64 / self.copies as f64 / 1000.0,
                        self.copy_max_us as f64 / 1000.0, self.no_slot)
            } else {
                String::new()
            };
            log(format!("stats/s: crosvm commits {}, flips {}, dropped {}, unfinished {}, overdrawn {}{copies}", self.commits, self.flips, self.dropped, self.unfinished, self.overdrawn));
        }
        *self = Stats { on: true, t0: Some(Instant::now()), ..Default::default() };
    }
}
