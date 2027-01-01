//! What can be found by itself, as a first `audio-scope.json`: PipeWire's outputs and microphones, the streams, the card's
//! volumes. What can't be found out is left out or said to be unknown.

use std::os::unix::fs::MetadataExt;

use serde_json::{Map, Value, json};

use crate::mixer;

/// The name for the reference marks until somebody writes the right one.
const STOCK: &str = "stock system";

/// The device tree's own name for this phone; on a PC there is none.
pub fn name() -> String {
    let t = std::fs::read_to_string("/proc/device-tree/compatible").unwrap_or_default();
    t.split('\0').next().and_then(|c| c.split_once(',')).map_or("this PC".into(), |c| c.1.to_string())
}

/// How to get to the PipeWire of the user it runs for.
fn run_as() -> Vec<String> {
    // SAFETY: only asks
    let own = unsafe { libc::geteuid() };
    let users = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let of = |uid: u32| users.lines().map(|l| l.split(':').collect::<Vec<_>>()).find(|l| l.get(2).is_some_and(|u| *u == uid.to_string())).map(|l| l[0].to_string());
    let runs: Vec<u32> = std::fs::read_dir("/proc").into_iter().flatten().flatten()
        .filter(|e| std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "pipewire"))
        .filter_map(|e| Some(e.metadata().ok()?.uid())).collect();
    match runs.iter().find(|u| **u != own).and_then(|u| Some((*u, of(*u)?))) {
        Some((uid, name)) if own == 0 && !runs.contains(&0) => ["runuser", "-u", &name, "--", "env", &format!("XDG_RUNTIME_DIR=/run/user/{uid}")].map(String::from).to_vec(),
        _ => vec![],
    }
}

/// A source and where it is on the sound card.
#[derive(Debug)]
struct Source {
    id: String,
    name: String,
    mic: bool,
    node: String,
    channels: Vec<String>,
    card: Option<u32>,
    device: Option<u32>,
}

fn number(v: &Value) -> Option<u32> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok()).map(|n| n as u32)
}

/// `[ FL, FR ]` or `FL,FR`
fn channels(p: &Value) -> Vec<String> {
    let v: Vec<String> = p["audio.position"].as_str().unwrap_or("").split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
        .map(|w| match w { "FL" => "left", "FR" => "right", "MONO" => "mono", w => w }.to_string()).collect();
    match v.len() {
        1..=8 => v,
        _ => (1..=number(&p["audio.channels"]).unwrap_or(2).clamp(1, 8)).map(|n| n.to_string()).collect(),
    }
}

fn sources(dump: &Value) -> Vec<Source> {
    let nodes: Vec<&Value> = dump.as_array().into_iter().flatten().map(|o| &o["info"]["props"]).filter(|p| matches!(p["media.class"].as_str(), Some("Audio/Sink" | "Audio/Source"))).collect();
    // those of a device; made-up ones only if there is nothing else
    let real = nodes.iter().any(|p| !p["device.id"].is_null());
    let mut all: Vec<Source> = vec![];
    for p in nodes.into_iter().filter(|p| !real || !p["device.id"].is_null()) {
        let Some(node) = p["node.name"].as_str() else { continue };
        let mic = p["media.class"] == "Audio/Source";
        // a use case's device: alsa_output.platform-sound.HiFi__Speaker__sink
        let ucm = node.split("__").nth(1).map(str::to_lowercase);
        let n = all.iter().filter(|s| s.mic == mic).count() + 1;
        let mut id = ucm.unwrap_or_else(|| format!("{}{n}", if mic { "mic" } else { "output" }));
        if all.iter().any(|s| s.id == id) {
            id = format!("{id}-{}", all.len() + 1);
        }
        all.push(Source {
            id, mic, node: node.into(), channels: channels(p),
            name: ["node.description", "node.nick"].iter().find_map(|k| p[*k].as_str()).unwrap_or(node).into(),
            card: number(&p["alsa.card"]).or_else(|| number(&p["api.alsa.pcm.card"])), device: number(&p["alsa.device"]),
        });
    }
    all
}

/// Whose volume this is, if its name says so or there is only one it can be.
fn owner<'a>(control: &str, card: u32, all: &'a [Source]) -> Option<&'a str> {
    let c = control.to_lowercase();
    let on: Vec<&Source> = all.iter().filter(|s| s.card == Some(card)).collect();
    if let Some(s) = on.iter().find(|s| !s.id.ends_with(|c: char| c.is_ascii_digit()) && c.contains(&s.id)) {
        return Some(&s.id);
    }
    let has = |words: &[&str]| words.iter().any(|w| c.contains(w));
    let mic = has(&["capture", "mic", "adc"]);
    if !mic && !has(&["playback", "master", "speaker", "headphone"]) {
        return None;
    }
    let mut of = on.into_iter().filter(|s| s.mic == mic);
    of.next().filter(|_| of.next().is_none()).map(|s| s.id.as_str())
}

/// The streams of one card: card, device, capture, its name.
fn pcms(card: u32) -> Vec<(u32, bool, String)> {
    let mut v: Vec<_> = std::fs::read_dir(format!("/proc/asound/card{card}")).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().into_string().ok()?;
        let n = n.strip_prefix("pcm")?;
        let capture = n.ends_with('c');
        let id = std::fs::read_to_string(e.path().join("info")).unwrap_or_default().lines().find_map(|l| l.strip_prefix("id: ").map(|l| l.trim().to_string())).unwrap_or_default();
        Some((n[..n.len() - 1].parse().ok()?, capture, id))
    }).collect();
    v.sort();
    v
}

pub fn describe(name: &str) -> Value {
    let run_as = run_as();
    let mut words = run_as.iter().map(String::as_str).chain(["pw-dump"]);
    let dump = std::process::Command::new(words.next().expect("at least one")).args(words).stderr(std::process::Stdio::null()).output().ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or(Value::Null);
    let cards: Vec<u32> = (0..32).filter(|c| std::path::Path::new(&format!("/proc/asound/card{c}")).exists()).collect();
    let volumes = cards.iter().flat_map(|c| mixer::volumes(*c).unwrap_or_default().into_iter().map(|f| (*c, f))).collect();
    let pcms = cards.iter().flat_map(|c| pcms(*c).into_iter().map(|(d, capture, id)| (*c, d, capture, id))).collect();
    assemble(name, run_as, &sources(&dump), cards.first().copied().unwrap_or(0), volumes, pcms)
}

/// For people to edit: one line for each thing in a list.
pub fn text(v: &Value) -> String {
    let lines = v.as_object().into_iter().flatten().map(|(k, v)| match v.as_array() {
        Some(a) if a.iter().any(Value::is_object) => format!("  {}: [\n{}\n  ]", json!(k), a.iter().map(|x| format!("    {x}")).collect::<Vec<_>>().join(",\n")),
        _ => format!("  {}: {v}", json!(k)),
    });
    format!("{{\n{}\n}}", lines.collect::<Vec<_>>().join(",\n"))
}

fn assemble(name: &str, run_as: Vec<String>, all: &[Source], card: u32, volumes: Vec<(u32, mixer::Found)>, pcms: Vec<(u32, u32, bool, String)>) -> Value {
    let unknown = json!([{"name": STOCK, "source": "unknown"}]);
    let mut v = json!({"name": name, "reference": STOCK});
    if !run_as.is_empty() {
        v["run_as"] = json!(run_as);
    }
    v["sources"] = all.iter().map(|s| json!({"id": s.id, "name": s.name, "kind": if s.mic { "mic" } else { "output" }, "node": s.node, "channels": s.channels, "marks": unknown})).collect();
    v["card"] = json!(card);
    let mut labels: Vec<(String, Option<&str>)> = vec![];
    v["controls"] = volumes.into_iter().map(|(n, f)| {
        let of = owner(&f.name, n, all);
        // two cards can have the same name
        let label = if labels.contains(&(f.name.clone(), of)) { format!("{}, card {n}", f.name) } else { f.name.clone() };
        labels.push((label.clone(), of));
        let mut c = Map::new();
        c.insert("name".into(), json!(f.name));
        c.insert("label".into(), json!(label));
        if let Some(of) = of {
            c.insert("of".into(), json!(of));
        }
        if n != card {
            c.insert("card".into(), json!(n));
        }
        c.insert("unit".into(), json!(f.unit));
        if f.unit == "dB" {
            c.insert("step".into(), json!(f.step));
            c.insert("add".into(), json!(f.add));
        }
        c.insert("range".into(), json!(f.range));
        c.insert("marks".into(), unknown.clone());
        Value::Object(c)
    }).collect();
    v["pcms"] = pcms.into_iter().map(|(c, d, capture, id)| {
        let path = format!("/proc/asound/card{c}/pcm{d}{}/sub0/status", if capture { 'c' } else { 'p' });
        match all.iter().find(|s| s.mic == capture && s.card == Some(c) && s.device == Some(d)) {
            Some(s) => json!({"path": path, "name": s.name, "of": s.id}),
            None => json!({"path": path, "name": format!("{} hw:{c},{d} {id}", if capture { "Capture" } else { "Playback" }).trim_end()}),
        }
    }).collect();
    v["kernel"] = json!(["snd", "asoc", "alsa", "xrun", "underrun", "overrun"]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn a_phone_nobody_described() {
        let node = |class: &str, name: &str, device: u32, text: &str| json!({"info": {"props": {"media.class": class, "node.name": name, "node.description": text, "device.id": 40, "api.alsa.pcm.card": 0, "alsa.device": device, "audio.position": "[ FL, FR ]"}}});
        let dump = json!([
            node("Audio/Sink", "alsa_output.platform-sound.HiFi__Speaker__sink", 0, "Speaker"), node("Audio/Sink", "alsa_output.platform-sound.HiFi__Earpiece__sink", 2, "Earpiece"),
            node("Audio/Source", "alsa_input.platform-sound.HiFi__Mic__source", 3, "Microphone"), {"info": {"props": {"media.class": "Audio/Sink", "node.name": "made up"}}}, {"id": 1, "info": null}
        ]);
        let all = sources(&dump);
        assert_eq!(all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["speaker", "earpiece", "mic"]);
        let found = |name: &str| (0, mixer::Found { name: name.into(), unit: "steps", step: 1.0, add: 0.0, range: [0.0, 20.0] });
        let v = assemble("new", vec!["env".into()], &all, 0, vec![found("Speaker Volume"), found("ADC1 Volume"), found("PCM Playback Volume"), found("RX1 Volume")],
            vec![(0, 0, false, "A".into()), (0, 3, true, "B".into()), (0, 7, false, "C".into())]);
        assert_eq!((&v["controls"][0]["of"], &v["controls"][1]["of"]), (&json!("speaker"), &json!("mic")));
        assert!(v["controls"][2]["of"].is_null() && v["controls"][3]["of"].is_null(), "not guessed");
        assert!(v["controls"][0]["marks"][0]["value"].is_null());
        assert_eq!((&v["pcms"][1]["of"], &v["pcms"][2]["name"]), (&json!("mic"), &json!("Playback hw:0,7 C")));
        assert!(text(&v).lines().count() < 30);
        let c = Config::read(&text(&v)).unwrap();
        assert_eq!((c.sources.len(), c.sources[0].channels.len(), c.reference.as_deref()), (3, 2, Some(STOCK)));
        // nothing there at all
        Config::read(&assemble("bare", vec![], &sources(&Value::Null), 0, vec![], vec![]).to_string()).unwrap();
    }

    #[test]
    fn this_computer() {
        Config::read(&describe("x").to_string()).unwrap();
    }
}
