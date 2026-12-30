//! mship.wifi: docs/contracts/mship.wifi-1.md
//!
//! The test guest speaks the guest driver's wire protocol itself (guest/drivers/mship_wifi/mship_wifi_proto.h), so
//! the band, the bridge and the wiring are tested without a Wi-Fi driver in the test kernel. Nothing joins a network:
//! that is a Manual case. The phone's own connection is looked at before and after every case, and brought back.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use mship_core::vmnet;
use serde_json::{Value, json};

use super::net_shared::util::{Step, attach, done, fail, hex, random, unhex, until};
use crate::{Case, Ctx, Level, Outcome};

pub mod radio;

use radio::{Combination, Wiring};

const BRIDGE: &str = "crates/mship-devices/src/bin/wifi.rs; journalctl -u mship-wifi-bridge";
const RADIO: &str = "dmesg (the Wi-Fi driver and firmware), `iw dev`";

// ops and attributes of the wire protocol
const HELLO: u16 = 1;
const SCAN: u16 = 2;
const CONNECT: u16 = 4;
const SET_MAC: u16 = 6;
const SCAN_RESULT: u64 = 66;
const SCAN_DONE: u16 = 67;
const ATTACHED: u16 = 71;
const DETACHED: u16 = 72;
const A_VERSION: u16 = 1;
const A_STATUS: u16 = 2;
const A_SSID: u16 = 3;
const A_BSSID: u16 = 4;
const A_FREQ: u16 = 6;
const A_MAC: u16 = 17;
const A_CHANNELS: u16 = 39;
const A_ATTACHED_CHANNELS: u16 = 40;
const A_FREQS: u16 = 42;
const A_ABORTED: u16 = 43;
const A_DETACH_REASON: u16 = 50;

pub fn cases() -> Vec<Case> {
    vec![
        Case { name: "handles: the bands the radio can really lend", what: "A VM is offered Wi-Fi the phone can't give it next to its own", level: Level::Host, run: |c| on_phone(c, |c, r| handles(c, r)) },
        Case { name: "wifi-2g: its channels, and the networks the phone hears", what: "The VM finds no 2.4 GHz networks", level: Level::Data, run: |c| on_phone(c, |c, r| guarded(c, r, |c, r| scan(c, r, "2g"))) },
        Case { name: "wifi-5g: its channels, and the networks the phone hears", what: "The VM finds no 5 GHz networks", level: Level::Data, run: |c| on_phone(c, |c, r| guarded(c, r, |c, r| scan(c, r, "5g"))) },
        Case { name: "wifi-any: its channels, and the networks the phone hears", what: "The VM finds no Wi-Fi networks", level: Level::Data, run: |c| on_phone(c, |c, r| guarded(c, r, |c, r| scan(c, r, "any"))) },
        Case { name: "frames: the VM's card is joined to the radio", what: "The VM joins a network but gets no address", level: Level::Data, run: |c| on_phone(c, |c, r| guarded(c, r, frames)) },
        Case { name: "limits: other channels and addresses are refused", what: "A VM uses channels it wasn't given", level: Level::Data, run: |c| on_phone(c, |c, r| guarded(c, r, limits)) },
        Case { name: "join: the VM connects to a network", what: "The VM can't use Wi-Fi", level: Level::Data, run: join },
        Case { name: "release: scan ended, guest told, card and radio apart", what: "A VM keeps the radio after it was taken away", level: Level::Lifecycle, run: |c| on_phone(c, |c, r| guarded(c, r, release)) },
        Case { name: "killed VM: the radio is the phone's again", what: "After a VM crash the phone's Wi-Fi is stuck", level: Level::Lifecycle, run: |c| on_phone(c, |c, r| guarded(c, r, killed)) },
    ]
}

/// What the cases look at on the phone; a fake in the tests.
pub trait Radio {
    fn combinations(&mut self) -> Result<Vec<Combination>, String>;
    fn channels(&mut self) -> Result<BTreeMap<&'static str, BTreeSet<u32>>, String>;
    fn hear(&mut self, mhz: &BTreeSet<u32>) -> Result<BTreeMap<String, u32>, String>;
    /// the network the phone itself is on
    fn connection(&mut self) -> Option<String>;
    fn reconnect(&mut self, wait: Duration) -> bool;
    fn wiring(&mut self, tap: &str, iface: &str) -> Wiring;
    fn own_mac(&mut self) -> String;
    fn mac(&mut self, iface: &str) -> String;
    /// frames on an interface from now on: how many carried `payload` within the time
    fn sniff(&mut self, tap: &str) -> Box<dyn FnMut(&[u8], Duration) -> usize>;
    fn bridge(&mut self, socket: &str) -> Result<Value, String>;
}

type Body = fn(&mut dyn Ctx, &mut dyn Radio) -> Step<String>;

fn on_phone(c: &mut dyn Ctx, f: Body) -> Outcome {
    if published(c).is_empty() {
        return Outcome::NotHere { why: "no handle wifi:* is published (mship-wifi-bridge)".into() };
    }
    match radio::Phone::new() {
        Some(mut r) => done(f(c, &mut r)),
        None => fail("Wi-Fi handles are published, but the phone has no Wi-Fi interface", RADIO),
    }
}

fn published(c: &dyn Ctx) -> Vec<Value> {
    c.handles("wifi").into_iter().filter(|h| h["present"].as_bool().unwrap_or(true)).collect()
}

/// The case, and the phone's own Wi-Fi as it was: whatever happened, it is brought back.
fn guarded(c: &mut dyn Ctx, r: &mut dyn Radio, f: Body) -> Step<String> {
    let before = r.connection();
    let lent = c.holder(&first(c).0).is_ok_and(|o| o != "host");
    let out = f(c, r);
    if !lent {
        for h in published(c) {
            let _ = c.detach(h["group"].as_str().unwrap_or(""));
        }
    }
    let Some(net) = before else { return out };
    if until(Duration::from_secs(5), || r.connection().is_some()) {
        return out.map(|e| format!("{e}; the phone stayed on its own network"));
    }
    let back = r.reconnect(Duration::from_secs(20));
    out.and(Err(fail(format!("the phone lost its own Wi-Fi connection ({net}) during the test; {}", if back { "it is back now" } else { "it could not be brought back" }), RADIO)))
}

// ---------------------------------------------------------------- messages

fn attr(t: u16, v: &[u8]) -> Vec<u8> {
    let mut b = [&(v.len() as u16 + 4).to_le_bytes()[..], &t.to_le_bytes(), v].concat();
    b.resize(b.len().div_ceil(4) * 4, 0);
    b
}

/// An attribute of a message the guest shows.
fn get(m: &Value, t: u16) -> Option<Vec<u8>> {
    m["attrs"].as_array()?.iter().find(|a| a[0] == t).and_then(|a| a[1].as_str()).map(unhex)
}

fn number(m: &Value, t: u16) -> Option<i64> {
    let b = get(m, t)?;
    match b.len() {
        1 => Some(b[0].into()),
        2 => Some(u16::from_le_bytes([b[0], b[1]]).into()),
        4 => Some(i32::from_le_bytes(b.try_into().ok()?).into()),
        _ => None,
    }
}

fn numbers(m: &Value, t: u16) -> BTreeSet<u32> {
    get(m, t).unwrap_or_default().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn guest(c: &mut dyn Ctx, command: &str, args: Value) -> Step<Value> {
    c.guest(&format!("wifi.{command}"), args).map_err(|e| fail(format!("in the guest, {command}: {e}"), "the VM's vsock; crates/mship-devices/src/bin/wifi.rs"))
}

/// A request's status.
fn request(c: &mut dyn Ctx, op: u16, attrs: &[u8]) -> Step<i64> {
    let r = guest(c, "request", json!({"op": op, "id": 100 + op, "attrs": hex(attrs), "ms": 8000}))?;
    number(&r["found"], A_STATUS).ok_or_else(|| fail(format!("request {op} got no result in 8 s: {r}"), BRIDGE))
}

fn wait(c: &mut dyn Ctx, op: u16, ms: u64, what: &str) -> Step<Value> {
    let r = guest(c, "wait", json!({"op": op, "ms": ms}))?;
    if r["found"].is_null() {
        return Err(fail(format!("the guest should be told: {what}; in {ms} ms it got {} (stream ended: {})", r["others"], r["closed"]), BRIDGE));
    }
    Ok(r)
}

/// The guest driver's start: connected, a version agreed on.
fn hello(c: &mut dyn Ctx, r: &mut dyn Radio) -> Step<()> {
    guest(c, "open", json!({"cid": 2, "port": 7710}))?;
    let mac = card(c)?.mac;
    let a = [attr(A_VERSION, b"1.0"), attr(A_MAC, &unhex(&mac.replace(':', "")))].concat();
    let h = guest(c, "request", json!({"op": HELLO, "id": 1, "attrs": hex(&a), "ms": 5000}))?;
    if h["found"].is_null() || get(&h["found"], A_VERSION).as_deref() != Some(b"1.0") {
        return Err(fail(format!("hello should be answered with version 1.0; got {h}"), BRIDGE));
    }
    let (given, all) = (numbers(&h["found"], A_CHANNELS), r.channels().map_err(|e| fail(e, RADIO))?);
    let want: BTreeSet<u32> = all.iter().filter(|(b, _)| **b != "6g").flat_map(|(_, f)| f.clone()).collect();
    if given != want {
        return Err(fail(format!("hello should list the radio's {} channels {want:?}; it lists {given:?}", want.len()), "wifi.rs serve (channels are read once, when the service starts)"));
    }
    Ok(())
}

fn card(c: &dyn Ctx) -> Step<vmnet::Nic> {
    let vm = c.vm();
    // the same plan mothershipd makes the cards from
    vmnet::load(&vm.name)
        .unwrap_or_else(|| vmnet::plan_for(&vm.name, "cuttlefish-arm64", vm.cid))
        .card("wifi").cloned()
        .ok_or_else(|| fail(format!("{} has no wifi card", vm.name), "mothershipd vms.rs, crates/mship-core/src/vmnet.rs"))
}

/// The first Wi-Fi handle: (group, band).
fn first(c: &dyn Ctx) -> (String, String) {
    published(c).first().map(|h| (h["group"].as_str().unwrap_or("").into(), h["id"].as_str().unwrap_or("").trim_start_matches("wifi:").to_string())).unwrap_or_default()
}

/// The channels a handle stands for.
fn of_band(all: &BTreeMap<&'static str, BTreeSet<u32>>, band: &str) -> BTreeSet<u32> {
    all.iter().filter(|(b, _)| **b == band || band == "any" && **b != "6g").flat_map(|(_, f)| f.clone()).collect()
}

/// Lent, and the guest told which channels it has now: those of every band it holds (the harness may hold both).
fn lend(c: &mut dyn Ctx, r: &mut dyn Radio, group: &str, band: &str) -> Step<BTreeSet<u32>> {
    attach(c, group, BRIDGE)?;
    hello(c, r)?;
    let all = r.channels().map_err(|e| fail(e, RADIO))?;
    let mut want = of_band(&all, band);
    if want.is_empty() {
        return Err(fail(format!("wifi:{band} is published, but the radio has no enabled channel in that band"), RADIO));
    }
    let vm = c.vm().name;
    for h in published(c) {
        if c.holder(h["group"].as_str().unwrap_or("")).is_ok_and(|o| o == vm) {
            want.extend(of_band(&all, h["id"].as_str().unwrap_or("").trim_start_matches("wifi:")));
        }
    }
    // one message per band
    let mut got = numbers(&wait(c, ATTACHED, 10_000, "the band is attached (ATTACHED)")?["found"], A_ATTACHED_CHANNELS);
    while got != want {
        let m = guest(c, "wait", json!({"op": ATTACHED, "ms": 2000}))?;
        if m["found"].is_null() {
            return Err(fail(format!("wifi:{band} should give the channels {want:?}; the guest was given {got:?}"), BRIDGE));
        }
        got = numbers(&m["found"], A_ATTACHED_CHANNELS);
    }
    Ok(got)
}

/// (the band's interface, the VM's tap)
fn wires(c: &dyn Ctx, r: &mut dyn Radio) -> Step<(String, String)> {
    let socket = published(c).first().and_then(|h| h["control"]["socket"].as_str().map(String::from)).unwrap_or_default();
    let s = r.bridge(&socket).map_err(|e| fail(e, BRIDGE))?;
    let i = s["sessions"][c.vm().cid.to_string()]["iface"].as_str().map(String::from)
        .ok_or_else(|| fail(format!("the bridge has no interface for the VM (cid {}): {s}", c.vm().cid), BRIDGE))?;
    Ok((i, card(c)?.tap))
}

// ---------------------------------------------------------------- cases

fn handles(c: &mut dyn Ctx, r: &mut dyn Radio) -> Step<String> {
    let ids: BTreeSet<String> = published(c).iter().filter_map(|h| h["id"].as_str().map(String::from)).collect();
    let combos = r.combinations().map_err(|e| fail(e, RADIO))?;
    let have = r.channels().map_err(|e| fail(e, RADIO))?;
    handles_verdict(&ids, &combos, &have)
}

fn handles_verdict(ids: &BTreeSet<String>, combos: &[Combination], have: &BTreeMap<&'static str, BTreeSet<u32>>) -> Step<String> {
    let stations = combos.iter().map(|k| k.stations).max().unwrap_or(1);
    let two_channels = combos.iter().any(|k| k.stations >= 2 && k.channels >= 2);
    let look = "wifi.rs serve: the bands come from its configuration, not from the radio's interface combinations";
    if stations < 2 {
        return Err(fail(format!("the radio runs one station only, the phone's own; {ids:?} can't be lent next to it"), look));
    }
    let want: BTreeSet<String> = if two_channels {
        have.keys().filter(|b| **b != "6g").map(|b| format!("wifi:{b}")).collect()
    } else {
        ["wifi:any".to_string()].into()
    };
    if *ids != want {
        return Err(fail(format!("the radio runs {stations} stations on {} channel(s) at once: {want:?} expected, {ids:?} published", if two_channels { "2" } else { "1" }), look));
    }
    Ok(format!("{stations} stations at once, {}: {ids:?}", if two_channels { "on two channels" } else { "on one channel" }))
}

fn scan(c: &mut dyn Ctx, r: &mut dyn Radio, band: &str) -> Step<String> {
    let Some(h) = published(c).into_iter().find(|h| h["id"] == format!("wifi:{band}")) else {
        return Err(Outcome::NotHere { why: format!("no handle wifi:{band} on this phone") });
    };
    let channels = of_band(&r.channels().map_err(|e| fail(e, RADIO))?, band);
    // first, and from the host's own station: the kernel keeps one list of networks for the whole radio
    let host = r.hear(&channels).map_err(|e| fail(format!("the phone's own scan: {e}"), RADIO))?;
    let channels = lend(c, r, h["group"].as_str().unwrap_or(""), band)?;
    let mut status = 0;
    until(Duration::from_secs(8), || {
        // busy while the phone itself scans
        status = request(c, SCAN, &[]).unwrap_or(-1);
        if status == -i64::from(libc::EBUSY) {
            std::thread::sleep(Duration::from_secs(1));
        }
        status != -i64::from(libc::EBUSY)
    });
    if status != 0 {
        return Err(fail(format!("a scan request in wifi:{band} was refused: {status}"), format!("{BRIDGE}; {RADIO}")));
    }
    let done = wait(c, SCAN_DONE, 12_000, "the scan is over (SCAN_DONE)")?;
    if number(&done["found"], A_ABORTED) != Some(0) {
        return Err(fail("the scan was aborted", RADIO));
    }
    let guest: BTreeMap<String, u32> = done["others"].as_array().into_iter().flatten()
        .filter(|m| m["op"] == SCAN_RESULT)
        .filter_map(|m| Some((get(m, A_BSSID)?.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"), number(m, A_FREQ)? as u32)))
        .collect();
    scan_verdict(band, &channels, &host, &guest)
}

fn scan_verdict(band: &str, channels: &BTreeSet<u32>, host: &BTreeMap<String, u32>, guest: &BTreeMap<String, u32>) -> Step<String> {
    if let Some((b, f)) = guest.iter().find(|(_, f)| !channels.contains(f)) {
        return Err(fail(format!("the guest with wifi:{band} was given a network on {f} MHz ({b}), outside its channels"), "wifi.rs on_scan_done"));
    }
    let both = host.keys().filter(|b| guest.contains_key(*b)).count();
    if both > 0 {
        return Ok(format!("{} channels; the guest hears {} networks, {both} of the {} the phone hears itself", channels.len(), guest.len(), host.len()));
    }
    if host.is_empty() {
        return Err(Outcome::Manual { todo: format!("The phone itself hears no network in wifi:{band} (the VM heard {}): go near an access point of that band and run this again.", guest.len()) });
    }
    Err(fail(format!("the phone hears {} networks in wifi:{band}, the guest hears {} and none of those", host.len(), guest.len()), format!("{BRIDGE}; {RADIO}")))
}

fn frames(c: &mut dyn Ctx, r: &mut dyn Radio) -> Step<String> {
    let (group, band) = first(c);
    lend(c, r, &group, &band)?;
    let (iface, tap) = wires(c, r)?;
    let mac = card(c)?.mac;
    let cards = c.guest("net-shared.cards", json!({})).map_err(|e| fail(format!("in the guest: {e}"), "the test guest"))?;
    let dev = cards["cards"].as_array().into_iter().flatten().find(|x| x["mac"] == mac.as_str()).and_then(|x| x["dev"].as_str().map(String::from))
        .ok_or_else(|| fail(format!("the guest has no card with the MAC {mac} (the guest driver looks for 02:6d:73); it has {}", cards["cards"]), "mship-launch net_args"))?;
    let before = r.wiring(&tap, &iface);
    if !before.joined() {
        return Err(fail(format!("{tap} and {iface} should be up and redirected to each other: {before:?}"), "wifi.rs attach, redirect (tc, act_mirred)"));
    }
    let mut seen = r.sniff(&tap);
    let token = random::<16>();
    c.guest("net-shared.frames", json!({"dev": dev, "payload": hex(&token), "count": 10})).map_err(|e| fail(format!("sending frames in the guest: {e}"), "the guest's virtio-net card"))?;
    let n = seen(&token, Duration::from_millis(500));
    let moved = r.wiring(&tap, &iface).redirected.saturating_sub(before.redirected);
    if n < 10 || moved < 10 {
        return Err(fail(format!("10 frames from the guest's card: {n} reached {tap}, {moved} were passed on to {iface}"), "crosvm's log (`failed to write frame to tap`), `tc -s filter show dev <tap> ingress`"));
    }
    Ok(format!("10 marked frames from the guest's {dev} reached {tap} and were passed to {iface}; the way back is wired (frames on it need a joined network)"))
}

fn limits(c: &mut dyn Ctx, r: &mut dyn Radio) -> Step<String> {
    let (group, band) = first(c);
    let own = lend(c, r, &group, &band)?;
    let (iface, _) = wires(c, r)?;
    let all = r.channels().map_err(|e| fail(e, RADIO))?;
    let other = all.values().flatten().find(|f| !own.contains(f)).copied().unwrap_or(5955);
    let mut wrong = vec![];
    let s = request(c, SCAN, &attr(A_FREQS, &other.to_le_bytes()))?;
    if s != -i64::from(libc::EINVAL) {
        wrong.push(format!("a scan of {other} MHz, outside wifi:{band}, should be refused (-22); status {s}"));
        if s == 0 {
            let _ = guest(c, "wait", json!({"op": SCAN_DONE, "ms": 12_000}));
        }
    }
    // a network and an access point that aren't there: refused before the radio is asked
    let mut b = random::<6>();
    b[0] = b[0] & 0xfc | 2;
    let ap = [attr(A_SSID, hex(&random::<8>()).as_bytes()), attr(A_BSSID, &b)].concat();
    for (what, a) in [("on that channel", [ap.clone(), attr(A_FREQ, &other.to_le_bytes())].concat()), ("on an unknown channel", ap)] {
        let s = request(c, CONNECT, &a)?;
        if s != -i64::from(libc::EINVAL) {
            wrong.push(format!("joining an access point {what}, which wasn't heard in wifi:{band}, should be refused (-22); status {s}"));
        }
    }
    let host = r.own_mac();
    if let Ok(m) = <[u8; 6]>::try_from(unhex(&host.replace(':', ""))) {
        let s = request(c, SET_MAC, &attr(A_MAC, &m))?;
        // its own or a random one: the phone may have either
        if s != -i64::from(libc::EADDRINUSE) && s != -i64::from(libc::EINVAL) {
            wrong.push(format!("the phone's own MAC address should be refused; status {s}"));
        }
    }
    let s = request(c, SET_MAC, &attr(A_MAC, &[0x00, 0x16, 0x3e, 1, 2, 3]))?;
    if s != -i64::from(libc::EINVAL) {
        wrong.push(format!("a manufacturer's MAC address should be refused (-22); status {s}"));
    }
    let s = request(c, 200, &[])?;
    if s != -i64::from(libc::EOPNOTSUPP) {
        wrong.push(format!("an unknown request should be refused (-95); status {s}"));
    }
    let mut m = random::<6>();
    m[0] = m[0] & 0xfc | 2;
    let mac = m.map(|b| format!("{b:02x}")).join(":");
    let s = request(c, SET_MAC, &attr(A_MAC, &m))?;
    let is = r.mac(&iface);
    if s != 0 || is != mac {
        wrong.push(format!("the guest's random MAC {mac} should be on {iface}: status {s}, it has {is}"));
    }
    if !wrong.is_empty() {
        return Err(fail(wrong.join("; "), "wifi.rs scan_channels, choose, may_have, handle"));
    }
    Ok(format!("{other} MHz (scan and join), a manufacturer's and the phone's MAC and an unknown request refused; the guest's random MAC is on {iface}"))
}

fn join(c: &mut dyn Ctx) -> Outcome {
    if published(c).is_empty() {
        return Outcome::NotHere { why: "no handle wifi:* is published (mship-wifi-bridge)".into() };
    }
    Outcome::Manual { todo: "Give a VM with its own Wi-Fi settings (PixelOS) a Wi-Fi band, join your network there and open a web page (the phone's own Wi-Fi is off meanwhile and returns a minute after).".into() }
}

fn release(c: &mut dyn Ctx, r: &mut dyn Radio) -> Step<String> {
    let (group, band) = first(c);
    lend(c, r, &group, &band)?;
    let (iface, tap) = wires(c, r)?;
    let w = r.wiring(&tap, &iface);
    if !w.joined() {
        return Err(fail(format!("while lent, {tap} and {iface} should be joined: {w:?}"), "wifi.rs attach"));
    }
    let scanning = request(c, SCAN, &[])? == 0;
    c.detach(&group).map_err(|e| fail(format!("taking {group} back: {e}"), BRIDGE))?;
    let m = wait(c, DETACHED, 5000, "the band is gone (DETACHED)")?;
    if number(&m["found"], A_DETACH_REASON) != Some(1) {
        return Err(fail(format!("DETACHED should give the reason 1 (user): {}", m["found"]), BRIDGE));
    }
    if scanning && !m["others"].as_array().is_some_and(|o| o.iter().any(|x| x["op"] == SCAN_DONE)) {
        return Err(fail("a scan was running at the release; the guest wasn't told that it ended", "wifi.rs detach"));
    }
    let w = r.wiring(&tap, &iface);
    if !w.apart() {
        return Err(fail(format!("after the release {tap} and {iface} should be down and apart: {w:?}"), "wifi.rs detach"));
    }
    let s = request(c, SCAN, &[])?;
    if s != -i64::from(libc::ENETDOWN) {
        return Err(fail(format!("a scan without a band should fail with -100; status {s}"), "wifi.rs need_band"));
    }
    // and again, on the same connection, as for a VM that keeps running
    attach(c, &group, BRIDGE)?;
    wait(c, ATTACHED, 10_000, "the band is attached again (ATTACHED)")?;
    let w = r.wiring(&tap, &iface);
    if !w.joined() {
        return Err(fail(format!("lent again, {tap} and {iface} should be joined: {w:?}"), "wifi.rs attach"));
    }
    Ok(format!("the running scan ended, the guest was told (reason user), {tap} and {iface} down and apart, requests fail with -100; lent again: joined again"))
}

fn killed(c: &mut dyn Ctx, r: &mut dyn Radio) -> Step<String> {
    let (group, band) = first(c);
    lend(c, r, &group, &band)?;
    let (iface, tap) = wires(c, r)?;
    c.kill_vm().map_err(|e| fail(format!("killing the VM: {e}"), "the harness"))?;
    let mut w = Wiring::default();
    let ok = until(Duration::from_secs(10), || {
        w = r.wiring(&tap, &iface);
        w.apart()
    });
    let _ = c.start_vm();
    if !ok {
        return Err(fail(format!("10 s after the VM was killed, {iface} is still up or wired: {w:?}"), "wifi.rs session (the stream's end), mothershipd's release on a VM's end"));
    }
    Ok(format!("{iface} is down, nothing is redirected"))
}

#[cfg(test)]
mod tests;
