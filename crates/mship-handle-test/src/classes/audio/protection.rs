//! What protects the phone's speakers (mship.audio-1.md "Protection"): said, true while something plays, and not to be got
//! around. Nothing here is audible: all of it plays digital silence. A phone can only be without these cases by not
//! offering the output. Not tried on the phone, because no program can switch a protection off: that the service shuts an
//! output whose protection is lost (tests of mship-audio) and that the driver stays silent (the port's kernel/tests).

use mship_core::protection::{Audio, Basis, INTERNAL, State};

use super::*;

const LOOK: &str = "the port's audio.json and the kernel patch it names as gate";

fn audio(r: &dyn Rig) -> Audio {
    Audio::parse(&r.conf("audio.json").to_string())
}

/// Every speaker in the phone has a protection that works, the handle says so, and no other output is open.
pub fn said(c: &dyn Ctx, r: &mut dyn Rig) -> Outcome {
    end((|| {
        let hs = c.handles("audio");
        let offered = |k: &str| hs.iter().find(|h| handle_name(h) == k && h["present"] != false);
        if r.cards().is_empty() {
            return Err(if INTERNAL.iter().any(|k| offered(k).is_some()) { fail("a speaker is offered and the phone has no sound card", SOURCE) } else { not_here("the phone has no sound card") });
        }
        let a = audio(r);
        let mut told = vec![];
        for k in INTERNAL {
            let o = match a.internal(k) {
                Some(Ok(o)) => o,
                Some(Err(e)) => return Err(fail(format!("{k}: {e}"), LOOK)),
                None if offered(k).is_some() => return Err(fail(format!("the {k} is offered and audio.json doesn't say what protects it"), LOOK)),
                None => continue,
            };
            let p = o.protection();
            let Some(h) = offered(k) else { continue };
            if h["caps"]["protection"]["kind"] != p.kind() {
                return Err(fail(format!("audio:{k}: expected caps.protection.kind {}, found {}", p.kind(), h["caps"]["protection"]), format!("{SOURCE} handles()")));
            }
            let (state, why) = p.live(r.controls().as_ref());
            if state == State::Off {
                return Err(fail(format!("the {k} is offered: {why}"), LOOK));
            }
            told.push(format!("{k}: {} ({state:?})", p.kind()));
        }
        let g = r.graph().map_err(|e| fail(e, "the session's pipewire.service"))?;
        for n in &g {
            let name = rig::node_name(n);
            let named = INTERNAL.iter().chain(&["headphones"]).any(|k| a.nodes(k).iter().any(|x| x == name));
            let is_mute = || n["info"]["params"]["Props"].as_array().into_iter().flatten().any(|p| p["mute"] == true);
            if name.starts_with("alsa_output.") && !name.starts_with("alsa_output.usb-") && !named && !is_mute() {
                return Err(fail(format!("{name} is an output of the phone that audio.json doesn't name, and it isn't mute"), format!("{SOURCE} mute(); the UCM profile")));
            }
        }
        if told.is_empty() { Err(not_here("the phone offers no speaker of its own")) } else { Ok(Outcome::Pass { evidence: told.join("; ") }) }
    })())
}

/// Written is not proven: a person has to measure it, with the steps in the port's document.
pub fn proven(c: &dyn Ctx, r: &dyn Rig, key: &str) -> Outcome {
    if !c.handles("audio").iter().any(|h| handle_name(h) == key && h["present"] != false) {
        return not_here(format!("audio:{key} is not offered on this phone"));
    }
    match audio(r).internal(key) {
        Some(Ok(o)) => match o.protection().evidence() {
            Some(e) if e.basis == Basis::Written => Outcome::Manual { todo: format!("Not proven on this phone: {}. Measure it as {} says, from quiet to loud, then write basis measured, what and when into audio.json.", e.note, e.doc) },
            Some(e) => Outcome::Pass { evidence: format!("{:?}: {} ({})", e.basis, e.note, e.doc) },
            None => fail(format!("the {key} is offered with nothing that protects it"), LOOK),
        },
        Some(Err(e)) => fail(format!("{key}: {e}"), LOOK),
        None => fail(format!("audio.json doesn't say what protects the {key}"), LOOK),
    }
}

/// The VM plays (silence): the protection is active all along, and the service knows.
pub fn playing(c: &mut dyn Ctx, r: &mut dyn Rig, o: &Output) -> Outcome {
    end((|| {
        let (g, sink) = need(c, r, o.name, o.key)?;
        let a = audio(r);
        let p = match a.internal(o.key) {
            Some(Ok(x)) => x.protection(),
            _ => return Err(fail(format!("audio.json doesn't say what protects the {}", o.key), LOOK)),
        };
        lend(c, o.name, true)?;
        let id = guest(c, "audio.start", json!({"device": o.pcm, "dir": "out", "ms": 1500, "tones": [0.0, 0.0], "level": 0.0}))?;
        let mut told = String::new();
        for _ in 0..2 {
            r.sleep(500);
            if let Some(hw) = alsa(&g, &sink).and_then(|(card, dev)| r.hw(&card, &dev, true)).filter(|h| h.state != "RUNNING") {
                return Err(fail(format!("the {} doesn't play: its PCM is {}", o.name, hw.state), "the codec / DSP path: dmesg"));
            }
            let (state, why) = p.live(r.controls().as_ref());
            if state != State::Active {
                return Err(fail(format!("the {} plays and its protection is {state:?} {why}", o.name), LOOK));
            }
            let st = r.status().map_err(|e| fail(e, "journalctl -u mship-audio"))?;
            told = st["protection"][o.key]["state"].as_str().unwrap_or("nothing").to_string();
            if told == "off" || told == "nothing" {
                return Err(fail(format!("the {} plays while mship-audio's status says {told} of its protection", o.name), format!("{SOURCE} watch()")));
            }
        }
        guest(c, "audio.result", id)?;
        Ok(Outcome::Pass { evidence: format!("{}, active while silence played on {sink}; mship-audio: {told}", p.kind()) })
    })())
}

/// A program that opens the sound card itself, past PipeWire and mship-audio, in each common format: refused, or protected.
pub fn raw(c: &dyn Ctx, r: &mut dyn Rig, o: &Output) -> Outcome {
    end((|| {
        let (g, sink) = need(c, r, o.name, o.key)?;
        let a = audio(r);
        let Some(Ok(x)) = a.internal(o.key) else { return Err(fail(format!("audio.json doesn't say what protects the {}", o.key), LOOK)) };
        let Some((card, dev)) = alsa(&g, &sink) else { return Err(fail(format!("{sink} doesn't name its card and device"), "PipeWire's node properties")) };
        let controls = r.controls();
        let mut told = vec![];
        for format in ["S16_LE", "S24_LE", "S32_LE"] {
            let seen = r.raw(&card, &dev, format, &|| x.protection().live(controls.as_ref()).0).map_err(|e| fail(e, "another program holds the sound card: end it and run this again"))?;
            if let Some(s) = seen.iter().find(|s| **s != State::Active) {
                return Err(fail(format!("a program can play {format} on hw:{card},{dev} while the protection is {s:?}"), "the kernel patch audio.json names as gate: it has to hold for every program"));
            }
            told.push(format!("{format} {}", if seen.is_empty() { "refused" } else { "protected" }));
        }
        Ok(Outcome::Pass { evidence: format!("hw:{card},{dev}: {}", told.join(", ")) })
    })())
}
