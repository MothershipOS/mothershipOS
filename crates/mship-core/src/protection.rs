//! What protects each speaker in the phone (mship.audio 1.1, docs/contracts/mship.audio-1.md "Protection").
//!
//! A phone's `/etc/mothership/audio.json` names, for every transducer in the phone (loudspeaker, earpiece, and what only the
//! host drives, as an ultrasound emitter), what keeps it from being overdriven, where the running system says that this
//! works, and the evidence. There is no default: an output without a complete answer doesn't parse ([`Audio::parse`]) and
//! isn't offered, and one whose answer isn't true right now ([`Protection::live`]) gets no sound. The build checks the same file
//! against the port's sources (yocto/meta-mothership/lib/mothership/protection.py); both are tested with
//! `tests/protection-cases.json`.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CONF: &str = "/etc/mothership/audio.json";
/// Outputs with a transducer in the phone.
pub const INTERNAL: &[&str] = &["speaker", "earpiece"];
/// Outputs through a plug: what is behind it protects itself.
pub const EXTERNAL: &[&str] = &["headphones"];
pub const INPUTS: &[&str] = &["mic", "headset_mic"];

/// What keeps a transducer in the phone from being overdriven. A new kind is a change of the contract.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Protection {
    /// The amplifier's own DSP, from the current and voltage it measures.
    SmartAmp { state: String, gate: Patch, evidence: Evidence },
    /// A module in the audio DSP, from the amplifier's current and voltage.
    AudioDsp { state: String, gate: Patch, evidence: Evidence },
    /// The path can't drive the part beyond what it stands. `limits`: ALSA control -> the highest value the kernel may offer.
    FixedLimit { limits: BTreeMap<String, i64>, gate: Gate, evidence: Evidence },
    /// Nothing does: the output isn't offered, and no program finds it.
    None { why: String },
}

/// The kernel's part, which holds for every program and without mship-audio.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    /// a file of the port's kernel/patches or kernel/drivers
    pub patch: String,
    /// the kernel option that builds it
    pub option: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Gate {
    Kernel(Patch),
    Hardware(Hardware),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hardware {
    /// why no register setting drives it harder
    pub hardware: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub basis: Basis,
    /// a file of the port and a heading in it: docs/audio.md#speaker-protection
    pub doc: String,
    /// written: what isn't proven yet; vendor: which limit of the maker's; measured: what, and when
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// written and tested without the phone; not proven on it
    Written,
    /// the maker drives the same part with the same limit
    Vendor,
    /// measured on this phone
    Measured,
}

/// Whether a protection works right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// it doesn't, or nothing says that it does: no sound
    Off,
    /// loaded, nothing plays
    Ready,
    /// it protects what plays now. A fixed limit always does
    Active,
}

/// The sound cards' controls.
pub trait Controls {
    /// an enumerated control's present item
    fn item(&self, name: &str) -> Result<String, String>;
    /// the highest value the kernel lets a program set
    fn highest(&self, name: &str) -> Result<i64, String>;
}

impl Protection {
    pub fn kind(&self) -> &'static str {
        match self {
            Protection::SmartAmp { .. } => "smart_amp",
            Protection::AudioDsp { .. } => "audio_dsp",
            Protection::FixedLimit { .. } => "fixed_limit",
            Protection::None { .. } => "none",
        }
    }

    pub fn evidence(&self) -> Option<&Evidence> {
        match self {
            Protection::SmartAmp { evidence, .. } | Protection::AudioDsp { evidence, .. } | Protection::FixedLimit { evidence, .. } => Some(evidence),
            Protection::None { .. } => None,
        }
    }

    /// Asks the running kernel. Whatever can't be read is [`State::Off`], with the reason.
    pub fn live(&self, c: &dyn Controls) -> (State, String) {
        let off = |why: String| (State::Off, why);
        match self {
            Protection::SmartAmp { state, .. } | Protection::AudioDsp { state, .. } => match c.item(state).as_deref() {
                Ok("Active") => (State::Active, String::new()),
                Ok("Ready") => (State::Ready, String::new()),
                Ok("Off") => off(format!("its protection doesn't run (\"{state}\" is Off)")),
                Ok(s) => off(format!("\"{state}\" says {s:?}, which isn't Off, Ready or Active")),
                Err(e) => off(format!("nothing says that its protection runs: {e}")),
            },
            Protection::FixedLimit { limits, .. } => {
                for (name, most) in limits {
                    match c.highest(name) {
                        Ok(v) if v <= *most => {}
                        Ok(v) => return off(format!("its limit isn't in force: \"{name}\" goes up to {v}, not {most}")),
                        Err(e) => return off(format!("nothing says that its limit is in force: {e}")),
                    }
                }
                (State::Active, String::new())
            }
            Protection::None { why } => off(format!("nothing protects it: {why}")),
        }
    }

    /// What the types can't say. `host_only`: no VM and no app plays there.
    fn check(&self, host_only: bool) -> Result<(), String> {
        let (words, patch): (Vec<&String>, Option<&Patch>) = match self {
            Protection::SmartAmp { state, gate, .. } | Protection::AudioDsp { state, gate, .. } => (vec![state], Some(gate)),
            Protection::FixedLimit { limits, gate, evidence } => {
                if limits.is_empty() {
                    return Err("fixed_limit without limits".into());
                }
                if evidence.basis == Basis::Written && !host_only {
                    return Err("a fixed limit needs evidence of basis vendor or measured: nothing watches it while it plays".into());
                }
                match gate {
                    Gate::Kernel(p) => (limits.keys().collect(), Some(p)),
                    Gate::Hardware(h) => (limits.keys().chain([&h.hardware]).collect(), None),
                }
            }
            Protection::None { why } => (vec![why], None),
        };
        let more = patch.into_iter().flat_map(|p| [&p.patch, &p.option]).chain(self.evidence().into_iter().flat_map(|e| [&e.doc, &e.note]));
        words.into_iter().chain(more).try_for_each(|w| said(w))
    }
}

/// A text somebody wrote, not a gap or the template's.
fn said(s: &str) -> Result<(), String> {
    if s.trim().is_empty() || s.contains("TODO") { Err(format!("not filled in: {s:?}")) } else { Ok(()) }
}

/// One node name, or several: the first that exists.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum Nodes {
    One(String),
    Several(Vec<String>),
}

impl Nodes {
    fn names(self) -> Result<Vec<String>, String> {
        let v = match self {
            Nodes::One(s) => vec![s],
            Nodes::Several(v) => v,
        };
        if v.is_empty() {
            return Err("no node".into());
        }
        v.iter().try_for_each(|n| said(n))?;
        Ok(v)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Internal {
    node: Option<Nodes>,
    protection: Protection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct External {
    node: Nodes,
    #[serde(rename = "protection")]
    _protection: Outside,
}

/// The only answer for an output with a plug, and one that a transducer in the phone can't give.
#[derive(Deserialize)]
enum Outside {
    #[serde(rename = "external")]
    External,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    /// the ALSA device its program opens
    pcm: String,
    protection: Protection,
}

/// A transducer in the phone and what protects it. Only parsing makes one.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// PipeWire nodes, or the one ALSA device of a host-only transducer; empty with [`Protection::None`]
    nodes: Vec<String>,
    protection: Protection,
}

impl Output {
    pub fn nodes(&self) -> &[String] {
        &self.nodes
    }
    pub fn protection(&self) -> &Protection {
        &self.protection
    }
}

/// The speech path of phone calls, between the modem and the audio DSP: a PCM that holds it open and carries no speech, and
/// its controls. They go back to silent and mute by themselves when it ends.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    /// the PCM's name on the sound card
    pub pcm: String,
    pub output: VoiceOutput,
    pub volume: VoiceVolume,
    /// 1: the microphone is heard, 0: silence
    pub mic: String,
    /// says Active while speech runs
    pub state: String,
}

/// An enumerated control and its item for each output the path reaches.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceOutput {
    pub control: String,
    pub earpiece: Option<String>,
    pub speaker: Option<String>,
    pub headset: Option<String>,
}

/// A control, and for each output the path reaches its values from the lowest call volume to the highest: the phone's own steps.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceVolume {
    pub control: String,
    pub earpiece: Option<Vec<i64>>,
    pub speaker: Option<Vec<i64>>,
    pub headset: Option<Vec<i64>>,
}

/// The step nearest to `volume` (0 to 100). The lowest isn't silence.
pub fn voice_step(steps: &[i64], volume: u8) -> Option<i64> {
    let last = steps.len().checked_sub(1)?;
    Some(steps[(last * volume.min(100) as usize + 50) / 100])
}

fn voice(v: &Value) -> Result<Voice, String> {
    let v: Voice = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    let o = &v.output;
    let items: Vec<&String> = [&o.earpiece, &o.speaker, &o.headset].into_iter().flatten().collect();
    if items.is_empty() {
        return Err("it reaches no output".into());
    }
    [&v.pcm, &o.control, &v.volume.control, &v.mic, &v.state].into_iter().chain(items).try_for_each(|w| said(w))?;
    for (name, item, steps) in [("earpiece", &o.earpiece, &v.volume.earpiece), ("speaker", &o.speaker, &v.volume.speaker), ("headset", &o.headset, &v.volume.headset)] {
        let rises = |s: &Vec<i64>| s.len() > 1 && s[0] >= 0 && s.windows(2).all(|w| w[0] < w[1]);
        if item.is_some() != steps.is_some() || steps.as_ref().is_some_and(|s| !rises(s)) {
            return Err(format!("volume: expected {name} [lowest, ..., highest] for each output it reaches, and no other"));
        }
    }
    Ok(v)
}

/// audio.json. An entry that is wrong takes only its own output away.
#[derive(Debug, Clone, Default)]
pub struct Audio {
    internal: BTreeMap<String, Result<Output, String>>,
    host_only: BTreeMap<String, Result<Output, String>>,
    /// outputs with a plug, and inputs
    other: BTreeMap<String, Result<Vec<String>, String>>,
    voice: Option<Result<Voice, String>>,
    /// keys that aren't in the contract
    pub unknown: Vec<String>,
    /// the file is missing or isn't JSON
    pub broken: Option<String>,
}

fn internal(v: &Value) -> Result<Output, String> {
    let Internal { node, protection } = entry(v)?;
    protection.check(false)?;
    let nodes = match (node, &protection) {
        (None, Protection::None { .. }) => vec![],
        (Some(_), Protection::None { .. }) => return Err("protection none and a node: an output nothing protects has none".into()),
        (None, _) => return Err("no node".into()),
        (Some(n), _) => n.names()?,
    };
    Ok(Output { nodes, protection })
}

fn host(v: &Value) -> Result<Output, String> {
    let Host { pcm, protection } = entry(v)?;
    said(&pcm)?;
    protection.check(true)?;
    if matches!(protection, Protection::None { .. }) {
        return Err("protection none: then no program may play there, and it has no entry".into());
    }
    Ok(Output { nodes: vec![pcm], protection })
}

fn entry<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T, String> {
    if !v.is_object() || v["protection"].is_null() {
        return Err("it doesn't say what protects it (\"protection\")".into());
    }
    serde_json::from_value(v.clone()).map_err(|e| e.to_string())
}

impl Audio {
    pub fn load() -> Self {
        match std::fs::read_to_string(CONF) {
            Ok(t) => Self::parse(&t),
            Err(e) => Self { broken: Some(format!("{CONF}: {e}")), ..Self::default() },
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut a = Self::default();
        let v: BTreeMap<String, Value> = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                a.broken = Some(format!("{CONF}: {e}"));
                return a;
            }
        };
        for (k, v) in &v {
            match k.as_str() {
                "_doc" => {}
                "voice" => a.voice = Some(voice(v)),
                "host_only" => match v.as_object() {
                    Some(m) => a.host_only = m.iter().map(|(k, v)| (k.clone(), host(v))).collect(),
                    None => a.unknown.push(k.clone()),
                },
                x if INTERNAL.contains(&x) => {
                    a.internal.insert(k.clone(), internal(v));
                }
                x if EXTERNAL.contains(&x) => {
                    a.other.insert(k.clone(), entry::<External>(v).and_then(|e| e.node.names()));
                }
                x if INPUTS.contains(&x) => {
                    a.other.insert(k.clone(), serde_json::from_value::<Nodes>(v.clone()).map_err(|e| e.to_string()).and_then(Nodes::names));
                }
                _ => a.unknown.push(k.clone()),
            }
        }
        a
    }

    /// An output in the phone. None: audio.json doesn't name it. Err: it does, wrongly.
    pub fn internal(&self, key: &str) -> Option<Result<&Output, &str>> {
        self.internal.get(key).map(|r| r.as_ref().map_err(String::as_str))
    }

    /// The speech path of calls. Err: why there is none.
    pub fn voice(&self) -> Result<&Voice, String> {
        match &self.voice {
            None => Err("this phone has no speech path for calls".into()),
            Some(r) => r.as_ref().map_err(|e| format!("{CONF}: voice: {e}")),
        }
    }

    /// A transducer only the host's own programs drive: they ask here before each start.
    pub fn host_only(&self, name: &str) -> Result<&Output, String> {
        match self.host_only.get(name) {
            None => Err(format!("{CONF} doesn't say what protects the {name} (host_only)")),
            Some(r) => r.as_ref().map_err(|e| format!("{CONF}: host_only {name}: {e}")),
        }
    }

    /// The PipeWire nodes of `key`; empty: the phone doesn't offer it.
    pub fn nodes(&self, key: &str) -> &[String] {
        match (self.internal.get(key), self.other.get(key)) {
            (Some(Ok(o)), _) => &o.nodes,
            (_, Some(Ok(n))) => n,
            _ => &[],
        }
    }

    /// Why `key` isn't offered. None: it is.
    pub fn refused(&self, key: &str) -> Option<String> {
        let at = |e: &str| Some(format!("{CONF}: {key}: {e}"));
        match (self.internal.get(key), self.other.get(key), &self.broken) {
            (_, _, Some(b)) => Some(b.clone()),
            (Some(Ok(Output { protection: Protection::None { why }, .. })), ..) => Some(format!("nothing protects it: {why}")),
            (Some(Ok(_)), ..) | (_, Some(Ok(_)), _) => None,
            (Some(Err(e)), ..) | (_, Some(Err(e)), _) => at(e),
            (None, None, _) => at("not named: this phone doesn't offer it"),
        }
    }

    /// Everything that is wrong with the file.
    pub fn mistakes(&self) -> Vec<String> {
        let bad = |k: &String, e: Option<&String>| e.map(|e| format!("{k}: {e}"));
        let mut v: Vec<String> = self.broken.iter().cloned().collect();
        v.extend(self.unknown.iter().map(|k| format!("{k}: not in the contract")));
        v.extend(self.internal.iter().filter_map(|(k, r)| bad(k, r.as_ref().err())));
        v.extend(self.host_only.iter().filter_map(|(k, r)| bad(&format!("host_only {k}"), r.as_ref().err())));
        v.extend(self.other.iter().filter_map(|(k, r)| bad(k, r.as_ref().err())));
        v.extend(self.voice.iter().filter_map(|r| bad(&"voice".into(), r.as_ref().err())));
        v
    }
}

// ---------------------------------------------------------------- ALSA

/// The controls of every sound card, read from the kernel. Of several cards with the same control the worst answer counts.
pub struct Cards;

const NAME: usize = 16;
const UNION: usize = 80; // snd_ctl_elem_info.value
const VALUE: usize = 72; // snd_ctl_elem_value.value
const fn iowr(nr: u8, size: usize) -> libc::c_ulong {
    (3 << 30) | ((size as libc::c_ulong) << 16) | ((b'U' as libc::c_ulong) << 8) | nr as libc::c_ulong
}

/// A mixer control's snd_ctl_elem_info (272 bytes) or snd_ctl_elem_value (1224), its id filled in.
fn element<const N: usize>(name: &str) -> [u64; N] {
    let mut b = [0u64; N];
    let raw = bytes(&mut b);
    raw[4..8].copy_from_slice(&2u32.to_ne_bytes()); // iface: mixer
    let n = name.len().min(43);
    raw[NAME..NAME + n].copy_from_slice(&name.as_bytes()[..n]);
    b
}

fn bytes(b: &mut [u64]) -> &mut [u8] {
    // SAFETY: any byte of a u64 is a valid u8, and the length is the slice's
    unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr().cast(), b.len() * 8) }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn ask(f: &std::fs::File, nr: u8, b: &mut [u64]) -> std::io::Result<()> {
    // SAFETY: the buffer has the size the request number names
    if unsafe { libc::ioctl(f.as_raw_fd(), iowr(nr, b.len() * 8) as _, b.as_mut_ptr()) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

fn info(f: &std::fs::File, name: &str, item: u32) -> std::io::Result<[u64; 34]> {
    let mut b = element::<34>(name);
    bytes(&mut b)[UNION + 4..UNION + 8].copy_from_slice(&item.to_ne_bytes());
    ask(f, 0x11, &mut b)?;
    Ok(b)
}

fn item(f: &std::fs::File, name: &str) -> std::io::Result<Result<String, String>> {
    let mut i = info(f, name, 0)?;
    if u32_at(bytes(&mut i), 64) != 3 {
        return Ok(Err(format!("the control {name:?} isn't a list of states")));
    }
    let mut v = element::<153>(name);
    ask(f, 0x12, &mut v)?;
    let mut i = info(f, name, u32_at(bytes(&mut v), VALUE))?;
    let text = &bytes(&mut i)[UNION + 8..UNION + 72];
    Ok(Ok(String::from_utf8_lossy(text.split(|b| *b == 0).next().unwrap_or_default()).into_owned()))
}

fn highest(f: &std::fs::File, name: &str) -> std::io::Result<Result<i64, String>> {
    let mut i = info(f, name, 0)?;
    if u32_at(bytes(&mut i), 64) != 2 {
        return Ok(Err(format!("the control {name:?} isn't a number")));
    }
    Ok(Ok(i[UNION / 8 + 1] as i64))
}

/// `read` on each card that has the control.
fn each<T>(name: &str, read: impl Fn(&std::fs::File, &str) -> std::io::Result<Result<T, String>>) -> Result<Vec<T>, String> {
    if name.len() > 43 {
        return Err(format!("{name:?}: no control has such a long name"));
    }
    let (mut out, mut cards) = (vec![], 0);
    for e in std::fs::read_dir("/dev/snd").into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("controlC")) {
        cards += 1;
        let f = std::fs::File::open(e.path()).map_err(|x| format!("{}: {x}", e.path().display()))?;
        match read(&f, name) {
            Ok(v) => out.push(v?),
            Err(x) if x.raw_os_error() == Some(libc::ENOENT) => {}
            Err(x) => return Err(format!("the control {name:?}: {x}")),
        }
    }
    match (cards, out.is_empty()) {
        (0, _) => Err("there is no sound card".into()),
        (_, true) => Err(format!("no sound card has the control {name:?}")),
        _ => Ok(out),
    }
}

/// Set a number or a switch.
pub fn set(name: &str, value: i64) -> Result<(), String> {
    each(name, |f, name| {
        let mut v = element::<153>(name);
        v[VALUE / 8] = value as u64;
        ask(f, 0x13, &mut v).map(Ok)
    }).map(|_| ())
}

/// Set an enumerated control to one of its items.
pub fn choose(name: &str, want: &str) -> Result<(), String> {
    each(name, |f, name| {
        let mut i = info(f, name, 0)?;
        let (kind, items) = (u32_at(bytes(&mut i), 64), u32_at(bytes(&mut i), UNION));
        for n in 0..if kind == 3 { items } else { 0 } {
            let mut i = info(f, name, n)?;
            let text = &bytes(&mut i)[UNION + 8..UNION + 72];
            if text.split(|b| *b == 0).next() == Some(want.as_bytes()) {
                let mut v = element::<153>(name);
                bytes(&mut v)[VALUE..VALUE + 4].copy_from_slice(&n.to_ne_bytes());
                return ask(f, 0x13, &mut v).map(Ok);
            }
        }
        Ok(Err(format!("the control {name:?} has no {want:?}")))
    }).map(|_| ())
}

impl Controls for Cards {
    fn item(&self, name: &str) -> Result<String, String> {
        let all = each(name, item)?;
        let worst = |s: &String| match s.as_str() { "Active" => 2, "Ready" => 1, _ => 0 };
        all.into_iter().min_by_key(worst).ok_or_else(|| "no answer".into())
    }

    fn highest(&self, name: &str) -> Result<i64, String> {
        each(name, highest)?.into_iter().max().ok_or_else(|| "no answer".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// (what "Speaker Protection" says, how far "Ear" goes)
    struct Fake(Result<&'static str, &'static str>, Option<i64>);
    impl Controls for Fake {
        fn item(&self, _: &str) -> Result<String, String> {
            self.0.map(String::from).map_err(String::from)
        }
        fn highest(&self, _: &str) -> Result<i64, String> {
            self.1.ok_or_else(|| "no such control".into())
        }
    }

    /// The cases the build's check runs too: a phone that forgets each piece in turn.
    #[test]
    fn a_phone_that_forgets_something() {
        let cases: Value = serde_json::from_str(include_str!("../tests/protection-cases.json")).unwrap();
        let good = &cases["good"];
        assert_eq!(Audio::parse(&good.to_string()).mistakes(), Vec::<String>::new());
        let mut n = 0;
        for c in cases["forgets"].as_array().unwrap() {
            let mut v = good.clone();
            for (at, new) in c["change"].as_object().unwrap() {
                let (parent, key) = at.rsplit_once('/').unwrap();
                let o = v.pointer_mut(parent).unwrap().as_object_mut().unwrap();
                if new.is_null() { o.remove(key).unwrap(); } else { o.insert(key.into(), new.clone()); }
            }
            let a = Audio::parse(&v.to_string());
            let (key, word) = (c["output"].as_str().unwrap(), c["says"].as_str().unwrap());
            let m = a.mistakes();
            assert!(m.len() == 1 && m[0].contains(word), "{c}: {m:?}");
            // nothing to play into, and the others stay
            assert!(a.nodes(key).is_empty() && a.host_only(key).is_err(), "{c}");
            for k in ["speaker", "earpiece", "headphones"].iter().filter(|k| **k != key) {
                assert_eq!(a.refused(k), None, "{c}: {k}");
            }
            n += 1;
        }
        assert!(n > 20);
    }

    #[test]
    fn a_speech_path() {
        let good = json!({"pcm": "P", "output": {"control": "O", "earpiece": "L"}, "volume": {"control": "V", "earpiece": [11, 15, 20]}, "mic": "M", "state": "S"});
        let of = |v: &Value| Audio::parse(&json!({"voice": v}).to_string());
        assert_eq!(of(&good).voice().unwrap().output.earpiece.as_deref(), Some("L"));
        assert!(Audio::default().voice().is_err());
        for (at, new, says) in [("/pcm", Value::Null, "pcm"), ("/mic", json!("TODO"), "filled"), ("/output/earpiece", Value::Null, "no output"),
                                ("/volume/earpiece", json!([20, 11]), "volume"), ("/volume/earpiece", json!([20]), "volume"), ("/volume/earpiece", json!([-1, 3]), "volume"),
                                ("/volume/earpiece", Value::Null, "volume"), ("/volume/speaker", json!([1, 2]), "volume"), ("/more", json!(1), "unknown field")] {
            let mut v = good.clone();
            let (parent, key) = at.rsplit_once('/').unwrap();
            let o = v.pointer_mut(parent).unwrap().as_object_mut().unwrap();
            if new.is_null() { o.remove(key); } else { o.insert(key.into(), new); }
            let m = of(&v).mistakes();
            assert!(of(&v).voice().is_err() && m.len() == 1 && m[0].contains(says), "{at}: {m:?}");
        }
    }

    #[test]
    fn a_call_volume_is_the_nearest_step() {
        let steps: Vec<i64> = (0..11).map(|n| 30 + 3 * n).collect();
        for (v, want) in [(0, 30), (4, 30), (5, 33), (20, 36), (40, 42), (60, 48), (80, 54), (94, 57), (95, 60), (100, 60), (255, 60)] {
            assert_eq!(voice_step(&steps, v), Some(want), "{v}");
        }
        assert_eq!(voice_step(&[], 50), None);
        // the 11 steps of Android's call volume (pixelOS_17_VM/tests/call-volume) are a phone's 11 levels, one by one
        let android = [1, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
        let port = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../devices/polaris/rootfs/etc/mothership/audio.json");
        let Ok(port) = std::fs::read_to_string(&port) else {
            return println!("NOT TRIED: polaris' call volumes, {} isn't there (git submodule update --init)", port.display());
        };
        let v: Value = serde_json::from_str(&port).unwrap();
        for out in ["earpiece", "speaker"] {
            let steps: Vec<i64> = serde_json::from_value(v["voice"]["volume"][out].clone()).unwrap();
            assert_eq!(android.map(|a| voice_step(&steps, a).unwrap()).to_vec(), steps, "{out}");
        }
    }

    /// The ports in this tree, and the template for a new one.
    #[test]
    fn the_ports_say_it() {
        let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for d in std::fs::read_dir(top.join("devices")).into_iter().flatten().flatten() {
            let Ok(t) = std::fs::read_to_string(d.path().join("rootfs/etc/mothership/audio.json")) else { continue };
            assert_eq!(Audio::parse(&t).mistakes(), Vec::<String>::new(), "{}", d.path().display());
        }
        let t = Audio::parse(&std::fs::read_to_string(top.join("docs/audio.json.example")).unwrap());
        assert_eq!(t.mistakes().len(), 3, "{:?}", t.mistakes()); // speaker, earpiece, headphones
        assert!(INTERNAL.iter().chain(EXTERNAL).all(|k| t.nodes(k).is_empty()));
    }

    #[test]
    fn nothing_said_is_no_sound() {
        for t in ["", "[]", "{,}"] {
            let a = Audio::parse(t);
            assert!(a.broken.is_some() && a.refused("speaker").is_some() && a.nodes("speaker").is_empty());
        }
        assert!(Audio::parse("{}").refused("speaker").unwrap().contains("not named"));
        let a = Audio::parse(&json!({"speaker": "alsa_output.x"}).to_string()); // as before 1.1
        assert!(a.nodes("speaker").is_empty() && a.refused("speaker").unwrap().contains("what protects it"));
        let a = Audio::parse(&json!({"earpiece": {"protection": {"kind": "none", "why": "not looked at"}}}).to_string());
        assert_eq!((a.mistakes().len(), a.refused("earpiece").as_deref()), (0, Some("nothing protects it: not looked at")));
    }

    #[test]
    fn only_a_clear_yes_counts() {
        let cases: Value = serde_json::from_str(include_str!("../tests/protection-cases.json")).unwrap();
        let a = Audio::parse(&cases["good"].to_string());
        let live = |k: &str, f: Fake| a.internal(k).unwrap().unwrap().protection().live(&f).0;
        assert_eq!(live("speaker", Fake(Ok("Active"), None)), State::Active);
        assert_eq!(live("speaker", Fake(Ok("Ready"), None)), State::Ready);
        for bad in [Ok("Off"), Ok("On"), Ok(""), Ok("active"), Err("no sound card has it")] {
            assert_eq!(live("speaker", Fake(bad, Some(0))), State::Off, "{bad:?}");
        }
        assert_eq!(live("earpiece", Fake(Err(""), Some(16))), State::Active);
        assert_eq!(live("earpiece", Fake(Err(""), Some(12))), State::Active);
        assert_eq!(live("earpiece", Fake(Ok("Active"), Some(17))), State::Off);
        assert_eq!(live("earpiece", Fake(Ok("Active"), None)), State::Off);
    }

    #[test]
    fn the_kernels_structures() {
        // include/uapi/sound/asound.h on a 64-bit machine: SNDRV_CTL_IOCTL_ELEM_INFO, _ELEM_READ
        assert_eq!((iowr(0x11, 272), iowr(0x12, 1224)), (0xc110_5511, 0xc4c8_5512));
        assert_eq!((std::mem::size_of_val(&element::<34>("x")), std::mem::size_of_val(&element::<153>("x"))), (272, 1224));
        assert!(Cards.item("no such control").is_err() && Cards.highest("no such control").is_err());
    }
}
