//! mship.gnss, the guest side of its tests: a receiver's client on /dev/hvc6, as the GNSS HAL is.
//!
//! - `send {lines, raw}`: sentences without `$` and checksum (`raw`: exactly as given)
//! - `take {ms, until}`: the lines since the last call and for `ms` more, or up to the first with `until` in it: `[[ms, line], ...]`

use std::sync::Mutex;

use serde_json::{Value, json};

use super::sensors::link::{Link, within};

struct Port {
    l: Link,
    rest: Vec<u8>,
}

static PORT: Mutex<Option<Port>> = Mutex::new(None);

fn sentence(body: &str) -> String {
    format!("${body}*{:02X}\r\n", body.bytes().fold(0, |a, b| a ^ b))
}

/// The whole lines of a stream; `rest` keeps the start of the next one.
fn lines(rest: &mut Vec<u8>, b: &[u8]) -> Vec<String> {
    rest.extend_from_slice(b);
    let mut out = vec![];
    while let Some(i) = rest.iter().position(|c| *c == b'\n') {
        let l: Vec<u8> = rest.drain(..=i).collect();
        out.push(String::from_utf8_lossy(&l).into_owned());
    }
    out
}

fn take(p: &mut Port, ms: u64, until: Option<&str>) -> Vec<(u64, String)> {
    let mut out: Vec<(u64, String)> = vec![];
    within(ms, || {
        let mut found = false;
        for (t, b) in p.l.take() {
            for l in lines(&mut p.rest, &b) {
                found |= until.is_some_and(|u| l.contains(u));
                out.push((t / 1_000_000, l));
            }
        }
        found.then_some(())
    });
    out
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let mut port = PORT.lock().unwrap();
    if port.is_none() {
        *port = Some(Port { l: Link::console(6)?, rest: vec![] });
    }
    let p = port.as_mut().unwrap();
    match command {
        "send" => {
            for l in args["lines"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let s = if args["raw"] == true { l.to_string() } else { sentence(l) };
                p.l.send(s.as_bytes())?;
            }
            Ok(Value::Null)
        }
        "take" => Ok(json!(take(p, args["ms"].as_u64().unwrap_or(0).min(30_000), args["until"].as_str()))),
        _ => Err(format!("gnss.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn lines_with_times() {
        // a well-known sentence
        assert_eq!(sentence("GPGGA,092750.000,5321.6802,N,00630.3372,W,1,8,1.03,61.7,M,55.2,M,,"),
                   "$GPGGA,092750.000,5321.6802,N,00630.3372,W,1,8,1.03,61.7,M,55.2,M,,*76\r\n");
        let (l, mut host) = Link::pair();
        let mut p = Port { l, rest: vec![] };
        host.write_all(b"$PMSHG,STATE,ATTACHED*").unwrap();
        assert!(take(&mut p, 30, None).is_empty());
        host.write_all(b"5E\r\n$GNRMC,1\r\n$GP").unwrap();
        let got = take(&mut p, 2000, Some("RMC"));
        assert_eq!(got.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["$PMSHG,STATE,ATTACHED*5E\r\n", "$GNRMC,1\r\n"]);
    }
}
