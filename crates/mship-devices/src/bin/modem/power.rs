//! The modem's radio: brought online where the modem starts with it off, over QMI DMS.
//!
//! Off unless device.json `modem.online` (or modem.json `online`) is true. Once per start of the modem, and only out of a
//! mode that means "not switched on yet": low power, and the mode the port says its modem starts in (`boots_in`). Every other
//! mode was set by somebody on purpose: persistent low power (a flight mode that outlives restarts), factory test, offline,
//! resetting, shutting down.
//!
//! The numbers are QMI's (libqmi QmiDmsOperatingMode): 5 is "shutting down". A modem that nobody has initialized reports it
//! too, so a port whose modem starts there names it, and it counts only as the first mode seen after the modem's start.
//!
//! Not before the SIM card is through its own start ([`Turn`]): a modem told earlier answers "device not ready" (0x34), goes
//! online all the same, and finds its network only a minute and a half later. An answer like that is asked again.
//!
//! A modem inside the SoC may not come online while nothing takes its data: it fills the IPA's downlink as soon as LTE is
//! up and asserts when nobody empties it ("IPA Assert: new_free_space > 0", ipa_dl_opt_lte.c). The IPA driver makes its
//! network device once it has shaken hands with the modem (ipa_qmi.c, ipa_qmi_ready), so the device there and up is the
//! sign. That goes for every way to switch the radio on, a guest's `AT+CFUN=1` and the release's included.

use std::path::Path;
use std::time::{Duration, Instant};

use mship_devices::qrtr::{QmiMsg, tlv_u8};
use serde_json::Value;

/// DMS Get / Set Operating Mode
pub const GET: u16 = 0x002d;
pub const SET: u16 = 0x002e;
pub const ONLINE: u8 = 0;
pub const LOW_POWER: u8 = 1;
/// there while this start of the modem had its turn (a restart of the service doesn't make it another start)
pub const DONE: &str = "/run/mothership/modem.online";

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Policy {
    pub online: bool,
    pub boots_in: Option<u8>,
}

impl Policy {
    /// modem.json wins over device.json's `modem`.
    pub fn read(conf: &Value, port: &Value) -> Self {
        let v = |k: &str| if conf[k].is_null() { &port[k] } else { &conf[k] };
        Self { online: v("online").as_bool().unwrap_or(false), boots_in: v("boots_in").as_u64().and_then(|m| u8::try_from(m).ok()) }
    }

    /// Whether to go online out of `mode`; Err: why not. Ok(false): it is online.
    pub fn wants(&self, mode: u8) -> Result<bool, String> {
        match mode {
            ONLINE => Ok(false),
            LOW_POWER => Ok(true),
            m if self.boots_in == Some(m) => Ok(true),
            m => Err(format!("the radio stays off: {} (mode {m})", name(m))),
        }
    }
}

/// How long the card may take; then the radio goes on without one (no card, a broken one: still a network to see)
const CARD_WAIT: Duration = Duration::from_secs(20);
/// between two tries, and how many
const AGAIN: Duration = Duration::from_secs(2);
const TRIES: u8 = 10;

/// The radio's turn after the modem's start: when to try, and when to leave it.
#[derive(Debug, Default)]
pub struct Turn {
    since: Option<Instant>,
    failed: Option<Instant>,
    tries: u8,
}

impl Turn {
    /// Whether to try now. `card`: its application is ready, or waits for its user (PIN, PUK)
    pub fn due(&mut self, card: bool, now: Instant) -> bool {
        let since = *self.since.get_or_insert(now);
        (card || now >= since + CARD_WAIT) && self.failed.is_none_or(|f| now >= f + AGAIN)
    }

    /// It didn't work: whether to try again.
    pub fn refused(&mut self, now: Instant) -> bool {
        self.tries += 1;
        self.failed = Some(now);
        self.tries < TRIES
    }

    /// Not done yet: somebody has to look again soon
    pub fn open(&self) -> bool {
        self.since.is_some()
    }

    /// The modem refused at least once
    pub fn tried(&self) -> bool {
        self.tries > 0
    }
}

/// A card application's state (QMI UIM) that no longer changes by itself: PIN or PUK wanted, blocked, illegal, ready.
pub fn settled(app: u8) -> bool {
    matches!(app, 2 | 3 | 5..=7)
}

/// What the `+CFUN` settings of an AT command line do to the radio, in order: false for 0 and 4, true for anything else
fn settings(unit: &[u8]) -> Vec<bool> {
    let t = String::from_utf8_lossy(unit).trim().to_ascii_uppercase();
    if !t.starts_with("AT") {
        return vec![];
    }
    t.match_indices("+CFUN").filter_map(|(i, c)| {
        let v: String = t[i + c.len()..].chars().take_while(|c| *c != ';').filter(|c| !c.is_whitespace()).collect();
        (!matches!(v.as_str(), "?" | "=?")).then_some(!matches!(v.as_str(), "=0" | "=0,0" | "=4" | "=4,0"))
    }).collect()
}

/// Does this AT command line switch the radio on?
pub fn switches_on(unit: &[u8]) -> bool {
    settings(unit).contains(&true)
}

/// Whether the modem's holder wants the radio off: only its own words say so, never the mode the modem is in (one that has
/// just started is in low power too). It stays so over a start of the modem, until the holder says otherwise or is gone.
pub fn holder_off(before: bool, unit: &[u8]) -> bool {
    settings(unit).last().map_or(before, |on| !on)
}

pub fn name(mode: u8) -> &'static str {
    match mode {
        ONLINE => "online",
        LOW_POWER => "low power",
        2 => "factory test",
        3 => "offline",
        4 => "resetting",
        5 => "shutting down",
        6 => "low power until told otherwise",
        7 => "low power (mode only)",
        _ => "unknown",
    }
}

/// The mode in an answer to GET.
pub fn mode(m: &QmiMsg) -> Option<u8> {
    m.tlvs.get(&0x01)?.first().copied()
}

pub fn set_online() -> (u16, Vec<Vec<u8>>) {
    (SET, vec![tlv_u8(0x01, ONLINE)])
}

/// This start of the modem has had its turn: true if it hadn't before.
pub fn first(mark: &Path) -> bool {
    if let Some(d) = mark.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(mark).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mship_devices::qrtr::{QMI_REQUEST, QMI_RESPONSE, qmi_encode, tlv};
    use serde_json::json;

    #[test]
    fn off_unless_said() {
        assert_eq!(Policy::read(&Value::Null, &Value::Null), Policy { online: false, boots_in: None });
        let port = json!({"online": true, "boots_in": 5});
        assert_eq!(Policy::read(&Value::Null, &port), Policy { online: true, boots_in: Some(5) });
        assert!(!Policy::read(&json!({"online": false}), &port).online);
    }

    #[test]
    fn only_out_of_a_mode_nobody_chose() {
        let p = Policy { online: true, boots_in: None };
        assert_eq!(p.wants(ONLINE), Ok(false));
        assert_eq!(p.wants(LOW_POWER), Ok(true));
        for m in [2, 3, 4, 5, 6, 7, 0xff] {
            assert!(p.wants(m).is_err(), "{m}");
        }
        let p = Policy { online: true, boots_in: Some(5) };
        assert_eq!(p.wants(5), Ok(true));
        assert!(p.wants(4).is_err() && p.wants(6).is_err());
    }

    #[test]
    fn messages() {
        let (m, t) = set_online();
        assert_eq!(qmi_encode(QMI_REQUEST, 1, m, &t), [0, 1, 0, 0x2e, 0, 4, 0, 1, 1, 0, 0]);
        let a = QmiMsg::decode(&qmi_encode(QMI_RESPONSE, 1, GET, &[tlv(2, &[0; 4]), tlv_u8(1, 5)])).unwrap();
        assert_eq!(mode(&a), Some(5));
    }

    #[test]
    fn at_commands_that_switch_it_on() {
        for c in ["AT+CFUN=1\r", "at+cfun=1,1\r", "AT+CFUN\r", "AT+CMEE=1;+CFUN=1\r", "AT+CFUN=0;+CFUN=1\r", "AT+CFUN= 1\r"] {
            assert!(switches_on(c.as_bytes()), "{c}");
        }
        for c in ["AT+CFUN?\r", "AT+CFUN=?\r", "AT+CFUN=0\r", "AT+CFUN=4\r", "AT+CSQ\r", "0011000B91\x1a"] {
            assert!(!switches_on(c.as_bytes()), "{c}");
        }
    }

    #[test]
    fn after_the_card_or_without_it() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let mut turn = Turn::default();
        assert!(!turn.open());
        // polaris: looked at 0.8 s before the card was there
        assert!(!turn.due(false, t) && turn.open());
        assert!(!turn.due(false, t + s(1)));
        assert!(turn.due(true, t + s(1)));
        // no card at all
        assert!(!turn.due(false, t + s(19)));
        assert!(turn.due(false, t + s(20)));
        // one that is ready from the start doesn't wait
        assert!(Turn::default().due(true, t));
        assert!([2, 3, 5, 6, 7].into_iter().all(settled) && ![0, 1, 4, 8].into_iter().any(settled));
    }

    #[test]
    fn a_refusal_is_asked_again_but_not_for_ever() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let mut turn = Turn::default();
        for i in 0..TRIES as u64 {
            let now = t + s(2 * i);
            assert!(turn.due(true, now), "{i}");
            assert_eq!(turn.tried(), i > 0);
            assert_eq!(turn.refused(now), i + 1 < TRIES as u64, "{i}");
            assert!(!turn.due(true, now + s(1)), "{i}");
        }
    }

    #[test]
    fn flight_mode_is_what_the_holder_said() {
        // nothing said, or only asked: the modem's own low power doesn't count
        assert!(!holder_off(false, b"AT+CFUN?\r") && !holder_off(false, b"AT+CSQ\r"));
        assert!(holder_off(false, b"AT+CFUN=4\r") && holder_off(false, b"AT+CFUN=0\r"));
        // it stays, until taken back
        assert!(holder_off(true, b"AT+CFUN?\r") && holder_off(true, b"AT+CSQ\r"));
        assert!(!holder_off(true, b"AT+CFUN=1\r") && !holder_off(true, b"AT+CFUN=0;+CFUN=1\r"));
        assert!(holder_off(false, b"AT+CFUN=1;+CFUN=4\r"));
        // a modem that restarts in low power under a VM, its card later than the first look: it still goes online
        let (t, mut turn) = (Instant::now(), Turn::default());
        let p = Policy { online: true, boots_in: None };
        assert!(!turn.due(false, t) && turn.due(true, t + Duration::from_secs(1)));
        assert_eq!((holder_off(false, b"AT+CFUN?\r"), p.wants(LOW_POWER)), (false, Ok(true)));
    }

    #[test]
    fn once() {
        let f = std::env::temp_dir().join(format!("mship-online-{}", std::process::id()));
        let _ = std::fs::remove_file(&f);
        assert!(first(&f));
        assert!(!first(&f));
        std::fs::remove_file(&f).unwrap();
    }
}
