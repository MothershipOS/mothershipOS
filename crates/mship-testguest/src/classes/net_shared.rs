//! mship.net-shared, the guest side of its tests: cards, DHCP on raw frames, TCP/UDP probes. Addresses, tokens and
//! sizes all come from the host; what the guest found goes back and the host judges.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

type Res<T> = Result<T, String>;

pub fn run(command: &str, args: &Value) -> Res<Value> {
    match command {
        "cards" => Ok(json!({"cards": cards()})),
        "dhcp" => dhcp(args),
        "deconfigure" => deconfigure(&text(args, "dev")?).map(|_| json!({})),
        "echo" => echo(args),
        "upload" => upload(args),
        "download" => download(args),
        "udp" => udp(args),
        "dns" => dns(args),
        "pump" => pump(args),
        "pump_stop" => Ok(json!({"sent": pump_stop()})),
        "frames" => frames(args),
        _ => Err(format!("net-shared.{command}: not a command")),
    }
}

fn text(a: &Value, k: &str) -> Res<String> {
    a[k].as_str().map(String::from).ok_or(format!("argument {k} missing"))
}

fn num(a: &Value, k: &str, default: u64) -> u64 {
    a[k].as_u64().unwrap_or(default)
}

fn io(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

/// The test pattern of a seed (xorshift64*); the host side has the same generator.
pub struct Pattern(u64);

impl Pattern {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn fill(&mut self, b: &mut [u8]) {
        for c in b.chunks_mut(8) {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            c.copy_from_slice(&self.0.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes()[..c.len()]);
        }
    }
}

// ---------------------------------------------------------------- cards

fn sys(dev: &str, f: &str) -> String {
    std::fs::read_to_string(format!("/sys/class/net/{dev}/{f}")).unwrap_or_default().trim().to_string()
}

fn cards() -> Vec<Value> {
    let mut v: Vec<String> = std::fs::read_dir("/sys/class/net").into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v.iter()
        .filter(|d| *d != "lo")
        // carrier can only be read while the interface is up: null before
        .map(|d| json!({"dev": d, "mac": sys(d, "address"), "mtu": sys(d, "mtu").parse::<u32>().ok(), "carrier": sys(d, "carrier").parse::<u32>().ok()}))
        .collect()
}

#[repr(C)]
struct Ifreq {
    name: [u8; 16],
    data: [u8; 24],
}

fn ifreq(dev: &str) -> Ifreq {
    let mut r = Ifreq { name: [0; 16], data: [0; 24] };
    let n = dev.len().min(15);
    r.name[..n].copy_from_slice(&dev.as_bytes()[..n]);
    r
}

fn inet() -> Res<OwnedFd> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 { Err(io("socket")) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
}

fn ioctl(req: u32, r: &mut Ifreq, what: &str) -> Res<()> {
    let s = inet()?;
    if unsafe { libc::ioctl(s.as_raw_fd(), req as _, r as *mut Ifreq) } != 0 { Err(io(what)) } else { Ok(()) }
}

fn link(dev: &str, up: bool) -> Res<()> {
    let mut r = ifreq(dev);
    ioctl(0x8913, &mut r, "SIOCGIFFLAGS")?;
    let mut f = u16::from_ne_bytes([r.data[0], r.data[1]]);
    f = if up { f | libc::IFF_UP as u16 } else { f & !(libc::IFF_UP as u16) };
    r.data[..2].copy_from_slice(&f.to_ne_bytes());
    ioctl(0x8914, &mut r, "SIOCSIFFLAGS")
}

fn set_addr(dev: &str, req: u32, a: Ipv4Addr, what: &str) -> Res<()> {
    let mut r = ifreq(dev);
    r.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
    r.data[4..8].copy_from_slice(&a.octets());
    ioctl(req, &mut r, what)
}

fn default_route(dev: &str, gw: Ipv4Addr) -> Res<()> {
    let sa = |a: Ipv4Addr| {
        let mut s: libc::sockaddr = unsafe { std::mem::zeroed() };
        s.sa_family = libc::AF_INET as u16;
        for (d, o) in s.sa_data[2..6].iter_mut().zip(a.octets()) {
            *d = o as _;
        }
        s
    };
    let name = std::ffi::CString::new(dev).map_err(|e| e.to_string())?;
    let mut rt: libc::rtentry = unsafe { std::mem::zeroed() };
    rt.rt_dst = sa(Ipv4Addr::UNSPECIFIED);
    rt.rt_genmask = sa(Ipv4Addr::UNSPECIFIED);
    rt.rt_gateway = sa(gw);
    rt.rt_flags = 3; // RTF_UP | RTF_GATEWAY
    rt.rt_dev = name.as_ptr() as *mut _;
    let s = inet()?;
    if unsafe { libc::ioctl(s.as_raw_fd(), 0x890B, &rt) } != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
        return Err(io("default route"));
    }
    Ok(())
}

fn deconfigure(dev: &str) -> Res<()> {
    // clearing the address drops its routes; the link stays up, as a DHCP client leaves it
    let _ = set_addr(dev, 0x8916, Ipv4Addr::UNSPECIFIED, "SIOCSIFADDR");
    Ok(())
}

// ---------------------------------------------------------------- raw frames

struct Raw(OwnedFd);

impl Raw {
    fn open(dev: &str, ethertype: u16) -> Res<Self> {
        let idx = unsafe { libc::if_nametoindex(std::ffi::CString::new(dev).map_err(|e| e.to_string())?.as_ptr()) };
        if idx == 0 {
            return Err(format!("{dev}: no such interface"));
        }
        let p = ethertype.to_be();
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC, p as i32) };
        if fd < 0 {
            return Err(io("packet socket"));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut sa: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        sa.sll_family = libc::AF_PACKET as u16;
        sa.sll_protocol = p;
        sa.sll_ifindex = idx as i32;
        if unsafe { libc::bind(fd.as_raw_fd(), (&sa as *const libc::sockaddr_ll).cast(), std::mem::size_of_val(&sa) as u32) } != 0 {
            return Err(io("bind packet socket"));
        }
        Ok(Self(fd))
    }

    fn send(&self, f: &[u8]) -> Res<()> {
        if unsafe { libc::send(self.0.as_raw_fd(), f.as_ptr().cast(), f.len(), 0) } < 0 { Err(io("send frame")) } else { Ok(()) }
    }

    fn recv(&self, until: Instant) -> Option<Vec<u8>> {
        let ms = until.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        if ms <= 0 || unsafe { libc::poll(&mut p, 1, ms) } <= 0 {
            return None;
        }
        let mut b = vec![0u8; 65536];
        let n = unsafe { libc::recv(self.0.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), 0) };
        (n > 0).then(|| {
            b.truncate(n as usize);
            b
        })
    }
}

/// Frames with the local experimental EtherType on a card: `payload` (hex), `count` times.
fn frames(a: &Value) -> Res<Value> {
    let (dev, payload) = (text(a, "dev")?, unhex(&text(a, "payload")?));
    link(&dev, true)?;
    let raw = Raw::open(&dev, 0x88b5)?;
    let src = unhex(&sys(&dev, "address").replace(':', ""));
    let mut f = [vec![0x02, 0, 0, 0, 0, 1], src, vec![0x88, 0xb5], payload].concat();
    f.resize(f.len().max(60), 0);
    let n = num(a, "count", 1);
    for _ in 0..n {
        raw.send(&f)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(json!({"sent": n}))
}

// ---------------------------------------------------------------- DHCP

fn sum16(parts: &[&[u8]]) -> u16 {
    let all = parts.concat();
    let mut s: u32 = all.chunks(2).map(|c| u32::from(c[0]) << 8 | u32::from(*c.get(1).unwrap_or(&0))).sum();
    while s > 0xffff {
        s = (s & 0xffff) + (s >> 16);
    }
    s as u16
}

/// A DHCP message in an Ethernet broadcast frame.
fn dhcp_frame(mac: &[u8], xid: [u8; 4], options: &[u8]) -> Vec<u8> {
    let mut m = vec![1, 1, 6, 0];
    m.extend(xid);
    m.extend([0, 0, 0x80, 0]); // answer by broadcast: there is no address yet
    m.extend([0; 16]);
    m.extend(mac);
    m.resize(236, 0);
    m.extend([0x63, 0x82, 0x53, 0x63]);
    m.extend(options);
    m.push(255);
    m.resize(m.len().max(300), 0);
    let udp_len = (8 + m.len()) as u16;
    let udp = [&68u16.to_be_bytes()[..], &67u16.to_be_bytes(), &udp_len.to_be_bytes(), &[0, 0], &m].concat();
    let mut ip = vec![0x45, 0];
    ip.extend((20 + udp_len).to_be_bytes());
    ip.extend([0, 0, 0, 0, 64, 17, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255]);
    let c = !sum16(&[&ip]);
    ip[10..12].copy_from_slice(&c.to_be_bytes());
    [&[0xff; 6][..], mac, &[8, 0], &ip, &udp].concat()
}

#[derive(Default, Debug, PartialEq)]
struct Reply {
    kind: u8,
    addr: Vec<u8>,
    mask: Vec<u8>,
    router: Vec<u8>,
    dns: Vec<u8>,
    server: Vec<u8>,
    lease_s: u32,
}

/// Our DHCP answer in a frame: Err("checksum") when its UDP checksum is wrong, as clients that read raw frames see it
/// (they drop it: the kernel's "checksum is still to be done" mark doesn't reach them).
fn dhcp_reply(f: &[u8], xid: [u8; 4]) -> Option<Result<Reply, &'static str>> {
    let ip = f.get(14..)?;
    let hl = usize::from(*ip.first()? & 15) * 4;
    if f[12..14] != [8, 0] || *ip.get(9)? != 17 {
        return None;
    }
    let total = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
    let udp = ip.get(hl..total)?;
    if udp.get(..4)? != [0, 67, 0, 68] {
        return None;
    }
    let m = udp.get(8..)?;
    if m.get(4..8)? != xid {
        return None;
    }
    if udp[6..8] != [0, 0] && sum16(&[&ip[12..20], &[0, 17], &(udp.len() as u16).to_be_bytes(), udp]) != 0xffff {
        return Some(Err("checksum"));
    }
    let mut r = Reply { addr: m.get(16..20)?.to_vec(), ..Default::default() };
    let mut o = m.get(240..)?;
    while let [t, rest @ ..] = o {
        match t {
            0 => o = rest,
            255 => break,
            _ => {
                let n = usize::from(*rest.first()?);
                let v = rest.get(1..1 + n)?.to_vec();
                match t {
                    1 => r.mask = v,
                    3 => r.router = v,
                    6 => r.dns = v,
                    51 => r.lease_s = v.try_into().map(u32::from_be_bytes).unwrap_or(0),
                    53 => r.kind = *v.first()?,
                    54 => r.server = v,
                    _ => {}
                }
                o = &rest[1 + n..];
            }
        }
    }
    Some(Ok(r))
}

fn ipv4(b: &[u8]) -> Option<Ipv4Addr> {
    <[u8; 4]>::try_from(b.get(..4)?).ok().map(Ipv4Addr::from)
}

/// `dev`, `timeout_ms`, `configure` (default true). No answer is a result, not an error: {"lease": null}.
fn dhcp(a: &Value) -> Res<Value> {
    let dev = text(a, "dev")?;
    let end = Instant::now() + Duration::from_millis(num(a, "timeout_ms", 6000));
    link(&dev, true)?;
    let raw = Raw::open(&dev, 0x0800)?;
    let mac = unhex(&sys(&dev, "address").replace(':', ""));
    let xid = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos()) ^ std::process::id()).to_be_bytes();
    let started = Instant::now();
    let (mut bad, mut naks) = (0u32, 0u32);
    let mut offer: Option<Reply> = None;
    while Instant::now() < end {
        let opts = match &offer {
            None => vec![53, 1, 1, 55, 4, 1, 3, 6, 51],
            Some(o) => [&[53, 1, 3, 55, 4, 1, 3, 6, 51, 50, 4][..], &o.addr, &[54, 4], &o.server].concat(),
        };
        let want = if offer.is_some() { 5 } else { 2 };
        let _ = raw.send(&dhcp_frame(&mac, xid, &opts));
        let round = end.min(Instant::now() + Duration::from_millis(1000));
        while let Some(f) = raw.recv(round) {
            match dhcp_reply(&f, xid) {
                Some(Ok(r)) if r.kind == want && want == 2 => {
                    offer = Some(r);
                    break;
                }
                Some(Ok(r)) if r.kind == want => {
                    let ip = |b: &[u8]| ipv4(b).map(|i| i.to_string());
                    if a["configure"].as_bool().unwrap_or(true) {
                        set_addr(&dev, 0x8916, ipv4(&r.addr).ok_or("no address in the lease")?, "SIOCSIFADDR")?;
                        set_addr(&dev, 0x891c, ipv4(&r.mask).ok_or("no netmask in the lease")?, "SIOCSIFNETMASK")?;
                        if let Some(g) = ipv4(&r.router) {
                            default_route(&dev, g)?;
                        }
                    }
                    return Ok(json!({"bad_checksums": bad, "lease": {
                        "address": ip(&r.addr), "mask": ip(&r.mask), "gateway": ip(&r.router), "server": ip(&r.server),
                        "dns": r.dns.chunks(4).filter_map(ip).collect::<Vec<_>>(), "seconds": r.lease_s,
                        "after_ms": started.elapsed().as_millis() as u64}}));
                }
                Some(Ok(r)) if r.kind == 6 => {
                    naks += 1;
                    offer = None;
                    break;
                }
                Some(Err(_)) => bad += 1,
                _ => {}
            }
        }
    }
    Ok(json!({"lease": null, "bad_checksums": bad, "naks": naks, "offered": offer.is_some()}))
}

// ---------------------------------------------------------------- TCP / UDP

fn connect(a: &Value) -> Res<TcpStream> {
    let to: SocketAddr = text(a, "to")?.parse().map_err(|e| format!("to: {e}"))?;
    let t = Duration::from_millis(num(a, "timeout_ms", 3000));
    let s = TcpStream::connect_timeout(&to, t).map_err(|e| format!("connect {to}: {e}"))?;
    let _ = s.set_read_timeout(Some(t));
    let _ = s.set_write_timeout(Some(t));
    Ok(s)
}

fn mss(s: &TcpStream) -> i32 {
    let (mut v, mut l) = (0i32, 4u32);
    unsafe { libc::getsockopt(s.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_MAXSEG, (&mut v as *mut i32).cast(), &mut l) };
    v
}

/// Send the host's token, return what comes back.
fn echo(a: &Value) -> Res<Value> {
    let mut s = connect(a)?;
    let token = unhex(&text(a, "token")?);
    s.write_all(&token).map_err(|e| format!("send: {e}"))?;
    let mut b = vec![0u8; token.len()];
    s.read_exact(&mut b).map_err(|e| format!("no answer: {e}"))?;
    Ok(json!({"answer": hex(&b), "local": s.local_addr().map(|a| a.to_string()).unwrap_or_default()}))
}

/// The pattern of `seed` for `ms`, or `bytes` of it, in 64 KiB writes (large segments); then the end of the stream.
fn upload(a: &Value) -> Res<Value> {
    let mut s = connect(a)?;
    let mut p = Pattern::new(num(a, "seed", 1));
    let mut b = vec![0u8; 65536];
    let end = Instant::now() + Duration::from_millis(num(a, "ms", 1500));
    let bytes = a["bytes"].as_u64();
    let mut sent = 0u64;
    let mut error = None;
    while bytes.map_or_else(|| Instant::now() < end, |n| sent < n) {
        p.fill(&mut b);
        if let Err(e) = s.write_all(&b) {
            error = Some(e.to_string());
            break;
        }
        sent += b.len() as u64;
    }
    let mss = mss(&s);
    let _ = s.shutdown(std::net::Shutdown::Write);
    // the host closes when it has read everything
    let _ = s.read(&mut [0u8; 1]);
    Ok(json!({"sent": sent, "mss": mss, "error": error}))
}

fn download(a: &Value) -> Res<Value> {
    let mut s = connect(a)?;
    let mut p = Pattern::new(num(a, "seed", 1));
    let (mut b, mut want) = (vec![0u8; 65536], vec![0u8; 65536]);
    let (mut got, mut bad_at, mut error) = (0u64, None, None);
    let started = Instant::now();
    loop {
        // whole blocks: the pattern is generated in 8 byte steps
        let mut n = 0;
        while n < b.len() {
            match s.read(&mut b[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) => {
                    error = Some(e.to_string());
                    break;
                }
            }
        }
        p.fill(&mut want);
        if bad_at.is_none() {
            bad_at = b[..n].iter().zip(&want).position(|(x, y)| x != y).map(|i| got + i as u64);
        }
        got += n as u64;
        if n < b.len() {
            break;
        }
    }
    Ok(json!({"received": got, "ms": started.elapsed().as_millis() as u64, "bad_at": bad_at, "error": error}))
}

/// One datagram of `len` pattern bytes with Don't Fragment, expected back unchanged.
fn udp(a: &Value) -> Res<Value> {
    let s = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    let v = libc::IP_PMTUDISC_DO;
    unsafe { libc::setsockopt(s.as_raw_fd(), libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, (&v as *const i32).cast(), 4) };
    let mut b = vec![0u8; num(a, "len", 64) as usize];
    Pattern::new(num(a, "seed", 1)).fill(&mut b);
    let to = text(a, "to")?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(700)));
    let mut error = String::new();
    for _ in 0..3 {
        if let Err(e) = s.send_to(&b, &to) {
            error = format!("send: {e}");
            break;
        }
        let mut r = vec![0u8; 65536];
        match s.recv_from(&mut r) {
            Ok((n, _)) => return Ok(json!({"answered": true, "len": n, "same": r[..n] == b[..]})),
            Err(e) => error = format!("no answer: {e}"),
        }
    }
    Ok(json!({"answered": false, "error": error}))
}

/// Ask `server` for the A record of `name`: {"answers": n} or an error.
fn dns(a: &Value) -> Res<Value> {
    let s = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let mut q = vec![0x4d, 0x53, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in text(a, "name")?.split('.') {
        q.push(l.len() as u8);
        q.extend(l.as_bytes());
    }
    q.extend([0, 0, 1, 0, 1]);
    let mut error = String::new();
    for _ in 0..2 {
        s.send_to(&q, (text(a, "server")?.as_str(), 53)).map_err(|e| format!("send: {e}"))?;
        let mut r = [0u8; 1500];
        match s.recv(&mut r) {
            Ok(n) if n >= 12 && r[..2] == q[..2] => return Ok(json!({"rcode": r[3] & 15, "answers": u16::from_be_bytes([r[6], r[7]])})),
            Ok(_) => error = "not an answer to the question".into(),
            Err(e) => error = e.to_string(),
        }
    }
    Err(format!("no DNS answer: {error}"))
}

// ---------------------------------------------------------------- a stream that runs while the host detaches

struct Pump {
    stop: Arc<AtomicBool>,
    sent: Arc<AtomicU64>,
}

static PUMP: Mutex<Option<Pump>> = Mutex::new(None);

fn pump_stop() -> u64 {
    PUMP.lock().unwrap().take().map_or(0, |p| {
        p.stop.store(true, Ordering::Relaxed);
        p.sent.load(Ordering::Relaxed)
    })
}

fn pump(a: &Value) -> Res<Value> {
    pump_stop();
    let mut s = connect(a)?;
    let p = Pump { stop: Arc::default(), sent: Arc::default() };
    let (stop, sent) = (p.stop.clone(), p.sent.clone());
    std::thread::spawn(move || {
        let b = [0x5a; 1000];
        while !stop.load(Ordering::Relaxed) {
            match s.write(&b) {
                Ok(n) => sent.fetch_add(n as u64, Ordering::Relaxed),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => 0,
                Err(_) => break,
            };
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    *PUMP.lock().unwrap() = Some(p);
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(kind: u8, xid: [u8; 4]) -> Vec<u8> {
        // a server's frame: ours with the ports and the options of an answer
        let mut f = dhcp_frame(&[2, 0x6d, 0x76, 3, 0, 2], xid, &[53, 1, kind, 1, 4, 255, 255, 255, 0, 3, 4, 10, 200, 3, 1, 6, 8, 8, 8, 8, 8, 1, 1, 1, 1, 54, 4, 10, 200, 3, 1, 51, 4, 0, 0, 0xa8, 0xc0]);
        f[34..38].copy_from_slice(&[0, 67, 0, 68]);
        f[42 + 16..42 + 20].copy_from_slice(&[10, 200, 3, 2]);
        let udp = f[34..].to_vec();
        let c = !sum16(&[&f[26..34], &[0, 17], &(udp.len() as u16).to_be_bytes(), &udp]);
        f[40..42].copy_from_slice(&c.to_be_bytes());
        f
    }

    #[test]
    fn dhcp_answers() {
        let f = answer(5, [1, 2, 3, 4]);
        let r = dhcp_reply(&f, [1, 2, 3, 4]).unwrap().unwrap();
        assert_eq!((r.kind, ipv4(&r.addr).unwrap().to_string().as_str(), r.dns.len(), r.lease_s), (5, "10.200.3.2", 8, 43200));
        assert_eq!(dhcp_reply(&f, [9, 9, 9, 9]), None); // someone else's
        // what the tap's tx checksum offload does: only the pseudo header is summed
        let mut partial = f.clone();
        partial[40] ^= 0x55;
        assert_eq!(dhcp_reply(&partial, [1, 2, 3, 4]), Some(Err("checksum")));
        for n in 0..f.len() {
            let _ = dhcp_reply(&f[..n], [1, 2, 3, 4]); // a cut frame doesn't panic
        }
    }

    #[test]
    fn dhcp_request_header_sums_up() {
        let f = dhcp_frame(&[2, 0, 0, 0, 0, 1], [0; 4], &[53, 1, 1]);
        assert_eq!(sum16(&[&f[14..34]]), 0xffff);
    }
}
