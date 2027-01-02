//! mothershipd over its socket: one connection, one JSON object a line, never waiting. The loop that draws polls it when
//! [`Daemon::fd`] is readable or [`Daemon::due`] says so; when mothershipd is gone it is tried again every 2 s.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

use mship_core::api::{Message, Op, Request, Topic};
use serde_json::Value;

use crate::daemon::{Daemon, Incoming, Ticket};
use crate::gauge::{Gauges, Running};

/// what the home shows
const TOPICS: &[Topic] = &[Topic::Power, Topic::Vms, Topic::Handover, Topic::Host, Topic::Handles, Topic::Keys];
/// what mothershipd reads again and again while someone subscribes
const READ: &[Topic] = &[Topic::Host];
const RETRY_S: f64 = 2.0;
/// how soon what didn't fit into the socket is tried again: the fd only tells when there is something to read
const RESEND_S: f64 = 0.02;
/// a longer line is not mothershipd's
const MAX_LINE: usize = 8 << 20;

pub struct Broker {
    path: PathBuf,
    stream: Option<UnixStream>,
    /// writing failed: the next poll drops the connection, after reading what is still there
    broken: bool,
    /// [`Incoming::Connected`] is still to be passed on
    announce: bool,
    input: Vec<u8>,
    output: Vec<u8>,
    next: Ticket,
    open: BTreeSet<Ticket>,
    /// requests made while there was no connection
    refused: Vec<Ticket>,
    seen: bool,
    /// what is being measured
    gauge: Option<Running>,
    /// mothershipd counts for it
    counts: bool,
    now: f64,
    retry: f64,
}

impl Broker {
    /// `path`: [`mship_core::api::SOCKET`] (another one for tests).
    pub fn new(path: impl Into<PathBuf>) -> Broker {
        let mut b = Broker {
            path: path.into(),
            stream: None,
            broken: false,
            announce: false,
            input: vec![],
            output: vec![],
            next: 0,
            open: BTreeSet::new(),
            refused: vec![],
            seen: true,
            gauge: None,
            counts: false,
            now: 0.0,
            retry: 0.0,
        };
        b.connect();
        b
    }

    fn connect(&mut self) {
        let stream = UnixStream::connect(&self.path).and_then(|s| s.set_nonblocking(true).map(|()| s));
        match stream {
            Ok(s) => {
                self.stream = Some(s);
                self.announce = true;
                let topics = TOPICS.iter().copied().filter(|t| self.seen || !READ.contains(t)).collect();
                self.next += 1;
                self.send(self.next, Op::Subscribe { topics });
                if std::mem::take(&mut self.counts) {
                    self.count(true);
                }
            }
            Err(e) => {
                log::debug!("{}: {e}", self.path.display());
                self.retry = self.now + RETRY_S;
            }
        }
    }

    /// Have mothershipd count what only root sees, or stop it. On its own: one that doesn't know this refuses the whole line, and
    /// nobody waits for its answer.
    fn count(&mut self, on: bool) {
        if std::mem::replace(&mut self.counts, on) != on && self.stream.is_some() {
            let topics = vec![Topic::Meter];
            self.next += 1;
            self.send(self.next, if on { Op::Subscribe { topics } } else { Op::Unsubscribe { topics } });
        }
    }

    fn send(&mut self, id: Ticket, op: Op) {
        match serde_json::to_vec(&Request { id, op }) {
            Ok(line) => {
                self.output.extend(line);
                self.output.push(b'\n');
                self.flush();
            }
            Err(e) => log::error!("request {id}: {e}"),
        }
    }

    fn flush(&mut self) {
        let Some(mut s) = self.stream.as_ref() else { return };
        let mut sent = 0;
        while sent < self.output.len() && !self.broken {
            match s.write(&self.output[sent..]) {
                Ok(0) => self.broken = true,
                Ok(n) => sent += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    log::warn!("mothershipd: {e}");
                    self.broken = true;
                }
            }
        }
        self.output.drain(..sent);
    }

    /// Everything that is there now. False: the connection is over.
    fn read(&mut self, out: &mut Vec<Incoming>) -> bool {
        let mut chunk = [0u8; 16384];
        loop {
            let Some(mut s) = self.stream.as_ref() else { return false };
            match s.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => {
                    // only the new bytes can end a line: a long one is not searched again with every piece
                    let mut from = self.input.len();
                    self.input.extend_from_slice(&chunk[..n]);
                    let mut start = 0;
                    while let Some(end) = self.input[from..].iter().position(|&c| c == b'\n').map(|i| from + i) {
                        if let Some(i) = line(&self.input[start..end], &mut self.open) {
                            out.push(i);
                        }
                        (start, from) = (end + 1, end + 1);
                    }
                    self.input.drain(..start);
                    if self.input.len() > MAX_LINE {
                        log::warn!("mothershipd: a line of more than {MAX_LINE} bytes");
                        return false;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return !self.broken,
                Err(e) => {
                    log::warn!("mothershipd: {e}");
                    return false;
                }
            }
        }
    }

    fn lost(&mut self, out: &mut Vec<Incoming>) {
        self.stream = None;
        (self.broken, self.announce) = (false, false);
        self.input = vec![];
        self.output = vec![];
        self.retry = self.now + RETRY_S;
        out.extend(std::mem::take(&mut self.open).into_iter().map(|t| Incoming::Answer(t, Err("mothershipd restarted".into()))));
        out.push(Incoming::Lost);
    }
}

/// What one line says. None: nothing we asked for (or nothing at all).
fn line(line: &[u8], open: &mut BTreeSet<Ticket>) -> Option<Incoming> {
    match serde_json::from_slice::<Message>(line) {
        Ok(Message::Event(e)) => Some(Incoming::Topic(e.event, e.data)),
        Ok(Message::Reply(r)) => {
            let id = r.id.filter(|id| open.remove(id))?;
            let result = if r.ok { Ok(r.result.unwrap_or(Value::Null)) } else { Err(r.error.unwrap_or_else(|| "failed".into())) };
            Some(Incoming::Answer(id, result))
        }
        Err(e) => {
            log::warn!("mothershipd: a line that says nothing: {e}");
            None
        }
    }
}

impl Daemon for Broker {
    fn sample(&mut self, want: crate::sample::Want) -> Option<crate::sample::Reading> {
        Some(crate::sample::read(want))
    }

    fn gauge(&mut self, what: Option<(&Arc<Gauges>, bool)>, now: f64) {
        match (what, &self.gauge) {
            (Some((g, graphs)), Some(r)) if Arc::ptr_eq(g, r.of()) => r.graphs(graphs),
            (Some((g, graphs)), _) => self.gauge = Some(Running::start(g.clone(), graphs, now)),
            (None, _) => self.gauge = None,
        }
        self.count(what.is_some_and(|w| w.1));
    }

    fn request(&mut self, op: Op) -> Ticket {
        self.next += 1;
        let id = self.next;
        if self.stream.is_some() {
            self.open.insert(id);
            self.send(id, op);
        } else {
            self.refused.push(id);
        }
        id
    }

    fn poll(&mut self, now: f64) -> Vec<Incoming> {
        self.now = self.now.max(now);
        let mut out: Vec<Incoming> = self.refused.drain(..).map(|t| Incoming::Answer(t, Err("mothershipd is not running".into()))).collect();
        if self.stream.is_none() && self.now >= self.retry {
            self.connect();
        }
        if self.stream.is_some() {
            if std::mem::take(&mut self.announce) {
                out.push(Incoming::Connected);
            }
            self.flush();
            if !self.read(&mut out) {
                self.lost(&mut out);
            }
        }
        out
    }

    fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.stream.as_ref().map(|s| s.as_fd())
    }

    fn due(&self) -> Option<f64> {
        if !self.refused.is_empty() || self.announce || self.broken {
            Some(self.now)
        } else if self.stream.is_none() {
            Some(self.retry)
        } else {
            (!self.output.is_empty()).then_some(self.now + RESEND_S)
        }
    }

    fn seen(&mut self, seen: bool) {
        if std::mem::replace(&mut self.seen, seen) == seen || self.stream.is_none() {
            return;
        }
        let topics = READ.to_vec();
        self.next += 1;
        self.send(self.next, if seen { Op::Subscribe { topics } } else { Op::Unsubscribe { topics } });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    /// A socket that only this test has, and whatever is on the other end of it.
    struct Server {
        listener: UnixListener,
        path: PathBuf,
    }

    struct Client {
        lines: BufReader<UnixStream>,
    }

    impl Server {
        fn new(name: &str) -> Server {
            let path = std::env::temp_dir().join(format!("mship-home-{}-{name}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).unwrap();
            Server { listener, path }
        }

        fn accept(&self) -> Client {
            Client { lines: BufReader::new(self.listener.accept().unwrap().0) }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    impl Client {
        fn request(&mut self) -> Request {
            let mut l = String::new();
            self.lines.read_line(&mut l).unwrap();
            serde_json::from_str(&l).unwrap()
        }

        fn write(&mut self, s: &str) {
            self.lines.get_mut().write_all(s.as_bytes()).unwrap();
        }
    }

    #[test]
    fn it_subscribes_and_reads_split_and_useless_lines() {
        let server = Server::new("lines");
        let mut b = Broker::new(&server.path);
        let mut c = server.accept();
        assert_eq!(c.request().op, Op::Subscribe { topics: TOPICS.to_vec() });
        assert_eq!(b.due(), Some(0.0));
        assert_eq!(b.poll(0.0), [Incoming::Connected]);
        assert!(b.due().is_none() && b.fd().is_some());

        c.write("{\"event\": \"vms\", \"da");
        assert!(b.poll(0.1).is_empty());
        c.write("ta\": {\"vms\": []}}\nnonsense\n\n{\"id\": 999, \"ok\": true}\n{\"event\": \"keys\", \"data\": 1}\n");
        assert_eq!(b.poll(0.2), [Incoming::Topic(Topic::Vms, json!({"vms": []})), Incoming::Topic(Topic::Keys, json!(1))]);
    }

    #[test]
    fn answers_find_their_request_and_the_host_is_dropped_while_unseen() {
        let server = Server::new("answers");
        let mut b = Broker::new(&server.path);
        let mut c = server.accept();
        c.request();
        b.poll(0.0);
        let one = b.request(Op::VmStart { vm: "a".into() });
        let two = b.request(Op::VmList);
        assert_eq!(c.request(), Request { id: one, op: Op::VmStart { vm: "a".into() } });
        assert_eq!(c.request().id, two);
        c.write(&format!("{{\"id\": {two}, \"ok\": true, \"result\": 5}}\n{{\"id\": {one}, \"ok\": false, \"error\": \"a is already running\"}}\n"));
        assert_eq!(b.poll(0.0), [Incoming::Answer(two, Ok(json!(5))), Incoming::Answer(one, Err("a is already running".into()))]);

        b.seen(false);
        b.seen(false);
        assert_eq!(c.request().op, Op::Unsubscribe { topics: vec![Topic::Host] });
        b.seen(true);
        assert_eq!(c.request().op, Op::Subscribe { topics: vec![Topic::Host] });
    }

    #[test]
    fn a_restart_of_mothershipd() {
        let server = Server::new("restart");
        let mut b = Broker::new(&server.path);
        let mut c = server.accept();
        c.request();
        b.poll(0.0);
        b.seen(false);
        let open = b.request(Op::StoreList);
        drop(c);
        // another test's child may hold a copy of the socket for a moment
        let mut lost = vec![];
        for _ in 0..200 {
            lost = b.poll(10.0);
            if !lost.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(lost, [Incoming::Answer(open, Err("mothershipd restarted".into())), Incoming::Lost]);
        assert!(b.fd().is_none());
        assert_eq!(b.due(), Some(12.0));

        let path = server.path.clone();
        drop(server);
        let late = b.request(Op::VmList);
        assert_eq!(b.poll(11.0), [Incoming::Answer(late, Err("mothershipd is not running".into()))]);
        assert!(b.poll(12.0).is_empty());
        assert_eq!(b.due(), Some(14.0));

        let server = Server::new("restart");
        assert_eq!(server.path, path);
        assert!(b.poll(13.0).is_empty(), "not before its time");
        assert_eq!(b.poll(14.0), [Incoming::Connected]);
        let Op::Subscribe { topics } = server.accept().request().op else { panic!() };
        assert!(!topics.contains(&Topic::Host), "still unseen");
    }

    #[test]
    fn mothershipd_counts_while_a_curve_is_seen_and_is_asked_anew_after_its_restart() {
        let meter = || vec![Topic::Meter];
        let server = Server::new("meter");
        let mut b = Broker::new(&server.path);
        let mut c = server.accept();
        c.request();
        b.poll(0.0);
        let g = Arc::new(Gauges::new(0.0, 30.0, 10.0, None));
        b.gauge(Some((&g, false)), 0.0);
        b.gauge(Some((&g, true)), 0.0);
        b.gauge(Some((&g, true)), 0.1);
        assert_eq!(c.request().op, Op::Subscribe { topics: meter() });
        // the curves are scrolled away, and back
        b.gauge(Some((&g, false)), 0.2);
        assert_eq!(c.request().op, Op::Unsubscribe { topics: meter() });
        b.gauge(Some((&g, true)), 0.3);
        assert_eq!(c.request().op, Op::Subscribe { topics: meter() });
        // one that doesn't know it: nothing of it reaches the UI
        c.write("{\"id\": 0, \"ok\": false, \"error\": \"unknown variant `meter`\"}\n");
        assert!(b.poll(0.4).is_empty());

        drop(c);
        while b.fd().is_some() {
            b.poll(1.0);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        b.poll(b.due().unwrap());
        let mut c = server.accept();
        assert!(matches!(c.request().op, Op::Subscribe { topics } if topics.contains(&Topic::Vms)));
        assert_eq!(c.request().op, Op::Subscribe { topics: meter() });
        // the page is closed
        b.gauge(None, 9.0);
        assert_eq!(c.request().op, Op::Unsubscribe { topics: meter() });
        assert!(b.gauge.is_none());
    }

    #[test]
    fn long_lines_and_a_full_socket() {
        let server = Server::new("long");
        let mut b = Broker::new(&server.path);
        let mut c = server.accept();
        c.request();
        b.poll(0.0);

        // more than the socket takes at once: kept, and sent as the other end reads
        let password = "x".repeat(4 << 20);
        b.request(Op::WifiConnect { ssid: "Home".into(), password: password.clone() });
        assert_eq!(b.due(), Some(RESEND_S));
        c.lines.get_ref().set_nonblocking(true).unwrap();
        let mut got = vec![];
        let mut chunk = vec![0; 1 << 16];
        while got.last() != Some(&b'\n') {
            match c.lines.read(&mut chunk) {
                Ok(n) => got.extend_from_slice(&chunk[..n]),
                Err(_) => drop(b.poll(1.0)),
            }
        }
        assert_eq!(serde_json::from_slice::<Request>(&got).unwrap().op, Op::WifiConnect { ssid: "Home".into(), password });
        assert_eq!(b.due(), None);

        // and a line of some MB the other way
        c.lines.get_ref().set_nonblocking(false).unwrap();
        let line = format!("{{\"event\": \"handles\", \"data\": \"{}\"}}\n", "y".repeat(3 << 20));
        let mut rest = line.as_bytes();
        let mut heard = vec![];
        c.lines.get_ref().set_nonblocking(true).unwrap();
        while heard.is_empty() {
            if let Ok(n) = c.lines.get_mut().write(rest) {
                rest = &rest[n..];
            }
            heard = b.poll(2.0);
        }
        assert!(matches!(&heard[..], [Incoming::Topic(Topic::Handles, Value::String(s))] if s.len() == 3 << 20));
    }
}
