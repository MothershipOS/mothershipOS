//! mship.modem, the guest side of its tests: a radio stack's AT channel (vsock, host port 9600) that can only ask.
//!
//! - `connect`: a new connection
//! - `ask {cmd}`: one of [`QUERIES`], nothing else: no call, no SMS, no registration, no setting ever leaves this guest
//! - `closed {ms}`: did the host close the connection (within `ms`)?

use std::sync::Mutex;

use serde_json::{Value, json};

use super::sensors::link::{Link, within};

/// Read only, and none that makes the radio search (AT+COPS=?).
const QUERIES: &[&str] = &["AT", "ATI", "AT+CGMI", "AT+CGMM", "AT+CGMR", "AT+CGSN", "AT+CICCID", "AT+CSQ", "AT+CTEC?", "AT+CTEC=?", "AT+CREG?", "AT+CGREG?",
                           "AT+CEREG?", "AT+COPS?", "AT+CPIN?", "AT+CGDCONT?", "AT+CGACT?", "AT+CLCC", "AT+CFUN?"];

static LINE: Mutex<Option<Link>> = Mutex::new(None);

/// The lines of an answer once its final result is there (kept as the last line).
fn answer(b: &[u8]) -> Option<Vec<String>> {
    let s = String::from_utf8_lossy(b);
    let whole = &s[..s.rfind(['\r', '\n'])? + 1];
    let l: Vec<String> = whole.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    let end = l.iter().position(|l| matches!(l.as_str(), "OK" | "ERROR" | "NO CARRIER") || l.starts_with("+CME ERROR") || l.starts_with("+CMS ERROR"))?;
    Some(l[..=end].to_vec())
}

fn ask(l: &mut Link, cmd: &str) -> Result<Vec<String>, String> {
    if !QUERIES.contains(&cmd) {
        return Err(format!("{cmd}: this guest only sends queries"));
    }
    l.take();
    l.send(format!("{cmd}\r").as_bytes())?;
    let mut got = vec![];
    within(10_000, || {
        let closed = l.closed(); // before the look at what came: the answer may arrive between the two
        got.extend(l.take().into_iter().flat_map(|(_, b)| b));
        answer(&got).map(Ok).or_else(|| closed.then(|| Err(format!("{cmd}: the host closed the connection"))))
    }).unwrap_or_else(|| Err(format!("{cmd}: no answer in 10 s, only {:?}", String::from_utf8_lossy(&got))))
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let mut line = LINE.lock().unwrap();
    match command {
        "connect" => {
            *line = None;
            *line = Some(Link::vsock(9600)?);
            Ok(Value::Null)
        }
        "ask" => Ok(json!(ask(line.as_mut().ok_or("not connected")?, args["cmd"].as_str().unwrap_or(""))?)),
        "closed" => {
            let l = line.as_ref().ok_or("not connected")?;
            Ok(json!(within(args["ms"].as_u64().unwrap_or(0), || l.closed().then_some(())).is_some()))
        }
        _ => Err(format!("modem.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn answers() {
        assert_eq!(answer(b"\r\n+CSQ: 1,2\r\n"), None);
        assert_eq!(answer(b"\r\n+CSQ: 1,2\r\n\r\nO"), None);
        assert_eq!(answer(b"\r\n+CSQ: 1,2\r\n\r\nOK\r\n+CREG: 1\r\n").unwrap(), ["+CSQ: 1,2", "OK"]);
        assert_eq!(answer(b"\r\n+CME ERROR: 10\r\n").unwrap(), ["+CME ERROR: 10"]);
        assert_eq!(answer(b"+CSQ: 1,2\rO"), None);
        assert_eq!(answer(b"+CSQ: 1,2\rOK\r").unwrap(), ["+CSQ: 1,2", "OK"]); // how the host writes it
    }

    #[test]
    fn only_queries_leave() {
        let (mut l, mut host) = Link::pair();
        for bad in ["ATD112;", "AT+CFUN=0", "AT+COPS=?", "AT+CMGS=23", "AT+CGDCONT=1,\"IP\",\"x\"", "AT+CSQ\rATD1;", "at+cfun=1"] {
            assert!(ask(&mut l, bad).unwrap_err().contains("only sends queries"), "{bad}");
        }
        let t = std::thread::spawn(move || {
            let mut b = [0u8; 64];
            let n = host.read(&mut b).unwrap();
            assert_eq!(&b[..n], b"AT+CGMM\r"); // the first thing that ever arrived
            host.write_all(b"\r\nSDX55\r\n\r\nOK\r\n").unwrap();
        });
        assert_eq!(ask(&mut l, "AT+CGMM").unwrap(), ["SDX55", "OK"]);
        t.join().unwrap();
        assert!(within(1000, || l.closed().then_some(())).is_some());
    }
}
