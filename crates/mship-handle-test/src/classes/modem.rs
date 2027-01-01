//! mship.modem: docs/contracts/mship.modem-1.md
//!
//! The far end is the modem: its AT port (a query the service passes on) and its own QMI services, read here on QRTR.
//! Nothing here dials, sends, registers, searches or sets anything, and the guest's side refuses to
//! (mship-testguest, QUERIES). Lending and taking back are the product's: taking back sends the modem AT+CHUP and
//! AT+CFUN=1, so with the radio off (flight mode) the cases that lend are for a person.
//!
//! No case: SMS, calls, data calls, network selection, mode preference and radio power (they transmit or change
//! settings: modem.calls says what to do), the contexts' setup, the unsolicited results on a change of network, and a
//! restart of the service (it serves the modem's files; without them the modem resets itself and writes its NV).
//! IMEI and ICCID never go into the evidence.

use serde_json::{Value, json};

use super::sensors::phone::{self, DMS, Phone, Real, Run, attach, detach, fail, guest, offered, outcome, status, wait_status};
use crate::{Case, Ctx, Level, Outcome};

const CTL: &str = "/run/mothership/modem.sock";
const LOG: &str = "journalctl -u mship-modem";
const DIALECT: &str = "mship-devices modem/radio.rs";
const GROUP: &str = "cellular";
/// the modem's data device: an external modem's (PCIe/MHI), or the IPA's for one in the SoC
const DATA_PATHS: &[&str] = &["mhi_hwip0", "rmnet_ipa0"];
/// the simulator's "not available"
const NA: i64 = 0x7fff_ffff;

pub fn cases() -> Vec<Case> {
    macro_rules! case {
        ($name:literal, $level:ident, $f:ident, $what:literal) => {
            Case { name: $name, what: $what, level: Level::$level, run: |c| outcome($f(c, &mut Real::default())) }
        };
    }
    vec![
        case!("modem.hardware", Host, hardware, "The mobile network is offered to VMs, but nothing is behind it: no signal, no calls, no data"),
        case!("modem.caps", Host, caps, "A VM cannot tell what the modem offers"),
        case!("modem.identity", Data, identity, "The VM talks to an answering machine, not to the phone's modem"),
        case!("modem.network", Data, network, "The VM shows a wrong signal or operator"),
        case!("modem.lent", Lifecycle, lent, "The VM keeps the modem after it was taken back, or gets no modem when it is lent again"),
        case!("modem.killed", Lifecycle, killed, "After a VM crashes the phone has no mobile data"),
        case!("modem.calls", Data, calls, "Calls, SMS or mobile data do not work in the VM"),
    ]
}

/// The modem's AT ports (the kernel's WWAN names: wwan0at0).
fn at_ports(p: &dyn Phone) -> Vec<String> {
    p.list("/dev").into_iter().filter(|n| n.starts_with("wwan") && n.contains("at")).collect()
}

/// The handle, with a modem behind it that mship-modem can drive.
fn behind(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Result<Value, Outcome> {
    let h = offered(ctx, p, "modem")?;
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    let look = "mship-modem drives an external modem (AT port, MHI data path); a port whose modem is in the SoC must not offer modem:0 until \
                there is a QMI backend (modem/main.rs, serve: published at every start)";
    if at_ports(p).is_empty() {
        let qmi = if s["modem"].is_null() { "none answers QMI either".to_string() } else { format!("one answers QMI ({}), which guests cannot use", s["modem"].as_str().unwrap_or("?")) };
        let is = if h["present"] == false { "the port has a modem (device.json)" } else { "the handle is offered" };
        return fail(format!("{is}, but no modem has an AT port (/dev/wwan*at*); {qmi}"), look);
    }
    if s["modem"].is_null() {
        return fail(format!("the AT port {} is there, but the modem's QMI services are not", at_ports(p)[0]), LOG);
    }
    Ok(h)
}

/// Taking the modem back switches its radio on: only where it is on already.
fn may_lend(p: &mut dyn Phone) -> Result<(), Outcome> {
    // Get Operating Mode: 0 online
    let r = p.qmi_read(DMS, 0x002d).or_else(|e| fail(format!("the modem's operating mode: {e}"), LOG))?;
    match r.get(&1).and_then(|v| v.first()) {
        Some(0) => Ok(()),
        m => Err(Outcome::Manual { todo: format!("The modem's radio is off (mode {m:?}), and taking the modem back from a VM switches it on: end flight mode, then run this again") }),
    }
}

fn hardware(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    let net = p.list("/sys/class/net");
    let Some(path) = DATA_PATHS.iter().find(|d| net.iter().any(|n| n == *d)) else {
        return fail(format!("the modem has no data path: no network device {}", DATA_PATHS.join(" or ")), "dmesg (mhi_net, ipa), modem/endpoint.rs");
    };
    let r = p.qmi_read(DMS, 0x0025).or_else(|e| fail(format!("the modem does not say who it is: {e}"), LOG))?;
    let imei = r.get(&0x11).map(|v| v.iter().filter(|c| c.is_ascii_digit()).count()).unwrap_or(0);
    if imei < 14 {
        return fail(format!("the modem's IMEI has {imei} digits: its NV is empty or not served"), "/var/lib/mothership/modem/efs-backup, the port's modem notes");
    }
    Ok(format!("AT port {}, data path {path}, an IMEI of {imei} digits over QMI", at_ports(p)[0]))
}

fn caps(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    let h = offered(ctx, p, "modem")?;
    let c = &h["caps"];
    let is = |k: &str, want: &str| c[k] == want || c[k].as_array().is_some_and(|a| a.iter().any(|x| x == want));
    let mut wrong: Vec<String> = [("at", "cuttlefish-modem-simulator"), ("data", "ipv4"), ("voice", "signalling"), ("sms", "3gpp"), ("nr", "nsa")]
        .into_iter().filter(|(k, w)| !is(k, w)).map(|(k, w)| format!("{k}: {}, not {w}", c[k])).collect();
    if c["slots"].as_u64().is_none_or(|n| n == 0) {
        wrong.push(format!("slots: {}, not the number of SIM slots", c["slots"]));
    }
    if !wrong.is_empty() {
        return fail(format!("the handle's caps are not the contract's: {}", wrong.join("; ")), "modem/main.rs, publish_handles, or the contract's Caps");
    }
    Ok(format!("{c}"))
}

fn ask(ctx: &mut dyn Ctx, cmd: &str) -> Result<Vec<String>, Outcome> {
    let r = guest(ctx, "modem.ask", json!({"cmd": cmd}))?;
    Ok(r.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect())
}

/// A query's one answer line after `prefix` (unsolicited results may come between); it must end with OK.
fn answer(ctx: &mut dyn Ctx, cmd: &str, prefix: &str) -> Result<String, Outcome> {
    let r = ask(ctx, cmd)?;
    match r.iter().find_map(|l| l.strip_prefix(prefix)) {
        Some(v) if r.last().is_some_and(|l| l == "OK") => Ok(v.trim().to_string()),
        // never the answer itself for an identity
        _ => fail(format!("{cmd}: expected {prefix}... and OK, got {} lines, last {:?}", r.len(), r.last()), DIALECT),
    }
}

fn connect(ctx: &mut dyn Ctx) -> Result<(), Outcome> {
    guest(ctx, "modem.connect", Value::Null).map(|_| ())
}

/// A query only the modem itself answers (its model). An empty slot says a bare OK, a closed port ERROR.
fn model(ctx: &mut dyn Ctx) -> Result<Option<String>, Outcome> {
    let r = ask(ctx, "AT+CGMM")?;
    let line = r.iter().find(|l| !l.starts_with(['+', '%', '^']) && *l != "OK" && *l != "ERROR" && *l != "AT+CGMM").cloned();
    Ok(line.filter(|_| r.last().is_some_and(|l| l == "OK")))
}

fn identity(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    may_lend(p)?;
    attach(ctx, GROUP)?;
    connect(ctx)?;
    let Some(model) = model(ctx)? else {
        let s = status(p, CTL).unwrap_or(Value::Null);
        return fail(format!("AT+CGMM: the modem's AT port gave the guest no answer (port open: {}, lent to {})", s["at_port"], s["lent"]), LOG);
    };
    let imei = ask(ctx, "AT+CGSN")?;
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let real = p.qmi_read(DMS, 0x0025).or_else(|e| fail(e, LOG))?.get(&0x11).map(|v| digits(&String::from_utf8_lossy(v))).unwrap_or_default();
    if real.is_empty() || !imei.iter().any(|l| digits(l) == real) {
        return fail("AT+CGSN in the guest is not the IMEI the modem gives over QMI", DIALECT);
    }
    Ok(format!("the modem's AT port answered the guest ({model}); the guest's IMEI is the one the modem gives over QMI"))
}

/// `LTE RSRP -97 dBm` in the service's summary, which comes from the modem over QMI.
fn rsrp(network: &str) -> Option<i64> {
    network.split("LTE RSRP ").nth(1)?.split(' ').next()?.parse().ok()
}

fn network(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    may_lend(p)?;
    attach(ctx, GROUP)?;
    connect(ctx)?;
    let csq = answer(ctx, "AT+CSQ", "+CSQ:")?;
    let v: Vec<i64> = csq.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    if v.len() != 22 {
        return fail(format!("AT+CSQ has {} values, the simulator's dialect 22", v.len()), DIALECT);
    }
    let cops = answer(ctx, "AT+COPS?", "+COPS:")?;
    let reg = answer(ctx, "AT+CREG?", "+CREG:")?;
    let ps = answer(ctx, "AT+CEREG?", "+CEREG:")?;
    let tech = answer(ctx, "AT+CTEC?", "+CTEC:")?;
    if answer(ctx, "AT+CTEC=?", "+CTEC:")? != "0,1,5,6" {
        return fail("AT+CTEC=? is not 0,1,5,6 (GSM, WCDMA, LTE, NR)", DIALECT);
    }
    let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
    let net = s["network"].as_str().unwrap_or("").to_string();
    // "Home/Home, Lte, 26201 Telekom.de, LTE RSRP -97 dBm"
    let on = |s: &str| s.starts_with("Home") || s.starts_with("Roaming");
    let (cs_here, ps_here) = net.split(',').next().and_then(|r| r.split_once('/')).unwrap_or_default();
    for (what, line, here) in [("+CREG", &reg, cs_here), ("+CEREG", &ps, ps_here)] {
        let there = matches!(line.split(',').nth(1).map(str::trim), Some("1" | "5"));
        if there != on(here) {
            return fail(format!("{what}: {line} in the guest, the modem says {here:?}"), DIALECT);
        }
    }
    if let Some(name) = cops.split(',').nth(2).filter(|n| *n != "0" && !net.contains(*n)) {
        return fail(format!("the guest's operator is {name:?}, the modem's network {net:?}"), DIALECT);
    }
    if let (Some(dbm), Some("5")) = (rsrp(&net), tech.split(',').next()) {
        // measured a moment apart
        if v[8] == NA || (v[8] + dbm).abs() > 10 {
            return fail(format!("LTE RSRP {} (positive dBm) in the guest, {dbm} dBm from the modem", v[8]), DIALECT);
        }
    }
    Ok(format!("guest: +CREG {reg}, +CEREG {ps}, +COPS {cops}, +CTEC {tech}; the modem: {net}"))
}

/// The empty slot: a modem without SIM and service that nothing gets through.
fn empty(ctx: &mut dyn Ctx, when: &str) -> Result<(), Outcome> {
    connect(ctx)?;
    let look = "mship-devices modem/radio.rs, empty_slot, and main.rs, guest";
    for (cmd, want) in [("AT+CPIN?", "+CME ERROR: 10"), ("AT+CREG?", "+CREG: 0,0"), ("AT+CEREG?", "+CEREG: 0,0"), ("AT+CICCID", "+CME ERROR: 10")] {
        let r = ask(ctx, cmd)?;
        if !r.iter().any(|l| l == want) {
            return fail(format!("{when}, {cmd}: expected {want} (no SIM, no service), got {} lines, last {:?}", r.len(), r.last()), look);
        }
    }
    let csq = answer(ctx, "AT+CSQ", "+CSQ:")?;
    if csq.split(',').any(|v| v.trim() != NA.to_string()) {
        return fail(format!("{when} the guest still sees a signal: {csq}"), look);
    }
    if model(ctx)?.is_some() {
        return fail(format!("{when} the guest's queries still reach the modem"), look);
    }
    Ok(())
}

fn closes(ctx: &mut dyn Ctx, when: &str) -> Result<(), Outcome> {
    if guest(ctx, "modem.closed", json!({"ms": 5000}))? != true {
        return fail(format!("{when}: the guest's AT connection stays open, its radio stack does not start over"), "modem/main.rs, attach and release (kick)");
    }
    Ok(())
}

fn lent(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    may_lend(p)?;
    detach(ctx, GROUP)?;
    let had_data = status(p, CTL).or_else(|e| fail(e, LOG))?["host_data"]["address"].is_string();
    empty(ctx, "before lending")?;
    let me = ctx.vm().name;
    for round in ["lent", "lent again"] {
        attach(ctx, GROUP)?;
        closes(ctx, round)?;
        connect(ctx)?;
        if model(ctx)?.is_none() {
            return fail(format!("{round}: the guest does not reach the modem"), LOG);
        }
        // fresh: nothing from before
        if ask(ctx, "AT+CGDCONT?")? != ["OK"] || ask(ctx, "AT+CGACT?")? != ["OK"] {
            return fail(format!("{round}: data contexts from before are still there"), "modem/main.rs, attach (radio.reset)");
        }
        let s = status(p, CTL).or_else(|e| fail(e, LOG))?;
        if s["lent"] != me.as_str() || s["host_data"]["address"].is_string() {
            return fail(format!("{round}: the service has it lent to {}, the host's own data is {}", s["lent"], if s["host_data"].is_null() { "off" } else { "on" }), LOG);
        }
        detach(ctx, GROUP)?;
        closes(ctx, "taken back")?;
        empty(ctx, "taken back")?;
    }
    host_again(p, had_data)?;
    Ok(format!("twice: no SIM and no service while empty, the modem while lent; then the host's{}", if had_data { ", with its mobile data" } else { " (it had no mobile data before)" }))
}

/// The host's default: nobody has it, its AT port is closed, the host's mobile data is back if it was there.
fn host_again(p: &mut dyn Phone, had_data: bool) -> Result<(), Outcome> {
    let (s, ok) = wait_status(p, CTL, if had_data { 40_000 } else { 5000 },
                              |s| s["lent"].is_null() && s["vm_data"] == json!({}) && s["at_port"] == false && (!had_data || s["host_data"]["address"].is_string()));
    if !ok {
        return fail(format!("back with the host: lent to {}, AT port open: {}, VM data calls: {}, the host's data: {}", s["lent"], s["at_port"],
                            s["vm_data"].as_object().map_or(0, |o| o.len()), if s["host_data"]["address"].is_string() { "on" } else { "off" }), LOG);
    }
    Ok(())
}

fn killed(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    may_lend(p)?;
    let had_data = status(p, CTL).or_else(|e| fail(e, LOG))?["host_data"]["address"].is_string();
    attach(ctx, GROUP)?;
    connect(ctx)?;
    if model(ctx)?.is_none() {
        return fail("the guest does not reach the modem", LOG);
    }
    phone::killed(ctx, p, |p| {
        host_again(p, had_data)?;
        Ok("a killed VM's modem is the host's again".into())
    })
}

fn calls(ctx: &mut dyn Ctx, p: &mut dyn Phone) -> Run {
    behind(ctx, p)?;
    Err(Outcome::Manual { todo: "With a SIM in the phone and the mobile network given to an Android VM: open a web page without Wi-Fi, send and receive an SMS, \
                                 ring the phone and answer (no speech path yet)".into() })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::sensors::fake::*;
    use super::*;

    const IMEI: &str = "490154203237518";

    #[derive(Clone, Copy, PartialEq)]
    enum Bad {
        None,
        /// polaris: a modem inside the SoC, QMI only
        QmiOnly,
        /// the service answers, the modem's port is dead
        DeadPort,
        OtherImei,
        Signal,
        Operator,
        StaysOpen,
        Leaks,
        NoHostData,
        FlightMode,
    }

    fn world(bad: Bad) -> (FakeCtx, FakePhone) {
        let w = Shared::default();
        let guest = Box::new(move |cmd: &str, a: &Value, w: &mut World| Ok(match cmd {
            "modem.closed" => json!(bad != Bad::StaysOpen),
            "modem.ask" => {
                let c = a["cmd"].as_str().unwrap();
                let na = vec![NA.to_string(); 22];
                if w.attached || bad == Bad::Leaks {
                    let mut v = na.clone();
                    v[8] = if bad == Bad::Signal { "60" } else { "97" }.into();
                    match c {
                        "AT+CGMM" if bad == Bad::DeadPort => json!(["ERROR"]),
                        "AT+CGMM" => json!(["+CSQ: 1", "SDX55", "OK"]),
                        "AT+CGSN" => json!([if bad == Bad::OtherImei { "000000000000000" } else { IMEI }, "OK"]),
                        "AT+CSQ" => json!([format!("+CSQ: {}", v.join(",")), "OK"]),
                        "AT+COPS?" => json!([format!("+COPS: 0,2,{}", if bad == Bad::Operator { "26202" } else { "26201" }), "OK"]),
                        "AT+CREG?" => json!(["+CREG: 0,1", "OK"]),
                        "AT+CEREG?" => json!(["+CEREG: 0,1", "OK"]),
                        "AT+CTEC?" => json!(["+CTEC: 5,63", "OK"]),
                        "AT+CTEC=?" => json!(["+CTEC: 0,1,5,6", "OK"]),
                        _ => json!(["OK"]),
                    }
                } else {
                    match c {
                        "AT+CPIN?" | "AT+CICCID" => json!(["+CME ERROR: 10"]),
                        "AT+CSQ" => json!([format!("+CSQ: {}", na.join(",")), "OK"]),
                        "AT+CREG?" => json!(["+CREG: 0,0", "OK"]),
                        "AT+CEREG?" => json!(["+CEREG: 0,0", "OK"]),
                        _ => json!(["OK"]),
                    }
                }
            }
            _ => Value::Null,
        }));
        let h = json!({"id": "modem:0", "caps": {"at": "cuttlefish-modem-simulator", "data": ["ipv4"], "slots": 2, "voice": "signalling", "sms": "3gpp", "nr": "nsa"}});
        let c = FakeCtx { w: w.clone(), handles: vec![h], guest, attach_fails: false, ported: true, keeps: false };
        let mut p = FakePhone::new(&w);
        if bad != Bad::QmiOnly {
            p.files.insert("/dev".into(), vec!["null".into(), "wwan0at0".into()]);
        }
        p.files.insert("/sys/class/net".into(), vec!["mhi_hwip0".into()]);
        p.qmi_read.insert((DMS, 0x25), BTreeMap::from([(0x11, IMEI.into())]));
        p.qmi_read.insert((DMS, 0x2d), BTreeMap::from([(1, vec![u8::from(bad == Bad::FlightMode)])]));
        p.control = Box::new(move |_, _, w| {
            let was = w.v.contains_key("was") || w.attached || w.killed;
            if was {
                w.v.insert("was".into(), json!(1));
            }
            let data = !w.attached && !(bad == Bad::NoHostData && was);
            Ok(json!({"modem": "qrtr node 3", "lent": w.attached.then_some("handle-test"), "at_port": w.attached, "vm_data": {},
                      "host_data": if data { json!({"address": "10.0.0.2/30"}) } else { Value::Null },
                      "network": "Home/Home, Lte, 26201 Telekom.de, LTE RSRP -97 dBm"}).to_string())
        });
        (c, p)
    }

    type Body = fn(&mut dyn Ctx, &mut dyn Phone) -> Run;

    fn run(f: Body, bad: Bad) -> Outcome {
        let (mut c, mut p) = world(bad);
        outcome(f(&mut c, &mut p))
    }

    #[test]
    fn a_good_modem_passes() {
        for f in [hardware, caps, identity, network, lent, killed] as [Body; 6] {
            let e = passes(run(f, Bad::None));
            assert!(!e.contains(IMEI), "{e}");
        }
        assert!(matches!(run(calls, Bad::None), Outcome::Manual { .. }));
    }

    #[test]
    fn a_phone_without_a_modem_is_no_failure() {
        for f in [hardware, caps, identity, network, lent, killed, calls] as [Body; 7] {
            let (mut c, mut p) = world(Bad::QmiOnly);
            c.handles[0]["present"] = json!(false);
            c.handles[0]["why"] = json!("not ported yet");
            c.ported = false;
            assert_eq!(outcome(f(&mut c, &mut p)), Outcome::NotHere { why: "not ported yet".into() });
        }
        // the port has one, and it isn't there
        let (mut c, mut p) = world(Bad::QmiOnly);
        c.handles[0]["present"] = json!(false);
        fails(outcome(hardware(&mut c, &mut p)), "the port has a modem (device.json), but no modem has an AT port");
    }

    #[test]
    fn faults_go_red() {
        for f in [hardware, identity, network, lent, killed, calls] as [Body; 6] {
            fails(run(f, Bad::QmiOnly), "no modem has an AT port");
        }
        fails(run(identity, Bad::DeadPort), "no answer");
        fails(run(identity, Bad::OtherImei), "not the IMEI");
        fails(run(network, Bad::Signal), "RSRP 60");
        fails(run(network, Bad::Operator), "26202");
        fails(run(lent, Bad::StaysOpen), "stays open");
        fails(run(lent, Bad::Leaks), "before lending");
        fails(run(lent, Bad::NoHostData), "the host's data: off");
        fails(run(killed, Bad::NoHostData), "the host's data: off");
    }

    #[test]
    fn never_switches_the_radio_on() {
        for f in [identity, network, lent, killed] as [Body; 4] {
            let (mut c, mut p) = world(Bad::FlightMode);
            assert!(matches!(outcome(f(&mut c, &mut p)), Outcome::Manual { .. }));
            assert!(!c.w.0.borrow().v.contains_key("was")); // never lent
        }
    }

    #[test]
    fn published_caps() {
        let (mut c, mut p) = world(Bad::None);
        c.handles[0]["caps"] = json!({"at": "3gpp-27.007", "data": ["ipv4"], "voice": "signalling"}); // as published today
        fails(outcome(caps(&mut c, &mut p)), "slots");
    }
}
