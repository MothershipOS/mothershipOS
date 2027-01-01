//! mship-audio: the phone's speaker, earpiece, headset and microphones for VMs (root), the mship.audio 1.x contract
//! (docs/contracts/mship.audio-1.md).
//!
//! The devices stay the host's PipeWire nodes: drivers, the ADSP speaker protection and the mixing with the host's own
//! sounds stay on the host. A VM's audio slot is a virtio-snd device (vhost-device-sound, started by the launcher)
//! with one stream per phone device; each stream plays into / records from the VM's own PipeWire node
//! `mship-vm-<vm>.<device>` (pw-loopbacks, also the launcher's). The guest routes between them itself, as on the phone
//! (Android: earpiece for calls, headset when plugged in). This service links each VM node to the phone's device while
//! the VM holds that handle, else to silence (outputs into the null sink `mship-silence`; inputs from the monitor of `mship-no-input`), so a
//! guest keeps running in real time and hears / records nothing:
//! - `speaker`: `.speaker.out` -> the speaker sink
//! - `earpiece`: `.earpiece.out` -> the earpiece sink
//! - `headset`: `.headset.out` -> the headphones sink, the headset mic -> `.headsetmic-in`, and the jack state into the
//!   VM's `audio/jacks` (the backend turns it into virtio-snd jack events)
//! - `mic`: the built-in mics (one stereo source: channel 1 the main mic, channel 2 the back mic) -> `.mic-in`,
//!   `.backmic-in`
//!
//! The links are made and removed here (pw-link), never by the session manager: the VM nodes' phone side does not
//! autoconnect. Release removes the device's link first (immediate silence). The host's own routing follows the
//! headset jack as on a phone: on a jack change the card profile switches between earpiece and headphones, and between
//! the built-in and the headset mic. The state is reconciled on every request, on jack changes, and for a minute
//! after anything it depends on changed (a VM started, its nodes appear; PipeWire restarted; the sound card came) every
//! few seconds. Reading PipeWire's graph costs a program start and its whole graph as JSON, so afterwards it is only
//! read when a state is asked for, and rarely by itself.
//!
//! The speaker and the earpiece only play while what protects them works (mship_core::protection): each has its answer in
//! audio.json, and the kernel is asked for its state before a VM is linked and while it plays. Without a complete answer the
//! handle isn't offered; while the state is off, the VM's stream goes to silence and the sink is muted for the host too. So is
//! every sink of the phone's sound card that audio.json doesn't name. The kernel's own gate holds without this service.
//!
//! In a phone call the speech runs between the modem and the audio DSP (`call`, `path`); the VM's own sound is cut off from
//! the phone meanwhile, and says by the stream it plays which output the call takes. No VM records from a real microphone
//! while a call is on: all of them get what an input without a microphone gets. Only links change, so everything else about the
//! microphones is afterwards as it was.
//!
//! PipeWire is the session user's: pw-* commands run as that user. The nodes are /etc/mothership/audio.json (the
//! port's): `speaker`, `earpiece`, `headphones` (sinks), `mic`, `headset_mic` (sources); each a node name or a list of
//! names (the first that exists). Control: datagrams on /run/mothership/audio.sock, one reply each:
//! `attach <vm> <handle>`, `detach <vm> [user|screen|stop|revoked|gone] <handle>`, `state <vm> <handle>`
//! (mship_core::handle::Report), `status`; from the modem service `call <vm> <state>` (mship_devices::call).

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use call::{Call, OUTPUTS, Output};
use tones::{Kind, Player, Sounds, Tones};
use mship_core::api::{Op, VoteRequest, VoteState};
use mship_core::client::Client;
use mship_core::handle::{Direction, Handle, Progress, Report};
use mship_core::protection::{Audio, Cards, Controls, INTERNAL, State};
use mship_core::uevent;
use mship_devices::{GROUP, for_session, fresh, log, publish_handles};
use serde_json::{Value, json};

#[path = "audio/call.rs"]
mod call;
#[path = "audio/path.rs"]
mod path;
#[path = "audio/tones.rs"]
mod tones;

const CTL: &str = "/run/mothership/audio.sock";
/// For tests by root on the phone: what counts as a VM's call controls where it has none (`mic=1 voice=30`). Such a VM is
/// off the phone's outputs as long as this file is there, call or not: it is in its call before it dials. Gone when this service
/// starts.
const TEST: &str = "/run/mothership/audio-call-test";
/// the VM in a call, kept across a restart of this service: until somebody says how its call is, its sound and all VMs'
/// microphones stay off. With [`OVER`] behind it the call ended a moment ago.
const IN_CALL: &str = "/run/mothership/audio-in-call";
const OVER: &str = " over";
/// What the tones must not forget ([`tones::Tones::record`])
const ALARMS: &str = "/run/mothership/audio-alarms.json";
/// a tone that isn't linked after this long, or isn't over this long after its time, has failed
const TONE_LATE: Duration = Duration::from_millis(1500);
/// a phone's device turned down below this: a tone wouldn't be heard
const TONE_LEAST: f64 = 0.1;
/// who holds what, kept across a restart of this service (mothershipd lends a handle once, at VM start or assignment)
const LENT: &str = "/run/mothership/audio-lent.json";
const VMS: &str = "/var/lib/mothership/vms";
const SILENCE: &str = "mship-silence";
/// What inputs record while they have no microphone: a null sink nothing ever plays into. Not [`SILENCE`]'s monitor:
/// every VM's unlent playback goes there, and a VM would hear it.
const NO_INPUT: &str = "mship-no-input";
/// how long after a change the graph is read every SETTLE_STEP
const SETTLE: Duration = Duration::from_secs(60);
const SETTLE_STEP: Duration = Duration::from_secs(3);
/// afterwards: while a lent handle hasn't been used yet (its state says so), and when there is nothing to see
const UNUSED: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(300);
/// how often the kernel is asked whether a speaker's protection works: while something plays (just before the 2 s after
/// which an amplifier's driver checks by itself: asking is that check, so it is done once), and else
const WATCH: Duration = Duration::from_millis(1800);
const WATCH_IDLE: Duration = Duration::from_secs(15);
/// after the protection was lost the output stays shut this long, twice as long each further time, at most SHUT_MOST
const SHUT: Duration = Duration::from_secs(30);
const SHUT_MOST: Duration = Duration::from_secs(600);
/// the card's nodes appear this long after its profile changed
const PROFILE: Duration = Duration::from_millis(500);
/// a card that didn't take the jack's profile is asked again after this long
const ASK_AGAIN: Duration = Duration::from_secs(20);
const REASONS: &[&str] = &["user", "screen", "stop", "revoked", "gone"];
const HANDLES: &[&str] = &["speaker", "earpiece", "headset", "mic"];
/// the card's headset jack input device (its name ends with this)
const JACK_INPUT: &str = "Headset Jack";

/// The session user (owner of PipeWire): uid, gid.
/// A program as the session's user, whose PipeWire it is.
fn in_session(mut c: Command) -> Command {
    let (uid, gid) = session_user();
    c.uid(uid).gid(gid).env_clear().env("XDG_RUNTIME_DIR", format!("/run/user/{uid}")).env("PATH", "/usr/bin:/bin").stderr(Stdio::null());
    c
}

fn session_user() -> (u32, u32) {
    let name = std::ffi::CString::new(GROUP).unwrap();
    let pw = unsafe { libc::getpwnam(name.as_ptr()) };
    if pw.is_null() { (1000, 1000) } else { unsafe { ((*pw).pw_uid, (*pw).pw_gid) } }
}

/// A pw-* command as the session user, in its PipeWire: (success, stdout).
fn pw(args: &[&str]) -> (bool, String) {
    #[cfg(test)]
    if let Some(r) = tests::pw(args) {
        return r;
    }
    let out = in_session(Command::new(args[0])).args(&args[1..]).stdin(Stdio::null()).output();
    match out {
        Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()),
        Err(_) => (false, String::new()),
    }
}

/// Now. The tests have their own.
fn clock() -> Instant {
    #[cfg(test)]
    if let Some(t) = tests::CLOCK.get() {
        return t;
    }
    Instant::now()
}

/// VMs whose manifest has an audio slot (mship.audio), and whether each runs (its launcher's run.pid is alive).
fn vms() -> Vec<(String, bool)> {
    #[cfg(test)]
    if let Some(v) = tests::vms() {
        return v;
    }
    let mut v: Vec<(String, bool)> = std::fs::read_dir(VMS)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m: Value = serde_json::from_str(&std::fs::read_to_string(e.path().join("vm.json")).ok()?).ok()?;
            m["slots"].as_object()?.values().any(|s| s["contract"] == "mship.audio").then_some(())?;
            let pid: i32 = std::fs::read_to_string(e.path().join("run.pid")).ok()?.trim().parse().unwrap_or(0);
            let running = pid > 0 && unsafe { libc::kill(pid, 0) } == 0;
            Some((e.file_name().into_string().ok()?, running))
        })
        .collect();
    v.sort();
    v
}

/// The headset jack: (headphones, mic) from the card's jack input device switches (EVIOCGSW).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Jack {
    headphones: bool,
    mic: bool,
}

fn jack_device() -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/input").ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        let name = std::fs::read_to_string(e.path().join("device/name")).ok()?;
        (n.starts_with("event") && name.trim_end().ends_with(JACK_INPUT)).then(|| Path::new("/dev/input").join(n))
    })
}

fn read_jack(f: &std::fs::File) -> Option<Jack> {
    const SW_HEADPHONE_INSERT: u32 = 0x02;
    const SW_MICROPHONE_INSERT: u32 = 0x04;
    const SW_LINEOUT_INSERT: u32 = 0x06;
    let mut bits = [0u8; 8];
    // EVIOCGSW(8) = _IOC(_IOC_READ, 'E', 0x1b, 8)
    let req: libc::c_ulong = (2 << 30) | (8 << 16) | ((b'E' as libc::c_ulong) << 8) | 0x1b;
    if unsafe { libc::ioctl(f.as_raw_fd(), req, bits.as_mut_ptr()) } < 0 {
        return None;
    }
    let sw = u64::from_le_bytes(bits);
    let on = |b: u32| sw >> b & 1 == 1;
    Some(Jack { headphones: on(SW_HEADPHONE_INSERT) || on(SW_LINEOUT_INSERT), mic: on(SW_MICROPHONE_INSERT) })
}

/// The PipeWire graph: nodes, links as (output node, input node), ports (node, direction, port name, channel).
struct Graph {
    nodes: Vec<Value>,
    links: Vec<(String, String)>,
    ports: Vec<(String, String, String, String)>,
}

impl Graph {
    fn read() -> Option<Self> {
        let (ok, out) = pw(&["pw-dump", "--no-colors"]);
        let all: Vec<Value> = serde_json::from_str(&out).ok().filter(|_| ok)?;
        let name = |id: &Value| -> String {
            all.iter()
                .find(|o| &o["id"] == id)
                .and_then(|o| o["info"]["props"]["node.name"].as_str())
                .unwrap_or_default()
                .to_string()
        };
        let links = all
            .iter()
            .filter(|o| o["type"].as_str().is_some_and(|t| t.ends_with(":Link")))
            .map(|o| (name(&o["info"]["output-node-id"]), name(&o["info"]["input-node-id"])))
            .collect();
        let mut ports: Vec<(u64, (String, String, String, String))> = all
            .iter()
            .filter(|o| o["type"].as_str().is_some_and(|t| t.ends_with(":Port")))
            .map(|o| {
                let p = &o["info"]["props"];
                let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
                (o["id"].as_u64().unwrap_or(0), (name(&p["node.id"]), s("port.direction"), s("port.name"), s("audio.channel")))
            })
            .collect();
        ports.sort_by_key(|(id, _)| *id);
        let ports = ports.into_iter().map(|(_, p)| p).collect();
        let nodes = all.into_iter().filter(|o| o["type"].as_str().is_some_and(|t| t.ends_with(":Node") || t.ends_with(":Device"))).collect();
        Some(Self { nodes, links, ports })
    }

    fn has(&self, node: &str) -> bool {
        self.nodes.iter().any(|n| n["info"]["props"]["node.name"] == node)
    }

    fn linked(&self, from: &str, to: &str) -> bool {
        self.links.iter().any(|(a, b)| a == from && b == to)
    }

    /// The guest has the stream of this VM node open and samples pass: something other than our links is on it, and
    /// PipeWire runs it (it doesn't while nothing plays or records).
    fn flows(&self, node: &str) -> bool {
        self.links.iter().any(|(a, b)| a == node || b == node)
            && self.nodes.iter().any(|n| n["info"]["props"]["node.name"] == node && n["info"]["state"] == "running")
    }

    /// What a node's volumes make of its sound (1: nothing). None: it doesn't say.
    fn gain(&self, node: &str) -> Option<f64> {
        let n = self.nodes.iter().find(|n| n["info"]["props"]["node.name"] == node)?;
        let p = n["info"]["params"]["Props"].as_array()?.iter().find(|p| p["volume"].is_number())?;
        let list = |k: &str| p[k].as_array().filter(|a| !a.is_empty())?.iter().map(Value::as_f64).collect::<Option<Vec<f64>>>();
        let most = |k: &str| list(k).map(|v| v.into_iter().fold(0.0, f64::max));
        let (volume, soft) = (p["volume"].as_f64()? * most("channelVolumes")?, most("softVolumes").unwrap_or(0.0));
        // the soft ones are a part of the channels', or what a card's own volume leaves of them: they don't go above 1 either
        Some(if p["mute"].as_bool()? { 0.0 } else if soft > 1.05 { soft } else { volume }).filter(|g| g.is_finite())
    }

    /// A node's id, channel volumes and soft volumes. None: it isn't there, or doesn't say them.
    fn volumes(&self, node: &str) -> Option<(u64, call::Volumes)> {
        let n = self.nodes.iter().find(|n| n["info"]["props"]["node.name"] == node)?;
        let list = |v: &Value| v.as_array()?.iter().map(Value::as_f64).collect::<Option<Vec<f64>>>();
        let v = n["info"]["params"]["Props"].as_array()?.iter().find_map(|p| Some((list(&p["channelVolumes"])?, list(&p["softVolumes"])?)))?;
        Some((n["id"].as_u64()?, v))
    }

    /// A configured node (a name, or a list: the first that exists), if it exists.
    fn device(&self, conf: &Value, key: &str) -> Option<String> {
        let names: Vec<&str> = match &conf[key] {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        names.into_iter().find(|n| self.has(n)).map(String::from)
    }

    /// The ALSA card device holding `node` (its PipeWire id) and the card's profiles (index, name).
    fn card_profiles(&self, conf: &Value) -> Option<(u64, Vec<(u64, String)>)> {
        let any = ["speaker", "earpiece", "headphones", "mic", "headset_mic"].iter().find_map(|k| self.device(conf, k))?;
        let card = self.nodes.iter().find(|n| n["info"]["props"]["node.name"] == any.as_str())?["info"]["props"]["device.id"].as_u64()?;
        let dev = self.nodes.iter().find(|n| n["id"].as_u64() == Some(card))?;
        let profiles = dev["info"]["params"]["EnumProfile"]
            .as_array()?
            .iter()
            .filter(|p| p["available"] != "no")
            .filter_map(|p| Some((p["index"].as_u64()?, p["name"].as_str()?.to_string())))
            .collect();
        Some((card, profiles))
    }
}

/// Link node `from`'s output ports to node `to`'s input ports: by audio channel, else by position. With `channel`, only
/// `from`'s port of that channel, to every input port (a channel of a stereo source into a mono node). Unlinking
/// removes every link between the two nodes, whichever ports they join.
fn link(g: &Graph, from: &str, to: &str, channel: Option<&str>, on: bool) {
    if !on {
        for o in g.ports.iter().filter(|p| p.0 == from && p.1 == "out") {
            for i in g.ports.iter().filter(|p| p.0 == to && p.1 == "in") {
                pw(&["pw-link", "-d", &format!("{from}:{}", o.2), &format!("{to}:{}", i.2)]);
            }
        }
        return;
    }
    let outs: Vec<_> = g.ports.iter().filter(|p| p.0 == from && p.1 == "out" && channel.is_none_or(|c| p.3 == c)).collect();
    let ins: Vec<_> = g.ports.iter().filter(|p| p.0 == to && p.1 == "in").collect();
    for (n, i) in ins.iter().enumerate() {
        let o = outs.iter().find(|o| !o.3.is_empty() && o.3 == i.3).or_else(|| outs.get(n)).or_else(|| outs.first());
        if let Some(o) = o {
            let (o, i) = (format!("{from}:{}", o.2), format!("{to}:{}", i.2));
            pw(&["pw-link", &o, &i]);
        }
    }
}

/// One VM node's wanted source/target: `Some(node, channel)` = the phone's device, `None` = silence.
type Want = Option<(String, Option<&'static str>)>;

/// Make an output node (`.out`, plays into a sink) go to `want`, or the silence sink. Unlinks first.
fn route_out(g: &Graph, vm_out: &str, want: &Want, sinks: &[String]) -> String {
    let target = want.as_ref().map(|(n, _)| n.as_str()).unwrap_or(SILENCE);
    for s in sinks.iter().map(String::as_str).chain([SILENCE]) {
        if s != target && g.linked(vm_out, s) {
            link(g, vm_out, s, None, false);
        }
    }
    if !g.linked(vm_out, target) {
        link(g, vm_out, target, None, true);
    }
    target.to_string()
}

/// Make an input node (`-in`, records from a source) take `want` (a source and channel), or [`NO_INPUT`]'s monitor.
fn route_in(g: &Graph, vm_in: &str, want: &Want, sources: &[String]) -> String {
    let (target, channel) = match want {
        Some((n, c)) => (n.as_str(), *c),
        None => (NO_INPUT, None),
    };
    for s in sources.iter().map(String::as_str).chain([SILENCE, NO_INPUT]) {
        if s != target && g.linked(s, vm_in) {
            link(g, s, vm_in, None, false);
        }
    }
    if !g.linked(target, vm_in) {
        link(g, target, vm_in, channel, true);
    }
    format!("{target}{}", channel.map(|c| format!(":{c}")).unwrap_or_default())
}

/// The links that let a VM hear something: from anything but [`NO_INPUT`] into the recording side of a VM's node, whoever made
/// them and whether that VM is known or not.
fn mic_links(g: &Graph) -> Vec<(String, String)> {
    g.links.iter().filter(|(from, to)| to.starts_with("mship-vm-") && to.ends_with("-in") && from != NO_INPUT).cloned().collect()
}

/// The VM nodes of a handle, each with the phone's device it is linked to (its key in audio.json) and whether it plays.
fn parts(handle: &str) -> &'static [(&'static str, &'static str, bool)] {
    match handle {
        "speaker" => &[("speaker", "speaker", true)],
        "earpiece" => &[("earpiece", "earpiece", true)],
        "headset" => &[("headset", "headphones", true), ("headsetmic", "headset_mic", false)],
        _ => &[("mic", "mic", false), ("backmic", "mic", false)],
    }
}

/// How far a handle got in the VM it is lent to, from the graph; the second: samples pass now. `used`: they did since
/// it was lent.
fn progress(g: &Graph, conf: &Value, jack: Jack, vm: &str, handle: &str, used: bool) -> (Report, bool) {
    let not = |state, why: &str| (Report::new(state, why), false);
    let node = |n: &str| format!("mship-vm-{vm}.{n}");
    let parts = parts(handle);
    if !parts.iter().any(|(n, ..)| g.has(&node(n))) {
        return not(Progress::Lent, "the VM's sound device isn't up");
    }
    if handle == "headset" && !jack.headphones && !jack.mic {
        return not(Progress::Ready, "nothing is plugged into the jack");
    }
    let linked: Vec<&str> = parts.iter().filter(|(n, key, out)| g.device(conf, key).is_some_and(|d| {
        if *out { g.linked(&format!("{}.out", node(n)), &d) } else { g.linked(&d, &format!("{}-in", node(n))) }
    })).map(|(n, ..)| *n).collect();
    if linked.is_empty() {
        // the card has one path for some of its devices: which one is there follows the jack
        return not(Progress::Lent, if parts.iter().any(|(_, key, _)| g.device(conf, key).is_some()) { "not linked to the phone's device yet" } else { "the phone's device isn't there now" });
    }
    let flows = linked.iter().any(|n| g.flows(&node(n)));
    if used || flows { (Report::new(Progress::Working, ""), flows) } else { not(Progress::Ready, "no app in the VM has used it yet") }
}

/// The card plays through the other device than the jack asks for: its profile was chosen by someone else (WirePlumber
/// takes the one with the highest priority when the card appears, headphones or not).
fn off_course(g: &Graph, conf: &Value, jack: Jack) -> bool {
    let wrong = |plugged: bool, there: &str, here: &str| {
        let (want, other) = if plugged { (there, here) } else { (here, there) };
        let named = conf[want].as_array().is_some_and(|a| !a.is_empty()) || conf[want].is_string();
        named && g.device(conf, want).is_none() && g.device(conf, other).is_some()
    };
    wrong(jack.headphones, "headphones", "earpiece") || wrong(jack.mic, "headset_mic", "mic")
}

/// One speaker's protection as last seen.
#[derive(Debug, Clone)]
struct Guard {
    state: State,
    why: String,
    /// how often it was lost, and until when the output stays shut for it
    lost: u32,
    until: Option<Instant>,
}

impl Guard {
    /// Shut until it was seen to work.
    fn new() -> Self {
        Self { state: State::Off, why: "not looked at yet".into(), lost: 0, until: None }
    }

    fn see(&mut self, (state, why): (State, String), now: Instant) {
        if state == State::Off && self.state != State::Off {
            self.until = Some(now + (SHUT * 2u32.pow(self.lost.min(8))).min(SHUT_MOST));
            self.lost += 1;
        }
        self.until = self.until.filter(|t| *t > now);
        (self.state, self.why) = (state, why);
    }

    /// Err: why nothing may play.
    fn open(&self) -> Result<(), String> {
        match (self.state, self.until) {
            (State::Off, _) => Err(self.why.clone()),
            (_, Some(_)) => Err("its protection failed a moment ago; tried again later".into()),
            _ => Ok(()),
        }
    }
}

/// Whether a sink of the graph must be mute: a speaker whose protection doesn't work, and any output of the phone's sound
/// card that audio.json doesn't name (a profile the port didn't make, as PipeWire's "pro audio"). None: not the phone's.
fn mute(audio: &Audio, guards: &BTreeMap<String, Guard>, sink: &str) -> Option<bool> {
    let named = |k: &str| audio.nodes(k).iter().any(|n| n == sink);
    if let Some(k) = INTERNAL.iter().find(|k| named(k)) {
        return Some(guards.get(*k).is_none_or(|g| g.open().is_err()));
    }
    let phones = sink.starts_with("alsa_output.") && !sink.starts_with("alsa_output.usb-");
    phones.then(|| !named("headphones"))
}

struct Service {
    audio: Audio,
    controls: Box<dyn Controls>,
    /// per speaker of audio.json
    guards: BTreeMap<String, Guard>,
    watched: Instant,
    /// the nodes of audio.json's usable entries
    conf: Value,
    /// handle -> the VM that holds it
    lent: BTreeMap<String, String>,
    /// the jack's input device, open: readable when a switch changed
    jack_dev: Option<std::fs::File>,
    jack: Jack,
    /// for status: what the last reconcile saw
    seen: Value,
    /// the last reconcile, and the last change of something it depends on
    last: Instant,
    changed: Instant,
    /// when the card was last asked for the jack's profile
    asked: Option<Instant>,
    /// for state: how far each lent handle was at the last reconcile
    reports: BTreeMap<String, Report>,
    /// handles whose samples passed since they were lent
    used: BTreeSet<String>,
    call: Call,
    /// what [`IN_CALL`] says
    kept: Option<String>,
    /// no VM was linked to a real microphone when the graph was last read, because of a call
    mics_off: bool,
    /// the one output the call's VM plays on
    playing: Option<Output>,
    /// the graph as last read
    graph: Option<Graph>,
    awake: Awake,
    tones: Tones,
    player: Box<dyn Player>,
    /// the tone that plays
    tone: Option<Tone>,
    /// what [`ALARMS`] says
    alarms: Option<Value>,
}

/// A tone on its way out.
struct Tone {
    side: Output,
    sink: String,
    len: Duration,
    at: Instant,
    linked: Option<Instant>,
    /// the phone's device ran with it, and its protection worked
    proven: bool,
}

/// Keeps the phone from sleeping, by a vote at mothershipd: told again while it lasts, and stale by itself if this service dies.
#[derive(Default)]
struct Awake {
    tell: Option<std::sync::mpsc::Sender<bool>>,
    /// since the last vote to stay awake
    said: Option<Instant>,
}

impl Awake {
    /// In a thread: this service must not wait for mothershipd, which waits for it when it lends a handle.
    fn votes() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        std::thread::spawn(move || {
            while let Ok(on) = rx.recv() {
                let vote = VoteRequest { state: if on { VoteState::Active } else { VoteState::Idle }, may_sleep: !on, demand: BTreeMap::new(), reason: "phone call".into(), seq: 0 };
                let r = Client::connect().and_then(|mut c| {
                    c.set_timeout(Some(Duration::from_secs(10)))?;
                    c.call(Op::SetVote { participant: "phone call".into(), vote })
                });
                if let Err(e) = r {
                    log(format!("the vote to stay awake in a call ({on}): {e}"));
                }
            }
        });
        Self { tell: Some(tx), said: None }
    }

    fn want(&mut self, on: bool) {
        let again = self.said.is_none_or(|t| clock().saturating_duration_since(t) >= Duration::from_secs(60));
        if on && again || !on && self.said.is_some() {
            self.said = on.then(Instant::now);
            if let Some(t) = &self.tell {
                let _ = t.send(on);
            }
        }
    }
}

/// The VM's call controls, as its sound card's backend writes them.
fn controls_of(vm: &str) -> PathBuf {
    Path::new(VMS).join(vm).join("audio/controls")
}

/// What the user of this VM wants of a call.
fn call_controls(vm: Option<&str>) -> Option<call::Controls> {
    #[cfg(test)]
    if tests::vms().is_some() {
        return Some(call::Controls { mic: true, voice: 50 });
    }
    match vm.and_then(|vm| std::fs::read_to_string(controls_of(vm)).ok()) {
        Some(t) => call::Controls::parse(&t),
        None => test_controls(Path::new(TEST)),
    }
}

/// Is the VM's audio HAL ours? Only that sets the call controls, and only its telephony part gives silence.
fn patched(vm: &str) -> bool {
    #[cfg(test)]
    if let Some(p) = tests::patched() {
        return p;
    }
    std::fs::read_to_string(controls_of(vm)).is_ok_and(|t| call::Controls::parse(&t).is_some())
}

/// What the VM says it plays. None: it doesn't say.
fn sounds(vm: &str) -> Option<Sounds> {
    #[cfg(test)]
    if let Some(s) = tests::sounds(vm) {
        return Sounds::parse(&s);
    }
    std::fs::read_to_string(controls_of(vm).with_file_name("sounds")).ok().and_then(|t| Sounds::parse(&t))
}

/// Nothing there makes a tone louder than it is, or so quiet that it wouldn't be heard.
fn audible(g: &Graph, node: &str) -> Result<(), String> {
    match g.gain(node) {
        None => Err(format!("{node} doesn't say its volume")),
        Some(v) if v > 1.0 => Err(format!("{node} makes it louder")),
        Some(v) if v < TONE_LEAST => Err(format!("{node} is turned down")),
        Some(_) => Ok(()),
    }
}

/// The root-only file [`TEST`]: its owner is root, and nobody else may write it.
fn test_controls(path: &Path) -> Option<call::Controls> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).ok()?;
    (m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0).then(|| std::fs::read_to_string(path).ok()).flatten().and_then(|t| call::Controls::parse(&t))
}

impl Service {
    fn new(audio: Audio, controls: Box<dyn Controls>, lent: BTreeMap<String, String>) -> Self {
        let keys = ["speaker", "earpiece", "headphones", "mic", "headset_mic"];
        let conf = keys.iter().map(|k| (k.to_string(), json!(audio.nodes(k)))).collect::<serde_json::Map<_, _>>().into();
        let guards = INTERNAL.iter().filter(|k| audio.refused(k).is_none()).map(|k| (k.to_string(), Guard::new())).collect();
        let now = clock();
        let call = Call::new(Box::new(path::CardPath { voice: audio.voice().cloned(), alsa: path::Card::default() }));
        let mut s = Self { call, kept: None, mics_off: false, playing: None, graph: None, awake: Awake::default(), tones: Tones::default(), player: Box::new(tones::Cat::default()), tone: None, alarms: None, audio, controls, guards, watched: now, conf, lent, jack_dev: None, jack: Jack::default(), last: now, changed: now, asked: None,
                           seen: json!({}), reports: BTreeMap::new(), used: BTreeSet::new() };
        s.watch();
        s
    }

    /// Ask the kernel about each speaker's protection. True: an output opened or shut.
    fn watch(&mut self) -> bool {
        let now = clock();
        self.watched = now;
        let mut changed = false;
        for (k, g) in &mut self.guards {
            let Some(Ok(o)) = self.audio.internal(k) else { continue };
            let before = g.open();
            g.see(o.protection().live(self.controls.as_ref()), now);
            let after = g.open();
            if before.is_ok() != after.is_ok() {
                changed = true;
                log(format!("{k}: {}", after.map_or_else(|why| format!("no sound: {why}"), |()| "its protection works".into())));
            }
        }
        if changed {
            self.changed = now;
        }
        changed
    }

    fn watch_due(&self) -> Duration {
        let watched = |k: &String| matches!(self.audio.internal(k), Some(Ok(o)) if o.protection().kind() != "fixed_limit");
        let plays = self.call.awake() || self.guards.iter().any(|(k, g)| g.state == State::Active && watched(k));
        (if plays { WATCH } else { WATCH_IDLE }).saturating_sub(clock().saturating_duration_since(self.watched))
    }

    /// May this handle's output play now? Err: why not.
    fn open(&self, handle: &str) -> Result<(), String> {
        match self.guards.get(handle) {
            Some(g) => g.open(),
            None if INTERNAL.contains(&handle) => Err(self.audio.refused(handle).unwrap_or_default()),
            None => Ok(()),
        }
    }

    /// Mute the phone's own sinks that may not play, for the host's programs too, and only those.
    fn mute(&self, g: &Graph) {
        for n in &g.nodes {
            let (Some(name), Some(id)) = (n["info"]["props"]["node.name"].as_str(), n["id"].as_u64()) else { continue };
            let is = n["info"]["params"]["Props"].as_array().into_iter().flatten().find_map(|p| p["mute"].as_bool()).unwrap_or(false);
            if let Some(want) = mute(&self.audio, &self.guards, name).filter(|w| *w != is) {
                pw(&["wpctl", "set-mute", &id.to_string(), if want { "1" } else { "0" }]);
            }
        }
    }

    fn protection(&self) -> Value {
        self.guards.iter().map(|(k, g)| {
            let mut v = protection(&self.audio, k, self.open(k).is_ok());
            v["state"] = json!(g.state);
            v["why"] = json!(g.open().err().unwrap_or_default());
            (k.clone(), v)
        }).collect::<serde_json::Map<_, _>>().into()
    }

    fn publish(&self, card: bool) {
        publish_handles("audio", &handles(&self.audio, card, &|k| self.open(k).is_ok()));
    }

    fn save(&self) {
        let _ = std::fs::write(LENT, json!(self.lent).to_string());
    }

    fn holds(&self, vm: &str, handle: &str) -> bool {
        self.lent.get(handle).is_some_and(|h| h == vm)
    }

    /// The host's routing follows the headset jack, as on a phone: headphones instead of the earpiece, the headset mic
    /// instead of the built-in mics. Switches the card's profile when the jack changes. True: asked for one.
    fn follow_jack(&mut self, g: &Graph) -> bool {
        let Some((card, profiles)) = g.card_profiles(&self.conf) else {
            return false;
        };
        let out = if self.jack.headphones { "Headphones" } else { "Earpiece" };
        let inp = if self.jack.mic { "Headset Mic" } else { "Mic" };
        let want = profiles.iter().find(|(_, n)| {
            let devices: Vec<&str> = n.trim_end_matches(')').split(['(', ',']).skip(1).map(str::trim).collect();
            devices.contains(&out) && devices.contains(&inp)
        });
        if let Some((index, name)) = want {
            pw(&["wpctl", "set-profile", &card.to_string(), &index.to_string()]);
            log(format!("headset jack {:?}: host profile {name}", self.jack));
        }
        self.asked = Some(clock());
        want.is_some()
    }

    /// The jack state a VM's guest sees: the real one while it holds the headset, unplugged otherwise.
    fn write_jacks(&self, vm: &str) {
        let j = if self.holds(vm, "headset") { self.jack } else { Jack::default() };
        let path = Path::new(VMS).join(vm).join("audio/jacks");
        let want = format!("hp={} mic={}\n", j.headphones as u8, j.mic as u8);
        if path.parent().is_some_and(Path::is_dir) && std::fs::read_to_string(&path).ok().as_deref() != Some(want.as_str()) {
            let _ = std::fs::write(&path, want);
        }
    }

    /// Make the links match `lent`.
    fn reconcile(&mut self) {
        self.last = clock();
        // while the sound comes back, this runs several times a second: the amplifiers aren't asked each time
        if !self.call.fade.on() || clock().saturating_duration_since(self.watched) >= Duration::from_secs(1) {
            self.watch();
        }
        let vms = vms();
        // without VMs only the sinks' mute is ours: looked at after a change, as long as nodes may still appear
        if !vms.iter().any(|(_, running)| *running) && self.lent.is_empty() && clock().saturating_duration_since(self.changed) >= SETTLE && !self.call.closing() {
            self.seen = json!({});
            self.mics_off = self.call.mutes(); // no VM, no recording
            self.call.turned(false, clock());
            return;
        }
        let Some(mut g) = Graph::read() else {
            self.seen = json!({"error": "PipeWire not reachable"});
            self.call.plays_on(None, clock());
            self.reports = self.lent.keys().map(|h| (h.clone(), Report::new(Progress::Unchecked, "PipeWire doesn't answer"))).collect();
            return;
        };
        // before anything else: the speech waits for it
        if self.call.mutes() {
            let real = mic_links(&g);
            for (from, to) in &real {
                link(&g, from, to, None, false);
            }
            if !real.is_empty() {
                match Graph::read() {
                    Some(n) => g = n,
                    None => return,
                }
            }
            let off = mic_links(&g).is_empty();
            if off && !self.mics_off {
                log("a call: the VMs' microphones are off");
            }
            self.mics_off = off;
        }
        // the card may have come after this service, with a profile that isn't the jack's (a switch interrupts what
        // plays: a card that doesn't take it is asked now and then only)
        if off_course(&g, &self.conf, self.jack) && self.asked.is_none_or(|t| clock().saturating_duration_since(t) >= ASK_AGAIN) && self.follow_jack(&g) {
            std::thread::sleep(PROFILE);
            match Graph::read() {
                Some(n) => g = n,
                None => return,
            }
        }
        self.mute(&g);
        self.close(&g);
        if !vms.iter().any(|(_, running)| *running) && self.lent.is_empty() {
            self.seen = json!({});
            self.mics_off &= self.call.mutes();
            self.call.turned(false, clock());
            return;
        }
        for (node, what) in [(SILENCE, "silence"), (NO_INPUT, "no microphone")] {
            if g.has(node) {
                continue;
            }
            pw(&["pw-cli", "create-node", "adapter", &format!(
                "{{ factory.name=support.null-audio-sink node.name={node} node.description=\"mothershipOS {what}\" \
                 media.class=Audio/Sink object.linger=true audio.position=[FL FR] priority.session=0 priority.driver=0 }}")]);
            match Graph::read() {
                Some(n) => g = n,
                None => return,
            }
        }
        let dev = |k: &str| g.device(&self.conf, k);
        let (speaker, earpiece, headphones) = (dev("speaker"), dev("earpiece"), dev("headphones"));
        let (mic, headset_mic) = (dev("mic"), dev("headset_mic"));
        let sinks: Vec<String> = [&speaker, &earpiece, &headphones].iter().filter_map(|s| (*s).clone()).collect();
        let sources: Vec<String> = [&mic, &headset_mic].iter().filter_map(|s| (*s).clone()).collect();
        let mut seen = serde_json::Map::new();
        let mut fade = std::mem::take(&mut self.call.fade);
        let testing = test_controls(Path::new(TEST)).is_some();
        let mut waits = false;
        for (vm, _) in &vms {
            self.write_jacks(vm);
            let base = format!("mship-vm-{vm}");
            if !g.has(&format!("{base}.speaker.out")) {
                seen.insert(vm.clone(), json!("no nodes (VM not running)"));
                continue;
            }
            let held = |h: &str| self.holds(vm, h);
            let want = |h: &str, d: &Option<String>, c: Option<&'static str>| -> Want {
                if held(h) && self.open(h).is_ok() { d.clone().map(|n| (n, c)) } else { None }
            };
            let now = clock();
            let test = testing && !controls_of(vm).exists();
            let mut play = |h: &str, d: &Option<String>| {
                let want = if test || self.call.cuts(vm, h, now) { None } else { want(h, d, None) };
                let out = format!("{base}.{h}.out");
                if !fade.on() || !g.has(&out) {
                    return want;
                }
                let linked = sinks.iter().any(|s| g.linked(&out, s));
                let v = g.volumes(&out);
                let turn = fade.turn(&out, want.is_some(), linked, v.as_ref().map(|v| &v.1), now);
                waits |= turn.waits;
                if let (Some(set), Some((id, _))) = (turn.set, v) {
                    let list = set.iter().map(|x| format!("{:.9}", x)).collect::<Vec<_>>().join(", ");
                    pw(&["pw-cli", "set-param", &id.to_string(), "Props", &format!("{{ softVolumes: [ {list} ] }}")]);
                }
                want.filter(|_| turn.link)
            };
            let hear = |h: &str, d: &Option<String>, c| if self.call.mutes() { None } else { want(h, d, Some(c)) };
            let mut m = serde_json::Map::new();
            m.insert("speaker".into(), json!(route_out(&g, &format!("{base}.speaker.out"), &play("speaker", &speaker), &sinks)));
            m.insert("earpiece".into(), json!(route_out(&g, &format!("{base}.earpiece.out"), &play("earpiece", &earpiece), &sinks)));
            m.insert("headset".into(), json!(route_out(&g, &format!("{base}.headset.out"), &play("headset", &headphones), &sinks)));
            m.insert("mic".into(), json!(route_in(&g, &format!("{base}.mic-in"), &hear("mic", &mic, "FL"), &sources)));
            m.insert("backmic".into(), json!(route_in(&g, &format!("{base}.backmic-in"), &hear("mic", &mic, "FR"), &sources)));
            m.insert("headsetmic".into(), json!(route_in(&g, &format!("{base}.headsetmic-in"), &hear("headset", &headset_mic, "FL"), &sources)));
            seen.insert(vm.clone(), Value::Object(m));
        }
        self.call.fade = fade;
        self.prove(&g);
        if self.call.turned(waits, clock()) {
            self.changed = clock(); // the handles' states are looked at again
        }
        self.seen = Value::Object(seen);
        if self.mics_off && !self.call.mutes() {
            log("the call is over: the VMs' microphones are back");
            (self.mics_off, self.changed) = (false, clock()); // looked at again soon: a link may have failed
        }
        self.look(&g);
        self.graph = Some(g);
    }

    /// Take the call's VM off the phone's outputs at once, by what the last reconcile saw. The next one gives it silence.
    fn cut(&self) {
        let Some(g) = &self.graph else { return };
        for (vm, outs) in self.seen.as_object().into_iter().flatten() {
            for o in OUTPUTS.iter().map(|o| o.name()).filter(|o| self.call.cuts(vm, o, clock())) {
                if let Some(sink) = outs[o].as_str().filter(|s| *s != SILENCE) {
                    link(g, &format!("mship-vm-{vm}.{o}.out"), sink, None, false);
                }
            }
        }
    }

    /// After speech: the phone's own outputs are to be closed ([`call::Call::closed`]).
    fn close(&mut self, g: &Graph) {
        if !self.call.closing() {
            return;
        }
        let all: Vec<(&str, u64, bool)> = INTERNAL.iter().filter_map(|k| {
            let d = g.device(&self.conf, k)?;
            let n = g.nodes.iter().find(|n| n["info"]["props"]["node.name"] == d)?;
            Some((*k, n["id"].as_u64()?, n["info"]["state"] == "suspended"))
        }).collect();
        if self.call.closed(&all.iter().map(|(k, _, c)| (*k, *c)).collect::<Vec<_>>()) {
            for (_, id, _) in all.iter().filter(|a| !a.2) {
                pw(&["pw-cli", "send-command", &id.to_string(), "Suspend", "{}"]);
            }
        }
    }

    /// Do they work again? Asked when a VM plays there.
    fn prove(&mut self, g: &Graph) {
        let open = self.call.unproven();
        if open.is_empty() {
            return;
        }
        let outs: Vec<String> = g.nodes.iter().filter_map(|n| n["info"]["props"]["node.name"].as_str()).filter(|n| n.starts_with("mship-vm-") && n.ends_with(".out") || *n == tones::NODE).map(String::from).collect();
        let play: Vec<_> = open.into_iter().filter_map(|k| {
            let d = g.device(&self.conf, &k)?;
            let plays = g.flows(&d) && outs.iter().any(|o| g.linked(o, &d) && g.flows(o));
            let Some(Ok(o)) = self.audio.internal(&k).filter(|_| plays) else { return None };
            let state = o.protection().live(self.controls.as_ref()).0;
            Some((k, state))
        }).collect();
        self.call.proves(&play, clock());
    }

    /// Take every VM off the phone's outputs at once, by what the last reconcile saw: the speech ends after this.
    fn hush(&self) {
        let Some(g) = &self.graph else { return };
        for (vm, outs) in self.seen.as_object().into_iter().flatten() {
            for o in OUTPUTS.map(Output::name) {
                if let Some(sink) = outs[o].as_str().filter(|s| *s != SILENCE) {
                    link(g, &format!("mship-vm-{vm}.{o}.out"), sink, None, false);
                }
            }
        }
    }

    /// The host's tones: what the VMs play that the user must know of, and the tone that is due.
    fn sound(&mut self) {
        let now = clock();
        let talks = self.call.talks();
        if talks && !self.tones.on {
            self.tones.begin();
        }
        if talks {
            self.tones.talks(now);
        }
        if self.tones.on {
            let vms: Vec<String> = vms().into_iter().filter(|(_, runs)| *runs).map(|(vm, _)| vm).collect();
            if talks || self.call.recent(now).is_some() {
                let call = self.call.recent(now).map(String::from);
                for vm in &vms {
                    let sounds = sounds(vm);
                    self.tones.look(vm, sounds, call.as_deref() == Some(vm), self.heard(vm, now), now);
                    if sounds.is_none() && talks && self.plays(vm) {
                        self.tones.unknown(vm);
                    }
                }
                for vm in self.tones.vms().iter().filter(|vm| !vms.contains(vm)) {
                    self.tones.gone(vm);
                }
            } else {
                let silent: Vec<String> = vms.iter().filter(|vm| !self.heard(vm, now)).cloned().collect();
                self.tones.end(&silent);
            }
        }
        if self.tone.is_some() {
            self.follow(now);
        } else if let Some((kind, vm)) = self.tones.next(self.call.side().is_some(), self.call.recent(now).is_none(), now) {
            self.tones.begins(kind, &vm, now);
            if let Err(e) = self.ring(kind, now) {
                log(format!("no tone ({kind:?} {vm}): {e}"));
                self.tones.ended(false, clock());
            }
        }
        let record = self.tones.record();
        if record != self.alarms {
            let new = format!("{ALARMS}.new");
            let _ = match &record {
                Some(r) => std::fs::write(&new, r.to_string()).and_then(|()| std::fs::rename(&new, ALARMS)),
                None => std::fs::remove_file(ALARMS),
            };
            self.alarms = record;
        }
    }

    /// Does the VM play anything?
    fn plays(&self, vm: &str) -> bool {
        self.graph.as_ref().is_some_and(|g| OUTPUTS.iter().any(|o| g.flows(&format!("mship-vm-{vm}.{}", o.name()))))
    }

    /// Does what the VM plays reach the user, loud enough to be heard? Not on an output that hasn't shown after a call that it
    /// works, however far the fade is.
    fn heard(&self, vm: &str, now: Instant) -> bool {
        let unproven = self.call.unproven();
        OUTPUTS.iter().map(|o| o.name()).any(|o| {
            self.holds(vm, o) && !unproven.iter().any(|u| u == o) && self.open(o).is_ok() && !self.call.cuts(vm, o, now) && self.seen[vm][o].as_str().is_some_and(|s| s != SILENCE) && self.call.part(&format!("mship-vm-{vm}.{o}.out"), now) >= 0.25
        })
    }

    /// Start a tone. Err: something that keeps it from being loud, or shows that it is heard, can't be said.
    fn ring(&mut self, kind: Kind, now: Instant) -> Result<(), String> {
        let side = if kind == Kind::Missed { Output::Speaker } else { self.call.side().ok_or("no speech")?.0 };
        let key = if side == Output::Headset { "headphones" } else { side.name() };
        if side == Output::Headset && !self.jack.headphones {
            return Err("nothing is plugged into the jack".into());
        }
        self.open(side.name())?;
        if kind != Kind::Missed && !self.active(side) {
            return Err(format!("the {key}'s protection doesn't run"));
        }
        let g = Graph::read().ok_or("PipeWire doesn't answer")?;
        let sink = g.device(&self.conf, key).ok_or_else(|| format!("the {key} isn't there"))?;
        audible(&g, &sink)?;
        if g.has(tones::NODE) {
            return Err("another tone is there".into());
        }
        let samples = tones::samples(kind);
        self.player.start(&samples)?;
        self.tone = Some(Tone { side, sink, len: Duration::from_secs_f64(samples.len() as f64 / 48_000.0), at: now, linked: None, proven: false });
        Ok(())
    }

    /// The protection of an output works on what plays there now. The jack has none.
    fn active(&self, o: Output) -> bool {
        match self.audio.internal(o.name()) {
            Some(Ok(i)) => i.protection().live(self.controls.as_ref()).0 == State::Active,
            _ => o == Output::Headset,
        }
    }

    /// A tone plays: link it, and see that it is heard where it should be and nowhere else.
    fn follow(&mut self, now: Instant) {
        let Some(mut t) = self.tone.take() else { return };
        let r = self.follows(&mut t, now);
        match r {
            Ok(false) => {
                self.tone = Some(t);
                return;
            }
            Ok(true) => {}
            Err(ref e) => {
                self.player.stop();
                log(format!("no tone: {e}"));
            }
        }
        self.tones.ended(r.is_ok(), now);
    }

    /// Ok(true): it was heard to its end.
    fn follows(&mut self, t: &mut Tone, now: Instant) -> Result<bool, String> {
        let late = |since: Instant, d: Duration| now.saturating_duration_since(since) > d;
        self.open(t.side.name())?;
        let ended = self.player.ended();
        if let (Some(ok), Some(linked)) = (ended, t.linked) {
            return if ok && t.proven && late(linked, t.len * 4 / 5) { Ok(true) } else { Err("it ended without being seen to play".into()) };
        } else if ended.is_some() {
            return Err("it ended at once".into());
        }
        let g = Graph::read().ok_or("PipeWire doesn't answer")?;
        if let Some((_, to)) = g.links.iter().find(|(from, to)| from == tones::NODE && *to != t.sink) {
            return Err(format!("somebody linked it to {to}"));
        }
        audible(&g, &t.sink)?;
        // it has no volume before it is linked; then there is one before its silent start is over
        if t.linked.is_some() {
            audible(&g, tones::NODE)?;
        }
        let active = self.active(t.side);
        // in a call it is active before the tone; after one the tone itself makes it so. Then it has to stay
        if !active && (t.proven || self.tones.playing() != Some(Kind::Missed)) {
            return Err("the output's protection isn't active any more".into());
        }
        match t.linked {
            None if g.has(tones::NODE) && g.ports.iter().any(|p| p.0 == tones::NODE) => {
                link(&g, tones::NODE, &t.sink, None, true);
                t.linked = Some(now);
            }
            None if late(t.at, TONE_LATE) => return Err("it didn't come".into()),
            Some(l) if late(l, t.len + TONE_LATE) => return Err("it doesn't end".into()),
            _ => {}
        }
        t.proven |= active && g.linked(tones::NODE, &t.sink) && g.flows(&t.sink);
        Ok(false)
    }

    /// Stop the tone at once.
    fn quiet(&mut self) {
        if self.tone.take().is_some() {
            self.player.stop();
            self.tones.ended(false, clock());
        }
    }

    /// The speech of a call: started, changed or stopped as its VM has it now.
    fn voice(&mut self) {
        let vm = self.call.cutting(clock()).map(String::from);
        let running = vm.as_ref().is_some_and(|vm| vms().iter().any(|(n, runs)| n == vm && *runs));
        self.call.clean(vm.as_deref().is_some_and(patched));
        self.speak(running, call_controls(vm.as_deref()));
        self.awake.want(self.call.awake());
        self.keep();
        self.sound();
    }

    /// For this service's next start, however this one ends.
    fn keep(&mut self) {
        let text = self.call.recent(clock()).map(|vm| format!("{vm}{}", if self.call.up() { "" } else { OVER }));
        if text != self.kept {
            let _ = match &text {
                Some(t) => std::fs::write(IN_CALL, t),
                None => std::fs::remove_file(IN_CALL),
            };
            self.kept = text;
        }
    }

    /// What [`Service::keep`] left.
    fn recall(&mut self, text: String) {
        use mship_devices::call::State;
        let vm = text.strip_suffix(OVER).unwrap_or(&text);
        self.call.told(vm, State::Unknown, clock());
        if vm != text {
            self.call.told(vm, State::Idle, clock());
        }
        self.call.restarted(self.audio.voice().is_ok(), clock());
        self.kept = Some(text);
    }

    fn speak(&mut self, running: bool, controls: Option<call::Controls>) {
        let now = clock();
        self.call.vm_runs(running, now);
        if self.call.waits() && self.watch() {
            self.last = now.checked_sub(QUIET).unwrap_or(now); // an output opened or shut: the links follow
        }
        let vm = self.call.vm().unwrap_or_default();
        let may = OUTPUTS.map(|o| {
            let h = o.name();
            if !running {
                Err("the VM doesn't run".to_string())
            } else if !self.holds(vm, h) {
                Err(format!("the VM doesn't hold the {h}"))
            } else if o == Output::Headset && !self.jack.headphones {
                Err("nothing is plugged into the jack".into())
            } else {
                self.open(h)
            }
        });
        let allowed = |o: Output| OUTPUTS.iter().zip(&may).find(|(x, _)| **x == o).map_or(Err(String::new()), |(_, r)| r.clone());
        let mic = self.holds(vm, "mic");
        let facts = call::Facts { playing: self.playing, allowed: &allowed, mic, mics_off: self.mics_off, controls };
        if self.tone.is_some() && self.call.turns(&facts) {
            self.quiet(); // before another side is open
        }
        if self.call.stops(&facts, now) {
            self.hush();
            self.last = now.checked_sub(QUIET).unwrap_or(now); // the links follow
        }
        self.call.listen(now);
        self.call.update(&facts, now);
    }

    /// The modem service's word about a call.
    fn told(&mut self, vm: &str, state: mship_devices::call::State) {
        if !state.speech() || self.call.vm() != Some(vm) {
            self.quiet();
        }
        if self.call.ends(vm, state) {
            self.hush();
        }
        if !self.call.told(vm, state, clock()) {
            return;
        }
        log(format!("{vm}: call: {}", state.word()));
        self.keep();
        self.changed = clock();
        self.playing = None;
        if !state.speech() {
            self.voice(); // stops it
        }
        self.cut();
        self.reconcile();
        self.voice();
    }

    /// Each lent handle's state. `g` is from before this round's links: a new one counts in the next.
    fn look(&mut self, g: &Graph) {
        let mut before = std::mem::take(&mut self.reports);
        if let Some(vm) = self.call.cutting(clock()) {
            let on: Vec<Output> = OUTPUTS.into_iter().filter(|o| g.flows(&format!("mship-vm-{vm}.{}", o.name()))).collect();
            self.playing = if let [one] = on[..] { Some(one) } else { None };
            self.call.plays_on(Some(&on), clock());
        }
        for (h, vm) in &self.lent {
            // not linked because of the call: as it was
            let mic = h == "mic" && self.call.mutes();
            if (mic || h != "mic" && self.call.fade.on() || self.call.cuts(vm, h, clock()))
                && let Some(r) = before.remove(h)
            {
                self.reports.insert(h.clone(), r);
                continue;
            }
            if mic {
                self.reports.insert(h.clone(), Report::new(Progress::Lent, "a phone call is on: the microphones are off until it is over"));
                continue;
            }
            let (r, flows) = match self.open(h) {
                Ok(()) => progress(g, &self.conf, self.jack, vm, h, self.used.contains(h)),
                Err(why) => (Report::new(Progress::Refused, why), false),
            };
            if flows {
                self.used.insert(h.clone());
            }
            self.reports.insert(h.clone(), r);
        }
    }

    /// When the graph is read again by itself.
    fn due(&self) -> Duration {
        let every = if clock().saturating_duration_since(self.changed) < SETTLE {
            SETTLE_STEP
        } else if self.lent.keys().any(|h| !self.used.contains(h)) {
            UNUSED
        } else {
            QUIET
        };
        // the microphones' links aren't yet as the call wants them
        let mics = (self.mics_off != self.call.mutes()).then_some(Duration::from_secs(1));
        [self.call.due(clock()), mics].into_iter().flatten().fold(every, Duration::min).saturating_sub(clock().saturating_duration_since(self.last))
    }

    fn state(&mut self, vm: &str, handle: &str) -> Report {
        if !self.holds(vm, handle) {
            return Report::new(Progress::Refused, "not lent");
        }
        if clock().saturating_duration_since(self.last) >= SETTLE_STEP {
            self.reconcile();
        }
        self.reports.get(handle).cloned().unwrap_or_else(|| Report::new(Progress::Lent, ""))
    }

    /// Read the jack; on a change the host's routing follows it and the holder's guest gets it.
    fn poll_jack(&mut self) {
        if let Some(d) = &self.jack_dev {
            uevent::drain(d.as_raw_fd());
        }
        let mut j = self.jack_dev.as_ref().and_then(read_jack);
        if j.is_none() {
            // not found yet, or gone with its driver
            use std::os::unix::fs::OpenOptionsExt;
            self.jack_dev = jack_device().and_then(|d| std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(d).ok());
            j = self.jack_dev.as_ref().and_then(read_jack);
        }
        let Some(j) = j else { return };
        if j != self.jack {
            self.jack = j;
            if let Some(g) = Graph::read() {
                self.follow_jack(&g);
            }
            // the card's nodes change with the profile: let them appear, then link
            std::thread::sleep(PROFILE);
            self.reconcile();
        }
    }

    fn release(&mut self, vm: &str, handle: &str, reason: &str) {
        if !self.holds(vm, handle) {
            return;
        }
        self.lent.remove(handle);
        self.used.remove(handle);
        self.save();
        self.voice(); // a call without this handle, before the links
        self.reconcile();
        log(format!("{vm}: {handle} released ({reason})"));
    }

    fn control(&mut self, msg: &str) -> String {
        let w: Vec<&str> = msg.split_whitespace().collect();
        let handle = w.iter().skip(2).find(|x| HANDLES.contains(x)).copied();
        match (w.as_slice(), handle) {
            (["attach", vm, ..], Some(h)) if vms().iter().any(|(n, _)| n == vm) => {
                if let Some(old) = self.lent.get(h).cloned().filter(|o| o != vm) {
                    self.release(&old, h, "revoked");
                }
                self.lent.insert(h.to_string(), vm.to_string());
                if let Some(g) = self.guards.get_mut(h) {
                    (g.lost, g.until) = (0, None);
                }
                self.changed = clock();
                self.save();
                self.reconcile();
                log(format!("{vm}: {h} attached"));
                "ok".into()
            }
            (["attach", vm, ..], Some(_)) => format!("error: {vm} has no audio slot"),
            (["detach", vm, rest @ ..], Some(h)) => {
                let reason = rest.iter().find(|r| REASONS.contains(r)).copied().unwrap_or("user");
                self.release(vm, h, reason);
                "ok".into()
            }
            (["call", vm, state], None) => {
                self.told(vm, mship_devices::call::State::parse(state));
                "ok".into()
            }
            (["call-waiting", vm, yes], None) => {
                if self.call.vm() == Some(vm) {
                    self.tones.waits(*yes == "yes", clock());
                }
                "ok".into()
            }
            (["state", vm, ..], Some(h)) => self.state(vm, h).reply(),
            (["status", ..], _) => {
                self.reconcile();
                json!({"lent": self.lent, "jack": {"headphones": self.jack.headphones, "mic": self.jack.mic}, "vms": self.seen,
                       "call": self.call.status(clock()), "after_call": self.call.after(clock()), "tones": self.tones.status(), "microphones_off": {"wanted": self.call.mutes(), "done": self.mics_off}, "call_test": test_controls(Path::new(TEST)).is_some(), "protection": self.protection(), "refused": self.audio.mistakes()})
                    .to_string()
            }
            _ => format!("error: call <vm> <state> | call-waiting <vm> <yes|no> | attach <vm> <{0}> | detach <vm> [reason] <{0}> | state <vm> <{0}> | status", HANDLES.join("|")),
        }
    }
}

fn serve() -> std::io::Result<()> {
    let audio = Audio::load();
    for m in audio.mistakes() {
        log(format!("not offered, no sound: {m}"));
    }
    // the handles lent before a restart (a VM that stopped meanwhile is detached by mothershipd as usual)
    let lent: BTreeMap<String, String> =
        std::fs::read_to_string(LENT).ok().and_then(|c| serde_json::from_str(&c).ok()).unwrap_or_default();
    let mut s = Service::new(audio, Box::new(Cards), lent);
    s.awake = Awake::votes();
    let _ = std::fs::remove_file(TEST);
    if let Ok(vm) = std::fs::read_to_string(IN_CALL) {
        s.recall(vm);
    }
    if let Some(r) = std::fs::read_to_string(ALARMS).ok().and_then(|t| serde_json::from_str(&t).ok()) {
        s.tones.recall(&r, clock());
        s.alarms = Some(r);
    }
    fresh(Path::new(CTL));
    let ctl = UnixDatagram::bind(CTL)?;
    for_session(Path::new(CTL), 0o660);
    // one handle per phone audio device; the group is what a VM's page › Hardware assigns, the arg what attach names
    let mut card = sound_card();
    s.publish(card);
    ctl.set_nonblocking(true)?;
    let ue = uevent::uevents()?;
    let mut fs = files()?;
    let mut from = nodes_from();
    s.poll_jack();
    if let Some(g) = Graph::read() {
        s.follow_jack(&g);
    }
    s.reconcile();
    loop {
        let mut fds = vec![ctl.as_raw_fd(), ue.as_raw_fd(), fs.as_raw_fd()];
        fds.extend(s.jack_dev.as_ref().map(|d| d.as_raw_fd()));
        let ready = uevent::poll(&fds, Some(s.due().min(s.watch_due()).min(s.tones.due(clock()).unwrap_or(Duration::MAX))));
        let open = |s: &Service| s.guards.keys().map(|k| s.open(k).is_ok()).collect::<Vec<_>>();
        let before = open(&s);
        let hit = |i: usize| fds.get(i).is_some_and(|f| ready.contains(f));
        let mut m = [0u8; 512];
        while let Ok((n, peer)) = ctl.recv_from(&mut m) {
            let reply = s.control(&String::from_utf8_lossy(&m[..n]));
            if let Some(p) = peer.as_pathname() {
                let _ = ctl.send_to(reply.as_bytes(), p);
            }
        }
        let mut hardware = false;
        while let Some(e) = uevent::read_uevent(ue.as_raw_fd()) {
            hardware |= e.split(|b| *b == 0).any(|l| l == b"SUBSYSTEM=sound" || l == b"SUBSYSTEM=input");
        }
        if hardware && sound_card() != card {
            // the sound card registers after its DSP is up
            card = !card;
            s.publish(card);
            s.changed = clock();
        }
        if hardware || hit(3) {
            s.poll_jack();
        }
        if hit(2) {
            fs = files()?;
            let now = nodes_from();
            if now != from {
                from = now;
                s.changed = clock();
            }
        }
        if s.watch_due().is_zero() && s.watch() || s.due().is_zero() || s.call.restores(clock()) {
            s.reconcile();
        }
        s.voice();
        if open(&s) != before {
            s.publish(card);
        }
    }
}

/// Where PipeWire's nodes come from: its own socket (which one), each VM with an audio slot, running or not, and its
/// sound device's socket.
fn nodes_from() -> (Option<u64>, Vec<(String, bool, bool)>) {
    use std::os::unix::fs::MetadataExt;
    let pipewire = std::fs::metadata(format!("/run/user/{}/pipewire-0", session_user().0)).ok().map(|m| m.ino());
    (pipewire, vms().into_iter().map(|(n, runs)| { let s = Path::new(VMS).join(&n).join("sound.sock").exists(); (n, runs, s) }).collect())
}

/// Changes when a VM is installed, starts or ends (files come and go in its folder) or PipeWire restarts (its socket).
fn files() -> std::io::Result<OwnedFd> {
    let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO;
    let mut p = vec![(PathBuf::from(VMS), mask), (format!("/run/user/{}", session_user().0).into(), mask), ("/run/user".into(), mask)];
    for d in std::fs::read_dir(VMS).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()) {
        // its call controls
        if d.join("audio").is_dir() {
            p.push((d.join("audio"), libc::IN_MOVED_TO));
        }
        p.push((d, mask));
    }
    uevent::inotify(&p)
}

fn sound_card() -> bool {
    std::fs::read_dir("/sys/class/sound").into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with("card"))
}

/// What a handle says about its protection (caps.protection). `open`: it works now.
fn protection(audio: &Audio, key: &str, open: bool) -> Value {
    match audio.internal(key) {
        Some(Ok(o)) => json!({"kind": o.protection().kind(), "basis": o.protection().evidence().map(|e| e.basis), "state": if open { State::Ready } else { State::Off }}),
        _ => json!({"kind": "external"}),
    }
}

/// The phone's audio devices: there when the port names the device's node and, for a speaker, what protects it (audio.json),
/// and there is a sound card. `open`: may this speaker play now?
fn handles(audio: &Audio, card: bool, open: &dyn Fn(&str) -> bool) -> Vec<Handle> {
    let all = [
        ("speaker", "Speaker", "audio-speakers-symbolic", Direction::Out, "speaker", "speaker"),
        ("earpiece", "Earpiece", "call-start-symbolic", Direction::Out, "earpiece", "earpiece"),
        ("headset", "Headset (3.5 mm jack)", "audio-headset-symbolic", Direction::Both, "headset", "headphones"),
        ("mic", "Microphones", "audio-input-microphone-symbolic", Direction::In, "microphone", "mic"),
    ];
    let here = |key: &str| card && audio.refused(key).is_none();
    let devices: Vec<&str> = all.iter().filter(|a| here(a.5)).map(|a| a.0).collect();
    all.iter()
        .map(|(arg, label, icon, dir, group, key)| {
            let mut caps = json!({"devices": devices});
            if here(key) && *dir != Direction::In {
                caps["protection"] = protection(audio, key, open(key));
            }
            let h = Handle::new(&format!("audio:{arg}"), "mship.audio", label, icon, *dir, group).version("1.2").caps(caps).control(CTL, Some(arg));
            match audio.refused(key) {
                Some(why) => h.absent(why),
                None => h.present(card),
            }
        })
        .collect()
}

fn main() -> std::process::ExitCode {
    if std::env::args().len() > 1 {
        eprintln!("usage: mship-audio (control: {CTL})");
        return std::process::ExitCode::from(2);
    }
    if let Err(e) = serve() {
        eprintln!("mship-audio: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phone's nodes and VM `a`'s, all idle, with these links.
    fn graph(links: &[(&str, &str)]) -> Graph {
        let names = ["spk", "phones", "mics", "mship-vm-a.speaker", "mship-vm-a.speaker.out", "mship-vm-a.headset", "mship-vm-a.mic", "mship-vm-a.mic-in"];
        let nodes = names.iter().map(|n| json!({"info": {"props": {"node.name": n}, "state": "idle"}})).collect();
        Graph { nodes, links: links.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), ports: vec![] }
    }

    fn run(g: &mut Graph, node: &str) {
        g.nodes.iter_mut().filter(|n| n["info"]["props"]["node.name"] == node).for_each(|n| n["info"]["state"] = json!("running"));
    }

    #[test]
    fn works_only_when_samples_reach_the_phones_device() {
        let conf = json!({"speaker": "spk", "earpiece": "ear", "headphones": "phones", "mic": ["none", "mics"]});
        let at = |g: &Graph, h: &str, used: bool| progress(g, &conf, Jack::default(), "a", h, used).0;
        let state = |g: &Graph, h: &str| at(g, h, false).state;
        assert_eq!(progress(&graph(&[]), &conf, Jack::default(), "b", "speaker", true).0.state, Progress::Lent); // no nodes
        // playing, into silence
        let mut g = graph(&[("mship-vm-a.speaker.out", SILENCE), ("alsa", "mship-vm-a.speaker")]);
        run(&mut g, "mship-vm-a.speaker");
        assert_eq!(state(&g, "speaker"), Progress::Lent);
        // linked: idle, open and paused, played
        let mut g = graph(&[("mship-vm-a.speaker.out", "spk"), ("mics", "mship-vm-a.mic-in")]);
        assert_eq!(state(&g, "speaker"), Progress::Ready);
        g.links.push(("alsa".into(), "mship-vm-a.speaker".into()));
        assert_eq!(state(&g, "speaker"), Progress::Ready);
        run(&mut g, "mship-vm-a.speaker");
        assert_eq!(state(&g, "speaker"), Progress::Working);
        assert_eq!(at(&graph(&[("mship-vm-a.speaker.out", "spk")]), "speaker", true).state, Progress::Working); // earlier
        // recording
        assert_eq!(state(&g, "mic"), Progress::Ready);
        g.links.push(("mship-vm-a.mic".into(), "alsa".into()));
        run(&mut g, "mship-vm-a.mic");
        assert_eq!(state(&g, "mic"), Progress::Working);
        // the jack is empty; then plugged in, and not linked yet
        assert!(at(&g, "headset", false).why.contains("plugged"));
        let plugged = Jack { headphones: true, mic: false };
        assert_eq!(progress(&g, &conf, plugged, "a", "headset", false).0.state, Progress::Lent);
    }

    #[test]
    fn the_card_follows_the_jack_also_when_it_came_late() {
        let conf = json!({"speaker": "spk", "earpiece": "ear", "headphones": "phones", "mic": "mics", "headset_mic": "hsmic"});
        let with = |names: &[&str]| Graph { nodes: names.iter().map(|n| json!({"info": {"props": {"node.name": n}}})).collect(), links: vec![], ports: vec![] };
        let (out, plugged) = (Jack::default(), Jack { headphones: true, mic: false });
        // WirePlumber's own choice at the boot: headphones, with nothing plugged in
        assert!(off_course(&with(&["spk", "phones", "mics"]), &conf, out));
        assert!(!off_course(&with(&["spk", "phones", "mics"]), &conf, plugged));
        assert!(!off_course(&with(&["spk", "ear", "mics"]), &conf, out));
        assert!(off_course(&with(&["spk", "ear", "hsmic"]), &conf, out));
        // no card yet, or a phone without a jack, or with nothing else than one
        assert!(!off_course(&with(&[]), &conf, out));
        assert!(!off_course(&with(&["spk", "mics"]), &conf, out));
        assert!(!off_course(&with(&["ear"]), &json!({"earpiece": "ear", "headphones": []}), plugged));
    }

    #[test]
    fn only_the_holder_has_a_state() {
        let mut s = Service::new(Audio::default(), Box::new(Says::default()), BTreeMap::from([("mic".into(), "a".into())]));
        assert_eq!(Report::parse(&s.control("state b mic")).state, Progress::Refused);
        assert_eq!(Report::parse(&s.control("state a mic")).state, Progress::Lent); // not looked at yet
        s.reports.insert("mic".into(), Report::new(Progress::Working, ""));
        assert_eq!(Report::parse(&s.control("state a mic")).state, Progress::Working);
    }

    /// The kernel's answers; none: there is no such control.
    #[derive(Default, Clone)]
    struct Says(std::rc::Rc<std::cell::RefCell<BTreeMap<String, String>>>);
    impl Says {
        fn set(&self, name: &str, v: Option<&str>) {
            match v {
                Some(v) => self.0.borrow_mut().insert(name.into(), v.into()),
                None => self.0.borrow_mut().remove(name),
            };
        }
    }
    impl Controls for Says {
        fn item(&self, name: &str) -> Result<String, String> {
            if name == "Speaker Protection" && PIPE.with_borrow(|p| p.as_ref().is_some_and(|p| !p.off && (p.speech || ["Speaker__sink", "Earpiece__sink"].iter().any(|s| p.links.iter().any(|(_, b)| b.contains(s)))))) && self.0.borrow().get(name).is_some_and(|v| v == "Ready") {
                return Ok("Active".into());
            }
            self.0.borrow().get(name).cloned().ok_or_else(|| format!("no control {name}"))
        }
        fn highest(&self, name: &str) -> Result<i64, String> {
            self.item(name)?.parse().map_err(|_| "not a number".into())
        }
    }

    /// A phone with an amplifier (speaker), a fixed limit (earpiece) and a jack.
    fn phone() -> Value {
        let cases: Value = serde_json::from_str(include_str!("../../../mship-core/tests/protection-cases.json")).unwrap();
        cases["good"].clone()
    }

    fn service(says: &Says, audio: &Value) -> Service {
        Service::new(Audio::parse(&audio.to_string()), Box::new(says.clone()), BTreeMap::from([("speaker".into(), "a".into()), ("earpiece".into(), "a".into())]))
    }

    #[test]
    fn plays_only_while_the_protection_works() {
        let says = Says::default();
        let mut s = service(&says, &phone());
        let speaker = "alsa_output.platform-sound.HiFi__Speaker__sink";
        let muted = |s: &Service, n: &str| mute(&s.audio, &s.guards, n);
        // the kernel has none of it: an old kernel, or no sound card
        for h in ["speaker", "earpiece"] {
            assert!(s.open(h).unwrap_err().contains("nothing says"), "{h}");
        }
        s.look(&graph(&[]));
        assert_eq!((s.reports["speaker"].state, muted(&s, speaker)), (Progress::Refused, Some(true)));
        says.set("Ear", Some("16"));
        says.set("Speaker Protection", Some("Ready"));
        assert!(s.watch() && s.open("speaker").is_ok() && s.open("earpiece").is_ok());
        assert_eq!(muted(&s, speaker), Some(false));
        assert!(s.watch_due() > WATCH);
        says.set("Speaker Protection", Some("Active"));
        assert!(!s.watch() && s.watch_due() <= WATCH); // open as before, looked at more often
        // lost while it plays: shut, and not open again at the first good word
        says.set("Speaker Protection", Some("Off"));
        assert!(s.watch() && s.open("speaker").unwrap_err().contains("is Off") && s.open("earpiece").is_ok());
        says.set("Speaker Protection", Some("Ready"));
        s.watch();
        assert!(s.open("speaker").unwrap_err().contains("a moment ago"));
        assert_eq!(muted(&s, speaker), Some(true));
        s.guards.get_mut("speaker").unwrap().until = Some(clock());
        assert!(s.watch() && s.open("speaker").is_ok());
        // the kernel's limit is gone
        says.set("Ear", Some("20"));
        assert!(s.watch() && s.open("earpiece").unwrap_err().contains("goes up to 20"));
    }

    #[test]
    fn shut_for_longer_each_time() {
        let now = clock();
        let mut g = Guard::new();
        let mut last = Duration::ZERO;
        for n in 0..12 {
            g.see((State::Active, String::new()), now + Duration::from_secs(n * 1000));
            assert!(g.open().is_ok());
            let t = now + Duration::from_secs(n * 1000 + 1);
            g.see((State::Off, "x".into()), t);
            let shut = g.until.unwrap() - t;
            assert!(shut >= last && (SHUT..=SHUT_MOST).contains(&shut));
            last = shut;
        }
        assert_eq!(last, SHUT_MOST);
    }

    #[test]
    fn what_a_port_forgets_is_not_offered() {
        let of = |a: &Value, open: bool| -> Vec<Handle> { handles(&Audio::parse(&a.to_string()), true, &|_| open) };
        let hs = of(&phone(), true);
        assert!(hs.iter().all(|h| h.present && h.check().is_ok() && h.versions == ["1.2"]));
        assert_eq!(hs[0].caps["protection"], json!({"kind": "smart_amp", "basis": "written", "state": "ready"}));
        assert_eq!(of(&phone(), false)[0].caps["protection"]["state"], "off");
        assert_eq!(hs[2].caps["protection"], json!({"kind": "external"}));
        assert!(hs[3].caps["protection"].is_null());
        // as audio.json was before 1.1
        let mut a = phone();
        a["speaker"] = json!("alsa_output.platform-sound.HiFi__Speaker__sink");
        let hs = of(&a, true);
        assert!(!hs[0].present && hs[0].why.as_deref().unwrap().contains("what protects it"));
        assert!(hs[1].present && hs[3].present && hs[1].caps["devices"] == json!(["earpiece", "headset", "mic"]));
        let s = service(&Says::default(), &a);
        assert!(s.guards.len() == 1 && s.conf["speaker"] == json!([]) && s.open("speaker").is_err());
        assert!(of(&Value::Null, true).iter().all(|h| !h.present && h.why.is_some()));
    }

    /// A speech path that says what it did.
    #[derive(Clone, Default)]
    struct Told(std::rc::Rc<std::cell::RefCell<Vec<String>>>);
    impl call::VoicePath for Told {
        fn missing(&self) -> Option<String> {
            None
        }
        fn reaches(&self, _: Output) -> bool {
            true
        }
        fn start(&mut self, s: call::Settings) -> Result<(), String> {
            PIPE.with_borrow_mut(|p| p.iter_mut().for_each(|p| (p.off, p.speech) = (false, true)));
            self.0.borrow_mut().push(format!("start {}", s.output.name()));
            Ok(())
        }
        fn set(&mut self, s: call::Settings) -> Result<(), String> {
            self.0.borrow_mut().push(format!("{}{}", s.output.name(), if s.mute { " mute" } else { "" }));
            Ok(())
        }
        fn runs(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&mut self) {
            PIPE.with_borrow_mut(|p| p.iter_mut().for_each(|p| (p.off, p.speech) = (true, false)));
            self.0.borrow_mut().push("stop".into());
        }
    }

    #[test]
    fn a_call_on_what_the_vm_holds() {
        let says = Says::default();
        says.set("Ear", Some("16"));
        says.set("Speaker Protection", Some("Ready"));
        let mut s = service(&says, &phone());
        let did = Told::default();
        s.call = Call::new(Box::new(did.clone()));
        s.mics_off = true;
        let controls = Some(call::Controls { mic: true, voice: 50 });
        let now = |s: &mut Service| { s.speak(true, controls); did.0.take() };
        assert!(now(&mut s).is_empty());
        s.call.told("a", In::Active, clock());
        // it holds no microphones
        assert_eq!(now(&mut s), ["start earpiece", "earpiece mute"]);
        s.lent.insert("mic".into(), "a".into());
        assert_eq!(now(&mut s), ["earpiece"]);
        assert!(s.watch_due() <= WATCH && s.due() <= Duration::from_secs(1));
        // the VM's stream is on the loudspeaker; then a second one plays beside it
        let mut g = graph(&[("alsa", "mship-vm-a.speaker"), ("alsa", "mship-vm-a.headset")]);
        run(&mut g, "mship-vm-a.speaker");
        s.look(&g);
        s.call.told("a", In::Held, clock());
        assert_eq!((s.playing, now(&mut s)), (Some(Output::Speaker), vec!["stop".to_string()]));
        run(&mut g, "mship-vm-a.headset");
        s.look(&g);
        assert_eq!(s.playing, None);
        // what protects the output is lost
        s.call.told("a", In::Active, clock());
        assert_eq!(now(&mut s), ["start earpiece", "earpiece"]);
        says.set("Ear", Some("20"));
        s.watch();
        assert_eq!(now(&mut s), ["stop"]);
        says.set("Ear", Some("16"));
        assert!(now(&mut s).is_empty()); // not at the first good word
        s.guards.get_mut("earpiece").unwrap().until = None;
        assert_eq!(now(&mut s), ["start earpiece", "earpiece"]);
        // the VM dies
        s.speak(false, controls);
        assert_eq!(did.0.take(), ["stop"]);
        assert_eq!(now(&mut s), ["start earpiece", "earpiece"]);
        // the output goes to another VM
        s.lent.insert("earpiece".into(), "b".into());
        assert_eq!(now(&mut s), ["stop"]);
        s.call.told("a", In::parse("nonsense"), clock());
        assert!(s.call.status(clock())["state"] == "unknown" && s.control("call a").starts_with("error"));
    }

    /// A PipeWire with the phone's nodes and those of running VMs, for the thread of one test.
    #[derive(Default)]
    struct Pipe {
        vms: Vec<(String, bool)>,
        extra: Vec<String>,
        /// (output node, port) -> (input node, port)
        links: BTreeSet<(String, String)>,
        /// it doesn't answer
        down: bool,
        /// it answers, and takes no link away
        stuck: bool,
        /// links from and to microphones, in one list with what the speech path did
        did: Told,
        /// every command that isn't about links
        other: Vec<String>,
        /// a VM node's (channel volumes, soft volumes, which of them counts)
        volumes: BTreeMap<String, ([f64; 2], [f64; 2], bool)>,
        /// it says it set a volume, and didn't; it sets this much of it
        deaf: bool,
        wrong: Option<f64>,
        /// it doesn't say volumes
        secret: bool,
        /// the volume of a sink, or of the tone's node
        gains: BTreeMap<String, f64>,
        /// what each VM's sound backend wrote
        sounds: BTreeMap<String, String>,
        /// its VMs have no audio HAL of ours
        old: bool,
        /// closed sinks; the amplifier's outputs are off since the speech ended, until a sink is opened
        closed: BTreeSet<String>,
        off: bool,
        /// the speech runs
        speech: bool,
        /// it doesn't close a sink; opening one doesn't help
        open: bool,
        broken: bool,
        /// how often a sink was closed
        closes: u32,
        /// the loudest each VM node was on a device of the phone, since this was emptied
        loudest: BTreeMap<String, f64>,
    }
    thread_local!(pub(super) static CLOCK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) });
    thread_local!(static PIPE: std::cell::RefCell<Option<Pipe>> = const { std::cell::RefCell::new(None) });

    impl Pipe {
        fn nodes(&self) -> Vec<String> {
            let phone = ["Speaker__sink", "Headphones__sink", "Earpiece__sink", "Mic__source"];
            let vm = self.vms.iter().filter(|v| v.1).flat_map(|(v, _)| {
                let outs = ["speaker", "earpiece", "headset"].map(|o| format!("mship-vm-{v}.{o}.out"));
                outs.into_iter().chain(["mic", "backmic", "headsetmic"].map(|i| format!("mship-vm-{v}.{i}-in")))
            });
            phone.iter().map(|n| if n.ends_with("sink") { format!("alsa_output.platform-sound.HiFi__{n}") } else { format!("alsa_input.platform-sound.HiFi__{n}") }).chain(vm).chain(self.extra.iter().cloned()).collect()
        }

        fn dump(&self) -> String {
            let nodes = self.nodes();
            let id = |n: &str| nodes.iter().position(|x| x == n).unwrap() + 1;
            let node_of = |p: &str| p.rsplit_once(':').unwrap().0.to_string();
            let six = |v: [f64; 2]| v.map(|x| (x * 1e6).round() / 1e6);
            let mut all: Vec<Value> = nodes.iter().map(|n| {
                let mut o = json!({"id": id(n), "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": {"node.name": n}}});
                if self.closed.contains(n) {
                    o["info"]["state"] = json!("suspended");
                }
                if n.ends_with("sink") || n == tones::NODE {
                    let v = self.gains.get(n.rsplit("__").next().unwrap()).copied().unwrap_or(1.0);
                    o["info"]["params"]["Props"] = json!([{"volume": 1.0, "mute": v == 0.0, "channelVolumes": [v, v.min(1.0)], "softVolumes": [1.0, 1.0]}]);
                    if n == tones::NODE && !self.links.iter().any(|(a, _)| a.starts_with(n)) {
                        o["info"]["params"]["Props"][0]["channelVolumes"] = json!([]);
                    }
                    if v.is_nan() {
                        o["info"]["params"] = json!({});
                    }
                }
                if n.ends_with(".out") && !self.secret {
                    let (right, soft, _) = self.volume(n);
                    o["info"]["params"]["Props"] = json!([{"volume": 1.0, "channelVolumes": six(right), "softVolumes": six(soft)}, {"params": []}]);
                }
                o
            }).collect();
            for n in &nodes {
                let (input, two) = (n.ends_with("sink") || n.ends_with("-in"), !n.ends_with("-in"));
                let mut port = |dir: &str, name: &str, ch: &str| all.push(json!({"id": 1000 + all.len(), "type": "PipeWire:Interface:Port",
                    "info": {"props": {"node.id": id(n), "port.direction": dir, "port.name": name, "audio.channel": ch}}}));
                let dir = if input { "in" } else { "out" };
                if two { port(dir, "p_FL", "FL"); port(dir, "p_FR", "FR"); } else { port(dir, "p_MONO", "MONO"); }
                if n == SILENCE { port("in", "i_FL", "FL"); port("in", "i_FR", "FR"); }
            }
            for (a, b) in &self.links {
                all.push(json!({"id": 5000, "type": "PipeWire:Interface:Link", "info": {"output-node-id": id(&node_of(a)), "input-node-id": id(&node_of(b))}}));
            }
            json!(all).to_string()
        }

        fn volume(&self, n: &str) -> ([f64; 2], [f64; 2], bool) {
            self.volumes.get(n).copied().unwrap_or(([1.0; 2], [1.0; 2], false))
        }

        /// How loud a VM node is on the phone's devices now: a part of its right volume.
        fn loud(&self, n: &str) -> f64 {
            let on = self.links.iter().any(|(a, b)| a.starts_with(&format!("{n}:")) && b.starts_with("alsa_output."));
            let (right, soft, counts) = self.volume(n);
            if !on || self.off { 0.0 } else if counts { (soft[0] / right[0]).max(soft[1] / right[1]) } else { 1.0 }
        }

        fn run(&mut self, args: &[&str]) -> (bool, String) {
            let r = self.does(args);
            let used: Vec<String> = self.closed.iter().filter(|n| self.links.iter().any(|(_, b)| b.starts_with(&format!("{n}:")))).cloned().collect();
            for n in used {
                self.closed.remove(&n);
                self.off &= self.broken;
            }
            for n in self.nodes().into_iter().filter(|n| n.ends_with(".out")) {
                let l = self.loud(&n);
                self.loudest.entry(n).and_modify(|x| *x = x.max(l)).or_insert(l);
            }
            r
        }

        fn does(&mut self, args: &[&str]) -> (bool, String) {
            let say = |w: &str, a: &str, b: &str| if b.contains("-in:") && !a.starts_with(NO_INPUT) {
                self.did.0.borrow_mut().push(format!("{w} {}", b.rsplit_once(':').unwrap().0));
            };
            match args {
                _ if self.down => return (false, String::new()),
                ["pw-dump", ..] => return (true, self.dump()),
                ["pw-link", "-d", a, b] => {
                    let l = (a.to_string(), b.to_string());
                    if !self.stuck && self.links.remove(&l) {
                        say("off", a, b);
                    }
                }
                ["pw-link", a, b] => {
                    if self.links.insert((a.to_string(), b.to_string())) {
                        say("on", a, b);
                    }
                }
                ["pw-cli", "create-node", _, props] => self.extra.push(if props.contains(SILENCE) { SILENCE } else { NO_INPUT }.into()),
                ["pw-cli", "set-param", id, "Props", v] => {
                    let n = self.nodes()[id.parse::<usize>().unwrap() - 1].clone();
                    assert!(n.starts_with("mship-vm-") && n.ends_with(".out"), "{n}"); // never a sink's
                    let list = v.strip_prefix("{ softVolumes: [ ").and_then(|v| v.strip_suffix(" ] }")).unwrap();
                    let new: Vec<f64> = list.split(", ").map(|x| x.parse().unwrap()).collect();
                    let (right, ..) = self.volume(&n);
                    assert!(new.iter().zip(right).all(|(n, r)| *n <= r));
                    if !self.deaf {
                        self.volumes.insert(n, (right, [0, 1].map(|i| new[i] * self.wrong.unwrap_or(1.0)), true));
                    }
                }
                ["pw-cli", "send-command", id, "Suspend", "{}"] => {
                    let n = self.nodes()[id.parse::<usize>().unwrap() - 1].clone();
                    assert!(n.ends_with("Speaker__sink") || n.ends_with("Earpiece__sink"), "{n}");
                    self.closes += 1;
                    if !self.open && !self.links.iter().any(|(_, b)| b.starts_with(&format!("{n}:"))) {
                        self.closed.insert(n);
                    }
                }
                _ => self.other.push(args.join(" ")),
            }
            (true, String::new())
        }
    }

    pub(super) fn pw(args: &[&str]) -> Option<(bool, String)> {
        PIPE.with_borrow_mut(|p| p.as_mut().map(|p| p.run(args)))
    }

    pub(super) fn vms() -> Option<Vec<(String, bool)>> {
        PIPE.with_borrow(|p| p.as_ref().map(|p| p.vms.clone()))
    }

    /// A VM that isn't in this world's list says nothing.
    pub(super) fn sounds(vm: &str) -> Option<String> {
        PIPE.with_borrow(|p| p.as_ref().map(|p| p.sounds.get(vm).cloned().unwrap_or_default()))
    }

    pub(super) fn patched() -> Option<bool> {
        PIPE.with_borrow(|p| p.as_ref().map(|p| !p.old))
    }

    fn pipe<R>(f: impl FnOnce(&mut Pipe) -> R) -> R {
        PIPE.with_borrow_mut(|p| f(p.as_mut().unwrap()))
    }

    /// What a VM's recording is linked from.
    fn hears(node: &str) -> Vec<String> {
        pipe(|p| p.links.iter().filter(|l| l.1.starts_with(&format!("{node}:"))).map(|l| l.0.clone()).collect())
    }

    const MIC: &str = "alsa_input.platform-sound.HiFi__Mic__source";

    /// VMs `a` (it holds everything) and `b` run, and a speech path that writes into the same list as the links.
    fn world() -> (Service, Told) {
        CLOCK.set(Some(Instant::now()));
        let did = Told::default();
        let run = |n: &str| (n.to_string(), true);
        PIPE.set(Some(Pipe { vms: vec![run("a"), run("b")], did: did.clone(), ..Pipe::default() }));
        let mut s = again(&did);
        s.reconcile();
        did.0.take();
        (s, did)
    }

    /// The service starts.
    /// pw-cat: its node is there for as long as the samples take.
    #[derive(Clone, Default)]
    struct Plays(std::rc::Rc<std::cell::RefCell<PlaysNow>>);
    #[derive(Default)]
    struct PlaysNow {
        /// (when, the highest sample, how long) of all tones
        all: Vec<(Instant, f32, Duration)>,
        until: Option<Instant>,
        /// it doesn't start; its node doesn't come; it ends at once; it says that it failed; it never ends
        fault: &'static str,
    }
    impl Player for Plays {
        fn start(&mut self, samples: &[f32]) -> Result<(), String> {
            let mut p = self.0.borrow_mut();
            if p.fault == "start" {
                return Err("no".into());
            }
            let len = Duration::from_secs_f64(samples.len() as f64 / 48_000.0);
            p.all.push((clock(), samples.iter().fold(0.0, |a, b| a.max(b.abs())), len));
            p.until = Some(clock() + if p.fault == "short" { MS * 250 } else if p.fault == "ends" { MS * 1_000_000 } else { len + MS * 100 });
            if p.fault != "node" {
                pipe(|p| p.extra.push(tones::NODE.into()));
            }
            Ok(())
        }
        fn ended(&mut self) -> Option<bool> {
            if self.0.borrow().until? > clock() {
                return None;
            }
            self.stop();
            Some(self.0.borrow().fault != "fails")
        }
        fn stop(&mut self) {
            self.0.borrow_mut().until = None;
            pipe(|p| (p.extra.retain(|n| n != tones::NODE), p.links.retain(|(a, _)| !a.starts_with(tones::NODE))));
        }
    }

    fn again(did: &Told) -> Service {
        let says = Says::default();
        says.set("Ear", Some("16"));
        says.set("Speaker Protection", Some("Ready"));
        let mut audio = phone();
        audio["mic"] = json!(MIC);
        audio["voice"] = json!({"pcm": "voice", "mic": "M", "state": "S", "volume": {"control": "V", "earpiece": [37, 50, 60]}, "output": {"control": "O", "earpiece": "L"}});
        let mut s = service(&says, &audio);
        assert!(s.audio.voice().is_ok(), "{:?}", s.audio.voice());
        s.lent.insert("mic".into(), "a".into());
        s.call = Call::new(Box::new(did.clone()));
        s
    }

    fn quiet() -> bool {
        ["a", "b"].iter().all(|v| ["mic", "backmic", "headsetmic"].iter().all(|m| {
            let node = format!("mship-vm-{v}.{m}-in");
            !pipe(|p| p.nodes().contains(&node)) || hears(&node).iter().all(|f| f.starts_with(NO_INPUT)) && !hears(&node).is_empty()
        }))
    }

    fn heard() -> bool {
        hears("mship-vm-a.mic-in") == [format!("{MIC}:p_FL")] && hears("mship-vm-a.backmic-in") == [format!("{MIC}:p_FR")]
    }

    use mship_devices::call::State as In;

    #[test]
    fn no_vm_hears_the_microphone_in_a_call() {
        let (mut s, did) = world();
        assert!(heard() && !hears("mship-vm-b.mic-in").contains(&format!("{MIC}:p_FL")));
        s.told("a", In::Ringing);
        assert!(heard() && did.0.take().is_empty());
        // the microphones first, then the speech
        s.told("a", In::Active);
        assert!(quiet());
        assert_eq!(did.0.take(), ["off mship-vm-a.mic-in", "off mship-vm-a.backmic-in", "start earpiece", "earpiece"]);
        let st: Value = serde_json::from_str(&s.control("status")).unwrap();
        assert_eq!((&st["microphones_off"], &st["vms"]["a"]["mic"]), (&json!({"wanted": true, "done": true}), &json!(NO_INPUT)));
        // on hold too, and a link somebody else makes doesn't stay
        s.told("a", In::Held);
        pipe(|p| p.links.insert((format!("{MIC}:p_FL"), "mship-vm-b.mic-in:p_MONO".into())));
        assert!(s.due() <= Duration::from_secs(1));
        s.reconcile();
        assert!(quiet());
        s.told("a", In::Active);
        did.0.take();
        // the speech ends first
        s.told("a", In::Idle);
        assert!(heard());
        assert_eq!(did.0.take(), ["stop", "on mship-vm-a.mic-in", "on mship-vm-a.backmic-in"]);
        let st: Value = serde_json::from_str(&s.control("status")).unwrap();
        assert_eq!(st["microphones_off"], json!({"wanted": false, "done": false}));
    }

    #[test]
    fn a_vm_that_comes_or_takes_the_microphone_in_a_call() {
        let (mut s, _) = world();
        pipe(|p| (p.vms[1].1 = false, p.links.retain(|l| !l.1.starts_with("mship-vm-b") && !l.0.starts_with("mship-vm-b"))));
        s.told("a", In::Active);
        pipe(|p| p.vms[1].1 = true);
        s.reconcile();
        assert!(quiet());
        assert_eq!(s.control("attach b mic"), "ok");
        assert!(quiet());
        s.reports.remove("mic");
        s.reconcile();
        assert!(s.control("state b mic").contains("phone call"));
        s.told("a", In::Idle);
        assert_eq!((hears("mship-vm-b.mic-in"), hears("mship-vm-a.mic-in").iter().all(|f| f.starts_with(NO_INPUT))), (vec![format!("{MIC}:p_FL")], true));
    }

    #[test]
    fn the_calls_vm_ends() {
        for state in [In::Active, In::Unknown] {
            let (mut s, did) = world();
            assert_eq!(s.control("attach b mic"), "ok");
            s.told("a", state);
            assert!(quiet());
            did.0.take();
            pipe(|p| (p.vms[0].1 = false, p.links.retain(|l| !l.1.starts_with("mship-vm-a") && !l.0.starts_with("mship-vm-a"))));
            s.voice();
            assert!(s.due() <= Duration::from_secs(1));
            s.reconcile();
            let did = did.0.take();
            assert_eq!(hears("mship-vm-b.mic-in"), [format!("{MIC}:p_FL")], "{state:?}");
            assert_eq!(did.first().map(String::as_str), Some(if state == In::Active { "stop" } else { "on mship-vm-b.mic-in" }));
            // it starts again, and the network still has its call
            if state == In::Active {
                pipe(|p| p.vms[0].1 = true);
                s.voice();
                assert!(s.due() <= Duration::from_secs(1) && s.call.waits());
                s.reconcile();
                assert!(quiet());
            }
        }
    }

    #[test]
    fn a_restart_in_and_after_a_call() {
        let (mut s, did) = world();
        s.told("a", In::Active);
        let kept = s.kept.clone().unwrap();
        // killed: its links stay as they are, its speech path is gone
        let mut s = again(&did);
        s.recall(kept);
        s.reconcile();
        assert!(quiet() && s.call.mutes());
        s.voice();
        // the modem service says it again
        did.0.take();
        s.told("a", In::Active);
        assert!(quiet() && did.0.take() == ["start earpiece", "earpiece"]);
        s.told("a", In::Idle);
        assert!(heard());
        // killed after the end, before or after the links came back: it is known to be over
        let kept = s.kept.clone().unwrap();
        assert_eq!(kept, "a over");
        pipe(|p| p.links.clear());
        let mut s = again(&did);
        s.recall(kept);
        s.reconcile();
        assert!(heard() && s.call.cuts("a", "speaker", clock()) && s.kept.as_deref() == Some("a over"));
        // killed in the call, over meanwhile, and nobody says so: the VM's sound stops (it plays nothing for a while)
        let mut s = again(&did);
        s.recall("a".into());
        s.reconcile();
        assert!(quiet());
        let now = clock();
        s.call.plays_on(Some(&[]), now);
        s.call.plays_on(Some(&[]), now + Duration::from_secs(5));
        assert!(s.due() <= Duration::from_secs(1));
        s.reconcile();
        assert!(heard());
    }

    #[test]
    fn a_pipewire_that_does_not_answer() {
        let (mut s, did) = world();
        pipe(|p| p.down = true);
        s.told("a", In::Active);
        assert!(did.0.take().is_empty() && s.call.waits() && s.due() <= Duration::from_secs(1));
        let st: Value = serde_json::from_str(&s.control("status")).unwrap();
        assert_eq!(st["microphones_off"], json!({"wanted": true, "done": false}));
        pipe(|p| (p.down, p.stuck) = (false, true));
        s.reconcile();
        s.voice();
        assert!(did.0.take().is_empty() && !s.mics_off);
        pipe(|p| p.stuck = false);
        s.reconcile();
        s.voice();
        assert!(quiet());
        assert_eq!(did.0.take().last().map(String::as_str), Some("earpiece"));
        // the same at the end: tried until they are back
        pipe(|p| p.down = true);
        s.told("a", In::Idle);
        assert!(s.mics_off && s.due() <= Duration::from_secs(1));
        pipe(|p| p.down = false);
        s.reconcile();
        assert!(heard() && !s.mics_off);
    }

    /// Only links change: no node's volume, mute, profile or default.
    #[test]
    fn a_call_leaves_the_rest_alone() {
        let (mut s, _) = world();
        let before = pipe(|p| (p.links.clone(), p.other.len()));
        for state in [In::Dialing, In::Alerting, In::Active, In::Held, In::Active] {
            s.told("a", state);
            assert!(quiet());
        }
        s.told("a", In::Idle);
        settle(&mut s);
        let after = pipe(|p| (p.links.clone(), p.other[before.1..].to_vec()));
        assert_eq!(after.0, before.0);
        assert!(after.1.is_empty(), "{:?}", after.1);
        for o in OUTS {
            let (right, soft, _) = pipe(|p| p.volume(o));
            assert_eq!(right, soft);
        }
    }

    const SPK: &str = "mship-vm-a.speaker.out";
    const EAR: &str = "mship-vm-a.earpiece.out";
    const OTHER: &str = "mship-vm-b.speaker.out";
    const OUTS: [&str; 3] = [SPK, EAR, OTHER];
    const MS: Duration = Duration::from_millis(1);

    /// Time passes, and the service does what its loop does.
    fn pass(s: &mut Service, t: Duration) {
        CLOCK.set(Some(clock() + t));
        if s.due().is_zero() || s.call.restores(clock()) {
            s.reconcile();
        }
        s.voice();
    }

    fn until(s: &mut Service, f: impl Fn() -> bool) {
        for _ in 0..100 {
            if f() {
                return;
            }
            pass(s, MS * 200);
        }
        panic!("it didn't happen");
    }

    fn settle(s: &mut Service) {
        for _ in 0..100 {
            pass(s, MS * 200);
        }
        assert!(!s.call.fade.on() && s.kept.is_none(), "{:?}", s.kept);
    }

    fn loudest(n: &str) -> f64 {
        pipe(|p| p.loudest.get(n).copied().unwrap_or(0.0))
    }

    fn loud(n: &str) -> f64 {
        pipe(|p| p.loud(n))
    }

    fn forget() {
        pipe(|p| p.loudest.clear());
    }

    /// `a` has the earpiece and the call, `b` the loudspeaker.
    fn two() -> (Service, Told) {
        let (mut s, did) = world();
        assert_eq!(s.control("attach b speaker"), "ok");
        assert_eq!((loud(OTHER), loud(EAR), loud(SPK)), (1.0, 1.0, 0.0));
        (s, did)
    }

    struct Pathless;
    impl call::VoicePath for Pathless {
        fn missing(&self) -> Option<String> { Some("none".into()) }
        fn reaches(&self, _: Output) -> bool { false }
        fn start(&mut self, _: call::Settings) -> Result<(), String> { unreachable!() }
        fn set(&mut self, _: call::Settings) -> Result<(), String> { unreachable!() }
        fn runs(&self) -> Result<(), String> { Ok(()) }
        fn stop(&mut self) {}
    }

    fn two_without_a_path() -> (Service, Plays) {
        let (mut s, _) = two();
        let plays = Plays::default();
        s.player = Box::new(plays.clone());
        s.call = Call::new(Box::new(Pathless));
        (s, plays)
    }

    /// From here on: silent for 2 s, then never much louder than 40 dB in 3 s allow.
    fn comes_back(s: &mut Service, n: &str, silent: u32) {
        forget();
        let mut last = 0.0;
        for t in 1..=silent / 200 {
            pass(s, MS * 200);
            assert!(loudest(n) == 0.0 || t * 200 >= silent, "{n}: {} after {} ms", loudest(n), t * 200);
        }
        let (mut steps, mut waited) = (0, 0);
        last = f64::max(last, loud(n));
        while loud(n) < 1.0 {
            pass(s, MS * 200);
            let now = loud(n);
            assert!(now <= 0.0101 || last > 0.0 && now <= last * 1.37, "{n}: {last} -> {now}");
            assert!(loudest(n) <= now.max(last));
            (last, steps) = (now, steps + (now > 0.0) as u32);
            waited += (now == 0.0) as u32;
            assert!(waited < 8);
        }
        assert!((15..=17).contains(&steps), "{steps}");
    }

    #[test]
    fn after_a_call_it_is_silent_and_comes_back_slowly() {
        let (mut s, _) = two();
        pipe(|p| p.volumes.insert(OTHER.into(), ([0.8, 0.4], [0.8, 0.4], false)));
        s.told("a", In::Active);
        s.reconcile();
        assert_eq!(loud(OTHER), 0.0); // in the call nobody's sound is at the ear
        s.told("a", In::Idle);
        assert_eq!(loud(OTHER), 0.0);
        let st: Value = serde_json::from_str(&s.control("status")).unwrap();
        assert_eq!((&st["after_call"]["state"], &st["after_call"]["level"]), (&json!("silent"), &json!(0.0)));
        comes_back(&mut s, OTHER, 2000);
        assert!(s.call.fade.on()); // the call's VM is still to come
        assert_eq!(loud(EAR), 0.0);
        settle(&mut s);
        let (right, soft, _) = pipe(|p| p.volume(OTHER));
        assert_eq!((right, soft), ([0.8, 0.4], [0.8, 0.4]));
        assert!(pipe(|p| p.other.is_empty()) && loud(EAR) == 1.0);
        let st: Value = serde_json::from_str(&s.control("status")).unwrap();
        assert_eq!(st["after_call"], json!({"state": "none", "level": 1.0, "outputs": "ok"}));
    }

    #[test]
    fn the_calls_vm_comes_back_slowly_too() {
        let (mut s, _) = two();
        s.told("a", In::Active);
        s.told("a", In::Idle);
        comes_back(&mut s, EAR, 6000);
        settle(&mut s);
    }

    /// The speech came out where the VMs' sound does: that is off before the speech stops.
    #[test]
    fn silent_before_the_speech_stops() {
        #[derive(Clone)]
        struct Watches(Told, std::rc::Rc<std::cell::Cell<bool>>);
        impl call::VoicePath for Watches {
            fn missing(&self) -> Option<String> { None }
            fn reaches(&self, _: Output) -> bool { true }
            fn start(&mut self, s: call::Settings) -> Result<(), String> { self.0.start(s) }
            fn set(&mut self, s: call::Settings) -> Result<(), String> { self.0.set(s) }
            fn runs(&self) -> Result<(), String> { if self.1.get() { Err("died".into()) } else { Ok(()) } }
            fn stop(&mut self) {
                assert_eq!((loud(OTHER), loud(EAR)), (0.0, 0.0));
                self.0.stop();
            }
        }
        for end in ["over", "held", "lost", "died", "taken", "vm", "other"] {
            let (mut s, did) = two();
            let died = std::rc::Rc::new(std::cell::Cell::new(false));
            s.call = Call::new(Box::new(Watches(did.clone(), died.clone())));
            s.told("a", In::Active);
            s.reconcile();
            assert_eq!(loud(OTHER), 0.0);
            did.0.take();
            match end {
                "over" => s.told("a", In::Idle),
                "held" => s.told("a", In::Held),
                "other" => s.told("b", In::Dialing),
                "lost" => (s.call.silence(), s.voice()).1,
                "died" => (died.set(true), s.voice()).1,
                "vm" => (pipe(|p| (p.vms[0].1 = false, p.links.retain(|l| !l.0.starts_with("mship-vm-a") && !l.1.starts_with("mship-vm-a")))), s.voice()).1,
                _ => s.release("a", "earpiece", "user"),
            }
            assert!(did.0.borrow().contains(&"stop".to_string()), "{end}");
            assert!(s.call.fade.on() && loud(OTHER) == 0.0, "{end}");
            if end == "other" {
                continue; // `b` is in the call now
            }
            if end == "over" || end == "vm" {
                comes_back(&mut s, OTHER, 2000);
                continue;
            }
            // the call goes on without speech: silent until it is over
            (0..30).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!(loud(OTHER), 0.0, "{end}");
            died.set(false);
            s.told("a", In::Idle);
            settle(&mut s);
            assert_eq!(loud(OTHER), 1.0);
        }
    }

    /// The session manager starts again: no links, and the soft volumes only look as if they were in force.
    #[test]
    fn volumes_out_of_force() {
        for at in 1..32 {
            let (mut s, _) = two();
            s.told("a", In::Active);
            s.told("a", In::Idle);
            (0..at).for_each(|_| pass(&mut s, MS * 200));
            pipe(|p| (p.links.clear(), p.volumes.values_mut().for_each(|v| v.2 = false)));
            if !s.call.fade.on() || loud(OTHER) == 1.0 {
                continue;
            }
            let back = s.call.fade.silent(clock());
            forget();
            pass(&mut s, MS * 200);
            assert!(loudest(OTHER) <= 0.0101 || s.call.fade.on() && !back && at > 24, "{at}: {}", loudest(OTHER));
            comes_back_from_here(&mut s, OTHER);
            settle(&mut s);
        }
        // the links stay: one step at most, then it is low again; with other volumes it is cut and starts from below
        for (before, right) in [([1.0; 2], [1.0; 2]), ([1.0; 2], [0.6; 2]), ([0.3; 2], [0.9; 2])] {
            let (mut s, _) = two();
            pipe(|p| p.volumes.insert(OTHER.into(), (before, before, false)));
            s.told("a", In::Active);
            s.told("a", In::Idle);
            until(&mut s, || loud(OTHER) >= 0.05);
            pipe(|p| { let v = p.volumes.get_mut(OTHER).unwrap(); (v.0, v.2) = (right, false); });
            pass(&mut s, MS * 200);
            assert!(loud(OTHER) < 0.1, "{}", loud(OTHER));
            assert_eq!(loud(OTHER) == 0.0, right != before);
            comes_back_from_here(&mut s, OTHER);
            settle(&mut s);
            assert_eq!(pipe(|p| p.volume(OTHER)).1, right);
        }
    }

    /// The amplifier's outputs are off after the speech, until their stream is opened again.
    #[test]
    fn the_outputs_are_opened_again() {
        let (mut s, _) = two();
        s.told("a", In::Active);
        assert_eq!(pipe(|p| p.closes), 0);
        s.told("a", In::Idle);
        let after = |s: &mut Service| serde_json::from_str::<Value>(&s.control("status")).unwrap()["after_call"]["outputs"].clone();
        assert!(pipe(|p| p.closes > 0) && loud(OTHER) == 0.0);
        (0..3).for_each(|_| pass(&mut s, MS * 200));
        assert!(pipe(|p| p.closes >= 2 && p.closed.len() == 2)); // long before the silence is over
        assert_eq!(after(&mut s), "not proven yet");
        settle(&mut s);
        assert_eq!((after(&mut s), loud(OTHER), pipe(|p| p.off)), (json!("ok"), 1.0, false));
        // the second call starts like the first
        s.told("a", In::Active);
        assert!(!s.call.closing() && s.call.unproven().is_empty());
    }

    /// The speech doesn't start: its stream was open for a moment, so the outputs may be off all the same.
    #[test]
    fn a_path_that_fails_leaves_the_outputs_closed() {
        struct Fails;
        impl call::VoicePath for Fails {
            fn missing(&self) -> Option<String> { None }
            fn reaches(&self, _: Output) -> bool { true }
            fn start(&mut self, _: call::Settings) -> Result<(), String> { Err("no".into()) }
            fn set(&mut self, _: call::Settings) -> Result<(), String> { Ok(()) }
            fn runs(&self) -> Result<(), String> { Ok(()) }
            fn stop(&mut self) { pipe(|p| p.off = true) }
        }
        let (mut s, _) = two();
        s.call = Call::new(Box::new(Fails));
        s.told("a", In::Active);
        s.reconcile();
        s.voice();
        assert!(pipe(|p| p.off) && s.call.fade.on());
        (0..40).for_each(|_| pass(&mut s, MS * 200));
        s.told("a", In::Idle);
        settle(&mut s);
        assert_eq!((loud(OTHER), pipe(|p| p.off)), (1.0, false));
    }

    /// Nobody is linked before they are closed: that link would keep them open.
    #[test]
    fn silent_until_the_outputs_are_closed() {
        let (mut s, _) = two();
        s.told("a", In::Active);
        pipe(|p| p.open = true);
        s.told("a", In::Idle);
        forget();
        (0..20).for_each(|_| pass(&mut s, MS * 200));
        assert!(s.call.closing() && pipe(|p| !p.links.iter().any(|(_, b)| b.starts_with("alsa_output."))));
        pipe(|p| p.open = false);
        (0..4).for_each(|_| pass(&mut s, MS * 200));
        assert!(!s.call.closing());
        comes_back_from_here(&mut s, OTHER);
    }

    #[test]
    fn an_output_that_stays_dead_is_tried_again() {
        // it doesn't close (the host plays there); it closes, and that doesn't help
        let set: [fn(&mut Pipe, bool); 2] = [|p, on| p.open = on, |p, on| p.broken = on];
        for fault in set {
            let (mut s, _) = two();
            s.told("a", In::Active);
            pipe(|p| fault(p, true));
            s.told("a", In::Idle);
            (0..200).for_each(|_| pass(&mut s, MS * 200));
            assert!(!s.call.unproven().is_empty() || s.call.closing());
            assert!((2..8).contains(&s.call.again()), "{}", s.call.again());
            forget();
            pipe(|p| fault(p, false));
            (0..1000).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!((loud(OTHER), loud(EAR)), (1.0, 1.0));
            assert!(s.call.unproven().is_empty());
            settle(&mut s);
        }
    }

    /// No VM runs: the host's sounds need the outputs too.
    #[test]
    fn opened_again_without_vms() {
        let (mut s, _) = world();
        s.told("a", In::Active);
        pipe(|p| (p.vms.iter_mut().for_each(|v| v.1 = false), p.links.clear()));
        s.lent.clear();
        s.changed = s.changed.checked_sub(SETTLE).unwrap();
        s.voice();
        (0..4).for_each(|_| pass(&mut s, MS * 200));
        assert_eq!(pipe(|p| p.closed.len()), 2);
    }

    /// A phone without speech of its own (nio) never does any of it.
    #[test]
    fn without_speech_nothing_is_closed() {
        let (mut s, _) = two_without_a_path();
        s.told("a", In::Active);
        s.told("a", In::Idle);
        comes_back(&mut s, OTHER, 2000);
        settle(&mut s);
        assert_eq!(pipe(|p| p.closes), 0);
    }

    #[test]
    fn a_ring_nobody_answers_changes_nothing() {
        let (mut s, _) = two();
        let before = pipe(|p| p.volumes.clone());
        s.told("a", In::Ringing);
        forget();
        s.told("a", In::Idle);
        assert!(!s.call.fade.on() && loud(OTHER) == 1.0 && !s.call.cuts("a", "speaker", clock()));
        pass(&mut s, MS * 200);
        assert_eq!((loud(OTHER), pipe(|p| p.volumes.clone())), (1.0, before));
    }

    #[test]
    fn the_next_ringtone_waits_two_seconds_at_most() {
        for patched in [true, false] {
            let (mut s, _) = world();
            s.told("a", In::Active);
            s.told("a", In::Idle);
            pipe(|p| p.old = !patched);
            pass(&mut s, MS * 200);
            s.told("a", In::Ringing);
            assert_eq!(loud(SPK), 0.0);
            forget();
            for _ in 0..if patched { 8 } else { 28 } {
                pass(&mut s, MS * 200);
            }
            assert_eq!(loudest(SPK), 0.0, "{patched}");
            (0..3).for_each(|_| pass(&mut s, MS * 200));
            assert!(loud(SPK) > 0.0 && loud(SPK) < 0.02, "{patched} {}", loud(SPK));
            for _ in 0..20 {
                pass(&mut s, MS * 200);
            }
            assert_eq!((loud(SPK), loud(EAR)), (1.0, 0.0), "{patched}");
            // it wasn't answered: no new silence
            s.told("a", In::Idle);
            assert_eq!(loud(SPK), 1.0);
        }
    }

    #[test]
    fn a_call_while_it_comes_back() {
        let (mut s, _) = two();
        s.told("a", In::Active);
        s.told("a", In::Idle);
        until(&mut s, || loud(EAR) >= 0.05);
        assert!(loud(OTHER) == 1.0 && loud(EAR) > 0.0 && loud(EAR) < 1.0);
        s.told("a", In::Dialing);
        assert_eq!(loud(EAR), 0.0);
        s.told("a", In::Active);
        settle_in_call(&mut s);
        s.told("a", In::Idle);
        assert_eq!(loud(OTHER), 0.0);
        comes_back(&mut s, OTHER, 2000);
        comes_back_from_here(&mut s, EAR);
    }

    fn settle_in_call(s: &mut Service) {
        for _ in 0..50 {
            pass(s, MS * 200);
            s.call.told("a", In::Active, clock());
        }
        assert!(!s.call.fade.on() && s.kept.as_deref() == Some("a") && loud(OTHER) == 0.0);
        assert!(OUTS.iter().all(|n| { let v = pipe(|p| p.volume(n)); v.0 == v.1 }));
    }

    fn comes_back_from_here(s: &mut Service, n: &str) {
        let mut last = loud(n);
        for _ in 0..60 {
            pass(s, MS * 200);
            assert!(loud(n) <= (last * 1.37).max(0.0101));
            last = loud(n);
        }
        assert_eq!(last, 1.0);
    }

    /// A VM that starts, or gets the device, while the others come back.
    #[test]
    fn who_comes_late_comes_slowly() {
        for after in [200, 3000, 4800] {
            let (mut s, _) = world();
            s.told("a", In::Active);
            s.told("a", In::Idle);
            (0..after / 200).for_each(|_| pass(&mut s, MS * 200));
            forget();
            assert_eq!(s.control("attach b speaker"), "ok");
            assert_eq!(loudest(OTHER), 0.0, "{after}");
            comes_back_from_here(&mut s, OTHER);
        }
        let (mut s, _) = two();
        pipe(|p| (p.vms[1].1 = false, p.links.retain(|l| !l.0.starts_with("mship-vm-b") && !l.1.starts_with("mship-vm-b"))));
        s.told("a", In::Active);
        s.told("a", In::Idle);
        (0..20).for_each(|_| pass(&mut s, MS * 200));
        pipe(|p| p.vms[1].1 = true);
        forget();
        comes_back_from_here(&mut s, OTHER);
    }

    /// Without running VMs it ends too, and not before its time.
    #[test]
    fn nobody_to_wait_for() {
        let (mut s, _) = world();
        s.told("a", In::Active);
        pipe(|p| (p.vms.iter_mut().for_each(|v| v.1 = false), p.links.clear()));
        s.told("a", In::Idle);
        s.lent.clear();
        s.changed = s.changed.checked_sub(SETTLE).unwrap();
        for _ in 0..24 {
            pass(&mut s, MS * 200);
            assert!(s.call.fade.on());
        }
        settle(&mut s);
    }

    #[test]
    fn a_pipewire_that_fails_keeps_it_silent_or_low() {
        let set: [(&str, fn(&mut Pipe, bool)); 6] = [
            ("down", |p, on| p.down = on), ("deaf", |p, on| p.deaf = on), ("secret", |p, on| p.secret = on), ("wrong", |p, on| p.wrong = on.then_some(1.5)),
            ("too low", |p, on| p.wrong = on.then_some(0.5)), ("restarted", |p, on| if on { p.off = false; p.closed.clear(); p.links.clear(); p.volumes.clear(); p.extra.clear() })];
        for (name, fault) in set {
            // in the call, in the silence, as it starts to come back, in the middle, at its end
            for at in [0, 1, 9, 10, 11, 16, 24, 25, 26] {
                let (mut s, _) = two();
                s.told("a", In::Active);
                if at == 0 && name != "down" {
                    pipe(|p| fault(p, true)); // (a PipeWire that is gone plays nothing; its links are only the test's)
                }
                s.told("a", In::Idle);
                forget();
                for _ in 1..at {
                    pass(&mut s, MS * 200);
                }
                pipe(|p| fault(p, true));
                let before = loud(OTHER);
                forget();
                // many of its steps, and then a long time at once
                for _ in 0..40 {
                    pass(&mut s, MS * 200);
                }
                pass(&mut s, MS * 60_000);
                let top = loudest(OTHER);
                match name {
                    "restarted" => assert!(loud(OTHER) == 1.0),
                    // a step was under way at most: 1.5 times what was asked is seen in the next step, and then it is cut
                    "wrong" => assert!(top <= before.max(0.01) * 1.5 * 1.37, "{name} {at}: {before} {top}"),
                    "too low" => assert!(top <= 1.0),
                    _ => assert!(top <= before.max(0.01), "{name} {at}: {before} {top}"),
                }
                if before < 1.0 && name != "restarted" {
                    assert!(s.call.fade.on(), "{name} {at}");
                    assert_eq!(s.kept.as_deref(), Some("a over"));
                }
                // it works again: the sound comes back, slowly
                pipe(|p| fault(p, false));
                let mut last = loud(OTHER);
                for _ in 0..150 {
                    pass(&mut s, MS * 200);
                    let now = loud(OTHER);
                    assert!(now <= (last * 2.1).max(0.0101), "{name} {at}: {last} {now}");
                    last = now;
                }
                assert_eq!((last, loud(EAR)), (1.0, 1.0), "{name} {at}");
                settle(&mut s);
            }
        }
    }

    /// Links that can't be taken away: then it is at least turned down.
    #[test]
    fn a_link_that_stays_is_turned_down() {
        let (mut s, _) = two();
        s.told("a", In::Active);
        pipe(|p| p.stuck = true);
        s.told("a", In::Idle);
        pass(&mut s, MS * 200);
        assert!(loud(OTHER) <= 0.01);
        forget();
        (0..30).for_each(|_| pass(&mut s, MS * 200));
        pipe(|p| p.stuck = false);
        comes_back_from_here(&mut s, OTHER);
    }

    #[test]
    fn a_restart_while_it_comes_back() {
        for at in 0..45 {
            let (mut s, did) = two();
            s.told("a", In::Active);
            s.told("a", In::Idle);
            (0..at).for_each(|_| pass(&mut s, MS * 200));
            let before = loud(OTHER);
            let kept = s.kept.clone();
            let lent = s.lent.clone();
            drop(s);
            assert_eq!(loud(OTHER), before);
            // started again
            forget();
            let mut s = again(&did);
            s.lent = lent;
            if let Some(k) = kept {
                assert_eq!(k, "a over");
                s.recall(k);
                s.reconcile();
                s.voice();
                assert_eq!(loud(OTHER), 0.0, "{at}");
                assert!(loudest(OTHER) <= before);
                comes_back(&mut s, OTHER, 1800);
                settle(&mut s);
            } else {
                // it was all over
                assert!(before == 1.0 && at > 30);
                s.reconcile();
            }
            assert!(OUTS.iter().all(|n| { let v = pipe(|p| p.volume(n)); v.0 == v.1 }), "{at}");
        }
        // in the call
        let (mut s, did) = two();
        s.told("a", In::Active);
        let (kept, lent) = (s.kept.clone().unwrap(), s.lent.clone());
        drop(s);
        let mut s = again(&did);
        s.lent = lent;
        s.recall(kept);
        s.reconcile();
        assert_eq!(loud(OTHER), 0.0);
        s.told("a", In::Idle);
        comes_back(&mut s, OTHER, 2000);
    }

    /// `a` has a call on the earpiece, `b` the loudspeaker. What is played is in the second.
    fn speaks() -> (Service, Plays) {
        let (mut s, _) = two();
        let plays = Plays::default();
        s.player = Box::new(plays.clone());
        for vm in ["a", "b"] {
            says(vm, "", 0, 0);
        }
        s.told("a", In::Active);
        s.reconcile();
        s.voice();
        assert!(s.call.side().is_some() && s.tones.on);
        (s, plays)
    }

    fn says(vm: &str, now: &str, alarms: u32, notes: u32) {
        pipe(|p| p.sounds.insert(vm.into(), format!("now={now} media=3 notification={notes} alarm={alarms} ring=0")));
    }

    fn played(p: &Plays) -> usize {
        p.0.borrow().all.len()
    }

    /// The call goes on: nobody forgets it.
    fn goes_on(s: &mut Service, n: u32) {
        for _ in 0..n {
            pass(s, MS * 100);
            s.call.told("a", In::Active, clock());
        }
    }

    fn missed(s: &Service) -> Value {
        s.tones.status()["missed"].clone()
    }

    #[test]
    fn an_alarm_of_any_vm_rings_until_it_ends() {
        for vm in ["a", "b"] {
            let (mut s, p) = speaks();
            goes_on(&mut s, 20);
            assert_eq!(played(&p), 0);
            says(vm, "media,alarm", 1, 0);
            goes_on(&mut s, 200);
            assert!((4..=6).contains(&played(&p)), "{}", played(&p));
            assert!(p.0.borrow().all.iter().all(|t| (t.1 as f64 / tones::peak(Kind::Alarm) - 1.0).abs() < 0.01));
            let n = played(&p);
            says(vm, "media", 1, 0);
            goes_on(&mut s, 100);
            assert!(played(&p) <= n + 1 && missed(&s) == json!({}));
            s.told("a", In::Idle);
            let n = played(&p);
            settle(&mut s);
            assert!(played(&p) == n && s.alarms.is_none() && !s.tones.on);
        }
    }

    #[test]
    fn notifications_only_of_the_calls_vm_and_seldom() {
        let (mut s, p) = speaks();
        says("b", "notification", 0, 5);
        goes_on(&mut s, 50);
        assert_eq!(played(&p), 0);
        for n in 1..=100 {
            says("a", if n % 2 == 0 { "notification" } else { "" }, 0, n);
            goes_on(&mut s, 3);
        }
        assert!((3..=4).contains(&played(&p)), "{}", played(&p)); // 30 s
        assert!(missed(&s) == json!({}));
    }

    #[test]
    fn a_waiting_call_comes_first() {
        let (mut s, p) = speaks();
        assert_eq!(s.control("call-waiting b yes"), "ok"); // it has no call
        goes_on(&mut s, 10);
        assert_eq!(played(&p), 0);
        assert_eq!(s.control("call-waiting a yes"), "ok");
        says("a", "alarm", 1, 1);
        pass(&mut s, MS * 100);
        assert_eq!(s.tones.playing(), Some(Kind::Waiting));
        let mut order = vec![];
        for _ in 0..90 {
            goes_on(&mut s, 1);
            if let Some(k) = s.tones.playing().filter(|k| order.last() != Some(k)) {
                order.push(k);
            }
        }
        assert_eq!(order[..3], [Kind::Waiting, Kind::Alarm, Kind::Notification]);
        says("a", "", 1, 1);
        goes_on(&mut s, 900);
        let n = played(&p);
        goes_on(&mut s, 250);
        assert_eq!(played(&p), n); // it was told often enough
        s.control("call-waiting a no");
        s.control("call-waiting a yes");
        goes_on(&mut s, 1);
        assert_eq!(s.tones.playing(), Some(Kind::Waiting));
    }

    /// A VM that does all it can to fill the call with tones.
    #[test]
    fn a_hostile_vm_gets_few_tones() {
        let (mut s, p) = speaks();
        for n in 1..=3000 {
            says("a", if n % 2 == 0 { "alarm,notification" } else { "" }, n, n);
            says("b", if n % 2 == 0 { "" } else { "alarm" }, n, 0);
            goes_on(&mut s, 1);
        }
        let all = p.0.borrow().all.clone();
        assert!(all.len() <= 45, "{}", all.len()); // in 5 min
        assert!(all.windows(2).all(|w| w[1].0 - w[0].0 >= w[0].2 + MS * 2000));
        let sound: Duration = all.iter().map(|t| t.2).sum();
        assert!(sound < MS * 30_000);
    }

    #[test]
    fn a_tone_goes_where_the_call_is() {
        let (mut s, p) = speaks();
        says("b", "alarm", 1, 0);
        goes_on(&mut s, 2);
        let to = || pipe(|p| p.links.iter().filter(|(a, _)| a.starts_with(tones::NODE)).map(|(_, b)| b.clone()).collect::<Vec<_>>());
        assert!(to().len() == 2 && to().iter().all(|b| b.contains("Earpiece__sink")), "{:?}", to());
        // the speech leaves the earpiece: the tone is gone before
        s.release("a", "earpiece", "user");
        assert!(to().is_empty() && s.tone.is_none() && s.call.side().is_none());
        let n = played(&p);
        goes_on(&mut s, 100);
        assert_eq!(played(&p), n); // no speech, no side
        // on hold and at the end of the call too
        for state in [In::Held, In::Idle] {
            let (mut s, _) = speaks();
            says("b", "alarm", 1, 0);
            goes_on(&mut s, 2);
            assert!(!to().is_empty());
            s.told("a", state);
            assert!(to().is_empty() && s.tones.playing().is_none());
        }
    }

    /// The speech moves to the loudspeaker while a tone plays, and back.
    #[test]
    fn a_tone_stops_before_the_side_changes() {
        let (mut s, p) = speaks();
        let to = |s: &mut Service, o: &str| {
            let base = format!("mship-vm-a.{o}");
            pipe(|p| (p.extra.retain(|n| !n.starts_with("mship-vm-a.")), p.links.retain(|l| !l.0.starts_with("mship-vm-a.speaker:") && !l.0.starts_with("mship-vm-a.earpiece:")), p.extra.push(base.clone())));
            pipe(|p| p.links.insert((format!("{base}:p_FL"), format!("{SILENCE}:i_FL"))));
            assert_eq!(s.control(&format!("attach a {o}")), "ok");
        };
        says("b", "alarm", 1, 0);
        for (o, side) in [("speaker", Output::Speaker), ("earpiece", Output::Earpiece)] {
            let before = played(&p);
            to(&mut s, o);
            for _ in 0..100 {
                goes_on(&mut s, 1);
                if let Some(t) = &s.tone {
                    assert_eq!(Some(t.side), s.call.side().map(|s| s.0));
                }
            }
            assert_eq!(s.call.side().map(|s| s.0), Some(side));
            assert!(played(&p) > before, "{o}");
        }
    }

    /// What can't be said, or would be loud: no tone, and the alarm isn't forgotten.
    #[test]
    fn no_tone_without_proof() {
        let set: [(&str, fn(&mut Pipe, &Plays)); 13] = [
            ("sink loud", |p, _| _ = p.gains.insert("sink".into(), 1.01)), ("sink silent", |p, _| _ = p.gains.insert("sink".into(), 0.0)),
            ("sink low", |p, _| _ = p.gains.insert("sink".into(), 0.05)), ("sink secret", |p, _| _ = p.gains.insert("sink".into(), f64::NAN)),
            ("node loud", |p, _| _ = p.gains.insert(tones::NODE.into(), 2.0)), ("node secret", |p, _| _ = p.gains.insert(tones::NODE.into(), f64::NAN)),
            ("another", |p, _| p.extra.push(tones::NODE.into())), ("start", |_, t| t.0.borrow_mut().fault = "start"), ("node", |_, t| t.0.borrow_mut().fault = "node"),
            ("short", |_, t| t.0.borrow_mut().fault = "short"), ("fails", |_, t| t.0.borrow_mut().fault = "fails"), ("ends", |_, t| t.0.borrow_mut().fault = "ends"),
            ("off", |p, _| p.off = true)];
        for (name, fault) in set {
            let (mut s, p) = speaks();
            if name == "off" {
                let mut audio = phone();
                audio["earpiece"]["protection"] = audio["speaker"]["protection"].clone();
                s.audio = Audio::parse(&audio.to_string());
            }
            pipe(|q| fault(q, &p));
            says("b", "alarm", 1, 0);
            let (mut linked, mut longest) = (false, Duration::ZERO);
            for _ in 0..150 {
                goes_on(&mut s, 1);
                longest = longest.max(s.tone.as_ref().and_then(|t| t.linked).map_or(Duration::ZERO, |l| clock() - l));
                linked |= pipe(|p| p.links.iter().any(|(a, _)| a.starts_with(tones::NODE)));
            }
            assert_eq!(linked, ["short", "fails", "ends", "node loud", "node secret"].contains(&name), "{name}");
            assert!(played(&p) <= 5 && (name != "off" || played(&p) == 0), "{name}");
            // stopped while it is still silent
            assert!(!name.starts_with("node ") || longest <= MS * 300, "{name} {longest:?}");
            says("b", "", 1, 0);
            goes_on(&mut s, 40);
            assert_eq!(missed(&s)["b"], json!({"alarms": 1, "told": false, "unknown": false}), "{name}");
            // after the call it is made known, once it works
            pipe(|p| (p.gains.clear(), p.extra.retain(|n| n != tones::NODE)));
            p.0.borrow_mut().fault = "";
            let n = played(&p);
            s.told("a", In::Idle);
            settle(&mut s);
            (0..80).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!((played(&p), &missed(&s)["b"]["told"]), (n + 1, &json!(true)), "{name}");
        }
    }

    /// The protection drops while a tone plays, in a call and after one: it stops, and nobody was told.
    #[test]
    fn a_tone_stops_with_its_protection() {
        for after in [false, true] {
            let (mut s, p) = speaks();
            let mut audio = phone();
            audio["earpiece"]["protection"] = audio["speaker"]["protection"].clone();
            s.audio = Audio::parse(&audio.to_string());
            says("b", if after { "" } else { "alarm" }, 1, 0);
            goes_on(&mut s, 1);
            if after {
                s.told("a", In::Idle);
            }
            let proven = (0..100).any(|_| {
                pass(&mut s, MS * 100);
                s.tone.as_ref().is_some_and(|t| t.proven)
            });
            assert!(proven, "{after}");
            pipe(|p| p.off = true);
            pass(&mut s, MS * 100);
            assert!(s.tone.is_none() && p.0.borrow().until.is_none(), "{after}");
            says("b", "", 1, 0);
            pass(&mut s, MS * 100);
            assert_eq!(missed(&s)["b"]["told"], false, "{after}");
        }
    }

    /// Somebody else links the tone: it stops.
    #[test]
    fn a_tone_on_another_device_stops() {
        let (mut s, _) = speaks();
        says("b", "alarm", 1, 0);
        goes_on(&mut s, 2);
        pipe(|p| p.links.insert((format!("{}:p_FL", tones::NODE), "alsa_output.platform-sound.HiFi__Speaker__sink:p_FL".into())));
        goes_on(&mut s, 1);
        assert!(s.tone.is_none() && pipe(|p| !p.extra.iter().any(|n| n == tones::NODE)));
    }

    /// It rings while the call is on hold: no tone. After the call its own sound comes back, if the VM has an output.
    #[test]
    fn an_alarm_that_still_rings_after_the_call() {
        for has in [true, false] {
            let (mut s, p) = speaks();
            if !has {
                s.release("b", "speaker", "user");
            }
            s.told("a", In::Held);
            says("b", "alarm", 1, 0);
            (0..50).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!(played(&p), 0);
            s.told("a", In::Idle);
            settle(&mut s);
            (0..20).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!(played(&p), !has as usize, "{has}");
            assert_eq!(missed(&s) == json!({}), has);
        }
    }

    /// It ended before anybody could hear it: in the silence after the call, or between two looks.
    #[test]
    fn a_short_alarm_isnt_forgotten() {
        for at in [5, 15, 60] {
            let (mut s, p) = speaks();
            s.told("a", In::Held);
            says("b", "alarm", 1, 0);
            pass(&mut s, MS * 200);
            s.told("a", In::Idle);
            (0..at).for_each(|_| pass(&mut s, MS * 200));
            says("b", "", 1, 0);
            settle(&mut s);
            (0..30).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!(played(&p), (at < 60) as usize, "{at}");
        }
        let (mut s, _) = speaks();
        says("b", "", 1, 0);
        goes_on(&mut s, 1);
        assert_eq!(missed(&s)["b"]["alarms"], 1);
        // its VM ends with the alarm untold
        s.told("a", In::Held);
        says("b", "alarm", 2, 0);
        pass(&mut s, MS * 200);
        pipe(|p| (p.vms[1].1 = false, p.links.retain(|l| !l.0.starts_with("mship-vm-b") && !l.1.starts_with("mship-vm-b"))));
        pass(&mut s, MS * 200);
        assert_eq!(missed(&s)["b"]["alarms"], 2);
    }

    /// The outputs are dead after the call: an alarm on them wasn't heard.
    #[test]
    fn an_alarm_on_dead_outputs_isnt_heard() {
        let (mut s, _) = speaks();
        s.told("a", In::Held);
        says("b", "alarm", 1, 0);
        pass(&mut s, MS * 200);
        pipe(|p| p.broken = true);
        s.told("a", In::Idle);
        // over several tries, each longer than the one before
        for _ in 0..150 {
            pass(&mut s, MS * 200);
            assert!(!s.call.unproven().is_empty() || s.call.closing());
            assert!(!s.heard("b", clock()));
        }
        says("b", "", 1, 0);
        pass(&mut s, MS * 200);
        assert_eq!(missed(&s)["b"]["told"], false);
        // it works again: now it is told
        pipe(|p| p.broken = false);
        (0..200).for_each(|_| pass(&mut s, MS * 200));
        assert_eq!(missed(&s)["b"]["told"], true);
    }

    /// Not in the first 5 s after the call, and only when the VMs' sound is back.
    #[test]
    fn a_missed_alarm_waits_after_the_call() {
        let (mut s, p) = speaks();
        says("b", "", 1, 0);
        goes_on(&mut s, 1);
        s.told("a", In::Idle);
        let end = clock();
        while played(&p) == 0 {
            let back = !s.call.fade.on();
            pass(&mut s, MS * 100);
            let at = clock().duration_since(end);
            assert!(at < Duration::from_secs(12));
            assert!(played(&p) == 0 || at >= Duration::from_secs(5) && (back || !s.call.fade.on()), "{at:?}");
        }
        // the sound was back long ago, the call wasn't
        let (now, mut t) = (clock(), Tones::default());
        t.recall(&json!({"on": false, "missed": {"b": {"alarms": 1}}}), now);
        assert!(t.next(false, true, now).is_some());
        t.talks(now);
        assert!(t.next(false, true, now + Duration::from_millis(4900)).is_none() && t.next(false, true, now + Duration::from_secs(5)).is_some());
    }

    /// The next call comes before it was told: it is told after that one. What was told isn't told again.
    #[test]
    fn a_new_call_keeps_what_wasnt_told() {
        let (mut s, p) = speaks();
        says("b", "", 1, 0);
        goes_on(&mut s, 1);
        // before the sound is back; when it is, but the tone fails; told
        for (fault, back) in [("", false), ("start", true), ("", true)] {
            let told = back && fault.is_empty();
            p.0.borrow_mut().fault = fault;
            s.told("a", In::Idle);
            pass(&mut s, MS * 200);
            if back {
                settle(&mut s);
                (0..30).for_each(|_| pass(&mut s, MS * 200));
                assert!(!s.tones.on);
            }
            assert_eq!((played(&p), &missed(&s)["b"]["told"]), (told as usize, &json!(told)));
            s.told("a", In::Active);
            pass(&mut s, MS * 200);
            assert_eq!(missed(&s)["b"]["alarms"].as_u64(), (!told).then_some(1));
        }
    }

    #[test]
    fn the_record_outlives_the_service() {
        // (what b says before, and after the restart; missed then)
        for (before, after, want) in [(("alarm", 1), ("", 1), 1), (("", 0), ("", 1), 1), (("", 0), ("", 0), 0), (("", 1), ("alarm", 2), 1), (("alarm", 3), ("", 0), 1)] {
            let (mut s, _) = speaks();
            s.told("a", In::Held); // no tone
            says("b", before.0, before.1, 0);
            pass(&mut s, MS * 200);
            let missed_before = before.1.min(1) as u64 * (before.0.is_empty()) as u64;
            let (kept, lent, record) = (s.kept.clone().unwrap(), s.lent.clone(), s.alarms.clone().unwrap());
            drop(s);
            says("b", after.0, after.1, 0);
            let mut s = again(&Told::default());
            s.lent = lent;
            let p = Plays::default();
            s.player = Box::new(p.clone());
            s.recall(kept);
            s.tones.recall(&serde_json::from_str(&record.to_string()).unwrap(), clock());
            s.alarms = Some(record);
            s.reconcile();
            s.voice();
            s.told("a", In::Held);
            pass(&mut s, MS * 200);
            says("b", "", after.1, 0);
            pass(&mut s, MS * 200);
            assert_eq!(missed(&s)["b"]["alarms"].as_u64().unwrap_or(0), want + missed_before, "{before:?} {after:?}");
            s.told("a", In::Idle);
            settle(&mut s);
            (0..30).for_each(|_| pass(&mut s, MS * 200));
            assert_eq!(played(&p), (want + missed_before > 0) as usize);
        }
        // after the call, before it was told
        let (mut s, _) = speaks();
        says("b", "", 1, 0);
        goes_on(&mut s, 1);
        let record = s.alarms.clone().unwrap();
        let mut s = again(&Told::default());
        let p = Plays::default();
        s.player = Box::new(p.clone());
        s.tones.recall(&record, clock());
        s.reconcile();
        (0..20).for_each(|_| pass(&mut s, MS * 200));
        assert_eq!(played(&p), 0);
        (0..20).for_each(|_| pass(&mut s, MS * 200));
        assert!(played(&p) == 1 && missed(&s)["b"]["told"] == true && !s.tones.on);
    }

    /// An old guest: nothing is said, and nothing rings.
    #[test]
    fn a_vm_that_doesnt_say() {
        for text in ["", "now=alarm", "now=alarm alarm=x notification=1", "alarm=1 notification=1", "\u{0}\u{1}"] {
            let (mut s, p) = speaks();
            pipe(|p| p.sounds.insert("b".into(), text.into()));
            pipe(|p| p.extra.push("mship-vm-b.speaker".into()));
            pipe(|p| p.links.insert(("mship-vm-b.speaker:p_FL".into(), format!("{SILENCE}:i_FL"))));
            goes_on(&mut s, 50);
            assert_eq!((played(&p), &missed(&s)["b"]), (0, &json!({"alarms": 0, "told": false, "unknown": true})), "{text:?}");
            s.told("a", In::Idle);
            settle(&mut s);
            assert_eq!(played(&p), 0);
        }
        assert_eq!(Sounds::parse("now=media,alarm,new media=1 notification=2 alarm=3 ring=0 new=7\n"), Some(Sounds { alarm: true, alarms: 3, notifications: 2 }));
    }

    /// nio: no speech path, so the other VMs are heard, and there are no tones.
    #[test]
    fn no_tones_without_speech() {
        let (mut s, p) = two_without_a_path();
        says("b", "alarm", 1, 0);
        s.told("a", In::Active);
        goes_on(&mut s, 60);
        assert_eq!((loud(OTHER), played(&p)), (1.0, 0));
        says("b", "", 1, 0);
        goes_on(&mut s, 1);
        assert_eq!(missed(&s), json!({})); // it was heard itself
    }

    /// Nobody says how the call is, and its VM plays on: the others don't wait for it for ever.
    #[test]
    fn a_forgotten_call_gives_the_others_back() {
        let (mut s, _) = two();
        s.told("a", In::Active);
        s.told("a", In::Unknown);
        let on = |s: &mut Service, n: u32| (0..n).for_each(|_| {
            pass(s, MS * 200);
            s.call.plays_on(None, clock());
        });
        on(&mut s, 298);
        assert_eq!(loud(OTHER), 0.0);
        forget();
        on(&mut s, 11);
        assert_eq!(loudest(OTHER), 0.0); // silent again first
        on(&mut s, 25);
        assert_eq!((loud(OTHER), loud(EAR)), (1.0, 0.0));
    }

    /// Nobody tells how the call is; then its VM stops playing, or ends.
    #[test]
    fn a_lost_call_comes_back_slowly() {
        for ends in [true, false] {
            let (mut s, _) = two();
            s.told("a", In::Active);
            s.told("a", In::Unknown);
            (0..70).for_each(|_| {
                pass(&mut s, MS * 200);
                s.call.plays_on(None, clock());
            });
            assert_eq!((loud(OTHER), loud(EAR)), (0.0, 0.0));
            if ends {
                pipe(|p| (p.vms[0].1 = false, p.links.retain(|l| !l.0.starts_with("mship-vm-a") && !l.1.starts_with("mship-vm-a"))));
                s.voice();
            } else {
                let now = clock();
                s.call.plays_on(Some(&[]), now.checked_sub(MS * 5000).unwrap());
                s.call.plays_on(Some(&[]), now);
            }
            assert!(!s.call.up() && s.call.fade.on());
            pass(&mut s, MS * 400);
            comes_back(&mut s, OTHER, 1600);
            settle(&mut s);
        }
    }

    #[test]
    fn without_a_call_nothing_is_turned() {
        let (mut s, _) = two();
        assert_eq!(s.control("detach b speaker"), "ok");
        assert_eq!(s.control("attach a speaker"), "ok");
        (0..50).for_each(|_| pass(&mut s, MS * 200));
        assert!(loud(SPK) == 1.0 && pipe(|p| p.volumes.is_empty() && p.other.is_empty()) && s.kept.is_none());
        assert!(s.due() > MS * 1000);
    }

    #[test]
    fn a_calls_reports_stay() {
        let mut s = service(&Says::default(), &phone());
        s.guards.clear();
        s.lent = BTreeMap::from([("headset".into(), "a".into())]);
        s.reports.insert("headset".into(), Report::new(Progress::Working, ""));
        s.call.told("a", mship_devices::call::State::Active, clock());
        s.look(&graph(&[]));
        assert_eq!(s.reports["headset"].state, Progress::Working);
        s.call.told("a", mship_devices::call::State::Ringing, clock());
        s.look(&graph(&[]));
        assert_eq!(s.reports["headset"].state, Progress::Ready);
    }

    #[test]
    fn the_test_file_is_roots() {
        let p = std::env::temp_dir().join(format!("mship-call-test-{}", std::process::id()));
        std::fs::write(&p, "mic=1 voice=30").unwrap();
        assert_eq!(test_controls(&p).is_some(), unsafe { libc::getuid() } == 0 && !p.is_symlink());
        std::fs::remove_file(&p).unwrap();
        assert!(test_controls(&p).is_none());
    }

    #[test]
    fn unnamed_outputs_are_mute() {
        let says = Says::default();
        says.set("Ear", Some("16"));
        let s = service(&says, &phone());
        let m = |n: &str| mute(&s.audio, &s.guards, n);
        for (n, want) in [("alsa_output.platform-sound.pro-output-0", Some(true)), ("alsa_output.platform-sound.HiFi__Woofer__sink", Some(true)),
                          ("alsa_output.platform-sound.HiFi__Headphones__sink", Some(false)), ("alsa_output.platform-sound.HiFi__Earpiece__sink", Some(false)),
                          ("alsa_output.usb-DAC.analog-stereo", None), ("bluez_output.x", None), ("mship-vm-a.speaker", None), (SILENCE, None)] {
            assert_eq!(m(n), want, "{n}");
        }
        let none = Service::new(Audio::default(), Box::new(says), BTreeMap::new());
        assert_eq!(mute(&none.audio, &none.guards, "alsa_output.platform-sound.HiFi__Speaker__sink"), Some(true));
    }
}
