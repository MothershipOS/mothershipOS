//! mship.fingerprint, the guest side of its tests: the HAL's stream (vsock, host port 9700; a big-endian u32 length and
//! JSON, both ways).
//!
//! - `connect`: a new connection
//! - `ask {..request..}`: one request (its `id` is made here and checked in the response); gives the response
//! - `event {ms, event}`: the next event of that name, null if none comes
//! - `closed {ms}`

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use super::sensors::link::{Link, within};

struct Stream {
    l: Link,
    rest: Vec<u8>,
    got: Vec<Value>,
}

static STREAM: Mutex<Option<Stream>> = Mutex::new(None);

fn message(v: &Value) -> Vec<u8> {
    let b = v.to_string();
    [&(b.len() as u32).to_be_bytes()[..], b.as_bytes()].concat()
}

impl Stream {
    fn new(l: Link) -> Self {
        Self { l, rest: vec![], got: vec![] }
    }

    fn read(&mut self) -> Result<(), String> {
        for (_, b) in self.l.take() {
            self.rest.extend(b);
        }
        while self.rest.len() >= 4 {
            let n = u32::from_be_bytes(self.rest[..4].try_into().unwrap()) as usize;
            if n > 1 << 20 {
                return Err(format!("a message of {n} bytes: not the protocol"));
            }
            if self.rest.len() < 4 + n {
                break;
            }
            let m: Vec<u8> = self.rest.drain(..4 + n).skip(4).collect();
            self.got.push(serde_json::from_slice(&m).map_err(|e| format!("not JSON: {e}"))?);
        }
        Ok(())
    }

    /// The first message `is` holds for; the others stay.
    fn find(&mut self, ms: u64, is: impl Fn(&Value) -> bool) -> Result<Option<Value>, String> {
        within(ms, || {
            if let Err(e) = self.read() {
                return Some(Err(e));
            }
            self.got.iter().position(&is).map(|i| Ok(self.got.remove(i)))
        }).transpose()
    }

    fn ask(&mut self, q: &Value) -> Result<Value, String> {
        // the guest process's own number and a count: no earlier request had this id
        static N: AtomicU64 = AtomicU64::new(1);
        let id = json!(format!("t{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut q = q.clone();
        q["id"] = id.clone();
        self.l.send(&message(&q))?;
        self.find(10_000, |m| m["type"] == "response" && m["id"] == id)?.ok_or(format!("{}: no response in 10 s", q["op"]))
    }
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let mut stream = STREAM.lock().unwrap();
    if command == "connect" {
        *stream = None;
        *stream = Some(Stream::new(Link::vsock(9700)?));
        return Ok(Value::Null);
    }
    let s = stream.as_mut().ok_or("not connected")?;
    let ms = args["ms"].as_u64().unwrap_or(0).min(30_000);
    match command {
        "ask" => s.ask(args),
        "event" => Ok(s.find(ms, |m| m["type"] == "event" && m["event"] == args["event"])?.unwrap_or(Value::Null)),
        "closed" => Ok(json!(within(ms, || s.l.closed().then_some(())).is_some())),
        _ => Err(format!("fingerprint.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn asks_and_events() {
        let (l, mut host) = Link::pair();
        let t = std::thread::spawn(move || {
            let mut n = [0u8; 4];
            host.read_exact(&mut n).unwrap();
            let mut b = vec![0u8; u32::from_be_bytes(n) as usize];
            host.read_exact(&mut b).unwrap();
            let q: Value = serde_json::from_slice(&b).unwrap();
            host.write_all(&message(&json!({"type": "event", "event": "state", "attached": true}))).unwrap();
            host.write_all(&message(&json!({"type": "response", "id": "somebody else's", "ok": false}))).unwrap();
            host.write_all(&message(&json!({"type": "response", "id": q["id"], "ok": true}))).unwrap();
            host
        });
        let mut s = Stream::new(l);
        assert_eq!(s.ask(&json!({"op": "hello"})).unwrap()["ok"], true);
        assert_eq!(s.find(100, |m| m["event"] == "state").unwrap().unwrap()["attached"], true);
        assert_eq!(s.find(20, |m| m["event"] == "state").unwrap(), None);
        t.join().unwrap();
    }
}
