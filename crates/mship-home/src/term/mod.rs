//! The terminal behind the page `ui/pages/terminal.rs`: one shell, which goes on when its page is left or a VM has the screen, and
//! ends by itself ("exit") or with this program.
//!
//! - [`screen`]: the emulator, [`colors`], [`keys`]
//! - [`pty`]: the shell
//!
//! The backend waits for it in its event loop ([`Handle::poll`], [`Handle::ready`]): no thread, and nobody is woken while nothing is
//! written. Output is read also while nobody looks (the shell would stop otherwise), but then no picture is made of it.

pub mod colors;
pub mod keys;
pub mod pty;
pub mod screen;

use std::cell::RefCell;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::rc::Rc;
use std::time::Instant;

use mship_liquid::theme::{Terminal, Theme};

use crate::input::{Key, Mods, Step, Stroke};
use pty::{Pty, Size};
use screen::{Place, Screen, View};

/// Our own entry for [`TERM`] in the images: what this emulator can do, whatever else is installed.
const TERMINFO: &str = "/usr/share/mothership/terminfo";
/// Every machine reached by ssh knows this one.
const TERM: &str = "xterm-256color";

pub enum Source {
    /// the user's own shell
    Shell,
    /// a command (tests)
    Command(Box<dyn Fn() -> Command>),
    /// these bytes and no program: pictures and tests
    Canned(Vec<u8>),
}

impl Source {
    /// Something to look at, all of it invented.
    pub fn picture() -> Source {
        let prompt = "\x1b[1;32mmship@phone\x1b[0m:\x1b[1;34m~\x1b[0m$ ";
        let mut s = format!("{prompt}seq 60\n");
        (1..=60).for_each(|i| s += &format!("{i}\n"));
        s += &format!("{prompt}ls -l\n");
        for (size, day, name) in [
            ("4096", "12", "\x1b[1;34mmusic\x1b[0m"),
            (" 812", "14", "notes.txt"),
            ("4096", "21", "\x1b[1;34mpictures\x1b[0m"),
            (" 220", "28", "\x1b[1;32msync.sh\x1b[0m"),
            ("  11", "30", "\x1b[1;36mtoday\x1b[0m -> notes.txt"),
        ] {
            s += &format!("-rw-r--r-- 1 mship mship {size} Nov {day} 09:41 {name}\n");
        }
        s += &format!("{prompt}./sync.sh\n\x1b[33mwarning:\x1b[0m 2 files are newer there\n\x1b[31merror:\x1b[0m \x1b[4m192.0.2.7\x1b[0m doesn't answer\n");
        s += &format!("{prompt}colours\n");
        for row in [[30, 40], [90, 100]] {
            (0..8).for_each(|i| s += &format!("\x1b[{}mtext\x1b[0m\x1b[{}m  \x1b[0m ", row[0] + i, row[1] + i));
            s += "\n";
        }
        (0..56).for_each(|i| s += &format!("\x1b[48;2;{};{};{}m ", 20 + i, 60 + 3 * i, 90 + i));
        s += "\x1b[0m\n\x1b[7m inverse \x1b[0m \x1b[1mbold\x1b[0m \x1b[2mdim\x1b[0m \x1b[9mstruck\x1b[0m\n";
        s += "\u{250c}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{252c}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2510}\n\u{2502} disk \u{2502} 41 % \u{2502}\n";
        s += "\u{2514}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2534}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2518}\n";
        s += prompt;
        Source::Canned(s.replace('\n', "\r\n").into_bytes())
    }
}

enum Run {
    /// nothing was opened yet, or it has ended and its page is closed
    None,
    /// opened, but its size isn't known yet
    Soon,
    Canned,
    Shell(Pty),
    /// with a sentence when something went wrong
    Ended(Option<String>),
}

struct Inner {
    source: Source,
    run: Run,
    screen: Screen,
    /// something was written into the shell that runs
    typed: bool,
    clip: String,
    /// so many sizes larger than the theme's
    zoom: i32,
    /// somebody sees it: the page said so in the last frame
    looked: bool,
}

/// The one terminal; its clones are the same one.
#[derive(Clone)]
pub struct Handle(Rc<RefCell<Inner>>);

fn blank() -> Screen {
    Screen::new(Size { cols: 80, rows: 24, cell: (0, 0) }, &Theme::default().terminal)
}

impl Handle {
    pub fn new(source: Source) -> Handle {
        Handle(Rc::new(RefCell::new(Inner { source, run: Run::None, screen: blank(), typed: false, clip: String::new(), zoom: 0, looked: false })))
    }

    /// Another source, before anything is opened: the backend's real shell in place of a picture's bytes.
    pub fn set_source(&self, source: Source) {
        self.0.borrow_mut().source = source;
    }

    // ------------------------------------------------ the page
    /// The page opens: the shell that runs, or a new one.
    pub fn open(&self) {
        let i = &mut *self.0.borrow_mut();
        if matches!(i.run, Run::None | Run::Ended(_)) {
            (i.run, i.screen, i.typed) = (Run::Soon, blank(), false);
        }
    }

    /// Some: it has ended, and the page can go; with a sentence if something went wrong.
    pub fn ended(&self) -> Option<Option<String>> {
        match &self.0.borrow().run {
            Run::Ended(why) => Some(why.clone()),
            _ => None,
        }
    }

    /// The page is this large; the first time the shell starts.
    pub fn resize(&self, size: Size) {
        let i = &mut *self.0.borrow_mut();
        if let Run::Soon = i.run {
            i.screen.resize(size);
            i.start();
        } else if i.screen.size() != size {
            i.screen.resize(size);
            if let Run::Shell(p) = &i.run {
                p.resize(i.screen.size());
            }
        }
    }

    /// The page draws it, in this frame.
    pub fn view(&self, theme: &Terminal) -> View {
        let i = &mut *self.0.borrow_mut();
        i.looked = true;
        i.screen.view(theme)
    }

    /// A new frame begins: nobody sees it until its page draws it again.
    pub fn look_away(&self) {
        self.0.borrow_mut().looked = false;
    }

    /// A key. False: none of the terminal's.
    pub fn stroke(&self, s: &Stroke) -> bool {
        let i = &mut *self.0.borrow_mut();
        // Shift and a page: through what was, as everywhere
        let page = (i.screen.size().rows as f32 - 1.0).max(1.0);
        if s.mods.shift && !i.screen.rolls_program() {
            for (key, lines) in [(Key::PageUp, page), (Key::PageDown, -page)] {
                if *s == Stroke::key(key, s.mods) {
                    i.screen.scroll(lines);
                    return true;
                }
            }
        }
        let Some(b) = i.screen.stroke(s) else { return false };
        i.type_in(&b);
        true
    }

    /// The cursor of a line editor or an editor, by letters or words, with the arrow keys the program expects. Nothing where
    /// they would arrive as text (the kernel edits the line: a plain `read`, a password) or do something else
    /// ([`Screen::takes_arrows`]).
    pub fn walk(&self, step: Step) {
        let i = &mut *self.0.borrow_mut();
        if i.cooked() || !i.screen.takes_arrows() {
            return;
        }
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let (key, n, mods) = match step {
            Step::Chars(n) => (if n < 0 { Key::Left } else { Key::Right }, n.unsigned_abs(), Mods::default()),
            Step::Words(n) => (if n < 0 { Key::Left } else { Key::Right }, n.unsigned_abs(), ctrl),
            Step::Start => (Key::Home, 1, Mods::default()),
            Step::End => (Key::End, 1, Mods::default()),
        };
        if n > 0
            && let Some(b) = i.screen.stroke(&Stroke::key(key, mods))
        {
            i.type_in(&b.repeat(n.min(1000) as usize));
        }
    }

    pub fn paste(&self, text: &str) {
        let i = &mut *self.0.borrow_mut();
        let b = i.screen.paste(text);
        i.type_in(&b);
    }

    /// By a finger, in lines and parts of them. False: it can't go further.
    pub fn scroll(&self, lines: f32) -> bool {
        self.0.borrow_mut().screen.scroll(lines)
    }

    /// Whole lines, to the program if it wants them.
    pub fn roll(&self, lines: i32, at: Place) {
        let i = &mut *self.0.borrow_mut();
        let b = i.screen.roll(lines, at);
        i.write(&b);
    }

    pub fn rolls_program(&self) -> bool {
        self.0.borrow().screen.rolls_program()
    }

    pub fn position(&self) -> Option<f32> {
        self.0.borrow().screen.position()
    }

    /// A tap: for a program that wants the mouse, or on the line that is typed, where it takes the cursor.
    pub fn click(&self, at: Place) {
        let i = &mut *self.0.borrow_mut();
        let mut b = i.screen.click(at);
        if b.is_empty() && !i.cooked() {
            b = i.screen.walk_to(at);
        }
        i.write(&b);
    }

    pub fn select_word(&self, at: Place) -> bool {
        self.0.borrow_mut().screen.select_word(at)
    }

    pub fn select_to(&self, at: Place) {
        self.0.borrow_mut().screen.select_to(at);
    }

    pub fn select_none(&self) {
        self.0.borrow_mut().screen.select_none();
    }

    pub fn selected(&self) -> Option<String> {
        self.0.borrow().screen.selected()
    }

    /// What was copied last, here or by a program in it.
    pub fn clip(&self) -> String {
        self.0.borrow().clip.clone()
    }

    pub fn set_clip(&self, text: String) {
        self.0.borrow_mut().clip = text;
    }

    pub fn zoom(&self) -> i32 {
        self.0.borrow().zoom
    }

    pub fn set_zoom(&self, n: i32) {
        self.0.borrow_mut().zoom = n.clamp(-3, 8);
    }

    // ------------------------------------------------ the backend
    pub fn poll(&self) -> [libc::pollfd; 2] {
        match &self.0.borrow().run {
            Run::Shell(p) => p.poll(),
            _ => [libc::pollfd { fd: -1, events: 0, revents: 0 }; 2],
        }
    }

    /// How long until [`Handle::ready`] although nothing is readable (s).
    pub fn due(&self) -> Option<f64> {
        self.0.borrow().screen.due().map(|t| t.saturating_duration_since(Instant::now()).as_secs_f64())
    }

    /// Read and write what can be. True: somebody looks, and there is something new to see.
    pub fn ready(&self) -> bool {
        let i = &mut *self.0.borrow_mut();
        let mut new = false;
        if i.screen.due().is_some_and(|t| t <= Instant::now()) {
            i.screen.overdue();
            new = true;
        }
        if let Run::Shell(p) = &mut i.run {
            let end = p.turn(|b| {
                i.screen.feed(b);
                new = true;
            });
            let replies = i.screen.replies();
            if !replies.is_empty() {
                p.write(&replies);
            }
            if let Some(s) = end {
                // one that nobody typed into: it never was a shell
                let why = (!i.typed && !s.success()).then(|| told(s));
                i.run = Run::Ended(why);
                new = true;
            }
        }
        if let Some(c) = i.screen.copied() {
            i.clip = c;
        }
        new && i.looked
    }
}

impl Inner {
    fn start(&mut self) {
        let command = match &self.source {
            Source::Shell => shell(),
            Source::Command(c) => c(),
            Source::Canned(b) => {
                self.screen.feed(b);
                self.run = Run::Canned;
                return;
            }
        };
        let name = command.get_program().to_string_lossy().into_owned();
        self.run = match Pty::spawn(command, self.screen.size()) {
            Ok(p) => Run::Shell(p),
            Err(e) => {
                log::error!("terminal: {name}: {e}");
                Run::Ended(Some(format!("The shell {name} doesn't start: {e}")))
            }
        };
    }

    fn cooked(&self) -> bool {
        matches!(&self.run, Run::Shell(p) if p.cooked())
    }

    fn write(&mut self, b: &[u8]) {
        if let Run::Shell(p) = &mut self.run
            && !b.is_empty()
        {
            p.write(b);
        }
    }

    /// Who types wants to see it.
    fn type_in(&mut self, b: &[u8]) {
        self.screen.select_none();
        self.screen.to_end();
        self.typed = true;
        self.write(b);
    }
}

fn told(s: ExitStatus) -> String {
    match (s.code(), s.signal()) {
        (Some(c), _) => format!("The shell ended, with the error {c}"),
        (_, Some(n)) => format!("The shell was ended, by the signal {n}"),
        _ => "The shell ended".into(),
    }
}

/// The user's shell, as any terminal starts it: with this program's environment, in its folder.
fn shell() -> Command {
    let set = std::env::var_os("SHELL").filter(|s| !s.is_empty()).map(PathBuf::from);
    let mut c = Command::new(set.or_else(own_shell).unwrap_or_else(|| "/bin/sh".into()));
    environment(&mut c, Path::new(TERMINFO));
    c
}

fn environment(c: &mut Command, terminfo: &Path) {
    c.env("TERM", TERM).env("COLORTERM", "truecolor");
    // what another terminal said about itself
    for v in ["LINES", "COLUMNS", "TERMCAP", "TERMINFO", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "VTE_VERSION", "WINDOWID"] {
        c.env_remove(v);
    }
    if terminfo.is_dir() {
        // the empty one at the end: where it looks by itself
        c.env("TERMINFO_DIRS", format!("{}:", terminfo.display()));
    }
}

/// From the list of users.
fn own_shell() -> Option<PathBuf> {
    let mut buf = vec![0; 16 << 10];
    let (mut user, mut found) = (unsafe { std::mem::zeroed::<libc::passwd>() }, std::ptr::null_mut());
    // SAFETY: the strings are written into `buf`, which outlives `user`
    let shell = unsafe {
        libc::getpwuid_r(libc::getuid(), &mut user, buf.as_mut_ptr(), buf.len(), &mut found);
        if found.is_null() || user.pw_shell.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr(user.pw_shell).to_bytes().to_vec()
    };
    (!shell.is_empty()).then(|| std::ffi::OsString::from_vec(shell).into())
}

#[cfg(test)]
mod tests;
