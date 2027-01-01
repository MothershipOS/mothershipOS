//! The screens. [`App`] is all a backend talks to.

use mship_liquid::scene::{Next, Scene};
use mship_liquid::theme::Theme;

use crate::daemon::Daemon;
use crate::input::Input;

/// What the UI wants from its surroundings; the backend does it, a test looks at it.
#[derive(Debug, Clone, PartialEq)]
pub enum Wish {
    /// show or hide the on-screen keyboard
    Keyboard(bool),
    /// a page that is still in the GTK shell: its `--page` argument (`phone`, `store`, `store:<search>`, `vm:<id>`, `terminal`)
    Page(String),
}

/// The screen as the backend has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    /// device pixels
    pub px: (u32, u32),
    /// px hidden at the top (a camera cutout)
    pub top_inset_px: u32,
}

/// The local time, and the seconds until its next minute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wall {
    pub hour: u8,
    pub minute: u8,
    pub left_s: f64,
}

pub struct Frame {
    pub scene: Scene,
    pub next: Next,
}

pub struct App {
    daemon: Box<dyn Daemon>,
}

impl App {
    pub fn new(daemon: Box<dyn Daemon>, _theme: Theme) -> App {
        App { daemon }
    }

    pub fn set_theme(&mut self, _theme: Theme) {}

    pub fn daemon(&self) -> &dyn Daemon {
        &*self.daemon
    }

    pub fn input(&mut self, _i: Input, _now: f64) {}

    /// Take what the daemon has, move everything on to `now` (seconds, only forward), and say what to draw.
    pub fn frame(&mut self, _screen: Screen, _now: f64, _wall: Wall) -> Frame {
        Frame { scene: Scene::default(), next: Next::Idle }
    }

    /// since the last call
    pub fn wishes(&mut self) -> Vec<Wish> {
        vec![]
    }
}
