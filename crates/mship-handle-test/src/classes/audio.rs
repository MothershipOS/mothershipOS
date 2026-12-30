//! mship.audio: docs/contracts/mship.audio-1.md
//!
//! The far end is what the phone's sound device gets: a tone the guest plays is looked for in the monitor of the
//! phone's sink (after every mixer and link of ours), with the sound card's own PCM running, and must not be in any
//! other output. Left and right carry different tones, picked anew each run. Microphones the other way round: what the
//! guest recorded must be found in what the phone's microphone delivered at that time.
//!
//! Real speakers: 40 dB below full scale, under a second at a time.
//!
//! The contract's MUSTs and their cases: one device per phone device in the fixed order (devices); each output reaches
//! its device and no other, channels and pitch right, no underruns (speaker, earpiece, headset); mics (microphone,
//! headset mic: by hand); empty streams run in real time, silent both ways (empty); jacks (headset jack); at once on
//! attach, a playing stream included, silence at once on release, the host's afterwards (speaker lifecycle, microphone
//! lifecycle); each speaker protected, also from programs that go past the service (protection.rs). A restarted service and a killed VM: the generic lifecycle cases. No case: exclusive between two VMs (there is
//! one test VM); a phone without a device still has its stream (devices sees it on such a phone).

mod dsp;
mod protection;
mod rig;
#[cfg(test)]
mod world;

pub(crate) use rig::{ask, conf as conf_file};

use serde_json::{Value, json};

use crate::{Case, Ctx, Level, Outcome};
use dsp::{Span, amplitude, correlation, db, find, loudest, token};
use rig::{Phone, Rig, Take, links_from, node};

const LEVEL: f64 = 0.01;
const SOURCE: &str = "crates/mship-devices/src/bin/audio.rs";

pub fn cases() -> Vec<Case> {
    vec![
        Case { name: "handles: a real device behind each", what: "The phone offers a speaker, earpiece, headset or microphone that a VM can really be given.", level: Level::Host, run: |c| handles(c, &mut Phone::new()) },
        Case { name: "caps: the devices the phone has", what: "A VM can know which sound devices the phone has.", level: Level::Host, run: |c| caps(c) },
        Case { name: "external display: sound", what: "A VM on the external display is heard on the monitor's speakers.", level: Level::Host, run: |_| dp(&mut Phone::new()) },
        Case { name: "speaker: a tone from the VM arrives", what: "You hear the VM on the speaker.", level: Level::Data, run: |c| output(c, &mut Phone::new(), &OUTPUTS[0], seed()) },
        Case { name: "earpiece: a tone from the VM arrives", what: "You hear the VM on the earpiece.", level: Level::Data, run: |c| output(c, &mut Phone::new(), &OUTPUTS[1], seed()) },
        Case { name: "protection: every speaker in the phone has one", what: "Nothing a VM or an app plays can burn a speaker, and no speaker is offered without something that prevents it.", level: Level::Host, run: |c| protection::said(c, &mut Phone::new()) },
        Case { name: "speaker: its protection was measured", what: "It is known, not only written, that the speaker survives the loudest sound.", level: Level::Host, run: |c| protection::proven(c, &Phone::new(), "speaker") },
        Case { name: "speaker: no program gets past its protection", what: "A program that opens the sound card itself can't harm the speaker either.", level: Level::Host, run: |c| protection::raw(c, &mut Phone::new(), &OUTPUTS[0]) },
        Case { name: "speaker: protected while the VM plays", what: "The speaker is protected all the time a VM plays.", level: Level::Data, run: |c| protection::playing(c, &mut Phone::new(), &OUTPUTS[0]) },
        Case { name: "earpiece: its protection was measured", what: "It is known, not only written, that the earpiece survives the loudest sound.", level: Level::Host, run: |c| protection::proven(c, &Phone::new(), "earpiece") },
        Case { name: "earpiece: no program gets past its protection", what: "A program that opens the sound card itself can't harm the earpiece either.", level: Level::Host, run: |c| protection::raw(c, &mut Phone::new(), &OUTPUTS[1]) },
        Case { name: "earpiece: protected while the VM plays", what: "The earpiece is protected all the time a VM plays.", level: Level::Data, run: |c| protection::playing(c, &mut Phone::new(), &OUTPUTS[1]) },
        Case { name: "headset: a tone from the VM arrives", what: "You hear the VM on wired headphones.", level: Level::Data, run: |c| output(c, &mut Phone::new(), &OUTPUTS[2], seed()) },
        Case { name: "microphone: the VM records what the phone hears", what: "The VM's calls and recordings have your voice.", level: Level::Data, run: |c| microphone(c, &mut Phone::new()) },
        Case { name: "devices: six streams and the jack", what: "The VM finds each sound device in its place.", level: Level::Data, run: |c| devices(c, &mut Phone::new()) },
        Case { name: "headset jack: the VM sees the plug", what: "The VM switches to the headphones when you plug them in.", level: Level::Data, run: |c| jack(c, &mut Phone::new()) },
        Case { name: "empty: silent and in real time", what: "Without the handles the VM is silent, hears nothing, and its videos still play at the right speed.", level: Level::Data, run: |c| empty(c, &mut Phone::new(), seed()) },
        Case { name: "speaker: taken and given back while it plays", what: "Taking the speaker back silences the VM at once; giving it back brings the sound back.", level: Level::Lifecycle, run: |c| playing(c, &mut Phone::new(), seed()) },
        Case { name: "microphone: taken while it records", what: "Taking the microphones back means the VM hears nothing any more.", level: Level::Lifecycle, run: |c| recording(c, &mut Phone::new()) },
    ]
}

fn seed() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64 / 1000).unwrap_or(1)
}

struct Output {
    /// handle name and mothershipd group
    name: &'static str,
    /// the guest's PCM device
    pcm: u64,
    /// its key in audio.json
    key: &'static str,
}

const OUTPUTS: [Output; 3] = [
    Output { name: "speaker", pcm: 0, key: "speaker" },
    Output { name: "earpiece", pcm: 1, key: "earpiece" },
    Output { name: "headset", pcm: 2, key: "headphones" },
];
/// guest PCM, name, for the captures
const INPUTS: [(u64, &str); 3] = [(3, "microphone"), (4, "back microphone"), (5, "headset microphone")];
const SINKS: [&str; 3] = ["speaker", "earpiece", "headphones"];

fn fail(what: impl Into<String>, look_at: impl Into<String>) -> Outcome {
    Outcome::Fail { what: what.into(), look_at: look_at.into() }
}

fn not_here(why: impl Into<String>) -> Outcome {
    Outcome::NotHere { why: why.into() }
}

/// `?` for outcomes: a step that failed ends the case.
type Step<T> = Result<T, Outcome>;

fn end(r: Step<Outcome>) -> Outcome {
    r.unwrap_or_else(|o| o)
}

/// audio.json's node for a key (an output's is in its `node`): a name, or the first of a list that exists.
fn device(conf: &Value, g: &[Value], key: &str) -> Option<String> {
    let entry = &conf[key];
    let names: Vec<&str> = match if entry.is_object() { &entry["node"] } else { entry } {
        Value::String(s) => vec![s],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    names.into_iter().find(|n| node(g, n).is_some()).map(String::from)
}

fn handle_name(h: &Value) -> &str {
    h["id"].as_str().and_then(|i| i.split_once(':')).map_or("", |(_, n)| n)
}

fn keys_of(handle: &str) -> &'static [&'static str] {
    match handle {
        "speaker" => &["speaker"],
        "earpiece" => &["earpiece"],
        "headset" => &["headphones", "headset_mic"],
        "mic" => &["mic"],
        _ => &[],
    }
}

/// What stands behind a handle: Ok(its node, or why it is not up now), Err(nothing, and why).
fn behind(conf: &Value, g: &[Value], cards: &[String], handle: &str) -> Result<String, String> {
    let keys = keys_of(handle);
    if let Some(n) = keys.iter().find_map(|k| device(conf, g, k)) {
        return Ok(n);
    }
    if cards.is_empty() {
        return Err("the phone has no sound card (/proc/asound)".into());
    }
    if keys.iter().all(|k| conf[*k].is_null()) {
        return Err("/etc/mothership/audio.json names no device for it".into());
    }
    // earpiece and headphones (and the mics) take turns with the jack: the other's node is away then
    if matches!(handle, "earpiece" | "headset" | "mic") && device(conf, g, "speaker").is_some() {
        return Ok("away with the present jack state".into());
    }
    Err(format!("PipeWire has no node {}", keys.iter().map(|k| conf[*k].to_string()).collect::<Vec<_>>().join(" or ")))
}

/// Each handle has a device behind it, and says so.
fn handles(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    let hs = c.handles("audio");
    if hs.is_empty() {
        return c.unpublished("audio");
    }
    let (conf, cards) = (r.conf("audio.json"), r.cards());
    let g = match r.graph() {
        Ok(g) => g,
        // without a card PipeWire has nothing to say about it
        Err(_) if cards.is_empty() => vec![],
        Err(e) => return fail(e, "the session's pipewire.service (systemctl --user --machine=mship@ status pipewire)"),
    };
    let (mut empty, mut hidden, mut good) = (vec![], vec![], vec![]);
    let mut why = String::new();
    for h in &hs {
        let (name, present) = (handle_name(h), h["present"] != false);
        match behind(&conf, &g, &cards, name) {
            Ok(n) if present => good.push(format!("{name}: {n}")),
            Ok(_) => hidden.push(name),
            Err(e) if present => {
                empty.push(name);
                why = e;
            }
            Err(e) => why = e,
        }
    }
    if !empty.is_empty() {
        let s = if empty.len() == 1 { "is offered with nothing behind it" } else { "are offered with nothing behind them" };
        return fail(format!("{} {s}: {why}.", empty.join(", ")),
                    format!("{SOURCE} serve(): publish_handles() says present for all four without looking; it needs .present(<the node exists>)"));
    }
    if !hidden.is_empty() {
        return fail(format!("{}: published as not present, but the device is there", hidden.join(", ")), format!("{SOURCE} publish_handles()"));
    }
    if good.is_empty() {
        return not_here(why);
    }
    match r.status() {
        Ok(_) => Outcome::Pass { evidence: good.join("; ") },
        Err(e) => fail(format!("mship-audio published its handles but doesn't answer: {e}"), "journalctl -u mship-audio"),
    }
}

/// The contract's caps: `devices`, the handles the phone has.
fn caps(c: &dyn Ctx) -> Outcome {
    let hs: Vec<Value> = c.handles("audio").into_iter().filter(|h| h["present"] != false).collect();
    if hs.is_empty() {
        return not_here("no audio handle is present");
    }
    let mut have: Vec<&str> = hs.iter().map(handle_name).collect();
    have.sort();
    for h in &hs {
        let mut says: Vec<&str> = h["caps"]["devices"].as_array().into_iter().flatten().filter_map(Value::as_str)
            .map(|d| d.trim_start_matches("audio:")).collect();
        says.sort();
        if says != have {
            return fail(format!("{}: expected caps.devices {have:?} (the handles offered), found caps {}", h["id"], h["caps"]),
                        format!("{SOURCE} publish_handles(): no .caps(...), which mship.audio-1.md \"Caps\" asks for"));
        }
    }
    Outcome::Pass { evidence: format!("devices {have:?}") }
}

/// The external display's sound (platform efi-virt-arm64): only its card can be checked from here.
fn dp(r: &mut dyn Rig) -> Outcome {
    let d = r.conf("device.json")["dp_audio"].clone();
    let Some(card) = d["card"].as_str() else {
        return not_here("the port has no DisplayPort sound (device.json dp_audio)");
    };
    let cards = r.cards();
    let Some(_) = cards.iter().find(|c| *c == card) else {
        return fail(format!("device.json dp_audio names the card {card:?}; the phone's cards: {cards:?}"), "the port's device.json, or the sound card's driver (dmesg)");
    };
    Outcome::Manual { todo: "Connect a monitor with speakers, give a desktop VM the external display and play something: it must come out of the monitor, not of the phone.".into() }
}

/// The groups' handle, and its device's node: the reasons a data case can't run.
fn need(c: &dyn Ctx, r: &mut dyn Rig, handle: &str, key: &str) -> Step<(Vec<Value>, String)> {
    if !c.handles("audio").iter().any(|h| handle_name(h) == handle && h["present"] != false) {
        return Err(not_here(format!("audio:{handle} is not offered on this phone")));
    }
    let (conf, cards) = (r.conf("audio.json"), r.cards());
    if cards.is_empty() {
        return Err(not_here("the phone has no sound card, so there is nothing to hear or record (see the case on the handles)"));
    }
    let g = r.graph().map_err(|e| fail(e, "the session's pipewire.service"))?;
    if let Some(n) = device(&conf, &g, key) {
        return Ok((g, n));
    }
    Err(match behind(&conf, &g, &cards, handle) {
        Ok(_) if handle == "headset" => Outcome::Manual { todo: "Plug headphones into the 3.5 mm jack and run it again.".into() },
        Ok(_) => Outcome::Manual { todo: format!("Unplug the headset and run it again: the {handle} is off while it is plugged in.") },
        Err(e) => not_here(format!("{e} (see the case on the handles)")),
    })
}

fn guest(c: &mut dyn Ctx, cmd: &str, args: Value) -> Step<Value> {
    c.guest(cmd, args).map_err(|e| fail(format!("in the VM, {cmd}: {e}"), "the VM's sound device: <vm dir>/sound.log (vhost-device-sound), and the guest kernel's virtio_snd"))
}

fn lend(c: &mut dyn Ctx, group: &str, on: bool) -> Step<()> {
    let r = if on { c.attach(group) } else { c.detach(group) };
    r.map_err(|e| fail(format!("{} the {group}: {e}", if on { "lending" } else { "taking back" }), "journalctl -u mothershipd -u mship-audio"))
}

/// A stream's result: complete, without underruns, at its pace.
fn paced(what: &str, res: &Value, stopped: bool) -> Step<String> {
    let look = "<vm dir>/sound.log; MSHIP_SOUND_TRACE=1 (host/vm-sound/patches 0009, 0011)";
    if let Some(e) = res["error"].as_str() {
        return Err(fail(format!("{what}: the VM's stream failed: {e}"), look));
    }
    let (frames, wall, xruns) = (res["frames"].as_f64().unwrap_or(0.0), res["wall_ms"].as_f64().unwrap_or(0.0), res["xruns"].as_u64().unwrap_or(0));
    let rate = res["rate"].as_f64().unwrap_or(48000.0);
    let sound = frames * 1000.0 / rate;
    if xruns > 0 {
        return Err(fail(format!("{what}: expected no underruns, counted {xruns} in {sound:.0} ms"), look));
    }
    // a buffer or two of slack (80 ms in the guest, one more in the host), and 3 % of drift; stopped early, what was
    // still queued is missing in the time
    let slack = 160.0 + sound * 0.03;
    if (wall - sound).abs() > slack + if stopped { 100.0 } else { 0.0 } {
        return Err(fail(format!("{what}: {sound:.0} ms of sound took {wall:.0} ms (must be real time)"), look));
    }
    Ok(format!("{sound:.0} ms in {wall:.0} ms"))
}

/// Which sink ports hear what: a mono sink (one monitor) gets both tones on each side.
fn mono(g: &[Value], sink: &str) -> bool {
    rig::ports(g, sink, "out").len() < 2
}

/// Both tones of a token in a take: left's in left, right's in right. Err: what is there instead.
fn hears(t: &Take, tones: [f64; 2], mono: bool) -> Result<[Span; 2], String> {
    let (l, r) = (find(&t.left, tones[0], LEVEL), find(&t.right, tones[1], LEVEL));
    match (l, r) {
        (Some(l), Some(r)) => {
            let cross = amplitude(&t.left, tones[1]) / l.amplitude.max(1e-9);
            if !mono && cross > 0.5 {
                return Err("both channels carry both tones: left and right are mixed".into());
            }
            Ok([l, r])
        }
        (None, None) if find(&t.left, tones[1], LEVEL).is_some() && find(&t.right, tones[0], LEVEL).is_some() => {
            Err("left and right are swapped".into())
        }
        (None, None) => Err(match loudest(&t.left) {
            Some((hz, a)) => format!("neither tone arrived; the loudest there is {hz:.0} Hz at {:.0} dB", db(a)),
            None => "digital silence arrived".into(),
        }),
        (Some(_), None) => Err("only the left channel arrived".into()),
        (None, Some(_)) => Err("only the right channel arrived".into()),
    }
}

/// Any trace of a token in a take.
fn leaks(t: &Take, tones: [f64; 2]) -> bool {
    [&t.left, &t.right].iter().any(|x| tones.iter().any(|hz| find(x, *hz, LEVEL).is_some()))
}

/// The ALSA card and device of a node, as /proc/asound numbers them.
fn alsa(g: &[Value], name: &str) -> Option<(String, String)> {
    let p = &node(g, name)?["info"]["props"];
    let s = |keys: &[&str]| keys.iter().find_map(|k| match &p[*k] {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    Some((s(&["alsa.card", "api.alsa.pcm.card"])?, s(&["alsa.device", "api.alsa.pcm.device"])?))
}

fn output(c: &mut dyn Ctx, r: &mut dyn Rig, o: &Output, seed: u64) -> Outcome {
    end((|| {
        let (g, sink) = need(c, r, o.name, o.key)?;
        lend(c, o.name, true)?;
        let conf = r.conf("audio.json");
        let tones = token(seed);
        let others: Vec<String> = SINKS.iter().filter(|k| **k != o.key).filter_map(|k| device(&conf, &g, k)).filter(|n| *n != sink).collect();
        let hear = |r: &mut dyn Rig, n: &str| r.record(n, true).map_err(|e| fail(e, "PipeWire (pw-top, wpctl status)"));
        let main = hear(r, &sink)?;
        let mut rest = vec![];
        for n in &others {
            rest.push((n.clone(), hear(r, n)?));
        }
        let id = guest(c, "audio.start", json!({"device": o.pcm, "dir": "out", "ms": 800, "tones": tones, "level": LEVEL}))?;
        r.sleep(400);
        // the card itself: PipeWire can mix into a device that plays nothing
        let hw = alsa(&g, &sink).and_then(|(card, dev)| {
            let a = r.hw(&card, &dev, true)?;
            r.sleep(60);
            Some((format!("card{card}/pcm{dev}p"), a, r.hw(&card, &dev, true)?))
        });
        let res = guest(c, "audio.result", id)?;
        r.sleep(250);
        let take = r.recorded(main);
        let rest: Vec<(String, Take)> = rest.into_iter().map(|(n, id)| (n, r.recorded(id))).collect();

        let pace = paced(o.name, &res, false)?;
        let look = format!("the links of mship-vm-{}.{}.out (pw-link -l) and mship-audio's status; {SOURCE} route_out()", c.vm().name, o.name);
        let wrong = rest.iter().find(|(_, t)| leaks(t, tones)).map(|(n, _)| n);
        let spans = match (hears(&take, tones, mono(&g, &sink)), wrong) {
            (Ok(_), Some(n)) => return Err(fail(format!("the {}'s tone also comes out of {n}", o.name), look)),
            (Err(e), Some(n)) => return Err(fail(format!("expected {} and {} Hz on {sink}, they came out of {n} ({e})", tones[0], tones[1]), look)),
            (Err(e), None) => return Err(fail(format!("expected {} Hz left and {} Hz right on {sink}: {e}", tones[0], tones[1]), look)),
            (Ok(s), None) => s,
        };
        let holes = spans[0].holes.max(spans[1].holes);
        if holes > 0 {
            return Err(fail(format!("the tone has gaps on {sink}: {} ms missing of {} ms", holes * 20, spans[0].ms()), "underruns between the backend and PipeWire: pw-top (ERR), <vm dir>/sound.log"));
        }
        if !(700..=900).contains(&spans[0].ms()) {
            return Err(fail(format!("the VM played 800 ms, {} ms arrived on {sink}", spans[0].ms()), "host/vm-sound/patches 0011, 0014 (the backend drops or repeats buffers)"));
        }
        let hw = match hw {
            Some((n, a, b)) if a.state != "RUNNING" || b.hw_ptr == a.hw_ptr => {
                return Err(fail(format!("PipeWire has the tone, but the sound card doesn't play: {n} is {} at frame {}, then {}", a.state, a.hw_ptr, b.hw_ptr), "the codec / DSP path: dmesg, the UCM profile"));
            }
            Some((n, ..)) => format!("{n} running"),
            None => "its card's PCM is not named".into(),
        };
        Ok(Outcome::Pass { evidence: format!("{} / {} Hz on {sink} at {:.0} dB, {hw}, {pace}, not on {}", tones[0], tones[1],
            db(spans[0].amplitude), if others.is_empty() { "any other output (there is none now)".into() } else { others.join(", ") }) })
    })())
}

fn samples(v: &Value) -> Vec<f32> {
    let s = v["samples"].as_str().unwrap_or_default().as_bytes();
    s.chunks_exact(4).filter_map(|c| u16::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).map(|x| f32::from(x as i16) / 32768.0).collect()
}

fn microphone(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let (_, source) = need(c, r, "mic", "mic")?;
        lend(c, "microphone", true)?;
        let rec = r.record(&source, false).map_err(|e| fail(e, "PipeWire (wpctl status)"))?;
        let mut ids = vec![];
        for (pcm, _) in &INPUTS[..2] {
            ids.push(guest(c, "audio.start", json!({"device": pcm, "dir": "in", "channels": 1, "ms": 700, "keep": 24000}))?);
        }
        let mut res = vec![];
        for id in ids {
            res.push(guest(c, "audio.result", id)?);
        }
        r.sleep(100);
        let phone = r.recorded(rec);
        let still = |x: &[f32]| x.iter().all(|s| *s == x[0]);
        if phone.left.is_empty() || still(&phone.left) {
            return Err(fail(format!("the phone's own microphone delivers nothing: {source} gave {} samples, all the same", phone.left.len()), "the codec's capture path (UCM, dmesg); not the VM's side"));
        }
        let mut told = vec![];
        for ((_, name), (res, own, other)) in INPUTS.iter().zip([(&res[0], &phone.left, &phone.right), (&res[1], &phone.right, &phone.left)]) {
            paced(name, res, false)?;
            let look = format!("the links into mship-vm-{}.{}-in (pw-link -l); {SOURCE} route_in()", c.vm().name, if *name == "microphone" { "mic" } else { "backmic" });
            let got = samples(res);
            // the last 50 ms of what it kept: past the start of the stream
            let part = &got[got.len().saturating_sub(2400)..];
            if part.len() < 2400 || still(part) {
                return Err(fail(format!("the {name} gives the VM silence while the phone's own recording has sound"), look));
            }
            if still(own) {
                return Err(fail(format!("the VM hears something on the {name}, but {source}'s channel for it is silent"), look));
            }
            let (a, b) = (correlation(part, own), correlation(part, other));
            if a < 0.5 {
                let what = if b >= 0.5 { "the VM hears the other microphone there".into() } else { format!("what the VM recorded is not what the phone's microphone heard (match {a:.2}, wanted 0.5)") };
                return Err(fail(format!("{name}: {what}"), look));
            }
            if b > a + 0.2 {
                return Err(fail(format!("{name}: the VM hears the other microphone there (match {b:.2} against {a:.2})"), look));
            }
            told.push(format!("{name}: match {a:.2}"));
        }
        Ok(Outcome::Pass { evidence: format!("the VM's recordings found in {source}: {}", told.join(", ")) })
    })())
}

fn devices(c: &mut dyn Ctx, _: &mut dyn Rig) -> Outcome {
    end((|| {
        if c.handles("audio").is_empty() {
            return Err(not_here("no audio handle is published"));
        }
        let d = guest(c, "audio.devices", json!({}))?;
        let mut got: Vec<(u64, &str)> = d["pcms"].as_array().into_iter().flatten()
            .map(|p| (p["device"].as_u64().unwrap_or(99), p["dir"].as_str().unwrap_or("?"))).collect();
        got.sort();
        let want: Vec<(u64, &str)> = (0..3).map(|n| (n, "out")).chain((3..6).map(|n| (n, "in"))).collect();
        if got != want {
            return Err(fail(format!("expected PCMs 0-2 playback and 3-5 capture, the VM has {got:?}"), "crates/mship-launch/src/main.rs AUDIO_STREAMS and audio_slot(); <vm dir>/sound.log"));
        }
        let jacks = d["jacks"].as_array().map_or(0, Vec::len);
        if jacks != 2 {
            return Err(fail(format!("expected two sound jacks (headphones, microphone), the VM has {}", d["jacks"]), "crates/mship-launch/src/main.rs AUDIO_JACKS; host/vm-sound/patches 0013"));
        }
        if d["switches"].is_null() {
            return Err(fail("the VM has no input device with the headphone and microphone switches", "crates/mship-launch/src/main.rs serve_jack_switches()"));
        }
        Ok(Outcome::Pass { evidence: format!("PCMs 0-2 out, 3-5 in, two jacks, switches on {}", d["switches"]["name"]) })
    })())
}

/// (headphones, microphone) as the guest's switches and its ALSA jacks have them.
fn plug(v: &Value) -> ((bool, bool), Vec<bool>) {
    let s = &v["switches"];
    ((s["headphone"] == true, s["microphone"] == true), v["jacks"].as_array().into_iter().flatten().map(|j| j["on"] == true).collect())
}

fn jack(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        if !c.handles("audio").iter().any(|h| handle_name(h) == "headset" && h["present"] != false) {
            return Err(not_here("audio:headset is not offered on this phone"));
        }
        if r.cards().is_empty() {
            return Err(not_here("the phone has no sound card, so no jack (see the case on the handles)"));
        }
        let look = "<vm dir>/audio/jacks, crates/mship-launch/src/main.rs serve_jack_switches(), host/vm-sound/patches 0013";
        // not held: unplugged, whatever the phone's jack does
        let (sw, alsa) = plug(&guest(c, "audio.switches", json!({}))?);
        if sw != (false, false) || alsa.contains(&true) {
            return Err(fail(format!("without the headset handle the VM sees a plug (switches {sw:?}, jacks {alsa:?})"), format!("{SOURCE} write_jacks()")));
        }
        lend(c, "headset", true)?;
        let st = r.status().map_err(|e| fail(e, "journalctl -u mship-audio"))?;
        let real = (st["jack"]["headphones"] == true, st["jack"]["mic"] == true);
        let wait = |c: &mut dyn Ctx, r: &mut dyn Rig, want: (bool, bool)| -> Step<bool> {
            for _ in 0..12 {
                let (sw, alsa) = plug(&guest(c, "audio.switches", json!({}))?);
                if sw == want && alsa.contains(&true) == (want.0 || want.1) {
                    return Ok(true);
                }
                r.sleep(100);
            }
            Ok(false)
        };
        if !wait(c, r, real)? {
            return Err(fail(format!("the phone's jack is (headphones, mic) = {real:?}, the VM sees something else"), look));
        }
        // nobody can plug a cable from here: tell the VM's devices the opposite for a moment (mship-audio puts the
        // truth back by itself too)
        let dir = c.vm().dir;
        let before = r.jacks(&dir).ok_or_else(|| fail(format!("{}/audio/jacks is missing", dir.display()), look))?;
        let flip = (!real.0, !real.1);
        let line = |v: (bool, bool)| format!("hp={} mic={}\n", v.0 as u8, v.1 as u8);
        let mut seen = false;
        for _ in 0..2 {
            r.set_jacks(&dir, &line(flip)).map_err(|e| fail(e, look))?;
            seen = wait(c, r, flip)?;
            if seen {
                break;
            }
        }
        let _ = r.set_jacks(&dir, &before);
        if !seen {
            return Err(fail(format!("a change of the jack to {flip:?} doesn't reach the VM's switches and sound jacks within 1 s"), look));
        }
        if !wait(c, r, real)? {
            return Err(fail(format!("the jack's change back to {real:?} doesn't reach the VM"), look));
        }
        Ok(Outcome::Pass { evidence: format!("the VM sees the phone's jack {real:?} (headphones, mic) and follows a change; unplugged without the handle. The plug's own switch needs a hand") })
    })())
}

fn empty(c: &mut dyn Ctx, r: &mut dyn Rig, seed: u64) -> Outcome {
    end((|| {
        if c.handles("audio").is_empty() {
            return Err(not_here("no audio handle is published"));
        }
        // without a sound card the slot still has to behave: only the listening is left out
        let conf = r.conf("audio.json");
        let g = r.graph().unwrap_or_default();
        let tones = token(seed);
        let mut recs = vec![];
        for n in SINKS.iter().filter_map(|k| device(&conf, &g, k)) {
            let id = r.record(&n, true).map_err(|e| fail(e, "PipeWire (wpctl status)"))?;
            recs.push((n, id));
        }
        let mut ids = vec![];
        for o in &OUTPUTS {
            // the speaker's at the other common rate: the host converts
            let rate = if o.pcm == 0 { 44100 } else { 48000 };
            ids.push((o.name, rate, guest(c, "audio.start", json!({"device": o.pcm, "dir": "out", "rate": rate, "ms": 3000, "tones": tones, "level": LEVEL}))?));
        }
        for (pcm, name) in &INPUTS {
            ids.push((*name, 48000, guest(c, "audio.start", json!({"device": pcm, "dir": "in", "channels": 1, "ms": 3000}))?));
        }
        let mut all = vec![];
        for (name, rate, id) in ids {
            let mut v = guest(c, "audio.result", id)?;
            v["rate"] = json!(rate);
            all.push((name, v));
        }
        let takes: Vec<(String, Take)> = recs.into_iter().map(|(n, id)| (n, r.recorded(id))).collect();
        let mut told = vec![];
        for (name, v) in &all {
            told.push(format!("{name} {}", paced(name, v, false)?));
            let top = v["levels"].as_array().into_iter().flatten().filter_map(Value::as_i64).max().unwrap_or(0);
            if top > 0 {
                return Err(fail(format!("without the handle the VM still records sound on the {name} (peak {top} of 32767)"), format!("{SOURCE} route_in(): an input without its handle takes mship-silence's monitor, which carries whatever VMs play into mship-silence; it needs a source that is really silent")));
            }
        }
        if let Some((n, _)) = takes.iter().find(|(_, t)| leaks(t, tones)) {
            return Err(fail(format!("without any handle the VM is heard on {n}"), format!("{SOURCE} route_out(): the output must hang on mship-silence")));
        }
        Ok(Outcome::Pass { evidence: format!("{}; captures all zero, nothing on {} outputs", told.join(", "), takes.len()) })
    })())
}

/// What the host's side looks like once a handle is back: nobody holds it, the VM's node hangs on silence alone.
fn back_home(c: &mut dyn Ctx, r: &mut dyn Rig, handle: &str, suffix: &str) -> Step<String> {
    let st = r.status().map_err(|e| fail(e, "journalctl -u mship-audio"))?;
    if !st["lent"][handle].is_null() {
        return Err(fail(format!("after the release mship-audio still lends the {handle} to {}", st["lent"][handle]), format!("{SOURCE} release()")));
    }
    let g = r.graph().map_err(|e| fail(e, "the session's pipewire.service"))?;
    let from = format!("mship-vm-{}.{suffix}", c.vm().name);
    let to = links_from(&g, &from);
    if to.iter().any(|n| n != "mship-silence") {
        return Err(fail(format!("after the release {from} is still linked to {}", to.join(", ")), format!("{SOURCE} route_out()")));
    }
    Ok("the VM's stream hangs on silence".into())
}

/// One long tone, started before the handle is there; lent, taken, lent, taken. Heard twice for under half a second.
fn playing(c: &mut dyn Ctx, r: &mut dyn Rig, seed: u64) -> Outcome {
    end((|| {
        let (g, sink) = need(c, r, "speaker", "speaker")?;
        lend(c, "speaker", false)?;
        let tones = token(seed);
        let rec = r.record(&sink, true).map_err(|e| fail(e, "PipeWire (pw-top, wpctl status)"))?;
        let id = guest(c, "audio.start", json!({"device": 0, "dir": "out", "ms": 60000, "tones": tones, "level": LEVEL}))?;
        r.sleep(300);
        let unlent = r.now();
        let mut on = vec![];
        for _ in 0..2 {
            lend(c, "speaker", true)?;
            let a = r.now();
            r.sleep(450);
            lend(c, "speaker", false)?;
            let b = r.now();
            r.sleep(500);
            on.push((a, b));
        }
        let mut ask = id;
        ask["stop"] = json!(true);
        let res = guest(c, "audio.result", ask)?;
        let stop = r.now();
        let take = r.recorded(rec);
        let look = format!("{SOURCE} route_out(), reconcile()");
        if leaks(&take.between(0.0, unlent), tones) {
            return Err(fail("the VM is heard on the speaker before it was lent", look));
        }
        for (n, (a, b)) in on.iter().enumerate() {
            let which = ["lent", "lent again"][n];
            // 150 ms for the buffers under way
            if let Err(e) = hears(&take.between(a + 150.0, a + 430.0), tones, mono(&g, &sink)) {
                return Err(fail(format!("{which}: the tone that was already playing isn't on {sink} 150 ms after the handover: {e}"), look));
            }
            let until = on.get(n + 1).map_or(stop, |_| b + 450.0);
            if leaks(&take.between(b + 100.0, until), tones) {
                return Err(fail("the speaker still plays the VM's sound 100 ms after it was taken back (must be silent at once)", look));
            }
        }
        let pace = paced("the stream across the handovers", &res, true)?;
        let home = back_home(c, r, "speaker", "speaker.out")?;
        Ok(Outcome::Pass { evidence: format!("heard within 150 ms of each lending, silent within 100 ms of each release; the VM's stream ran on ({pace}); {home}") })
    })())
}

fn recording(c: &mut dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let (_, source) = need(c, r, "mic", "mic")?;
        lend(c, "microphone", true)?;
        let id = guest(c, "audio.start", json!({"device": 3, "dir": "in", "channels": 1, "ms": 60000}))?;
        let mark = |c: &mut dyn Ctx| -> Step<usize> { Ok(guest(c, "audio.mark", id.clone())?["frames"].as_u64().unwrap_or(0) as usize / 960) };
        r.sleep(600);
        lend(c, "microphone", false)?;
        let off = mark(c)?;
        r.sleep(600);
        let off_end = mark(c)?;
        lend(c, "microphone", true)?;
        let on = mark(c)?;
        r.sleep(600);
        let on_end = mark(c)?;
        lend(c, "microphone", false)?;
        let mut ask = id.clone();
        ask["stop"] = json!(true);
        let res = guest(c, "audio.result", ask)?;
        paced("the recording across the handovers", &res, true)?;
        let levels: Vec<i64> = res["levels"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
        // 200 ms: what the guest's buffer and the host's still held
        let top = |a: usize, b: usize| levels.get(a..b.min(levels.len())).unwrap_or_default().iter().copied().max();
        let (before, during, after) = (top(5, off.saturating_sub(5)), top(off + 10, off_end), top(on + 10, on_end));
        let look = format!("{SOURCE} route_in()");
        match (before, during, after) {
            (Some(0) | None, ..) => return Err(fail(format!("the VM holds the microphones and records silence ({source})"), look)),
            (_, None, _) => return Err(fail("the VM's recording stopped when the microphones were taken back; it must run on, silent", look)),
            (_, Some(p), _) if p > 0 => return Err(fail(format!("the VM still hears the microphone 200 ms after it was taken back (peak {p} of 32767)"), look)),
            (.., Some(0) | None) => return Err(fail("lent again, the microphone stays silent in the running recording", look)),
            _ => {}
        }
        let st = r.status().map_err(|e| fail(e, "journalctl -u mship-audio"))?;
        if !st["lent"]["mic"].is_null() {
            return Err(fail("after the release mship-audio still lends the microphones", format!("{SOURCE} release()")));
        }
        let g = r.graph().map_err(|e| fail(e, "the session's pipewire.service"))?;
        let left: Vec<String> = links_from(&g, &source).into_iter().filter(|n| n.starts_with("mship-vm-")).collect();
        if !left.is_empty() {
            return Err(fail(format!("after the release {source} still feeds {}", left.join(", ")), look));
        }
        Ok(Outcome::Pass { evidence: format!("sound (peak {}), all zero once taken, sound again (peak {}); the recording ran on", before.unwrap_or(0), after.unwrap_or(0)) })
    })())
}
