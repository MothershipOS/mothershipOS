//! A shell at its own terminal device. Nothing here waits: what can't be read or written now is for later, and the kernel
//! tells ([`Pty::poll`]) when. One that is dropped takes its shell along.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

/// Read this long at once; the screen gets its turn in between.
const TURN: Duration = Duration::from_millis(4);
/// What the shell hasn't read yet; more is thrown away (a paste into something that doesn't read).
const MOST: usize = 4 << 20;
/// A shell that is told to go has this long.
const GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    /// a cell in px
    pub cell: (u16, u16),
}

impl Size {
    fn kernel(self) -> libc::winsize {
        let px = |n: u16, c: u16| n.saturating_mul(c);
        libc::winsize { ws_row: self.rows, ws_col: self.cols, ws_xpixel: px(self.cols, self.cell.0), ws_ypixel: px(self.rows, self.cell.1) }
    }
}

pub struct Pty {
    /// None: closed on purpose, before its shell is waited for
    master: Option<OwnedFd>,
    child: Option<Child>,
    /// readable when the shell ends
    end: Option<OwnedFd>,
    out: Vec<u8>,
    /// nobody has the other side open any more
    eof: bool,
    since: Instant,
}

fn check(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn owned(r: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: a new descriptor that nobody else has
    check(r).map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Pty {
    /// Run `c` at a terminal of this size: a session of its own, the terminal its only files.
    pub fn spawn(mut c: Command, size: Size) -> io::Result<Pty> {
        // never inherited: other programs are started from other threads at any time
        // SAFETY: plain calls on descriptors of our own, pointers to values that outlive them
        let master = unsafe { owned(libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC))? };
        let m = master.as_raw_fd();
        let slave = unsafe {
            check(libc::grantpt(m))?;
            check(libc::unlockpt(m))?;
            check(libc::fcntl(m, libc::F_SETFL, libc::O_NONBLOCK))?;
            owned(libc::ioctl(m, libc::TIOCGPTPEER, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC))?
        };
        unsafe {
            check(libc::ioctl(m, libc::TIOCSWINSZ, &size.kernel()))?;
            let mut t: libc::termios = std::mem::zeroed();
            check(libc::tcgetattr(slave.as_raw_fd(), &mut t))?;
            // Backspace takes a whole letter, not a byte of it
            t.c_iflag |= libc::IUTF8;
            check(libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &t))?;
        }
        c.stdin(slave.try_clone()?).stdout(slave.try_clone()?).stderr(slave);
        // SAFETY: only system calls between fork and exec
        unsafe {
            c.pre_exec(|| {
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::TIOCSCTTY, 0))?;
                Ok(())
            });
        }
        let child = c.spawn()?;
        // `c` has the other side open: as long as it lives there is no end of file
        drop(c);
        let end = owned(unsafe { libc::syscall(libc::SYS_pidfd_open, child.id(), 0) } as libc::c_int);
        if let Err(e) = &end {
            log::warn!("terminal: the shell's end is noticed late: pidfd_open: {e}");
        }
        Ok(Pty { master: Some(master), child: Some(child), end: end.ok(), out: vec![], eof: false, since: Instant::now() })
    }

    /// What to wait for.
    pub fn poll(&self) -> [libc::pollfd; 2] {
        let none = libc::pollfd { fd: -1, events: 0, revents: 0 };
        let events = libc::POLLIN | if self.out.is_empty() { 0 } else { libc::POLLOUT };
        // at its end the kernel would call again and again
        let master = self.master.as_ref().filter(|_| !self.eof).map(|m| libc::pollfd { fd: m.as_raw_fd(), events, revents: 0 });
        let end = self.end.as_ref().map(|e| libc::pollfd { fd: e.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        [master.unwrap_or(none), end.unwrap_or(none)]
    }

    /// The kernel edits the line that is typed (canonical mode): it knows no arrows and would take them as text.
    pub fn cooked(&self) -> bool {
        let Some(m) = &self.master else { return false };
        // SAFETY: filled by the kernel before it is looked at; on a pseudo terminal's master it tells of the other side
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        unsafe { libc::tcgetattr(m.as_raw_fd(), &mut t) == 0 && t.c_lflag & libc::ICANON != 0 }
    }

    /// Read what there is, but not for long, and write what waits. Some: the shell has ended, and all it said was read.
    pub fn turn(&mut self, mut got: impl FnMut(&[u8])) -> Option<ExitStatus> {
        // asked first: what it wrote before its end is there by now
        let ended = match self.child.as_mut()?.try_wait() {
            Ok(s) => s,
            Err(e) => {
                log::warn!("terminal: {e}");
                None
            }
        };
        let (start, mut buf, mut empty) = (Instant::now(), [0u8; 16 << 10], self.eof);
        while let Some(m) = self.master.as_ref().filter(|_| !empty && start.elapsed() < TURN) {
            // SAFETY: at most the buffer's length is written into it
            let n = unsafe { libc::read(m.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            match n {
                1.. => got(&buf[..n as usize]),
                0 => (empty, self.eof) = (true, true),
                _ => match io::Error::last_os_error() {
                    e if e.kind() == io::ErrorKind::Interrupted => {}
                    e => {
                        empty = true;
                        // EIO: the other side is closed
                        self.eof = e.kind() != io::ErrorKind::WouldBlock;
                    }
                },
            }
        }
        self.flush();
        // programs it left behind may go on writing: they don't keep it open
        ended.filter(|_| empty || self.since.elapsed() > GRACE)
    }

    pub fn write(&mut self, bytes: &[u8]) {
        if self.out.len() + bytes.len() > MOST {
            log::warn!("terminal: the program in it doesn't read, {} bytes are dropped", bytes.len());
            return;
        }
        self.out.extend_from_slice(bytes);
        self.flush();
    }

    fn flush(&mut self) {
        let Some(m) = &self.master else { return };
        let mut done = 0;
        while done < self.out.len() {
            // SAFETY: reads what is left of the buffer
            let n = unsafe { libc::write(m.as_raw_fd(), self.out[done..].as_ptr().cast(), self.out.len() - done) };
            if n <= 0 {
                match io::Error::last_os_error().kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => {}
                    // nobody will ever read it
                    _ => done = self.out.len(),
                }
                break;
            }
            done += n as usize;
        }
        self.out.drain(..done);
    }

    /// The programs in it are told (SIGWINCH).
    pub fn resize(&self, size: Size) {
        if let Some(m) = &self.master
            && let Err(e) = check(unsafe { libc::ioctl(m.as_raw_fd(), libc::TIOCSWINSZ, &size.kernel()) })
        {
            log::warn!("terminal: its size: {e}");
        }
    }

    #[cfg(test)]
    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // the kernel hangs up on everything in the foreground
        self.master = None;
        let Some(mut child) = self.child.take() else { return };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        unsafe { libc::kill(child.id() as i32, libc::SIGHUP) };
        // one that doesn't go by itself is made to, and every one is collected; nobody waits for that
        std::thread::spawn(move || {
            let start = Instant::now();
            while matches!(child.try_wait(), Ok(None)) && start.elapsed() < GRACE {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        });
    }
}
