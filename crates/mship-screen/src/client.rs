//! The owner's socket, for who asks and for who borrows.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::proto::{Ask, Line, Say, State};

/// One who gives orders or wants to know: each call waits for its answer.
pub struct Client {
    line: Line,
}

/// a mode set can take a while; a slow panel's most of a second
const ANSWER: Duration = Duration::from_secs(5);

impl Client {
    pub fn connect() -> io::Result<Client> {
        Ok(Client { line: Line::new(UnixStream::connect(crate::socket())?)? })
    }

    fn call(&mut self, ask: Ask) -> Result<(Say, Option<OwnedFd>), String> {
        let gone = |e: io::Error| format!("mship-screen: {e}");
        self.line.send(&ask, None).map_err(gone)?;
        let end = Instant::now() + ANSWER;
        loop {
            for m in self.line.read::<Say>().map_err(gone)? {
                match (&ask, &m) {
                    // news in between, for who follows
                    (Ask::Front { .. } | Ask::Power { .. } | Ask::Shot, Say::State(_)) => {}
                    _ => return Ok((m, self.line.fd())),
                }
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("mship-screen doesn't answer".into());
            }
            mship_core::uevent::poll(&[self.line.stream.as_raw_fd()], Some(left));
        }
    }

    fn order(&mut self, ask: Ask) -> Result<(), String> {
        match self.call(ask)?.0 {
            Say::Done { error } => error.map_or(Ok(()), Err),
            m => Err(format!("mship-screen: {m:?}")),
        }
    }

    /// It is this one's turn on the display (None: on the panel the home screen's, else nobody's).
    pub fn front(&mut self, output: &str, who: Option<&str>) -> Result<(), String> {
        self.order(Ask::Front { output: output.into(), who: who.map(Into::into) })
    }

    pub fn power(&mut self, output: &str, on: bool) -> Result<(), String> {
        self.order(Ask::Power { output: output.into(), on })
    }

    pub fn state(&mut self) -> Result<State, String> {
        match self.call(Ask::Status)?.0 {
            Say::State(s) => Ok(s),
            m => Err(format!("mship-screen: {m:?}")),
        }
    }

    /// The home screen's picture, as a PNG.
    pub fn shot(&mut self) -> Result<OwnedFd, String> {
        match self.call(Ask::Shot)? {
            (Say::Picture { error: Some(e) }, _) => Err(e),
            (Say::Picture { .. }, Some(fd)) => Ok(fd),
            (m, _) => Err(format!("mship-screen: {m:?}")),
        }
    }

    /// The state now, and from then on [`Client::next`] each time it changes.
    pub fn follow(&mut self) -> Result<State, String> {
        match self.call(Ask::Follow)?.0 {
            Say::State(s) => Ok(s),
            m => Err(format!("mship-screen: {m:?}")),
        }
    }

    /// Waits for the next change; of several only the last.
    pub fn next(&mut self) -> Result<State, String> {
        loop {
            let news = self.line.read::<Say>().map_err(|e| format!("mship-screen: {e}"))?;
            if let Some(s) = news.into_iter().rev().find_map(|m| if let Say::State(s) = m { Some(s) } else { None }) {
                return Ok(s);
            }
            mship_core::uevent::poll(&[self.line.stream.as_raw_fd()], None);
        }
    }
}

/// What a borrower has to do.
#[derive(Debug)]
pub enum Event {
    /// it is ours: draw (if `on`), then [`Borrower::shown`]
    Lease { fd: OwnedFd, on: bool },
    /// the owner was started again, and what we have is still ours
    Kept { on: bool },
    /// it is somebody else's already: nothing drawn is seen any more
    Gone,
    Power(bool),
    /// a PNG of our picture is wanted ([`Borrower::picture`])
    Shot,
}

/// One who draws on a display whenever it is its turn. It outlives the owner: what it has it keeps, and says so to the next one.
pub struct Borrower {
    who: String,
    socket: PathBuf,
    want: Option<String>,
    /// the display and the lease we have
    have: Option<(String, u32)>,
    line: Option<Line>,
    /// counts the connections
    link: u32,
    /// when to look for the owner again
    again: Instant,
    told: bool,
}

const LEAVE: Duration = Duration::from_millis(700);
const AGAIN: Duration = Duration::from_millis(500);

impl Borrower {
    pub fn new(who: &str) -> Borrower {
        Borrower { who: who.into(), socket: crate::socket(), want: None, have: None, line: None, link: 0, again: Instant::now(), told: false }
    }

    /// The display to have from now on; the one before goes back (its [`Event::Gone`] comes).
    pub fn want(&mut self, output: Option<String>) {
        if self.want == output {
            return;
        }
        if let Some(old) = std::mem::replace(&mut self.want, output) {
            self.send(&Ask::Leave { output: old }, None);
        }
        self.ask();
    }

    pub fn wanted(&self) -> Option<&str> {
        self.want.as_deref()
    }

    pub fn has(&self) -> bool {
        self.have.is_some()
    }

    /// Give back what we have and ask for it again: something is wrong with it.
    pub fn anew(&mut self) {
        let w = self.want.take();
        if let Some(o) = &w {
            self.send(&Ask::Leave { output: o.clone() }, None);
        }
        self.want = w;
        self.ask();
    }

    fn ask(&mut self) {
        if let Some(output) = self.want.clone() {
            let have = self.have.as_ref().filter(|h| h.0 == output).map(|h| h.1);
            self.send(&Ask::Want { who: self.who.clone(), output, have }, None);
        }
    }

    fn send(&mut self, a: &Ask, fd: Option<BorrowedFd>) {
        if let Some(l) = &self.line
            && let Err(e) = l.send(a, fd.map(|f| f.as_raw_fd()))
        {
            self.lost(e);
        }
    }

    fn lost(&mut self, e: io::Error) {
        if !std::mem::replace(&mut self.told, true) {
            eprintln!("mship-screen is gone ({e}): looking for it");
        }
        self.line = None;
        self.again = Instant::now() + AGAIN;
    }

    /// Our picture is on the display, the first since it is ours or is lit.
    pub fn shown(&mut self) {
        if let Some((output, _)) = self.have.clone() {
            self.send(&Ask::Shown { output }, None);
        }
    }

    pub fn inside(&mut self, on: bool) {
        self.send(&Ask::Inside { on }, None);
    }

    pub fn picture(&mut self, p: Result<OwnedFd, String>) {
        match p {
            Ok(fd) => self.send(&Ask::Picture { error: None }, Some(fd.as_fd())),
            Err(e) => self.send(&Ask::Picture { error: Some(e) }, None),
        }
    }

    /// Readable when [`Borrower::events`] has something.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.line.as_ref().map(|l| l.stream.as_fd())
    }

    /// Which connection [`Borrower::fd`] is of (None: there is none).
    pub fn link(&self) -> Option<u32> {
        self.line.as_ref().map(|_| self.link)
    }

    /// Before the process ends: what it has goes back while its picture is still there, so nothing flashes.
    pub fn leave(&mut self) {
        self.want(None);
        let end = Instant::now() + LEAVE;
        while self.has() && Instant::now() < end {
            let Some(fd) = self.fd().map(|f| f.as_raw_fd()) else { return };
            mship_core::uevent::poll(&[fd], Some(end.saturating_duration_since(Instant::now())));
            self.events();
        }
    }

    /// When to call [`Borrower::events`] though nothing is readable.
    pub fn due(&self) -> Option<Instant> {
        self.line.is_none().then_some(self.again)
    }

    pub fn events(&mut self) -> Vec<Event> {
        let mut out = vec![];
        if self.line.is_none() && Instant::now() >= self.again {
            match UnixStream::connect(&self.socket).and_then(Line::new) {
                Ok(l) => {
                    (self.line, self.link, self.told) = (Some(l), self.link + 1, false);
                    // what we left while nobody was there to hear it
                    if self.have.as_ref().is_some_and(|h| self.want.as_ref() != Some(&h.0)) {
                        self.have = None;
                        out.push(Event::Gone);
                    }
                    self.ask();
                }
                Err(e) => self.lost(e),
            }
        }
        let Some(l) = &mut self.line else { return out };
        let news = match l.read::<Say>() {
            Ok(n) => n,
            Err(e) => {
                self.lost(e);
                return out;
            }
        };
        for m in news {
            let ours = |h: &Option<(String, u32)>, o: &String| h.as_ref().is_some_and(|h| h.0 == *o);
            match m {
                Say::Lease { output, id, on } => {
                    let Some(fd) = self.line.as_mut().and_then(Line::fd) else { continue };
                    if self.want.as_ref() != Some(&output) {
                        continue; // left meanwhile: our Leave is on its way
                    }
                    if self.have.replace((output, id)).is_some() {
                        out.push(Event::Gone);
                    }
                    out.push(Event::Lease { fd, on });
                }
                Say::Kept { output, on, .. } if ours(&self.have, &output) => out.push(Event::Kept { on }),
                Say::Gone { output } if ours(&self.have, &output) => {
                    self.have = None;
                    out.push(Event::Gone);
                }
                Say::Power { output, on } if ours(&self.have, &output) => out.push(Event::Power(on)),
                Say::Shot => out.push(Event::Shot),
                _ => {}
            }
        }
        out
    }
}
