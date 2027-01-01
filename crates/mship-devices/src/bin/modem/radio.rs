//! The modem slot's AT dialect: Cuttlefish's modem simulator's, the one the stock Cuttlefish RIL speaks
//! (device/google/cuttlefish/host/commands/modem_simulator). The VM sees a modem that behaves exactly like the
//! simulator, with the phone's real network behind it:
//!
//! - **answered here** from the modem's state (QMI): signal (`+CSQ`, the simulator's 22 values incl. LTE and NR),
//!   technology (`+CTEC`), registration (`+CREG` / `+CGREG` / `+CEREG`), operator (`+COPS?`), ICCID (`+CICCID`),
//!   IMEI (`+CGSN`), the packet-data commands (contexts are the host's: each is a QMI session routed to the VM's
//!   data NIC), SMS delivery (`+CNMI` / `+CNMA`: incoming SMS come over QMI WMS);
//! - **unsolicited** results from the modem's indications: registration, technology, signal, physical channels
//!   (`%CGFPCCFG`: an NR secondary next to LTE is 5G NSA), incoming SMS (`+CMT`), call events (`RING`);
//! - **everything else is standard 27.007** (SIM access, PIN, calls, DTMF, USSD, supplementary services, SMS send,
//!   network selection) and goes to the modem's AT port as is; its unsolicited results that are ours to give are
//!   dropped there (`modem_line`), its answers get the simulator's form (`wire`).
//!
//! A VM that doesn't hold the handle talks to an **empty slot**: a modem without a SIM card and without service
//! (`empty_slot`), so its radio stack settles instead of retrying.

use std::collections::{BTreeMap, BTreeSet};

use crate::nas::{Net, Rat, Reg};

/// The simulator's "not available" (INT_MAX).
const NA: i64 = 0x7fff_ffff;
/// `AT+CTEC=?`: GSM, WCDMA, LTE, NR (technology indices)
const TECHS: &str = "+CTEC: 0,1,5,6";
/// preferred technologies (`+CTEC` mask, one byte per priority level): GSM | WCDMA | LTE | NR
const DEFAULT_PREFERRED: u32 = 0x63;

/// A context the VM defined (`AT+CGDCONT=`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Context {
    pub pdp: String,
    pub apn: String,
}

/// An active context's session, as the VM sees it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Active {
    /// "a.b.c.d/len"
    pub address: String,
    pub gateway: String,
    pub dns: Vec<String>,
}

/// The modem's identity.
#[derive(Clone, Debug, Default)]
pub struct Ids {
    pub iccid: Option<String>,
    pub imei: Option<String>,
}

/// What a command takes.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// answered here: the response lines, final result included
    Reply(Vec<String>),
    /// to the modem's AT port, as is
    Modem(Vec<u8>),
    /// start data on these contexts (answer: OK / ERROR)
    Activate(Vec<u8>),
    /// Android 17: `AT+CGCONTRDP` starts the context (answer: Radio::details, or an error)
    Details(u8),
    /// end the VM's data on these contexts (none: all); answer OK
    Deactivate(Vec<u8>),
    /// the incoming SMS delivered last: received (true) or refused; answer OK
    SmsAck(bool),
    /// preferred technologies, as a QMI NAS mode preference (answer: `+CTEC: DONE` / ERROR)
    Mode(u16),
}

fn ok(lines: impl IntoIterator<Item = String>) -> Route {
    Route::Reply(lines.into_iter().chain(["OK".to_string()]).collect())
}

fn ints(s: &str) -> Vec<i64> {
    s.split(',').map(|x| x.trim().trim_matches('"').parse().unwrap_or(-1)).collect()
}

/// What the VM was last told, to report changes only.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Told {
    cs: (Reg, u32, u32, Option<Rat>, Option<String>),
    ps: (Reg, u32, u32, Option<Rat>),
    rat: Option<Rat>,
    csq: String,
    channels: Vec<String>,
}

pub struct Radio {
    /// unsolicited registration modes (`AT+CREG=<n>` ...): 0 off, 1 status, 2 status and cell
    creg: u8,
    cgreg: u8,
    cereg: u8,
    preferred: u32,
    pub contexts: BTreeMap<u8, Context>,
    /// the context defined last (`ATD*99***1#` dials it, as the simulator's RIL expects)
    defined: Option<u8>,
    told: Option<Told>,
    /// The guest is Android 17's radio HAL (goldfish), not the older reference RIL: it alone sends `AT+CEREG=`. It differs in
    /// what the simulator and the RIL read differently: `+CTEC`'s technology is a bit (LTE 32), not an index (5); it never
    /// asks for the registration, only listens; `AT+CGDCONT` and `AT+CGCONTRDP` alone start a data call.
    hal: bool,
    /// tell it everything again, changed or not
    retell: bool,
    /// it has just connected (see RESTARTED)
    connected: bool,
    /// the cell broadcasts it chose (`AT+CSCB=`)
    broadcasts: Option<String>,
    /// contexts it defined anew for another APN: it ended the call there without a word
    redefined: BTreeSet<u8>,
}

impl Default for Radio {
    fn default() -> Self {
        Self { creg: 0, cgreg: 0, cereg: 0, preferred: DEFAULT_PREFERRED, contexts: BTreeMap::new(), defined: None, told: None, hal: false, retell: false, connected: false, broadcasts: None, redefined: BTreeSet::new() }
    }
}

impl Radio {
    /// One command unit from the VM (a command line, or an SMS PDU after `+CMGS=`).
    pub fn command(&mut self, unit: &[u8], net: &Net, ids: &Ids, active: &BTreeMap<u8, Active>) -> Route {
        if unit.last().is_some_and(|c| *c == 0x1a || *c == 0x1b) {
            return Route::Modem(unit.to_vec()); // an SMS PDU
        }
        let raw = String::from_utf8_lossy(unit).trim().to_string();
        let t = raw.to_ascii_uppercase();
        let Some(cmd) = t.strip_prefix("AT") else { return Route::Modem(unit.to_vec()) };
        match cmd {
            "+CSQ" => return ok([csq(net)]),
            "+CTEC?" => return ok([format!("+CTEC: {},{:x}", self.tech(net.rat).unwrap_or(self.lte()), self.preferred)]),
            "+CTEC=?" => return ok([TECHS.to_string()]),
            "+CREG?" => return ok([format!("+CREG: {},{}", self.creg, reg_body(self.creg, net.cs, net, net.rat))]),
            // the simulator details the data registration by the voice registration's mode (its RIL reads the
            // data technology from there)
            "+CGREG?" => return ok([format!("+CGREG: {},{}", self.cgreg, reg_body(self.creg, net.ps, net, net.rat))]),
            "+CEREG?" => return ok([format!("+CEREG: {},{}", self.cereg, reg_body(self.creg, net.ps, net, net.rat))]),
            "+COPS?" => return ok([cops(net, 2).unwrap_or_else(|| NO_OPERATOR.into())]),
            OPERATOR => {
                return match (0..3).map(|f| cops(net, f)).collect::<Option<Vec<_>>>() {
                    Some(l) => ok(l),
                    None => Route::Reply(vec![NO_SERVICE.into()]),
                };
            }
            "+CGSN=2" => return ok([ids.imei.clone().unwrap_or_else(|| NO_IMEI.into())]),
            "+CICCID" => {
                return match &ids.iccid {
                    Some(i) => ok([i.clone()]),
                    None => Route::Reply(vec!["+CME ERROR: 10".into()]), // SIM not inserted
                };
            }
            "+CGSN" => {
                if let Some(i) = &ids.imei {
                    return ok([i.clone()]);
                }
            }
            // contexts 1 to the highest defined, each with its state: the simulator's RIL indexes its data call list
            // by cid - 1 and sizes it by these lines (the simulator lists every context ever defined)
            "+CGACT?" => {
                let top = self.contexts.keys().chain(active.keys()).max().copied().unwrap_or(0);
                return ok((1..=top).map(|c| format!("+CGACT: {c},{}", active.contains_key(&c) as u8)));
            }
            "+CGDCONT?" => {
                return ok(self.contexts.iter().map(|(c, x)| {
                    let addr = active.get(c).map(|a| a.address.as_str()).unwrap_or("");
                    format!("+CGDCONT: {c},\"{}\",\"{}\",\"{addr}\",0,0", x.pdp, x.apn)
                }));
            }
            "+CGQREQ=1" | "+CGQMIN=1" | "+CGEREP=1,0" => return ok([]),
            // the setup of goldfish's radio HAL (Cuttlefish's from Android 17), acknowledged as the simulator does
            // ("default supported"): presentation settings, and the character set of its strings; the modem keeps
            // its own (HEX would change how its answers read)
            // and the notifications it switches on, SMS in PDU mode (the modem's default; it refuses +CCWA=1 and +CMGF=0
            // while it searches, and one refusal ends the HAL's setup)
            "+CMOD=0" | "+CMUT=0" | "+CSSN=0,1" | "+COLP=0" | "+CSCS=\"HEX\"" | "+CCWA=1" | "+CUSD=1" | "+CMGF=0" => return ok([]),
            _ => {}
        }
        if let Some(l) = simulated(cmd) {
            return ok([l.to_string()]);
        }
        // radio off: only the radio (4), never minimum functionality (0), which also powers the SIM down; this
        // firmware's SIM init does not survive that (the card is gone until the modem restarts). Android's RIL
        // starts with AT+CFUN=0.
        if cmd == "+CFUN=1" {
            self.retell = self.hal; // it took itself for not registered when it switched the radio off
        }
        if cmd == "+CFUN=0" {
            return Route::Modem(b"AT+CFUN=4\r".to_vec());
        }
        if let Some(n) = cmd.strip_prefix("+CREG=") {
            // the RIL's screen state: 1 while the screen is off, 2 when it is on again. On again: the current signal
            // and channels are reported anew (Android waits for them; nothing was reported while off)
            let n = n.trim().parse().unwrap_or(0);
            if n >= 2
                && self.creg < 2
                && let Some(t) = self.told.as_mut()
            {
                t.csq.clear();
                t.channels.clear();
            }
            self.creg = n;
            return ok([]);
        }
        if let Some(n) = cmd.strip_prefix("+CGREG=") {
            self.cgreg = n.trim().parse().unwrap_or(0);
            return ok([]);
        }
        if let Some(n) = cmd.strip_prefix("+CEREG=") {
            self.cereg = n.trim().parse().unwrap_or(0);
            (self.hal, self.retell, self.connected) = (true, true, true);
            return ok([]);
        }
        if let Some(rest) = cmd.strip_prefix("+CTEC=") {
            // current,preferred (hex mask): the preference is the modem's mode preference
            let pref = rest.split(',').nth(1).and_then(|p| u32::from_str_radix(p.trim().trim_matches('"'), 16).ok());
            return match pref {
                Some(p) if p != 0 => {
                    self.preferred = p;
                    Route::Mode(mode_preference(p))
                }
                _ => Route::Reply(vec!["ERROR".into()]),
            };
        }
        if let Some(rest) = raw.get(3..).filter(|_| cmd.starts_with("+CGDCONT=")).and_then(|r| r.strip_prefix("CGDCONT=")) {
            // cid,"type","apn",...: the APN keeps its case
            let f: Vec<&str> = rest.split(',').map(|x| x.trim().trim_matches('"')).collect();
            return match f.first().and_then(|c| c.parse::<u8>().ok()) {
                Some(cid) if cid > 0 => {
                    let ctx = Context { pdp: f.get(1).unwrap_or(&"IP").to_string(), apn: f.get(2).unwrap_or(&"").to_string() };
                    let apn = ctx.apn.clone();
                    if self.contexts.insert(cid, ctx).is_some_and(|old| !old.apn.eq_ignore_ascii_case(&apn)) && self.hal {
                        self.redefined.insert(cid);
                    }
                    self.defined = Some(cid);
                    ok([])
                }
                _ => Route::Reply(vec!["ERROR".into()]),
            };
        }
        if let Some(rest) = cmd.strip_prefix("D*99") {
            // ATD*99***<cid>#: the simulator's RIL dials 1 for whichever context it just defined
            let dialed = rest.trim_end_matches('#').rsplit('*').next().and_then(|c| c.parse().ok());
            return Route::Activate(vec![self.defined.or(dialed).unwrap_or(1)]);
        }
        if let Some(rest) = cmd.strip_prefix("+CGACT=") {
            let mut v = ints(rest);
            let state = if v.is_empty() { 0 } else { v.remove(0) };
            let cids: Vec<u8> = v.into_iter().filter(|c| *c > 0 && *c < 256).map(|c| c as u8).collect();
            return match (state, cids.is_empty()) {
                (1, true) => ok([]), // "AT+CGACT=1,0": the simulator's RIL resetting, nothing to do
                (1, false) => Route::Activate(cids),
                _ => Route::Deactivate(cids),
            };
        }
        if cmd.starts_with("+CGDATA") {
            return Route::Reply(vec!["ERROR".into()]);
        }
        if let Some(rest) = cmd.strip_prefix("+CGCONTRDP=") {
            let cid: u8 = rest.trim().parse().unwrap_or(0);
            if self.hal && self.contexts.contains_key(&cid) {
                return Route::Details(cid);
            }
            return match (active.get(&cid), self.contexts.get(&cid)) {
                (Some(a), Some(c)) => ok([format!("+CGCONTRDP: {cid},5,{},{},{},{}", c.apn, a.address, a.gateway, a.dns.join(" "))]),
                _ => Route::Reply(vec!["+CME ERROR: 21".into()]), // invalid index
            };
        }
        if let Some(rest) = cmd.strip_prefix("+CNMA") {
            // AT+CNMA / AT+CNMA=1: received; AT+CNMA=2[,...]: refused
            return Route::SmsAck(!rest.trim_start_matches('=').starts_with('2'));
        }
        if cmd.starts_with("+CNMI=") {
            return ok([]); // incoming SMS always reach the VM (over WMS); the modem's routes stay ours
        }
        if cmd.starts_with("+REMOTE") {
            return ok([]); // the simulator's host-side controls
        }
        // cell broadcasts: kept here, as the simulator does. None reach a guest: the modem's SMS routes are ours, and they have
        // none for them. Android 17's radio HAL takes nothing but OK for the setting, and polaris' modem gives none within its 3 s.
        if cmd == "+CSCB?" {
            return ok([format!("+CSCB: {}", self.broadcasts.as_deref().unwrap_or("0,\"\",\"\""))]);
        }
        if let Some(v) = cmd.strip_prefix("+CSCB=") {
            self.broadcasts = Some(v.to_string());
            return ok([]);
        }
        // a SIM file's description: Android 17's radio HAL asks for the 15 bytes of a GSM card's, but reads a USIM's, which is
        // longer (cut at 15, the file's size is missing and the HAL fails the request)
        if let Some(file) = cmd.strip_prefix("+CRSM=192,").and_then(|r| r.strip_suffix(",0,0,15")).filter(|_| self.hal) {
            return Route::Modem(format!("AT+CRSM=192,{file},0,0,255\r").into_bytes());
        }
        Route::Modem(unit.to_vec())
    }

    /// The answer to Android 17's `AT+CGCONTRDP=<cid>` once the context is active: the APN in quotes, one DNS server (it takes
    /// the rest of the line for one address).
    pub fn details(&self, cid: u8, a: &Active) -> Vec<String> {
        let apn = self.contexts.get(&cid).map_or("", |c| c.apn.as_str());
        vec![format!("+CGCONTRDP: {cid},5,\"{apn}\",{},{},{}", a.address, a.gateway, a.dns.first().map_or("", String::as_str)), "OK".into()]
    }

    /// Did the guest define this context anew, so that a call on it is over? Asked once.
    pub fn redefined(&mut self, cid: u8) -> bool {
        self.redefined.remove(&cid)
    }

    /// Why Android 17 doesn't get a call on this context. It has one network card for all of them: a second call would take the
    /// first one's address away. The phone's modem has no IMS.
    pub fn refused(&self, cid: u8, active: &BTreeMap<u8, Active>) -> Option<&'static str> {
        let apn = |c: &u8| self.contexts.get(c).map_or("", |x| x.apn.as_str());
        if apn(&cid).eq_ignore_ascii_case("ims") {
            return Some("no IMS");
        }
        active.keys().any(|c| *c != cid && !apn(c).eq_ignore_ascii_case(apn(&cid))).then_some("another call is up")
    }

    fn tech(&self, rat: Option<Rat>) -> Option<u8> {
        tech(rat).map(|t| if self.hal { 1 << t } else { t })
    }

    fn lte(&self) -> u8 {
        if self.hal { 32 } else { 5 }
    }

    /// The unsolicited results for what changed since the VM was last told. The first time only the signal and the
    /// physical channels: the RIL queries registration itself, but Android waits for signal reports. While the
    /// guest's screen is off (`AT+CREG=1`) signal and channels are not reported: they would only wake it.
    pub fn changes(&mut self, net: &Net, active: &BTreeMap<u8, Active>) -> Vec<String> {
        let awake = self.creg >= 2 || self.told.is_none();
        let mut now = Told {
            cs: (net.cs, net.area, net.cell, net.rat, net.plmn.as_ref().map(|p| p.numeric())),
            ps: (net.ps, net.area, net.cell, net.rat),
            rat: net.rat,
            csq: csq(net),
            channels: channels(net, active, self.hal),
        };
        if !awake && let Some(old) = &self.told {
            now.csq = old.csq.clone();
            now.channels = old.channels.clone();
        }
        if std::mem::take(&mut self.retell) {
            let mut out: Vec<String> = if std::mem::take(&mut self.connected) { RESTARTED.map(Into::into).to_vec() } else { vec![] };
            out.extend([format!("+CREG: {}", reg_body(2, net.cs, net, net.rat)), format!("+CGREG: {}", reg_body(2, net.ps, net, net.rat)),
                        format!("+CEREG: {}", reg_body(2, net.ps, net, net.rat))]);
            out.extend(self.tech(net.rat).map(|t| format!("+CTEC: {t}")));
            out.push(now.csq.clone());
            out.extend(now.channels.clone());
            self.told = Some(now);
            return out;
        }
        let Some(old) = self.told.replace(now.clone()) else { return [vec![now.csq], now.channels].concat() };
        let mut out = vec![];
        if old.cs != now.cs && self.creg > 0 {
            out.push(format!("+CREG: {}", reg_body(self.creg, net.cs, net, net.rat)));
        }
        if old.ps != now.ps {
            if self.cgreg > 0 {
                out.push(format!("+CGREG: {}", reg_body(self.cgreg, net.ps, net, net.rat)));
            }
            if self.cereg > 0 {
                out.push(format!("+CEREG: {}", reg_body(self.cereg, net.ps, net, net.rat)));
            }
        }
        if old.rat != now.rat
            && let Some(t) = self.tech(net.rat)
        {
            out.push(format!("+CTEC: {t}"));
        }
        if old.csq != now.csq {
            out.push(now.csq.clone());
        }
        if old.channels != now.channels {
            out.extend(now.channels);
        }
        out
    }

    /// The state after Android 17's radio HAL has set up its connection (it did so while the slot was empty).
    pub fn connected() -> Self {
        Self { creg: 2, cgreg: 2, cereg: 2, hal: true, retell: true, connected: true, ..Self::default() }
    }

    /// Is the guest Android 17's radio HAL?
    pub fn hal(&self) -> bool {
        self.hal
    }

    /// Forget what the VM was told (it reconnected: its RIL starts over).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// the operator in all three formats, as both of Android's radio stacks ask for it
const OPERATOR: &str = "+COPS=3,0;+COPS?;+COPS=3,1;+COPS?;+COPS=3,2;+COPS?";
/// To Android 17's HAL when it connects, as if the modem had restarted: it looks at the SIM again only when the radio's state
/// changes, and connects anew when the modem was lent to its VM or taken away. Its setup ends with `AT+CFUN?`, so it learns the
/// real state after this.
const RESTARTED: [&str; 2] = ["+CFUN: 0", "+CFUN: 1"];
const NO_OPERATOR: &str = "+COPS: 0,0,0";
const NO_SERVICE: &str = "+CME ERROR: 30";
/// Android 17's radio HAL takes no error for the IMEI
const NO_IMEI: &str = "000000000000000";

/// What the simulator answers and a real modem may refuse. Android 17's radio HAL takes only the value for these.
fn simulated(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "+CCSS?" => "+CCSS: 0",
        "+WRMP?" => "+WRMP: 0",
        "+CUSATD?" => "+CUSATD: 0,1",
        _ if cmd.starts_with("+CUSATE=") => "+CUSATE: 0",
        _ if cmd.starts_with("+CUSATT=") => "+CUSATT: 0",
        _ => return None,
    })
}

/// Answers and unsolicited lines as they go to a guest: every line ends with one CR, nothing in front, no empty lines. The
/// simulator writes them so. Android 17's radio HAL (goldfish) looks for "\rOK\r": with a modem's CR LF it takes no value
/// that comes before an OK, and hangs. Android 16's RIL takes either. In the same way it knows no final result but OK and
/// the simulator's `+CME ERROR`s, and values without quotes.
pub fn wire(text: &str) -> Vec<u8> {
    let mut out = String::new();
    for l in text.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()) {
        out += &line(l);
        out.push('\r');
    }
    out.into_bytes()
}

fn line(l: &str) -> String {
    // the CME errors the HAL knows
    const CME: &[&str] = &["3", "4", "10", "11", "12", "14", "16", "20", "21", "22", "27", "30", "32", "50", "53", "56"];
    let (name, value) = l.split_once(':').map_or((l, ""), |(n, v)| (n, v.trim()));
    match name {
        ">" => "> ".into(), // the prompt for an SMS PDU
        "ERROR" => "+CME ERROR: 4".into(),
        "NO CARRIER" | "BUSY" | "NO ANSWER" | "NO DIALTONE" => NO_SERVICE.into(),
        "+CME ERROR" if !CME.contains(&value) => "+CME ERROR: 4".into(),
        "+CFUN" if value.starts_with('4') => "+CFUN: 0".into(), // the radio off (see Radio::command)
        "+CCHO" => value.into(),
        "+CPINR" | "+CSCB" => format!("{name}: {}", value.replace(", ", ",")),
        "+CLCC" => format!("{name}: {}", value.replace('"', "").split(',').take(7).collect::<Vec<_>>().join(",")),
        "+CRSM" | "+CSIM" | "+CGLA" | "+CSCA" => format!("{name}: {}", value.replace('"', "")),
        _ => l.into(),
    }
}

/// A step of the setup that only Android 17's radio HAL has.
pub fn hal_setup(unit: &[u8]) -> bool {
    String::from_utf8_lossy(unit).trim().to_ascii_uppercase().starts_with("AT+CEREG=")
}

/// To Android 17's radio HAL when its slot is empty: look at the SIM again (there is none), no registration.
pub fn gone() -> Vec<String> {
    RESTARTED.into_iter().chain(["+CREG: 0", "+CGREG: 0", "+CEREG: 0"]).map(Into::into).collect()
}

/// The answer of an empty slot (a modem with no SIM card, no service, no calls) to one command unit.
pub fn empty_slot(unit: &[u8]) -> Vec<String> {
    const NO_SIM: &[&str] = &["+CPIN", "+CRSM", "+CSIM", "+CLCK", "+CIMI", "+CICCID", "+CCHO", "+CCHC", "+CGLA", "+CPWD",
                              "+CPINR", "+CNUM", "+CMGS", "+CMGW", "+CUSD=", "+CCFC", "+CCWA=", "+CLIR", "+CLIP", "+CGCONTRDP", "^MBAU"];
    let t = String::from_utf8_lossy(unit).trim().to_ascii_uppercase();
    if unit.last().is_some_and(|c| *c == 0x1a || *c == 0x1b) {
        return vec!["+CME ERROR: 10".into()];
    }
    let Some(cmd) = t.strip_prefix("AT") else { return vec!["ERROR".into()] };
    let line = match cmd {
        "+CSQ" => Some(csq(&Net::default())),
        "+CFUN?" => Some("+CFUN: 1".into()),
        "+CTEC?" => Some(format!("+CTEC: 5,{DEFAULT_PREFERRED:x}")),
        "+CTEC=?" => Some(TECHS.into()),
        "+CREG?" => Some("+CREG: 0,0".into()),
        "+CGREG?" => Some("+CGREG: 0,0".into()),
        "+CEREG?" => Some("+CEREG: 0,0".into()),
        "+COPS?" => Some(NO_OPERATOR.into()),
        OPERATOR => return vec![NO_SERVICE.into()],
        "+CGSN=2" => Some(NO_IMEI.into()),
        "+CSCA?" => Some("+CSCA: ,129".into()),
        _ if cmd.starts_with("+CTEC=") => Some("+CTEC: DONE".into()),
        _ => simulated(cmd).map(Into::into),
    };
    if let Some(l) = line {
        return vec![l, "OK".into()];
    }
    if hal_setup(unit) {
        return [gone(), vec!["OK".into()]].concat();
    }
    // the notifications goldfish's radio HAL switches on at setup (it gives up on anything but OK): no SIM needed
    if cmd == "+CUSD=1" || cmd == "+CCWA=1" {
        return vec!["OK".into()];
    }
    if NO_SIM.iter().any(|p| cmd.starts_with(p)) {
        return vec!["+CME ERROR: 10".into()]; // SIM not inserted
    }
    if cmd.starts_with('D') || cmd == "A" || cmd.starts_with("+CGACT=1") || cmd.starts_with("+CGDATA") {
        return vec![NO_SERVICE.into()];
    }
    vec!["OK".into()] // settings, queries with nothing to list (calls, contexts)
}

/// Who answers a standard command (`Route::Modem`) of a modem without an AT port, over QMI.
#[derive(Debug, PartialEq, Eq)]
pub enum Standard {
    /// call control (QMI VOICE)
    Voice,
    /// anything else
    Other,
}

pub fn standard(unit: &[u8]) -> Standard {
    let t = String::from_utf8_lossy(unit).trim().to_ascii_uppercase();
    let Some(cmd) = t.strip_prefix("AT") else { return Standard::Other };
    const VOICE: &[&str] = &["+CHUP", "+CHLD", "+CLCC", "+VTS", "+CMUT"];
    if cmd == "A" || cmd == "H" || cmd.starts_with('D') || VOICE.iter().any(|p| cmd.starts_with(p)) {
        return Standard::Voice;
    }
    Standard::Other
}

/// A line from the modem's AT port: passed to the VM, or dropped because the result is ours to give.
pub fn modem_line(line: &str) -> bool {
    let l = line.trim_start();
    const OURS: &[&str] = &["+CREG:", "+CGREG:", "+CEREG:", "+CSQ:", "+CTEC:", "+CMT:", "+CMTI:", "+CDS:", "+CDSI:", "RING", "+CRING:"];
    if OURS.iter().any(|p| l.starts_with(p)) {
        return false;
    }
    // +CLCC: <id>,<dir>,<stat>,<mode>,...: only voice calls (mode 0); the modem also lists its data bearer
    if let Some(r) = l.strip_prefix("+CLCC:") {
        return r.split(',').nth(3).is_none_or(|m| m.trim() == "0");
    }
    true
}

/// +CTEC technology index.
fn tech(rat: Option<Rat>) -> Option<u8> {
    rat.map(|r| match r {
        Rat::Gsm => 0,
        Rat::Umts => 1,
        Rat::Lte => 5,
        Rat::Nr => 6,
    })
}

/// 27.007 <AcT> as the simulator reports it.
fn act(rat: Option<Rat>) -> u8 {
    match rat {
        Some(Rat::Gsm) | None => 3, // EGPRS
        Some(Rat::Umts) => 6,       // HSPA
        Some(Rat::Lte) => 7,        // E-UTRAN
        Some(Rat::Nr) => 11,        // NR (5GCN)
    }
}

/// The body of a registration result (after "+CREG: " and, for the query, "<n>,"): `<stat>[,"<lac>","<ci>",<AcT>]`.
fn reg_body(n: u8, stat: Reg, net: &Net, rat: Option<Rat>) -> String {
    if n >= 2 && stat.registered() {
        format!("{},\"{:x}\",\"{:x}\",{}", stat as u8, net.area, net.cell, act(rat))
    } else {
        format!("{}", stat as u8)
    }
}

/// `+COPS:` in format 0 (long name), 1 (short name), 2 (numeric), without quotes, as the simulator says it. None: no service.
fn cops(net: &Net, format: u8) -> Option<String> {
    let p = net.plmn.as_ref().filter(|_| net.cs.registered() || net.ps.registered())?;
    let name = match format {
        0 if !p.long.is_empty() => p.long.clone(),
        1 if !p.short.is_empty() => p.short.clone(),
        0 | 1 if !p.short.is_empty() || !p.long.is_empty() => if p.long.is_empty() { p.short.clone() } else { p.long.clone() },
        _ => p.numeric(),
    };
    Some(format!("+COPS: 0,{format},{name}"))
}

/// The simulator's `+CSQ`: gsm_rssi, gsm_ber, cdma_dbm, cdma_ecio, evdo_dbm, evdo_ecio, evdo_snr, lte_rssi,
/// lte_rsrp, lte_rsrq, lte_rssnr, lte_cqi, lte_ta, tdscdma_rscp, wcdma_rssi, wcdma_ber, nr_ss_rsrp, nr_ss_rsrq,
/// nr_ss_sinr, nr_csi_rsrp, nr_csi_rsrq, nr_csi_sinr (RSRP / RSRQ as positive numbers, INT_MAX = not available).
pub fn csq(net: &Net) -> String {
    let s = &net.signal;
    let asu = |dbm: Option<i32>| dbm.map(|d| ((d as i64 + 113) / 2).clamp(0, 31)).unwrap_or(NA);
    let neg = |v: Option<i32>, lo: i64, hi: i64| v.map(|v| -(v as i64)).filter(|v| (lo..=hi).contains(v)).unwrap_or(NA);
    let lte = net.rat == Some(Rat::Lte);
    let lte_or = |v: i64| if lte { v } else { NA };
    let v = [
        if net.rat == Some(Rat::Gsm) { asu(s.gsm_rssi) } else { NA },
        NA,
        NA,
        NA,
        NA,
        NA,
        NA,
        lte_or(asu(s.lte_rssi)),
        lte_or(neg(s.lte_rsrp, 44, 140)),
        lte_or(neg(s.lte_rsrq, 3, 20)),
        lte_or(s.lte_snr.map(|v| v as i64).filter(|v| (-200..=300).contains(v)).unwrap_or(NA)),
        NA,
        NA,
        NA,
        if net.rat == Some(Rat::Umts) { asu(s.umts_rssi) } else { NA },
        NA,
        neg(s.nr_rsrp, 44, 140),
        neg(s.nr_rsrq, 3, 20),
        s.nr_snr.map(|v| v as i64 / 10).filter(|v| (-23..=40).contains(v)).unwrap_or(NA),
        NA,
        NA,
        NA,
    ];
    format!("+CSQ: {}", v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(","))
}

/// Physical channel configurations (`%CGFPCCFG: <status>,<bandwidth>,<technology>,<frequency range>,<cid>`) per
/// active context: the serving cell (1 = primary), and with EN-DC the NR cell (2 = secondary). Bandwidth and
/// frequency range are not known here (0). The technology is a bit (LTE 32), for Android 17's HAL (`hal`) an index (5).
fn channels(net: &Net, active: &BTreeMap<u8, Active>, hal: bool) -> Vec<String> {
    let Some(rat) = net.rat.filter(|_| net.ps.registered()) else { return vec![] };
    let form = |r| tech(Some(r)).map_or(0, |t| if hal { t } else { 1 << t });
    let (primary, nr) = (form(rat), form(Rat::Nr));
    let mut out = vec![];
    for cid in active.keys() {
        out.push(format!("%CGFPCCFG: 1,0,{primary},0,{cid}"));
        if net.endc() {
            out.push(format!("%CGFPCCFG: 2,0,{nr},0,{cid}"));
        }
    }
    out
}

/// A `+CTEC` preferred mask (bits: 0 GSM, 1 WCDMA, 2 CDMA, 3 EvDo, 4 TD-SCDMA, 5 LTE, 6 NR, in any priority byte)
/// as a QMI NAS mode preference (bits: 0 1x, 1 EvDo, 2 GSM, 3 UMTS, 4 LTE, 5 TD-SCDMA, 6 NR5G).
fn mode_preference(mask: u32) -> u16 {
    let m = (0..4).fold(0u32, |a, i| a | (mask >> (8 * i)) & 0xff);
    [(0, 2), (1, 3), (2, 0), (3, 1), (4, 5), (5, 4), (6, 6)].iter().filter(|(b, _)| m & (1 << b) != 0).fold(0, |a, (_, q)| a | 1 << q)
}

/// The +CMT unsolicited result (PDU mode) for a 3GPP TPDU as WMS gives it (no SMSC address): the PDU gets an empty
/// SMSC address ("00"). `0` as the simulator says it, not 27.005's `,<length>`: Android 17's HAL wants one number there and
/// drops the message otherwise.
pub fn cmt(tpdu: &[u8]) -> Option<String> {
    if tpdu.is_empty() {
        return None;
    }
    let hex: String = tpdu.iter().map(|b| format!("{b:02X}")).collect();
    Some(format!("+CMT: 0\r\n00{hex}"))
}

/// The result for a QMI VOICE All Call Status "Call Information" (count, then per call: id, state, type, direction,
/// mode, multipart, ALS): RING at every change of a call. For both of Android's radio stacks it means "look at the calls again"
/// (`NO CARRIER` is no word of the simulator's; Android 17's HAL chokes on it), and neither looks by itself: without it a
/// call of the VM's own never rings at the other end or is answered there. No Android rings because of it: what it finds in
/// the list does that.
pub fn call_event(info: &[u8]) -> Option<&'static str> {
    let n = *info.first()? as usize;
    let states: Vec<u8> = info.get(1..1 + 7 * n)?.chunks(7).map(|c| c[1]).collect();
    (!states.is_empty()).then_some("RING")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nas::{Plmn, Signal};

    fn lte() -> Net {
        Net {
            cs: Reg::Home,
            ps: Reg::Home,
            rat: Some(Rat::Lte),
            area: 0x2a3b,
            cell: 0x123_4567,
            plmn: Some(Plmn { mcc: 231, mnc: 6, mnc3: false, long: "O2 - SK".into(), short: "O2".into() }),
            signal: Signal { lte_rssi: Some(-63), lte_rsrp: Some(-98), lte_rsrq: Some(-12), lte_snr: Some(130), ..Signal::default() },
        }
    }

    fn reply(r: Route) -> Vec<String> {
        match r {
            Route::Reply(l) => l,
            other => panic!("not a reply: {other:?}"),
        }
    }

    #[test]
    fn network_answers() {
        let (mut r, net, ids, none) = (Radio::default(), lte(), Ids::default(), BTreeMap::new());
        let q = |c: &str, r: &mut Radio| reply(r.command(c.as_bytes(), &net, &ids, &none));
        assert_eq!(q("AT+CSQ", &mut r)[0], "+CSQ: 2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,25,98,12,130,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647,2147483647");
        assert_eq!(q("AT+CREG=2", &mut r), ["OK"]);
        assert_eq!(r.command(b"AT+CFUN=0\r", &net, &ids, &none), Route::Modem(b"AT+CFUN=4\r".to_vec()));
        for c in ["AT+CMOD=0", "AT+CMUT=0", "AT+CSSN=0,1", "AT+COLP=0", "AT+CSCS=\"HEX\"", "AT+CCWA=1", "AT+CUSD=1", "AT+CMGF=0"] {
            assert_eq!(q(c, &mut r), ["OK"], "{c}");
        }
        // goldfish's radio HAL setup (Cuttlefish from Android 17): every answer must be OK, also with no modem lent
        for c in ["ATE0Q0V1", "AT+CMEE=1", "AT+CREG=2", "AT+CGREG=2", "AT+CEREG=2", "AT+CCWA=1", "AT+CMOD=0", "AT+CMUT=0",
                  "AT+CSSN=0,1", "AT+COLP=0", "AT+CSCS=\"HEX\"", "AT+CUSD=1", "AT+CGEREP=1,0", "AT+CMGF=0"] {
            assert_eq!(empty_slot(c.as_bytes()).last().map(String::as_str), Some("OK"), "{c}");
        }
        assert_eq!(empty_slot(b"AT+CUSD=1,\"*123#\""), ["+CME ERROR: 10"]);
        assert_eq!(q("AT+CREG?", &mut r)[0], "+CREG: 2,1,\"2a3b\",\"1234567\",7");
        assert_eq!(q("AT+CGREG?", &mut r)[0], "+CGREG: 0,1,\"2a3b\",\"1234567\",7"); // detailed by +CREG's mode
        assert_eq!(q("AT+CTEC?", &mut r)[0], "+CTEC: 5,63");
        assert_eq!(q("AT+COPS=3,0;+COPS?;+COPS=3,1;+COPS?;+COPS=3,2;+COPS?", &mut r),
                   ["+COPS: 0,0,O2 - SK", "+COPS: 0,1,O2", "+COPS: 0,2,23106", "OK"]);
        assert_eq!(q("AT+COPS?", &mut r), ["+COPS: 0,2,23106", "OK"]);
        // out of service
        let out = Net { cs: Reg::Searching, ps: Reg::Searching, ..lte() };
        assert_eq!(reply(r.command(b"AT+COPS?\r", &out, &ids, &none)), ["+COPS: 0,0,0", "OK"]);
        assert_eq!(reply(r.command(b"AT+COPS=3,0;+COPS?;+COPS=3,1;+COPS?;+COPS=3,2;+COPS?\r", &out, &ids, &none)), ["+CME ERROR: 30"]);
        assert_eq!(q("AT+CICCID", &mut r), ["+CME ERROR: 10"]);
        assert_eq!(r.command(b"AT+CPIN?\r", &net, &ids, &none), Route::Modem(b"AT+CPIN?\r".to_vec()));
    }

    #[test]
    fn data() {
        let (mut r, net, ids) = (Radio::default(), lte(), Ids::default());
        let mut act = BTreeMap::new();
        assert_eq!(reply(r.command(b"AT+CGDCONT=3,\"IP\",\"o2internet\",,0,0", &net, &ids, &act)), ["OK"]);
        assert_eq!(r.command(b"ATD*99***1#", &net, &ids, &act), Route::Activate(vec![3]));
        act.insert(3, Active { address: "10.0.0.2/30".into(), gateway: "10.0.0.1".into(), dns: vec!["1.1.1.1".into(), "8.8.8.8".into()] });
        assert_eq!(reply(r.command(b"AT+CGACT?", &net, &ids, &act)), ["+CGACT: 1,0", "+CGACT: 2,0", "+CGACT: 3,1", "OK"]);
        assert_eq!(reply(r.command(b"AT+CGDCONT?", &net, &ids, &act))[0], "+CGDCONT: 3,\"IP\",\"o2internet\",\"10.0.0.2/30\",0,0");
        assert_eq!(reply(r.command(b"AT+CGCONTRDP=3", &net, &ids, &act))[0], "+CGCONTRDP: 3,5,o2internet,10.0.0.2/30,10.0.0.1,1.1.1.1 8.8.8.8");
        assert_eq!(r.command(b"AT+CGACT=0,3", &net, &ids, &act), Route::Deactivate(vec![3]));
        assert_eq!(reply(r.command(b"AT+CGACT=1,0", &net, &ids, &act)), ["OK"]);
    }

    /// Android 17's radio HAL with the modem lent to it (goldfish hals/radio: RadioNetwork, RadioData).
    #[test]
    fn android_17() {
        let (mut r, mut net, ids) = (Radio::default(), lte(), Ids::default());
        let mut act = BTreeMap::new();
        r.command(b"ATE0Q0V1\r", &net, &ids, &act);
        r.changes(&net, &act);
        for c in ["AT+CREG=2\r", "AT+CGREG=2\r", "AT+CEREG=2\r"] {
            assert_eq!(reply(r.command(c.as_bytes(), &net, &ids, &act)), ["OK"]);
        }
        // it never asks for the registration: it is told
        let c = r.changes(&net, &act);
        assert_eq!(c[..2], ["+CFUN: 0", "+CFUN: 1"]);
        let c = &c[2..];
        assert_eq!(c[..4], ["+CREG: 1,\"2a3b\",\"1234567\",7", "+CGREG: 1,\"2a3b\",\"1234567\",7", "+CEREG: 1,\"2a3b\",\"1234567\",7", "+CTEC: 32"]);
        assert!(c[4].starts_with("+CSQ: "));
        assert!(r.changes(&net, &act).is_empty());
        assert_eq!(reply(r.command(b"AT+CTEC?\r", &net, &ids, &act))[0], "+CTEC: 32,63");
        net.rat = Some(Rat::Umts);
        assert!(r.changes(&net, &act).contains(&"+CTEC: 2".to_string()));
        // the radio off and on, the network the same
        r.command(b"AT+CFUN=1\r", &net, &ids, &act);
        assert!(r.changes(&net, &act)[0].starts_with("+CREG: 1,"));

        // a data call
        assert_eq!(reply(r.command(b"AT+CGDCONT=1,\"IPV4V6\",\"o2internet\",,0,0\r", &net, &ids, &act)), ["OK"]);
        assert_eq!(r.command(b"AT+CGCONTRDP=1\r", &net, &ids, &act), Route::Details(1));
        assert_eq!(r.refused(1, &act), None);
        let a = Active { address: "10.0.0.2/30".into(), gateway: "10.0.0.1".into(), dns: vec!["1.1.1.1".into(), "8.8.8.8".into()] };
        assert_eq!(r.details(1, &a), ["+CGCONTRDP: 1,5,\"o2internet\",10.0.0.2/30,10.0.0.1,1.1.1.1", "OK"]);
        act.insert(1, a);
        net.rat = Some(Rat::Lte);
        assert!(r.changes(&net, &act).contains(&"%CGFPCCFG: 1,0,5,0,1".to_string()));
        // one more beside it
        r.command(b"AT+CGDCONT=2,\"IP\",\"mms\",,0,0\r", &net, &ids, &act);
        assert!(r.refused(2, &act).is_some());
        r.command(b"AT+CGDCONT=3,\"IP\",\"IMS\",,0,0\r", &net, &ids, &act);
        assert_eq!(r.refused(3, &BTreeMap::new()), Some("no IMS"));
        // the same again: the call goes on; another APN in its place: it is over
        r.command(b"AT+CGDCONT=1,\"IPV4V6\",\"O2internet\",,0,0\r", &net, &ids, &act);
        assert!(!r.redefined(1));
        r.command(b"AT+CGDCONT=1,\"IP\",\"mms\",,0,0\r", &net, &ids, &act);
        assert!(r.redefined(1) && !r.redefined(1));
        r.reset();
        assert_eq!(reply(r.command(b"AT+CTEC?\r", &net, &ids, &act))[0], "+CTEC: 5,63"); // Android 16's RIL: an index
    }

    /// Lent to a VM whose radio HAL is connected already: the same news as when it connects.
    #[test]
    fn android_17_gets_the_modem() {
        let (net, act) = (lte(), BTreeMap::new());
        assert!(hal_setup(b"AT+CEREG=2\r") && !hal_setup(b"AT+CEREG?\r") && !hal_setup(b"AT+CREG=2\r"));
        let mut a = Radio::default();
        for c in ["AT+CREG=2\r", "AT+CGREG=2\r", "AT+CEREG=2\r"] {
            a.command(c.as_bytes(), &net, &Ids::default(), &act);
        }
        let (mut b, told) = (Radio::connected(), a.changes(&net, &act));
        assert_eq!(told[..2], ["+CFUN: 0", "+CFUN: 1"]);
        assert_eq!(b.changes(&net, &act), told);
        assert_eq!(gone().len(), 5);
    }

    #[test]
    fn sim_and_broadcasts_of_android_17() {
        let (net, ids, act) = (lte(), Ids::default(), BTreeMap::new());
        let (mut r, mut old) = (Radio::connected(), Radio::default());
        assert_eq!(r.command(b"AT+CRSM=192,28589,0,0,15\r", &net, &ids, &act), Route::Modem(b"AT+CRSM=192,28589,0,0,255\r".to_vec()));
        for c in [&b"AT+CRSM=176,28589,0,0,15\r"[..], b"AT+CRSM=192,28589,0,0,15,,\"3F00\"\r"] {
            assert_eq!(r.command(c, &net, &ids, &act), Route::Modem(c.to_vec()));
        }
        assert_eq!(old.command(b"AT+CRSM=192,28589,0,0,15\r", &net, &ids, &act), Route::Modem(b"AT+CRSM=192,28589,0,0,15\r".to_vec()));
        assert_eq!(reply(r.command(b"AT+CSCB?\r", &net, &ids, &act)), ["+CSCB: 0,\"\",\"\"", "OK"]);
        assert_eq!(reply(r.command(b"AT+CSCB=0,\"4352-4354,4356\",\"0-255,0-255\"\r", &net, &ids, &act)), ["OK"]);
        assert_eq!(reply(r.command(b"AT+CSCB?\r", &net, &ids, &act))[0], "+CSCB: 0,\"4352-4354,4356\",\"0-255,0-255\"");
    }

    #[test]
    fn unsolicited_changes() {
        let (mut r, mut net, ids) = (Radio::default(), lte(), Ids::default());
        let mut act = BTreeMap::new();
        for c in ["AT+CREG=2", "AT+CGREG=1"] {
            r.command(c.as_bytes(), &net, &ids, &act);
        }
        let first = r.changes(&net, &act); // first look: the signal only (the RIL queries registration)
        assert!(first.len() == 1 && first[0].starts_with("+CSQ: "));
        act.insert(1, Active { address: String::new(), gateway: String::new(), dns: vec![] });
        net.signal.nr_rsrp = Some(-90); // an NR leg: 5G NSA
        let c = r.changes(&net, &act);
        assert!(c.iter().any(|l| l.starts_with("+CSQ: ") && l.contains(",90,")));
        assert_eq!(c.iter().filter(|l| l.starts_with("%CGFPCCFG")).collect::<Vec<_>>(), ["%CGFPCCFG: 1,0,32,0,1", "%CGFPCCFG: 2,0,64,0,1"]);
        net.cs = Reg::Searching;
        net.ps = Reg::Searching;
        let c = r.changes(&net, &act);
        assert!(c.contains(&"+CREG: 2".to_string()) && c.contains(&"+CGREG: 2".to_string()));
        // screen off: no signal reports; on again: the current signal at once
        net.cs = Reg::Home;
        r.command(b"AT+CREG=1", &net, &ids, &act);
        net.signal.lte_rsrp = Some(-110);
        assert!(!r.changes(&net, &act).iter().any(|l| l.starts_with("+CSQ")));
        r.command(b"AT+CREG=2", &net, &ids, &act);
        assert!(r.changes(&net, &act).iter().any(|l| l.starts_with("+CSQ") && l.contains(",110,")));
    }

    #[test]
    fn empty() {
        assert_eq!(empty_slot(b"AT+CPIN?\r"), ["+CME ERROR: 10"]);
        assert_eq!(empty_slot(b"AT+CREG?\r"), ["+CREG: 0,0", "OK"]);
        assert_eq!(empty_slot(b"ATE0Q0V1\r"), ["OK"]);
        assert_eq!(empty_slot(b"AT+CLCC\r"), ["OK"]);
        assert_eq!(empty_slot(b"ATD112;\r"), ["+CME ERROR: 30"]);
    }

    /// The bytes Android 17's radio HAL takes (goldfish hals/radio, AtResponse::parse and the filters of its requests).
    #[test]
    fn what_android_17_takes() {
        // its parser: a value of several lines, or without a name, ends at "\rOK\r"; any other line at its CR
        let value = |b: &[u8]| {
            let s = String::from_utf8(b.to_vec()).unwrap();
            let multi = ["+COPS:", "+CLCC:", "+CCFCU:", "+CGDCONT:"].iter().any(|p| s.starts_with(p)) || !s.starts_with(['+', '%', '^', 'O', '>']);
            s.find(if multi { "\rOK\r" } else { "\r" }).map(|i| s[..i].to_string())
        };
        let empty = |c: &str| value(&wire(&empty_slot(c.as_bytes()).join("\r\n")));
        for (cmd, want) in [
            ("AT+CGSN=2", "000000000000000"), ("AT+COPS?", "+COPS: 0,0,0"), (&format!("AT{OPERATOR}"), "+CME ERROR: 30"),
            ("AT+CTEC?", "+CTEC: 5,63"), ("AT+CTEC=32,\"63\"", "+CTEC: DONE"), ("AT+CPIN?", "+CME ERROR: 10"), ("AT+CLCC", "OK"),
            ("AT+CCSS?", "+CCSS: 0"), ("AT+CUSATD?", "+CUSATD: 0,1"), ("AT+CLIR?", "+CME ERROR: 10"), ("AT+CLIP?", "+CME ERROR: 10"),
        ] {
            assert_eq!(empty(cmd).as_deref(), Some(want), "{cmd}");
        }
        assert_eq!(value(b"\r\n000000000000000\r\n\r\nOK\r\n"), None); // as a modem writes it: never
        // from the modem itself
        assert_eq!(wire("\r\n262011234567890\r\n\r\nOK\r\n"), b"262011234567890\rOK\r");
        assert_eq!(wire("+CRSM: 144,0,\"6F07\"\r\n"), b"+CRSM: 144,0,6F07\r");
        assert_eq!(wire("+CLCC: 2,0,3,0,0,\"+421900000000\",145,\"x\""), b"+CLCC: 2,0,3,0,0,+421900000000,145\r");
        assert_eq!(wire("+CSCB: 0, \"4352-4354,4356\",\"\""), b"+CSCB: 0,\"4352-4354,4356\",\"\"\r");
        assert_eq!(wire("+CCHO: 1\r\n\r\nOK\r\n"), b"1\rOK\r");
        assert_eq!(wire("\r\n> "), b"> \r");
        assert_eq!(wire("+CME ERROR: 148"), b"+CME ERROR: 4\r");
        assert_eq!(wire("ERROR"), b"+CME ERROR: 4\r");
        // unsolicited: an SMS and its PDU
        assert_eq!(wire(&cmt(&[0x04, 0x0c]).unwrap()), b"+CMT: 0\r00040C\r");
        assert_eq!(wire("RING"), b"RING\r");
    }

    #[test]
    fn without_an_at_port() {
        for c in ["ATD+15550100;\r", "ATA\r", "ATH\r", "AT+CHUP\r", "AT+CHLD=2\r", "AT+CLCC\r", "AT+VTS=1\r"] {
            assert_eq!(standard(c.as_bytes()), Standard::Voice, "{c}");
        }
        assert_eq!(standard(b"AT+CPIN?\r"), Standard::Other);
        assert_eq!(standard(b"0011000B91\x1a"), Standard::Other);
    }

    #[test]
    fn modem_lines() {
        assert!(!modem_line("+CREG: 1"));
        assert!(!modem_line("+CLCC: 1,1,0,1,0,\"\",128")); // the data bearer
        assert!(modem_line("+CLCC: 2,0,3,0,0,\"+421900000000\",145"));
        assert!(modem_line("OK"));
    }

    #[test]
    fn preferences() {
        assert_eq!(mode_preference(0x63), 0b101_1100); // GSM UMTS LTE NR5G
        assert_eq!(mode_preference(0x2000), 1 << 4); // LTE only (priority byte 1)
    }

    #[test]
    fn sms_and_calls() {
        assert_eq!(cmt(&[0x04, 0x0c, 0x91, 0xaa]).unwrap(), "+CMT: 0\r\n00040C91AA");
        assert_eq!(call_event(&[1, 1, 2, 0, 2, 3, 0, 0]), Some("RING"));
        assert_eq!(call_event(&[1, 1, 9, 0, 2, 3, 0, 0]), Some("RING"));
        // dialing, active, alerting, on hold, disconnecting: the VM's own call at the other end
        for state in [1, 3, 4, 5, 6, 7, 8, 0x0a] {
            assert_eq!(call_event(&[1, 1, state, 0, 1, 3, 0, 0]), Some("RING"), "{state}");
        }
        assert_eq!((call_event(&[0]), call_event(&[]), call_event(&[2, 1, 3, 0, 2, 3, 0, 0])), (None, None, None));
    }
}
