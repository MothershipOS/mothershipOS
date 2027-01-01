//! mship-modem: the phone's modem (root), the mship.modem 1.x contract (docs/contracts/mship.modem-1.md).
//!
//! Two kinds of modem, told apart by what is there: an external one on PCIe/MHI (an SDX55, booted by the kernel's Sahara
//! server) and one inside the SoC. What it needs of its host:
//! - **files**: an external modem's remote file system over QRTR TFTP (`tftp`): configuration from the firmware directory,
//!   its own files in /var/lib/mothership/modem/readwrite. Without answers it resets itself.
//! - **NV**: what it syncs back goes to its NV partitions (`efs`).
//! - **SIM**: a card's USIM application initializes only once a provisioning session is bound to it: done whenever
//!   a card shows up (QMI UIM).
//! - **radio**: switched on where the modem starts with it off, if the port says so (`power`).
//! - **data**: the host's own mobile data while no VM holds the modem: a QMI WDS session on QMAP mux 1, the rmnet
//!   link `cell0` on the modem's data device (`endpoint`), default route with metric 700 (Wi-Fi stays preferred).
//!
//! A modem that stops answering is noticed (`health`): nothing more is sent to it, and the handle goes.
//!
//! The handle `cellular` (group `cellular`, exclusive) lends the modem to a VM: its stock radio stack talks to the
//! modem slot (`at`) in the Cuttlefish modem simulator's dialect (`radio`), answered from the modem's state over QMI
//! (`nas`: network and signal; WMS: incoming SMS; VOICE: call events) or passed to the modem's AT port where it is
//! standard 27.007. Its data calls are sessions on their own mux (`cellvm<cid>`) routed to the VM's data NIC
//! (the holder's `cellular` card: mship_core::vmnet), in the kernel. While lent, the host has no mobile data.
//!
//! Control: datagrams on /run/mothership/modem.sock, one reply each: `attach <vm>` (by its directory name),
//! `detach <vm> [user|screen|stop|revoked|gone]`, `status`, `calls` (how many there are; only asks), `end-calls` (every call there is, whoever's: `no calls left` only
//! once the modem has said so; `mship-modem end-calls` sends it). Configuration (optional): /etc/mothership/modem.json
//! `{"host_data": true, "profile": 1, "online": false, "boots_in": <mode>}`; the phone's own: device.json `modem`.

mod at;
mod efs;
mod endpoint;
mod hangup;
mod health;
mod nas;
mod power;
mod radio;
mod sms;
mod store;
mod tftp;

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use mship_devices::qrtr::{PATIENCE, PORT_CTRL, QmiClient, QmiMsg, Qrtr, ctrl, ctrl_packet, tlv, tlv_u8, tlv_u32};
use mship_core::handle::{Direction, Handle, Progress, Report};
use mship_devices::{for_session, fresh, log, poll, publish_handles, read_uevent, uevents};
use serde_json::{Value, json};

const CONF: &str = "/etc/mothership/modem.json";
const CTL: &str = "/run/mothership/modem.sock";
const STATE: &str = "/var/lib/mothership/modem";
/// The modem's files it reads over TFTP: device.json modem.firmware (the port's), else /lib/firmware/mothership/modem
fn firmware() -> std::path::PathBuf {
    mship_core::device::conf()["modem"]["firmware"].as_str().unwrap_or("/lib/firmware/mothership/modem").into()
}
const REASONS: &[&str] = &["user", "screen", "stop", "revoked", "gone"];

/// QMI services
const WDS: u32 = 0x01;
const DMS: u32 = 0x02;
const NAS: u32 = 0x03;
const WMS: u32 = 0x05;
const VOICE: u32 = 0x09;
const UIM: u32 = 0x0b;
const WDA: u32 = 0x1a;
const DPM: u32 = 0x2f;
const TIMEOUT: Duration = Duration::from_secs(10);

/// Guests' commands are answered without an AT port, over QMI alone: then a modem without one is offered too.
const COMMANDS_OVER_QMI: bool = false;
const HOST_IF: &str = "cell0";
const HOST_MUX: u8 = 1;
const HOST_METRIC: &str = "700";
/// how long the network takes to release the host's session (a VM's session on the same APN is refused meanwhile)
const HOST_RELEASE: Duration = Duration::from_secs(5);
/// Android 17's radio HAL gives up on an answer after 3 s and connects anew.
const AT_ONCE: Duration = Duration::from_secs(2);
/// a VM's context <cid>: mux VM_MUX + cid, link cellvm<cid>, routing table VM_TABLE + cid
const VM_MUX: u8 = 10;
const VM_TABLE: u32 = 1700;
/// The holder's mobile data card (mship_core::vmnet)
fn data_tap(vm: &str) -> Option<String> {
    mship_core::vmnet::load(vm)?.card("cellular").map(|n| n.tap.clone())
}
const CHAIN: &str = "MSHIP_CELL";
/// legacy iptables (the kernel has no nf_tables)
const IPT: &str = "iptables-legacy";
/// other services change rules too: wait for the lock (seconds), or the rule is lost
const IPT_WAIT: [&str; 2] = ["-w", "5"];

fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let wait: &[&str] = if cmd == IPT { &IPT_WAIT } else { &[] };
    let o = Command::new(cmd).args(wait).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if o.status.success() { Ok(()) } else { Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())) }
}

fn sysctl(key: &str, v: &str) {
    let _ = std::fs::write(format!("/proc/sys/{}", key.replace('.', "/")), v);
}

fn exists(dev: &str) -> bool {
    Path::new("/sys/class/net").join(dev).exists()
}

/// The vsock CID a VM runs with (mship_core::vmnet). None: it doesn't run.
fn vm_cid(name: &str) -> Option<u32> {
    mship_core::vmnet::cid(name)
}

// ---------------------------------------------------------------- SIM

struct App {
    kind: u8,
    state: u8,
    aid: Vec<u8>,
}

struct Card {
    present: bool,
    apps: Vec<App>,
}

/// UIM card status (TLV 0x10): the primary GW session's index (0xffff: none) and the cards by slot.
fn card_status(v: &[u8]) -> Option<(u16, Vec<Card>)> {
    let mut i = 0;
    let mut take = |n: usize| {
        let s = v.get(i..i + n);
        i += n;
        s
    };
    let gw = u16::from_le_bytes(take(2)?.try_into().ok()?);
    take(6)?;
    let mut cards = vec![];
    for _ in 0..take(1)?[0] {
        let c = take(6)?; // state, UPIN state/retries, UPUK retries, error, number of applications
        let mut apps = vec![];
        for _ in 0..c[5] {
            let a = take(7)?; // type, state, perso state/feature/retries/unblock retries, AID length
            let aid = take(a[6] as usize)?.to_vec();
            take(7)?; // UPIN replaces PIN1, PIN1/PUK1/PIN2/PUK2 states and retries
            apps.push(App { kind: a[0], state: a[1], aid });
        }
        cards.push(Card { present: c[0] == 1, apps });
    }
    Some((gw, cards))
}

// ---------------------------------------------------------------- data sessions

struct Session {
    wds: QmiClient,
    handle: u32,
    iface: String,
    addr: Ipv4Addr,
    prefix: u32,
    gw: Ipv4Addr,
    dns: Vec<Ipv4Addr>,
    mtu: u32,
    /// a VM's call: the VM's mobile data tap
    tap: String,
    /// a VM's call that was set up again after a restart of this service: as the VM still knows it, with its old address
    known: Option<radio::Active>,
}

impl Session {
    fn active(&self) -> radio::Active {
        self.known.clone().unwrap_or_else(|| radio::Active {
            address: format!("{}/{}", self.addr, self.prefix),
            gateway: self.gw.to_string(),
            dns: self.dns.iter().map(|d| d.to_string()).collect(),
        })
    }

    /// End it at the modem (closing the client would too).
    fn stop(&mut self) {
        let _ = self.wds.request(0x21, &[tlv_u32(0x01, self.handle)], Duration::from_secs(5));
    }
}

/// A VM's data call, kept over a restart of this service.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Call {
    context: radio::Context,
    active: radio::Active,
}

/// How long a VM's call is waited for, when it has to be set up.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Patience {
    /// until it is up
    Long,
    /// AT_ONCE
    Short,
    /// nobody waits: it is looked at again
    None,
}

/// between two tries to set a VM's call up again
const RESUME_AGAIN: Duration = Duration::from_secs(10);

/// Where a session that is still starting arrives.
type Starting = std::sync::mpsc::Receiver<Result<Session, String>>;

/// What a session connects to.
enum Target<'a> {
    /// a 3GPP profile of the modem's
    Profile(u8),
    /// an APN (the VM's contexts: the modem's profiles stay as they are)
    Apn(&'a str),
}

/// A session, bound to QMAP mux `mux` (its rmnet link `iface`, up).
fn start_session(wds_at: (u32, u32), ep: &endpoint::Endpoint, target: Target, mux: u8, iface: &str) -> Result<Session, String> {
    if !exists(iface) {
        run("ip", &ep.link(iface, mux).iter().map(String::as_str).collect::<Vec<_>>())?;
    }
    let mut wds = QmiClient::new(WDS, wds_at.0, wds_at.1).map_err(|e| e.to_string())?;
    let (msg, tlvs) = ep.bind(mux);
    wds.request(msg, &tlvs, TIMEOUT)?;
    // start network: profile or APN, IPv4
    let to = match target {
        Target::Profile(p) => tlv_u8(0x31, p),
        Target::Apn(a) => tlv(0x14, a.as_bytes()),
    };
    let r = wds.request(0x20, &[to, tlv_u8(0x19, 4)], Duration::from_secs(60))?;
    let handle = r.u32(0x01).ok_or("start network: no packet data handle")?;
    // current settings: DNS, IP address, gateway, MTU
    let s = wds.request(0x2d, &[tlv_u32(0x10, 0x10 | 0x100 | 0x200 | 0x2000)], TIMEOUT)?;
    let ip = |t| s.u32(t).map(Ipv4Addr::from);
    let addr = ip(0x1e).ok_or("no IPv4 address")?;
    let mask = s.u32(0x21).unwrap_or(u32::MAX);
    let mut ses = Session {
        wds, handle, iface: iface.into(), addr, prefix: mask.count_ones(), gw: ip(0x20).unwrap_or(Ipv4Addr::UNSPECIFIED),
        dns: [ip(0x15), ip(0x16)].into_iter().flatten().collect(),
        mtu: ep.mtu(s.u32(0x29).filter(|m| *m >= 576).unwrap_or(1500), Path::new(endpoint::NET)),
        tap: String::new(),
        known: None,
    };
    if let Err(e) = run("ip", &["link", "set", iface, "mtu", &ses.mtu.to_string(), "up"]) {
        ses.stop();
        return Err(e);
    }
    Ok(ses)
}

fn host_up(s: &Session) -> Result<(), String> {
    run("ip", &["addr", "replace", &format!("{}/{}", s.addr, s.prefix), "dev", &s.iface])?;
    run("ip", &["route", "replace", "default", "dev", &s.iface, "metric", HOST_METRIC])?;
    if Path::new("/run/systemd/resolve").exists() && !s.dns.is_empty() {
        let mut a = vec!["dns".to_string(), s.iface.clone()];
        a.extend(s.dns.iter().map(|d| d.to_string()));
        let _ = run("resolvectl", &a.iter().map(String::as_str).collect::<Vec<_>>());
    }
    Ok(())
}

fn host_down(iface: &str) {
    let _ = run("ip", &["route", "del", "default", "dev", iface]);
    let _ = run("ip", &["addr", "flush", "dev", iface]);
    if Path::new("/run/systemd/resolve").exists() {
        let _ = run("resolvectl", &["revert", iface]);
    }
}

/// A VM context's packets between its data NIC and its rmnet link, in the kernel: the guest's address routed to the
/// tap, its traffic out of the link (its own routing table), forwarding allowed for exactly that address; the host
/// answers the guest's ARP for anything (proxy ARP), so the guest needs no real gateway.
fn vm_route(cid: u8, s: &Session, up: bool) {
    let active = s.active();
    if !s.tap.is_empty() {
        route(cid, &s.tap, &s.iface, active.address.split('/').next().unwrap_or_default(), &s.addr.to_string(), up);
    }
}

/// `a`: the address the VM has, `new`: the network's for it; the same but after a restart of this service with the call up.
fn route(cid: u8, tap: &str, iface: &str, a: &str, new: &str, up: bool) {
    let table = (VM_TABLE + cid as u32).to_string();
    let (rt, ipt) = if up { ("replace", "-A") } else { ("del", "-D") };
    if up {
        forward_first();
        // the VM's card has carrier while a data call is routed to it (blank otherwise: mship_core::vmnet)
        let _ = run("ip", &["link", "set", tap, "up"]);
        sysctl(&format!("net.ipv4.conf.{tap}.proxy_arp"), "1");
        sysctl(&format!("net.ipv4.conf.{}.rp_filter", iface), "0");
        let _ = run("ip", &["rule", "del", "from", a, "iif", tap, "table", &table]);
    }
    let rule = if up { "add" } else { "del" };
    let tbl = format!("{a}/32");
    let mut steps: Vec<(&str, Vec<&str>)> = vec![
        ("ip", vec!["rule", rule, "from", a, "iif", tap, "table", &table, "priority", &table]),
        ("ip", vec!["route", rt, &tbl, "dev", tap]),
        ("ip", vec!["route", rt, "default", "dev", iface, "table", &table]),
        (IPT, vec![ipt, CHAIN, "-i", tap, "-o", iface, "-s", a, "-j", "ACCEPT"]),
        (IPT, vec![ipt, CHAIN, "-i", iface, "-o", tap, "-d", a, "-j", "ACCEPT"]),
    ];
    if a != new {
        // the VM keeps the address of its call from before the restart; the network knows the new one
        if up && run(IPT, &["-t", "nat", "-N", CHAIN]).is_ok() {
            steps.push((IPT, vec!["-t", "nat", "-A", "POSTROUTING", "-j", CHAIN]));
        }
        steps.push((IPT, vec!["-t", "nat", ipt, CHAIN, "-s", a, "-o", iface, "-j", "SNAT", "--to-source", new]));
    }
    for (cmd, args) in steps {
        // taking a context down: whatever is already gone is fine; bringing it up: every step is needed
        if let Err(e) = run(cmd, &args)
            && up
        {
            log(format!("data: context {cid} route: {e}"));
        }
    }
}

/// Our jump at the head of FORWARD: mship-vm-net inserts its own chain at the head too (it drops whatever the VM taps
/// forward), and it may do so after us; called again whenever a VM context comes up.
fn forward_first() {
    while run(IPT, &["-D", "FORWARD", "-j", CHAIN]).is_ok() {}
    if let Err(e) = run(IPT, &["-I", "FORWARD", "1", "-j", CHAIN]) {
        log(format!("firewall: {e}"));
    }
}

/// What a previous run left of the VMs' data paths (sessions end with the process, their routes don't): our
/// policy rules (priorities VM_TABLE..), their tables, the per-address routes to the data tap.
fn stale_routes() {
    let rules = Command::new("ip").args(["rule", "show"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    for pref in rules.lines().filter_map(|l| l.split(':').next()?.trim().parse::<u32>().ok()) {
        if (VM_TABLE..VM_TABLE + 256).contains(&pref) {
            let _ = run("ip", &["rule", "del", "pref", &pref.to_string()]);
            let _ = run("ip", &["route", "flush", "table", &pref.to_string()]);
        }
    }
    for tap in mship_core::vmnet::all().iter().filter_map(|n| n.card("cellular")).map(|n| n.tap.clone()) {
        if exists(&tap) {
            let _ = run("ip", &["route", "flush", "dev", &tap, "scope", "link"]);
        }
    }
}

/// Our forwarding chain, before mship-vm-net's (which drops whatever the VM taps forward), and MSS clamping on the
/// mobile links (their MTU is the network's, usually below the guest's 1500).
fn firewall() {
    if run(IPT, &["-N", CHAIN]).is_err() {
        let _ = run(IPT, &["-F", CHAIN]);
    }
    let _ = run(IPT, &["-t", "nat", "-F", CHAIN]); // there only after a restart with a VM's call up (vm_route)
    forward_first();
    let clamp = ["FORWARD", "-o", "cell+", "-p", "tcp", "--tcp-flags", "SYN,RST", "SYN", "-j", "TCPMSS", "--clamp-mss-to-pmtu"];
    if run(IPT, &[&["-t", "mangle", "-C"][..], &clamp].concat()).is_err() {
        let _ = run(IPT, &[&["-t", "mangle", "-A"][..], &clamp].concat());
    }
}

// ---------------------------------------------------------------- the service

struct Modem {
    ns: Qrtr,
    /// (service, node) -> port, from the name service
    servers: BTreeMap<(u32, u32), u32>,
    /// the modem's QRTR node (where UIM is)
    node: Option<u32>,
    uim: Option<QmiClient>,
    /// WMS: incoming SMS (routed to us, handed to the holder)
    wms: Option<QmiClient>,
    /// VOICE: call events (an incoming call reaches the AT port only as this)
    voice: Option<QmiClient>,
    /// NAS: the network (registration, technology, signal)
    nas: Option<QmiClient>,
    net: nas::Net,
    ids: radio::Ids,
    /// the slot's dialect state (the holder's registration modes, contexts, what it was told)
    radio: radio::Radio,
    /// when the host's own session last ended: the network takes a moment to release it, and refuses a second
    /// session on the same APN meanwhile
    host_ended: Option<Instant>,
    /// incoming SMS handed to the holder, waiting for its AT+CNMA (WMS transaction ids, oldest first)
    sms_acks: std::collections::VecDeque<u32>,
    /// the data endpoint the modem was set up for, with the DPM client that keeps its port open (None: no port to open)
    data: Option<(endpoint::Endpoint, Option<QmiClient>)>,
    policy: power::Policy,
    /// DMS operating mode, as last read
    mode: Option<u8>,
    /// the radio had its turn since the modem came up
    powered: bool,
    turn: power::Turn,
    /// the card is through its start (`power::settled`)
    card: bool,
    /// the holder switched the radio off itself (`power::holder_off`)
    holder_off: bool,
    /// why the radio isn't switched on
    radio_off: Option<String>,
    /// a holder without an AT port took the modem with its radio on: it gets it back so
    was_online: bool,
    health: health::Health,
    probe: Option<health::Probe>,
    /// something came from the modem in this turn of the loop
    heard: bool,
    host_data: bool,
    profile: u8,
    host: Option<Session>,
    host_retry: Instant,
    host_err: String,
    /// the holder's contexts
    vm: BTreeMap<u8, Session>,
    /// the holder's calls from before a restart of this service, to be set up again (`resume`), and when to try next
    resume: BTreeMap<u8, Call>,
    resume_at: Instant,
    /// a VM's call (context, APN) that takes longer than AT_ONCE to come up
    starting: Option<(u8, String, Starting)>,
    at: at::At,
    /// the VM holding the handle (directory name)
    lent: Option<String>,
    /// tells mship-audio how the holder's call is
    calls: mship_devices::call::Teller,
    /// calls that were hung up and may still be there
    hangups: hangup::Hangups,
    /// in the log: what is known of the number of each call that came in
    callers: Vec<(u8, &'static str)>,
    /// the VM's question for its calls is looked at again then (`list_over_qmi`)
    list_again: Instant,
    /// VOICE, for asking: apart from the one for the events
    line: Option<QmiClient>,
    /// it was taken from a VM, and no other has it: an outgoing call that shows now is nobody's
    orphaned: bool,
}

impl Modem {
    fn server(&self, service: u32) -> Option<(u32, u32)> {
        let node = self.node?;
        self.servers.get(&(service, node)).map(|p| (node, *p))
    }

    fn on_ns(&mut self) {
        while let Ok(Some((_, port, data))) = self.ns.recv() {
            if port != PORT_CTRL {
                continue;
            }
            let Some((cmd, service, _, node, port)) = ctrl_packet(&data) else { continue };
            match cmd {
                ctrl::NEW_SERVER if service != 0 => {
                    self.servers.insert((service, node), port);
                    // a dead modem's services are back, and nobody said that they had gone
                    if service == UIM && self.node == Some(node) && self.health.dead() {
                        self.modem_down();
                    }
                    if service == UIM && self.node.is_none() {
                        self.node = Some(node);
                        self.modem_up();
                    }
                    // WMS and NAS may come after UIM
                    if service == WMS && self.node == Some(node) && self.wms.is_none() {
                        self.wms_up();
                    }
                    if service == NAS && self.node == Some(node) && self.nas.is_none() {
                        self.nas_up();
                    }
                    if service == VOICE && self.node == Some(node) && self.voice.is_none() {
                        self.voice_up();
                    }
                }
                ctrl::DEL_SERVER => {
                    self.servers.remove(&(service, node));
                    if service == UIM && self.node == Some(node) {
                        self.modem_down();
                    }
                }
                ctrl::BYE => {
                    // a node left: service holds the node
                    self.servers.retain(|(_, n), _| *n != service);
                    if self.node == Some(service) {
                        self.modem_down();
                    }
                }
                _ => {}
            }
        }
    }

    fn modem_up(&mut self) {
        log(format!("modem up (QRTR node {})", self.node.unwrap_or(0)));
        self.alive();
        if self.server(UIM).is_none() {
            return;
        }
        self.uim_up();
        self.wms_up();
        self.nas_up();
        self.voice_up();
        self.identity();
        self.host_retry = Instant::now() + Duration::from_secs(5);
        if self.lent.is_some() {
            self.at.open_port();
        }
    }

    fn uim_up(&mut self) {
        let Some((n, p)) = self.server(UIM) else { return };
        match QmiClient::new(UIM, n, p) {
            Ok(mut u) => {
                // card status indications
                if let Err(e) = u.request(0x2e, &[tlv_u32(0x01, 1)], TIMEOUT) {
                    log(format!("sim: event registration: {e}"));
                }
                self.uim = Some(u);
                self.provision();
            }
            Err(e) => log(format!("uim: {e}")),
        }
    }

    /// Its record is clean: a new start, or it is gone.
    fn alive(&mut self) {
        self.health.reset(Instant::now());
        PATIENCE.answered();
        self.probe = None;
    }

    /// Whether the modem still answers. Nothing here waits for it.
    fn check_health(&mut self) {
        let mut heard = std::mem::take(&mut self.heard);
        if let Some(m) = self.probe.as_ref().and_then(|p| p.answer()) {
            heard = true;
            self.probe = None;
            if m.msg == power::GET {
                self.mode = power::mode(&m).or(self.mode);
            }
        }
        if self.node.is_none() {
            return;
        }
        match self.health.turn(heard, Instant::now(), &PATIENCE) {
            health::Verdict::Same => {}
            health::Verdict::Probe => {
                self.health.probing(Instant::now());
                // questions that change nothing: the operating mode, else the serving system or the card's status
                self.probe = [(DMS, power::GET), (NAS, 0x0024), (UIM, 0x002f)].into_iter().find_map(|(s, msg)| Some((self.server(s)?, msg)))
                    .and_then(|(to, msg)| health::Probe::send(to, msg).ok());
            }
            health::Verdict::Dead => {
                log("the modem doesn't answer any more: nothing is sent to it until it does, or its services come back");
                self.calls.over();
                self.no_data();
                self.at.close_port(); // the VM's commands fail at once instead of waiting for it
            }
            health::Verdict::Back => {
                log("the modem answers again");
                self.powered = false;
                self.turn = Default::default();
                if self.uim.is_none() {
                    self.uim_up();
                }
                if self.wms.is_none() {
                    self.wms_up();
                }
                if self.nas.is_none() {
                    self.nas_up();
                }
                if self.voice.is_none() {
                    self.voice_up();
                }
                self.identity();
            }
        }
    }

    /// The modem is there and answers.
    fn answers(&self) -> bool {
        self.node.is_some() && !self.health.dead()
    }

    // ------------------------------------------------ the radio
    fn read_mode(&mut self) -> Result<u8, String> {
        let (n, p) = self.server(DMS).ok_or("no DMS service")?;
        let m = QmiClient::new(DMS, n, p).map_err(|e| e.to_string())?.request(power::GET, &[], TIMEOUT)?;
        self.mode = power::mode(&m);
        self.mode.ok_or("no operating mode in the answer".into())
    }

    /// Whether the radio may be switched on: a modem inside the SoC (QRTR node 0, or its endpoint is embedded) needs its
    /// data endpoint there and up first, or it crashes (`power`). An external one never had to wait.
    fn may_radiate(&self) -> Result<(), String> {
        let (net, said) = (Path::new(endpoint::NET), &mship_core::device::conf()["modem"]["data"]);
        let ep = endpoint::find(net, said);
        let inside = self.node == Some(0) || endpoint::said_embedded(said) || ep.as_ref().is_ok_and(|e| e.embedded_kind());
        if !inside {
            return Ok(());
        }
        let ep = ep?;
        if !ep.up(net) {
            run("ip", &["link", "set", &ep.dev, "up"])?;
        }
        if ep.up(net) { Ok(()) } else { Err(format!("{} doesn't come up", ep.dev)) }
    }

    fn go_online(&mut self) -> Result<(), String> {
        self.may_radiate()?;
        let (n, p) = self.server(DMS).ok_or("no DMS service")?;
        let (msg, tlvs) = power::set_online();
        QmiClient::new(DMS, n, p).map_err(|e| e.to_string())?.request(msg, &tlvs, TIMEOUT)?;
        self.mode = Some(power::ONLINE);
        Ok(())
    }

    /// The radio's turn, once per start of the modem, where the port wants it (`power`).
    fn power_up(&mut self) {
        if !self.policy.online || self.powered || !self.answers() || self.server(DMS).is_none() {
            return;
        }
        if let Err(e) = self.may_radiate() {
            // looked at again: the endpoint comes when the IPA driver and the modem are done with each other
            if self.radio_off.as_ref() != Some(&e) {
                log(format!("radio: stays off, the modem would crash: {e}"));
                self.radio_off = Some(e);
            }
            return;
        }
        if self.holder_off {
            // its turn comes when the holder wants it on, or is gone
            let why = "off, as the VM that holds the modem wants it";
            if self.radio_off.as_deref() != Some(why) {
                log(format!("radio: {why}"));
                self.radio_off = Some(why.into());
            }
            return;
        }
        self.radio_off = None;
        let now = Instant::now();
        if !self.turn.due(self.card, now) {
            return;
        }
        self.powered = true;
        let mode = match self.read_mode() {
            Ok(m) => m,
            Err(e) => return log(format!("radio: {e}")),
        };
        match self.policy.wants(mode) {
            Ok(false) if self.turn.tried() => log("radio: online, though the modem refused"),
            Ok(false) => {}
            Ok(true) if !power::first(Path::new(power::DONE)) => {
                log(format!("radio: {} (mode {mode}), switched off since the modem's start: left so", power::name(mode)));
            }
            Ok(true) => match self.go_online() {
                Ok(()) => log(format!("radio: online (was in mode {mode})")),
                Err(e) => {
                    log(format!("radio: going online: {e}"));
                    if self.answers() && self.turn.refused(now) {
                        self.powered = false;
                        let _ = std::fs::remove_file(power::DONE);
                    }
                }
            },
            Err(e) => {
                log(format!("radio: {e}"));
                self.radio_off = Some(e);
            }
        }
    }

    fn modem_down(&mut self) {
        log("modem down");
        self.calls.over();
        self.node = None;
        self.uim = None;
        self.wms = None;
        self.voice = None;
        (self.line, self.hangups) = (None, Default::default());
        self.at.dial_shown();
        self.nas = None;
        self.net = Default::default();
        self.ids = Default::default();
        self.sms_acks.clear();
        self.no_data();
        self.at.close_port();
        (self.mode, self.radio_off, self.powered, self.was_online) = (None, None, false, false);
        (self.turn, self.card) = (Default::default(), false);
        let _ = std::fs::remove_file(power::DONE); // the next start is another one
        self.alive();
    }

    /// Every session is gone with the modem.
    fn no_data(&mut self) {
        self.data = None;
        if let Some(h) = self.host.take() {
            host_down(&h.iface);
        }
        self.starting = None;
        for (cid, s) in std::mem::take(&mut self.vm) {
            vm_route(cid, &s, false);
        }
    }

    /// A present card's USIM gets the primary provisioning session if nothing has one. No slot power cycle after
    /// it: that aborts the card's initialization.
    fn provision(&mut self) {
        let Some(u) = self.uim.as_mut() else { return };
        let st = match u.request(0x2f, &[], TIMEOUT) {
            Ok(r) => r,
            Err(e) => return log(format!("sim: card status: {e}")),
        };
        let Some((gw, cards)) = st.tlvs.get(&0x10).and_then(|v| card_status(v)) else { return };
        self.card = cards.iter().any(|c| c.present && c.apps.iter().any(|a| power::settled(a.state)));
        if gw != 0xffff {
            return; // provisioned
        }
        let Some((slot, app)) = cards.iter().enumerate().filter(|(_, c)| c.present)
            .find_map(|(i, c)| c.apps.iter().find(|a| a.kind == 2).map(|a| (i as u8 + 1, a)))
        else {
            return; // no card, or no USIM
        };
        let mut info = vec![slot, app.aid.len() as u8];
        info.extend_from_slice(&app.aid);
        match u.request(0x38, &[tlv(0x01, &[0, 1]), tlv(0x10, &info)], TIMEOUT) {
            Ok(_) => log(format!("sim: slot {slot}: USIM provisioned (primary)")),
            Err(e) => log(format!("sim: slot {slot}: provisioning: {e}")),
        }
    }

    /// Incoming SMS to us: every point-to-point class transferred (not stored), acknowledged by us, and the
    /// new-message indications on. The routes hold while this client lives (the modem reverts them when it goes).
    fn wms_up(&mut self) {
        let Some((n, p)) = self.server(WMS) else { return }; // not yet: on_ns brings it up when it appears
        let mut w = match QmiClient::new(WMS, n, p) {
            Ok(w) => w,
            Err(e) => return log(format!("sms: {e}")),
        };
        // delivery reports too; a modem that refuses those still gives the messages
        let r = w.request(0x0032, &sms::routes(true), TIMEOUT)
            .or_else(|e| {
                if !e.contains(": error ") {
                    return Err(e); // no answer
                }
                log(format!("sms: no delivery reports: {e}"));
                w.request(0x0032, &sms::routes(false), TIMEOUT)
            })
            .and_then(|_| w.request(0x0001, &[tlv_u8(0x10, 1)], TIMEOUT));
        match r {
            Ok(_) => {
                log("sms: incoming SMS over WMS");
                self.wms = Some(w);
            }
            Err(e) => log(format!("sms: {e}")),
        }
    }

    /// The network: voice over circuit switching preferred (the modem's default "PS preferred" makes the network
    /// route incoming calls to IMS, where nothing of ours is registered: they fail with SIP 480 instead of falling
    /// back to CS; until the modem's next power cycle, so never in its NV), indications for registration and signal
    /// (thresholds around the levels Android draws), and the current state.
    fn nas_up(&mut self) {
        let Some((n, p)) = self.server(NAS) else { return };
        let mut c = match QmiClient::new(NAS, n, p) {
            Ok(c) => c,
            Err(e) => return log(format!("nas: {e}")),
        };
        // Set System Selection Preference: 0x23 voice domain (2 CS preferred), 0x17 change duration (0 power cycle)
        if let Err(e) = c.request(0x0033, &[tlv_u32(0x23, 2), tlv_u8(0x17, 0)], TIMEOUT) {
            log(format!("voice: domain preference: {e}"));
        }
        let i16s = |v: &[i16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let with_count = |n: usize, b: Vec<u8>| [vec![n as u8], b].concat();
        let rssi: Vec<u8> = [-105i8, -95, -85, -75, -65].iter().map(|x| *x as u8).collect();
        let rsrp = [-125i16, -120, -115, -110, -105, -100, -95, -90, -85, -80];
        let snr = [0i16, 50, 100, 150, 200]; // 0.1 dB
        // Config Signal Info: 0x10 RSSI, 0x13 LTE SNR, 0x16 RSRP thresholds
        let cfg = c.request(0x0050, &[tlv(0x10, &with_count(rssi.len(), rssi.clone())), tlv(0x13, &with_count(snr.len(), i16s(&snr))),
                                      tlv(0x16, &with_count(rsrp.len(), i16s(&rsrp)))], TIMEOUT);
        // Register Indications: 0x13 serving system, 0x19 signal info
        let reg = c.request(0x0003, &[tlv_u8(0x13, 1), tlv_u8(0x19, 1)], TIMEOUT);
        if let Err(e) = cfg.and(reg) {
            log(format!("nas: indications: {e}"));
        }
        if let Ok(m) = c.request(0x0024, &[], TIMEOUT) {
            self.net.serving_system(&m, false);
        }
        if let Ok(m) = c.request(0x004f, &[], TIMEOUT) {
            self.net.signal_info(&m);
        }
        self.nas = Some(c);
        self.plmn_name();
        log(format!("nas: {}", self.net_summary()));
    }

    /// The operator's names for the current PLMN.
    fn plmn_name(&mut self) {
        let (Some(c), Some(p)) = (self.nas.as_mut(), self.net.plmn.as_ref()) else { return };
        let plmn = [p.mcc.to_le_bytes(), p.mnc.to_le_bytes()].concat();
        // Get PLMN Name: 0x01 PLMN, 0x11 MNC includes PCS digit
        if let Ok(m) = c.request(0x0044, &[tlv(0x01, &plmn), tlv_u8(0x11, p.mnc3 as u8)], TIMEOUT) {
            self.net.plmn_name(&m);
        }
    }

    fn net_summary(&self) -> String {
        let n = &self.net;
        let sig = match (n.signal.lte_rsrp, n.signal.nr_rsrp) {
            (Some(l), Some(r)) => format!("LTE RSRP {l} dBm, NR RSRP {r} dBm"),
            (Some(l), None) => format!("LTE RSRP {l} dBm"),
            (None, Some(r)) => format!("NR RSRP {r} dBm"),
            _ => "no signal values".into(),
        };
        let rat = match (n.rat, n.endc()) {
            (Some(_), true) => "LTE + NR (EN-DC)".to_string(),
            (Some(r), false) => format!("{r:?}"),
            (None, _) => "no service".into(),
        };
        let op = n.plmn.as_ref().map(|p| format!("{} {}", p.numeric(), p.long)).unwrap_or_default();
        format!("{:?}/{:?}, {rat}, {op}, {sig}", n.cs, n.ps)
    }

    /// The modem's IMEI (DMS) and the card's ICCID (EF ICCID over UIM).
    fn identity(&mut self) {
        if self.ids.imei.is_none()
            && let Some((n, p)) = self.server(DMS)
            && let Ok(m) = QmiClient::new(DMS, n, p).map_err(|e| e.to_string()).and_then(|mut c| c.request(0x0025, &[], TIMEOUT))
        {
            self.ids.imei = m.tlvs.get(&0x11).map(|v| String::from_utf8_lossy(v).trim().to_string()).filter(|i| !i.is_empty());
        }
        self.ids.iccid = self.uim.as_mut().and_then(read_iccid);
    }

    /// Call notification events: the modem's AT port reports no RING for an incoming call (it alerts the network
    /// and waits), so the holder gets RING from these (a call came or ended) and finds the call with AT+CLCC, answers with ATA.
    fn voice_up(&mut self) {
        let Some((n, p)) = self.server(VOICE) else { return };
        let r = QmiClient::new(VOICE, n, p).map_err(|e| e.to_string())
            .and_then(|mut c| c.request(0x0003, &[tlv_u8(0x13, 1)], TIMEOUT).map(|_| c));
        match r {
            Ok(mut c) => {
                log("voice: call events");
                // notices of a diversion, for the log; a modem that refuses them goes on without
                if let Err(e) = c.request(0x0003, &[tlv_u8(0x12, 1), tlv_u8(0x13, 1)], CALL_ANSWER) {
                    log(format!("voice: no notices of diversions: {e}"));
                }
                // events come at changes only: a call may be up already, or have ended while nobody listened (Get All Call Info)
                match c.request(0x002f, &[], TIMEOUT) {
                    Ok(m) => self.calls.event(self.lent.as_deref(), calls_now(&m)),
                    Err(e) => log(format!("voice: the calls there are now: {e}")),
                }
                self.voice = Some(c);
            }
            Err(e) => log(format!("voice: {e}")),
        }
    }

    /// A question to the modem's call control.
    fn voice_asks(&mut self, msg: u16, tlvs: &[Vec<u8>]) -> Result<QmiMsg, String> {
        if self.line.is_none() {
            let (n, p) = self.server(VOICE).ok_or("the modem's call service isn't there")?;
            self.line = Some(QmiClient::new(VOICE, n, p).map_err(|e| e.to_string())?);
        }
        let c = self.line.as_mut().ok_or("")?;
        let _ = c.indications(); // the events are the other client's
        let r = c.request(msg, tlvs, CALL_ANSWER);
        if r.is_err() {
            self.line = None; // the service may have started anew
        }
        r
    }

    /// The calls there are, by the modem's word.
    fn voice_calls(&mut self) -> Result<Vec<hangup::Call>, String> {
        let m = self.voice_asks(hangup::LIST, &[])?;
        let info = calls_now(&m);
        let calls = hangup::calls(info).ok_or("its list of calls is broken")?;
        self.calls.event(self.lent.as_deref(), info);
        self.calls_seen(&calls);
        self.callers_seen(&calls, m.tlvs.get(&0x11));
        Ok(calls)
    }

    /// For the log: is a caller's number there? Once per call and change.
    fn callers_seen(&mut self, calls: &[hangup::Call], party: Option<&Vec<u8>>) {
        self.callers.retain(|(id, _)| calls.iter().any(|c| c.id == *id && !c.out));
        for (id, is) in party.map(|p| hangup::callers(p)).unwrap_or_default() {
            if calls.iter().any(|c| c.id == id && !c.out) && !self.callers.contains(&(id, is)) {
                self.callers.retain(|c| c.0 != id);
                self.callers.push((id, is));
                log(format!("calls: one comes in; the caller's number is {is}"));
            }
        }
    }

    /// The VM asks for its calls and the AT port stays silent: if QMI says that there are none, that is the answer. A VM would
    /// show a call that is over otherwise, and keep the sound for it.
    fn list_over_qmi(&mut self) {
        let now = Instant::now();
        if now < self.list_again || self.at.dialing().is_some() || self.at.list_waits().is_none_or(|t| now < t + at::LIST_WAITS) {
            return;
        }
        match self.voice_calls() {
            Ok(c) if c.is_empty() => {
                log("calls: the AT port doesn't say which there are; QMI says none, and the VM was told so");
                self.at.no_calls();
                self.list_again = now;
            }
            Ok(_) => self.list_again = now + Duration::from_millis(500),
            Err(_) => self.list_again = Instant::now() + Duration::from_secs(5),
        }
    }

    /// Only asks.
    fn say_calls(&mut self) -> String {
        match self.voice_calls() {
            Ok(c) if c.is_empty() => "no calls".into(),
            Ok(c) => format!("{} there: {}", c.len(), c.iter().map(hangup::Call::word).collect::<Vec<_>>().join(", ")),
            Err(e) => format!("error: not known: {e}"),
        }
    }

    /// The modem's list of calls, on an event or asked for.
    fn calls_seen(&mut self, calls: &[hangup::Call]) {
        let now = Instant::now();
        if self.hangups.seen(calls, self.at.dialing(), now) {
            self.at.dial_shown();
        }
        if self.orphaned {
            self.hangups.orphans(calls, now);
        }
    }

    fn end_call_id(&mut self, id: u8) -> Result<(), String> {
        self.voice_asks(hangup::END, &[tlv_u8(0x01, id)]).map(|_| ())
    }

    /// The VM hangs up: what the modem gets for it, and the call is watched until it is gone.
    fn hangs_up(&mut self, unit: Vec<u8>) -> Vec<u8> {
        let calls = self.voice_calls().unwrap_or_else(|e| {
            log(format!("calls: the VM hangs up, and the modem doesn't say what there is: {e}"));
            self.hangups.last().to_vec()
        });
        let unit = hangup::Hangups::instead(&unit, &calls).map(Into::into).unwrap_or(unit);
        if !self.hangups.asks(&unit, &calls, self.at.listed(), Instant::now()) {
            let dialed = hangup::Hangups::means_dialed(&unit, &calls, self.at.listed());
            let waited = dialed && self.at.refuse_dials();
            if let Some(n) = self.at.dialing().filter(|_| dialed) {
                self.hangups.doom(n, Instant::now());
                log("calls: hung up before the modem lists the call: it is ended when it shows");
            } else if !waited && !calls.is_empty() {
                log("calls: the VM hangs up a call the modem doesn't list: left to the modem");
            }
        }
        unit
    }

    /// Calls that were hung up: are they gone?
    fn hang_up(&mut self) {
        match self.at.refused() {
            Some(at::Refused::HangUp) => self.hangups.refused(Instant::now()),
            // it may never have become a call: then no event says that it is over
            Some(at::Refused::Dial) => match self.voice_calls() {
                // the VM may already have heard that it is on its way
                Ok(_) => _ = self.at.tell_holder(&["RING".into()]),
                Err(e) => log(format!("calls: the modem refused to dial, and doesn't say what there is: {e}")),
            },
            None => {}
        }
        if self.hangups.gone() {
            self.at.forget_hangups();
        }
        if self.hangups.due(Instant::now()).is_none_or(|d| !d.is_zero()) {
            return;
        }
        let calls = match self.voice_calls() {
            Ok(c) => c,
            Err(e) => {
                log(format!("calls: one was hung up, and it isn't known whether it is gone: {e}"));
                return self.hangups.later(Instant::now());
            }
        };
        let acts = self.hangups.step(&calls, Instant::now());
        if !acts.is_empty() {
            self.at.forget_hangups(); // it waited too long
        }
        for act in acts {
            match act {
                hangup::Act::End(id) => {
                    if let Err(e) = self.end_call_id(id) {
                        log(format!("calls: one that was hung up doesn't end: {e}"));
                    }
                }
                hangup::Act::Chup => {
                    self.at.own(b"AT+CHUP\r");
                }
                hangup::Act::Say(s) => {
                    log(format!("calls: {s}"));
                    self.at.tell_holder(&["RING".into()]);
                }
            }
        }
    }

    /// Every call there is, one that is being dialed, and if the modem doesn't say what there is, what it names when it does.
    fn nobody_hangs_up(&mut self) {
        let now = Instant::now();
        match self.voice_calls() {
            Ok(calls) => self.hangups.all(&calls, now),
            Err(e) => {
                log(format!("calls: nobody is left to hang up, and the modem doesn't say what there is: {e}; asked again"));
                self.hangups.sweep(now);
            }
        }
        if let Some(n) = self.at.dialing() {
            self.hangups.doom(n, now);
        }
    }

    /// Every call, whoever's. Needs neither the VM nor the AT port.
    fn end_calls(&mut self) -> String {
        self.at.refuse_dials();
        let me = std::cell::RefCell::new(self);
        let r = hangup::end_all(&mut || me.borrow_mut().voice_calls(), &|| me.borrow().at.dialing().is_some(), &mut |id| me.borrow_mut().end_call_id(id), &mut || {
            std::thread::sleep(hangup::PAUSE);
            me.borrow_mut().at.read_modem(radio::modem_line); // its answer to a number that is being dialed
        });
        let me = me.into_inner();
        match r {
            Ok(n) => {
                log(format!("calls: all ended on request ({n})"));
                format!("no calls left ({n} ended)")
            }
            Err(e) => {
                // not given up: as if each had been hung up
                me.nobody_hangs_up();
                log(format!("calls: not all ended: {e}"));
                format!("error: calls may still be up: {e}")
            }
        }
    }

    /// WMS Send Ack for an incoming SMS; refused = memory capacity exceeded (the network retries later).
    fn sms_ack(&mut self, txn: u32, ok: bool) {
        let Some(w) = self.wms.as_mut() else { return };
        let mut info = txn.to_le_bytes().to_vec();
        info.extend_from_slice(&[1, ok as u8]); // protocol 1: 3GPP
        let mut tlvs = vec![tlv(0x01, &info)];
        if !ok {
            tlvs.push(tlv(0x11, &[22, 0xd3])); // RP cause 22, TP cause 0xd3: memory capacity exceeded
        }
        if let Err(e) = w.request(0x0037, &tlvs, TIMEOUT) {
            log(format!("sms: ack: {e}"));
        }
    }

    /// The holder's radio stack is gone: what it hasn't acknowledged is refused, or its next AT+CNMA would be for these.
    fn sms_drop(&mut self) {
        for txn in std::mem::take(&mut self.sms_acks) {
            self.sms_ack(txn, false);
        }
    }

    /// An incoming SMS or delivery report (WMS event report): to the holder, or refused while nobody holds the modem.
    fn sms_in(&mut self, m: &QmiMsg) {
        let Some(v) = m.tlvs.get(&0x11) else { return };
        let Some(sms) = sms::Incoming::parse(v) else { return log("sms: malformed indication") };
        let delivered = match sms.line() {
            Some(line) if self.lent.is_some() => self.at.tell_holder(&[line]),
            _ => false,
        };
        log(format!("sms: incoming {} ({} bytes){}", if sms.report() { "delivery report" } else { "message" }, sms.tpdu.len(), if delivered { "" } else { ", nobody to take it: refused" }));
        if sms.must_ack {
            if delivered {
                self.sms_acks.push_back(sms.txn);
            } else {
                self.sms_ack(sms.txn, false);
            }
        }
    }

    /// The data endpoint, set up at the modem (hardware port, QMAP format) once per modem boot. Without one the modem
    /// isn't sent anything.
    fn data_path(&mut self) -> Result<((u32, u32), endpoint::Endpoint), String> {
        let ep = endpoint::find(Path::new(endpoint::NET), &mship_core::device::conf()["modem"]["data"])?;
        let wds = self.server(WDS).ok_or("no WDS service")?;
        if self.data.as_ref().is_none_or(|(e, _)| *e != ep) {
            let open = ep.open_port();
            let dpm_at = open.as_ref().map(|_| self.server(DPM).ok_or("no DPM service")).transpose()?;
            let (an, ap) = self.server(WDA).ok_or("no WDA service")?;
            let _ = run("modprobe", &["rmnet"]);
            let mut dpm = None;
            if let (Some((msg, tlvs)), Some((dn, dp))) = (open, dpm_at) {
                let mut c = QmiClient::new(DPM, dn, dp).map_err(|e| e.to_string())?;
                if let Err(e) = c.request(msg, &tlvs, TIMEOUT) {
                    log(format!("data: open port: {e} (already open?)"));
                }
                dpm = Some(c);
            }
            let mut wda = QmiClient::new(WDA, an, ap).map_err(|e| e.to_string())?;
            let (msg, tlvs) = ep.data_format();
            ep.agreed(&wda.request(msg, &tlvs, TIMEOUT)?)?;
            run("ip", &["link", "set", &ep.dev, "up"])?;
            self.data = Some((ep.clone(), dpm));
        }
        Ok((wds, ep))
    }

    /// The host's mobile data, while it holds the modem.
    fn host_data(&mut self) {
        if !self.host_data || self.lent.is_some() || self.host.is_some() || !self.answers() || Instant::now() < self.host_retry {
            return;
        }
        let r = self.data_path().and_then(|(wds, ep)| start_session(wds, &ep, Target::Profile(self.profile), HOST_MUX, HOST_IF))
            .and_then(|s| host_up(&s).map(|_| s));
        match r {
            Ok(s) => {
                log(format!("data: {} {}/{} via {}, DNS {:?}, MTU {}", s.iface, s.addr, s.prefix, s.gw, s.dns, s.mtu));
                self.host = Some(s);
                self.host_err.clear();
            }
            Err(e) => {
                if e != self.host_err {
                    log(format!("data: {e} (retrying)"));
                    self.host_err = e;
                }
                self.host_retry = Instant::now() + Duration::from_secs(20);
            }
        }
    }

    fn host_stop(&mut self) {
        if let Some(mut h) = self.host.take() {
            h.stop();
            host_down(&h.iface);
            self.host_ended = Some(Instant::now());
            log("data: host session ended");
        }
    }

    /// Sessions that ended at the modem (network detach, no coverage); card changes.
    fn indications(&mut self, ready: &[RawFd]) {
        if let Some(u) = self.uim.as_mut().filter(|u| ready.contains(&u.fd())) {
            let i = u.indications();
            self.heard |= i.as_ref().is_ok_and(|i| !i.is_empty());
            match i {
                Ok(i) if i.iter().any(|m| m.msg == 0x32) => {
                    self.provision();
                    self.identity();
                }
                Ok(_) => {}
                Err(_) => self.uim = None,
            }
        }
        if let Some(c) = self.nas.as_mut().filter(|c| ready.contains(&c.fd())) {
            let i = c.indications();
            self.heard |= i.as_ref().is_ok_and(|i| !i.is_empty());
            match i {
                Ok(i) => {
                    let plmn = self.net.plmn.as_ref().map(|p| (p.mcc, p.mnc));
                    let state = (self.net.cs, self.net.ps, self.net.rat, self.net.endc());
                    for m in &i {
                        match m.msg {
                            0x0024 => self.net.serving_system(m, true),
                            0x0051 => self.net.signal_info(m),
                            _ => {}
                        }
                    }
                    let plmn_changed = self.net.plmn.as_ref().map(|p| (p.mcc, p.mnc)) != plmn;
                    if plmn_changed {
                        self.plmn_name();
                    }
                    if plmn_changed || state != (self.net.cs, self.net.ps, self.net.rat, self.net.endc()) {
                        log(format!("nas: {}", self.net_summary()));
                    }
                    self.tell_changes();
                }
                Err(_) => self.nas = None,
            }
        }
        if let Some(v) = self.voice.as_mut().filter(|v| ready.contains(&v.fd())) {
            let i = v.indications();
            self.heard |= i.as_ref().is_ok_and(|i| !i.is_empty());
            match i {
                Ok(i) => {
                    for m in i.iter().filter(|m| m.msg == 0x0032) {
                        if let Some(what) = m.tlvs.get(&0x01).and_then(|v| hangup::diverted(v)) {
                            log(format!("calls: the network says: {what}"));
                        }
                    }
                    for m in i.iter().filter(|m| m.msg == 0x002e) {
                        if let Some(c) = m.tlvs.get(&0x01) {
                            self.calls.event(self.lent.as_deref(), c);
                            if let Some(calls) = hangup::calls(c) {
                                self.calls_seen(&calls);
                                self.callers_seen(&calls, m.tlvs.get(&0x10));
                                if calls.iter().any(|c| c.out && matches!(c.state, 0x01 | 0x03..=0x05)) {
                                    self.at.dialed();
                                }
                            }
                        }
                        if let Some(line) = m.tlvs.get(&0x01).and_then(|c| radio::call_event(c))
                            && self.lent.is_some()
                        {
                            self.at.tell_holder(&[line.to_string()]);
                        }
                    }
                }
                Err(_) => {
                    self.voice = None;
                    self.calls.over();
                }
            }
        }
        if let Some(w) = self.wms.as_mut().filter(|w| ready.contains(&w.fd())) {
            let i = w.indications();
            self.heard |= i.as_ref().is_ok_and(|i| !i.is_empty());
            match i {
                Ok(i) => {
                    for m in i.iter().filter(|m| m.msg == 0x0001) {
                        self.sms_in(m);
                    }
                }
                Err(_) => self.wms = None,
            }
        }
        // packet service status: connection status 1 = disconnected
        let ended = |s: &mut Session| match s.wds.indications() {
            Ok(i) => i.iter().any(|m| m.msg == 0x22 && m.tlvs.get(&0x01).is_some_and(|v| v.first() == Some(&1))),
            Err(_) => true,
        };
        if let Some(h) = self.host.as_mut().filter(|h| ready.contains(&h.wds.fd()))
            && ended(h)
        {
            let h = self.host.take().unwrap();
            host_down(&h.iface);
            log("data: host session ended by the network");
            self.host_retry = Instant::now() + Duration::from_secs(5);
        }
        let gone: Vec<u8> = self.vm.iter_mut().filter(|(_, s)| ready.contains(&s.wds.fd())).filter_map(|(c, s)| ended(s).then_some(*c)).collect();
        for cid in gone {
            let s = self.vm.remove(&cid).unwrap();
            vm_route(cid, &s, false);
            log(format!("data: context {cid} of {} ended by the network", self.lent.as_deref().unwrap_or("?")));
        }
    }

    // ------------------------------------------------ the handle
    fn guest(&mut self, cid: u32) {
        if self.at.owner != Some(cid) || self.lent.is_none() {
            for unit in self.at.read_guest(cid) {
                self.at.tell(cid, &radio::empty_slot(&unit));
            }
            return;
        }
        for unit in self.at.read_guest(cid) {
            let active: BTreeMap<u8, radio::Active> = self.vm.iter().map(|(c, s)| (*c, s.active())).collect();
            let reply: Vec<String> = match self.radio.command(&unit, &self.net, &self.ids, &active) {
                radio::Route::Reply(lines) => lines,
                radio::Route::Modem(b) => {
                    let b = if hangup::hangs_up(&b) { self.hangs_up(b) } else { b };
                    self.calls.guest(self.lent.as_deref(), &b);
                    self.holder_off = power::holder_off(self.holder_off, &b);
                    if power::switches_on(&b)
                        && let Err(e) = self.may_radiate()
                    {
                        log(format!("radio: the VM may not switch it on: {e}"));
                        vec!["ERROR".into()]
                    } else if self.at.command(&b, self.radio.hal()) {
                        self.at.asked = true;
                        vec![]
                    } else if b.trim_ascii().eq_ignore_ascii_case(b"AT+CLCC") && self.at.dialing().is_none() && self.voice_calls().is_ok_and(|c| c.is_empty()) {
                        vec!["OK".into()] // no AT port, and no calls
                    } else {
                        vec!["ERROR".into()]
                    }
                }
                radio::Route::SmsAck(ok) => {
                    if let Some(txn) = self.sms_acks.pop_front() {
                        self.sms_ack(txn, ok);
                    }
                    vec!["OK".into()]
                }
                radio::Route::Activate(ctxs) => {
                    let ok = ctxs.iter().all(|c| self.activate(*c, Patience::Long));
                    vec![if ok { "OK" } else { "ERROR" }.into()]
                }
                radio::Route::Details(c) => {
                    if self.radio.redefined(c) {
                        self.end_call(c, "its context was defined anew");
                    }
                    if let Some(why) = self.radio.refused(c, &active) {
                        log(format!("data: context {c} refused: {why}"));
                        vec!["ERROR".into()]
                    } else if self.activate(c, Patience::Short) {
                        self.radio.details(c, &self.vm[&c].active())
                    } else {
                        vec!["ERROR".into()]
                    }
                }
                radio::Route::Deactivate(ctxs) => {
                    let all: Vec<u8> = if ctxs.is_empty() { self.vm.keys().copied().collect() } else { ctxs };
                    for c in all {
                        self.end_call(c, "by the VM");
                    }
                    vec!["OK".into()]
                }
                radio::Route::Mode(m) => {
                    // Set System Selection Preference: 0x11 mode preference, 0x17 change duration (0 power cycle)
                    let r = self.nas.as_mut().ok_or("no NAS".to_string())
                        .and_then(|c| c.request(0x0033, &[tlv(0x11, &m.to_le_bytes()), tlv_u8(0x17, 0)], TIMEOUT));
                    match r {
                        Ok(_) => vec!["+CTEC: DONE".into(), "OK".into()],
                        Err(e) => {
                            log(format!("radio: mode preference {m:#x}: {e}"));
                            vec!["ERROR".into()]
                        }
                    }
                }
            };
            if !reply.is_empty() {
                self.at.tell_holder(&reply);
            }
        }
        self.tell_changes();
    }

    /// The holder's unsolicited results for what changed (network, signal, physical channels).
    fn tell_changes(&mut self) {
        if self.lent.is_none() {
            return;
        }
        let active: BTreeMap<u8, radio::Active> = self.vm.iter().map(|(c, s)| (*c, s.active())).collect();
        let lines = self.radio.changes(&self.net, &active);
        if !lines.is_empty() {
            self.at.tell_holder(&lines);
        }
    }

    /// start_session, waited for only so long; one that takes longer goes on, for the next try on this context.
    fn start_aside(&mut self, cid: u8, apn: &str, iface: &str, wait: Duration) -> Result<Session, String> {
        let rx = match self.starting.take() {
            Some((c, a, rx)) if c == cid && a == apn => rx,
            _ => {
                let (wds, ep) = self.data_path()?;
                let (tx, rx) = std::sync::mpsc::channel();
                let (apn, iface) = (apn.to_string(), iface.to_string());
                std::thread::spawn(move || {
                    // nobody waits for it any more: dropped, which closes its client and so ends it at the modem
                    let _ = tx.send(start_session(wds, &ep, Target::Apn(&apn), VM_MUX + cid, &iface));
                });
                rx
            }
        };
        match rx.recv_timeout(wait) {
            Ok(r) => r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                self.starting = Some((cid, apn.into(), rx));
                Err("not up yet, the next try gets it".into())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn end_call(&mut self, cid: u8, why: &str) {
        self.starting = None;
        self.resume.remove(&cid);
        if let Some(mut s) = self.vm.remove(&cid) {
            s.stop();
            vm_route(cid, &s, false);
            log(format!("data: context {cid} ended: {why}"));
        }
    }

    /// The holder's calls from before a restart of this service. They ended with the last process, and Android 17's radio HAL
    /// has no way to be told: it learns of a call's end only when Android ends it, and the VM would go on with a dead one. So
    /// they are set up again, and the VM keeps its address (`Session::known`).
    fn resume(&mut self) {
        let Some(cid) = self.resume.keys().next().copied() else { return };
        let now = Instant::now();
        if self.lent.is_none() || !self.answers() || self.node.is_none() || now < self.resume_at {
            return;
        }
        // off in flight mode, or no network yet: a try would only fail
        if !self.net.ps.registered() {
            return;
        }
        self.resume_at = now + if self.activate(cid, Patience::None) {
            self.resume.remove(&cid);
            log(format!("data: context {cid} is back after the service's restart"));
            Duration::ZERO
        } else if self.starting.is_some() {
            Duration::from_secs(1)
        } else {
            RESUME_AGAIN
        };
    }

    /// The holder's calls, for the next process.
    fn remember(&mut self) {
        let mut calls = self.resume.clone();
        calls.extend(self.vm.iter().filter_map(|(c, s)| Some((*c, Call { context: self.radio.contexts.get(c)?.clone(), active: s.active() }))));
        let text = if calls.is_empty() { String::new() } else { serde_json::to_string(&calls).unwrap_or_default() };
        self.at.remember(&text);
    }

    /// The holder's data call on context `cid` (an existing one is reused: the guest's RIL never ends calls). Android 17 waits
    /// 3 s (`Patience::Short`), and asks again after 10: it then gets the call that came up meanwhile.
    fn activate(&mut self, cid: u8, patience: Patience) -> bool {
        let patient = patience == Patience::Long;
        if self.vm.contains_key(&cid) {
            return true;
        }
        let iface = format!("cellvm{cid}");
        let Some(apn) = self.radio.contexts.get(&cid).map(|c| c.apn.clone()) else {
            log(format!("data: context {cid}: not defined"));
            return false;
        };
        // a new call on an APN replaces the VM's earlier one there: its RIL never ends calls, so that one was
        // abandoned (and the network may refuse a second session on the same APN)
        let stale: Vec<u8> = self.vm.keys().copied()
            .filter(|c| self.radio.contexts.get(c).is_some_and(|x| x.apn.eq_ignore_ascii_case(&apn))).collect();
        for c in stale {
            if let Some(mut s) = self.vm.remove(&c) {
                s.stop();
                vm_route(c, &s, false);
                log(format!("data: context {c} replaced by context {cid} ({apn})"));
            }
        }
        // the host's session on the same APN must be gone at the network first
        if let Some(wait) = self.host_ended.map(|t| (t + HOST_RELEASE).saturating_duration_since(Instant::now())) {
            if !patient && wait > Duration::from_millis(500) {
                log(format!("data: context {cid}: the host's own call has just ended, not yet"));
                return false;
            }
            std::thread::sleep(wait);
        }
        let mut r = if patient {
            self.data_path().and_then(|(wds, ep)| start_session(wds, &ep, Target::Apn(&apn), VM_MUX + cid, &iface))
        } else {
            self.start_aside(cid, &apn, &iface, if patience == Patience::None { Duration::ZERO } else { AT_ONCE })
        };
        if r.is_err() && patient {
            std::thread::sleep(Duration::from_secs(2)); // once more: a session released just before can linger
            r = self.data_path().and_then(|(wds, ep)| start_session(wds, &ep, Target::Apn(&apn), VM_MUX + cid, &iface));
        }
        match r {
            Ok(mut s) => {
                s.tap = self.lent.as_deref().and_then(data_tap).unwrap_or_default();
                s.known = self.resume.remove(&cid).map(|c| c.active);
                if s.tap.is_empty() {
                    log(format!("data: context {cid}: {} has no mobile data card", self.lent.as_deref().unwrap_or("?")));
                }
                vm_route(cid, &s, true);
                log(format!("data: context {cid} for {}: {}/{} on {iface}", self.lent.as_deref().unwrap_or("?"), s.addr, s.prefix));
                self.vm.insert(cid, s);
                true
            }
            Err(_) if patience == Patience::None && self.starting.is_some() => false,
            Err(e) => {
                log(format!("data: context {cid}: {e}"));
                false
            }
        }
    }

    fn attach(&mut self, vm: &str) -> Result<(), String> {
        let cid = vm_cid(vm).ok_or_else(|| format!("{vm} isn't running"))?;
        if self.lent.as_deref() != Some(vm) {
            if let Some(old) = self.lent.clone() {
                self.release(&old, "revoked");
            }
            self.host_stop(); // exclusive: the host has no mobile data while a VM holds the modem
            // without an AT port the guest's flight mode goes over DMS, and so does its end
            self.was_online = !at::there() && self.answers() && self.read_mode() == Ok(power::ONLINE);
            self.lent = Some(vm.into());
            self.orphaned = false;
            let calls = self.at.lend(cid);
            (self.at.asked, self.at.answered) = (false, false);
            self.holder_off = false;
            if self.node.is_some() {
                self.at.open_port();
            }
            // fresh on attach: the guest's radio connects anew, or is told that its modem has just started
            let told = self.at.renew(cid);
            self.radio = if told { radio::Radio::connected() } else { Default::default() };
            self.resume = calls.filter(|_| told).and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
            self.resume_at = Instant::now();
            self.radio.contexts.extend(self.resume.iter().map(|(c, call)| (*c, call.context.clone())));
            log(format!("{vm}: attached (cid {cid})"));
            self.tell_changes();
        }
        Ok(())
    }

    /// Abort, never complete: calls hung up, the VM's data calls ended, its radio stack cut off.
    fn release(&mut self, vm: &str, reason: &str) {
        if self.lent.as_deref() != Some(vm) {
            return;
        }
        self.nobody_hangs_up();
        self.orphaned = true;
        self.calls.over();
        self.sms_drop();
        let mut last = vec![&b"AT+CHUP\r"[..]];
        // the guest's radio stack may have switched the radio off (Android's RIL starts with AT+CFUN=0): the host
        // gets the modem back with its radio on
        match self.may_radiate() {
            Ok(()) => last.push(b"AT+CFUN=1\r"),
            Err(e) => log(format!("radio: not switched on again: {e}")),
        }
        self.at.close_after(&last);
        if std::mem::take(&mut self.was_online)
            && self.answers()
            && self.read_mode() == Ok(power::LOW_POWER)
            && let Err(e) = self.go_online()
        {
            log(format!("radio: back on: {e}"));
        }
        self.starting = None;
        self.resume.clear();
        for (c, mut s) in std::mem::take(&mut self.vm) {
            s.stop();
            vm_route(c, &s, false);
        }
        // its card blank again
        if let Some(tap) = data_tap(vm) {
            let _ = run("ip", &["link", "set", &tap, "down"]);
        }
        if let Some(cid) = self.at.owner.take() {
            if self.at.renew(cid) {
                self.at.tell(cid, &radio::gone());
            }
        }
        self.lent = None;
        self.holder_off = false;
        self.host_retry = Instant::now();
        log(format!("{vm}: released ({reason}); the modem is the host's again"));
    }

    /// How far the modem got in the VM it is lent to.
    fn state(&self, vm: &str) -> Report {
        let lent = self.lent.as_deref() == Some(vm);
        if lent && self.health.dead() {
            return Report::new(Progress::Lent, SILENT);
        }
        let (up, radio) = (self.node.is_some() && (self.at.is_open() || COMMANDS_OVER_QMI), self.at.owner.is_some_and(|c| self.at.guests.contains_key(&c)));
        let r = progress(lent, up, radio, self.at.answered, self.vm.len());
        // in flight mode nothing is missing, and its end connects the radio
        if lent && up && !radio && !self.at.off() { r.lost(NO_RADIO) } else { r }
    }

    fn control(&mut self, msg: &str) -> String {
        let w: Vec<&str> = msg.split_whitespace().collect();
        match w.as_slice() {
            ["attach", vm] => match self.attach(vm) {
                Ok(()) => "ok".into(),
                Err(e) => format!("error: {e}"),
            },
            ["detach", vm, rest @ ..] => {
                let reason = rest.first().filter(|r| REASONS.contains(r)).copied().unwrap_or("user");
                self.release(vm, reason);
                "ok".into()
            }
            ["state", vm] => self.state(vm).reply(),
            ["calls"] => self.say_calls(),
            ["end-calls"] => self.end_calls(),
            ["status", ..] => json!({
                // null when it doesn't answer: nobody can use it
                "modem": self.node.filter(|_| self.answers()).map(|n| format!("qrtr node {n}")),
                "error": self.health.dead().then_some(SILENT),
                // DMS operating mode, as last read (only where the service has a reason to)
                "mode": self.mode.map(power::name),
                "radio_off": self.radio_off,
                "data_path": self.data.as_ref().map(|(e, _)| e.describe()),
                "lent": self.lent,
                "host_data": self.host.as_ref().map(|s| json!({"iface": s.iface, "address": format!("{}/{}", s.addr, s.prefix), "dns": s.dns, "mtu": s.mtu}))
                    .unwrap_or_else(|| if self.host_err.is_empty() { Value::Null } else { json!({"error": self.host_err}) }),
                "vm_data": self.vm.iter().map(|(c, s)| (c.to_string(), json!({"iface": s.iface, "address": format!("{}/{}", s.addr, s.prefix)})))
                    .collect::<serde_json::Map<_, _>>(),
                "radios": self.at.guests.keys().collect::<Vec<_>>(),
                "network": self.node.filter(|_| self.answers()).map(|_| self.net_summary()),
                // there (opened when a guest uses it)
                "at_port": self.at.is_open() || at::there(),
            })
            .to_string(),
            _ => "error: attach <vm> | detach <vm> [reason] | state <vm> | calls | end-calls | status".into(),
        }
    }
}

/// Android's own screen shows the old SIM and service then. Its radio connects anew when flight mode ends.
const NO_RADIO: &str = "Android isn't connected to the phone's modem any more: no calls, SMS or mobile data. Switch flight mode on and off in the VM.";
const SILENT: &str = "the phone's modem doesn't answer any more";

/// for each question about calls: there may be several in a row, and the service waits
const CALL_ANSWER: Duration = Duration::from_secs(3);

/// The "Call Information" of a successful Get All Call Info, laid out as All Call Status has it; without one there is no call.
fn calls_now(m: &QmiMsg) -> &[u8] {
    m.tlvs.get(&0x10).map_or(&[0], |c| c)
}

/// Why the handle isn't there; None: it is. Guests get the modem over its AT port; a modem without one speaks QMI only.
fn missing(at_port: bool, node: bool, dead: bool, over_qmi: bool) -> Option<&'static str> {
    match (at_port, node) {
        _ if dead => Some(SILENT),
        (true, _) => None,
        (false, true) if over_qmi => None,
        (false, true) => Some("the modem takes no AT commands here (no /dev/wwan*at*), only QMI"),
        (false, false) => Some("no modem that answers AT commands is there (/dev/wwan*at*)"),
    }
}

/// `up`: the modem runs and its AT port is open; `radio`: the VM's radio stack is connected; `answered`: the modem answered
/// it since the attach; `calls`: its data calls.
fn progress(lent: bool, up: bool, radio: bool, answered: bool, calls: usize) -> Report {
    match (lent, up, radio) {
        (false, ..) => Report::new(Progress::Refused, "not lent"),
        (_, false, _) => Report::new(Progress::Lent, "the phone's modem isn't up"),
        (.., false) => Report::new(Progress::Lent, ""),
        _ if calls > 0 => Report::new(Progress::Working, "mobile data is on"),
        _ if answered => Report::new(Progress::Working, "no mobile data now"),
        _ => Report::new(Progress::Ready, "the modem hasn't answered the VM's radio yet"),
    }
}

fn serve() -> std::io::Result<()> {
    let conf: Value = std::fs::read_to_string(CONF).ok().and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
    let state = Path::new(STATE);
    let port = &mship_core::device::conf()["modem"];
    // a modem inside the SoC has its own file servers (tqftpserv, rmtfs): this one is for a modem whose files the port ships
    let mut tftp = if tftp::wanted(port["firmware"].as_str(), &firmware()) {
        Some(tftp::Tftp::new(&firmware(), &state.join("readwrite"))?)
    } else {
        None
    };
    PATIENCE.limit(health::LIMIT);
    let uev = uevents()?;
    efs::sync(&state.join("efs-backup")); // dumps from before we started
    firewall();
    stale_routes();
    let ns = Qrtr::open()?;
    ns.lookup(0)?;
    let mut m = Modem {
        ns, servers: BTreeMap::new(), node: None, uim: None, wms: None, voice: None, nas: None, net: Default::default(), ids: Default::default(),
        radio: Default::default(), host_ended: None, sms_acks: Default::default(), data: None,
        policy: power::Policy::read(&conf, port), mode: None, radio_off: None, powered: false, turn: Default::default(), card: false, holder_off: false, was_online: false,
        health: health::Health::new(conf["watch"].as_u64().or(port["watch"].as_u64()).unwrap_or(0), Instant::now()), probe: None, heard: false,
        host_data: conf["host_data"].as_bool().unwrap_or(true), profile: conf["profile"].as_u64().unwrap_or(1) as u8,
        host: None, host_retry: Instant::now(), host_err: String::new(), vm: BTreeMap::new(), resume: BTreeMap::new(), resume_at: Instant::now(), starting: None,
        at: at::At::new()?, lent: None, calls: Default::default(), hangups: Default::default(), line: None, callers: vec![], list_again: Instant::now(), orphaned: false,
    };
    fresh(Path::new(CTL));
    let ctl = UnixDatagram::bind(CTL)?;
    for_session(Path::new(CTL), 0o660);
    let slots = conf["slots"].as_u64().unwrap_or(1);
    let publish = |missing: Option<&str>| {
        let h = Handle::new("modem:0", "mship.modem", "Mobile network (SIM, calls, data)", "network-cellular-symbolic", Direction::Both, "cellular")
            .caps(json!({"at": "cuttlefish-modem-simulator", "data": ["ipv4"], "slots": slots, "voice": "signalling", "sms": "3gpp", "nr": "nsa"}))
            .control(CTL, None);
        publish_handles("modem", &[match missing {
            None => h,
            Some(why) => h.absent(why),
        }]);
    };
    let mut said = missing(at::there(), false, false, COMMANDS_OVER_QMI);
    publish(said);
    loop {
        let now = missing(at::there(), m.node.is_some(), m.health.dead(), COMMANDS_OVER_QMI);
        if now != said {
            said = now;
            publish(said);
        }
        let mut fds = vec![ctl.as_raw_fd(), m.ns.fd(), uev.as_raw_fd(), m.at.listener_fd()];
        fds.extend(tftp.iter().flat_map(|t| t.fds()));
        fds.extend(m.probe.as_ref().map(|p| p.fd()));
        fds.extend(m.uim.as_ref().map(|u| u.fd()));
        fds.extend(m.wms.as_ref().map(|w| w.fd()));
        fds.extend(m.voice.as_ref().map(|v| v.fd()));
        fds.extend(m.nas.as_ref().map(|c| c.fd()));
        fds.extend(m.host.as_ref().map(|h| h.wds.fd()));
        fds.extend(m.vm.values().map(|s| s.wds.fd()));
        fds.extend(m.at.port_fd());
        let guests = m.at.guest_fds();
        fds.extend(guests.iter().map(|g| g.0));
        let wait = match () {
            _ if m.at.backlog() => Duration::from_millis(20),
            _ if m.starting.is_some() && !m.resume.is_empty() => Duration::from_secs(1),
            _ if m.hangups.due(Instant::now()).is_some() => m.hangups.due(Instant::now()).unwrap_or_default().max(Duration::from_millis(50)),
            _ if !m.powered && m.turn.open() && !m.holder_off => Duration::from_secs(1),
            _ => Duration::from_secs(5),
        };
        // the VM's question for its calls may have to be answered over QMI, in time
        let wait = if m.at.list_waits().is_some() { wait.min(Duration::from_millis(300)) } else { wait };
        let ready = poll(&fds, Some(wait));
        if ready.contains(&ctl.as_raw_fd()) {
            let mut b = [0u8; 512];
            if let Ok((n, peer)) = ctl.recv_from(&mut b) {
                let reply = m.control(&String::from_utf8_lossy(&b[..n]));
                if let Some(p) = peer.as_pathname() {
                    let _ = ctl.send_to(reply.as_bytes(), p);
                }
            }
        }
        if ready.contains(&m.ns.fd()) {
            m.on_ns();
        }
        if ready.contains(&uev.as_raw_fd()) {
            let mut dump = false;
            while let Some(e) = read_uevent(uev.as_raw_fd()) {
                dump |= e.split(|c| *c == 0).any(|f| f == b"SUBSYSTEM=devcoredump");
            }
            if dump {
                efs::sync(&state.join("efs-backup"));
            }
        }
        if let Some(t) = tftp.as_mut() {
            t.service(&ready);
        }
        m.indications(&ready);
        m.check_health();
        m.power_up();
        if ready.contains(&m.at.listener_fd()) && m.at.accept() {
            m.radio.reset(); // the holder's RIL starts over
            m.sms_drop();
        }
        if m.at.port_fd().is_some_and(|p| ready.contains(&p)) {
            m.at.read_modem(radio::modem_line);
        }
        for (fd, cid) in guests {
            if ready.contains(&fd) {
                m.guest(cid);
            }
        }
        m.hang_up();
        m.list_over_qmi();
        m.calls.tick();
        m.resume();
        m.remember();
        m.at.flush();
        if m.lent.is_some() && m.answers() && !m.at.is_open() {
            m.at.open_port(); // the modem came back, or its port did
        }
        m.host_data();
    }
}

/// The card's ICCID: EF ICCID (2FE2 under the MF) read over UIM, on the card's slot-1 session.
fn read_iccid(u: &mut QmiClient) -> Option<String> {
    // Read Transparent: 0x01 session (6 = card on slot 1, no AID), 0x02 file (id, path 3F00), 0x03 offset/length
    let r = u.request(0x0020, &[tlv(0x01, &[6, 0]), tlv(0x02, &[0xe2, 0x2f, 2, 0x00, 0x3f]), tlv(0x03, &[0, 0, 0, 0])], TIMEOUT).ok()?;
    let v = r.tlvs.get(&0x11)?; // read result: length u16, content
    let n = u16::from_le_bytes([*v.first()?, *v.get(1)?]) as usize;
    Some(iccid(v.get(2..2 + n)?)).filter(|i| !i.is_empty())
}

/// ICCID digits from EF ICCID (swapped BCD, low nibble first, F = filler).
fn iccid(b: &[u8]) -> String {
    b.iter().flat_map(|x| [x & 0xf, x >> 4]).filter(|d| *d < 10).map(|d| char::from(b'0' + d)).collect()
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["end-calls"] {
        let (none, said) = match mship_core::ctl::request(CTL, "end-calls", Duration::from_secs(60)) {
            Ok(r) => (r.starts_with("no calls left"), r),
            Err(e) => (false, format!("error: calls may still be up: mship-modem doesn't answer: {e}")),
        };
        println!("{said}");
        return if none { std::process::ExitCode::SUCCESS } else { std::process::ExitCode::FAILURE };
    }
    if args == ["calls"] {
        let said = mship_core::ctl::request(CTL, "calls", Duration::from_secs(10)).unwrap_or_else(|e| format!("error: mship-modem doesn't answer: {e}"));
        println!("{said}");
        return if said.starts_with("error") { std::process::ExitCode::FAILURE } else { std::process::ExitCode::SUCCESS };
    }
    if !args.is_empty() {
        eprintln!("usage: mship-modem [calls | end-calls] (control: {CTL})");
        return std::process::ExitCode::from(2);
    }
    if let Err(e) = serve() {
        eprintln!("mship-modem: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_modem_works_once_it_answered_the_vm() {
        let s = |lent, up, radio, answered, calls| progress(lent, up, radio, answered, calls).state;
        assert_eq!(s(false, true, true, true, 1), Progress::Refused);
        assert_eq!(s(true, false, true, true, 0), Progress::Lent); // the modem is down
        assert_eq!(s(true, true, false, false, 0), Progress::Lent); // no radio stack
        assert_eq!(s(true, true, true, false, 0), Progress::Ready);
        assert_eq!(s(true, true, true, true, 0), Progress::Working);
        assert_eq!(s(true, true, true, false, 1), Progress::Working);
    }

    #[test]
    fn why_the_handle_is_missing() {
        // with an AT port it is there whatever QMI says, as long as the modem answers
        assert_eq!(missing(true, false, false, false), None);
        assert_eq!(missing(true, true, true, false), Some(SILENT));
        assert!(missing(false, true, false, false).unwrap().contains("only QMI"));
        assert_eq!(missing(false, true, false, true), None);
        assert!(missing(false, false, false, true).is_some());
    }

    #[test]
    fn the_calls_there_are_when_voice_connects() {
        use mship_devices::call::State;
        let answer = |tlvs: &[(u8, &[u8])]| QmiMsg { kind: 2, txn: 1, msg: 0x002f, tlvs: tlvs.iter().map(|(t, v)| (*t, v.to_vec())).collect() };
        let ok: (u8, &[u8]) = (0x02, &[0, 0, 0, 0]);
        let state = |tlvs: &[(u8, &[u8])]| State::of(calls_now(&answer(tlvs)));
        assert_eq!(state(&[ok]), State::Idle);
        assert_eq!(state(&[ok, (0x10, &[0])]), State::Idle);
        assert_eq!(state(&[ok, (0x10, &[1, 1, 3, 0, 1, 3, 0, 0])]), State::Active);
        assert_eq!(state(&[ok, (0x10, &[1, 1, 2, 0, 2, 3, 0, 0]), (0x11, &[0])]), State::Ringing);
        assert_eq!(state(&[ok, (0x10, &[2, 1, 3])]), State::Unknown); // cut short: not "no call"
    }

    #[test]
    fn a_call_kept_over_a_restart() {
        let active = radio::Active { address: "10.1.1.1/30".into(), gateway: "10.1.1.2".into(), dns: vec!["9.9.9.9".into()] };
        let calls = BTreeMap::from([(1u8, Call { context: radio::Context { pdp: "IP".into(), apn: "Internet".into() }, active })]);
        assert_eq!(serde_json::from_str::<BTreeMap<u8, Call>>(&serde_json::to_string(&calls).unwrap()).unwrap(), calls);
        // asked for it again, the VM gets what its card already has
        let mut r = radio::Radio::connected();
        r.contexts.insert(1, calls[&1].context.clone());
        assert_eq!(r.details(1, &calls[&1].active)[0], "+CGCONTRDP: 1,5,\"Internet\",10.1.1.1/30,10.1.1.2,9.9.9.9");
    }

    /// The packets themselves: changes the network, so only in a container of its own (`--network none --privileged`).
    #[test]
    #[ignore]
    fn a_resumed_call_in_a_network() {
        let sh = |c: &str| {
            let o = Command::new("sh").args(["-c", c]).output().unwrap();
            (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
        };
        let must = |c: &str| {
            let (ok, said) = sh(c);
            assert!(ok, "{c}: {said}");
        };
        // the VM and the mobile network, each in a namespace; the phone's tap and mobile link here
        must("ip netns add vm && ip netns add net && sysctl -qw net.ipv4.ip_forward=1 && iptables-legacy -P FORWARD DROP");
        must("ip link add tap0 type veth peer name eth0 netns vm && ip link add cellvm1 type veth peer name n0 netns net && ip link set tap0 up && ip link set cellvm1 up");
        must("ip -n vm addr add 10.1.1.1/30 dev eth0 && ip -n vm link set eth0 up && ip -n vm route add default via 10.1.1.2");
        must("ip -n net addr add 8.8.4.4/32 dev n0 && ip -n net link set n0 up && ip -n net route add default dev n0");
        // the network knows only the new address, as a mobile network does
        must("ip -n net neigh replace 10.9.9.9 lladdr $(cat /sys/class/net/cellvm1/address) dev n0");
        let ping = || sh("ip netns exec vm ping -c2 -W1 8.8.4.4").0;
        let call = |new: &str, up| route(1, "tap0", "cellvm1", "10.1.1.1", new, up);
        firewall();
        assert!(!ping(), "no call");
        call("10.1.1.1", true);
        assert!(!ping(), "the old address means nothing to the network");
        call("10.1.1.1", false);
        call("10.9.9.9", true);
        assert!(ping(), "{}", sh("ip rule; ip route show table 1701; iptables-legacy -t nat -vS; iptables-legacy -vS").1);
        call("10.9.9.9", false);
        assert!(!ping() && !sh("iptables-legacy -t nat -S").1.contains("SNAT") && !sh("ip rule").1.contains("1701"));
        // killed with the call up: the next process starts clean, and another address works
        call("10.9.9.9", true);
        firewall();
        assert!(!sh("iptables-legacy -t nat -S; iptables-legacy -S MSHIP_CELL").1.contains("10.1.1.1"));
        call("10.1.1.1", false);
        must("ip -n net neigh replace 10.8.8.8 lladdr $(cat /sys/class/net/cellvm1/address) dev n0");
        call("10.8.8.8", true);
        assert!(ping());
        assert_eq!(sh("iptables-legacy -t nat -S POSTROUTING").1.matches("-j MSHIP_CELL").count(), 1);
    }

    #[test]
    fn card_status_parse() {
        // primary GW none; one present card with a USIM (AID 4 bytes)
        let mut v = vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1];
        v.extend([1, 0, 0, 0, 0, 1]);
        v.extend([2, 1, 0, 0, 0, 0, 4, 0xa0, 0, 0, 0x87]);
        v.extend([0, 1, 3, 10, 1, 3, 10]);
        let (gw, cards) = card_status(&v).unwrap();
        assert_eq!(gw, 0xffff);
        assert!(cards[0].present);
        assert_eq!((cards[0].apps[0].kind, cards[0].apps[0].aid.clone()), (2, vec![0xa0, 0, 0, 0x87]));
        assert_eq!(cards[0].apps[0].state, 1); // detected: not through its start
        assert!(card_status(&v[..v.len() - 1]).is_none());
    }

    #[test]
    fn iccid_digits() {
        // EF ICCID: swapped BCD, F = filler
        assert_eq!(iccid(&[0x98, 0x12, 0x60, 0x10, 0x32, 0x54, 0x76, 0x98, 0x10, 0xf2]), "8921060123456789012");
    }
}
