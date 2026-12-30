//! A simulated phone and guest for the audio cases, with faults to inject: every case must go red on its fault.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use mship_core::protection::{Controls, State};
use serde_json::{Value, json};

use super::rig::{Hw, Rig, Take};
use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    Healthy,
    /// lent, linked to nothing
    Dead,
    WrongOutput,
    AlsoOther,
    Swapped,
    Mixed,
    LeftOnly,
    /// 44.1 kHz data played as 48 kHz
    Pitch,
    Gaps,
    CardStopped,
    Underruns,
    Slow,
    /// the release takes effect 400 ms late
    LateRelease,
    /// a stream already playing at the handover stays silent
    NotRunning,
    /// heard and hearing without the handle
    AlwaysOpen,
    MicSilent,
    MicSwapped,
    MicDead,
    MicNoise,
    JackStuck,
    JackAlways,
    FivePcms,
    /// polaris: the handles, no sound card, no audio.json
    NoCard,
    KeepsLent,
    /// audio.json as before 1.1: a name, nothing on protection
    NothingSaid,
    /// the handle doesn't say it
    HandleSilent,
    /// the kernel has no such control, or it says Off
    NoControl,
    ProtectionOff,
    /// it stays Ready while something plays
    NeverActive,
    /// the service doesn't look
    ServiceBlind,
    /// 24-bit streams run without it
    RawGetsPast,
    /// the earpiece's gain goes further than audio.json says
    LimitGone,
    /// PipeWire offers the sound card's raw outputs too
    ProAudio,
    RawBusy,
}
use Fault::*;

struct Stream {
    pcm: u64,
    out: bool,
    start: f64,
    ms: f64,
    rate: f64,
    tones: Vec<f64>,
    keep: usize,
}

struct World {
    fault: Fault,
    now: f64,
    /// handle -> when it was lent and taken
    lent: BTreeMap<String, Vec<(f64, Option<f64>)>>,
    streams: Vec<Stream>,
    recs: Vec<(String, f64)>,
    jacks: String,
    real: (bool, bool),
    handles: Vec<Value>,
}

const GROUPS: [(&str, &str); 4] = [("speaker", "speaker"), ("earpiece", "earpiece"), ("headset", "headset"), ("microphone", "mic")];

/// What the room sounds like at sample `n` for microphone `ch`.
fn room(n: i64, ch: u64) -> f32 {
    let mut x = (n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (ch << 40);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    ((x & 0xffff) as f32 / 65536.0 - 0.5) * 0.02
}

impl World {
    fn new(fault: Fault) -> Self {
        let handles = ["speaker", "earpiece", "headset", "mic"].iter()
            .map(|n| {
                let kind = match *n { "speaker" => "smart_amp", "earpiece" => "fixed_limit", _ => "external" };
                let mut caps = json!({"devices": ["speaker", "earpiece", "headset", "mic"]});
                if fault != HandleSilent {
                    caps["protection"] = json!({"kind": kind});
                }
                json!({"id": format!("audio:{n}"), "contract": "mship.audio", "present": true, "caps": caps})
            }).collect();
        World { fault, now: 0.0, lent: BTreeMap::new(), streams: vec![], recs: vec![], jacks: "hp=0 mic=0\n".into(), real: (false, false), handles }
    }

    fn open(&self, handle: &str, t: f64, since: f64) -> bool {
        if self.fault == AlwaysOpen {
            return true;
        }
        let late = if self.fault == LateRelease { 400.0 } else { 0.0 };
        self.lent.get(handle).into_iter().flatten()
            .any(|(a, b)| t >= *a && b.is_none_or(|b| t < b + late) && !(self.fault == NotRunning && since < *a))
    }

    fn sinks(&self) -> Vec<&'static str> {
        if self.fault == NoCard { vec![] } else if self.real.0 { vec!["speaker", "headphones"] } else { vec!["speaker", "earpiece"] }
    }

    /// what a sink carries at sample `n` (left, right)
    fn at(&self, sink: &str, n: i64) -> (f32, f32) {
        let t = n as f64 / 48.0;
        let (mut l, mut r) = (0.0, 0.0);
        for s in self.streams.iter().filter(|s| s.out && t >= s.start && t < s.start + s.ms) {
            let o = &OUTPUTS[s.pcm as usize];
            if !self.open(o.name, t, s.start) || self.fault == Dead {
                continue;
            }
            let goes = match self.fault {
                WrongOutput => sink != o.key,
                AlsoOther => true,
                _ => sink == o.key,
            };
            if !goes || (self.fault == Gaps && (t as i64 / 40) % 8 == 5) {
                continue;
            }
            let hz = |c: usize| s.tones.get(c).copied().unwrap_or(0.0) * if self.fault == Pitch { 48.0 / 44.1 } else { 1.0 };
            let v = |hz: f64| ((std::f64::consts::TAU * hz * (t - s.start) / 1000.0).sin() * LEVEL) as f32;
            let (a, b) = (v(hz(0)), v(hz(1)));
            let (a, b) = match self.fault { Swapped => (b, a), Mixed => ((a + b) / 2.0, (a + b) / 2.0), LeftOnly => (a, 0.0), _ => (a, b) };
            l += a;
            r += b;
        }
        (l, r)
    }

    fn mic(&self, pcm: u64, n: i64, since: f64) -> f32 {
        let t = n as f64 / 48.0;
        let handle = if pcm == 5 { "headset" } else { "mic" };
        if !self.open(handle, t, since) || self.fault == MicSilent || self.fault == MicDead {
            return 0.0;
        }
        match (self.fault, pcm) {
            (MicSwapped, p) => room(n, 4 - p),
            (MicNoise, _) => room(n, 9),
            (_, p) => room(n, p - 3),
        }
    }

    fn end_of(&self, s: &Stream) -> f64 {
        s.start + s.ms
    }
}

fn node_of(k: &str) -> String {
    format!("alsa.{k}")
}

struct Fake(Rc<RefCell<World>>);

impl Ctx for Fake {
    fn handles(&self, _: &str) -> Vec<Value> {
        self.0.borrow().handles.clone()
    }

    fn guest(&mut self, command: &str, a: Value) -> Result<Value, String> {
        let mut w = self.0.borrow_mut();
        let id = a["id"].as_u64().unwrap_or(0) as usize;
        let sw = |w: &World| {
            let v = if w.fault == JackStuck { "hp=0 mic=0".into() } else { w.jacks.clone() };
            let (h, m) = (v.contains("hp=1") || w.fault == JackAlways, v.contains("mic=1"));
            json!({"switches": {"name": "jack", "headphone": h, "microphone": m}, "jacks": [{"name": "a Jack", "on": h}, {"name": "b Jack", "on": m}]})
        };
        Ok(match command {
            "audio.devices" => {
                let n = if w.fault == FivePcms { 5 } else { 6 };
                let mut v = sw(&w);
                v["pcms"] = (0..n).map(|i| json!({"device": i, "dir": if i < 3 { "out" } else { "in" }})).collect();
                v
            }
            "audio.switches" => sw(&w),
            "audio.start" => {
                let (start, f) = (w.now, |k: &str, d: f64| a[k].as_f64().unwrap_or(d));
                w.streams.push(Stream { pcm: a["device"].as_u64().unwrap(), out: a["dir"] == "out", start, ms: f("ms", 500.0), rate: f("rate", 48000.0),
                    tones: a["tones"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect(), keep: f("keep", 0.0) as usize });
                json!({"id": w.streams.len() - 1})
            }
            "audio.mark" => json!({"frames": ((w.now - w.streams[id].start) * 48.0) as u64}),
            "audio.result" => {
                let now = w.now;
                if a["stop"] == true {
                    let s = &mut w.streams[id];
                    s.ms = s.ms.min(now - s.start);
                }
                w.now = now.max(w.end_of(&w.streams[id]));
                let s = &w.streams[id];
                let (first, n) = ((s.start * 48.0) as i64, (s.ms * 48.0) as i64);
                let pick = |i: i64| if s.out { 0 } else { (w.mic(s.pcm, first + i, s.start) * 32768.0) as i16 };
                let samples: String = (0..n.min(s.keep as i64)).map(|i| format!("{:04x}", pick(i) as u16)).collect();
                let levels: Vec<i32> = if s.out { vec![] } else { (0..n / 960).map(|b| (0..960).map(|i| i32::from(pick(b * 960 + i)).abs()).max().unwrap()).collect() };
                json!({"frames": (s.ms * s.rate / 1000.0) as u64, "wall_ms": s.ms * if w.fault == Slow { 1.5 } else { 1.0 }, "error": null,
                       "xruns": u8::from(w.fault == Underruns), "levels": levels, "samples": samples})
            }
            _ => return Err("not a command".into()),
        })
    }

    fn attach(&mut self, group: &str) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.now += 40.0;
        let (t, h) = (w.now, GROUPS.iter().find(|g| g.0 == group).ok_or("no such group")?.1);
        w.lent.entry(h.into()).or_default().push((t, None));
        if h == "headset" {
            w.jacks = format!("hp={} mic={}\n", w.real.0 as u8, w.real.1 as u8);
        }
        Ok(())
    }

    fn detach(&mut self, group: &str) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.now += 20.0;
        let (t, h) = (w.now, GROUPS.iter().find(|g| g.0 == group).ok_or("no such group")?.1);
        if let Some(l) = w.lent.get_mut(h).and_then(|v| v.last_mut()) {
            l.1.get_or_insert(t);
        }
        Ok(())
    }
}

struct FakeRig(Rc<RefCell<World>>);

impl Rig for FakeRig {
    fn now(&self) -> f64 {
        self.0.borrow().now
    }
    fn sleep(&mut self, ms: u64) {
        self.0.borrow_mut().now += ms as f64;
    }
    fn status(&mut self) -> Result<Value, String> {
        let w = self.0.borrow();
        let lent: serde_json::Map<String, Value> = w.lent.iter()
            .filter(|(_, v)| w.fault == KeepsLent || v.last().is_some_and(|l| l.1.is_none())).map(|(h, _)| (h.clone(), json!("handle-test"))).collect();
        let s = if w.fault == ServiceBlind { "off" } else { "active" };
        Ok(json!({"lent": lent, "jack": {"headphones": w.real.0, "mic": w.real.1}, "protection": {"speaker": {"state": s}, "earpiece": {"state": s}}}))
    }
    fn conf(&self, file: &str) -> Value {
        if self.0.borrow().fault == NoCard || file != "audio.json" {
            return Value::Null;
        }
        let cases: Value = serde_json::from_str(include_str!("../../../../mship-core/tests/protection-cases.json")).unwrap();
        let mut c = cases["good"].clone();
        for k in ["speaker", "earpiece", "headphones"] {
            c[k]["node"] = json!([node_of(k)]);
        }
        (c["mic"], c["headset_mic"]) = (json!(node_of("mic")), json!(node_of("hsmic")));
        if self.0.borrow().fault == NothingSaid {
            c["speaker"] = json!(node_of("speaker"));
        }
        c
    }
    fn graph(&mut self) -> Result<Vec<Value>, String> {
        let w = self.0.borrow();
        let mut names: Vec<String> = w.sinks().into_iter().map(node_of).collect();
        if w.fault != NoCard {
            names.push(node_of("mic"));
        }
        if w.fault == ProAudio {
            names.push("alsa_output.platform-sound.pro-output-0".into());
        }
        let mut g = vec![];
        for (n, name) in names.iter().enumerate() {
            g.push(json!({"id": n, "type": "PipeWire:Interface:Node", "info": {"props": {"node.name": name, "alsa.card": 0, "alsa.device": n}}}));
            for (k, c) in ["FL", "FR"].iter().enumerate() {
                g.push(json!({"id": 100 + n * 2 + k, "type": "PipeWire:Interface:Port", "info": {"props": {"node.id": n, "port.direction": "out", "port.name": c, "audio.channel": c}}}));
            }
        }
        Ok(g)
    }
    fn record(&mut self, node: &str, _: bool) -> Result<usize, String> {
        let mut w = self.0.borrow_mut();
        let now = w.now;
        w.recs.push((node.into(), now));
        Ok(w.recs.len() - 1)
    }
    fn recorded(&mut self, id: usize) -> Take {
        let w = self.0.borrow();
        let (node, start) = w.recs[id].clone();
        let key = node.trim_start_matches("alsa.");
        let (left, right) = ((start * 48.0) as i64..(w.now * 48.0) as i64)
            .map(|n| if key != "mic" { w.at(key, n) } else if w.fault == MicDead { (0.0, 0.0) } else { (room(n, 0), room(n, 1)) }).unzip();
        Take { left, right, start_ms: start }
    }
    fn hw(&self, _: &str, _: &str, _: bool) -> Option<Hw> {
        let w = self.0.borrow();
        let stopped = w.fault == CardStopped;
        Some(Hw { state: if stopped { "closed" } else { "RUNNING" }.into(), hw_ptr: if stopped { 0 } else { (w.now * 48.0) as u64 } })
    }
    fn cards(&self) -> Vec<String> {
        if self.0.borrow().fault == NoCard { vec![] } else { vec!["sound".into()] }
    }
    fn controls(&self) -> Box<dyn Controls> {
        let w = self.0.borrow();
        let plays = w.streams.iter().any(|s| s.out && s.start <= w.now && w.now < s.start + s.ms);
        Box::new(Says(w.fault, plays))
    }
    fn raw(&mut self, _: &str, _: &str, format: &str, _: &dyn Fn() -> State) -> Result<Vec<State>, String> {
        match (self.0.borrow().fault, format) {
            (RawBusy, _) => Err("hw:0,0 is in use".into()),
            (_, "S16_LE") => Ok(vec![State::Active; 5]),
            (RawGetsPast, "S24_LE") => Ok(vec![State::Active, State::Ready]),
            _ => Ok(vec![]),
        }
    }
    fn jacks(&self, _: &Path) -> Option<String> {
        Some(self.0.borrow().jacks.clone())
    }
    fn set_jacks(&mut self, _: &Path, v: &str) -> Result<(), String> {
        self.0.borrow_mut().jacks = v.into();
        Ok(())
    }
}

struct Says(Fault, bool);

impl Controls for Says {
    fn item(&self, name: &str) -> Result<String, String> {
        match (self.0, self.1) {
            (NoControl, _) => Err(format!("no sound card has the control {name:?}")),
            (ProtectionOff, _) => Ok("Off".into()),
            (NeverActive, _) | (_, false) => Ok("Ready".into()),
            _ => Ok("Active".into()),
        }
    }
    fn highest(&self, _: &str) -> Result<i64, String> {
        Ok(if self.0 == LimitGone { 20 } else { 16 })
    }
}

type Run = fn(&mut dyn Ctx, &mut dyn Rig) -> Outcome;

fn run_in(w: World, case: Run) -> Outcome {
    let w = Rc::new(RefCell::new(w));
    case(&mut Fake(w.clone()), &mut FakeRig(w))
}

fn run(fault: Fault, case: Run) -> Outcome {
    run_in(World::new(fault), case)
}

/// The case passes on a good phone and fails on each fault, with a text that has `word`.
fn red(case: Run, faults: &[(Fault, &str)]) {
    let good = run(Healthy, case);
    assert!(matches!(good, Outcome::Pass { .. }), "{good:?}");
    for (f, word) in faults {
        match run(*f, case) {
            Outcome::Fail { what, .. } => assert!(what.contains(word), "{f:?}: {what}"),
            o => panic!("{f:?}: {o:?}"),
        }
    }
}

const SPEAKER: Run = |c, r| output(c, r, &OUTPUTS[0], 1234);

#[test]
fn a_tone() {
    red(SPEAKER, &[(Dead, "digital silence"), (WrongOutput, "came out of"), (AlsoOther, "also comes out"), (Swapped, "swapped"), (Mixed, "mixed"),
                   (LeftOnly, "only the left"), (Pitch, "loudest"), (Gaps, "gaps"), (CardStopped, "doesn't play"), (Underruns, "underruns"), (Slow, "real time")]);
    for seed in 0..12 {
        let w = World::new(Healthy);
        let w = Rc::new(RefCell::new(w));
        let o = output(&mut Fake(w.clone()), &mut FakeRig(w), &OUTPUTS[1], seed * 104_729);
        assert!(matches!(o, Outcome::Pass { .. }), "{seed}: {o:?}");
    }
}

#[test]
fn the_headset_needs_a_plug() {
    let hs: Run = |c, r| output(c, r, &OUTPUTS[2], 5);
    assert!(matches!(run(Healthy, hs), Outcome::Manual { .. }));
    let mut w = World::new(Healthy);
    w.real = (true, false);
    assert!(matches!(run_in(w, hs), Outcome::Pass { .. }));
}

#[test]
fn microphones() {
    red(microphone, &[(MicSilent, "silence"), (MicSwapped, "other microphone"), (MicDead, "phone's own"), (MicNoise, "not what the phone")]);
}

#[test]
fn guest_devices() {
    red(devices, &[(FivePcms, "expected PCMs")]);
}

#[test]
fn jacks() {
    red(jack, &[(JackStuck, "doesn't reach"), (JackAlways, "without the headset handle")]);
}

#[test]
fn nothing_without_the_handle() {
    let case: Run = |c, r| empty(c, r, 99);
    red(case, &[(AlwaysOpen, "without"), (Slow, "real time"), (Underruns, "underruns")]);
}

#[test]
fn handovers() {
    let case: Run = |c, r| playing(c, r, 7);
    red(case, &[(LateRelease, "still plays"), (NotRunning, "already playing"), (AlwaysOpen, "before it was lent"), (KeepsLent, "still lends")]);
    red(recording, &[(LateRelease, "still hears"), (NotRunning, "lent again"), (MicSilent, "records silence")]);
}

#[test]
fn handles_with_nothing_behind() {
    let h: Run = |c, r| handles(c, r);
    red(h, &[(NoCard, "speaker, earpiece, headset, mic are offered with nothing behind them: the phone has no sound card")]);
    // the data cases don't blame the path for it
    assert!(matches!(run(NoCard, SPEAKER), Outcome::NotHere { .. }));
    assert!(matches!(run(NoCard, microphone), Outcome::NotHere { .. }));
    assert!(matches!(run(NoCard, jack), Outcome::NotHere { .. }));
    // honest about it
    let mut w = World::new(NoCard);
    w.handles.iter_mut().for_each(|h| h["present"] = json!(false));
    assert!(matches!(run_in(w, h), Outcome::NotHere { .. }));
    // and hiding what is there
    let mut w = World::new(Healthy);
    w.handles[0]["present"] = json!(false);
    assert!(matches!(run_in(w, h), Outcome::Fail { .. }));
}

/// A phone that forgets each piece of its speakers' protection in turn.
#[test]
fn protection_is_said_and_works() {
    let said: Run = |c, r| protection::said(c, r);
    red(said, &[(NothingSaid, "what protects it"), (HandleSilent, "caps.protection"), (NoControl, "nothing says"), (ProtectionOff, "is Off"),
                (LimitGone, "goes up to 20"), (ProAudio, "doesn't name"), (NoCard, "no sound card")]);
    let playing: Run = |c, r| protection::playing(c, r, &OUTPUTS[0]);
    red(playing, &[(NothingSaid, "what protects"), (NeverActive, "Ready"), (ProtectionOff, "Off"), (NoControl, "nothing says"), (ServiceBlind, "says off")]);
    let ear: Run = |c, r| protection::playing(c, r, &OUTPUTS[1]);
    red(ear, &[(LimitGone, "goes up to 20"), (ServiceBlind, "says off")]);
    let raw: Run = |c, r| protection::raw(c, r, &OUTPUTS[0]);
    red(raw, &[(NothingSaid, "what protects"), (RawGetsPast, "S24_LE"), (RawBusy, "in use")]);
}

#[test]
fn written_is_not_proven() {
    let of = |f, k| { let w = Rc::new(RefCell::new(World::new(f))); protection::proven(&Fake(w.clone()), &FakeRig(w), k) };
    assert!(matches!(of(Healthy, "speaker"), Outcome::Manual { todo } if todo.contains("not run on the phone") && todo.contains("docs/")));
    assert!(matches!(of(Healthy, "earpiece"), Outcome::Pass { evidence } if evidence.starts_with("Vendor")));
    assert!(matches!(of(NothingSaid, "speaker"), Outcome::Fail { .. }));
}

/// Without the cases only when the output isn't offered.
#[test]
fn not_here_is_not_offered() {
    let cases: [Run; 3] = [|c, r| protection::playing(c, r, &OUTPUTS[0]), |c, r| protection::raw(c, r, &OUTPUTS[0]), |c, r| protection::proven(c, r, "speaker")];
    for case in cases {
        let mut w = World::new(Healthy);
        w.handles[0]["present"] = json!(false);
        assert!(matches!(run_in(w, case), Outcome::NotHere { .. }));
    }
    // hidden, but the entry is wrong: still red
    let mut w = World::new(NothingSaid);
    w.handles[0]["present"] = json!(false);
    assert!(matches!(run_in(w, |c, r| protection::said(c, r)), Outcome::Fail { .. }));
}

#[test]
fn caps_name_the_devices() {
    let h: Run = |c, _| caps(c);
    assert!(matches!(run(Healthy, h), Outcome::Pass { .. }));
    let mut w = World::new(Healthy);
    w.handles.iter_mut().for_each(|h| h["caps"] = Value::Null);
    assert!(matches!(run_in(w, h), Outcome::Fail { .. }));
}

/// The host side against a real PipeWire and mship-audio, with a guest played by pw-cat: run by
/// hw-handletest/media/pipewire.sh in a sandbox of its own (nothing is audible).
#[test]
#[ignore = "needs a PipeWire with the test nodes and mship-audio"]
fn a_real_pipewire() {
    struct Vm(Vec<(std::process::Child, Value, std::time::Instant)>);
    fn cat(args: &[&str], file: &str) -> std::process::Child {
        std::process::Command::new("pw-cat").args(args).args(["--raw", "--format", "s16", "--latency", "10ms", file]).spawn().unwrap()
    }
    impl Ctx for Vm {
        fn handles(&self, _: &str) -> Vec<Value> {
            let f: Value = serde_json::from_str(&std::fs::read_to_string("/run/mothership/handles/audio.json").unwrap()).unwrap();
            f["handles"].as_array().unwrap().clone()
        }
        fn guest(&mut self, command: &str, a: Value) -> Result<Value, String> {
            let id = a["id"].as_u64().unwrap_or(0) as usize;
            match command {
                "audio.start" => {
                    let node = format!("mship-vm-handle-test.{}", ["speaker", "earpiece", "headset", "mic", "backmic", "headsetmic"][a["device"].as_u64().unwrap() as usize]);
                    let file = format!("/tmp/stream{}", self.0.len());
                    let (rate, ms) = (a["rate"].as_f64().unwrap_or(48000.0), a["ms"].as_f64().unwrap().min(8000.0));
                    let r = rate.to_string();
                    let child = if a["dir"] == "out" {
                        let hz = |c: usize| a["tones"][c].as_f64().unwrap();
                        let data: Vec<u8> = (0..(ms * rate / 1000.0) as usize)
                            .flat_map(|n| [0, 1].map(|c| ((std::f64::consts::TAU * hz(c) * n as f64 / rate).sin() * LEVEL * 32767.0) as i16))
                            .flat_map(i16::to_le_bytes).collect();
                        std::fs::write(&file, data).unwrap();
                        cat(&["-p", "--target", &node, "--rate", &r, "--channels", "2"], &file)
                    } else {
                        let _ = std::fs::remove_file(&file);
                        cat(&["-r", "--target", &node, "--rate", &r, "--channels", "1"], &file)
                    };
                    self.0.push((child, a, std::time::Instant::now()));
                    Ok(json!({"id": self.0.len() - 1}))
                }
                "audio.mark" => {
                    let n = std::fs::metadata(format!("/tmp/stream{id}")).map_or(0, |m| m.len());
                    Ok(json!({"frames": n / 2}))
                }
                "audio.result" => {
                    let (child, asked, t) = &mut self.0[id];
                    let (out, ms) = (asked["dir"] == "out", asked["ms"].as_f64().unwrap());
                    if out && a["stop"] != true {
                        child.wait().unwrap();
                    } else {
                        if a["stop"] != true {
                            std::thread::sleep(std::time::Duration::from_millis(ms as u64 + 100).saturating_sub(t.elapsed()));
                        }
                        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                        child.wait().unwrap();
                    }
                    let mut v = json!({"wall_ms": ms.min(8000.0), "frames": ms.min(8000.0) * asked["rate"].as_f64().unwrap_or(48000.0) / 1000.0, "xruns": 0});
                    if !out {
                        let b = std::fs::read(format!("/tmp/stream{id}")).unwrap_or_default();
                        let s: Vec<i16> = b.chunks_exact(2).map(|c| i16::from_le_bytes(c.try_into().unwrap())).collect();
                        v["levels"] = s.chunks_exact(960).map(|w| w.iter().map(|x| i32::from(*x).abs()).max().unwrap()).collect();
                        v["samples"] = json!(s.iter().take(asked["keep"].as_u64().unwrap_or(0) as usize).map(|x| format!("{:04x}", *x as u16)).collect::<String>());
                    }
                    Ok(v)
                }
                _ => Err("no".into()),
            }
        }
        fn attach(&mut self, g: &str) -> Result<(), String> {
            let g = if g == "microphone" { "mic" } else { g };
            super::rig::ask("/run/mothership/audio.sock", &format!("attach handle-test {g}")).and_then(|r| if r == "ok" { Ok(()) } else { Err(r) })
        }
        fn detach(&mut self, g: &str) -> Result<(), String> {
            let g = if g == "microphone" { "mic" } else { g };
            super::rig::ask("/run/mothership/audio.sock", &format!("detach handle-test user {g}")).map(|_| ())
        }
    }
    let mut bad = 0;
    let cases: [(&str, Run); 7] = [("handles", |c, r| handles(c, r)), ("empty", |c, r| empty(c, r, seed())), ("speaker", |c, r| output(c, r, &OUTPUTS[0], seed())),
        ("earpiece", |c, r| output(c, r, &OUTPUTS[1], seed())), ("microphone", microphone), ("playing", |c, r| playing(c, r, seed())), ("recording", recording)];
    for (name, case) in cases {
        let t = std::time::Instant::now();
        let mut vm = Vm(vec![]);
        let o = case(&mut vm, &mut Phone::new());
        for g in ["speaker", "earpiece", "headset", "microphone"] {
            let _ = vm.detach(g);
        }
        println!("{name} ({:.1} s): {o:?}", t.elapsed().as_secs_f32());
        bad += u32::from(!matches!(o, Outcome::Pass { .. }));
    }
    assert_eq!(bad, 0);
}
