//! The modem slot's transport: the VMs' radio stacks over vsock (cuttlefish-arm64: the modem simulator port, 9600)
//! and the modem's WWAN AT port. What a command means is `radio`'s business (for the VM holding the handle, and for
//! the others, which see an empty slot): this moves whole command units in and whole lines out.

use crate::hangup::Listed;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::time::{Duration, Instant};

use mship_devices::{log, poll};

use crate::store::{self, Store};

pub const PORT: u32 = 9600;
/// bytes queued towards a guest that doesn't read; beyond that output is dropped
const OUT_MAX: usize = 1 << 20;

/// how long a port has to answer `AT`, where there are several
const AT_ANSWER: Duration = Duration::from_millis(1500);

const ASK_AGAIN: Duration = Duration::from_secs(30);

/// The modem's AT ports: the WWAN subsystem names them wwan<N>at<M>. Several where a modem inside the SoC has a channel for
/// each of its users (GLINK DATA1, DATA4).
fn ports(names: impl Iterator<Item = String>) -> Vec<String> {
    let number = |n: &str| n.strip_prefix("wwan")?.split_once("at").and_then(|(w, p)| Some((w.parse::<u32>().ok()?, p.parse::<u32>().ok()?)));
    let mut v: Vec<_> = names.filter_map(|n| number(&n).map(|k| (k, n))).collect();
    v.sort();
    v.into_iter().map(|(_, n)| format!("/dev/{n}")).collect()
}

fn there_are() -> Vec<String> {
    ports(std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()))
}

pub fn there() -> bool {
    !there_are().is_empty()
}

fn open(path: &str) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(path)
}

/// A write to a port that isn't in use yet. A GLINK channel takes it only into a buffer the modem gave (EBUSY: none), and asks
/// for one only in a blocking write, which gives up after 10 s. Once the port is in use, that is the `Writer`'s.
fn write(mut f: &std::fs::File, b: &[u8]) -> std::io::Result<()> {
    match f.write_all(b) {
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => blocking(f, || f.write_all(b)),
        r => r,
    }
}

/// The port blocks during this, and never after it: a read would wait for the modem's next word, and all of the service with it.
fn blocking<R>(f: &std::fs::File, mut act: impl FnMut() -> R) -> R {
    unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFL, 0) };
    let r = act();
    unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    r
}

/// Blocking writes to the port in use, in their order, through an opening of their own: one can take 10 s, and nothing else
/// waits for it. Meanwhile the kernel holds the port's lock, so the others stay away from it but for reading: `poll`, opening
/// and closing would wait too.
struct Writer(std::sync::Arc<(std::sync::Mutex<Writes>, std::sync::Condvar)>);

#[derive(Default)]
struct Writes {
    todo: VecDeque<Vec<u8>>,
    /// one is being written
    now: bool,
    /// nothing comes after `todo`
    last: bool,
    /// the other opening of the port, to be closed with this one
    port: Option<std::fs::File>,
    /// all openings are closed
    done: bool,
    /// the error that ended it
    failed: Option<String>,
}

impl Writer {
    fn open(path: &str) -> std::io::Result<Self> {
        std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(path).map(Self::on)
    }

    fn on(mut f: std::fs::File) -> Self {
        let w = Self(Default::default());
        let of = Self(w.0.clone());
        std::thread::spawn(move || {
            let mut failed = None;
            loop {
                let b = {
                    let mut w = of.0.1.wait_while(of.lock(), |w| w.todo.is_empty() && !w.last).unwrap();
                    w.now = !w.todo.is_empty();
                    w.todo.pop_front()
                };
                let Some(b) = b else { break };
                let r = f.write_all(&b);
                of.lock().now = false;
                if let Err(e) = r {
                    failed = Some(e.to_string());
                    break;
                }
            }
            // closed before anybody takes the port for free: the kernel starts it anew only then
            drop(f);
            let port = of.lock().port.take();
            drop(port);
            let mut w = of.lock();
            (w.done, w.failed) = (true, failed);
            of.0.1.notify_all();
        });
        w
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Writes> {
        self.0.0.lock().unwrap()
    }

    fn busy(&self) -> bool {
        let w = self.lock();
        !w.done && (w.now || !w.todo.is_empty())
    }

    fn failed(&self) -> Option<String> {
        self.lock().failed.clone()
    }

    fn write(&self, b: &[u8]) {
        self.lock().todo.push_back(b.to_vec()); // after an error nobody takes it: `failed` says why
        self.0.1.notify_all();
    }

    /// What hasn't begun isn't written any more.
    fn clear(&self) {
        self.lock().todo.clear();
    }

    /// It ends, and closes the port too, once all is written. True: that is done.
    fn end(&self, port: Option<std::fs::File>) -> bool {
        let busy = self.busy();
        let mut w = self.lock();
        w.last = true;
        if w.done {
            return true; // `port` closes here
        }
        w.port = port;
        self.0.1.notify_all();
        if !busy {
            w = self.0.1.wait_while(w, |w| !w.done).unwrap();
        }
        w.done
    }
}

/// A final result in what a port said to `AT`.
fn ok(b: &[u8]) -> bool {
    String::from_utf8_lossy(b).lines().any(|l| l.trim() == "OK")
}

/// Does this port answer `AT`?
fn answers(mut f: &std::fs::File) -> bool {
    if write(f, b"AT\r").is_err() {
        return false;
    }
    let (end, mut said) = (Instant::now() + AT_ANSWER, vec![]);
    while let Some(left) = end.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) {
        if poll(&[f.as_raw_fd()], Some(left)).is_empty() {
            continue;
        }
        let mut b = [0u8; 512];
        match f.read(&mut b) {
            Ok(n) if n > 0 => said.extend_from_slice(&b[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            _ => return false,
        }
        if ok(&said) {
            return true;
        }
    }
    false
}

/// Whole command units from a guest's stream: a command line up to CR, or an SMS PDU up to Ctrl-Z / ESC (after
/// `+CMGS=` / `+CMGW=`). The rest stays in `buf`.
/// MSHIP_MODEM_TRACE set: every guest command and every line to a guest is logged.
fn trace() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("MSHIP_MODEM_TRACE").is_some())
}

pub fn split(buf: &mut Vec<u8>, pdu: &mut bool) -> Vec<Vec<u8>> {
    let mut out = vec![];
    loop {
        let end = if *pdu { buf.iter().position(|c| *c == 0x1a || *c == 0x1b) } else { buf.iter().position(|c| *c == b'\r') };
        let Some(end) = end else { break };
        let unit: Vec<u8> = buf.drain(..=end).collect();
        if *pdu {
            *pdu = false;
        } else {
            let t = String::from_utf8_lossy(&unit).trim().to_ascii_uppercase();
            *pdu = t.starts_with("AT+CMGS=") || t.starts_with("AT+CMGW=");
        }
        // Android 17's HAL ends an SMS PDU's Ctrl-Z with a CR too
        if unit != b"\r" {
            out.push(unit);
        }
    }
    out
}

pub struct Guest {
    stream: vsock::VsockStream,
    inbuf: Vec<u8>,
    out: Vec<u8>,
    pdu: bool,
    /// Android 17's radio HAL, set up on this connection (radio::hal_setup)
    hal: bool,
    /// its name in systemd's store
    kept: Option<String>,
    /// an SMS was open when the service restarted: its PDU may still come, and is dropped
    cut: bool,
}

impl Guest {
    fn new(stream: vsock::VsockStream) -> Self {
        Self { stream, inbuf: vec![], out: vec![], pdu: false, hal: false, kept: None, cut: false }
    }

    /// Lines, however they end (radio::wire).
    fn queue(&mut self, text: &str) {
        let b = &crate::radio::wire(text);
        if self.out.len() + b.len() <= OUT_MAX {
            self.out.extend_from_slice(b);
        }
        self.flush();
    }

    /// false: the guest is gone
    fn flush(&mut self) -> bool {
        while !self.out.is_empty() {
            match self.stream.write(&self.out) {
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => return false,
            }
        }
        true
    }
}

/// How long the modem may take for a command; for what the network answers (SMS, dialling, USSD, network selection) longer.
const ANSWER: Duration = Duration::from_secs(30);
const NETWORK_ANSWER: Duration = Duration::from_secs(150);

/// The holder's question for its calls gets its answer from the modem within this, or from QMI if there are none
/// (`At::list_waits`). Android 17's radio HAL waits 3 s.
pub const LIST_WAITS: Duration = Duration::from_millis(1500);

/// What a line of the modem's becomes for the guest.
#[derive(Debug, PartialEq, Eq)]
enum Pass {
    Keep,
    Drop,
    /// the simulator's `+CCHC` first
    Closed,
}

/// The command the modem works on.
struct Busy {
    /// the command (`name`)
    name: String,
    /// it said `+CFUN:`, and whether that was 1
    on: Option<bool>,
    /// the service's own
    us: bool,
    /// nobody waits for its answer: all of it is dropped
    gone: bool,
    /// its final result is dropped
    silent: bool,
    /// `AT+CCHC`: the simulator says `+CCHC` before the `OK`, and both of Android's radio stacks wait for it; a modem says `OK` alone
    close: bool,
    /// a call may end it (`NO CARRIER` ...); otherwise those are news of an earlier call
    call: bool,
    /// an SMS: its PDU has not come yet
    pdu: bool,
    /// an SMS to be sent for Android 17's radio HAL
    hal: bool,
    /// a call it dials
    hal_dials: bool,
    /// that SMS, once its PDU is on its way to the network
    sms: Option<Sms>,
    since: Instant,
    until: Instant,
}

/// Android 17's radio HAL waits 3 s for an SMS to be taken (a little less: its clock starts before ours).
const HAL_WAITS: Duration = Duration::from_millis(2800);
/// So long an SMS is known as sent after an answer that came too late
const SENT_KNOWN: Duration = Duration::from_secs(120);
/// for the end of an SMS that was cancelled at its prompt
const CANCELLED: Duration = Duration::from_secs(2);

/// An SMS that went to the network. Android was told that it failed if its answer came too late; the HAL has to connect anew
/// then before it says anything else. So only both together, late and a new connection since, make the same SMS a repetition;
/// what Android knows as sent goes out again when asked for.
struct Sms {
    /// the message (`sms_key`)
    key: Vec<u8>,
    at: Instant,
    /// `+CMGS: <reference>`
    answer: Option<String>,
    /// the HAL connected anew since
    cut: bool,
}

/// What makes an SMS (SMS-SUBMIT, hex, as in `+CMGS`'s PDU) the same again: all of it but the service centre, the reject
/// duplicates flag and the message reference, which a repetition may change. The parts of a long SMS are messages of their
/// own; their common reference counts, as parts of two sendings don't make a whole at the receiver.
fn sms_key(unit: &[u8]) -> Option<Vec<u8>> {
    let hex = unit.strip_suffix(b"\x1a")?.trim_ascii();
    if hex.len() % 2 != 0 {
        return None;
    }
    let b: Option<Vec<u8>> = hex.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect();
    let b = b?;
    let mut t = b.get(1 + *b.first()? as usize..)?.to_vec();
    if t.len() < 8 || t[0] & 3 != 1 {
        return None;
    }
    t[0] &= !4;
    t[1] = 0;
    Some(t)
}

/// Who asks.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Asker {
    /// the service (`Exchange::set_up`)
    Us,
    /// Android 17's radio HAL
    Hal,
    Guest,
    /// the guest still, but the command is not to be sent: it gets an error in its turn
    Refused,
}

/// The part of Android 17's setup that the modem answers, asked by the service when it opens the port: a HAL that was connected
/// before doesn't ask again. Each keeps its turn until it is answered, as a guest's command does: a late `OK` would answer the
/// next one. After one that took longer than SETUP_ANSWER the rest isn't asked any more.
/// A port can still bring an answer to what was asked before it was last closed (polaris: an `OK`, after the first write), and
/// each answer would count for the next command. So the first question is one whose answer shows that it is meant.
const SETUP: [&str; 3] = ["AT+CFUN?\r", "ATE0Q0V1\r", "AT+CMEE=1\r"];
const SETUP_ANSWER: Duration = Duration::from_secs(1);

/// One command at a time to the modem, each answer to the one who waits for it. Android 17's radio HAL (`hal`) takes the first
/// line that fits for the answer to what it asked last. It doesn't wait after ATA, ATH, AT+CHLD and AT+VTS: their `OK`,
/// coming late, would be its call list (none). And after 3 s without an answer it connects anew: a late `+CMGS` would be the
/// next message's.
#[derive(Default)]
struct Exchange {
    busy: Option<Busy>,
    todo: VecDeque<(Vec<u8>, Asker)>,
    /// sent, but the answer came too late for the HAL: (since, what)
    late: Vec<(Instant, Sms)>,
    /// for the guest, in place of the modem's answer
    reply: Vec<String>,
    told: Told,
    /// the service's own setup is through, for the log
    set_up: bool,
    /// the calls as the modem last listed them for the guest
    listed: Vec<Listed>,
    /// the same as it said it, for the guest once it is whole: half a list followed by silence is none
    list: Vec<u8>,
    /// it refused to dial or to hang up, since this was last taken
    refused: Option<Refused>,
    /// a number the modem was told to dial: its call isn't listed yet
    dial: Option<Dial>,
    dials: u32,
    /// errors due to the guest for commands that never went to the modem
    errors: u32,
}

struct Dial {
    /// counted from 1, over all of this service's life
    no: u32,
    /// no call comes of it any more after this
    until: Instant,
}
/// A call is listed at the latest so long after the modem said OK to its number.
const LISTED: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Dial,
    HangUp,
}

/// What the modem has confirmed on this port and nobody has changed since.
#[derive(Default)]
struct Told {
    /// `ATE0Q0V1`
    plain: bool,
    /// `AT+CMEE=1`
    errors: bool,
    /// the radio is on
    on: bool,
    /// it was off when the service asked: the VM's flight mode
    off: bool,
}

impl Told {
    /// A command goes to the modem: what it may change isn't known any more.
    fn sent(&mut self, c: &str) {
        if !c.starts_with('+') && !matches!(c, "" | "E0Q0V1" | "A" | "H") && !c.starts_with('D') {
            *self = Self::default(); // ATZ, AT&F, ATE1 ...
        }
        self.errors &= !c.contains("+CMEE=") || c == "+CMEE=1";
        self.on &= !c.contains("+CFUN=");
        self.off &= !c.contains("+CFUN=");
    }

    /// The modem said OK to it; `on`: with `+CFUN: 1` before.
    fn done(&mut self, c: &str, on: bool) {
        match c {
            "E0Q0V1" => self.plain = true,
            "+CMEE=1" => self.errors = true,
            "+CFUN=1" => self.on = true,
            "+CFUN?" => self.on = on,
            _ => {}
        }
    }

    /// The modem's answer, if it can only be this one.
    fn answer(&self, c: &str) -> Option<Vec<String>> {
        match c {
            "E0Q0V1" if self.plain => Some(vec!["OK".into()]),
            "+CMEE=1" if self.errors => Some(vec!["OK".into()]),
            "+CFUN?" if self.on => Some(vec!["+CFUN: 1".into(), "OK".into()]),
            _ => None,
        }
    }
}

/// A command line without its AT, in capitals.
fn name(unit: &[u8]) -> String {
    let t = String::from_utf8_lossy(unit).trim().to_ascii_uppercase();
    t.strip_prefix("AT").map(Into::into).unwrap_or(t)
}

impl Exchange {
    /// The port was opened: what goes to the modem now.
    fn set_up(&mut self, now: Instant) -> Option<Vec<u8>> {
        self.todo.extend(SETUP.map(|c| (c.as_bytes().to_vec(), Asker::Us)));
        self.next(now)
    }

    /// From the guest: what goes to the modem now.
    fn command(&mut self, unit: &[u8], hal: bool, now: Instant) -> Option<Vec<u8>> {
        if unit.last().is_some_and(|c| *c == 0x1a || *c == 0x1b) {
            // without its AT+CMGS waiting for it, it is no message
            let b = self.busy.as_mut().filter(|b| b.pdu && !b.gone)?;
            b.pdu = false;
            b.until = now + NETWORK_ANSWER;
            let key = sms_key(unit).filter(|_| b.hal);
            self.late.retain(|(t, _)| now < *t + SENT_KNOWN);
            if let Some(i) = self.late.iter().position(|(_, s)| s.cut && Some(&s.key) == key.as_ref()) {
                // once: after this answer Android knows it as sent
                let (_, s) = self.late.remove(i);
                self.reply = s.answer.into_iter().chain(["OK".into()]).collect();
                (b.gone, b.until) = (true, now + CANCELLED);
                return Some(b"\x1b".to_vec());
            }
            b.sms = key.map(|key| Sms { key, at: now, answer: None, cut: false });
            return Some(unit.to_vec());
        }
        // An SMS of Android 17's radio HAL takes the network longer than the HAL waits, and it has connected anew. It sets up
        // its connection again, and ends itself if one answer takes 3 s. What the modem has confirmed already is answered
        // for it; anything else waits for its turn.
        // The same when the modem has gone silent on a command about calls: a call that ends then is to be heard of.
        if self.todo.is_empty()
            && self.busy.as_ref().is_some_and(|b| b.gone && (b.sms.is_some() || (b.call || b.name == "+CLCC" || crate::hangup::hangs_up(format!("AT{}", b.name).as_bytes())) && now >= b.since + LIST_WAITS) && now < b.until)
            && let Some(a) = self.told.answer(&name(unit))
        {
            self.reply = a;
            return None;
        }
        self.todo.push_back((unit.to_vec(), if hal { Asker::Hal } else { Asker::Guest }));
        self.next(now)
    }

    /// The service's own command, in its turn. Nobody gets its answer.
    fn own(&mut self, unit: &[u8], now: Instant) -> Option<Vec<u8>> {
        self.todo.push_back((unit.to_vec(), Asker::Us));
        self.next(now)
    }

    /// A number that still waits is not dialed. True: there was one.
    fn refuse_dials(&mut self) -> bool {
        let mut any = false;
        for t in self.todo.iter_mut().filter(|t| t.1 != Asker::Us && name(&t.0).starts_with('D')) {
            t.1 = Asker::Refused;
            any = true;
        }
        any
    }

    /// The modem was told to dial, and its call isn't listed yet: which one it was.
    fn dialing(&self, now: Instant) -> Option<u32> {
        self.dial.as_ref().filter(|d| now < d.until).map(|d| d.no)
    }

    /// Since when the guest's question for its calls waits for the modem: itself, or behind a command whose answer nobody gets.
    fn list_waits(&self) -> Option<Instant> {
        let b = self.busy.as_ref()?;
        let asks = b.name == "+CLCC" && !b.us && !b.gone;
        let behind = (b.us || b.gone || b.silent) && self.todo.iter().find(|t| t.1 != Asker::Us).is_some_and(|t| name(&t.0) == "+CLCC");
        (asks || behind).then_some(b.since)
    }

    /// There are no calls: that question is answered. What the modem still says to it is dropped.
    fn no_calls(&mut self) {
        self.list.clear();
        self.listed.clear();
        match self.busy.as_mut() {
            Some(b) if b.name == "+CLCC" && !b.us && !b.gone => b.gone = true,
            _ => {
                if let Some(i) = self.todo.iter().position(|t| t.1 != Asker::Us) {
                    self.todo.remove(i);
                }
            }
        }
    }

    /// Hang-ups that still wait: their call was ended another way.
    fn forget_hangups(&mut self) {
        self.todo.retain(|(u, from)| *from == Asker::Guest || !crate::hangup::hangs_up(u));
    }

    /// The modem has the call that Android 17's radio HAL dials, and hasn't said OK yet. The HAL waits 3 s for it,
    /// takes the call as failed then, and connects anew. True: it gets its OK now, and the modem's own is dropped.
    fn dialed(&mut self) -> bool {
        let b = self.busy.as_mut().filter(|b| b.call && b.hal_dials && !b.gone);
        b.map(|b| b.gone = true).is_some()
    }

    /// The next command, if the modem is free (it gave up on one that got no answer).
    fn next(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.busy.as_ref().is_some_and(|b| now < b.until) {
            return None;
        }
        if self.busy.take().is_some_and(|b| b.us) {
            self.todo.retain(|t| t.1 != Asker::Us); // no answer to one: no second wait
            self.set_up = true;
        }
        while self.todo.pop_front_if(|t| t.1 == Asker::Refused).is_some() {
            self.errors += 1;
        }
        let (unit, from) = self.todo.pop_front()?;
        let (us, hal) = (from == Asker::Us, from == Asker::Hal);
        let n = name(&unit);
        let c = n.as_str();
        self.told.sent(c);
        if c.starts_with('D') {
            self.dials += 1;
            self.dial = Some(Dial { no: self.dials, until: now + NETWORK_ANSWER });
        }
        if c == "+CLCC" && !us {
            self.listed.clear();
        }
        self.list.clear();
        let call = c == "A" || c.starts_with('D');
        let network = call || ["+COPS=", "+CUSD=", "+CLCK=", "+CCFC", "+CCWA="].iter().any(|p| c.starts_with(p));
        self.busy = Some(Busy {
            us,
            gone: us,
            silent: hal && (c == "A" || c == "H" || c.starts_with("+CHLD=") || c.starts_with("+VTS=")),
            close: c.starts_with("+CCHC="),
            call,
            pdu: c.starts_with("+CMGS=") || c.starts_with("+CMGW="),
            hal: hal && c.starts_with("+CMGS="),
            hal_dials: hal && c.starts_with('D'),
            sms: None,
            since: now,
            until: now + if network { NETWORK_ANSWER } else { ANSWER },
            on: None,
            name: n,
        });
        Some(unit)
    }

    /// A line from the modem.
    fn line(&mut self, line: &str, now: Instant) -> Pass {
        let l = line.trim();
        let ended = ["NO CARRIER", "BUSY", "NO ANSWER", "NO DIALTONE"].contains(&l);
        let Some(b) = self.busy.as_mut() else { return if ended { Pass::Drop } else { Pass::Keep } };
        if l.starts_with("+CCHC") {
            b.close = false;
        }
        if b.name == "+CLCC" {
            self.listed.extend(Listed::parse(l));
        }
        if let Some(v) = l.strip_prefix("+CFUN:") {
            b.on = Some(v.trim() == "1" || v.trim().starts_with("1,"));
        }
        if l.starts_with("+CMGS:")
            && let Some(s) = b.sms.as_mut()
        {
            s.answer = Some(l.into());
        }
        if ended && !b.call {
            return Pass::Drop; // the guest looks at its calls when it gets RING
        }
        if !(ended || l == "OK" || l == "ERROR" || l.starts_with("+CME ERROR") || l.starts_with("+CMS ERROR")) {
            return if b.gone { Pass::Drop } else { Pass::Keep };
        }
        if b.us && b.name == "+CFUN?" && b.on.is_none() {
            if l != "OK" {
                b.until = b.until.min(now + SETUP_ANSWER); // an old one, or the modem doesn't know the question
            }
            return Pass::Drop;
        }
        let mut b = self.busy.take().unwrap();
        if b.name.starts_with('D') {
            match &mut self.dial {
                Some(d) if l == "OK" => d.until = now + LISTED,
                _ => self.dial = None,
            }
        }
        if l != "OK" && !b.us {
            self.refused = if b.name.starts_with('D') { Some(Refused::Dial) } else if crate::hangup::hangs_up(format!("AT{}", b.name).as_bytes()) { Some(Refused::HangUp) } else { self.refused };
        }
        if l == "OK" {
            self.told.done(&b.name, b.on == Some(true));
            if b.name == "+CFUN?" {
                self.told.off = b.on == Some(false);
            }
        }
        if b.us && now > b.since + SETUP_ANSWER {
            self.todo.retain(|t| t.1 != Asker::Us);
        }
        self.set_up |= b.us && !self.todo.iter().any(|t| t.1 == Asker::Us);
        // only what the network took: an error, or an OK without a reference, is no SMS sent
        if let Some(s) = b.sms.take().filter(|s| l == "OK" && s.answer.is_some() && (s.cut || now >= s.at + HAL_WAITS)) {
            self.late.push((now, s));
        }
        match (b.gone || b.silent, b.close && l == "OK") {
            (true, _) => Pass::Drop,
            (_, true) => Pass::Closed,
            _ => Pass::Keep,
        }
    }

    /// Does the guest wait for an answer?
    fn waits(&self) -> bool {
        self.busy.as_ref().is_some_and(|b| !b.us && !b.gone && !b.silent) || self.todo.iter().any(|t| t.1 != Asker::Us)
    }

    /// The guest's radio stack is gone or starts over: what it asked is dropped, but never sent again. True: the modem still
    /// waits for an SMS PDU, which has to be cancelled.
    fn restart(&mut self) -> bool {
        self.todo.retain(|t| t.1 == Asker::Us);
        self.list.clear();
        for (_, s) in &mut self.late {
            s.cut = true;
        }
        self.busy.as_mut().is_some_and(|b| {
            b.gone = true;
            if let Some(s) = &mut b.sms {
                s.cut = true;
            }
            std::mem::take(&mut b.pdu)
        })
    }
}

/// Names in the store: a connection of Android 17's radio HAL (`radio-<n>`), and the `Open` of the holder's.
const RADIO: &str = "radio-";
const STATE: &str = "state";
/// the holder's data calls
const DATA: &str = "data";
/// connections in the store; the unit keeps two more, the state and the data calls
const KEPT: usize = 14;
/// a VM that has the modem for so long without its radio connected is worth a line in the log
const MISSED: Duration = Duration::from_secs(60);
/// So long after a restart the last holder's radio waits to be lent the modem again: the answer of an empty slot would be "no
/// SIM" to it. The HAL gives up after 3 s.
const LENT_AGAIN: Duration = Duration::from_secs(2);

/// What the holder's radio waits for, for the next process to read (a memory file in the store).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Open {
    /// the holder, if Android 17's radio HAL is connected there; 0: none
    cid: u32,
    /// it waits for an answer
    waits: bool,
    /// an SMS PDU is to come
    pdu: bool,
}

impl Open {
    fn write(&self, f: &std::fs::File) {
        let _ = f.write_all_at(format!("{:010} {} {}", self.cid, self.waits as u8, self.pdu as u8).as_bytes(), 0);
    }

    fn read(f: &std::fs::File) -> Option<Self> {
        let mut b = [0u8; 14];
        f.read_exact_at(&mut b, 0).ok()?;
        let w: Vec<u32> = std::str::from_utf8(&b).ok()?.split(' ').map(|w| w.parse().ok()).collect::<Option<_>>()?;
        let [cid, waits, pdu] = w[..] else { return None };
        Some(Self { cid, waits: waits == 1, pdu: pdu == 1 })
    }
}

/// A file in memory, for the store.
fn memory(name: &std::ffi::CStr) -> Option<std::fs::File> {
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    (fd >= 0).then(|| unsafe { std::fs::File::from_raw_fd(fd) })
}

/// A connection's number in the store; the higher, the later.
fn number(name: &str) -> Option<u64> {
    name.strip_prefix(RADIO)?.parse().ok()
}

pub struct At {
    store: Store,
    /// what is in it, by name
    kept: std::collections::BTreeSet<String>,
    /// the next connection's
    number: u64,
    state: Option<std::fs::File>,
    /// what `state` says
    open: Open,
    /// the holder before the restart
    before: Option<u32>,
    /// it isn't read until then, or until the modem is lent
    hold: Option<Instant>,
    /// the modem may still wait for an SMS PDU of the last process
    prompt: bool,
    data: Option<std::fs::File>,
    /// what `data` says
    data_says: String,
    /// what it said at the restart, until the modem is lent
    calls: Option<String>,
    /// the holder's radio isn't connected since then; in the log
    missing: Option<Instant>,
    missed: bool,
    listener: vsock::VsockListener,
    pub guests: BTreeMap<u32, Guest>,
    /// the port in use, or used last
    path: String,
    /// no port could be opened, already logged
    failed: bool,
    /// none of several ports answered: asking them all takes a while, so not again before
    again: Option<Instant>,
    /// never blocks
    port: Option<std::fs::File>,
    /// where the port takes some writes only blocking, from the first of them
    writer: Option<Writer>,
    /// the last one, still in a write when the port was closed
    closing: Option<Writer>,
    pbuf: Vec<u8>,
    exchange: Exchange,
    /// the vsock CID of the VM holding the handle
    pub owner: Option<u32>,
    /// since the attach: a command of the holder's went to the modem; the modem said something after it
    pub asked: bool,
    pub answered: bool,
    /// guests already logged as connected to the empty slot (logged once)
    idle: std::collections::BTreeSet<u32>,
}

impl At {
    pub fn new() -> std::io::Result<Self> {
        let listener = vsock::VsockListener::bind_with_cid_port(libc::VMADDR_CID_ANY, PORT)?;
        listener.set_nonblocking(true)?;
        let at = there_are();
        log(format!("modem slot: vsock port {PORT}, AT port {}", if at.is_empty() { "none yet".into() } else { at.join(", ") }));
        let mut s = Self::on(listener);
        let (store, kept) = Store::open();
        s.restore(store, kept, store::vm_of);
        Ok(s)
    }

    /// The connections that outlived the last process. Android 17's radio HAL connects anew only when Android asks it for
    /// something, which can take hours, and Android shows the old SIM and service meanwhile. `vm_of`: a live connection's CID;
    /// it alone says whose it is.
    fn restore(&mut self, store: Store, kept: Vec<(String, OwnedFd)>, vm_of: impl Fn(RawFd) -> Option<u32>) {
        self.store = store;
        let mut open = None;
        for (name, fd) in kept {
            self.kept.insert(name.clone()); // and forgotten again (keep) if it is no guest's in the end
            if name == STATE {
                let f = std::fs::File::from(fd);
                open = open.or(Open::read(&f));
                continue;
            }
            if name == DATA {
                let mut t = String::new();
                let mut f = std::fs::File::from(fd);
                let _ = f.seek(SeekFrom::Start(0)).and_then(|_| f.read_to_string(&mut t));
                self.calls = Some(t).filter(|t| !t.is_empty());
                continue;
            }
            let Some(n) = number(&name) else { continue };
            self.number = self.number.max(n.saturating_add(1));
            let Some(cid) = vm_of(fd.as_raw_fd()) else { continue };
            // a VM has one radio: its latest connection
            if self.guests.get(&cid).and_then(|g| number(g.kept.as_deref()?)).is_some_and(|other| other > n) {
                continue;
            }
            let stream = unsafe { vsock::VsockStream::from_raw_fd(fd.into_raw_fd()) };
            let _ = stream.set_nonblocking(true);
            self.guests.insert(cid, Guest { hal: true, kept: Some(name), ..Guest::new(stream) });
            log(format!("cid {cid}: radio still connected after the service's restart"));
        }
        if let Some(open) = open {
            self.prompt = open.pdu;
            if let Some(g) = self.guests.get_mut(&open.cid) {
                (g.pdu, g.cut) = (open.pdu, open.pdu);
                if open.waits || open.pdu {
                    g.queue("ERROR"); // the answer went to the last process, or never comes
                }
                (self.before, self.hold) = (Some(open.cid), Some(Instant::now() + LENT_AGAIN));
            }
        }
        if self.store.there() {
            (self.state, self.data) = (memory(c"modem-state"), memory(c"modem-data"));
            if let Some(f) = &self.state {
                self.open.write(f);
            }
            if let (Some(f), Some(t)) = (&self.data, &self.calls) {
                let _ = f.write_all_at(t.as_bytes(), 0); // killed again before the modem is lent
                self.data_says = t.clone();
            }
            for name in [STATE, DATA] {
                if self.kept.remove(name) {
                    let _ = self.store.forget(name); // the last process's: this one has its own
                }
            }
        }
        self.note(false);
        self.keep();
    }

    /// The modem is lent to this VM. Had another one it before the restart, its radio sees an empty slot from now on, as after
    /// every release. The VM's data calls from before the restart, if it is the same (`remember`).
    pub fn lend(&mut self, cid: u32) -> Option<String> {
        let calls = self.calls.take();
        let before = self.before.take();
        self.hold = None;
        self.owner = Some(cid);
        (self.missing, self.missed) = (None, false);
        if before == Some(cid) {
            return calls.filter(|_| self.guests.contains_key(&cid));
        }
        if let Some(old) = before {
            log(format!("cid {old}: no longer the holder since the restart"));
            self.tell(old, &crate::radio::gone());
        }
        None
    }

    /// The holder's data calls, for the next process (`lend` returns them).
    pub fn remember(&mut self, calls: &str) {
        if let Some(f) = self.data.as_ref().filter(|_| calls != self.data_says && self.calls.is_none()) {
            let _ = f.set_len(0).and_then(|_| f.write_all_at(calls.as_bytes(), 0));
            self.data_says = calls.into();
        }
    }

    /// The modem said that its radio is off, and nobody has switched it since.
    pub fn off(&self) -> bool {
        self.exchange.told.off
    }

    /// Is the modem lent to a VM whose radio isn't connected? One line in the log once that takes long.
    fn look_for_radio(&mut self, now: Instant) {
        let Some(cid) = self.owner.filter(|c| !self.guests.contains_key(c)) else {
            (self.missing, self.missed) = (None, false);
            return;
        };
        if now >= *self.missing.get_or_insert(now) + MISSED && !std::mem::replace(&mut self.missed, true) {
            log(format!("cid {cid}: has the modem, but no radio of its has been connected for {} s", MISSED.as_secs()));
        }
    }

    /// For the next process: what does the holder's radio wait for? `asks`: something right now.
    fn note(&mut self, asks: bool) {
        let Some(f) = &self.state else { return };
        let now = match self.owner.and_then(|c| self.guests.get(&c).filter(|g| g.hal).map(|g| (c, g))) {
            Some((cid, g)) => Open { cid, waits: asks || !g.inbuf.is_empty() || self.exchange.waits(), pdu: g.pdu && !g.cut },
            // not lent again yet: still the last holder's, its open command has been answered
            None => Open { cid: self.before.unwrap_or(0), waits: false, pdu: false },
        };
        if now != self.open {
            self.open = now;
            now.write(f);
        }
    }

    /// Bring the store up to date.
    fn keep(&mut self) {
        if !self.store.there() {
            return;
        }
        let mut r = Ok(true);
        for (name, f) in [(STATE, &self.state), (DATA, &self.data)] {
            if let Some(f) = f.as_ref().filter(|_| !self.kept.contains(name) && matches!(r, Ok(true))) {
                r = self.store.keep(name, f.as_raw_fd());
                if let Ok(true) = r {
                    self.kept.insert(name.into());
                }
            }
        }
        let stays = |k: &String| k == STATE || k == DATA || self.guests.values().any(|g| g.kept.as_ref() == Some(k));
        let gone: Vec<String> = self.kept.iter().filter(|k| !stays(k)).cloned().collect();
        for k in gone {
            if let Ok(true) = r {
                r = self.store.forget(&k);
            }
            if let Ok(true) = r {
                self.kept.remove(&k);
            }
        }
        for g in self.guests.values_mut().filter(|g| g.hal && g.kept.is_none()) {
            if self.kept.len() >= KEPT + 2 || !matches!(r, Ok(true)) {
                break;
            }
            let name = format!("{RADIO}{}", self.number);
            r = self.store.keep(&name, g.stream.as_raw_fd());
            if let Ok(true) = r {
                self.number += 1;
                self.kept.insert(name.clone());
                g.kept = Some(name);
            }
        }
        if let Err(e) = r {
            log(format!("the VMs' connections won't outlive a restart of this service: {e}"));
        }
    }

    fn on(listener: vsock::VsockListener) -> Self {
        Self { store: Store::default(), kept: Default::default(), number: 0, state: None, open: Open::default(), before: None, hold: None, prompt: false,
               data: None, data_says: String::new(), calls: None, missing: None, missed: false,
               listener, guests: BTreeMap::new(), path: String::new(), failed: false, again: None, port: None, writer: None, closing: None, pbuf: vec![], exchange: Exchange::default(), owner: None, asked: false, answered: false, idle: Default::default() }
    }

    pub fn listener_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    /// To poll; none as well while a write blocks the port (`Writer`).
    pub fn port_fd(&self) -> Option<RawFd> {
        self.port.as_ref().filter(|_| !self.writes()).map(|p| p.as_raw_fd())
    }

    /// Is the port open?
    pub fn is_open(&self) -> bool {
        self.port.is_some()
    }

    fn writes(&self) -> bool {
        self.writer.as_ref().is_some_and(Writer::busy)
    }

    /// The last opening isn't closed yet: a new one would join it, and the kernel not start the port anew.
    fn closes(&self) -> bool {
        self.closing.as_ref().is_some_and(|w| !w.lock().done)
    }

    pub fn backlog(&self) -> bool {
        self.hold.is_some() || self.writes() || self.closes() || self.guests.values().any(|g| !g.out.is_empty())
    }

    pub fn guest_fds(&self) -> Vec<(RawFd, u32)> {
        let held = self.before.filter(|_| self.hold.is_some());
        self.guests.iter().filter(|(c, _)| Some(**c) != held).map(|(c, g)| (g.stream.as_raw_fd(), *c)).collect()
    }

    /// New connections; true if the holder (re)connected (its RIL starts over).
    pub fn accept(&mut self) -> bool {
        let mut holder = false;
        while let Ok((stream, addr)) = self.listener.accept() {
            let cid = addr.cid();
            let _ = stream.set_nonblocking(true);
            let again = self.guests.insert(cid, Guest::new(stream)).is_some();
            if self.before == Some(cid) {
                (self.before, self.hold) = (None, None);
            }
            if self.owner == Some(cid) {
                self.idle.remove(&cid);
                holder = true;
                self.restart();
                log(format!("cid {cid}: radio {}", if again { "reconnected" } else { "connected" }));
            } else if self.idle.insert(cid) {
                log(format!("cid {cid}: radio connected (slot empty)"));
            }
        }
        holder
    }

    /// Close a guest's connection: its RIL reconnects and starts over (fresh on attach, after release).
    pub fn kick(&mut self, cid: u32) {
        if self.owner == Some(cid) {
            self.restart();
        }
        if let Some(g) = self.guests.remove(&cid) {
            let _ = g.stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The modem comes to this guest or goes. Android 16's RIL connects anew by itself once it is cut off. Android 17's radio
    /// HAL does so only when Android next asks it for something, and Android waits for news from it: it stays connected.
    /// True: it is to be told (radio::Radio::connected, radio::gone).
    pub fn renew(&mut self, cid: u32) -> bool {
        if self.guests.get(&cid).is_some_and(|g| g.hal) {
            if self.owner == Some(cid) {
                self.restart();
            }
            return true;
        }
        self.kick(cid);
        false
    }

    pub fn open_port(&mut self) -> bool {
        if self.port.is_some() {
            return true;
        }
        if self.again.is_some_and(|t| Instant::now() < t) || self.closes() {
            return false;
        }
        self.closing = None;
        let all = there_are();
        // one port is the port. Of several, the one used last, else the first that answers.
        let pick: Vec<&String> = if all.contains(&self.path) { vec![&self.path] } else { all.iter().collect() };
        let mut why = if all.is_empty() { "no AT port (/dev/wwan*at*)".into() } else { String::new() };
        let mut found = None;
        let prompt = !pick.is_empty() && std::mem::take(&mut self.prompt);
        for p in &pick {
            match open(p).and_then(|f| if prompt { write(&f, b"\x1b").map(|_| f) } else { Ok(f) }) {
                // asked each time: polaris' modem takes a GLINK channel away that was opened and closed without a word on it
                Ok(f) if all.len() == 1 || answers(&f) => {
                    found = Some((p.to_string(), f));
                    break;
                }
                Ok(_) => why = format!("{p}: doesn't answer AT"),
                Err(e) => why = format!("{p}: {e}"),
            }
        }
        match found {
            Some((p, f)) => {
                if all.len() > 1 && self.path != p {
                    log(format!("modem slot: AT port {p}, of {}", all.len()));
                }
                (self.path, self.port, self.failed, self.again) = (p, Some(f), false, None);
                self.writer = None;
                self.pbuf.clear();
                self.exchange.set_up(Instant::now()).is_none_or(|b| self.send_modem(&b))
            }
            None => {
                self.again = (pick.len() > 1).then(|| Instant::now() + ASK_AGAIN);
                if !std::mem::replace(&mut self.failed, true) {
                    log(why);
                }
                false
            }
        }
    }

    /// The modem is gone, or its holder: nothing said on this port counts for what comes next.
    pub fn close_port(&mut self) {
        self.close_after(&[]);
    }

    /// The same, but the modem gets these first; nothing that still waits for it.
    pub fn close_after(&mut self, last: &[&[u8]]) {
        if let Some(w) = &self.writer {
            w.clear();
        }
        for b in last {
            self.send_modem(b);
        }
        let port = self.port.take();
        if let Some(w) = self.writer.take()
            && !w.end(port)
        {
            self.closing = Some(w);
        }
        // a number that was dialed is dialed: its call may still come
        let (dial, dials) = (self.exchange.dial.take(), self.exchange.dials);
        self.exchange = Exchange { dial, dials, ..Exchange::default() };
        self.pbuf.clear();
    }

    fn restart(&mut self) {
        if self.exchange.restart() {
            self.send_modem(b"\x1b");
        }
    }

    /// The holder's command to the modem, in its turn. `hal`: from Android 17's radio HAL. False: no port.
    pub fn command(&mut self, unit: &[u8], hal: bool) -> bool {
        if self.port.is_none() {
            return false;
        }
        let out = self.exchange.command(unit, hal, Instant::now());
        let reply = std::mem::take(&mut self.exchange.reply);
        self.errors();
        let sent = out.as_ref().is_none_or(|b| self.send_modem(b));
        if reply.is_empty() {
            return sent;
        }
        if out.is_some() {
            log("sms: sent again by the VM, but the network took it the first time: not sent twice");
        }
        self.tell_holder(&reply);
        true
    }

    /// The service's own command to the modem, behind what is under way: at an SMS's prompt it would become part of the text.
    pub fn own(&mut self, unit: &[u8]) -> bool {
        if self.port.is_none() {
            return false;
        }
        let out = self.exchange.own(unit, Instant::now());
        out.is_none_or(|b| self.send_modem(&b))
    }

    /// For commands that were not sent.
    fn errors(&mut self) {
        for _ in 0..std::mem::take(&mut self.exchange.errors) {
            self.tell_holder(&["+CME ERROR: 30".into()]);
        }
    }

    /// See [`Exchange::refuse_dials`].
    pub fn refuse_dials(&mut self) -> bool {
        self.exchange.refuse_dials()
    }

    /// See [`Exchange::dialing`].
    pub fn dialing(&self) -> Option<u32> {
        self.exchange.dialing(Instant::now())
    }

    /// The dialed call is listed, or the modem is gone.
    pub fn dial_shown(&mut self) {
        self.exchange.dial = None;
    }

    /// See [`Exchange::forget_hangups`].
    pub fn forget_hangups(&mut self) {
        self.exchange.forget_hangups();
    }

    /// The modem has the VM's own call ([`Exchange::dialed`]).
    pub fn dialed(&mut self) {
        if self.exchange.dialed() {
            self.tell_holder(&["OK".into()]);
        }
    }

    pub fn listed(&self) -> &[Listed] {
        &self.exchange.listed
    }

    /// The modem refused to dial or to hang up: once.
    pub fn refused(&mut self) -> Option<Refused> {
        self.exchange.refused.take()
    }

    /// See [`Exchange::list_waits`].
    pub fn list_waits(&self) -> Option<Instant> {
        self.exchange.list_waits()
    }

    /// The modem doesn't answer the holder's question for its calls, and QMI says that there are none.
    pub fn no_calls(&mut self) {
        self.exchange.no_calls();
        self.tell_holder(&["OK".into()]);
    }

    /// To the modem (raw, in its order), if the port is open. Doesn't wait for it.
    pub fn send_modem(&mut self, b: &[u8]) -> bool {
        let Some(mut p) = self.port.as_ref() else { return false };
        let r = match &self.writer {
            Some(w) if w.busy() => {
                w.write(b);
                Ok(())
            }
            _ => match p.write_all(b) {
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) => match &self.writer {
                    Some(w) => Ok(w.write(b)),
                    None => Writer::open(&self.path).map(|w| self.writer.insert(w).write(b)),
                },
                r => r,
            },
        };
        match r {
            Ok(()) => true,
            Err(e) => {
                log(format!("{}: {e}", self.path));
                self.close_port();
                false
            }
        }
    }

    /// Did a write fail since? The holder gets an error for what it waits for.
    fn look_at_writer(&mut self) {
        let Some(e) = self.writer.as_ref().and_then(Writer::failed) else { return };
        log(format!("{}: {e}", self.path));
        let waits = self.exchange.waits();
        self.close_port();
        if waits {
            self.tell_holder(&["ERROR".into()]);
        }
    }

    /// Lines to the holder; false: no holder connected.
    pub fn tell_holder(&mut self, lines: &[String]) -> bool {
        match self.owner {
            Some(c) => self.tell(c, lines),
            None => false,
        }
    }

    /// Lines to a guest; false: not connected.
    pub fn tell(&mut self, cid: u32, lines: &[String]) -> bool {
        if trace() {
            log(format!("cid {cid} < {lines:?}"));
        }
        match self.guests.get_mut(&cid) {
            Some(g) => {
                g.queue(&lines.join("\r"));
                true
            }
            None => false,
        }
    }

    /// A guest's readable stream: its command units.
    pub fn read_guest(&mut self, cid: u32) -> Vec<Vec<u8>> {
        let Some(g) = self.guests.get_mut(&cid) else { return vec![] };
        if !g.flush() {
            self.guests.remove(&cid);
            return vec![];
        }
        let mut b = vec![0u8; 16384];
        let n = match g.stream.read(&mut b) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return vec![],
            Err(_) => 0,
        };
        if n == 0 {
            if self.owner == Some(cid) {
                log(format!("cid {cid}: radio disconnected"));
            }
            self.guests.remove(&cid);
            return vec![];
        }
        g.inbuf.extend_from_slice(&b[..n]);
        if g.cut && g.inbuf.starts_with(b"AT") {
            (g.cut, g.pdu) = (false, false); // the error came before the PDU: none comes
        }
        let mut units = split(&mut g.inbuf, &mut g.pdu);
        if g.cut && !units.is_empty() {
            units.remove(0);
            g.cut = false;
        }
        g.hal |= units.iter().any(|u| crate::radio::hal_setup(u));
        g.pdu &= self.owner == Some(cid) || g.cut; // the empty slot refuses an SMS before its PDU
        if trace() {
            for u in &units {
                log(format!("cid {cid} > {:?}", String::from_utf8_lossy(u)));
            }
        }
        if self.owner == Some(cid) {
            self.note(!units.is_empty());
        }
        units
    }

    /// The modem's readable port: its lines to the holder, those `keep` passes.
    pub fn read_modem(&mut self, keep: impl Fn(&str) -> bool) {
        let Some(p) = self.port.as_mut() else { return };
        let mut b = vec![0u8; 16384];
        match p.read(&mut b) {
            Ok(0) => return self.close_port(),
            Ok(n) => self.pbuf.extend_from_slice(&b[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(e) => {
                log(format!("{}: {e}", self.path));
                return self.close_port();
            }
        }
        let mut out = vec![];
        while let Some(i) = self.pbuf.iter().position(|c| *c == b'\n') {
            let line: Vec<u8> = self.pbuf.drain(..=i).collect();
            let text = String::from_utf8_lossy(&line);
            let no_pdu = self.exchange.busy.as_ref().is_some_and(|b| b.pdu);
            let lists = self.exchange.busy.as_ref().is_some_and(|b| b.name == "+CLCC");
            let pass = self.exchange.line(&text, Instant::now());
            if no_pdu && self.exchange.busy.is_none()
                && let Some(g) = self.owner.and_then(|c| self.guests.get_mut(&c))
            {
                g.pdu = false; // refused before the PDU: a command follows, not a PDU
            }
            if pass == Pass::Closed {
                out.extend_from_slice(b"+CCHC\r\n");
            }
            if lists && self.exchange.busy.is_none() {
                let list = std::mem::take(&mut self.exchange.list);
                if pass != Pass::Drop {
                    out.extend(list);
                }
            }
            if pass != Pass::Drop && keep(&text) {
                let to = if lists && text.trim_start().starts_with("+CLCC") { &mut self.exchange.list } else { &mut out };
                to.extend_from_slice(&line);
            }
        }
        // the SMS prompt ("> ") has no line end
        if self.pbuf.trim_ascii_start().starts_with(b">") {
            let prompt = std::mem::take(&mut self.pbuf);
            if self.exchange.busy.as_ref().is_some_and(|b| !b.gone) {
                out.extend(prompt);
            }
        }
        if trace() && !out.is_empty() {
            log(format!("modem < {:?}", String::from_utf8_lossy(&out)));
        }
        if let Some(g) = self.owner.and_then(|c| self.guests.get_mut(&c)) {
            self.answered |= self.asked && !out.is_empty();
            g.queue(&String::from_utf8_lossy(&out));
        }
        self.next();
    }

    fn next(&mut self) {
        if std::mem::take(&mut self.exchange.set_up) {
            let t = &self.exchange.told;
            let known: Vec<&str> = [(t.plain, "no echo"), (t.errors, "error codes"), (t.on, "radio on")].into_iter().filter_map(|(k, n)| k.then_some(n)).collect();
            log(format!("modem slot: the modem confirmed: {}", if known.is_empty() { "nothing".into() } else { known.join(", ") }));
        }
        let b = if self.port.is_some() { self.exchange.next(Instant::now()) } else { None };
        self.errors();
        if let Some(b) = b {
            self.send_modem(&b);
        }
    }

    pub fn flush(&mut self) {
        self.look_at_writer();
        self.next();
        let gone: Vec<u32> = self.guests.iter_mut().filter_map(|(c, g)| (!g.flush()).then_some(*c)).collect();
        for c in gone {
            self.guests.remove(&c);
        }
        if self.hold.is_some_and(|t| Instant::now() >= t) {
            (self.hold, self.calls) = (None, None); // Android ends its data calls when its SIM goes
            if let Some(c) = self.before {
                log(format!("cid {c}: not lent the modem again after the restart"));
                self.tell(c, &crate::radio::gone());
            }
        }
        self.look_for_radio(Instant::now());
        self.note(false);
        self.keep();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_ports() {
        let names = ["wwan0qmi0", "wwan0at10", "wwan0at2", "wwan1at0", "wwan0", "ttyS0", "wwan0mbim0"];
        assert_eq!(ports(names.into_iter().map(String::from)), ["/dev/wwan0at2", "/dev/wwan0at10", "/dev/wwan1at0"]);
        assert!(ok(b"AT\r\r\nOK\r\n") && ok(b"\r\nOK\r\n"));
        assert!(!ok(b"AT\r") && !ok(b"\r\nERROR\r\n"));
    }

    #[test]
    fn units() {
        let mut b = b"AT+CSQ\rAT+CMGS=23\r0011000B91\x1a\rAT+CL".to_vec();
        let mut pdu = false;
        let u = split(&mut b, &mut pdu);
        assert_eq!(u, vec![b"AT+CSQ\r".to_vec(), b"AT+CMGS=23\r".to_vec(), b"0011000B91\x1a".to_vec()]);
        assert_eq!(b, b"AT+CL");
        assert!(!pdu);
    }

    #[test]
    fn one_command_at_a_time() {
        let (mut x, t) = (Exchange::default(), Instant::now());
        let sent = |x: &mut Exchange, c: &str, hal| x.command(c.as_bytes(), hal, t).map(|b| String::from_utf8(b).unwrap());
        // Android 17: nobody waits for ATH's result, the call list comes after it
        assert_eq!(sent(&mut x, "ATH\r", true).as_deref(), Some("ATH\r"));
        assert_eq!(sent(&mut x, "AT+CLCC\r", true), None);
        assert_eq!(x.line("\r\n", t), Pass::Keep);
        assert_eq!(x.line("OK\r\n", t), Pass::Drop);
        assert_eq!(x.next(t).unwrap(), b"AT+CLCC\r");
        assert_eq!((x.line("NO CARRIER\r\n", t), x.line("OK\r\n", t)), (Pass::Drop, Pass::Keep));
        // Android 16 waits for it
        sent(&mut x, "ATH\r", false);
        assert_eq!(x.line("OK\r\n", t), Pass::Keep);
        // a dialled call that fails at once
        sent(&mut x, "ATD+15550100;\r", true);
        assert_eq!(x.line("BUSY\r\n", t), Pass::Keep);
        // no answer: the next one's turn
        sent(&mut x, "AT+CIMI\r", true);
        sent(&mut x, "AT+CPIN?\r", true);
        assert_eq!(x.next(t + ANSWER / 2), None);
        assert_eq!(x.next(t + ANSWER).unwrap(), b"AT+CPIN?\r");
    }

    #[test]
    fn hanging_up_in_its_turn() {
        let (mut x, t) = (Exchange::default(), Instant::now());
        let sent = |x: &mut Exchange, c: &str, hal| x.command(c.as_bytes(), hal, t);
        // the call list, without its number
        sent(&mut x, "AT+CLCC\r", true);
        assert_eq!(x.line("+CLCC: 2,0,3,0,0,\"+15550100\",145", t), Pass::Keep);
        x.line("OK", t);
        assert_eq!(x.listed, [Listed { index: 2, out: true, stat: 3 }]);
        // refused: the HAL isn't told, the service is
        assert!(sent(&mut x, "AT+CHLD=12\r", true).is_some());
        assert_eq!((x.line("+CME ERROR: 3", t), x.refused.take()), (Pass::Drop, Some(Refused::HangUp)));
        // at an SMS's prompt the service's own waits, and nobody hears of it
        assert!(sent(&mut x, "AT+CMGS=20\r", true).is_some());
        assert_eq!(x.own(b"AT+CHUP\r", t), None);
        assert_eq!(x.command(b"00\x1a", true, t).as_deref(), Some(&b"00\x1a"[..]));
        assert!(x.waits() && x.next(t).is_none());
        x.line("+CMGS: 1", t);
        x.line("OK", t);
        assert_eq!((x.next(t).as_deref(), x.waits()), (Some(&b"AT+CHUP\r"[..]), false));
        sent(&mut x, "AT+CSQ\r", true);
        assert_eq!((x.line("ERROR", t), x.refused), (Pass::Drop, None));
        assert_eq!(x.next(t).as_deref(), Some(&b"AT+CSQ\r"[..]));
        assert_eq!(x.line("OK", t), Pass::Keep);
        // hang-ups that still wait when their call has ended otherwise would end the next one. Android 16's RIL wants an answer
        sent(&mut x, "AT+CSQ\r", true);
        for (c, hal) in [("AT+CHLD=12\r", true), ("AT+CREG?\r", true), ("ATH\r", false)] {
            assert_eq!(sent(&mut x, c, hal), None);
        }
        x.own(b"AT+CHUP\r", t);
        x.forget_hangups();
        assert_eq!(x.todo.iter().map(|t| &t.0[..]).collect::<Vec<_>>(), [&b"AT+CREG?\r"[..], b"ATH\r"]);
        (x.busy, x.todo) = (None, VecDeque::new());
        // the next list is a new one
        sent(&mut x, "AT+CLCC\r", true);
        x.line("OK", t);
        assert!(x.listed.is_empty());
    }

    #[test]
    fn a_number_that_is_being_dialed() {
        let (mut x, t) = (Exchange::default(), Instant::now());
        let sent = |x: &mut Exchange, c: &str| x.command(c.as_bytes(), true, t);
        assert_eq!(x.dialing(t), None);
        sent(&mut x, "ATD+15550100;\r");
        assert_eq!((x.dialing(t), x.dialing(t + NETWORK_ANSWER)), (Some(1), None));
        // the modem took it: the call comes within a moment
        x.line("OK", t);
        assert_eq!((x.dialing(t + LISTED / 2), x.dialing(t + LISTED)), (Some(1), None));
        // refused: none comes
        sent(&mut x, "ATD+15550100;\r");
        assert_eq!(x.dialing(t), Some(2));
        x.line("NO CARRIER", t);
        assert_eq!(x.dialing(t), None);
        // one that waits is not sent, and its error comes in its turn
        sent(&mut x, "AT+CSQ\r");
        assert!(!x.refuse_dials());
        sent(&mut x, "ATD+15550100;\r");
        sent(&mut x, "AT+CREG?\r");
        assert!(x.dialing(t).is_none() && x.refuse_dials() && x.errors == 0 && x.waits());
        assert_eq!(x.line("OK", t), Pass::Keep);
        assert_eq!((x.next(t).as_deref(), x.errors, x.dialing(t)), (Some(&b"AT+CREG?\r"[..]), 1, None));
        // the port is closed on a number that was sent: known still
        let mut at = At::unbound();
        at.exchange.command(b"ATD+15550100;\r", true, t);
        at.close_port();
        assert!(at.dialing() == Some(1) && at.exchange.busy.is_none());
        at.exchange.command(b"ATD+15550100;\r", true, t);
        assert_eq!(at.dialing(), Some(2));
        at.dial_shown();
        assert_eq!(at.dialing(), None);
    }

    #[test]
    fn a_dialed_call_that_the_modem_confirms_late() {
        let (mut x, t) = (Exchange::default(), Instant::now());
        let sent = |x: &mut Exchange, c: &str, hal| x.command(c.as_bytes(), hal, t);
        assert!(!x.dialed());
        sent(&mut x, "ATD+15550100;\r", true);
        assert!(x.dialed() && !x.dialed());
        sent(&mut x, "AT+CLCC\r", true);
        assert_eq!(x.line("OK", t), Pass::Drop); // the dialing's: not an empty list
        assert_eq!(x.next(t).as_deref(), Some(&b"AT+CLCC\r"[..]));
        assert!(!x.dialed());
        x.line("OK", t);
        // in time: its own, and no second one. Android 16's RIL waits as long as it takes
        sent(&mut x, "ATD+15550100;\r", true);
        assert_eq!((x.line("OK", t), x.dialed()), (Pass::Keep, false));
        sent(&mut x, "ATD+15550100;\r", false);
        assert!(!x.dialed());
        // refused at once
        assert_eq!((x.line("NO CARRIER", t), x.refused.take()), (Pass::Keep, Some(Refused::Dial)));
    }

    #[test]
    fn sms_exchange() {
        let (mut x, t) = (Exchange::default(), Instant::now());
        assert_eq!(x.command(b"0001\x1a", true, t), None); // no AT+CMGS
        x.command(b"AT+CMGS=2\r", true, t);
        assert_eq!(x.command(b"0001\x1a", true, t).unwrap(), b"0001\x1a");
        assert_eq!(x.command(b"0001\x1a", true, t), None); // once
        // it starts over while the network takes its time: the late result is nobody's, the message isn't cancelled
        assert!(!x.restart());
        assert_eq!(x.command(b"ATE0Q0V1\r", true, t), None);
        assert_eq!((x.line("+CMGS: 7\r\n", t), x.line("OK\r\n", t)), (Pass::Drop, Pass::Drop));
        assert_eq!(x.next(t).unwrap(), b"ATE0Q0V1\r");
        assert_eq!(x.line("OK\r\n", t), Pass::Keep);
        // it starts over before the PDU: cancelled
        x.command(b"AT+CMGS=2\r", true, t);
        assert!(x.restart());
        assert_eq!(x.command(b"0001\x1a", true, t), None);
    }

    /// `+CMGS`, its PDU, and what the modem gets for the PDU.
    fn send(x: &mut Exchange, pdu: &str, hal: bool, t: Instant) -> Vec<u8> {
        assert!(x.command(b"AT+CMGS=18\r", hal, t).is_some());
        x.command(format!("{pdu}\x1a").as_bytes(), hal, t).unwrap()
    }

    fn answer(x: &mut Exchange, lines: &[&str], t: Instant) {
        for l in lines {
            x.line(l, t);
        }
    }

    impl At {
        /// Nobody can connect to it.
        fn unbound() -> Self {
            let fd = std::fs::File::open("/dev/null").unwrap().into_raw_fd();
            Self::on(unsafe { vsock::VsockListener::from_raw_fd(fd) })
        }
    }

    const ESC: &[u8] = b"\x1b";
    // no service centre; SMS-SUBMIT: flags, reference, number (15550100), protocol, coding
    const SMS: &str = "0001000881515510000000";

    fn text(t: &str) -> String {
        format!("{SMS}{t}")
    }

    #[test]
    fn a_late_answer_isnt_sent_twice() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let sms = text("05C8309BFD06");
        let taken = ["+CMGS: 7\r\n", "\r\n", "OK\r\n"];
        // late while still connected (the HAL hangs up only when Android asks for something), or connected anew before
        for before in [false, true] {
            let mut x = Exchange::default();
            assert_ne!(send(&mut x, &sms, true, t), ESC);
            if before {
                assert!(!x.restart());
                assert_eq!(x.command(b"AT+CMGS=18\r", true, t + s(4)), None); // asked again meanwhile: it waits
            }
            answer(&mut x, &taken, t + s(6));
            if before {
                assert_eq!(x.next(t + s(6)).unwrap(), b"AT+CMGS=18\r");
                assert_eq!(x.command(format!("{sms}\x1a").as_bytes(), true, t + s(6)).unwrap(), ESC);
            } else {
                x.restart();
                assert_eq!(send(&mut x, &sms, true, t + s(20)), ESC);
            }
            assert_eq!(std::mem::take(&mut x.reply), ["+CMGS: 7", "OK"]);
            // the modem's OK for the cancelled one is nobody's, and the next one goes out: Android knows this one as sent
            assert_eq!(x.line("OK\r\n", t + s(20)), Pass::Drop);
            x.restart();
            assert_ne!(send(&mut x, &sms, true, t + s(21)), ESC);
            assert!(x.reply.is_empty());
        }
        // a modem that says nothing to ESC doesn't block the next command for long
        let mut x = Exchange::default();
        send(&mut x, &sms, true, t);
        answer(&mut x, &taken, t + s(6));
        x.restart();
        assert_eq!(send(&mut x, &sms, true, t + s(7)), ESC);
        assert_eq!(x.command(b"AT+CSQ\r", true, t + s(7)), None);
        assert!(x.next(t + s(9)).is_some());
    }

    /// `c` to the modem, which says `said`.
    fn ask(x: &mut Exchange, c: &str, said: &[&str], t: Instant) {
        assert_eq!(x.command(format!("AT{c}\r").as_bytes(), true, t).unwrap(), format!("AT{c}\r").as_bytes());
        answer(x, said, t);
    }

    fn set_up(t: Instant) -> Exchange {
        let mut x = Exchange::default();
        ask(&mut x, "E0Q0V1", &["OK\r\n"], t);
        ask(&mut x, "+CMEE=1", &["OK\r\n"], t);
        ask(&mut x, "+CFUN?", &["+CFUN: 1\r\n", "OK\r\n"], t);
        x
    }

    /// What of its setup Android 17's HAL is answered while an SMS is open.
    fn answered(x: &mut Exchange, t: Instant) -> Vec<&'static str> {
        ["E0Q0V1", "+CMEE=1", "+CFUN?"].into_iter().filter(|c| {
            assert_eq!(x.command(format!("AT{c}\r").as_bytes(), false, t), None);
            x.todo.clear();
            !std::mem::take(&mut x.reply).is_empty()
        }).collect()
    }

    #[test]
    fn set_up_again_while_an_sms_is_open() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let sms = text("05C8309BFD06");
        let open = |x: &mut Exchange| {
            send(x, &sms, true, t);
            x.restart();
        };
        let mut x = set_up(t);
        open(&mut x);
        assert_eq!(answered(&mut x, t + s(4)), ["E0Q0V1", "+CMEE=1", "+CFUN?"]);
        x.command(b"AT+CFUN?\r", false, t + s(4));
        assert_eq!(std::mem::take(&mut x.reply), ["+CFUN: 1", "OK"]);
        // what must reach the modem waits, and is the modem's to answer; what comes after it waits too
        for c in ["AT+CFUN=4\r", "AT+CMEE=1\r"] {
            assert_eq!(x.command(c.as_bytes(), true, t + s(4)), None);
            assert!(x.reply.is_empty(), "{c}");
        }
        answer(&mut x, &["+CMGS: 7\r\n", "OK\r\n"], t + s(9));
        assert_eq!(x.next(t + s(9)).unwrap(), b"AT+CFUN=4\r");
        answer(&mut x, &["OK\r\n"], t + s(9));
        assert_eq!(x.next(t + s(9)).unwrap(), b"AT+CMEE=1\r");
        answer(&mut x, &["OK\r\n"], t + s(9));
        // switched off since: not known to be on
        assert_ne!(send(&mut x, &text("05C8309BFD07"), true, t + s(9)), ESC);
        x.restart();
        assert_eq!(answered(&mut x, t + s(13)), ["E0Q0V1", "+CMEE=1"]);
        // nothing confirmed, refused, changed since, or the radio wasn't on: nothing is made up
        let mut x = Exchange::default();
        open(&mut x);
        assert!(answered(&mut x, t + s(4)).is_empty());
        for (c, said, left) in [
            ("+CMEE=1", &["ERROR\r\n"][..], &["E0Q0V1", "+CMEE=1", "+CFUN?"][..]), // it stays as it was
            ("+CMEE=2", &["OK\r\n"], &["E0Q0V1", "+CFUN?"]),
            ("+CSQ;+CMEE=0", &["OK\r\n"], &["E0Q0V1", "+CFUN?"]),
            ("+CFUN?", &["+CFUN: 4\r\n", "OK\r\n"], &["E0Q0V1", "+CMEE=1"]),
            ("+CFUN=1,1", &["OK\r\n"], &["E0Q0V1", "+CMEE=1"]),
            ("+CFUN=1", &["OK\r\n"], &["E0Q0V1", "+CMEE=1", "+CFUN?"]),
            ("E1", &["OK\r\n"], &[]),
            ("Z", &["OK\r\n"], &[]),
            ("&F", &["OK\r\n"], &[]),
        ] {
            let mut x = set_up(t);
            ask(&mut x, c, said, t);
            open(&mut x);
            assert_eq!(answered(&mut x, t + s(4)), left, "{c}");
        }
        // without an open SMS they go to the modem, as ever
        let mut x = set_up(t);
        ask(&mut x, "E0Q0V1", &["OK\r\n"], t);
        ask(&mut x, "+COPS=0", &[], t);
        x.restart();
        assert!(answered(&mut x, t + s(4)).is_empty());
        // and for Android 16's RIL
        let mut x = set_up(t);
        send(&mut x, &sms, false, t);
        x.restart();
        assert!(answered(&mut x, t + s(4)).is_empty());
    }

    #[test]
    fn our_own_setup_of_the_port() {
        let (t, s, ms) = (Instant::now(), Duration::from_secs, Duration::from_millis);
        let sms = text("05C8309BFD06");
        let mut x = Exchange::default();
        assert_eq!(x.set_up(t).unwrap(), b"AT+CFUN?\r");
        // the VM's stack starts over meanwhile, and asks: its turn comes after ours, and it sees nothing of ours
        assert!(!x.restart());
        assert_eq!(x.command(b"AT+CSQ\r", true, t), None);
        for (said, next) in [(&["AT+CFUN?\r\n", "+CFUN: 1\r\n", "\r\n", "OK\r\n"][..], &b"ATE0Q0V1\r"[..]), (&["ATE0Q0V1\r\n", "OK\r\n"], b"AT+CMEE=1\r"), (&["OK\r\n"], b"AT+CSQ\r")] {
            assert!(!x.set_up);
            assert!(said.iter().all(|l| x.line(l, t) == Pass::Drop));
            assert_eq!(x.next(t).unwrap(), next);
        }
        assert!(x.set_up);
        assert_eq!(x.line("OK\r\n", t), Pass::Keep);
        // the HAL was connected before and never set this port up
        send(&mut x, &sms, true, t);
        x.restart();
        assert_eq!(answered(&mut x, t + s(4)), ["E0Q0V1", "+CMEE=1", "+CFUN?"]);
        // an error, or the radio off: that one isn't confirmed
        let mut x = Exchange::default();
        x.set_up(t);
        for said in [&["+CFUN: 4\r\n", "OK\r\n"][..], &["OK\r\n"], &["ERROR\r\n"]] {
            answer(&mut x, said, t);
            x.next(t);
        }
        send(&mut x, &sms, true, t);
        x.restart();
        assert_eq!(answered(&mut x, t + s(4)), ["E0Q0V1"]);
        // a late answer is never the VM's: its command waits, gets its own answer, and the rest of ours isn't asked any more
        for late in [&["OK\r\n"][..], &["ERROR\r\n"]] {
            let mut x = Exchange::default();
            x.set_up(t);
            answer(&mut x, &["+CFUN: 1\r\n", "OK\r\n"], t);
            assert_eq!(x.next(t).unwrap(), b"ATE0Q0V1\r");
            x.command(b"AT+CIMI\r", true, t);
            assert_eq!(x.next(t + ms(2500)), None);
            assert!(late.iter().all(|l| x.line(l, t + ms(2500)) == Pass::Drop));
            assert_eq!(x.next(t + ms(2500)).unwrap(), b"AT+CIMI\r");
            assert_eq!((x.line("231060123456789\r\n", t + s(3)), x.line("OK\r\n", t + s(3))), (Pass::Keep, Pass::Keep));
            assert_eq!((x.set_up, x.told.plain, x.told.errors), (true, late[0].starts_with("OK"), false));
        }
        // the same for the second and third, and when the VM's stack starts over while it waits
        for n in 1..3 {
            let mut x = Exchange::default();
            x.set_up(t);
            for said in &[&["+CFUN: 1\r\n", "OK\r\n"][..], &["OK\r\n"]][..n] {
                answer(&mut x, said, t);
                assert!(x.next(t).unwrap().starts_with(b"AT"));
            }
            x.command(b"AT+CIMI\r", true, t);
            assert!(!x.restart());
            assert_eq!(x.command(b"AT+CSQ\r", true, t + s(4)), None);
            assert_eq!(x.line("OK\r\n", t + s(5)), Pass::Drop);
            assert_eq!(x.next(t + s(5)).unwrap(), b"AT+CSQ\r");
        }
        // no answer at all: given up on like any other command, and nothing is confirmed
        let mut x = Exchange::default();
        x.set_up(t);
        x.command(b"AT+CSQ\r", true, t);
        assert_eq!(x.next(t + ANSWER - ms(1)), None);
        assert_eq!(x.next(t + ANSWER).unwrap(), b"AT+CSQ\r");
        assert!(x.set_up && !x.told.plain);
    }

    #[test]
    fn answers_from_before_the_port_was_opened() {
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let sms = text("05C8309BFD06");
        for old in [&[][..], &["OK\r\n"], &["OK\r\n", "\r\n", "OK\r\n"], &["ERROR\r\n"], &["OK\r\n", "+CME ERROR: 3\r\n"]] {
            let mut x = Exchange::default();
            x.set_up(t);
            x.command(b"AT+CPIN?\r", true, t);
            for l in old {
                assert_eq!(x.line(l, t), Pass::Drop);
                assert_eq!(x.next(t), None); // ours hasn't been answered
            }
            for (said, next) in [(&["+CFUN: 1\r\n", "\r\n", "OK\r\n"][..], &b"ATE0Q0V1\r"[..]), (&["OK\r\n"], b"AT+CMEE=1\r"), (&["OK\r\n"], b"AT+CPIN?\r")] {
                answer(&mut x, said, t + ms(5));
                assert_eq!(x.next(t + ms(5)).unwrap(), next, "{old:?}");
            }
            // the VM's command gets its own answer, and everything is confirmed
            assert_eq!((x.line("+CPIN: READY\r\n", t + ms(5)), x.line("OK\r\n", t + ms(5))), (Pass::Keep, Pass::Keep));
            send(&mut x, &sms, true, t + ms(5));
            x.restart();
            assert_eq!(answered(&mut x, t + ms(4000)).len(), 3);
        }
        // a modem that doesn't know the question: the VM's command waits a second, not longer
        let mut x = Exchange::default();
        x.set_up(t);
        x.command(b"AT+CPIN?\r", true, t);
        x.line("ERROR\r\n", t);
        assert_eq!(x.next(t + ms(999)), None);
        assert_eq!(x.next(t + SETUP_ANSWER).unwrap(), b"AT+CPIN?\r");
        // a VM's own question is answered by what comes, as ever
        let mut x = Exchange::default();
        x.command(b"AT+CFUN?\r", true, t);
        assert_eq!(x.line("ERROR\r\n", t), Pass::Keep);
        assert!(x.busy.is_none());
    }

    #[test]
    fn a_new_modem_or_holder_starts_from_nothing() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let sms = text("05C8309BFD06");
        let late = |x: &mut Exchange| {
            send(x, &sms, true, t);
            answer(x, &["+CMGS: 7\r\n", "OK\r\n"], t + s(6));
            x.restart();
        };
        // the holder's radio stack alone starting over forgets nothing
        let mut at = At::unbound();
        late(&mut at.exchange);
        at.restart();
        assert_eq!(send(&mut at.exchange, &sms, true, t + s(7)), ESC);
        // the modem restarts (modem_down), or the VM gives it back (release): both close the port
        let mut at = At::unbound();
        at.exchange = set_up(t);
        late(&mut at.exchange);
        at.close_port();
        assert_ne!(send(&mut at.exchange, &sms, true, t + s(7)), ESC);
        at.exchange.restart();
        assert!(answered(&mut at.exchange, t + s(8)).is_empty());
    }

    #[test]
    fn whatever_else_goes_out() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let sms = text("05C8309BFD06");
        let after = |lines: &[&str], took: Duration, cut: bool, again: &str, hal: bool, at: Duration| {
            let mut x = Exchange::default();
            send(&mut x, &sms, hal, t);
            answer(&mut x, lines, t + took);
            if cut {
                x.restart();
            }
            let sent = send(&mut x, again, hal, t + at);
            assert_eq!(sent == ESC, !x.reply.is_empty());
            sent != ESC
        };
        let taken = &["+CMGS: 7\r\n", "OK\r\n"][..];
        assert!(!after(taken, s(6), true, &sms, true, s(20)), "the case itself");
        assert!(after(taken, s(1), true, &sms, true, s(20)), "answered in time: Android knows it, the user wants another");
        assert!(after(taken, s(6), false, &sms, true, s(20)), "the HAL is still connected: it got the answer");
        assert!(after(taken, s(6), true, &sms, true, s(126)), "2 minutes later");
        assert!(after(taken, s(6), true, &sms, false, s(20)), "Android 16's RIL waits for the answer");
        assert!(after(taken, s(6), true, &text("05C8309BFD07"), true, s(20)), "another text");
        assert!(after(taken, s(6), true, &sms.replace("5155", "5156"), true, s(20)), "another number");
        for failed in [&["+CMS ERROR: 500\r\n"][..], &["+CME ERROR: 30\r\n"], &["ERROR\r\n"], &["OK\r\n"], &["+CMGS: 7\r\n", "ERROR\r\n"], &[]] {
            // without any answer the modem is given up on after NETWORK_ANSWER
            let at = if failed.is_empty() { s(160) } else { s(20) };
            assert!(after(failed, s(6), true, &sms, true, at), "{failed:?}");
        }
    }

    #[test]
    fn each_part_of_a_long_sms_for_itself() {
        let (mut x, t, s) = (Exchange::default(), Instant::now(), Duration::from_secs);
        // user data header: reference, 2 parts, number
        let part = |reference: u8, n: u8| format!("00410008815155100000000B050003{reference:02X}02{n:02X}C8309B");
        send(&mut x, &part(9, 1), true, t);
        answer(&mut x, &["+CMGS: 7\r\n", "OK\r\n"], t + s(1));
        send(&mut x, &part(9, 2), true, t + s(1));
        answer(&mut x, &["+CMGS: 8\r\n", "OK\r\n"], t + s(7));
        x.restart();
        // the late one only
        assert_ne!(send(&mut x, &part(9, 1), true, t + s(8)), ESC);
        answer(&mut x, &["+CMGS: 9\r\n", "OK\r\n"], t + s(9));
        assert_eq!(send(&mut x, &part(9, 2), true, t + s(9)), ESC);
        assert_eq!(std::mem::take(&mut x.reply), ["+CMGS: 8", "OK"]);
        answer(&mut x, &["OK\r\n"], t + s(9));
        // sent anew as a whole, with another reference: all of it goes out, or the receiver couldn't put it together
        send(&mut x, &part(10, 1), true, t + s(10));
        answer(&mut x, &["+CMGS: 10\r\n", "OK\r\n"], t + s(16));
        x.restart();
        assert_ne!(send(&mut x, &part(11, 1), true, t + s(17)), ESC);
    }

    #[test]
    fn the_same_sms() {
        let key = |p: &str| sms_key(format!("{p}\x1a").as_bytes());
        let sms = text("05C8309BFD06");
        assert!(key(&sms).is_some());
        assert_eq!(key(&sms), key(&sms.to_lowercase()));
        // another reference, "reject duplicates", a service centre
        assert_eq!(key(&sms), key(&sms.replacen("000100", "000542", 1)));
        assert_eq!(key(&sms), key(&format!("0291F1{}", &sms[2..])));
        for bad in ["", "00", "0001", "zz01000881515510000000", "FF01000881515510000000", "0000000881515510000000", "000100088151551000000"] {
            assert_eq!(key(bad), None, "{bad}");
        }
        assert_eq!(sms_key(sms.as_bytes()), None);
    }

    #[test]
    fn channel_closed() {
        let (mut x, t) = (Exchange::default(), Instant::now());
        for (lines, last) in [(&["\r\n"][..], Pass::Closed), (&["+CCHC\r\n"], Pass::Keep)] {
            x.command(b"AT+CCHC=1\r", true, t);
            for l in lines {
                assert_eq!(x.line(l, t), Pass::Keep);
            }
            assert_eq!(x.line("OK\r\n", t), last);
        }
        x.command(b"AT+CCHC=1\r", true, t);
        assert_eq!((x.line("+CME ERROR: 22\r\n", t), x.line("OK\r\n", t)), (Pass::Keep, Pass::Keep));
    }

    // ------------------------------------------------ a restart of the service

    use std::os::unix::net::{UnixDatagram, UnixStream};

    /// systemd's side of the store.
    struct Systemd {
        socket: UnixDatagram,
        dir: std::path::PathBuf,
        fds: Vec<(String, OwnedFd)>,
    }

    impl Systemd {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("mship-store-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir(&dir).unwrap();
            let socket = UnixDatagram::bind(dir.join("n")).unwrap();
            socket.set_nonblocking(true).unwrap();
            Self { socket, dir, fds: vec![] }
        }

        fn store(&self) -> Store {
            Store::to(&self.dir.join("n"))
        }

        /// Takes what was sent, as systemd does; the names it has then.
        fn names(&mut self) -> Vec<String> {
            loop {
                let (mut text, mut room) = ([0u8; 256], [0u64; 4]);
                let mut iov = libc::iovec { iov_base: text.as_mut_ptr() as *mut _, iov_len: text.len() };
                let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
                (m.msg_iov, m.msg_iovlen, m.msg_control, m.msg_controllen) = (&mut iov, 1, room.as_mut_ptr() as *mut _, 32);
                let n = unsafe { libc::recvmsg(self.socket.as_raw_fd(), &mut m, 0) };
                if n <= 0 {
                    break;
                }
                let t = std::str::from_utf8(&text[..n as usize]).unwrap();
                let name = t.split_once("FDNAME=").unwrap().1.to_string();
                if t.starts_with("FDSTORE=1\n") {
                    let c = unsafe { libc::CMSG_FIRSTHDR(&m) };
                    let fd = unsafe { (libc::CMSG_DATA(c) as *const RawFd).read_unaligned() };
                    self.fds.push((name, unsafe { OwnedFd::from_raw_fd(fd) }));
                } else {
                    assert!(t.starts_with("FDSTOREREMOVE=1\n"));
                    self.fds.retain(|f| f.0 != name);
                }
            }
            let mut names: Vec<String> = self.fds.iter().map(|f| f.0.clone()).filter(|n| n != DATA).collect();
            assert!(self.fds.iter().filter(|f| f.0 == DATA).count() <= 1);
            names.sort_by_key(|n| n != STATE);
            names
        }

        /// The next process. `vms`: whose connections they are, in the order of their names.
        fn restart(&mut self, vms: &[(&str, u32)]) -> At {
            self.names();
            let fds: Vec<_> = self.fds.iter().map(|(n, f)| (n.clone(), f.try_clone().unwrap())).collect();
            let whose: BTreeMap<RawFd, u32> = fds.iter().filter_map(|(n, f)| Some((f.as_raw_fd(), vms.iter().find(|v| v.0 == n)?.1))).collect();
            let mut at = At::unbound();
            at.restore(self.store(), fds, |fd| whose.get(&fd).copied().filter(|_| store::up(fd)));
            at
        }
    }

    impl Drop for Systemd {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Android 17's radio HAL, set up, at the VM's end of its connection.
    fn hal(at: &mut At, cid: u32) -> UnixStream {
        let (vm, here) = UnixStream::pair().unwrap();
        here.set_nonblocking(true).unwrap();
        vm.set_nonblocking(true).unwrap();
        at.guests.insert(cid, Guest::new(unsafe { vsock::VsockStream::from_raw_fd(here.into_raw_fd()) }));
        (&vm).write_all(b"AT+CEREG=2\r").unwrap();
        at.read_guest(cid);
        at.flush();
        vm
    }

    fn said(mut vm: &UnixStream) -> String {
        let mut b = [0u8; 4096];
        match vm.read(&mut b) {
            Ok(0) => "(closed)".into(),
            Ok(n) => String::from_utf8_lossy(&b[..n]).into(),
            Err(_) => String::new(),
        }
    }

    const FAILED: &str = "+CME ERROR: 4\r";

    #[test]
    fn a_restart_keeps_the_radio() {
        let mut sd = Systemd::new("keeps");
        let mut at = sd.restart(&[]);
        let vm = hal(&mut at, 3);
        at.lend(3);
        at.flush();
        assert_eq!(sd.names(), ["state", "radio-0"]);
        drop(at); // killed: nothing is said
        for _ in 0..3 {
            let mut at = sd.restart(&[("radio-0", 3)]);
            assert_eq!(said(&vm), ""); // nothing was open
            // it waits for the modem, and isn't told "no SIM" meanwhile
            (&vm).write_all(b"AT+CPIN?\r").unwrap();
            assert!(at.guest_fds().is_empty() && at.backlog());
            at.lend(3);
            assert!(at.renew(3) && at.guest_fds().len() == 1 && !at.backlog());
            assert_eq!(at.read_guest(3), [b"AT+CPIN?\r"]);
            assert!(at.tell(3, &["+CPIN: READY".into(), "OK".into()]));
            assert_eq!(said(&vm), "+CPIN: READY\rOK\r");
            at.flush();
            assert_eq!(sd.names().len(), 2);
        }
        // the VM closes its connection: forgotten
        let mut at = sd.restart(&[("radio-0", 3)]);
        at.lend(3);
        drop(vm);
        at.read_guest(3);
        at.flush();
        assert_eq!(sd.names(), ["state"]);
        // the next one has a name of its own
        let _vm = hal(&mut at, 3);
        assert_eq!(sd.names(), ["state", "radio-1"]);
    }

    #[test]
    fn what_was_open_gets_an_error() {
        // (what the HAL asked, what of it reached the modem, error): the modem's turn, one behind it, nothing to wait for
        for (asks, open) in [(&["AT+CIMI\r"][..], true), (&["ATH\r", "AT+CIMI\r"], true), (&["ATH\r"], false), (&["AT+CIM"], true), (&[], false)] {
            let mut sd = Systemd::new("open");
            let mut at = sd.restart(&[]);
            at.port = Some(std::fs::File::create("/dev/null").unwrap());
            let vm = hal(&mut at, 3);
            at.lend(3);
            for c in asks {
                (&vm).write_all(c.as_bytes()).unwrap();
                for u in at.read_guest(3) {
                    assert!(at.command(&u, true));
                }
            }
            at.flush();
            drop(at);
            let mut at = sd.restart(&[("radio-0", 3)]);
            assert_eq!(said(&vm), if open { FAILED } else { "" }, "{asks:?}");
            // once: not again when the service restarts again
            at.flush();
            drop(at);
            sd.restart(&[("radio-0", 3)]);
            assert_eq!(said(&vm), "", "{asks:?}");
        }
        // killed between reading a command and passing it on
        let mut sd = Systemd::new("open");
        let mut at = sd.restart(&[]);
        let vm = hal(&mut at, 3);
        at.lend(3);
        (&vm).write_all(b"AT+CIMI\r").unwrap();
        at.read_guest(3);
        drop(at);
        sd.restart(&[("radio-0", 3)]);
        assert_eq!(said(&vm), FAILED);
    }

    #[test]
    fn an_sms_open_at_the_restart() {
        // its PDU comes after the restart, in two parts, or never: one error, and the next command is a command
        for pdu in [&["00010008815155", "10000000\x1a", "\rAT+CSQ\r"][..], &["AT+CSQ\r"]] {
            let mut sd = Systemd::new("sms");
            let mut at = sd.restart(&[]);
            at.port = Some(std::fs::File::create("/dev/null").unwrap());
            let vm = hal(&mut at, 3);
            at.lend(3);
            (&vm).write_all(b"AT+CMGS=18\r").unwrap();
            let u = at.read_guest(3).remove(0);
            assert!(at.command(&u, true));
            drop(at);
            let mut at = sd.restart(&[("radio-0", 3)]);
            assert_eq!(said(&vm), FAILED);
            assert!(at.prompt); // the modem gets ESC before anything else
            at.lend(3);
            let mut units = vec![];
            for p in pdu {
                (&vm).write_all(p.as_bytes()).unwrap();
                units.extend(at.read_guest(3));
            }
            assert_eq!(units, [b"AT+CSQ\r"], "{pdu:?}");
            assert_eq!(said(&vm), "");
        }
    }

    #[test]
    fn a_connection_never_changes_hands() {
        // lent to another VM after the restart: each has its own connection, and the old holder's slot is empty
        let mut sd = Systemd::new("hands");
        let mut at = sd.restart(&[]);
        let (a, b) = (hal(&mut at, 3), hal(&mut at, 4));
        at.lend(3);
        at.remember("calls of 3");
        at.flush();
        drop(at);
        let mut at = sd.restart(&[("radio-0", 3), ("radio-1", 4)]);
        assert_eq!(at.lend(4), None); // nor its data calls
        at.renew(4);
        at.tell_holder(&["RING".into()]);
        at.flush();
        assert_eq!((said(&a), said(&b)), (crate::radio::gone().join("\r") + "\r", "RING\r".into()));
        assert_eq!((sd.names().len(), at.owner), (3, Some(4)));
        // the old holder gets it back: it is still connected, and the other one hears nothing of it
        at.owner = None;
        at.lend(3);
        assert!(at.renew(3) && at.tell_holder(&["RING".into()]));
        assert_eq!((said(&a), said(&b)), ("RING\r".into(), String::new()));
        at.owner = None;
        at.lend(4);
        at.flush();
        drop(at);
        drop(a);
        // the VM has gone meanwhile; another one that gets the modem, even with its CID, has to connect itself
        drop(b);
        let mut at = sd.restart(&[("radio-0", 3), ("radio-1", 4)]);
        assert!(at.guests.is_empty());
        at.lend(4);
        assert!(!at.tell_holder(&["RING".into()]) && !at.renew(4));
        at.flush();
        assert_eq!(sd.names(), ["state"]);
        // no vsock connection, or a name that isn't ours
        for name in ["radio-7", "radio-x", "stored", ""] {
            let mut sd = Systemd::new("odd");
            sd.fds.push((name.into(), std::fs::File::open("/dev/null").unwrap().into()));
            let mut at = sd.restart(&[]);
            at.flush();
            assert!(at.guests.is_empty());
            assert_eq!(sd.names(), ["state"], "{name}");
        }
    }

    #[test]
    fn nobody_lends_it_again() {
        let mut sd = Systemd::new("nobody");
        let mut at = sd.restart(&[]);
        let vm = hal(&mut at, 3);
        at.lend(3);
        at.flush();
        drop(at);
        let mut at = sd.restart(&[("radio-0", 3)]);
        at.hold = Some(Instant::now());
        at.flush();
        assert!(said(&vm).starts_with("+CFUN: 0\r") && at.guest_fds().len() == 1 && !at.backlog());
        // two connections of one VM: the later one
        let (old, new) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        for order in [[0, 1], [1, 0]] {
            let mut at = At::unbound();
            let fds = [("radio-9", &old.0), ("radio-10", &new.0)];
            let fds = order.map(|i| (fds[i].0.to_string(), OwnedFd::from(fds[i].1.try_clone().unwrap())));
            at.restore(Store::default(), fds.into(), |_| Some(3));
            at.tell(3, &["RING".into()]);
            new.1.set_nonblocking(true).unwrap();
            assert_eq!((said(&new.1).as_str(), at.number), ("RING\r", 11));
        }
    }

    #[test]
    fn without_a_store_all_is_as_before() {
        let mut at = At::unbound();
        at.restore(Store::default(), vec![], |_| None);
        let vm = hal(&mut at, 3);
        at.lend(3);
        at.flush();
        assert!(at.state.is_none() && at.kept.is_empty() && at.hold.is_none() && at.tell_holder(&["RING".into()]));
        assert_eq!(said(&vm), "RING\r");
        // it breaks: the connection stays as it is
        at.store = Store::to(std::path::Path::new("/nonexistent/n"));
        at.flush();
        assert!(!at.store.there() && at.tell_holder(&["RING".into()]));
        // what it kept can't be read
        let mut sd = Systemd::new("unreadable");
        for bad in ["", "x", "0000000003 1", "-000000003 1 0", "00000000031110"] {
            let f = unsafe { std::fs::File::from_raw_fd(libc::memfd_create(c"t".as_ptr(), 0)) };
            f.write_all_at(bad.as_bytes(), 0).unwrap();
            sd.fds = vec![("state".into(), f.into())];
            let mut at = sd.restart(&[]);
            at.flush();
            assert!(at.hold.is_none() && at.before.is_none());
            assert_eq!(sd.names(), ["state"]);
        }
        // Android 16's RIL connects again by itself: nothing to keep
        let mut at = sd.restart(&[]);
        let (vm, here) = UnixStream::pair().unwrap();
        here.set_nonblocking(true).unwrap();
        at.guests.insert(5, Guest::new(unsafe { vsock::VsockStream::from_raw_fd(here.into_raw_fd()) }));
        (&vm).write_all(b"AT+CREG=2\r").unwrap();
        at.read_guest(5);
        at.flush();
        assert_eq!(sd.names(), ["state"]);
    }

    #[test]
    fn data_calls_outlive_a_restart() {
        let mut sd = Systemd::new("data");
        let mut at = sd.restart(&[]);
        let vm = hal(&mut at, 3);
        assert_eq!(at.lend(3), None);
        at.remember("[1, 2, 3]");
        at.remember("[1]");
        at.flush();
        drop(at);
        // killed twice before the modem is lent again; nothing said meanwhile replaces it
        for _ in 0..2 {
            let mut at = sd.restart(&[("radio-0", 3)]);
            at.remember("");
            at.flush();
        }
        let mut at = sd.restart(&[("radio-0", 3)]);
        assert_eq!(at.lend(3).as_deref(), Some("[1]"));
        at.remember("");
        at.flush();
        drop(at);
        assert_eq!(sd.restart(&[("radio-0", 3)]).lend(3), None);
        // the VM has gone: its calls with it
        let mut at = sd.restart(&[("radio-0", 3)]);
        at.lend(3);
        at.remember("[1]");
        at.flush();
        drop(at);
        // or it goes after the restart, before the modem is lent
        let mut at = sd.restart(&[("radio-0", 3)]);
        at.guests.clear();
        assert_eq!(at.lend(3), None);
        drop((at, vm));
        assert_eq!(sd.restart(&[("radio-0", 3)]).lend(3), None);
    }

    #[test]
    fn a_missing_radio_is_said_once() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let mut at = At::unbound();
        at.look_for_radio(t);
        assert!(at.missing.is_none()); // not lent
        at.lend(3);
        at.look_for_radio(t);
        at.look_for_radio(t + s(59));
        assert!(!at.missed);
        at.look_for_radio(t + s(60));
        assert!(at.missed);
        // connected: over, and the next time is another one
        let _vm = hal(&mut at, 3);
        at.look_for_radio(t + s(61));
        assert!(!at.missed && at.missing.is_none());
        at.guests.clear();
        at.look_for_radio(t + s(100));
        at.look_for_radio(t + s(159));
        assert!(!at.missed);
    }

    #[test]
    fn flight_mode_is_known_from_the_modem() {
        let t = Instant::now();
        for (said, off) in [("+CFUN: 4\r\n", true), ("+CFUN: 1\r\n", false)] {
            let mut at = At::unbound();
            at.exchange.set_up(t);
            answer(&mut at.exchange, &[said, "OK\r\n"], t);
            assert_eq!(at.off(), off);
            at.exchange.command(b"AT+CFUN=1\r", true, t);
            answer(&mut at.exchange, &["OK\r\n", "OK\r\n", "OK\r\n"], t);
            while at.exchange.next(t).is_some() {
                answer(&mut at.exchange, &["OK\r\n"], t);
            }
            assert!(!at.off()); // switched on since
        }
    }

    /// A port whose modem is the test: what it says, and what it was told.
    fn port(at: &mut At) -> UnixStream {
        let (modem, here) = UnixStream::pair().unwrap();
        here.set_nonblocking(true).unwrap();
        modem.set_nonblocking(true).unwrap();
        at.port = Some(unsafe { std::fs::File::from_raw_fd(here.into_raw_fd()) });
        modem
    }

    fn asks(at: &mut At, mut vm: &UnixStream, c: &str) {
        vm.write_all(c.as_bytes()).unwrap();
        for u in at.read_guest(3) {
            at.command(&u, true);
        }
        at.flush();
    }

    /// The modem has been silent for so long.
    fn later(at: &mut At, by: Duration) {
        let b = at.exchange.busy.as_mut().unwrap();
        (b.since, b.until) = (b.since - by, b.until - by);
    }

    #[test]
    fn a_silent_port_never_blocks() {
        let mut sd = Systemd::new("silent");
        let mut at = sd.restart(&[]);
        let _modem = port(&mut at);
        let t = Instant::now();
        // as after a write that had to block
        blocking(at.port.as_ref().unwrap(), || ());
        at.read_modem(|_| true);
        assert!(at.port.is_some());
        // "end all calls" while one is up: reads the port between its rounds
        let call = crate::hangup::Call { id: 1, state: 3, out: false };
        let calls = std::cell::RefCell::new(vec![call]);
        let r = crate::hangup::end_all(&mut || Ok(calls.borrow().clone()), &|| false, &mut |_| Ok(calls.borrow_mut().clear()), &mut || at.read_modem(|_| true));
        assert_eq!(r, Ok(1));
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_write_that_blocks_holds_up_nothing() {
        let mut sd = Systemd::new("writer");
        let mut at = sd.restart(&[]);
        let modem = port(&mut at);
        let vm = hal(&mut at, 3);
        at.lend(3);
        // a pipe that is full stands for a channel without a buffer
        let mut p = [0; 2];
        assert_eq!(unsafe { libc::pipe(p.as_mut_ptr()) }, 0);
        let [mut out, full] = p.map(|f| unsafe { std::fs::File::from_raw_fd(f) });
        let size = unsafe { libc::fcntl(full.as_raw_fd(), libc::F_GETPIPE_SZ) } as usize;
        (&full).write_all(&vec![b'x'; size]).unwrap();
        at.writer = Some(Writer::on(full));
        at.writer.as_ref().unwrap().write(b"AT+CFUN?\r");
        let t = Instant::now();
        asks(&mut at, &vm, "AT+CIMI\r");
        (&modem).write_all(b"\r\n+CUSD: 2\r\n").unwrap();
        at.read_modem(|_| true);
        at.flush();
        assert_eq!(said(&vm), "+CUSD: 2\r");
        assert!(at.port_fd().is_none() && at.backlog() && at.open_port()); // not polled, and looked at soon
        assert!(t.elapsed() < Duration::from_secs(1));
        // it has room again: both, in their order
        let mut b = vec![0; size + 17];
        out.read_exact(&mut b).unwrap();
        assert_eq!(&b[size..], b"AT+CFUN?\rAT+CIMI\r");
        while at.writes() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(at.port_fd().is_some());
        // and it breaks: the one who waits hears of it
        drop(out);
        at.writer.as_ref().unwrap().write(b"AT\r");
        while at.writer.as_ref().is_some_and(|w| w.failed().is_none()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        at.flush();
        assert!(at.port.is_none() && at.writer.is_none() && at.closing.is_none());
        assert_eq!(said(&vm), FAILED);
    }

    /// A writer that is in its first write, and what comes out of it: after so many bytes.
    fn stuck(first: &[u8]) -> (Writer, UnixStream, usize) {
        let (out, full) = UnixStream::pair().unwrap();
        full.set_nonblocking(true).unwrap();
        let mut n = 0;
        while let Ok(k) = (&full).write(&[b'x'; 4096]) {
            n += k;
        }
        full.set_nonblocking(false).unwrap();
        let w = Writer::on(unsafe { std::fs::File::from_raw_fd(full.into_raw_fd()) });
        w.write(first);
        while !w.lock().now {
            std::thread::sleep(Duration::from_millis(1));
        }
        (w, out, n)
    }

    #[test]
    fn a_port_closed_during_a_write() {
        // (the modem gets last, what it gets): the VM's commands that hadn't begun never go out; a hang-up and the radio do
        for (last, gets) in [(&[][..], &b"AT+CIMI\r"[..]), (&[&b"AT+CHUP\r"[..], b"AT+CFUN=1\r"], b"AT+CIMI\rAT+CHUP\rAT+CFUN=1\r")] {
            let mut sd = Systemd::new("closed");
            let mut at = sd.restart(&[]);
            let mut modem = port(&mut at);
            let (w, mut out, n) = stuck(b"AT+CIMI\r");
            at.writer = Some(w);
            assert!(at.is_open() && at.port_fd().is_none());
            at.send_modem(b"ATA\r");
            at.close_after(last);
            assert!(!at.is_open() && at.closing.is_some() && at.backlog());
            assert!(!at.open_port() && at.closing.is_some());
            let mut b = vec![];
            out.read_to_end(&mut b).unwrap();
            assert_eq!(&b[n..], gets);
            // free once both are closed
            while at.closes() {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(modem.read(&mut [0; 8]).unwrap(), 0);
        }
    }

    #[test]
    fn a_port_written_but_not_closed_yet() {
        let mut sd = Systemd::new("written");
        let mut at = sd.restart(&[]);
        at.closing = Some(Writer(Default::default()));
        assert!(!at.closing.as_ref().unwrap().busy() && at.backlog());
        assert!(!at.open_port() && at.closing.is_some());
        at.closing.as_ref().unwrap().lock().done = true;
        assert!(!at.backlog());
        at.open_port();
        assert!(at.closing.is_none());
    }

    #[test]
    fn a_port_closed_with_an_idle_writer() {
        let mut sd = Systemd::new("idle");
        let mut at = sd.restart(&[]);
        let mut modem = port(&mut at);
        let (mut out, here) = UnixStream::pair().unwrap();
        at.writer = Some(Writer::on(unsafe { std::fs::File::from_raw_fd(here.into_raw_fd()) }));
        at.close_port();
        // at once: whoever opens it next finds it closed
        out.set_nonblocking(true).unwrap();
        assert!(at.closing.is_none());
        assert_eq!((out.read(&mut [0; 8]).unwrap(), modem.read(&mut [0; 8]).unwrap()), (0, 0));
    }

    #[test]
    fn a_call_that_ended_while_the_port_is_silent() {
        // the modem says nothing, half a list, half a line
        for half in ["", "\r\n+CLCC: 2,1,0,0,0,\"\",128\r\n", "\r\n+CLCC: 2,1,0"] {
            let mut sd = Systemd::new("ended");
            let mut at = sd.restart(&[]);
            let modem = port(&mut at);
            let vm = hal(&mut at, 3);
            at.lend(3);
            asks(&mut at, &vm, "AT+CLCC\r");
            (&modem).write_all(half.as_bytes()).unwrap();
            at.read_modem(crate::radio::modem_line);
            at.flush();
            assert_eq!(said(&vm), "", "{half:?}");
            assert!(at.list_waits().is_some());
            at.no_calls();
            at.flush();
            assert_eq!(said(&vm), "OK\r", "{half:?}");
            assert!(at.list_waits().is_none() && at.listed().is_empty());
            // it asks again: behind the one that is still open
            later(&mut at, LIST_WAITS);
            asks(&mut at, &vm, "AT+CLCC\r");
            assert!(at.list_waits().is_some_and(|t| Instant::now() >= t + LIST_WAITS));
            at.no_calls();
            at.flush();
            assert_eq!(said(&vm), "OK\r");
            // the modem's own answer, late, is nobody's; the next command gets its own
            asks(&mut at, &vm, "AT+CIMI\r");
            (&modem).write_all(b"\r\nOK\r\n").unwrap();
            at.read_modem(crate::radio::modem_line);
            (&modem).write_all(b"\r\n001010\r\n\r\nOK\r\n").unwrap();
            at.read_modem(crate::radio::modem_line);
            at.flush();
            assert_eq!(said(&vm), "001010\rOK\r", "{half:?}");
        }
    }

    #[test]
    fn a_call_that_ends_during_another_command() {
        let mut sd = Systemd::new("during");
        let mut at = sd.restart(&[]);
        let modem = port(&mut at);
        let vm = hal(&mut at, 3);
        at.lend(3);
        // ATA: nobody gets its answer, and the question for the calls waits behind it
        asks(&mut at, &vm, "ATA\r");
        asks(&mut at, &vm, "AT+CLCC\r");
        assert!(at.list_waits().is_some());
        // the modem answers after all: its own list counts, in one piece
        (&modem).write_all(b"\r\nOK\r\n").unwrap();
        at.read_modem(crate::radio::modem_line);
        (&modem).write_all(b"\r\n+CLCC: 2,1,0,0,0,\"\",128\r\n").unwrap();
        at.read_modem(crate::radio::modem_line);
        at.flush();
        assert_eq!(said(&vm), "");
        (&modem).write_all(b"\r\nOK\r\n").unwrap();
        at.read_modem(crate::radio::modem_line);
        at.flush();
        assert_eq!(said(&vm), "+CLCC: 2,1,0,0,0,,128\rOK\r");
        // a command the VM waits for: the list isn't asked for before it
        asks(&mut at, &vm, "AT+CIMI\r");
        assert!(at.list_waits().is_none());
    }

    #[test]
    fn a_new_connection_while_the_port_is_silent() {
        let mut sd = Systemd::new("anew");
        let mut at = sd.restart(&[]);
        let _modem = port(&mut at);
        let vm = hal(&mut at, 3);
        at.lend(3);
        (at.exchange.told.plain, at.exchange.told.errors, at.exchange.told.on) = (true, true, true);
        asks(&mut at, &vm, "AT+CLCC\r");
        later(&mut at, LIST_WAITS);
        at.restart(); // as when it connects anew
        for (c, a) in [("AT+CFUN?\r", "+CFUN: 1\rOK\r"), ("ATE0Q0V1\r", "OK\r"), ("AT+CMEE=1\r", "OK\r")] {
            asks(&mut at, &vm, c);
            assert_eq!(said(&vm), a, "{c}");
        }
        asks(&mut at, &vm, "AT+CLCC\r");
        assert!(at.list_waits().is_some());
    }
}
