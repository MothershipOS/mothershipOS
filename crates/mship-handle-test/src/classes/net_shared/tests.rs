//! The cases against the real guest code over loopback, with faults put in.

use std::cell::RefCell;
use std::sync::Mutex;

use super::*;

#[path = "../../../../mship-testguest/src/classes/net_shared.rs"]
#[allow(dead_code)]
mod guest_side;

/// the guest side has one pump, as a guest has
static ONE: Mutex<()> = Mutex::new(());

#[derive(Default, Clone, Copy, PartialEq)]
enum Fault {
    #[default]
    None,
    NoLease,
    NoNat,
    Damaged,
    DamagedDown,
    Slow,
    SlowDown,
    KeepsForwarding,
    RulesLeft,
    TapErrors,
    LeaseAfterRelease,
    NoCarrier,
    OtherLive,
}

struct Fake {
    fault: Fault,
    attached: bool,
    vm_dead: bool,
    pump_to: Option<String>,
}

thread_local! {
    static STATE: RefCell<(Fault, bool)> = const { RefCell::new((Fault::None, false)) };
}

impl Fake {
    fn new(fault: Fault) -> Self {
        STATE.with(|s| *s.borrow_mut() = (fault, false));
        Self { fault, attached: false, vm_dead: false, pump_to: None }
    }

    fn set(&mut self, on: bool) {
        self.attached = on;
        STATE.with(|s| s.borrow_mut().1 = on);
    }
}

const MAC: &str = "02:6d:76:4d:00:02";

impl Ctx for Fake {
    fn handles(&self, _: &str) -> Vec<Value> {
        vec![json!({"id": "internet:uplink", "contract": "mship.net-shared", "versions": ["1.0"], "caps": {"ipv4": true}})]
    }

    fn guest(&mut self, command: &str, mut args: Value) -> Result<Value, String> {
        let cmd = command.strip_prefix("net-shared.").unwrap();
        match cmd {
            "cards" => Ok(json!({"cards": [{"dev": "eth2", "mac": MAC, "mtu": 1500, "carrier": (self.attached || self.fault == Fault::NoCarrier) as u8}]})),
            "dhcp" if (self.attached && self.fault != Fault::NoLease) || self.fault == Fault::LeaseAfterRelease => {
                Ok(json!({"bad_checksums": 0, "lease": {"address": "10.200.77.2", "mask": "255.255.255.0", "gateway": "127.0.0.1", "dns": ["8.8.8.8"], "seconds": 1, "after_ms": 3}}))
            }
            "dhcp" => Ok(json!({"lease": null, "bad_checksums": 0, "offered": false})),
            "upload" if self.fault == Fault::Damaged => {
                args["seed"] = json!(args["seed"].as_u64().unwrap() ^ 4096);
                guest_side::run(cmd, &args)
            }
            "download" if self.fault == Fault::DamagedDown => {
                args["seed"] = json!(args["seed"].as_u64().unwrap() ^ 4096);
                guest_side::run(cmd, &args)
            }
            "pump" => {
                self.pump_to = Some(args["to"].to_string());
                guest_side::run(cmd, &args)
            }
            _ => guest_side::run(cmd, &args),
        }
    }

    fn attach(&mut self, _: &str) -> Result<(), String> {
        self.set(true);
        Ok(())
    }

    fn detach(&mut self, _: &str) -> Result<(), String> {
        self.set(false);
        if self.fault != Fault::KeepsForwarding && self.pump_to.is_some() {
            let _ = guest_side::run("pump_stop", &json!({})); // forwarding closed: nothing gets out any more
        }
        Ok(())
    }

    fn kill_vm(&mut self) -> Result<(), String> {
        self.set(false);
        self.vm_dead = true;
        Ok(())
    }
}

#[derive(Default)]
struct FakeNet {
    /// streams timed so far
    timed: std::cell::Cell<u32>,
}

/// what a stream carries here: 16 blocks
const STREAM: u64 = 1 << 20;

impl Net for FakeNet {
    fn outside(&self) -> Result<Endpoint, String> {
        Endpoint::on("127.0.0.1").map_err(|e| e.to_string())
    }

    // a stream of a fixed length that took a fixed time: how fast this PC is says nothing about the case
    fn length(&self) -> Length {
        Length::Bytes(STREAM)
    }

    fn took(&self, _: u64) -> u64 {
        let nth = self.timed.replace(self.timed.get() + 1);
        let slow = [Fault::Slow, Fault::SlowDown].get(nth as usize) == Some(&STATE.with(|s| s.borrow().0));
        if slow { 1000 } else { 100 }
    }

    fn nat_source(&self) -> String {
        if STATE.with(|s| s.borrow().0) == Fault::NoNat { "198.51.100.1".into() } else { "127.0.0.1".into() }
    }

    fn tap(&self, name: &str) -> Tap {
        let (fault, attached) = STATE.with(|s| *s.borrow());
        let live = if name == "vm77n2" { attached } else { fault == Fault::OtherLive };
        Tap { exists: true, up: live, addrs: if live { vec!["10.200.77.1/24".into()] } else { vec![] }, lost: 0 }
    }

    fn rules(&self, _: &str, _: &str) -> Result<Vec<String>, String> {
        let (fault, attached) = STATE.with(|s| *s.borrow());
        Ok(if attached || fault == Fault::RulesLeft { vec!["-A MSHIP_VM -i vm77n2 -j ACCEPT".into()] } else { vec![] })
    }

    fn dhcp_server(&self, _: &str) -> bool {
        STATE.with(|s| s.borrow().1)
    }

    fn cards(&self) -> Vec<vmnet::VmNet> {
        [("handle-test", 77, MAC), ("other", 5, "02:6d:76:05:00:02")]
            .map(|(vm, cid, mac)| vmnet::VmNet { vm: vm.into(), cid, nics: vec![vmnet::Nic { kind: "internet".into(), tap: format!("vm{cid}n2"), mac: mac.into() }] })
            .to_vec()
    }

    fn tap_write_errors(&self, _: &std::path::Path) -> usize {
        // one more at each look
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if STATE.with(|s| s.borrow().0) == Fault::TapErrors { N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) } else { 0 }
    }
}

type Run = fn(&mut dyn Ctx, &dyn Net) -> Step<String>;

fn outcome(f: Run, fault: Fault) -> Outcome {
    let _g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    done(f(&mut Fake::new(fault), &FakeNet::default()))
}

fn green(f: Run) {
    let o = outcome(f, Fault::None);
    assert!(matches!(o, Outcome::Pass { .. }), "{o:?}");
}

fn red(f: Run, fault: Fault, says: &str) {
    match outcome(f, fault) {
        Outcome::Fail { what, .. } => assert!(what.contains(says), "{what}"),
        o => panic!("should fail with {says:?}: {o:?}"),
    }
}

#[test]
fn token_case() {
    green(token);
    red(token, Fault::NoLease, "no DHCP lease");
    red(token, Fault::NoNat, "should appear as the phone");
}

#[test]
fn transfer_case() {
    green(transfer);
    red(transfer, Fault::Damaged, "upload: byte 0 of");
    red(transfer, Fault::DamagedDown, "download: byte 0 of");
    red(transfer, Fault::Slow, "upload: 8.4 Mbit/s");
    red(transfer, Fault::SlowDown, "download: 8.4 Mbit/s");
    red(transfer, Fault::TapErrors, "could not write");
}

#[test]
fn mtu_case() {
    green(mtu);
}

#[test]
fn release_case() {
    green(release);
    red(release, Fault::KeepsForwarding, "still got out");
    red(release, Fault::RulesLeft, "should be empty");
    red(release, Fault::LeaseAfterRelease, "still gets a lease");
}

#[test]
fn killed_and_isolation() {
    green(killed);
    red(killed, Fault::RulesLeft, "after the VM was killed");
    green(isolation);
    red(isolation, Fault::OtherLive, "is live");
}

#[test]
fn carrier_case() {
    let go = |f| {
        let mut c = Fake::new(f);
        done(carrier_of(&mut c, MAC))
    };
    assert!(matches!(go(Fault::None), Outcome::Pass { .. }));
    assert!(matches!(go(Fault::NoCarrier), Outcome::Fail { .. }));
}

#[test]
fn verdicts() {
    let good = json!({"address": "10.200.77.2", "mask": "255.255.255.0", "gateway": "10.200.77.1", "dns": ["8.8.8.8"], "seconds": 1, "after_ms": 3});
    let tap = ["10.200.77.1/24".to_string()];
    assert!(lease_verdict(&good, 0, 77, &tap).is_ok());
    assert!(lease_verdict(&good, 2, 77, &tap).is_err());
    assert!(lease_verdict(&good, 0, 77, &[]).is_err());
    assert!(lease_verdict(&good, 0, 78, &tap).is_err());
    // short, slow, broken off
    assert!(stream_verdict("up", 1000, 999, 1, None, &Value::Null).is_err());
    assert!(stream_verdict("up", 1_000_000, 1_000_000, 1000, None, &Value::Null).is_err());
    assert!(stream_verdict("up", 100_000_000, 100_000_000, 1000, None, &json!("reset")).is_err());
    assert_eq!(stream_verdict("up", 100_000_000, 100_000_000, 1000, None, &Value::Null).unwrap(), 800.0);
    // no uplink isn't the handle's fault; a phone that has one and a VM that hasn't is
    let s = |h, g| vec![("8.8.8.8".to_string(), h, g)];
    assert!(matches!(uplink_verdict("wlan0", &s(false, Err("x".into()))), Err(Outcome::Manual { .. })));
    assert!(matches!(uplink_verdict("wlan0", &s(true, Err("x".into()))), Err(Outcome::Fail { .. })));
    assert!(uplink_verdict("wlan0", &s(true, Ok(json!({})))).is_ok());
    assert!(cellular("rmnet_data0") && !cellular("wlan0"));
}

/// The cases as on the phone, against a real mship-net and the test guest in a network namespace of its own (root, no
/// VM): MSHIP_NET_TEST_GUEST is the guest's socket. Prints every outcome; MSHIP_NET_TEST_EXPECT names the cases that
/// must fail (a fault was put in), by the start of their names.
#[test]
#[ignore = "root, mship-net and a namespaced guest: see the doc comment"]
fn against_the_real_service() {
    struct Real(crate::guest::Addr);
    let ctl = |m: String| match mship_core::ctl::request("/run/mothership/net.sock", &m, Duration::from_secs(5)) {
        Ok(r) if r.starts_with("ok") => Ok(()),
        r => Err(format!("{r:?}")),
    };
    impl Ctx for Real {
        fn handles(&self, _: &str) -> Vec<Value> {
            let t = std::fs::read_to_string("/run/mothership/handles/net.json").unwrap();
            serde_json::from_str::<Value>(&t).unwrap()["handles"].as_array().unwrap().clone()
        }
        fn guest(&mut self, command: &str, args: Value) -> Result<Value, String> {
            crate::guest::call(&self.0, command, args, Duration::from_secs(20))
        }
        fn attach(&mut self, _: &str) -> Result<(), String> {
            mship_core::ctl::request("/run/mothership/net.sock", "attach handle-test", Duration::from_secs(5)).map(|_| ()).map_err(|e| e.to_string())
        }
        fn detach(&mut self, _: &str) -> Result<(), String> {
            mship_core::ctl::request("/run/mothership/net.sock", "detach handle-test user", Duration::from_secs(5)).map(|_| ()).map_err(|e| e.to_string())
        }
        fn kill_vm(&mut self) -> Result<(), String> {
            self.detach("")
        }
    }
    let mut c = Real(crate::guest::Addr::Unix(std::env::var("MSHIP_NET_TEST_GUEST").unwrap().into()));
    let expect: Vec<String> = std::env::var("MSHIP_NET_TEST_EXPECT").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    let mut wrong = vec![];
    for case in cases() {
        let o = (case.run)(&mut c);
        println!("{}: {o:?}", case.name);
        if matches!(o, Outcome::Fail { .. }) != expect.iter().any(|e| case.name.starts_with(e.as_str())) {
            wrong.push(case.name);
        }
        let _ = ctl("detach handle-test user".into());
    }
    assert!(wrong.is_empty(), "not as expected: {wrong:?}");
}
