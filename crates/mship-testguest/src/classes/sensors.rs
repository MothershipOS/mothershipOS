//! mship.sensors, the guest side of its tests: what the stock goldfish sensors HAL does, on both of its console layouts
//! (docs/contracts/mship.sensors-1.md). The contract's events carry no time: the guest stamps them on arrival.
//!
//! - `start {console, on, delay_ms}`: `list-sensors`, the rate, enable; gives the mask and what came before the enables
//! - `set {console, on, off, delay_ms}`
//! - `collect {ms, keep}`: what arrives from now on (`keep`: and since the last call), summed up per console and event
//! - `stop`: everything off
//!
//! `console` is `one` (hvc13) or `split` (hvc18 control, hvc19 events).

pub mod link;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use link::{Link, within};
use serde_json::{Value, json};

struct Console {
    ctl: Link,
    /// the split layout's events
    data: Option<Link>,
    rest: [Vec<u8>; 2],
    on: Vec<String>,
}

static OPEN: Mutex<BTreeMap<String, Console>> = Mutex::new(BTreeMap::new());

fn frame(payload: &str) -> Vec<u8> {
    [&0u32.to_le_bytes()[..], &(payload.len() as u32).to_le_bytes(), payload.as_bytes()].concat()
}

/// The whole frames of a stream; `rest` keeps the start of the next one.
fn unframe(rest: &mut Vec<u8>, b: &[u8]) -> Result<Vec<String>, String> {
    rest.extend_from_slice(b);
    let mut out = vec![];
    while rest.len() >= 8 {
        let n = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
        if n > 4096 {
            return Err(format!("a frame of {n} bytes: the stream is out of step"));
        }
        if rest.len() < 8 + n {
            break;
        }
        out.push(String::from_utf8_lossy(&rest[8..8 + n]).into_owned());
        rest.drain(..8 + n);
    }
    Ok(out)
}

impl Console {
    fn new(ctl: Link, data: Option<Link>) -> Self {
        Self { ctl, data, rest: [vec![], vec![]], on: vec![] }
    }

    fn say(&mut self, m: &str) -> Result<(), String> {
        self.ctl.send(&frame(m))
    }

    /// (arrival, payload) of everything since the last call
    fn take(&mut self) -> Result<Vec<(u64, String)>, String> {
        let mut out = vec![];
        for (l, rest) in [Some(&self.ctl), self.data.as_ref()].into_iter().zip(&mut self.rest) {
            for (t, b) in l.map(Link::take).unwrap_or_default() {
                out.extend(unframe(rest, &b)?.into_iter().map(|m| (t, m)));
            }
        }
        Ok(out)
    }

    fn set(&mut self, args: &Value) -> Result<(), String> {
        if let Some(ms) = args["delay_ms"].as_u64() {
            self.say(&format!("set-delay:{ms}"))?;
        }
        for (key, v) in [("on", 1), ("off", 0)] {
            for s in args[key].as_array().into_iter().flatten().filter_map(Value::as_str) {
                self.say(&format!("set:{s}:{v}"))?;
                self.on.retain(|x| x != s);
                if v == 1 {
                    self.on.push(s.into());
                }
            }
        }
        Ok(())
    }
}

/// One event's samples summed up.
#[derive(Default)]
struct Sum {
    t: Vec<u64>,
    v: Vec<Vec<f64>>,
}

impl Sum {
    fn json(&self) -> Value {
        let ms = |ns: u64| ns as f64 / 1e6;
        let gaps: Vec<u64> = self.t.windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
        let mut sorted = gaps.clone();
        sorted.sort();
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        let axes = self.v.first().map_or(0, Vec::len);
        let axis = |f: &dyn Fn(&mut dyn Iterator<Item = f64>) -> f64| -> Vec<f64> {
            (0..axes).map(|a| f(&mut self.v.iter().filter_map(|v| v.get(a).copied()))).collect()
        };
        let mut kinds: Vec<Vec<u64>> = self.v.iter().map(|v| v.iter().map(|x| x.to_bits()).collect()).collect();
        kinds.sort();
        kinds.dedup();
        json!({
            "n": self.t.len(),
            "first_ns": self.t.first(), "last_ns": self.t.last(),
            "backwards": self.t.windows(2).filter(|w| w[1] < w[0]).count(),
            "median_gap_ms": ms(median), "max_gap_ms": ms(sorted.last().copied().unwrap_or(0)),
            // events that came right behind the one before: stamped on arrival, their times are wrong
            "bunched": gaps.iter().filter(|g| **g * 10 < median * 3).count(),
            "mean": axis(&|i| { let v: Vec<f64> = i.collect(); v.iter().sum::<f64>() / v.len() as f64 }),
            "min": axis(&|i| i.fold(f64::INFINITY, f64::min)),
            "max": axis(&|i| i.fold(f64::NEG_INFINITY, f64::max)),
            "different": kinds.len(),
            "samples": self.v.iter().take(200).collect::<Vec<_>>(),
        })
    }
}

fn sum_up(events: &[(u64, String)]) -> Value {
    let mut by: BTreeMap<&str, Sum> = BTreeMap::new();
    let mut odd = vec![];
    for (t, m) in events {
        let mut f = m.split(':');
        let name = f.next().unwrap_or("");
        match f.map(str::parse).collect::<Result<Vec<f64>, _>>() {
            Ok(v) if !v.is_empty() && v.iter().all(|x| x.is_finite()) => {
                let s = by.entry(name).or_default();
                s.t.push(*t);
                s.v.push(v);
            }
            _ => odd.push(m),
        }
    }
    json!({"events": by.iter().map(|(k, s)| (k.to_string(), s.json())).collect::<serde_json::Map<_, _>>(), "odd": odd.iter().take(5).collect::<Vec<_>>()})
}

pub fn run(command: &str, args: &Value) -> Result<Value, String> {
    let mut open = OPEN.lock().unwrap();
    let name = args["console"].as_str().unwrap_or("one").to_string();
    match command {
        "start" => {
            if !open.contains_key(&name) {
                let c = match name.as_str() {
                    "one" => Console::new(Link::console(13)?, None),
                    "split" => Console::new(Link::console(18)?, Some(Link::console(19)?)),
                    _ => return Err(format!("console {name}: one or split")),
                };
                open.insert(name.clone(), c);
            }
            let c = open.get_mut(&name).unwrap();
            c.on.clear();
            c.take()?;
            c.say("list-sensors")?;
            // the reply; a service that starts late or restarts right now gets the request when it is there
            let mut before = vec![];
            let mask = within(10_000, || match c.take() {
                Ok(m) => m.into_iter().find_map(|(_, m)| m.parse::<u32>().ok()).map(Ok),
                Err(e) => Some(Err(e)),
            }).ok_or("no answer to list-sensors in 10 s")??;
            // nothing may come until something is enabled
            std::thread::sleep(Duration::from_millis(300));
            before.extend(c.take()?.into_iter().map(|(_, m)| m));
            before.truncate(5);
            c.set(args)?;
            Ok(json!({"mask": mask, "before": before}))
        }
        "set" => open.get_mut(&name).ok_or("not started")?.set(args).map(|_| Value::Null),
        "collect" => {
            if args["keep"] != true {
                for c in open.values_mut() {
                    c.take()?;
                }
            }
            std::thread::sleep(Duration::from_millis(args["ms"].as_u64().unwrap_or(1000).min(30_000)));
            let mut out = serde_json::Map::new();
            for (n, c) in open.iter_mut() {
                out.insert(n.clone(), sum_up(&c.take()?));
            }
            Ok(out.into())
        }
        "stop" => {
            for c in open.values_mut() {
                let on = std::mem::take(&mut c.on);
                c.set(&json!({"off": on}))?;
            }
            Ok(Value::Null)
        }
        _ => Err(format!("sensors.{command}: not a command")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn frames() {
        let mut rest = vec![];
        let b = [frame("132711"), frame("light:3")].concat();
        assert_eq!(unframe(&mut rest, &b[..20]).unwrap(), ["132711"]);
        assert_eq!(unframe(&mut rest, &b[20..]).unwrap(), ["light:3"]);
        assert!(unframe(&mut rest, &[0, 0, 0, 0, 255, 255, 0, 0]).is_err());
    }

    #[test]
    fn sums() {
        let e: Vec<(u64, String)> = (0..10).map(|i| (i * 20_000_000, format!("acceleration:0:{}:9.8", i % 2))).collect();
        let s = sum_up(&[&e[..], &[(9, "what".into())]].concat());
        let a = &s["events"]["acceleration"];
        assert_eq!((a["n"].as_u64(), a["different"].as_u64(), a["bunched"].as_u64(), a["backwards"].as_u64()), (Some(10), Some(2), Some(0), Some(0)));
        assert_eq!((a["median_gap_ms"].as_f64(), a["mean"][1].as_f64()), (Some(20.0), Some(0.5)));
        assert_eq!(s["odd"], json!(["what"]));
        // four at once, then a pause: bunched
        let b: Vec<(u64, String)> = (0..12).map(|i| (i / 2 * 40_000_000 + i % 2 * 39_000_000, "light:1".into())).collect();
        assert!(sum_up(&b)["events"]["light"]["bunched"].as_u64() > Some(0));
    }

    #[test]
    fn talks_the_protocol() {
        let (l, mut host) = Link::pair();
        let mut c = Console::new(l, None);
        c.set(&json!({"delay_ms": 20, "on": ["gyroscope"]})).unwrap();
        let mut b = [0u8; 64];
        let n = host.read(&mut b).unwrap();
        let mut rest = vec![];
        let mut said = unframe(&mut rest, &b[..n]).unwrap();
        if said.len() < 2 {
            let n = host.read(&mut b).unwrap();
            said.extend(unframe(&mut rest, &b[..n]).unwrap());
        }
        assert_eq!(said, ["set-delay:20", "set:gyroscope:1"]);
        host.write_all(&frame("gyroscope:0:0:0.5")).unwrap();
        assert_eq!(within(1000, || c.take().unwrap().pop()).unwrap().1, "gyroscope:0:0:0.5");
    }
}
