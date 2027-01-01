//! What isn't sound: the streams' state, the kernel's messages, PipeWire's volumes and connections.

use std::collections::BTreeMap;
use std::io::{BufReader, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::config::Config;
use crate::out::Out;
use crate::sound;

/// The streams of the sound card: running or not, how much waits in the buffer, and every new start in the middle (an XRUN
/// is over too soon to be seen itself).
pub fn pcms(c: &Config, signals: usize, out: &Out) {
    struct Last {
        state: String,
        trigger: String,
    }
    let mut last: Vec<Last> = c.pcms.iter().map(|_| Last { state: String::new(), trigger: String::new() }).collect();
    let mut turn = 0u32;
    while !c.pcms.is_empty() && out.sleep(Duration::from_millis(20)) {
        turn += 1;
        for (i, (p, l)) in c.pcms.iter().zip(&mut last).enumerate() {
            // there can be dozens, most of them closed
            if l.state == "closed" && !turn.is_multiple_of(10) {
                continue;
            }
            let s = std::fs::read_to_string(&p.path).unwrap_or_else(|_| "closed\n".into());
            let of = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.trim_start().strip_prefix(':')).map(str::trim);
            let state = of("state").unwrap_or("closed").to_string();
            let trigger = of("trigger_time").unwrap_or("").to_string();
            if state == "XRUN" && l.state != "XRUN" || state == "RUNNING" && l.state == "RUNNING" && trigger != l.trigger {
                out.event("xrun", "error", &format!("{}: the stream broke off and started again (XRUN)", p.name));
            }
            if state != l.state {
                out.state(&p.key(), state.clone());
            }
            if state == "RUNNING"
                && let Some(d) = of("delay").and_then(|d| d.parse::<f32>().ok())
            {
                out.put(wire::floats(wire::VALUES, signals + i, crate::out::now(), &[d / 48.0]));
            }
            *l = Last { state, trigger };
        }
    }
}

/// New kernel messages about sound.
pub fn kernel(c: &Config, out: &Out) {
    if c.kernel.is_empty() {
        return;
    }
    let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg") else {
        return out.state("kernel", "its messages can't be read");
    };
    // SAFETY: only a position: after the last message
    unsafe { libc::lseek(std::os::fd::AsRawFd::as_raw_fd(&f), 0, libc::SEEK_END) };
    let mut b = [0u8; 8192];
    while !out.over() {
        match f.read(&mut b) {
            Ok(n) => {
                if let Some((level, text)) = message(&String::from_utf8_lossy(&b[..n])) {
                    let small = text.to_lowercase();
                    if c.kernel.iter().any(|k| small.contains(k.as_str())) {
                        out.event("kernel", level, text);
                    }
                }
            }
            // EPIPE: some were overwritten before they were read
            Err(e) if e.raw_os_error() == Some(libc::EPIPE) => (),
            Err(_) => {
                out.sleep(Duration::from_millis(50));
            }
        }
    }
}

/// `6,339,5140900,-;text\n KEY=value`
fn message(s: &str) -> Option<(&'static str, &str)> {
    let (head, text) = s.split_once(';')?;
    let level = head.split(',').next()?.parse::<u32>().ok()? % 8;
    Some((if level <= 3 { "error" } else if level == 4 { "warning" } else { "info" }, text.lines().next()?))
}

/// The nodes' numbers, for commands.
static IDS: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(vec![]);

pub fn id(node: &str) -> Option<u64> {
    IDS.lock().expect("ok").iter().find(|n| n.0 == node).map(|n| n.1)
}

/// PipeWire's audio nodes and what is connected, whenever something changes.
pub fn graph(c: &Config, out: &Out) {
    while !out.over() {
        if let Err(e) = follow(c, out) {
            out.state("pipewire", format!("{e:#}"));
        }
        out.sleep(Duration::from_secs(1));
    }
}

fn follow(c: &Config, out: &Out) -> Result<()> {
    let mut p = sound::command(c, "pw-dump");
    p.arg("-m").stdin(Stdio::null()).stdout(Stdio::piped());
    let mut child = sound::grouped(&mut p).context("pw-dump")?;
    let r = Stop { r: child.stdout.take().expect("piped"), out };
    let mut all = BTreeMap::new();
    let mut last = Value::Null;
    let mut result = Ok(());
    for v in serde_json::Deserializer::from_reader(BufReader::new(r)).into_iter::<Value>() {
        match v {
            Ok(Value::Array(v)) => {
                v.into_iter().for_each(|o| keep(&mut all, o));
                let nodes = of(&all, "n");
                *IDS.lock().expect("ok") = nodes.iter().map(|n| (n["name"].as_str().unwrap_or("").to_string(), n["id"].as_u64().unwrap_or(0))).collect();
                let g = json!({"nodes": nodes, "links": of(&all, "l")});
                if g != last {
                    out.json(wire::GRAPH, &g);
                    last = g;
                }
            }
            Ok(_) => (),
            Err(e) => {
                result = Err(e).context("pw-dump");
                break;
            }
        }
    }
    sound::end(&mut child);
    if !out.over() {
        result?;
        anyhow::bail!("PipeWire isn't there");
    }
    Ok(())
}

/// Ends when the connection does.
struct Stop<'a> {
    r: std::process::ChildStdout,
    out: &'a Out,
}

impl Read for Stop<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        use std::os::fd::AsRawFd;
        loop {
            if self.out.over() {
                return Ok(0);
            }
            let mut p = libc::pollfd { fd: self.r.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd
            if unsafe { libc::poll(&mut p, 1, 200) } != 0 {
                return self.r.read(b);
            }
        }
    }
}

fn of(all: &BTreeMap<u64, Value>, what: &str) -> Vec<Value> {
    all.values().filter_map(|v| v.get(what)).cloned().collect()
}

/// One object of pw-dump: new, changed, or gone (no info).
fn keep(all: &mut BTreeMap<u64, Value>, o: Value) {
    let Some(id) = o["id"].as_u64() else { return };
    let info = &o["info"];
    if info.is_null() {
        all.remove(&id);
        return;
    }
    let p = &info["props"];
    match o["type"].as_str().unwrap_or("") {
        "PipeWire:Interface:Node" => {
            let class = p["media.class"].as_str().unwrap_or("");
            let name = p["node.name"].as_str().unwrap_or("");
            if !class.contains("Audio") || name.starts_with("audio-scope.") && !name.ends_with(".test") {
                return;
            }
            let v = info["params"]["Props"].as_array().and_then(|a| a.iter().find(|x| x.get("channelVolumes").is_some())).cloned().unwrap_or(Value::Null);
            let whose = ["application.name", "node.description", "node.nick"].iter().find_map(|k| p[*k].as_str()).unwrap_or(name);
            // with a sound card part of the volume may be the card's own; without one all of it is PipeWire's
            let soft = if p["device.id"].is_null() { "channelVolumes" } else { "softVolumes" };
            all.insert(id, json!({"n": {
                "id": id, "name": name, "whose": whose, "class": class, "media": p["media.name"], "state": info["state"],
                "volumes": v["channelVolumes"], "soft": v[soft], "mute": v["mute"],
            }}));
        }
        "PipeWire:Interface:Link" => {
            all.insert(id, json!({"l": [info["output-node-id"], info["input-node-id"], info["state"]]}));
        }
        _ => (),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert_eq!(message("3,1,2,-;amp 5-004c: outputs off: fault 0x1, -5\n SUBSYSTEM=i2c\n"), Some(("error", "amp 5-004c: outputs off: fault 0x1, -5")));
        assert_eq!(message("30,1,2,-;x"), Some(("info", "x")));
        assert_eq!(message("odd"), None);
    }

    #[test]
    fn objects_come_and_go() {
        let mut all = BTreeMap::new();
        keep(&mut all, json!({"id": 5, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {"media.class": "Audio/Sink", "node.name": "a"}, "params": {"Props": [{"volume": 1.0, "channelVolumes": [0.5], "softVolumes": [0.5], "mute": false}]}}}));
        keep(&mut all, json!({"id": 6, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Stream/Input/Audio", "node.name": "audio-scope.mic"}}}));
        let n = of(&all, "n");
        assert_eq!((n.len(), &n[0]["volumes"][0], &n[0]["whose"]), (1, &json!(0.5), &json!("a")));
        keep(&mut all, json!({"id": 5, "info": null}));
        assert!(all.is_empty());
    }
}
