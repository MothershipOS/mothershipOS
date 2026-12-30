//! A host-side "internet": a network namespace behind a veth pair, one hop outside the VM's network. A guest reaches
//! it only through forwarding and NAT, exactly like the internet, and no uplink is needed for the verdict.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::util::sh;

const VETH: &str = "msht0";
const PEER: &str = "msht1";
/// TEST-NET-2 (RFC 5737): no real network has these
pub const HOST: &str = "198.51.100.1";
pub const OUTSIDE: &str = "198.51.100.2";

/// The test pattern of a seed (xorshift64*); mship-testguest has the same generator.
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

/// What an endpoint saw of one connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    pub peer: String,
    pub bytes: u64,
    pub ms: u64,
    /// the first byte that isn't the pattern's
    pub bad_at: Option<u64>,
    pub token: Vec<u8>,
}

pub enum Role {
    /// answer the first `n` bytes with themselves
    Echo(usize),
    /// read a stream of the seed's pattern to its end
    Sink(u64),
    /// send the seed's pattern, this much of it
    Source(u64, Length),
}

/// How much of a stream is sent, in blocks of 64 KiB.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    /// as much as goes through in this time: what a speed is measured over
    Time(Duration),
    Bytes(u64),
}

impl Length {
    fn over(self, sent: u64, since: Instant) -> bool {
        match self {
            Self::Time(d) => since.elapsed() >= d,
            Self::Bytes(n) => sent >= n,
        }
    }
}

/// Listening sockets somewhere the guest can reach.
pub struct Endpoint {
    tcp: TcpListener,
    udp: UdpSocket,
    namespace: bool,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self.namespace {
            let _ = sh("ip", &["link", "delete", VETH]);
        }
    }
}

impl Endpoint {
    pub fn on(ip: &str) -> std::io::Result<Self> {
        let e = Self { tcp: TcpListener::bind((ip, 0))?, udp: UdpSocket::bind((ip, 0))?, namespace: false };
        e.tcp.set_nonblocking(true)?;
        e.udp.set_read_timeout(Some(Duration::from_millis(200)))?;
        Ok(e)
    }

    /// The namespace, its link and its sockets (root). Sockets stay in the namespace they were made in, and keep it.
    pub fn outside() -> Result<Self, String> {
        let _ = sh("ip", &["link", "delete", VETH]); // of a test that was killed
        let (to, from) = mpsc::channel::<Result<i32, String>>();
        let (go, wait) = mpsc::channel::<()>();
        let t = std::thread::spawn(move || -> Result<Self, String> {
            // only this thread; the commands it starts are in the namespace too
            let r = unsafe { libc::unshare(libc::CLONE_NEWNET) };
            let _ = to.send(if r == 0 { Ok(unsafe { libc::syscall(libc::SYS_gettid) } as i32) } else { Err(format!("network namespace: {}", std::io::Error::last_os_error())) });
            wait.recv().map_err(|_| "no link".to_string())?;
            sh("ip", &["addr", "add", &format!("{OUTSIDE}/30"), "dev", PEER])?;
            sh("ip", &["link", "set", PEER, "up"])?;
            // so that traffic NAT forgot is seen as such, not as silence
            sh("ip", &["route", "add", "default", "via", HOST])?;
            Self::on(OUTSIDE).map_err(|e| format!("listen on {OUTSIDE}: {e}"))
        });
        let tid = from.recv().map_err(|e| e.to_string())??;
        let link = sh("ip", &["link", "add", VETH, "type", "veth", "peer", "name", PEER, "netns", &tid.to_string()])
            .and_then(|_| sh("ip", &["addr", "add", &format!("{HOST}/30"), "dev", VETH]))
            .and_then(|_| sh("ip", &["link", "set", VETH, "up"]));
        if let Err(e) = link {
            let _ = sh("ip", &["link", "delete", VETH]);
            return Err(e);
        }
        let _ = go.send(());
        let mut e = t.join().map_err(|_| "namespace thread died".to_string()).and_then(|r| r).inspect_err(|_| {
            let _ = sh("ip", &["link", "delete", VETH]);
        })?;
        e.namespace = true;
        Ok(e)
    }

    pub fn tcp_addr(&self) -> String {
        self.tcp.local_addr().map(|a| a.to_string()).unwrap_or_default()
    }

    pub fn udp_addr(&self) -> String {
        self.udp.local_addr().map(|a| a.to_string()).unwrap_or_default()
    }

    /// Serve one connection in the background.
    pub fn serve(&self, role: Role) -> JoinHandle<Result<Seen, String>> {
        let l = self.tcp.try_clone();
        std::thread::spawn(move || {
            let (s, peer) = accept(&l.map_err(|e| e.to_string())?, Duration::from_secs(6))?;
            play(s, peer, role)
        })
    }

    /// Count what one connection sends, from outside: (bytes so far, stop).
    pub fn count(&self) -> Counter {
        let c = Counter { bytes: Arc::default(), stop: Arc::default() };
        let (l, bytes, stop) = (self.tcp.try_clone(), c.bytes.clone(), c.stop.clone());
        std::thread::spawn(move || {
            let Some((mut s, _)) = l.ok().and_then(|l| accept(&l, Duration::from_secs(6)).ok()) else { return };
            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
            let mut b = [0u8; 65536];
            while !stop.load(Ordering::Relaxed) {
                match s.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => {
                        bytes.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
            }
        });
        c
    }

    /// Return datagrams to their sender (Don't Fragment set) until the guard is dropped; the sizes that came.
    pub fn udp_echo(&self) -> UdpEcho {
        use std::os::fd::AsRawFd;
        let e = UdpEcho { stop: Arc::default(), sizes: Arc::default() };
        let (s, stop, sizes) = (self.udp.try_clone(), e.stop.clone(), e.sizes.clone());
        std::thread::spawn(move || {
            let Ok(s) = s else { return };
            let v = libc::IP_PMTUDISC_DO;
            unsafe { libc::setsockopt(s.as_raw_fd(), libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, (&v as *const i32).cast(), 4) };
            let mut b = [0u8; 65536];
            while !stop.load(Ordering::Relaxed) {
                if let Ok((n, from)) = s.recv_from(&mut b) {
                    sizes.lock().unwrap().push(n);
                    let _ = s.send_to(&b[..n], from);
                }
            }
        });
        e
    }
}

pub struct Counter {
    bytes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Counter {
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct UdpEcho {
    stop: Arc<AtomicBool>,
    pub sizes: Arc<std::sync::Mutex<Vec<usize>>>,
}

impl Drop for UdpEcho {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn accept(l: &TcpListener, limit: Duration) -> Result<(TcpStream, SocketAddr), String> {
    let end = Instant::now() + limit;
    loop {
        match l.accept() {
            Ok((s, p)) => {
                let _ = s.set_nonblocking(false);
                let _ = s.set_read_timeout(Some(Duration::from_secs(4)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(4)));
                return Ok((s, p));
            }
            Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => return Err("no connection arrived".into()),
        }
    }
}

fn play(mut s: TcpStream, peer: SocketAddr, role: Role) -> Result<Seen, String> {
    let mut seen = Seen { peer: peer.ip().to_string(), ..Default::default() };
    let start = Instant::now();
    let mut b = vec![0u8; 65536];
    match role {
        Role::Echo(n) => {
            s.read_exact(&mut b[..n]).map_err(|e| format!("connected from {peer}, then: {e}"))?;
            s.write_all(&b[..n]).map_err(|e| e.to_string())?;
            seen.token = b[..n].to_vec();
            seen.bytes = n as u64;
        }
        Role::Sink(seed) => {
            let (mut p, mut want) = (Pattern::new(seed), vec![0u8; 65536]);
            loop {
                let mut n = 0;
                let mut end = false;
                while n < b.len() && !end {
                    match s.read(&mut b[n..]) {
                        Ok(0) | Err(_) => end = true,
                        Ok(k) => n += k,
                    }
                }
                p.fill(&mut want);
                if seen.bad_at.is_none() {
                    seen.bad_at = b[..n].iter().zip(&want).position(|(x, y)| x != y).map(|i| seen.bytes + i as u64);
                }
                seen.bytes += n as u64;
                if end {
                    break;
                }
            }
        }
        Role::Source(seed, length) => {
            let mut p = Pattern::new(seed);
            while !length.over(seen.bytes, start) {
                p.fill(&mut b);
                s.write_all(&b).map_err(|e| format!("after {} bytes: {e}", seen.bytes))?;
                seen.bytes += b.len() as u64;
            }
        }
    }
    seen.ms = start.elapsed().as_millis() as u64;
    Ok(seen)
}
