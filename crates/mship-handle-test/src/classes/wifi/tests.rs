//! The cases with the real guest code against a small bridge on a Unix socket, with faults put in.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};

use super::*;

#[path = "../../../../mship-testguest/src/classes/wifi.rs"]
#[allow(dead_code)]
mod guest_side;

#[derive(Default, Clone, Copy, PartialEq, Debug)]
enum Fault {
    #[default]
    None,
    /// channels outside the band are dropped from the list, then "none named" scans all
    ScansAnyway,
    /// a join without a channel goes to the kernel
    JoinsAnyway,
    TakesAnyMac,
    WrongChannels,
    HearsOthers,
    HearsNothing,
    NotTold,
    ScanLeftRunning,
    StaysWired,
    NotWired,
    FramesLost,
    HostDropped,
    /// not a fault: the harness holds both bands
    BothBands,
}

#[derive(Default)]
struct Bridge {
    fault: Fault,
    attached: bool,
    stream: Option<UnixStream>,
    mac: String,
    redirected: u64,
    reconnected: bool,
    scanned: bool,
}

const FIVE: [u32; 2] = [5180, 5200];
const HOST: [u8; 6] = [2, 0, 0, 0, 0, 9];
const AP: [u8; 6] = [0xaa, 0xbb, 0xcc, 0, 0, 1];

fn list(f: &[u32]) -> Vec<u8> {
    f.iter().flat_map(|f| f.to_le_bytes()).collect()
}

impl Bridge {
    fn send(&mut self, op: u16, id: u32, attrs: &[u8]) {
        let m = [&(12 + attrs.len() as u32).to_le_bytes()[..], &op.to_le_bytes(), &[0, 0], &id.to_le_bytes(), attrs].concat();
        if let Some(s) = self.stream.as_mut() {
            let _ = s.write_all(&m);
        }
    }

    fn attached(&mut self) {
        let ch = if self.fault == Fault::WrongChannels { list(&[2412]) } else { list(&FIVE) };
        self.send(ATTACHED, 0, &attr(A_ATTACHED_CHANNELS, &ch));
        if self.fault == Fault::BothBands {
            self.send(ATTACHED, 0, &attr(A_ATTACHED_CHANNELS, &list(&[2412, 5180, 5200])));
        }
    }

    fn scan_ends(&mut self, aborted: u8) {
        if aborted == 0 && self.fault != Fault::HearsNothing {
            let b = if self.fault == Fault::HearsOthers { [9; 6] } else { AP };
            self.send(SCAN_RESULT as u16, 0, &[attr(A_BSSID, &b), attr(A_FREQ, &5180u32.to_le_bytes())].concat());
        }
        self.send(SCAN_DONE, 0, &attr(A_ABORTED, &[aborted]));
    }

    fn on(&mut self, op: u16, id: u32, body: &[u8]) {
        let status = |s: i32| attr(A_STATUS, &s.to_le_bytes());
        match op {
            HELLO => {
                self.send(65, id, &[attr(A_VERSION, b"1.0"), attr(A_CHANNELS, &list(&[2412, 5180, 5200]))].concat());
                if self.attached {
                    self.attached();
                }
            }
            SCAN if !self.attached => self.send(64, id, &status(-libc::ENETDOWN)),
            SCAN if !body.is_empty() && self.fault != Fault::ScansAnyway => self.send(64, id, &status(-libc::EINVAL)),
            SCAN => {
                self.send(64, id, &status(0));
                self.scanned = true;
            }
            CONNECT if self.fault != Fault::JoinsAnyway || body.len() > 32 => self.send(64, id, &status(-libc::EINVAL)),
            CONNECT => self.send(64, id, &status(0)),
            SET_MAC if body[4..10] == HOST && self.fault != Fault::TakesAnyMac => self.send(64, id, &status(-libc::EADDRINUSE)),
            SET_MAC if body[4] & 2 == 0 => self.send(64, id, &status(-libc::EINVAL)),
            SET_MAC => {
                self.mac = body[4..10].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
                self.send(64, id, &status(0));
            }
            _ => self.send(64, id, &status(-libc::EOPNOTSUPP)),
        }
    }
}

struct Fake {
    b: Arc<Mutex<Bridge>>,
    path: String,
}

static ONE: Mutex<()> = Mutex::new(());

impl Fake {
    fn new(fault: Fault) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("msht-wifi-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))).to_string_lossy().into_owned();
        let l = UnixListener::bind(&path).unwrap();
        let b = Arc::new(Mutex::new(Bridge { fault, ..Default::default() }));
        let me = b.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                me.lock().unwrap().stream = Some(s.try_clone().unwrap());
                let (me, mut s) = (me.clone(), s);
                std::thread::spawn(move || {
                    let mut h = [0u8; 12];
                    while s.read_exact(&mut h).is_ok() {
                        let mut body = vec![0u8; u32::from_le_bytes(h[..4].try_into().unwrap()) as usize - 12];
                        s.read_exact(&mut body).unwrap();
                        me.lock().unwrap().on(u16::from_le_bytes([h[4], h[5]]), u32::from_le_bytes(h[8..].try_into().unwrap()), &body);
                    }
                });
            }
        });
        Self { b, path }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Ctx for Fake {
    fn handles(&self, _: &str) -> Vec<Value> {
        let mut v = vec![json!({"id": "wifi:5g", "group": "wifi-5g", "control": {"socket": "x"}})];
        if self.b.lock().unwrap().fault == Fault::BothBands {
            v.push(json!({"id": "wifi:2g", "group": "wifi-2g", "control": {"socket": "x"}}));
        }
        v
    }

    fn holder(&mut self, _: &str) -> Result<String, String> {
        if self.b.lock().unwrap().fault == Fault::BothBands { Ok(self.vm().name) } else { Err("not asked".into()) }
    }

    fn guest(&mut self, command: &str, mut args: Value) -> Result<Value, String> {
        match command {
            "net-shared.cards" => return Ok(json!({"cards": [{"dev": "eth3", "mac": "02:6d:73:4d:00:03"}]})),
            "net-shared.frames" => {
                self.b.lock().unwrap().redirected += 10;
                return Ok(json!({}));
            }
            _ => {}
        }
        let cmd = command.strip_prefix("wifi.").unwrap();
        if cmd == "open" {
            args = json!({"unix": self.path});
        }
        if cmd == "wait" && args["op"] == SCAN_DONE {
            let mut b = self.b.lock().unwrap();
            if std::mem::take(&mut b.scanned) {
                b.scan_ends(0);
            }
        }
        if let Some(ms) = args["ms"].as_u64() {
            args["ms"] = json!(ms.min(400));
        }
        guest_side::run(cmd, &args)
    }

    fn attach(&mut self, _: &str) -> Result<(), String> {
        let mut b = self.b.lock().unwrap();
        b.attached = true;
        b.attached();
        Ok(())
    }

    fn detach(&mut self, _: &str) -> Result<(), String> {
        let mut b = self.b.lock().unwrap();
        if std::mem::take(&mut b.attached) && b.fault != Fault::NotTold {
            if std::mem::take(&mut b.scanned) && b.fault != Fault::ScanLeftRunning {
                b.scan_ends(1);
            }
            b.send(DETACHED, 0, &attr(A_DETACH_REASON, &1u32.to_le_bytes()));
        }
        Ok(())
    }

    fn kill_vm(&mut self) -> Result<(), String> {
        self.b.lock().unwrap().attached = false;
        Ok(())
    }
}

struct FakeRadio(Arc<Mutex<Bridge>>);

impl Radio for FakeRadio {
    fn combinations(&mut self) -> Result<Vec<Combination>, String> {
        Ok(vec![])
    }
    fn channels(&mut self) -> Result<BTreeMap<&'static str, BTreeSet<u32>>, String> {
        Ok([("2g", [2412].into()), ("5g", FIVE.into()), ("6g", [5955].into())].into())
    }
    fn hear(&mut self, _: &BTreeSet<u32>) -> Result<BTreeMap<String, u32>, String> {
        Ok([("aa:bb:cc:00:00:01".to_string(), 5180)].into())
    }
    fn connection(&mut self) -> Option<String> {
        let b = self.0.lock().unwrap();
        // on its network until a VM has the band
        (b.fault != Fault::HostDropped || b.stream.is_none() || b.reconnected).then(|| "home".into())
    }
    fn reconnect(&mut self, _: Duration) -> bool {
        self.0.lock().unwrap().reconnected = true;
        true
    }
    fn wiring(&mut self, _: &str, _: &str) -> Wiring {
        let b = self.0.lock().unwrap();
        let on = b.attached && b.fault != Fault::NotWired || b.fault == Fault::StaysWired;
        Wiring { tap_up: on, iface_up: on, tap_to_iface: on, iface_to_tap: on, redirected: b.redirected }
    }
    fn own_mac(&mut self) -> String {
        "02:00:00:00:00:09".into()
    }
    fn mac(&mut self, _: &str) -> String {
        self.0.lock().unwrap().mac.clone()
    }
    fn sniff(&mut self, _: &str) -> Box<dyn FnMut(&[u8], Duration) -> usize> {
        let lost = self.0.lock().unwrap().fault == Fault::FramesLost;
        Box::new(move |_, _| if lost { 3 } else { 10 })
    }
    fn bridge(&mut self, _: &str) -> Result<Value, String> {
        Ok(json!({"sessions": {"77": {"iface": "mshw5g"}}}))
    }
}

fn outcome(f: Body, fault: Fault) -> Outcome {
    let _g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut c = Fake::new(fault);
    let b = c.b.clone();
    let o = done(guarded(&mut c, &mut FakeRadio(b.clone()), f));
    if fault == Fault::HostDropped {
        assert!(b.lock().unwrap().reconnected, "the phone's Wi-Fi must be brought back");
    }
    o
}

fn green(f: Body) {
    let o = outcome(f, Fault::None);
    assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
}

fn red(f: Body, fault: Fault, says: &str) {
    match outcome(f, fault) {
        Outcome::Fail { what, .. } => assert!(what.contains(says), "{what}"),
        o => panic!("{fault:?} should fail with {says:?}: {o:?}"),
    }
}

#[test]
fn scan_case() {
    let f: Body = |c, r| scan(c, r, "5g");
    green(f);
    assert!(matches!(outcome(f, Fault::BothBands), Outcome::Pass { .. }));
    red(f, Fault::WrongChannels, "should give the channels");
    red(f, Fault::HearsOthers, "none of those");
    red(f, Fault::HearsNothing, "hears 0");
    red(f, Fault::HostDropped, "lost its own Wi-Fi");
    assert!(matches!(outcome(|c, r| scan(c, r, "any"), Fault::None), Outcome::NotHere { .. }));
}

#[test]
fn frames_case() {
    green(frames);
    red(frames, Fault::NotWired, "redirected to each other");
    red(frames, Fault::FramesLost, "3 reached");
}

#[test]
fn limits_case() {
    green(limits);
    red(limits, Fault::ScansAnyway, "should be refused (-22); status 0");
    red(limits, Fault::JoinsAnyway, "on an unknown channel");
    red(limits, Fault::TakesAnyMac, "the phone's own MAC");
}

#[test]
fn release_case() {
    green(release);
    red(release, Fault::NotTold, "DETACHED");
    red(release, Fault::ScanLeftRunning, "wasn't told that it ended");
    red(release, Fault::StaysWired, "down and apart");
}

#[test]
fn killed_case() {
    green(killed);
    red(killed, Fault::StaysWired, "still up or wired");
}

/// `iw phy` as iw prints it: the nio's kind of radio, and a WCN3990 as ath10k declares it.
#[test]
fn what_the_radio_can_do() {
    let two = "\tvalid interface combinations:\n\t\t * #{ managed, P2P-client } <= 2, #{ P2P-GO } <= 1, #{ P2P-device } <= 1,\n\t\t   total <= 3, #channels <= 2\n\t\t * #{ managed } <= 2, #{ AP } <= 1,\n\t\t   total <= 3, #channels <= 1\n\tHT Capability overrides:\n";
    let one = "\tvalid interface combinations:\n\t\t * #{ managed } <= 2, #{ P2P-client, P2P-GO, AP } <= 2,\n\t\t   total <= 4, #channels <= 1, STA/AP BI must match\n\t\t * #{ managed } <= 1, #{ IBSS } <= 1,\n\t\t   total <= 2, #channels <= 1\n\tHT Capability overrides:\n";
    let (two, one) = (radio::combinations(two), radio::combinations(one));
    assert_eq!(two, [Combination { stations: 2, channels: 2 }, Combination { stations: 2, channels: 1 }]);
    assert_eq!(one, [Combination { stations: 2, channels: 1 }, Combination { stations: 1, channels: 1 }]);
    // iw leaves a line empty between two combinations (the nio's QCA6390)
    let apart = "\tvalid interface combinations:\n\t\t * #{ managed } <= 2, #{ AP, P2P-client, P2P-GO } <= 16, #{ P2P-device } <= 1,\n\t\t   total <= 16, #channels <= 1, STA/AP BI must match\n\n\t\t * #{ managed } <= 2, #{ AP, P2P-client, P2P-GO } <= 16, #{ P2P-device } <= 1,\n\t\t   total <= 4, #channels <= 2, STA/AP BI must match\n\tHT Capability overrides:\n\t\t * MCS: ff\n";
    assert_eq!(radio::combinations(apart), [Combination { stations: 2, channels: 1 }, Combination { stations: 2, channels: 2 }]);
    let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    let have = [("2g", [2412].into()), ("5g", [5180].into())].into();
    assert!(handles_verdict(&ids(&["wifi:2g", "wifi:5g"]), &two, &have).is_ok());
    assert!(handles_verdict(&ids(&["wifi:2g", "wifi:5g"]), &one, &have).is_err());
    assert!(handles_verdict(&ids(&["wifi:any"]), &one, &have).is_ok());
    assert!(handles_verdict(&ids(&["wifi:any"]), &[], &have).is_err());
}

#[test]
fn tool_output() {
    let c = radio::channels("Band 1:\n\t* 2412.0 MHz [1] (20.0 dBm)\n\t* 2484 MHz [14] (disabled)\nBand 2:\n\t* 5180 MHz [36] (23.0 dBm)\n\t* 5955 MHz [1]\n");
    assert_eq!(c, [("2g", [2412].into()), ("5g", [5180].into()), ("6g", [5955].into())].into());
    let h = radio::heard("BSS AA:bb:cc:00:00:01(on wlan0) -- associated\n\tlast seen: 1 ms\n\tfreq: 5180.0\n\tSSID: x\nBSS 02:00:00:00:00:02(on wlan0)\n\tfreq: 2412\n");
    assert_eq!(h, [("aa:bb:cc:00:00:01".to_string(), 5180), ("02:00:00:00:00:02".to_string(), 2412)].into());
    let t = "filter parent ffff: protocol all pref 49152 basic chain 0\n  action order 1: mirred (Egress Redirect to device mshw5g) stolen\n \tindex 1 ref 1 bind 1\n \tAction statistics:\n\tSent 460 bytes 10 pkt (dropped 0, overlimits 0 requeues 0)\n";
    assert_eq!(radio::redirect(t, "mshw5g"), (true, 10));
    assert_eq!(radio::redirect(t, "mshw2g").0, false);
    assert_eq!(radio::redirect("", "mshw5g"), (false, 0));
}

#[test]
#[ignore = "reads this machine's Wi-Fi (changes nothing)"]
fn this_machine() {
    let mut p = radio::Phone::new().expect("a Wi-Fi interface");
    let ch = p.channels().unwrap();
    println!("{:?}\n{ch:?}\non {:?}\nheard {:?}", p.combinations(), p.connection().map(|_| "a network"), p.hear(&of_band(&ch, "any")).map(|h| h.len()));
    assert!(!ch.is_empty() && !p.combinations().unwrap().is_empty());
}
