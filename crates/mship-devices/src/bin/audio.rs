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
//! PipeWire is the session user's: pw-* commands run as that user. The nodes are /etc/mothership/audio.json (the
//! port's): `speaker`, `earpiece`, `headphones` (sinks), `mic`, `headset_mic` (sources); each a node name or a list of
//! names (the first that exists). Control: datagrams on /run/mothership/audio.sock, one reply each:
//! `attach <vm> <handle>`, `detach <vm> [user|screen|stop|revoked|gone] <handle>`, `state <vm> <handle>`
//! (mship_core::handle::Report), `status`.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mship_core::handle::{Direction, Handle, Progress, Report};
use mship_core::protection::{Audio, Cards, Controls, INTERNAL, State};
use mship_core::uevent;
use mship_devices::{GROUP, for_session, fresh, log, publish_handles};
use serde_json::{Value, json};

const CTL: &str = "/run/mothership/audio.sock";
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
/// how often the kernel is asked whether a speaker's protection works: while something plays, and else
const WATCH: Duration = Duration::from_secs(2);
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
fn session_user() -> (u32, u32) {
    let name = std::ffi::CString::new(GROUP).unwrap();
    let pw = unsafe { libc::getpwnam(name.as_ptr()) };
    if pw.is_null() { (1000, 1000) } else { unsafe { ((*pw).pw_uid, (*pw).pw_gid) } }
}

/// A pw-* command as the session user, in its PipeWire: (success, stdout).
fn pw(args: &[&str]) -> (bool, String) {
    let (uid, gid) = session_user();
    let out = Command::new(args[0])
        .args(&args[1..])
        .uid(uid)
        .gid(gid)
        .env_clear()
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()),
        Err(_) => (false, String::new()),
    }
}

/// VMs whose manifest has an audio slot (mship.audio), and whether each runs (its launcher's run.pid is alive).
fn vms() -> Vec<(String, bool)> {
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
}

impl Service {
    fn new(audio: Audio, controls: Box<dyn Controls>, lent: BTreeMap<String, String>) -> Self {
        let keys = ["speaker", "earpiece", "headphones", "mic", "headset_mic"];
        let conf = keys.iter().map(|k| (k.to_string(), json!(audio.nodes(k)))).collect::<serde_json::Map<_, _>>().into();
        let guards = INTERNAL.iter().filter(|k| audio.refused(k).is_none()).map(|k| (k.to_string(), Guard::new())).collect();
        let now = Instant::now();
        let mut s = Self { audio, controls, guards, watched: now, conf, lent, jack_dev: None, jack: Jack::default(), last: now, changed: now, asked: None,
                           seen: json!({}), reports: BTreeMap::new(), used: BTreeSet::new() };
        s.watch();
        s
    }

    /// Ask the kernel about each speaker's protection. True: an output opened or shut.
    fn watch(&mut self) -> bool {
        let now = Instant::now();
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
        let plays = self.guards.iter().any(|(k, g)| g.state == State::Active && watched(k));
        (if plays { WATCH } else { WATCH_IDLE }).saturating_sub(self.watched.elapsed())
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
        self.asked = Some(Instant::now());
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
        self.last = Instant::now();
        self.watch();
        let vms = vms();
        // without VMs only the sinks' mute is ours: looked at after a change, as long as nodes may still appear
        if !vms.iter().any(|(_, running)| *running) && self.lent.is_empty() && self.changed.elapsed() >= SETTLE {
            self.seen = json!({});
            return;
        }
        let Some(mut g) = Graph::read() else {
            self.seen = json!({"error": "PipeWire not reachable"});
            self.reports = self.lent.keys().map(|h| (h.clone(), Report::new(Progress::Unchecked, "PipeWire doesn't answer"))).collect();
            return;
        };
        // the card may have come after this service, with a profile that isn't the jack's (a switch interrupts what
        // plays: a card that doesn't take it is asked now and then only)
        if off_course(&g, &self.conf, self.jack) && self.asked.is_none_or(|t| t.elapsed() >= ASK_AGAIN) && self.follow_jack(&g) {
            std::thread::sleep(PROFILE);
            match Graph::read() {
                Some(n) => g = n,
                None => return,
            }
        }
        self.mute(&g);
        if !vms.iter().any(|(_, running)| *running) && self.lent.is_empty() {
            self.seen = json!({});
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
            let mut m = serde_json::Map::new();
            m.insert("speaker".into(), json!(route_out(&g, &format!("{base}.speaker.out"), &want("speaker", &speaker, None), &sinks)));
            m.insert("earpiece".into(), json!(route_out(&g, &format!("{base}.earpiece.out"), &want("earpiece", &earpiece, None), &sinks)));
            m.insert("headset".into(), json!(route_out(&g, &format!("{base}.headset.out"), &want("headset", &headphones, None), &sinks)));
            m.insert("mic".into(), json!(route_in(&g, &format!("{base}.mic-in"), &want("mic", &mic, Some("FL")), &sources)));
            m.insert("backmic".into(), json!(route_in(&g, &format!("{base}.backmic-in"), &want("mic", &mic, Some("FR")), &sources)));
            m.insert("headsetmic".into(), json!(route_in(&g, &format!("{base}.headsetmic-in"), &want("headset", &headset_mic, Some("FL")), &sources)));
            seen.insert(vm.clone(), Value::Object(m));
        }
        self.seen = Value::Object(seen);
        self.look(&g);
    }

    /// Each lent handle's state. `g` is from before this round's links: a new one counts in the next.
    fn look(&mut self, g: &Graph) {
        self.reports.clear();
        for (h, vm) in &self.lent {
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
        let every = if self.changed.elapsed() < SETTLE {
            SETTLE_STEP
        } else if self.lent.keys().any(|h| !self.used.contains(h)) {
            UNUSED
        } else {
            QUIET
        };
        every.saturating_sub(self.last.elapsed())
    }

    fn state(&mut self, vm: &str, handle: &str) -> Report {
        if !self.holds(vm, handle) {
            return Report::new(Progress::Refused, "not lent");
        }
        if self.last.elapsed() >= SETTLE_STEP {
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
                self.changed = Instant::now();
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
            (["state", vm, ..], Some(h)) => self.state(vm, h).reply(),
            (["status", ..], _) => {
                self.reconcile();
                json!({"lent": self.lent, "jack": {"headphones": self.jack.headphones, "mic": self.jack.mic}, "vms": self.seen,
                       "protection": self.protection(), "refused": self.audio.mistakes()})
                    .to_string()
            }
            _ => format!("error: attach <vm> <{0}> | detach <vm> [reason] <{0}> | state <vm> <{0}> | status", HANDLES.join("|")),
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
        let ready = uevent::poll(&fds, Some(s.due().min(s.watch_due())));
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
            s.changed = Instant::now();
        }
        if hardware || hit(3) {
            s.poll_jack();
        }
        if hit(2) {
            fs = files()?;
            let now = nodes_from();
            if now != from {
                from = now;
                s.changed = Instant::now();
            }
        }
        if s.watch_due().is_zero() && s.watch() || s.due().is_zero() {
            s.reconcile();
        }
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
    p.extend(std::fs::read_dir(VMS).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| (e.path(), mask)));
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
            let h = Handle::new(&format!("audio:{arg}"), "mship.audio", label, icon, *dir, group).version("1.1").caps(caps).control(CTL, Some(arg));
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
        s.guards.get_mut("speaker").unwrap().until = Some(Instant::now());
        assert!(s.watch() && s.open("speaker").is_ok());
        // the kernel's limit is gone
        says.set("Ear", Some("20"));
        assert!(s.watch() && s.open("earpiece").unwrap_err().contains("goes up to 20"));
    }

    #[test]
    fn shut_for_longer_each_time() {
        let now = Instant::now();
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
        assert!(hs.iter().all(|h| h.present && h.check().is_ok() && h.versions == ["1.1"]));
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
