//! Who owns the surface and the event loop. [`drm`]: the phone's panel itself. `wayland` (the feature `window`, in no image): a
//! window on a PC's desktop.
//!
//! What every backend shares is [`Stage`]: the UI, its renderer, the theme's file, and the clock.

pub mod drm;
mod egl;
mod evdev;
mod finger;
mod idle;
mod keys;
mod moves;
mod pace;
mod places;
#[cfg(feature = "window")]
pub mod wayland;

use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::PathBuf;
use std::time::Instant;

use mship_liquid::render::Renderer;
use mship_liquid::scene::Scene;
use mship_liquid::theme::{Theme, Watch};

use crate::daemon::Daemon;
use crate::input::Input;
use crate::keep::Keep;
use crate::term;
use crate::ui::{App, Screen, Wall};
use pace::{Do, Pace};

pub struct Options {
    /// the user's theme, followed while we run; the built-in one where it says nothing, or isn't there
    pub theme: Option<PathBuf>,
    /// the window's size on a PC; the phone's panel says it itself
    pub size: (u32, u32),
    /// px hidden at the top (a camera cutout)
    pub inset: u32,
    /// the panel goes off when nobody touches it (Display's setting)
    pub timeout: bool,
    /// the file of the UI's own choices; None: nothing is kept
    pub keep: Option<PathBuf>,
}

/// Counted for the log (`MSHIP_LOG=debug`): at rest nothing of it grows.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Count {
    /// turns of the event loop
    turns: u64,
    /// questions to the UI
    asked: u64,
    drawn: u64,
    /// the CPU time that questions and pictures took (µs)
    ask_us: u64,
    draw_us: u64,
}

/// The CPU time of this thread (µs); only for who reads the log.
fn cpu_us() -> u64 {
    if !log::log_enabled!(log::Level::Debug) {
        return 0;
    }
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid place for the answer
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

struct Stage {
    app: App,
    theme: Theme,
    watch: Option<Watch>,
    renderer: Option<Renderer>,
    pace: Pace,
    start: Instant,
    /// a test's own time (the time of day stands still then)
    #[cfg(test)]
    clock: Option<f64>,
    /// the time the UI knows: only forward
    told: f64,
    scene: Option<Scene>,
    screen: Screen,
    /// its shell runs on whatever is on the screen
    term: term::Handle,
    count: Count,
    /// what the last question took (µs)
    asked_us: u64,
    said: (f64, Count),
}

impl Stage {
    fn new(daemon: Box<dyn Daemon>, o: &Options) -> Stage {
        // watched first, then read: a change in between isn't lost
        let watch = o.theme.as_ref().and_then(|p| Watch::new(p).map_err(|e| log::warn!("theme {}: {e}: changes show at the next start", p.display())).ok());
        let theme = o.theme.as_ref().and_then(|p| match std::fs::read_to_string(p) {
            Ok(text) => parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                log::warn!("theme {}: {e}", p.display());
                None
            }
        });
        let mut theme = theme.unwrap_or_default();
        let mut app = App::new(daemon, theme.clone());
        app.set_keep(Keep::open(o.keep.clone()));
        // the chosen size: fingers are converted with the width that is drawn
        theme.layout.width_dp = app.width_dp();
        let term = app.terminal();
        term.set_source(term::Source::Shell);
        Stage {
            app,
            term,
            theme,
            watch,
            renderer: None,
            pace: Pace::new(),
            start: Instant::now(),
            #[cfg(test)]
            clock: None,
            told: 0.0,
            scene: None,
            screen: Screen { px: (0, 0), top_inset_px: o.inset },
            count: Count::default(),
            asked_us: 0,
            said: (0.0, Count::default()),
        }
    }

    fn now(&self) -> f64 {
        #[cfg(test)]
        if let Some(t) = self.clock {
            return t;
        }
        self.start.elapsed().as_secs_f64()
    }

    /// Everything a frame needs on the GPU, before the first one is seen. The context is current.
    fn prepare(&mut self, gl: impl FnMut(&str) -> *const std::ffi::c_void, px: (u32, u32)) -> Result<(), String> {
        let t = Instant::now();
        let mut r = Renderer::new(gl)?;
        r.warm_up(&self.theme, px)?;
        self.renderer = Some(r);
        self.app.owe();
        self.pace.spoil();
        log::debug!("renderer ready in {} ms", t.elapsed().as_millis());
        Ok(())
    }

    /// The renderer's end, its context still current.
    fn forget(&mut self) {
        self.renderer = None;
    }

    fn wall(&self) -> Wall {
        #[cfg(test)]
        if self.clock.is_some() {
            // never a new minute: its text would be asked for and drawn
            return Wall { hour: 9, minute: 41, day: Default::default(), left_s: 30.0 };
        }
        wall()
    }

    fn resize(&mut self, px: (u32, u32)) {
        if self.screen.px != px {
            self.screen.px = px;
            self.pace.spoil();
        }
    }

    /// `at`: when it happened, if the system says so.
    fn input(&mut self, i: Input, at: f64) {
        self.told = self.told.max(at.min(self.now()));
        self.app.input(i, self.told);
        self.pace.wake();
    }

    /// Ask the UI if it is time. `can`: the screen takes a picture.
    fn turn(&mut self, can: bool) -> Do {
        let now = self.now();
        if self.app.daemon().due().is_some_and(|t| t <= now) {
            self.pace.wake();
        }
        // without a size there is nothing to lay out
        if self.screen.px.0 == 0 || !self.pace.due(can, now) {
            return Do::Nothing;
        }
        self.told = self.told.max(now);
        if self.scene.is_some() && self.pace.glides(can, now) {
            self.asked_us = 0;
            return Do::Draw;
        }
        self.count.asked += 1;
        let before = cpu_us();
        let f = self.app.frame(self.screen, self.told, self.wall());
        self.asked_us = cpu_us() - before;
        self.count.ask_us += self.asked_us;
        let (seen, changed) = (f.scene.is_some(), self.scene != f.scene);
        // None while nobody sees the screen: what comes after it is new, so the first picture on the way back is the right one
        self.scene = f.scene;
        self.theme.layout.width_dp = self.app.width_dp();
        if seen { self.pace.asked(can, changed, f.next, now) } else { self.pace.unseen(f.next) }
    }

    /// The last scene into the current surface.
    fn draw(&mut self) -> Result<(), String> {
        let (Some(r), Some(s)) = (self.renderer.as_mut(), self.scene.as_ref()) else { return Ok(()) };
        let before = cpu_us();
        let flowing = r.draw(s, &self.theme, 0, self.screen.px, self.told)?;
        self.count.draw_us += cpu_us() - before;
        self.pace.drawn(flowing);
        self.app.drew();
        self.count.drawn += 1;
        Ok(())
    }

    /// The last scene as a PNG, drawn once more: what is on the screen can't be read. The context is current.
    fn picture(&mut self, gl: impl Fn(&str) -> *const std::ffi::c_void) -> Result<Vec<u8>, String> {
        let (Some(r), Some(s)) = (self.renderer.as_mut(), self.scene.as_ref()) else { return Err("nothing is drawn yet".into()) };
        r.draw(s, &self.theme, 0, self.screen.px, self.told)?;
        // the next picture goes into the same buffer
        self.pace.spoil();
        let (w, h) = (self.screen.px.0 as usize, self.screen.px.1 as usize);
        let f = gl("glReadPixels");
        if f.is_null() {
            return Err("the GPU doesn't give it back".into());
        }
        let mut up = vec![0u8; w * h * 4];
        // SAFETY: OpenGL's own signature; RGBA rows need no padding. GL_RGBA, GL_UNSIGNED_BYTE
        unsafe {
            let read: extern "C" fn(i32, i32, i32, i32, u32, u32, *mut u8) = std::mem::transmute(f);
            read(0, 0, w as i32, h as i32, 0x1908, 0x1401, up.as_mut_ptr());
        }
        let rows: Vec<u8> = up.chunks_exact(w * 4).rev().flatten().copied().collect();
        mship_liquid::offscreen::png(self.screen.px, &rows)
    }

    /// Sleep until something comes: on one of `fds` (with what to wait for), the daemon's, the theme's, the terminal's, or the
    /// time. What of `fds` is ready comes back.
    fn sleep(&mut self, can: bool, more: Option<f64>, fds: &[(BorrowedFd, i16)]) -> Result<Vec<bool>, String> {
        let now = self.now();
        let daemon = self.app.daemon();
        let left = [self.pace.sleep(can && self.screen.px.0 > 0, now), daemon.due().map(|t| t - now), more.map(|t| t - now), self.term.due()];
        let left = left.into_iter().flatten().reduce(f64::min).map(|t| t.max(0.0));
        let own = [daemon.fd(), self.watch.as_ref().map(Watch::fd)];
        let mut p: Vec<libc::pollfd> = fds.iter().map(|(fd, events)| pollfd(Some(*fd), *events)).collect();
        p.extend(own.map(|fd| pollfd(fd, libc::POLLIN)));
        p.extend(self.term.poll());
        if can {
            self.say(now, left);
        }
        poll(&mut p, left)?;
        self.count.turns += 1;
        let ready = |p: &libc::pollfd| p.revents != 0;
        let (given, own) = p.split_at(fds.len());
        if ready(&own[0]) {
            self.pace.wake();
        }
        if ready(&own[1])
            && let Some(theme) = self.watch.as_mut().and_then(Watch::changed).and_then(|t| parse(&t))
        {
            self.app.set_theme(theme.clone());
            self.theme = theme;
            self.theme.layout.width_dp = self.app.width_dp();
            self.pace.spoil();
        }
        if (own[2..].iter().any(ready) || self.term.due() == Some(0.0)) && self.term.ready() {
            self.pace.stir();
        }
        Ok(given.iter().map(ready).collect())
    }

    /// Before a longer sleep, and now and then while something moves: what was done since the last time.
    fn say(&mut self, now: f64, left: Option<f64>) {
        if log::log_enabled!(log::Level::Debug) && (left.is_none_or(|t| t > 0.1) || now - self.said.0 >= 5.0) && self.count != self.said.1 {
            let (t, c) = self.said;
            let sleep = left.map_or("until something comes".into(), |t| format!("{t:.1} s"));
            let (asked, drawn) = (self.count.asked - c.asked, self.count.drawn - c.drawn);
            let each = |us: u64, n: u64| us as f64 / 1000.0 / n.max(1) as f64;
            log::debug!(
                "{now:.2}: {} turns, {asked} questions ({:.2} ms each), {drawn} pictures ({:.2} ms each) in {:.2} s; sleeping {sleep}",
                self.count.turns - c.turns,
                each(self.count.ask_us - c.ask_us, asked),
                each(self.count.draw_us - c.draw_us, drawn),
                now - t
            );
            self.said = (now, self.count);
        }
    }
}

fn parse(text: &str) -> Option<Theme> {
    match Theme::parse(text) {
        Ok((t, messages)) => {
            messages.iter().for_each(|m| log::warn!("theme: {m}"));
            Some(t)
        }
        // half a file while an editor writes it: the look stays
        Err(e) => {
            log::warn!("theme: {e}");
            None
        }
    }
}

fn pollfd(fd: Option<BorrowedFd>, events: i16) -> libc::pollfd {
    // a negative one is skipped
    libc::pollfd { fd: fd.map_or(-1, |f| f.as_raw_fd()), events, revents: 0 }
}

fn poll(p: &mut [libc::pollfd], left: Option<f64>) -> Result<(), String> {
    let t = left.map(|t| libc::timespec { tv_sec: t as libc::time_t, tv_nsec: (t.fract() * 1e9) as _ });
    let r = unsafe { libc::ppoll(p.as_mut_ptr(), p.len() as _, t.as_ref().map_or(std::ptr::null(), |t| t), std::ptr::null()) };
    let e = std::io::Error::last_os_error();
    if r < 0 {
        p.iter_mut().for_each(|p| p.revents = 0);
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("waiting for events: {e}"));
        }
    }
    Ok(())
}

fn wall() -> Wall {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let t = d.as_secs() as libc::time_t;
    // localtime, not localtime_r: it looks whether the time zone was changed in the settings
    let tm = unsafe { libc::localtime(&t).as_ref().copied() };
    let (hour, minute, second) = tm.map_or((0, 0, 0), |t| (t.tm_hour, t.tm_min, t.tm_sec.min(59)));
    let day = tm.map_or(Default::default(), |t| crate::model::Day { weekday: t.tm_wday as u8, day: t.tm_mday as u8, month: t.tm_mon as u8 + 1 });
    Wall { hour: hour as u8, minute: minute as u8, day, left_s: 60.0 - second as f64 - d.subsec_nanos() as f64 / 1e9 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Sim;
    use crate::ui::kit::Act;
    use crate::ui::place::Place;
    use std::process::Command;
    use std::time::Duration;

    /// The event loop without a surface, every picture through at once, for `s` seconds or until `f` says so (true). `can`: the
    /// screen takes any.
    fn run(stage: &mut Stage, can: bool, s: f64, f: impl Fn(Count) -> bool) -> bool {
        let (before, end) = (stage.count, stage.now() + s);
        while stage.now() < end {
            if stage.turn(can) == Do::Draw {
                stage.pace.drawn(false);
                stage.count.drawn += 1;
            }
            stage.sleep(can, Some(end), &[]).unwrap();
            let c = stage.count;
            if f(Count { turns: c.turns - before.turns, asked: c.asked - before.asked, drawn: c.drawn - before.drawn, ..c }) {
                return true;
            }
            // a refresh
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    #[test]
    fn a_terminal_is_read_in_the_event_loop_and_costs_nothing_at_rest_or_unseen() {
        let o = Options { theme: None, size: (1080, 2160), inset: 0, timeout: false, keep: None };
        let mut stage = Stage::new(Box::new(Sim::new("3")), &o);
        stage.term.set_source(term::Source::Command(Box::new(|| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", "echo one; read x; yes flood"]);
            c
        })));
        stage.resize((1080, 2160));
        run(&mut stage, true, 0.5, |_| false);
        stage.app.act(Act::Go(Place::Terminal), stage.now());
        stage.pace.wake();
        // a busy machine takes longer for everything: the shell waits some time, and then so do we, but for the clock
        let end = Instant::now() + std::time::Duration::from_secs(30);
        let mut rests = false;
        while !rests && Instant::now() < end {
            rests = !run(&mut stage, true, 1.0, |c| c.turns > 20 || c.drawn > 5);
        }
        assert!(rests, "{:?}", stage.count);
        // it writes without end and the screen takes no picture: read, but the UI isn't asked
        stage.input(Input::Key(crate::input::Key::Enter), stage.now());
        assert!(run(&mut stage, false, 30.0, |c| c.turns > 40 && c.asked * 4 < c.turns), "{:?}", stage.count);
        assert!(run(&mut stage, true, 30.0, |c| c.drawn > 5), "{:?}", stage.count);
    }

    #[test]
    fn a_curve_glides_without_questions_and_what_comes_reaches_the_ui_in_the_next_picture() {
        let o = Options { theme: None, size: (1080, 2160), inset: 0, timeout: false, keep: None };
        let mut stage = Stage::new(Box::new(Sim::new("3")), &o);
        stage.resize((1080, 2160));
        // the clock is ours: pictures 60 times a second
        let picture = |stage: &mut Stage, t: f64| {
            stage.clock = Some(t);
            let (asked, before) = (stage.count.asked, stage.told);
            let drawn = stage.turn(true) == Do::Draw;
            if drawn {
                let curve = stage.scene.as_ref().is_some_and(|s| s.items.contains(&mship_liquid::scene::Item::Still));
                stage.pace.drawn(curve);
            }
            (drawn && stage.told > before, stage.count.asked - asked)
        };
        let mut t = 1.0;
        let mut pass = |stage: &mut Stage, s: f64| {
            let end = t + s;
            let (mut drawn, mut asked) = (0, 0);
            while t < end {
                t += 1.0 / 60.0;
                let p = picture(stage, t);
                drawn += p.0 as u64;
                asked += p.1;
            }
            (drawn, asked)
        };
        pass(&mut stage, 1.0);
        stage.app.act(Act::Go(Place::Performance), stage.now());
        stage.pace.wake();
        pass(&mut stage, 3.0);
        let (drawn, asked) = pass(&mut stage, 2.0);
        assert!(drawn >= 118, "every picture: {drawn}");
        assert!((6..=14).contains(&asked), "four times a second for the numbers: {asked}");
        // a finger, a key: the very next picture knows it
        let at = mship_liquid::geom::vec2(20.0, 20.0);
        for i in [Input::Down(at), Input::Cancel, Input::Key(crate::input::Key::Enter)] {
            stage.input(i, stage.now());
            assert!(!stage.pace.glides(true, stage.told));
            assert_eq!(pass(&mut stage, 0.001).1, 1);
        }
        // a sheet is asked for in each picture as long as it moves, and then nothing is
        stage.app.act(Act::Of("governor", "policy4".into()), stage.now());
        stage.pace.wake();
        let (drawn, asked) = pass(&mut stage, 0.2);
        assert!(drawn >= 11 && asked >= 11, "{drawn} {asked}");
        pass(&mut stage, 2.0);
        let (drawn, _) = pass(&mut stage, 1.0);
        assert!(drawn < 3, "below a sheet the curves stand still: {drawn}");
    }
}
