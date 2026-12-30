//! mship.nfc, the guest side of its tests: NCI packets on /dev/hvc12, as the NFC HAL exchanges them. Which packets, and
//! what their answers mean, is the host side's business.
//!
//! - `send {packets}`: hex, in this order
//! - `take {ms, until}`: the packets since the last call and for `ms` more, or up to the first that begins with `until`:
//!   `[[ms, hex], ...]`. The content of data packets (a tag's) stays here: only their header is told

use std::sync::Mutex;

use serde_json::{Value, json};

use super::sensors::link::{Link, within};

struct Port {
    l: Link,
    rest: Vec<u8>,
}

static PORT: Mutex<Option<Port>> = Mutex::new(None);

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

/// The whole packets of a stream; `rest` keeps the start of the next one.
fn packets(rest: &mut Vec<u8>, b: &[u8]) -> Vec<Vec<u8>> {
    rest.extend_from_slice(b);
    let mut out = vec![];
    while let Some(n) = rest.get(2).map(|l| 3 + *l as usize).filter(|n| rest.len() >= *n) {
        out.push(rest.drain(..n).collect());
    }
    out
}

fn take(p: &mut Port, ms: u64, until: Option<&[u8]>) -> Vec<(u64, String)> {
    let mut out: Vec<(u64, String)> = vec![];
    within(ms, || {
        let mut found = false;
        for (t, b) in p.l.take() {
            for x in packets(&mut p.rest, &b) {
                found |= until.is_some_and(|u| x.starts_with(u));
                out.push((t / 1_000_000, hex(if x[0] >> 5 == 0 { &x[..3] } else { &x })));
            }
        }
        found.then_some(())
    });
    out
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let mut port = PORT.lock().unwrap();
    if port.is_none() {
        *port = Some(Port { l: Link::console(12)?, rest: vec![] });
    }
    let p = port.as_mut().unwrap();
    match command {
        "send" => {
            for x in args["packets"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                p.l.send(&unhex(x))?;
            }
            Ok(Value::Null)
        }
        "take" => Ok(json!(take(p, args["ms"].as_u64().unwrap_or(0).min(30_000), args["until"].as_str().map(unhex).as_deref()))),
        _ => Err(format!("nfc.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn packets_with_times() {
        let (l, mut host) = Link::pair();
        let mut p = Port { l, rest: vec![] };
        host.write_all(&unhex("400001")).unwrap();
        assert!(take(&mut p, 30, None).is_empty());
        host.write_all(&unhex("00600005020120000000000201026061")).unwrap();
        let got = take(&mut p, 2000, Some(&[0, 0]));
        // a data packet: its header only
        assert_eq!(got.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["40000100", "60000502012000 00".replace(' ', "").as_str(), "000002"]);
        assert_eq!(p.rest, [0x60, 0x61]);
    }
}
