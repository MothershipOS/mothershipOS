//! One JSON object a line, both ways. A lease's descriptor comes in the same packet as its line.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// To the owner. The orders (`Front`, `Power`) are root's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum Ask {
    /// lend me this display whenever it is my turn. `have`: the lease I still hold from before the owner was started again
    Want {
        who: String,
        output: String,
        #[serde(default)]
        have: Option<u32>,
    },
    /// not any more; what I have of it goes back
    Leave { output: String },
    /// my first picture since I got it, or since it was switched on, is on the display
    Shown { output: String },
    /// (the home screen) something lies over its first page: the home key goes back there first
    Inside { on: bool },
    /// this display is `who`'s from now on (None: nobody's)
    Front { output: String, who: Option<String> },
    /// the host's order; a VM that has the display switches it itself
    Power { output: String, on: bool },
    /// the picture of the home screen, as a PNG
    Shot,
    /// answer to `Say::Shot`: the file goes along as a descriptor
    Picture { error: Option<String> },
    Status,
    /// tell me whenever the state changes
    Follow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "say", rename_all = "snake_case")]
pub enum Say {
    /// it is yours (a descriptor goes along). `on`: may it be lit now?
    Lease { output: String, id: u32, on: bool },
    /// the lease you said you have is still good
    Kept { output: String, id: u32, on: bool },
    /// it is no longer yours: the lease is dead already
    Gone { output: String },
    Power { output: String, on: bool },
    /// draw your picture once more, into a file
    Shot,
    /// the order was done, or why not
    Done { error: Option<String> },
    /// (a descriptor goes along)
    Picture { error: Option<String> },
    State(State),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub outputs: Vec<Output>,
    /// the home screen shows something over its first page
    pub inside: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub name: String,
    pub connected: bool,
    /// whose turn it is
    pub front: Option<String>,
    /// who has the lease now
    pub lent: Option<String>,
    /// its first picture came
    pub shown: bool,
    /// the display is lit
    pub on: bool,
}

impl State {
    pub fn output(&self, name: &str) -> Option<&Output> {
        self.outputs.iter().find(|o| o.name == name)
    }
}

/// One end of the socket: lines and descriptors, never waiting.
pub struct Line {
    pub stream: UnixStream,
    text: Vec<u8>,
    fds: VecDeque<OwnedFd>,
}

/// a line longer than this is no message of ours
const LONGEST: usize = 64 << 10;
/// descriptors nobody asked for are closed at once
const MOST_FDS: usize = 8;

impl Line {
    pub fn new(stream: UnixStream) -> io::Result<Line> {
        stream.set_nonblocking(true)?;
        Ok(Line { stream, text: vec![], fds: VecDeque::new() })
    }

    /// A message, whole or an error: one that doesn't read its messages is as good as gone.
    pub fn send<T: Serialize>(&self, m: &T, fd: Option<RawFd>) -> io::Result<()> {
        let mut text = serde_json::to_vec(m)?;
        text.push(b'\n');
        let mut iov = libc::iovec { iov_base: text.as_mut_ptr().cast(), iov_len: text.len() };
        let mut room = [0u64; 4]; // aligned for a cmsghdr
        // SAFETY: the pointers live until sendmsg returns; `room` holds one descriptor's message
        let n = unsafe {
            let mut m: libc::msghdr = std::mem::zeroed();
            (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
            if let Some(fd) = fd {
                let size = size_of::<RawFd>() as u32;
                m.msg_control = room.as_mut_ptr().cast();
                m.msg_controllen = libc::CMSG_SPACE(size) as _;
                let c = libc::CMSG_FIRSTHDR(&m);
                ((*c).cmsg_level, (*c).cmsg_type, (*c).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(size) as _);
                std::ptr::write_unaligned(libc::CMSG_DATA(c).cast(), fd);
            }
            libc::sendmsg(self.stream.as_raw_fd(), &m, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT)
        };
        match n {
            n if n < 0 => Err(io::Error::last_os_error()),
            n if n as usize == text.len() => Ok(()),
            _ => Err(io::Error::other("the other end doesn't read")),
        }
    }

    /// Every whole message that is there. An error when the other end is gone (what it said before that comes first).
    pub fn read<T: DeserializeOwned>(&mut self) -> io::Result<Vec<T>> {
        let mut end = None;
        while end.is_none() {
            end = match self.receive() {
                Ok(0) => Some(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(_) if self.text.len() > LONGEST => Some(io::Error::other("no end of the message")),
                Ok(_) => None,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => None,
                Err(e) => Some(e),
            };
        }
        let mut out = vec![];
        while let Some(n) = self.text.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.text.drain(..=n).collect();
            out.push(serde_json::from_slice(&line)?);
        }
        match end {
            Some(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        }
    }

    /// The descriptor that came with the message read last that has one, in their order.
    pub fn fd(&mut self) -> Option<OwnedFd> {
        self.fds.pop_front()
    }

    fn receive(&mut self) -> io::Result<usize> {
        let mut b = [0u8; 4096];
        let mut iov = libc::iovec { iov_base: b.as_mut_ptr().cast(), iov_len: b.len() };
        let mut room = [0u64; 16];
        // SAFETY: as in `send`; the kernel says how much of `room` it filled
        unsafe {
            let mut m: libc::msghdr = std::mem::zeroed();
            (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
            (m.msg_control, m.msg_controllen) = (room.as_mut_ptr().cast(), size_of_val(&room) as _);
            let n = libc::recvmsg(self.stream.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC);
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut c = libc::CMSG_FIRSTHDR(&m);
            while !c.is_null() {
                if ((*c).cmsg_level, (*c).cmsg_type) == (libc::SOL_SOCKET, libc::SCM_RIGHTS) {
                    let have = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                    for i in 0..have {
                        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<RawFd>().add(i));
                        let fd = OwnedFd::from_raw_fd(fd);
                        if self.fds.len() < MOST_FDS {
                            self.fds.push_back(fd);
                        }
                    }
                }
                c = libc::CMSG_NXTHDR(&m, c);
            }
            self.text.extend_from_slice(&b[..n as usize]);
            Ok(n as usize)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    #[test]
    fn a_descriptor_comes_with_its_message() {
        let (a, b) = UnixStream::pair().unwrap();
        let (a, mut b) = (Line::new(a).unwrap(), Line::new(b).unwrap());
        assert_eq!(b.read::<Say>().unwrap(), []);
        let dir = std::env::temp_dir().join(format!("mship-screen-{}", std::process::id()));
        let mut f = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(&dir).unwrap();
        f.write_all(b"lease").unwrap();
        f.rewind().unwrap();
        let lease = Say::Lease { output: "DSI-1".into(), id: 3, on: true };
        a.send(&Say::Gone { output: "DP-1".into() }, None).unwrap();
        a.send(&lease, Some(f.as_raw_fd())).unwrap();
        assert_eq!(b.read::<Say>().unwrap(), [Say::Gone { output: "DP-1".into() }, lease]);
        let mut got = String::new();
        std::fs::File::from(b.fd().unwrap()).read_to_string(&mut got).unwrap();
        assert!(got == "lease" && b.fd().is_none());
        std::fs::remove_file(dir).unwrap();
    }

    #[test]
    fn the_last_words_are_heard_before_the_end() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut b = Line::new(b).unwrap();
        Line::new(a).unwrap().send(&Ask::Status, None).unwrap();
        assert_eq!(b.read::<Ask>().unwrap(), [Ask::Status]);
        assert!(b.read::<Ask>().is_err());
    }

    #[test]
    fn descriptors_nobody_takes_dont_pile_up() {
        let (a, b) = UnixStream::pair().unwrap();
        let (a, mut b) = (Line::new(a).unwrap(), Line::new(b).unwrap());
        let f = std::fs::File::open("/dev/null").unwrap();
        for _ in 0..3 * MOST_FDS {
            a.send(&Ask::Status, Some(f.as_raw_fd())).unwrap();
        }
        assert_eq!(b.read::<Ask>().unwrap().len(), 3 * MOST_FDS);
        assert_eq!(b.fds.len(), MOST_FDS);
    }

    #[test]
    fn what_is_no_message_ends_the_connection() {
        let (mut a, b) = UnixStream::pair().unwrap();
        let mut b = Line::new(b).unwrap();
        a.write_all(b"{\"ask\": \"steal\"}\n").unwrap();
        assert!(b.read::<Ask>().is_err());
        assert_eq!(serde_json::from_str::<Ask>("{\"ask\":\"want\",\"who\":\"a\",\"output\":\"DP-1\"}").unwrap(), Ask::Want { who: "a".into(), output: "DP-1".into(), have: None });
    }
}
