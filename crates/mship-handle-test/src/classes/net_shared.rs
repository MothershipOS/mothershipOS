//! mship.net-shared: docs/contracts/mship.net-shared-1.md
//!
//! The far end is a host-side "internet" (`outside`): what arrives there went through the card, forwarding and NAT.
//! The verdict needs no uplink; only `internet: the real uplink` looks at that, and says so when there is none.

use std::net::UdpSocket;
use std::time::Duration;

use mship_core::vmnet;
use serde_json::{Value, json};

use crate::{Case, Ctx, Level, Outcome};

pub mod outside;
pub mod util;

use outside::{Endpoint, HOST, Length, Role, Seen};
use util::{Step, attach, done, fail, handle, hex, random, sh, unhex, until};

const GROUP: &str = "internet";
const NET: &str = "crates/mship-devices/src/bin/net.rs; journalctl -u mship-net";
const CARD: &str = "the VM's log for crosvm's virtio-net errors; `ip -s link show` of its tap (/run/mothership/vmnet/)";
/// below this the path is broken, not slow: the endpoint is on the same phone, no radio is involved
const MIN_MBIT: f64 = 50.0;

pub fn cases() -> Vec<Case> {
    vec![
        Case { name: "service: forwarding, NAT chain and DHCP server are there", what: "No VM can get internet from the phone", level: Level::Host, run: |c| done(service(c, &Phone)) },
        Case { name: "internet: a token out through NAT and back", what: "The VM has no internet although it was given it", level: Level::Data, run: |c| done(token(c, &Phone)) },
        Case { name: "DHCP lease: address, gateway, DNS", what: "The VM never gets an address, or one that doesn't work", level: Level::Data, run: |c| done(lease_case(c, &Phone)) },
        Case { name: "transfer: both directions, unchanged, with speed", what: "Downloads in the VM are slow, stall or arrive damaged", level: Level::Data, run: |c| done(transfer(c, &Phone)) },
        Case { name: "MTU: full-size packets both ways", what: "Some sites and VPNs hang in the VM while others work", level: Level::Data, run: |c| done(mtu(c, &Phone)) },
        Case { name: "real uplink: the leased DNS servers answer the VM", what: "The VM has no internet while the phone has", level: Level::Data, run: |c| done(uplink(c, &Phone)) },
        Case { name: "isolation: no other VM's card is live", what: "Two VMs could reach each other through the phone", level: Level::Data, run: |c| done(isolation(c, &Phone)) },
        Case { name: "release: an open stream stops and the card is blank", what: "A VM keeps using the internet after it was taken away", level: Level::Lifecycle, run: |c| done(release(c, &Phone)) },
        Case { name: "carrier: the guest sees the link come and go", what: "Android stays on a dead connection instead of switching to Wi-Fi", level: Level::Lifecycle, run: |c| done(carrier(c)) },
        Case { name: "killed VM: rules and DHCP server are gone", what: "A crashed VM leaves its network behind on the phone", level: Level::Lifecycle, run: |c| done(killed(c, &Phone)) },
    ]
}

/// A VM's internet card on the host.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tap {
    pub exists: bool,
    pub up: bool,
    pub addrs: Vec<String>,
    /// frames the card lost: errors + drops, both directions
    pub lost: u64,
}

/// What the cases look at on the phone; a fake in the tests.
pub trait Net {
    fn outside(&self) -> Result<Endpoint, String>;
    /// sockets on the VM's gateway address
    fn gateway(&self, addr: &str) -> Result<Endpoint, String> {
        Endpoint::on(addr).map_err(|e| format!("listen on {addr}: {e}"))
    }
    /// how much is sent each way
    fn length(&self) -> Length {
        Length::Time(Duration::from_millis(1500))
    }
    /// the time a stream took, as measured
    fn took(&self, ms: u64) -> u64 {
        ms
    }
    fn nat_source(&self) -> String;
    fn tap(&self, name: &str) -> Tap;
    /// `iptables -S` of our chain in a table; Err: no such chain
    fn rules(&self, table: &str, chain: &str) -> Result<Vec<String>, String>;
    /// a DHCP server runs for the VM
    fn dhcp_server(&self, vm: &str) -> bool;
    fn cards(&self) -> Vec<vmnet::VmNet>;
    /// crosvm's "failed to write frame to tap" lines
    fn tap_write_errors(&self, dir: &std::path::Path) -> usize;
}

struct Phone;

impl Net for Phone {
    fn outside(&self) -> Result<Endpoint, String> {
        Endpoint::outside()
    }

    fn nat_source(&self) -> String {
        HOST.into()
    }

    fn tap(&self, name: &str) -> Tap {
        let d = std::path::Path::new("/sys/class/net").join(name);
        let rd = |f: &str| std::fs::read_to_string(d.join(f)).unwrap_or_default().trim().to_string();
        let flags = u32::from_str_radix(rd("flags").trim_start_matches("0x"), 16).unwrap_or(0);
        let addrs = sh("ip", &["-4", "-o", "addr", "show", "dev", name]).unwrap_or_default();
        Tap {
            exists: d.exists(),
            up: flags & 1 != 0,
            addrs: addrs.lines().filter_map(|l| l.split_whitespace().skip_while(|w| *w != "inet").nth(1)).map(String::from).collect(),
            lost: ["rx_errors", "tx_errors", "rx_dropped", "tx_dropped"].iter().filter_map(|f| rd(&format!("statistics/{f}")).parse::<u64>().ok()).sum(),
        }
    }

    fn rules(&self, table: &str, chain: &str) -> Result<Vec<String>, String> {
        sh("iptables-legacy", &["-t", table, "-S", chain]).map(|t| t.lines().filter(|l| l.starts_with("-A")).map(String::from).collect())
    }

    fn dhcp_server(&self, vm: &str) -> bool {
        std::fs::read_to_string(format!("/run/mothership/net-{vm}.dnsmasq.pid"))
            .is_ok_and(|p| std::fs::read_to_string(format!("/proc/{}/comm", p.trim())).is_ok_and(|c| c.trim() == "dnsmasq"))
    }

    fn cards(&self) -> Vec<vmnet::VmNet> {
        vmnet::all()
    }

    fn tap_write_errors(&self, dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir).into_iter().flatten().flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
            .filter_map(|e| std::fs::read(e.path()).ok())
            .map(|t| String::from_utf8_lossy(&t).matches("failed to write frame to tap").count())
            .sum()
    }
}

// ---------------------------------------------------------------- steps

fn here(c: &dyn Ctx) -> Step<Value> {
    let all = c.handles("net-shared");
    handle(&all, "internet:uplink").cloned().ok_or(Outcome::NotHere { why: "no handle internet:uplink is published (mship-net)".into() })
}

fn guest(c: &mut dyn Ctx, command: &str, args: Value) -> Step<Value> {
    c.guest(&format!("net-shared.{command}"), args).map_err(|e| fail(format!("in the guest, {command}: {e}"), CARD))
}

struct Leased {
    dev: String,
    mtu: u64,
    tap: String,
    lease: Value,
    bad_checksums: u64,
}

fn card(c: &dyn Ctx, n: &dyn Net) -> Step<vmnet::Nic> {
    let vm = c.vm().name;
    n.cards().iter().find(|v| v.vm == vm).and_then(|v| v.card(GROUP)).cloned()
        .ok_or_else(|| fail(format!("{vm} has no internet card (/run/mothership/vmnet/{vm}.json)"), "mothershipd vms.rs, crates/mship-host/src/vmnet.rs"))
}

/// The guest's interface for the card (by its MAC): (name, MTU).
fn guest_dev(c: &mut dyn Ctx, mac: &str) -> Step<(String, u64)> {
    let v = guest(c, "cards", json!({}))?;
    v["cards"].as_array().into_iter().flatten().find(|x| x["mac"] == mac)
        .map(|x| (x["dev"].as_str().unwrap_or("").to_string(), x["mtu"].as_u64().unwrap_or(1500)))
        .ok_or_else(|| fail(format!("the guest has no card with the MAC {mac}; it has {}", v["cards"]), "mship-launch net_args (crosvm --net)"))
}

/// Attached, with an address.
fn connect(c: &mut dyn Ctx, n: &dyn Net) -> Step<Leased> {
    here(c)?;
    attach(c, GROUP, NET)?;
    let nic = card(c, n)?;
    let (dev, mtu) = guest_dev(c, &nic.mac)?;
    let r = guest(c, "dhcp", json!({"dev": dev, "timeout_ms": 8000}))?;
    if r["lease"].is_null() {
        let t = n.tap(&nic.tap);
        return Err(fail(
            format!("no DHCP lease in 8 s (offered: {}, answers with a bad checksum: {}); on the host: tap {} up {}, addresses {:?}, DHCP server {}",
                    r["offered"], r["bad_checksums"], nic.tap, t.up, t.addrs, n.dhcp_server(&c.vm().name)),
            if r["bad_checksums"].as_u64() > Some(0) { "net.rs attach: `ethtool -K <tap> tx off`" } else { "net.rs attach (its commands' failures are not reported); /run/mothership/net-<vm>.dnsmasq.log" }));
    }
    Ok(Leased { dev, mtu, tap: nic.tap, bad_checksums: r["bad_checksums"].as_u64().unwrap_or(0), lease: r["lease"].clone() })
}

fn outside(n: &dyn Net) -> Step<Endpoint> {
    n.outside().map_err(|e| fail(format!("the test's own network on the host could not be made: {e}"), "the kernel needs veth and network namespaces (CONFIG_VETH, CONFIG_NET_NS)"))
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// A random token to an endpoint and back: both ends must have it.
fn token_to(c: &mut dyn Ctx, e: &Endpoint, whither: &str, look: &str) -> Step<Seen> {
    let t = random::<16>();
    let far = e.serve(Role::Echo(t.len()));
    let r = c.guest("net-shared.echo", json!({"to": e.tcp_addr(), "token": hex(&t)}));
    let seen = far.join().unwrap_or(Err("test thread died".into()));
    match (r, seen) {
        (Ok(r), Ok(s)) if s.token == t && unhex(text(&r["answer"])) == t => Ok(s),
        (r, s) => Err(fail(
            format!("a token sent to {whither} ({}): the guest says {}; that side says {}", e.tcp_addr(),
                    r.map_or_else(|e| e, |v| format!("answer {}", v["answer"])), s.map_or_else(|e| e, |s| format!("got {} from {}", hex(&s.token), s.peer))),
            look)),
    }
}

// ---------------------------------------------------------------- cases

fn service(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let h = here(c)?;
    if h["contract"] != "mship.net-shared" || !h["versions"].as_array().is_some_and(|v| v.contains(&json!("1.0"))) || h["caps"]["ipv4"] != true {
        return Err(fail(format!("internet:uplink should serve mship.net-shared 1.0 with ipv4; it says {h}"), NET));
    }
    for (table, hook) in [("filter", "FORWARD"), ("nat", "POSTROUTING")] {
        let look = "mship-system net.rs (mship-vm-net.service), the kernel's iptables modules";
        n.rules(table, "MSHIP_VM").map_err(|e| fail(format!("no chain MSHIP_VM in {table}: {e}"), look))?;
        if !n.rules(table, hook).unwrap_or_default().iter().any(|r| r.ends_with("-j MSHIP_VM")) {
            return Err(fail(format!("{table} {hook} doesn't go through MSHIP_VM: a VM's rules have no effect"), look));
        }
    }
    let status = mship_core::ctl::request(text(&h["control"]["socket"]), "status", Duration::from_secs(3))
        .map_err(|e| fail(format!("mship-net doesn't answer on {}: {e}", h["control"]["socket"]), NET))?;
    for (tool, arg) in [("dnsmasq", "--version"), ("ethtool", "--version")] {
        sh(tool, &[arg]).map_err(|e| fail(format!("mship-net needs {tool}: {e}"), "the root's packages"))?;
    }
    Ok(format!("chains hooked in filter and nat, dnsmasq and ethtool run, status {status}"))
}

fn token(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let l = connect(c, n)?;
    let gw = text(&l.lease["gateway"]).to_string();
    let g = n.gateway(&gw).map_err(|e| fail(format!("the lease's gateway {gw} isn't the phone: {e}"), NET))?;
    token_to(c, &g, "the phone itself (its card)", CARD)?;
    let o = outside(n)?;
    let s = token_to(c, &o, "a network behind the phone", "forwarding: `iptables-legacy -S MSHIP_VM`, /proc/sys/net/ipv4/ip_forward, FORWARD's other rules")?;
    if s.peer != n.nat_source() {
        return Err(fail(format!("outside, the VM should appear as the phone ({}); it appears as {}", n.nat_source(), s.peer), "NAT: `iptables-legacy -t nat -S MSHIP_VM`"));
    }
    Ok(format!("16 random bytes to the phone ({gw}) and to a network behind it and back; seen there as {} (NAT)", s.peer))
}

fn lease_case(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let l = connect(c, n)?;
    lease_verdict(&l.lease, l.bad_checksums, c.vm().cid, &n.tap(&l.tap).addrs)
}

fn lease_verdict(l: &Value, bad: u64, cid: u32, tap_addrs: &[String]) -> Step<String> {
    let (host, guest, prefix) = vmnet::internet_addrs(cid);
    let want = json!({"address": guest, "mask": "255.255.255.0", "gateway": host});
    for k in ["address", "mask", "gateway"] {
        if l[k] != want[k] {
            return Err(fail(format!("DHCP {k}: expected {}, the guest got {}", want[k], l[k]), NET));
        }
    }
    if !tap_addrs.contains(&format!("{host}/{prefix}")) {
        return Err(fail(format!("the gateway {host} should be on the VM's tap; it has {tap_addrs:?}"), NET));
    }
    if l["dns"].as_array().is_none_or(|d| d.is_empty()) {
        return Err(fail("the lease names no DNS server", NET));
    }
    if bad > 0 {
        return Err(fail(format!("{bad} DHCP answers had an unfinished UDP checksum: clients that read raw frames (connman, busybox) drop them"), "net.rs attach: `ethtool -K <tap> tx off`"));
    }
    Ok(format!("{} / {} by {} in {} ms, DNS {}, {} s", l["address"], l["mask"], l["gateway"], l["after_ms"], l["dns"], l["seconds"]))
}

fn mbit(bytes: u64, ms: u64) -> f64 {
    bytes as f64 * 8.0 / 1000.0 / ms.max(1) as f64
}

fn transfer(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let l = connect(c, n)?;
    let o = outside(n)?;
    let (before, errors) = (n.tap(&l.tap).lost, n.tap_write_errors(&c.vm().dir));
    let seed = u64::from_le_bytes(random()) >> 12;
    let far = o.serve(Role::Sink(seed));
    let mut upload = json!({"to": o.tcp_addr(), "seed": seed});
    match n.length() {
        Length::Time(d) => upload["ms"] = json!(d.as_millis() as u64),
        Length::Bytes(b) => upload["bytes"] = json!(b),
    }
    let r = guest(c, "upload", upload)?;
    let seen = far.join().unwrap_or(Err("test thread died".into())).map_err(|e| fail(format!("upload: {e}"), CARD))?;
    let up = stream_verdict("upload", r["sent"].as_u64().unwrap_or(0), seen.bytes, n.took(seen.ms), seen.bad_at, &r["error"])?;
    let far = o.serve(Role::Source(seed ^ 0xffff0, n.length()));
    let r = guest(c, "download", json!({"to": o.tcp_addr(), "seed": seed ^ 0xffff0}))?;
    let sent = far.join().unwrap_or(Err("test thread died".into())).map_err(|e| fail(format!("download: {e}"), CARD))?;
    let down = stream_verdict("download", sent.bytes, r["received"].as_u64().unwrap_or(0), n.took(r["ms"].as_u64().unwrap_or(0)), r["bad_at"].as_u64(), &r["error"])?;
    let new = n.tap_write_errors(&c.vm().dir).saturating_sub(errors);
    if new > 0 {
        return Err(fail(format!("crosvm could not write {new} frames to the attached card"), "with the card up this is an offload the tap refuses (crosvm's virtio-net, TUNSETOFFLOAD); down, frames sent while blank are expected"));
    }
    Ok(format!("VM to outside {up:.0} Mbit/s, outside to VM {down:.0} Mbit/s, every byte as sent; {} frames lost on the tap", n.tap(&l.tap).lost.saturating_sub(before)))
}

/// Mbit/s of a stream that arrived whole.
fn stream_verdict(way: &str, sent: u64, got: u64, ms: u64, bad_at: Option<u64>, error: &Value) -> Step<f64> {
    if let Some(at) = bad_at {
        return Err(fail(format!("{way}: byte {at} of {got} arrived changed"), "segmentation or checksum offload between the guest's virtio-net, crosvm and the tap"));
    }
    if sent == 0 || got != sent || !error.is_null() {
        return Err(fail(format!("{way}: {sent} bytes were sent, {got} arrived ({error})"), CARD));
    }
    let m = mbit(got, ms);
    if m < MIN_MBIT {
        return Err(fail(format!("{way}: {m:.1} Mbit/s within the phone, at least {MIN_MBIT:.0} expected"), CARD));
    }
    Ok(m)
}

fn mtu(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let l = connect(c, n)?;
    let o = outside(n)?;
    let echo = o.udp_echo();
    let full = l.mtu - 28; // IPv4 and UDP headers
    for len in [32, 1200, full] {
        let r = guest(c, "udp", json!({"to": o.udp_addr(), "len": len, "seed": len + 7}))?;
        if r["answered"] != true || r["same"] != true {
            return Err(fail(format!("a {}-byte packet (the guest's MTU is {}) should come back unchanged; guest: {r}; sizes seen outside: {:?}", len + 28, l.mtu, echo.sizes.lock().unwrap()), "the MTUs of the guest's card and its tap; checksum offload"));
        }
    }
    Ok(format!("packets of 60, 1228 and {} bytes (the guest's MTU) out and back, unfragmented and unchanged", l.mtu))
}

/// Mobile data costs money and is off limits.
fn cellular(dev: &str) -> bool {
    ["wwan", "rmnet", "qmapmux", "ppp", "ccmni"].iter().any(|p| dev.starts_with(p))
}

fn dns_from_host(server: &str) -> bool {
    let Ok(s) = UdpSocket::bind("0.0.0.0:0") else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let q = b"\x4d\x53\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01";
    (0..2).any(|_| s.send_to(q, (server, 53)).is_ok() && s.recv(&mut [0u8; 1500]).is_ok_and(|n| n > 12))
}

fn uplink(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let route = sh("ip", &["-4", "route", "get", "1.1.1.1"]).unwrap_or_default();
    let Some(dev) = route.split_whitespace().skip_while(|w| *w != "dev").nth(1).map(String::from) else {
        return Err(Outcome::Manual { todo: "The phone has no uplink now: connect it to Wi-Fi and run this again (the handle itself is judged by the other cases).".into() });
    };
    if cellular(&dev) {
        return Err(Outcome::Manual { todo: format!("The phone's uplink is mobile data ({dev}), which tests don't use: connect it to Wi-Fi and run this again.") });
    }
    let l = connect(c, n)?;
    let servers: Vec<String> = l.lease["dns"].as_array().into_iter().flatten().map(|s| text(s).to_string()).collect();
    let r: Vec<(String, bool, Result<Value, String>)> = servers.iter()
        .map(|s| (s.clone(), dns_from_host(s), c.guest("net-shared.dns", json!({"server": s, "name": "example.com"}))))
        .collect();
    uplink_verdict(&dev, &r)
}

fn uplink_verdict(dev: &str, r: &[(String, bool, Result<Value, String>)]) -> Step<String> {
    if let Some((s, _, Err(e))) = r.iter().find(|(_, host, g)| *host && g.is_err()) {
        return Err(fail(format!("DNS server {s} answers the phone (over {dev}) but not the VM: {e}"), "NAT towards the uplink: `iptables-legacy -t nat -vS MSHIP_VM`, policy routing (`ip rule`)"));
    }
    let ok: Vec<&str> = r.iter().filter(|(_, h, g)| *h && g.is_ok()).map(|x| x.0.as_str()).collect();
    if ok.is_empty() {
        return Err(Outcome::Manual { todo: format!("The leased DNS servers don't answer the phone itself over {dev} (no internet there, or the network blocks them): try another Wi-Fi network.") });
    }
    Ok(format!("DNS answers from {} in the VM over {dev}", ok.join(" and ")))
}

fn isolation(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    here(c)?;
    attach(c, GROUP, NET)?;
    let me = c.vm().name;
    let mut blank = vec![];
    for v in n.cards().iter().filter(|v| v.vm != me) {
        let Some(k) = v.card(GROUP) else { continue };
        let t = n.tap(&k.tap);
        if t.up || !t.addrs.is_empty() {
            return Err(fail(format!("{me} holds the internet, yet {}'s card {} is live (up {}, addresses {:?})", v.vm, k.tap, t.up, t.addrs), NET));
        }
        blank.push(format!("{} ({})", v.vm, k.tap));
    }
    if blank.is_empty() {
        return Err(Outcome::NotHere { why: "no other VM is running".into() });
    }
    Ok(format!("while {me} has the internet, the cards of {} are down, without an address", blank.join(", ")))
}

/// Nothing of the VM's network is left on the host.
fn blank(n: &dyn Net, vm: &str, tap: &str) -> Result<(), String> {
    let t = n.tap(tap);
    if t.up || !t.addrs.is_empty() {
        return Err(format!("tap {tap} should be down without an address: up {}, addresses {:?}", t.up, t.addrs));
    }
    for table in ["filter", "nat"] {
        let r = n.rules(table, "MSHIP_VM")?;
        if !r.is_empty() {
            return Err(format!("{table} MSHIP_VM should be empty: {r:?}"));
        }
    }
    if n.dhcp_server(vm) { Err("the VM's DHCP server still runs".into()) } else { Ok(()) }
}

fn release(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    let l = connect(c, n)?;
    let o = outside(n)?;
    let far = o.count();
    guest(c, "pump", json!({"to": o.tcp_addr()}))?;
    if !until(Duration::from_secs(3), || far.bytes() > 20_000) {
        return Err(fail(format!("a steady stream from the guest: only {} bytes arrived in 3 s", far.bytes()), CARD));
    }
    c.detach(GROUP).map_err(|e| fail(format!("taking the internet back: {e}"), NET))?;
    std::thread::sleep(Duration::from_millis(300)); // what was in flight
    let at = far.bytes();
    std::thread::sleep(Duration::from_secs(1));
    let after = far.bytes() - at;
    let _ = c.guest("net-shared.pump_stop", json!({}));
    if after > 0 {
        return Err(fail(format!("{after} bytes of an open stream still got out in the second after the release"), "net.rs detach (chain MSHIP_VM), FORWARD's policy"));
    }
    blank(n, &c.vm().name, &l.tap).map_err(|e| fail(e, "net.rs detach"))?;
    let r = guest(c, "dhcp", json!({"dev": l.dev, "timeout_ms": 1500, "configure": false}))?;
    if !r["lease"].is_null() {
        return Err(fail(format!("a released card still gets a lease: {}", r["lease"]), "net.rs stop_dhcp"));
    }
    Ok(format!("an open stream stopped after {at} bytes; tap down, no address, no rules, no DHCP answer"))
}

fn carrier(c: &mut dyn Ctx) -> Step<String> {
    here(c)?;
    let vm = c.vm().name;
    let mac = vmnet::load(&vm).and_then(|v| v.card(GROUP).map(|k| k.mac.clone())).ok_or_else(|| fail(format!("{vm} has no internet card"), NET))?;
    carrier_of(c, &mac)
}

fn carrier_of(c: &mut dyn Ctx, mac: &str) -> Step<String> {
    let (dev, _) = guest_dev(c, mac)?;
    let wait = |c: &mut dyn Ctx, want: u64| -> Step<Value> {
        let mut v = Value::Null;
        until(Duration::from_secs(3), || {
            v = c.guest("net-shared.cards", json!({})).ok()
                .and_then(|r| r["cards"].as_array()?.iter().find(|x| x["dev"] == dev.as_str()).map(|x| x["carrier"].clone())).unwrap_or_default();
            v == want
        });
        Ok(v)
    };
    attach(c, GROUP, NET)?;
    // brings the link up, without which there is no carrier to read
    guest(c, "dhcp", json!({"dev": dev, "timeout_ms": 1500, "configure": false}))?;
    let on = wait(c, 1)?;
    c.detach(GROUP).map_err(|e| fail(format!("taking the internet back: {e}"), NET))?;
    let off = wait(c, 0)?;
    if on != 1 || off != 0 {
        return Err(fail(format!("carrier in the guest: attached 1 expected, {on} read; released 0 expected, {off} read"),
                        "crosvm's virtio-net doesn't pass the tap's carrier on (VIRTIO_NET_F_STATUS): the gap named in docs/contracts/mship.net-shared-1.md"));
    }
    Ok("carrier 1 while attached, 0 after the release".into())
}

fn killed(c: &mut dyn Ctx, n: &dyn Net) -> Step<String> {
    here(c)?;
    attach(c, GROUP, NET)?;
    let tap = card(c, n)?.tap;
    if n.rules("nat", "MSHIP_VM").map_or(true, |r| r.is_empty()) {
        return Err(fail("attached, but nat MSHIP_VM has no rule", NET));
    }
    c.kill_vm().map_err(|e| fail(format!("killing the VM: {e}"), "the harness"))?;
    let vm = c.vm().name;
    let mut last = Ok(());
    let ok = until(Duration::from_secs(10), || {
        last = blank(n, &vm, &tap);
        last.is_ok()
    });
    let gone = !n.tap(&tap).exists;
    let _ = c.start_vm();
    if !ok {
        return Err(fail(format!("10 s after the VM was killed: {}", last.unwrap_err()), "mothershipd's release on a VM's end (handover.rs), net.rs detach"));
    }
    Ok(format!("rules and DHCP server gone, the card {}", if gone { "removed" } else { "blank" }))
}

#[cfg(test)]
mod tests;
