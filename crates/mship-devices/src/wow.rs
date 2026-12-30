//! Wi-Fi for a VM that sleeps (docs/contracts/mship.wifi-1.md, "Asleep"): which frames wake it, the same choice told to
//! the radio (WoWLAN patterns), the frames that wait for it, and the packet sockets that see and deliver them.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

use crate::netlink::{nla, nla_flag, nla_nest, nla_u32};

/// at most so many frames wait ...
pub const QUEUE_FRAMES: usize = 64;
/// ... none longer than this (ms), except the one that woke
pub const QUEUE_MS: u64 = 10_000;
/// IPv6 addresses of a VM that are remembered (Android: link-local, stable, a few temporary ones)
const MAX_V6: usize = 8;

const ETH_HLEN: usize = 14;
const ARP: u16 = 0x0806;
const IPV6: u16 = 0x86dd;
const ICMPV6: u8 = 58;
const NEIGHBOUR_SOLICIT: u8 = 135;
const NEIGHBOUR_ADVERT: u8 = 136;

fn u16_at(f: &[u8], at: usize) -> Option<u16> {
    f.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

/// The IP addresses a VM uses on its band, learned from its own ARP and neighbour discovery.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Addresses {
    pub v4: Option<[u8; 4]>,
    pub v6: VecDeque<[u8; 16]>,
}

impl Addresses {
    /// A frame the VM sent. true: something new.
    pub fn learn(&mut self, f: &[u8]) -> bool {
        match u16_at(f, 12) {
            Some(ARP) => {
                let Some(ip) = f.get(28..32).and_then(|b| <[u8; 4]>::try_from(b).ok()) else { return false };
                // a probe (sender 0.0.0.0) isn't an address yet
                if ip == [0; 4] || self.v4 == Some(ip) {
                    return false;
                }
                self.v4 = Some(ip);
                true
            }
            Some(IPV6) if f.get(20) == Some(&ICMPV6) => {
                let at = |n: usize| f.get(n..n + 16).and_then(|b| <[u8; 16]>::try_from(b).ok());
                let ip = match (f.get(54), at(22), at(62)) {
                    // checking its new address (sender ::), or announcing one: the target
                    (Some(&NEIGHBOUR_SOLICIT), Some(src), target) if src == [0; 16] => target,
                    (Some(&NEIGHBOUR_ADVERT), _, target) => target,
                    (Some(&NEIGHBOUR_SOLICIT), src, _) => src,
                    _ => None,
                };
                let Some(ip) = ip.filter(|i| *i != [0; 16] && i[0] != 0xff) else { return false };
                let new = !self.v6.contains(&ip);
                self.v6.retain(|x| *x != ip); // the latest last
                self.v6.push_back(ip);
                if self.v6.len() > MAX_V6 {
                    self.v6.pop_front();
                }
                new
            }
            _ => false,
        }
    }
}

/// Does this frame of the air wake the VM with this station address? For it alone: its own address, or a question for
/// its IP address that only it can answer.
pub fn wakes(f: &[u8], mac: &[u8; 6], ip: &Addresses) -> bool {
    if f.len() < ETH_HLEN {
        return false;
    }
    if f[..6] == *mac {
        return true;
    }
    match u16_at(f, 12) {
        Some(ARP) => u16_at(f, 20) == Some(1) && ip.v4.is_some_and(|a| f.get(38..42) == Some(&a[..])),
        Some(IPV6) => {
            f.get(20) == Some(&ICMPV6) && f.get(54) == Some(&NEIGHBOUR_SOLICIT)
                && f.get(62..78).is_some_and(|t| ip.v6.iter().any(|a| a[..] == *t))
        }
        _ => false,
    }
}

/// What kind of frame it is, for the log: no addresses, no content.
pub fn kind(f: &[u8]) -> &'static str {
    let ip = |p: Option<&u8>| match p {
        Some(1) | Some(&ICMPV6) => "ICMP",
        Some(6) => "TCP",
        Some(17) => "UDP",
        _ => "IP",
    };
    match u16_at(f, 12) {
        Some(ARP) => "ARP",
        Some(0x0800) => ip(f.get(23)),
        Some(IPV6) => ip(f.get(20)),
        Some(0x888e) => "EAPOL",
        _ => "a frame",
    }
}

/// One WoWLAN pattern over an Ethernet frame from its first byte: the bytes, and which of them count.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub bytes: Vec<u8>,
    pub care: Vec<bool>,
}

impl Pattern {
    fn new(parts: &[(usize, &[u8])]) -> Self {
        let n = parts.iter().map(|(at, b)| at + b.len()).max().unwrap_or(0);
        let mut p = Self { bytes: vec![0; n], care: vec![false; n] };
        for (at, b) in parts {
            p.bytes[*at..at + b.len()].copy_from_slice(b);
            p.care[*at..at + b.len()].fill(true);
        }
        p
    }

    pub fn matches(&self, f: &[u8]) -> bool {
        f.len() >= self.bytes.len() && self.care.iter().zip(&self.bytes).zip(f).all(|((c, b), x)| !c || b == x)
    }

    /// NL80211_PKTPAT_*: one bit per byte, the lowest first
    fn attr(&self, i: usize) -> Vec<u8> {
        let mut mask = vec![0u8; self.care.len().div_ceil(8)];
        for (n, _) in self.care.iter().enumerate().filter(|(_, c)| **c) {
            mask[n / 8] |= 1 << (n % 8);
        }
        nla_nest(i as u16 + 1, [nla(PKTPAT_MASK, &mask), nla(PKTPAT_PATTERN, &self.bytes), nla_u32(PKTPAT_OFFSET, 0)])
    }
}

/// What [`wakes`] says, for the radio.
pub fn patterns(mac: &[u8; 6], ip: &Addresses) -> Vec<Pattern> {
    let mut p = vec![Pattern::new(&[(0, mac)])];
    if let Some(a) = ip.v4 {
        p.push(Pattern::new(&[(0, &[0xff; 6]), (12, &ARP.to_be_bytes()), (20, &[0, 1]), (38, &a)]));
    }
    for a in &ip.v6 {
        // sent to the address's solicited-node group
        p.push(Pattern::new(&[(0, &[0x33, 0x33, 0xff, a[13], a[14], a[15]]), (12, &IPV6.to_be_bytes()), (20, &[ICMPV6]), (54, &[NEIGHBOUR_SOLICIT]), (62, a)]));
    }
    p
}

pub const CMD_SET_WOWLAN: u8 = 74;
pub const ATTR_WOWLAN_TRIGGERS: u16 = 117;
const TRIG_DISCONNECT: u16 = 2;
const TRIG_PKT_PATTERN: u16 = 4;
const PKTPAT_MASK: u16 = 1;
const PKTPAT_PATTERN: u16 = 2;
const PKTPAT_OFFSET: u16 = 3;

/// The triggers of NL80211_CMD_SET_WOWLAN: these frames, and the end of the connection. None: no wake, so the kernel
/// disconnects and switches the radio off in the phone's suspend.
pub fn triggers(p: &[Pattern]) -> Vec<u8> {
    if p.is_empty() {
        return vec![];
    }
    nla_nest(ATTR_WOWLAN_TRIGGERS, [nla_flag(TRIG_DISCONNECT), nla_nest(TRIG_PKT_PATTERN, p.iter().enumerate().map(|(i, p)| p.attr(i)))])
}

/// How many patterns the radio takes (`iw phy <phy> info`); 0: it doesn't wake for frames.
pub fn max_patterns(phy_info: &str) -> usize {
    phy_info.lines().find_map(|l| l.trim().strip_prefix("* wake up on pattern match, up to ")?.split_whitespace().next()?.parse().ok()).unwrap_or(0)
}

/// Frames that wait for a sleeping VM: (arrival in ms, frame).
#[derive(Debug, Default)]
pub struct Queue {
    first: Option<(u64, Vec<u8>)>,
    rest: VecDeque<(u64, Vec<u8>)>,
}

impl Queue {
    pub fn push(&mut self, at: u64, f: Vec<u8>) {
        if self.first.is_none() {
            self.first = Some((at, f));
            return;
        }
        self.expire(at);
        if self.rest.len() + 1 >= QUEUE_FRAMES {
            self.rest.pop_front();
        }
        self.rest.push_back((at, f));
    }

    fn expire(&mut self, now: u64) {
        while self.rest.front().is_some_and(|(t, _)| t + QUEUE_MS < now) {
            self.rest.pop_front();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_none()
    }

    /// All that still counts, in order; it is empty after.
    pub fn take(&mut self, now: u64) -> Vec<Vec<u8>> {
        self.expire(now);
        self.first.take().into_iter().chain(self.rest.drain(..)).map(|(_, f)| f).collect()
    }
}

/// What a VM does, as far as its traffic is concerned (mothershipd's power table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Doze {
    #[default]
    Awake,
    /// its screen is off: it may suspend at any moment
    Dark,
    /// suspended (since then, ms since 1970)
    Asleep(u64),
}

/// A frame this shortly before its VM suspended (ms): the guest's driver stays awake longer than this after each frame
/// it gets (rx_hold_ms), so the guest didn't see it.
const UNSEEN: u64 = 300;
/// a VM that still sleeps this long after it was asked for (ms): asked for again at the next frame
const ASK_AGAIN: u64 = 2000;

/// One VM's sleep: when to hold its frames, when to ask for it. Times in ms since 1970.
#[derive(Debug, Default)]
pub struct Sleeper {
    doze: Doze,
    /// how often it has slept (mothershipd's count)
    sleeps: u64,
    /// the last frame for it while its screen was off
    last: u64,
    asked: Option<u64>,
    pub queue: Queue,
}

/// What a change of a VM's state asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Turn {
    /// its frames are held from now on, or go to it again (with those that waited)
    pub hold: Option<bool>,
    /// wake it: why
    pub ask: Option<&'static str>,
}

impl Sleeper {
    /// A VM that runs and has slept so often.
    pub fn new(sleeps: u64) -> Self {
        Self { sleeps, ..Self::default() }
    }

    pub fn doze(&self) -> Doze {
        self.doze
    }

    fn ask(&mut self, now: u64) -> bool {
        if self.asked.is_some_and(|t| now < t + ASK_AGAIN) {
            return false;
        }
        self.asked = Some(now);
        true
    }

    /// A frame for it. true: ask for it to be woken.
    pub fn frame(&mut self, now: u64, f: Vec<u8>) -> bool {
        match self.doze {
            Doze::Awake => false,
            Doze::Dark => {
                self.last = now; // it went to the VM; whether it saw it shows when it suspends
                false
            }
            Doze::Asleep(_) => {
                self.queue.push(now, f);
                self.ask(now)
            }
        }
    }

    /// Its connection ended. true: ask for it to be woken.
    pub fn lost(&mut self, now: u64) -> bool {
        self.doze != Doze::Awake && self.ask(now)
    }

    pub fn turn(&mut self, doze: Doze, sleeps: u64, now: u64) -> Turn {
        let again = std::mem::replace(&mut self.sleeps, sleeps) != sleeps;
        let was = std::mem::replace(&mut self.doze, doze);
        let mut t = Turn::default();
        match (was, doze) {
            // it ran in between and sleeps again, maybe with frames still here
            (Doze::Asleep(_), Doze::Asleep(_)) if again => {
                self.asked = None;
                if !self.queue.is_empty() && self.ask(now) {
                    t.ask = Some("a frame that waited");
                }
            }
            (Doze::Asleep(_), Doze::Asleep(_)) => {}
            (_, Doze::Asleep(since)) => {
                self.asked = None;
                t.hold = Some(true);
                if self.last + UNSEEN >= since && self.ask(now) {
                    t.ask = Some("a frame as it fell asleep");
                }
            }
            (Doze::Asleep(_), _) => {
                self.asked = None;
                self.last = 0;
                t.hold = Some(false);
            }
            _ => {}
        }
        t
    }
}

/// A frame for a VM ends the suspend that is about to start: between the freezing of all programs and the moment the
/// radio watches for itself, nothing looks at frames. The kernel does this for every wake-up event once it was told
/// the count of them (/sys/power/wakeup_count); the bridge's socket makes a frame one (EPOLLWAKEUP). A phone that ends
/// suspend after suspend this way sleeps without it once: it must not stay awake for good.
pub struct Suspend {
    count: PathBuf,
    /// ms suspended since boot, as the current suspend began
    before: Option<u64>,
    /// suspends in a row that ended before the phone slept
    aborted: u32,
}

/// So many suspends may end that way in a row (mothershipd tries again a second after each).
const ABORTS: u32 = 3;

fn suspended_ms() -> u64 {
    let ms = |clock| {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(clock, &mut t) };
        t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
    };
    ms(libc::CLOCK_BOOTTIME).saturating_sub(ms(libc::CLOCK_MONOTONIC))
}

impl Default for Suspend {
    fn default() -> Self {
        Self { count: "/sys/power/wakeup_count".into(), before: None, aborted: 0 }
    }
}

impl Suspend {
    /// The last thing before the suspend. Says why it happens without this.
    pub fn begins(&mut self) -> Option<String> {
        self.before = None;
        if self.aborted >= ABORTS {
            self.aborted = 0;
            return Some(format!("{ABORTS} suspends in a row were ended by something: not this one"));
        }
        // the count can be read only once no event is being handled
        let (tx, rx) = std::sync::mpsc::channel();
        let count = self.count.clone();
        std::thread::spawn(move || tx.send(std::fs::read_to_string(count)));
        let r = match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(r) => r.and_then(|n| std::fs::write(&self.count, n.trim())).map_err(|e| e.to_string()),
            Err(_) => Err("wake-up events are being handled".into()),
        };
        match r {
            Ok(()) => self.before = Some(suspended_ms()),
            Err(e) => return Some(format!("a frame of the next moments may wait for the next wake: {e}")),
        }
        None
    }

    pub fn ended(&mut self) {
        if let Some(before) = self.before.take() {
            self.count_it(suspended_ms().saturating_sub(before));
        }
    }

    fn count_it(&mut self, slept: u64) {
        self.aborted = if slept > 20 { 0 } else { self.aborted + 1 };
    }
}

// ---------------------------------------------------------------- packet sockets
/// An epoll of these sockets, numbered 1, 2, 4...; true: its frames are wake-up events until they were looked at
/// (see [`Suspend`]).
pub fn watch(fds: &[(i32, bool)]) -> std::io::Result<OwnedFd> {
    let all = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if all < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let all = unsafe { OwnedFd::from_raw_fd(all) };
    for (i, (fd, wakes)) in fds.iter().enumerate() {
        let flags = libc::EPOLLIN | if *wakes { libc::EPOLLWAKEUP } else { 0 };
        let mut e = libc::epoll_event { events: flags as u32, u64: 1 << i };
        if unsafe { libc::epoll_ctl(all.as_raw_fd(), libc::EPOLL_CTL_ADD, *fd, &mut e) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(all)
}

/// Waits for a frame: the numbers of the sockets that have one.
pub fn ready(all: &OwnedFd) -> u64 {
    let mut e = [libc::epoll_event { events: 0, u64: 0 }; 4];
    let n = unsafe { libc::epoll_wait(all.as_raw_fd(), e.as_mut_ptr(), e.len() as i32, -1) };
    e[..n.max(0) as usize].iter().fold(0, |a, e| a | { e.u64 })
}

const fn op(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}
const LDW: u16 = 0x20;
const LDH: u16 = 0x28;
const LDB: u16 = 0x30;
const JEQ: u16 = 0x15;
const RET: u16 = 0x06;
const ALL: u32 = 0x40000;

/// no frame
pub fn filter_none() -> Vec<libc::sock_filter> {
    vec![op(RET, 0, 0, 0)]
}

/// frames for this address, ARP, and neighbour solicitations' groups ([`wakes`] looks closer)
pub fn filter_for(mac: &[u8; 6]) -> Vec<libc::sock_filter> {
    let hi = u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]);
    let lo = u16::from_be_bytes([mac[4], mac[5]]) as u32;
    vec![
        op(LDW, 0, 0, 0),
        op(JEQ, 0, 2, hi),
        op(LDH, 0, 0, 4),
        op(JEQ, 6, 0, lo),
        op(LDH, 0, 0, 12),
        op(JEQ, 4, 0, ARP as u32),
        op(JEQ, 0, 2, IPV6 as u32),
        op(LDB, 0, 0, 54),
        op(JEQ, 1, 0, NEIGHBOUR_SOLICIT as u32),
        op(RET, 0, 0, 0),
        op(RET, 0, 0, ALL),
    ]
}

/// ARP and neighbour discovery: what tells the VM's addresses
pub fn filter_addresses() -> Vec<libc::sock_filter> {
    vec![
        op(LDH, 0, 0, 12),
        op(JEQ, 5, 0, ARP as u32),
        op(JEQ, 0, 3, IPV6 as u32),
        op(LDB, 0, 0, 54),
        op(JEQ, 2, 0, NEIGHBOUR_SOLICIT as u32),
        op(JEQ, 1, 0, NEIGHBOUR_ADVERT as u32),
        op(RET, 0, 0, 0),
        op(RET, 0, 0, ALL),
    ]
}

/// A packet socket on one interface: what arrives there, before tc takes it (never what is sent there).
pub struct Packets(OwnedFd);

impl AsRawFd for Packets {
    fn as_raw_fd(&self) -> i32 {
        self.0.as_raw_fd()
    }
}

impl Packets {
    pub fn open(ifindex: u32, filter: &[libc::sock_filter]) -> std::io::Result<Self> {
        const PACKET_IGNORE_OUTGOING: i32 = 23;
        let fail = || Err(std::io::Error::last_os_error());
        // protocol 0: nothing arrives before the filter is set
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0) };
        if fd < 0 {
            return fail();
        }
        let s = Self(unsafe { OwnedFd::from_raw_fd(fd) });
        s.filter(filter)?;
        let one = 1i32;
        if unsafe { libc::setsockopt(fd, libc::SOL_PACKET, PACKET_IGNORE_OUTGOING, (&one as *const i32).cast(), 4) } != 0 {
            return fail();
        }
        let mut a: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        a.sll_family = libc::AF_PACKET as u16;
        a.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        a.sll_ifindex = ifindex as i32;
        if unsafe { libc::bind(fd, (&a as *const libc::sockaddr_ll).cast(), std::mem::size_of::<libc::sockaddr_ll>() as u32) } != 0 {
            return fail();
        }
        Ok(s)
    }

    pub fn filter(&self, f: &[libc::sock_filter]) -> std::io::Result<()> {
        let p = libc::sock_fprog { len: f.len() as u16, filter: f.as_ptr().cast_mut() };
        match unsafe { libc::setsockopt(self.0.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, (&p as *const libc::sock_fprog).cast(), std::mem::size_of::<libc::sock_fprog>() as u32) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    /// The next frame that waits; None: none does (or the interface went down).
    pub fn next(&self) -> Option<Vec<u8>> {
        let mut b = vec![0u8; 65536];
        let n = unsafe { libc::recv(self.0.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), libc::MSG_DONTWAIT) };
        if n < 0 {
            return None;
        }
        b.truncate(n as usize);
        Some(b)
    }

    /// Out of the interface: on a VM's tap, to the VM.
    pub fn send(&self, f: &[u8]) -> bool {
        unsafe { libc::send(self.0.as_raw_fd(), f.as_ptr().cast(), f.len(), libc::MSG_DONTWAIT) == f.len() as isize }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netlink::{list, parse};

    const MAC: [u8; 6] = [2, 0x6d, 0x73, 1, 2, 3];
    const V4: [u8; 4] = [192, 0, 2, 7];
    const V6: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xaa, 0xbb, 0xcc];

    fn frame(dst: [u8; 6], src: [u8; 6], ty: u16, body: &[u8]) -> Vec<u8> {
        [&dst[..], &src, &ty.to_be_bytes(), body].concat()
    }

    fn arp(op: u8, from: [u8; 4], to: [u8; 4], dst: [u8; 6], src: [u8; 6]) -> Vec<u8> {
        frame(dst, src, ARP, &[&[0, 1, 8, 0, 6, 4, 0, op][..], &src, &from, &[0; 6], &to].concat())
    }

    fn nd(ty: u8, src: [u8; 16], target: [u8; 16], dst: [u8; 6]) -> Vec<u8> {
        frame(dst, [6; 6], IPV6, &[&[0x60, 0, 0, 0, 0, 24, ICMPV6, 255][..], &src, &[0xff; 16], &[ty, 0, 0, 0, 0, 0, 0, 0], &target].concat())
    }

    fn known() -> Addresses {
        Addresses { v4: Some(V4), v6: [V6].into() }
    }

    /// the classic BPF of a filter, run on a frame
    fn passes(p: &[libc::sock_filter], f: &[u8]) -> bool {
        let (mut pc, mut a) = (0, 0u32);
        loop {
            let i = &p[pc];
            pc += 1;
            let at = i.k as usize;
            let n = match i.code { LDW => 4, LDH => 2, LDB => 1, _ => 0 };
            match i.code {
                LDW | LDH | LDB => match f.get(at..at + n) {
                    Some(b) => a = b.iter().fold(0, |x, y| x << 8 | *y as u32),
                    None => return false, // as the kernel: out of the packet ends it
                },
                JEQ => pc += if a == i.k { i.jt } else { i.jf } as usize,
                RET => return i.k != 0,
                c => panic!("{c}"),
            }
        }
    }

    fn cases() -> Vec<(&'static str, Vec<u8>, bool)> {
        let other = [2, 0x6d, 0x73, 1, 2, 4];
        let sol = [0x33, 0x33, 0xff, V6[13], V6[14], V6[15]];
        let mut not_ours = V6;
        not_ours[0] = 0xfe;
        vec![
            ("tcp for it", frame(MAC, [4; 6], 0x0800, &[0; 40]), true),
            ("eapol for it", frame(MAC, [4; 6], 0x888e, &[0; 40]), true),
            ("unicast for another", frame(other, [4; 6], 0x0800, &[0; 40]), false),
            ("arp for its address", arp(1, [192, 0, 2, 1], V4, [0xff; 6], [4; 6]), true),
            ("arp for another's", arp(1, [192, 0, 2, 1], [192, 0, 2, 8], [0xff; 6], [4; 6]), false),
            ("an arp announcement", arp(2, V4, V4, [0xff; 6], [4; 6]), false),
            ("mdns", frame([1, 0, 0x5e, 0, 0, 0xfb], [4; 6], 0x0800, &[0; 60]), false),
            ("broadcast ip", frame([0xff; 6], [4; 6], 0x0800, &[0; 60]), false),
            ("solicitation for its address", nd(NEIGHBOUR_SOLICIT, V6, V6, sol), true),
            ("solicitation, same group, another address", nd(NEIGHBOUR_SOLICIT, V6, not_ours, sol), false),
            ("router advertisement", nd(134, V6, V6, [0x33, 0x33, 0, 0, 0, 1]), false),
            ("a stub", vec![0xff; 10], false),
        ]
    }

    #[test]
    fn only_what_is_for_the_vm_wakes_it() {
        for (what, f, yes) in cases() {
            assert_eq!(wakes(&f, &MAC, &known()), yes, "{what}");
        }
        // an address nobody learned yet: only the station's own frames
        let f = arp(1, [192, 0, 2, 1], V4, [0xff; 6], [4; 6]);
        assert!(!wakes(&f, &MAC, &Addresses::default()));
    }

    #[test]
    fn the_radio_and_the_socket_choose_the_same() {
        let p = patterns(&MAC, &known());
        assert_eq!(p.len(), 3);
        for (what, f, yes) in cases() {
            assert_eq!(p.iter().any(|p| p.matches(&f)), yes, "{what}");
            // the socket's filter may let more through, never less
            assert!(passes(&filter_for(&MAC), &f) || !yes, "{what}");
            assert!(!passes(&filter_none(), &f));
        }
        assert!(!passes(&filter_for(&MAC), &frame([0xff; 6], [4; 6], 0x0800, &[0; 60])));
        assert!(!passes(&filter_for(&MAC), &frame([2, 0x6d, 0x73, 1, 9, 9], [4; 6], 0x0800, &[0; 60])));
    }

    #[test]
    fn a_vm_tells_its_addresses() {
        let mut a = Addresses::default();
        let f = |a: &mut Addresses, x: Vec<u8>| passes(&filter_addresses(), &x) && a.learn(&x);
        assert!(!f(&mut a, arp(1, [0; 4], V4, [0xff; 6], MAC))); // a probe
        assert!(f(&mut a, arp(1, V4, [192, 0, 2, 1], [0xff; 6], MAC)));
        assert!(!f(&mut a, arp(1, V4, [192, 0, 2, 1], [0xff; 6], MAC)));
        assert!(f(&mut a, nd(NEIGHBOUR_SOLICIT, [0; 16], V6, [0x33; 6]))); // its new address
        assert!(!f(&mut a, nd(NEIGHBOUR_ADVERT, V6, V6, [4; 6])));
        assert!(!f(&mut a, frame([4; 6], MAC, 0x0800, &[0; 60])));
        assert_eq!(a, known());
        for i in 0..20 {
            let mut x = V6;
            x[15] = i;
            a.learn(&nd(NEIGHBOUR_SOLICIT, x, [9; 16], [0x33; 6]));
        }
        assert_eq!((a.v6.len(), a.v6[MAX_V6 - 1][15]), (MAX_V6, 19));
    }

    #[test]
    fn triggers_as_the_kernel_reads_them() {
        assert!(triggers(&[]).is_empty());
        let t = parse(&triggers(&patterns(&MAC, &known())));
        let t = parse(&t[&ATTR_WOWLAN_TRIGGERS]);
        assert!(t.contains_key(&TRIG_DISCONNECT));
        let p = list(&t[&TRIG_PKT_PATTERN]);
        assert_eq!(p.len(), 3);
        let first = parse(&p[0]);
        assert_eq!((first[&PKTPAT_MASK].as_slice(), first[&PKTPAT_PATTERN].as_slice()), (&[0x3f][..], &MAC[..]));
        let arp = parse(&p[1]);
        assert_eq!(arp[&PKTPAT_MASK], [0x3f, 0x30, 0x30, 0, 0xc0, 0x03]);
        assert_eq!(arp[&PKTPAT_PATTERN].len(), 42);
        assert_eq!(max_patterns("WoWLAN support:\n\t\t * wake up on disconnect\n\t\t * wake up on pattern match, up to 22 patterns of 1-134 bytes,\n"), 22);
        assert_eq!(max_patterns("Supported interface modes:"), 0);
    }

    #[test]
    fn a_frame_while_the_vm_falls_asleep_wakes_it() {
        let since = 100_000;
        let asleep = Doze::Asleep(since);
        let slept = |before: Option<u64>| {
            let mut s = Sleeper::default();
            assert_eq!(s.turn(Doze::Dark, 0, 0), Turn::default());
            if let Some(ms) = before {
                assert!(!s.frame(since - ms, vec![1])); // it still runs: the frame goes to it
            }
            s.turn(asleep, 1, since + 20)
        };
        // long before: its guest got it and decided to sleep all the same
        assert_eq!(slept(None), Turn { hold: Some(true), ask: None });
        assert_eq!(slept(Some(5000)), Turn { hold: Some(true), ask: None });
        // just before: it was parked with the frame unseen
        assert_eq!(slept(Some(50)).ask, Some("a frame as it fell asleep"));
        // after it was parked, before mothershipd said so
        let mut s = Sleeper::default();
        s.turn(Doze::Dark, 0, 0);
        s.frame(since + 5, vec![1]);
        assert_eq!(s.turn(asleep, 1, since + 20).ask, Some("a frame as it fell asleep"));
    }

    #[test]
    fn one_wake_per_sleep_and_again_if_it_sleeps_on() {
        let mut s = Sleeper::default();
        s.turn(Doze::Asleep(1000), 1, 1010);
        assert!(s.frame(2000, vec![1]));
        assert!(!s.frame(2001, vec![2])); // asked for already
        assert!(!s.lost(2002));
        assert!(s.frame(2000 + ASK_AGAIN, vec![3])); // still asleep: the first wake was lost
        // the same table again changes nothing
        assert_eq!(s.turn(Doze::Asleep(1000), 1, 4100), Turn::default());
        // it ran unnoticed and sleeps again: its frames are still here
        assert_eq!(s.turn(Doze::Asleep(4200), 2, 4210), Turn { hold: None, ask: Some("a frame that waited") });
        assert_eq!(s.turn(Doze::Dark, 2, 4300), Turn { hold: Some(false), ask: None });
        assert_eq!(s.queue.take(4300).len(), 3);
        assert!(!s.frame(4400, vec![4]));
        // an awake VM hears of the end of its connection by itself
        s.turn(Doze::Awake, 2, 4500);
        assert!(!s.lost(4600));
    }

    #[test]
    fn a_vm_killed_asleep_leaves_nothing() {
        let mut s = Sleeper::default();
        s.turn(Doze::Asleep(1000), 7, 1010);
        s.frame(1100, vec![1]);
        // mothershipd's table without it, as when mothershipd is gone: the band's frames flow again
        assert_eq!(s.turn(Doze::Awake, 0, 1200).hold, Some(false));
        // the next VM of that name begins awake, with an empty queue, and nothing old wakes it
        let mut s = Sleeper::new(0);
        assert!(s.queue.is_empty() && s.doze() == Doze::Awake);
        assert_eq!(s.turn(Doze::Asleep(5000), 1, 5010), Turn { hold: Some(true), ask: None });
    }

    #[test]
    fn aborted_suspends_end() {
        let count = std::env::temp_dir().join(format!("mship-wakeup-count-{}", std::process::id()));
        let mut s = Suspend { count: count.clone(), ..Suspend::default() };
        for round in 0..8 {
            std::fs::write(&count, "41\n").unwrap();
            let why = s.begins();
            assert_eq!(why.is_some(), round % 4 == 3, "round {round}: {why:?}");
            assert_eq!(std::fs::read_to_string(&count).unwrap().trim(), "41");
            s.ended(); // the clocks say that nothing slept
        }
        // one real sleep in between starts the count again
        (s.aborted, s.before) = (2, None);
        s.count_it(5000);
        assert_eq!(s.aborted, 0);
        std::fs::remove_file(count).unwrap();
        assert!(s.begins().is_some()); // no such file: the suspend goes on
    }

    /// Needs a machine that may suspend: run in a user-mode kernel, as its init.
    /// MSHIP_UML=1 and a kernel with s2idle, CONFIG_TEST_POWER, CONFIG_UML_RTC, CONFIG_DUMMY.
    #[test]
    #[ignore]
    fn the_kernel_ends_the_suspend() {
        assert!(std::env::var_os("MSHIP_UML").is_some(), "not on a real machine");
        // ends by the clock after 3 s; that kernel's clocks don't tell that it slept, its answer does
        let sleep = || {
            std::fs::write("/sys/class/rtc/rtc0/wakealarm", "0").unwrap();
            std::fs::write("/sys/class/rtc/rtc0/wakealarm", "+3").unwrap();
            std::fs::write("/sys/power/state", "freeze").is_ok()
        };
        let charger = |on: &str| std::fs::write("/sys/module/test_power/parameters/ac_online", on).unwrap();
        let mut s = Suspend::default();
        assert!(s.begins().is_none() && sleep(), "nothing happens: it sleeps");
        s.count_it(3000);
        for i in 0..8 {
            let guarded = s.begins().is_none();
            charger(if i % 2 == 0 { "off" } else { "on" });
            std::thread::sleep(Duration::from_millis(100));
            let slept = sleep();
            println!("charger event {i}: guarded {guarded}, slept {slept}");
            assert_eq!((guarded, slept), (i % 4 != 3, i % 4 == 3));
            s.count_it(if slept { 3000 } else { 0 });
        }

        // a frame between the bridge's last look and the suspend, on a socket that is watched as the bridge's is
        let ip = |a: &[&str]| assert!(std::process::Command::new("ip").args(a).status().unwrap().success());
        ip(&["link", "add", "air0", "type", "veth", "peer", "name", "air1"]);
        ip(&["link", "set", "air0", "up"]);
        ip(&["link", "set", "air1", "up"]);
        std::thread::sleep(Duration::from_secs(2));
        let index = |n: &str| std::fs::read_to_string(format!("/sys/class/net/{n}/ifindex")).unwrap().trim().parse().unwrap();
        let mac = [2, 0, 0, 0, 0, 7];
        let air = Packets::open(index("air1"), &filter_for(&mac)).unwrap();
        let from = Packets::open(index("air0"), &filter_none()).unwrap();
        let all = watch(&[(air.as_raw_fd(), true)]).unwrap();
        let frame = |to: [u8; 6]| [&to[..], &[2, 0, 0, 0, 0, 8, 8, 0], &[0x45; 40]].concat();
        while air.next().is_some() {}
        assert!(s.begins().is_none());
        assert!(from.send(&frame([2, 0, 0, 0, 0, 9])));
        assert!(sleep(), "somebody else's frame");
        s.count_it(3000);
        assert!(s.begins().is_none());
        assert!(from.send(&frame(mac)));
        assert!(!sleep(), "the VM's frame ends the suspend");
        assert_eq!(ready(&all), 1);
        assert!(air.next().is_some(), "and it is still there");
        assert_eq!(unsafe { libc::epoll_wait(all.as_raw_fd(), &mut libc::epoll_event { events: 0, u64: 0 }, 1, 0) }, 0);
        s.count_it(0);
        assert!(s.begins().is_none() && sleep(), "handled: it sleeps again");
        println!("a frame: ends the suspend, stays, and the next suspend works");
    }

    #[test]
    fn the_first_frame_stays_and_the_oldest_go() {
        let mut q = Queue::default();
        for i in 0..100u8 {
            q.push(1000 + i as u64, vec![i]);
        }
        let f = q.take(1100);
        assert_eq!((f.len(), f[0][0], f[1][0], f[63][0]), (QUEUE_FRAMES, 0, 37, 99));
        assert!(q.is_empty());
        q.push(0, vec![1]);
        q.push(1, vec![2]);
        q.push(QUEUE_MS, vec![3]);
        assert_eq!(q.take(QUEUE_MS + 5), [vec![1], vec![3]]); // late, but what woke it is delivered
    }
}
