//! The sound of a phone call (mship.audio, "Calls"). The speech runs between the modem and the audio DSP; it never passes this
//! service or a VM. Here is what the VM's user wants of it (output, volume, mute), whether that is allowed, and when the
//! path runs. The path itself is a phone's ([`VoicePath`]).
//!
//! The VM's own sound is cut off from the phone during a call: Android plays its side of the call into the output
//! the user chose, and in a VM that is noise at full level (AOSP's audio HAL has no modem and gives random bytes). When it isn't
//! known how a call is, that counts as a call without speech: silence.
//!
//! No VM hears a real microphone from the moment a call is dialed or answered until it is over: that comes before the speech
//! starts, and ends after it stopped.
//!
//! When the speech stops or a call ends, somebody may still have the phone at the ear: every VM's sound is silent for a moment and
//! then comes back slowly ([`Fade`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use mship_core::protection::State as Protected;
use mship_devices::call::{LOST, State};
use mship_devices::log;
use serde_json::{Value, json};

/// The VM is still in its call for a while after the network ended it: Android plays a tone of up to 5 s first.
const TAIL: Duration = Duration::from_secs(6);
/// After a call no VM is heard for this long, then each comes back from LOWEST over RISE.
const SILENT: Duration = Duration::from_secs(2);
const RISE: Duration = Duration::from_secs(3);
const LOWEST: f64 = 0.01;
/// how often the volumes are raised, and the most time one raise may make up for: a service that was held up doesn't jump
const STEP: Duration = Duration::from_millis(200);
const STRIDE: Duration = Duration::from_millis(400);
/// a PipeWire that doesn't do it after this long is asked less often
const PATIENCE: Duration = Duration::from_secs(20);
/// an output is asked this often to close; then the sound comes back anyway, and has to prove itself
const CLOSE: u32 = 25;
/// it plays for this long and doesn't work: closed again. Twice as long each further time
const PROOF: Duration = Duration::from_secs(1);
/// The state of a call is lost for this long: the other VMs are heard again.
const FORGOTTEN: Duration = Duration::from_secs(60);
/// Nobody knows how the call is: it is over once the VM played nothing at all for this long.
const STILL: Duration = Duration::from_secs(5);
const LOST_TEXT: &str = "nobody says how the call is: the VM's sound stays off until the call is over or the VM has stopped playing";
/// A path that didn't start is tried again after this long, so many times in a call.
const AGAIN: Duration = Duration::from_secs(5);
const TRIES: u32 = 3;
/// the volume a path starts with, until it takes the VM's
const LOW: u8 = 10;
/// The VM's sound may still run on the loudspeaker from its ringtone. As the first output of a call it counts after this long.
const LOUD: Duration = Duration::from_secs(3);

/// What a call plays on; its name is the handle's and the VM node's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Earpiece,
    Speaker,
    Headset,
}

pub const OUTPUTS: [Output; 3] = [Output::Earpiece, Output::Headset, Output::Speaker];

impl Output {
    pub fn name(self) -> &'static str {
        match self {
            Self::Earpiece => "earpiece",
            Self::Speaker => "speaker",
            Self::Headset => "headset",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub output: Output,
    /// 0 to 100, the VM's volume steps spread over it
    pub volume: u8,
    /// the far end hears silence
    pub mute: bool,
}

/// A phone's speech path.
pub trait VoicePath {
    /// Why this phone has none.
    fn missing(&self) -> Option<String>;
    /// Can it carry speech to this output?
    fn reaches(&self, o: Output) -> bool;
    /// Start it. `s.mute` must hold before the first frame goes to the far end. The path must end with this process, however
    /// that ends (an open PCM does).
    fn start(&mut self, s: Settings) -> Result<(), String>;
    /// Change a running one: all of `s`, mute included.
    fn set(&mut self, s: Settings) -> Result<(), String>;
    /// Err: it ended by itself.
    fn runs(&self) -> Result<(), String>;
    /// Its state in the kernel's word.
    fn says(&self) -> Option<String> {
        None
    }
    /// Silent both ways when it returns.
    fn stop(&mut self);
}

/// The VM's sound card controls (`<vm>/audio/controls`, from the sound backend): `mic=0|1 voice=0..100`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Controls {
    pub mic: bool,
    pub voice: u8,
}

impl Controls {
    /// None: not there, or not complete.
    pub fn parse(text: &str) -> Option<Self> {
        let of = |k: &str| text.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('='));
        let mic = match of("mic")? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        Some(Self { mic, voice: of("voice")?.parse().ok().filter(|v| *v <= 100)? })
    }
}

/// What the call's VM has now.
pub struct Facts<'a> {
    /// the one output its sound runs on. None: none, or several
    pub playing: Option<Output>,
    /// Err: why this output may not play for it (not lent, its protection)
    pub allowed: &'a dyn Fn(Output) -> Result<(), String>,
    /// it holds the microphones
    pub mic: bool,
    /// no VM's own recording is linked to a real microphone: seen, not only asked for
    pub mics_off: bool,
    pub controls: Option<Controls>,
}

/// The VMs' sound after a call. What is turned down is the soft volume of a VM node's phone side (`.out`): it replaces the
/// node's channel volumes, which stay as the user has them, and the session manager doesn't store it. The node's volume is
/// right when both are the same, so nothing has to be remembered, not even over a restart of this service.
#[derive(Default)]
pub struct Fade {
    since: Option<Instant>,
    /// what each node was last told
    told: BTreeMap<String, Was>,
    /// silent for longer: the phone's outputs aren't closed yet ([`Outputs`])
    hold: bool,
    /// a node isn't yet as it has to be, and when PipeWire last did what it was told
    waits: bool,
    /// some sound is still kept off, and comes back later
    later: bool,
    moved: Option<Instant>,
}

/// A node was told this part of its right volume, which was `right`.
#[derive(Clone)]
struct Was {
    part: f64,
    right: Vec<f64>,
    at: Instant,
}

/// The phone's own outputs after speech. An amplifier may switch them off with the speech, and on again only when their stream
/// is opened the next time: one that PipeWire kept open stays silent, and no error says so. So they are closed during the
/// silence, and when something plays, their protection has to say that they work.
#[derive(Default)]
struct Outputs {
    /// not seen closed yet: how often that was asked for
    closing: Option<u32>,
    /// nothing has shown yet that these work
    unproven: BTreeSet<String>,
    /// something plays there since then, and they don't work
    dead: Option<Instant>,
    /// how often they had to be closed again
    again: u32,
}

/// A node's channel volumes and soft volumes, as read.
pub type Volumes = (Vec<f64>, Vec<f64>);

/// What to do with a VM node now.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Turn {
    /// it may be linked to the phone's device
    pub link: bool,
    /// soft volumes to set
    pub set: Option<Vec<f64>>,
    /// it isn't yet as it has to be in the end
    pub waits: bool,
}

/// How loud a node is, as a part of its right volume. None: that can't be said.
fn level(v: &Volumes) -> Option<f64> {
    let (right, soft) = v;
    if right.is_empty() || right.len() != soft.len() || right.iter().chain(soft).any(|x| !x.is_finite() || *x < 0.0) {
        return None;
    }
    // a channel that is off must be off
    let part = |(r, s): (&f64, &f64)| if *r > 0.0 { s / r } else if *s > 1e-6 { f64::INFINITY } else { 0.0 };
    let all = right.iter().zip(soft).map(part).fold(0.0, f64::max);
    Some(if right.iter().all(|r| *r == 0.0) && all == 0.0 { 1.0 } else { all })
}

/// PipeWire's text has six decimals.
fn same(a: f64, b: f64) -> bool {
    (a - b).abs() <= 2e-3 * b.abs() + 2e-6
}

fn right(v: &Volumes) -> bool {
    v.0.len() == v.1.len() && v.0.iter().zip(&v.1).all(|(a, b)| same(*b, *a))
}

impl Fade {
    fn begin(&mut self, now: Instant) {
        *self = Self { since: Some(now), waits: true, moved: Some(now), hold: self.hold, ..Self::default() };
    }

    pub fn on(&self) -> bool {
        self.since.is_some()
    }

    pub fn silent(&self, now: Instant) -> bool {
        self.since.is_some_and(|t| self.hold || now.saturating_duration_since(t) < SILENT)
    }

    /// One VM node, `name`: does its VM want it on the phone's device (`wanted`), is it there (`linked`), and how loud is it.
    /// What is set must be set before what is linked: whoever writes the channel volumes, even the same ones (the session
    /// manager does, when it starts), takes the soft ones out of force, and they still read as before.
    pub fn turn(&mut self, name: &str, wanted: bool, linked: bool, volumes: Option<&Volumes>, now: Instant) -> Turn {
        if !self.on() {
            return Turn { link: wanted, ..Turn::default() };
        }
        let seen = volumes.and_then(|v| level(v).map(|l| (v, l)));
        let told = self.told.get(name).cloned();
        let set = |this: &mut Self, v: &Volumes, part: f64| {
            this.told.insert(name.into(), Was { part, right: v.0.clone(), at: now });
            Some(v.0.iter().map(|x| x * part).collect())
        };
        // low, and another value than it has: read back, it proves that PipeWire did it
        let lowest = |seen: f64| if same(seen, LOWEST) { LOWEST * 0.8 } else { LOWEST };
        if self.silent(now) {
            // a link that doesn't go away is at least quiet
            let quiet = seen.filter(|(_, l)| linked && *l > LOWEST * 1.01).and_then(|(v, l)| set(self, v, lowest(l)));
            return Turn { link: false, set: quiet, waits: wanted };
        }
        let Some((v, l)) = seen else { return Turn { link: false, set: None, waits: wanted || linked } };
        if !wanted {
            // not heard: its volume is put right at once
            self.told.remove(name);
            let wrong = !right(v);
            return Turn { link: false, set: (wrong && !linked).then(|| v.0.clone()), waits: wrong };
        }
        match told {
            // it did what it was told
            Some(Was { part, right, .. }) if !linked && part <= LOWEST && right == v.0 && same(l, part) => {
                self.moved = Some(now);
                Turn { link: true, set: set(self, v, part), waits: true }
            }
            // all the way up; a change after that is the user's
            Some(was) if linked && was.part == 1.0 && (right(v) || was.right != v.0) => Turn { link: true, ..Turn::default() },
            // from where it is, by the time since the last time, up to what is right
            Some(was) if linked && was.right == v.0 && (l < was.part || same(l, was.part)) => {
                if same(l, was.part) {
                    self.moved = Some(now);
                }
                let t = now.saturating_duration_since(was.at).min(STRIDE);
                let up = LOWEST.powf(-t.as_secs_f64() / RISE.as_secs_f64());
                Turn { link: true, set: set(self, v, (l.max(LOWEST / 2.0) * up).min(1.0)), waits: true }
            }
            // new, louder than it was told, or changed by somebody: off, and from below
            _ => Turn { link: false, set: set(self, v, lowest(l)), waits: true },
        }
    }

    /// All nodes were looked at, and some wait or none.
    fn done(&mut self, waits: bool, later: bool, now: Instant) -> bool {
        (self.waits, self.later) = (waits, later);
        let over = !waits && !later && !self.hold && self.since.is_some_and(|t| now.saturating_duration_since(t) >= SILENT + RISE);
        if over {
            *self = Self::default();
        }
        over
    }

    fn due(&self, now: Instant) -> Option<Duration> {
        let t = now.saturating_duration_since(self.since?);
        let works = self.moved.is_some_and(|m| now.saturating_duration_since(m) < PATIENCE);
        match () {
            () if self.hold && works => Some(STEP),
            () if t < SILENT => Some((SILENT - t).min(STEP * 2)),
            () if self.later && !self.waits => works.then_some(STEP * 2),
            () => Some(if works { STEP } else { PATIENCE / 5 }),
        }
    }

    fn status(&self, now: Instant) -> Value {
        let low = self.told.values().map(|w| w.part).fold(1.0, f64::min);
        if self.silent(now) { json!({"state": "silent", "level": 0.0}) } else if self.on() { json!({"state": "fading", "level": low}) } else { json!({"state": "none", "level": 1.0}) }
    }
}

pub struct Call {
    pub fade: Fade,
    outputs: Outputs,
    /// the call's VM gives no noise of its own in a call: its audio HAL is ours, which is what its call controls say
    clean: bool,
    /// the other VMs are silent in this call: the phone has a speech path, and what they play would be at the ear too. Since
    /// when nobody knows how the call is
    alone: bool,
    forgotten: Option<Instant>,
    path: Box<dyn VoicePath>,
    vm: String,
    state: State,
    /// the VM doesn't run: nobody can speak in its call
    absent: bool,
    heard: Instant,
    /// since when the VM plays nothing. None: it plays, or that can't be seen
    still: Option<Instant>,
    /// when the last call ended
    ended: Option<Instant>,
    /// the VM's sound stays off the earpiece until its stream there was seen stopped
    ear: bool,
    /// the output the VM's sound was seen on in this call. None: not yet, then the earpiece
    output: Option<Output>,
    /// since when it runs on the loudspeaker, before it was seen elsewhere
    loud: Option<Instant>,
    on: Option<Settings>,
    /// what the VM wants and may have now. None: no speech, see `why`
    wanted: Option<Settings>,
    /// starts that failed in this call, and when the last did
    failed: (u32, Option<Instant>),
    /// why there is no speech
    why: String,
    /// the last thing that went wrong, in this call or an earlier one
    error: Option<(String, Instant)>,
}

impl Call {
    pub fn new(path: Box<dyn VoicePath>) -> Self {
        Self { fade: Fade::default(), outputs: Outputs::default(), clean: false, alone: false, forgotten: None, path, vm: String::new(), state: State::Idle, absent: false, heard: Instant::now(), still: None, ended: None, ear: false, output: None, loud: None, on: None, wanted: None,
               failed: (0, None), why: String::new(), error: None }
    }

    /// The modem service's word. True: something changed.
    pub fn told(&mut self, vm: &str, state: State, now: Instant) -> bool {
        let same = self.vm == vm;
        if self.state == State::Idle && state == State::Idle || !same && state == State::Idle {
            return false; // no call, or that of another VM is over
        }
        self.heard = now;
        if same && self.state == state {
            return false;
        }
        // one that only rang: nobody had the phone at the ear, and the VM wasn't in a call
        let rang = matches!(self.state, State::Idle | State::Ringing);
        if !rang && (!same || state == State::Idle) {
            self.fade.begin(now);
        }
        self.clean &= same;
        if !same || self.state == State::Idle || state == State::Idle {
            self.halt("the call is over", now);
            (self.output, self.loud, self.failed, self.absent) = (None, None, (0, None), false);
        }
        self.ended = match state {
            State::Idle if !rang => Some(now),
            State::Idle | State::Ringing if same => self.ended,
            _ => None,
        };
        self.ear = true;
        self.vm = vm.into();
        (self.state, self.still) = (state, None);
        self.alone = self.path.missing().is_none();
        self.forgotten = (state == State::Unknown).then_some(now);
        true
    }

    /// Is there a call, or may there be one?
    pub fn up(&self) -> bool {
        self.state != State::Idle
    }

    pub fn vm(&self) -> Option<&str> {
        self.up().then_some(self.vm.as_str())
    }

    /// Does the call want speech that doesn't run yet?
    pub fn waits(&self) -> bool {
        self.state.speech() && self.on.is_none()
    }

    /// Is this VM's own sound on `output` cut off? While it rings only the earpiece, where its call starts: the ringtone is
    /// the VM's sound. Just after another call it may still play that one, and where that is noise it stays off.
    pub fn cuts(&self, vm: &str, output: &str, now: Instant) -> bool {
        if self.vm != vm {
            return self.alone && self.talks();
        }
        match self.state {
            State::Ringing => output == Output::Earpiece.name() || !self.clean && self.tail(now).is_some(),
            State::Idle => self.tail(now).is_some() || self.ear && output == Output::Earpiece.name(),
            _ => true,
        }
    }

    /// Do all VMs record silence instead of the microphones? Not while it only rings: nobody listens at the other end yet. A
    /// call nobody knows anything of counts until it is taken as over.
    pub fn mutes(&self) -> bool {
        self.talks()
    }

    /// Is there a call that somebody may have at the ear?
    pub fn talks(&self) -> bool {
        !matches!(self.state, State::Idle | State::Ringing) && !self.absent
    }

    /// Where the speech runs now, and its volume.
    pub fn side(&self) -> Option<(Output, u8)> {
        self.on.map(|s| (s.output, s.volume))
    }

    /// Does the speech leave the side it is on with this?
    pub fn turns(&self, facts: &Facts) -> bool {
        self.on.is_some_and(|on| self.want(facts).ok().map(|s| s.output) != Some(on.output))
    }

    /// How loud a VM node is after a call, as a part of its right volume.
    pub fn part(&self, name: &str, now: Instant) -> f64 {
        if !self.fade.on() { 1.0 } else if self.fade.silent(now) { 0.0 } else { self.fade.told.get(name).map_or(0.0, |w| w.part) }
    }

    fn tail(&self, now: Instant) -> Option<Duration> {
        self.ended.map(|t| (t + TAIL).saturating_duration_since(now)).filter(|d| !d.is_zero())
    }

    /// The VM whose sound is, at least in part, cut off.
    pub fn cutting(&self, now: Instant) -> Option<&str> {
        (self.up() || self.ear || self.tail(now).is_some()).then_some(self.vm.as_str())
    }

    /// The VM of a call that is, or was a moment ago: what has to be known after a restart of this service.
    pub fn recent(&self, now: Instant) -> Option<&str> {
        self.cutting(now).or(self.fade.on().then_some(self.vm.as_str()))
    }

    /// When to look again. None: no call.
    pub fn due(&self, now: Instant) -> Option<Duration> {
        self.cutting(now).map(|_| Duration::from_secs(1)).into_iter().chain(self.fade.due(now)).chain(self.outputs.dead.map(|_| STEP * 2)).min()
    }

    /// All VM nodes had their turn ([`Fade::turn`]). True once: all are as loud as they should be.
    pub fn turned(&mut self, waits: bool, now: Instant) -> bool {
        let later = self.tail(now).is_some() || self.cutting(now).is_some() && !self.up();
        let over = self.fade.done(waits, later, now);
        if over {
            log("the call is over: the VMs' sound is back");
        }
        over
    }

    /// Does this VM's audio HAL give silence, not noise, as the far end's voice?
    pub fn clean(&mut self, clean: bool) {
        self.clean = clean;
    }

    fn close(&mut self) {
        self.outputs = Outputs { closing: Some(0), again: self.outputs.again, ..Outputs::default() };
        self.fade.hold = true;
    }

    pub fn closing(&self) -> bool {
        self.outputs.closing.is_some()
    }

    /// The phone's own outputs that are there, and whether each is closed. True: ask for those that aren't.
    pub fn closed(&mut self, all: &[(&str, bool)]) -> bool {
        let Some(asked) = self.outputs.closing else { return false };
        let closed = all.iter().all(|(_, c)| *c);
        if !closed && asked < CLOSE {
            self.outputs.closing = Some(asked + 1);
            return true;
        }
        if !closed {
            log("after the call: an output stays open, something else plays there");
        }
        self.outputs.unproven = all.iter().map(|(k, _)| k.to_string()).collect();
        (self.outputs.closing, self.fade.hold) = (None, false);
        false
    }

    pub fn unproven(&self) -> Vec<String> {
        self.outputs.unproven.iter().cloned().collect()
    }

    /// What plays on outputs that aren't proven yet, and what their protection says. Those that don't work are closed again.
    pub fn proves(&mut self, play: &[(String, Protected)], now: Instant) {
        for (k, _) in play.iter().filter(|(_, s)| *s == Protected::Active) {
            self.outputs.unproven.remove(k);
            log(format!("{k}: works after the call"));
        }
        if self.outputs.unproven.is_empty() {
            self.outputs.again = 0;
        }
        if !play.iter().any(|(_, s)| *s == Protected::Ready) {
            self.outputs.dead = None;
            return;
        }
        let since = *self.outputs.dead.get_or_insert(now);
        if now.saturating_duration_since(since) >= PROOF * 2u32.pow(self.outputs.again.min(6)) {
            log("after the call: an output plays and doesn't work: closed and opened again");
            self.outputs.again += 1;
            self.fade.begin(now);
            self.close();
        }
    }

    /// This service starts: what was heard after a call before, comes back from silence.
    pub fn restarted(&mut self, speech: bool, now: Instant) {
        self.fade.begin(now);
        if speech {
            self.close();
        }
    }

    /// The speech is about to stop: the VMs' sound has to be off before, it may come out where the speech did.
    pub fn stops(&mut self, facts: &Facts, now: Instant) -> bool {
        self.look(facts.playing, now);
        self.on.is_some() && (self.lost(now) || self.path.runs().is_err() || self.want(facts).is_err())
    }

    /// Will `state` be the end of a call or of its speech?
    pub fn ends(&self, vm: &str, state: State) -> bool {
        self.vm == vm && self.up() && (self.on.is_some() && !state.speech() || state == State::Idle && self.state != State::Ringing) || self.vm != vm && self.on.is_some() && state != State::Idle
    }

    /// True once, when the VM's own sound may come back.
    pub fn restores(&mut self, now: Instant) -> bool {
        !self.up() && self.ended.is_some() && self.tail(now).is_none() && self.ended.take().is_some()
    }

    /// The phone must not sleep: speech runs, or may in a moment.
    pub fn awake(&self) -> bool {
        self.up() && self.state != State::Unknown && self.path.missing().is_none()
    }

    /// The outputs the call's VM plays on, whether they reach the phone or not. None: that can't be seen now. A call nobody
    /// knows anything of ends here, never by time alone: the VM may still be in it.
    pub fn plays_on(&mut self, on: Option<&[Output]>, now: Instant) {
        if !self.up() && self.tail(now).is_none() && on.is_some_and(|o| !o.contains(&Output::Earpiece)) {
            self.ear = false;
        }
        if on.is_none_or(|o| !o.is_empty()) {
            self.still = None;
        } else if now.saturating_duration_since(*self.still.get_or_insert(now)) >= STILL && self.state == State::Unknown {
            self.gone(now, "the VM stopped playing");
        }
    }

    /// Does the call's VM run?
    pub fn vm_runs(&mut self, runs: bool, now: Instant) {
        self.absent = !runs;
        if !runs {
            self.vm_ended(now);
        }
    }

    /// The call's VM ended, and its sound with it.
    fn vm_ended(&mut self, now: Instant) {
        if self.state == State::Unknown {
            self.gone(now, "the VM ended");
        }
        if !self.up() {
            (self.ear, self.ended) = (false, self.ended.map(|_| now.checked_sub(TAIL).unwrap_or(now)));
        }
    }

    fn gone(&mut self, now: Instant, why: &str) {
        log(format!("{}: call: taken as over: {why}", self.vm));
        self.told(&self.vm.clone(), State::Idle, now);
    }

    /// The modem service said nothing for too long. True: something changed.
    pub fn listen(&mut self, now: Instant) -> bool {
        if !self.lost(now) {
            return false;
        }
        log(format!("{}: call: the modem service says nothing more", self.vm));
        self.error = Some(("the modem service said nothing more about the call".into(), now));
        (self.state, self.still, self.forgotten) = (State::Unknown, None, Some(now));
        true
    }

    fn lost(&self, now: Instant) -> bool {
        self.up() && self.state != State::Unknown && now.saturating_duration_since(self.heard) >= LOST
    }

    /// Start, change or stop the speech.
    pub fn update(&mut self, facts: &Facts, now: Instant) {
        self.look(facts.playing, now);
        if self.alone && self.forgotten.is_some_and(|t| now.saturating_duration_since(t) >= FORGOTTEN) {
            self.alone = false;
            self.fade.begin(now);
        }
        if self.on.is_some()
            && let Err(e) = self.path.runs()
        {
            self.give_up(e, now);
        }
        let want = self.want(facts);
        self.wanted = want.as_ref().ok().copied();
        match want {
            Err(why) => self.halt(&why, now),
            Ok(s) if self.on == Some(s) => {}
            Ok(_) if self.on.is_none() && !facts.mics_off => self.why = "the VMs' microphones aren't seen off yet".into(),
            Ok(s) => self.run(s, now),
        }
    }

    fn look(&mut self, playing: Option<Output>, now: Instant) {
        if !self.state.speech() {
            self.loud = None;
            return;
        }
        match playing {
            Some(Output::Speaker) if self.output.is_none() => {
                if now.saturating_duration_since(*self.loud.get_or_insert(now)) >= LOUD {
                    self.output = playing;
                }
            }
            Some(_) => self.output = playing,
            None => self.loud = None,
        }
    }

    fn want(&self, f: &Facts) -> Result<Settings, String> {
        if self.state == State::Unknown {
            return Err(LOST_TEXT.into());
        }
        if !self.state.speech() {
            return Err(self.state.word().into());
        }
        if let Some(why) = self.path.missing() {
            return Err(why);
        }
        if self.failed.0 >= TRIES {
            return Err(self.why.clone());
        }
        // without them the VM's mute button would do nothing, and its user would be heard
        let c = f.controls.ok_or("the VM's sound card doesn't say its call volume and mute")?;
        let output = self.output.unwrap_or(Output::Earpiece);
        if !self.path.reaches(output) {
            return Err(format!("no speech on the {}", output.name()));
        }
        (f.allowed)(output)?;
        // before it rings there, only the network is at the other end: its tones and announcements are heard, and it hears nothing
        Ok(Settings { output, volume: c.voice, mute: !c.mic || !f.mic || self.state == State::Dialing })
    }

    fn run(&mut self, s: Settings, now: Instant) {
        if self.on.is_some() {
            match self.path.set(s) {
                Ok(()) => self.plays(s),
                Err(e) => self.give_up(e, now),
            }
            return;
        }
        if self.failed.1.is_some_and(|t| now.saturating_duration_since(t) < AGAIN) {
            return;
        }
        // quiet and mute first, then as the VM wants it
        (self.outputs, self.fade.hold) = (Outputs::default(), false); // it opens them itself
        match self.path.start(Settings { volume: s.volume.min(LOW), mute: true, ..s }).and_then(|()| self.path.set(s)) {
            Ok(()) => self.plays(s),
            Err(e) => {
                self.fade.begin(now);
                self.path.stop();
                self.close();
                self.failed = (self.failed.0 + 1, Some(now));
                self.error = Some((e.clone(), now));
                log(format!("{}: call: no speech: {e}", self.vm));
                self.why = e;
            }
        }
    }

    fn plays(&mut self, s: Settings) {
        if self.on.map(|o| (o.output, o.mute)) != Some((s.output, s.mute)) {
            log(format!("{}: call on the {}{}", self.vm, s.output.name(), if s.mute { ", microphone off" } else { "" }));
        }
        (self.on, self.why) = (Some(s), String::new());
    }

    /// It ran and broke: nothing more in this call.
    fn give_up(&mut self, e: String, now: Instant) {
        self.halt(&e, now);
        self.failed.0 = TRIES;
        self.error = Some((e, now));
    }

    fn halt(&mut self, why: &str, now: Instant) {
        if self.on.take().is_some() {
            self.fade.begin(now);
            self.path.stop();
            self.close();
            log(format!("{}: call: speech stopped: {why}", self.vm));
        }
        self.why = why.into();
    }

    /// The VMs' sound after a call.
    pub fn after(&self, now: Instant) -> Value {
        let mut v = self.fade.status(now);
        v["outputs"] = json!(if self.closing() { "closing" } else if self.outputs.unproven.is_empty() { "ok" } else { "not proven yet" });
        v
    }

    /// States and numbers only. Times are seconds ago.
    pub fn status(&self, now: Instant) -> Value {
        let ago = |t: Instant| (now.saturating_duration_since(t).as_secs_f64() * 10.0).round() / 10.0;
        let settings = |s: Option<Settings>| s.map(|s| json!({"output": s.output.name(), "volume": s.volume, "mute": s.mute}));
        json!({"vm": self.vm(), "state": self.state.word(), "reported_ago": self.up().then(|| ago(self.heard)),
               "path": self.path.missing().unwrap_or_else(|| "ok".into()), "path_state": self.path.says(),
               "wanted": settings(self.wanted), "done": settings(self.on), "why": self.why,
               "last_error": self.error.as_ref().map(|e| &e.0), "last_error_ago": self.error.as_ref().map(|e| ago(e.1))})
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.halt("the audio service ends", Instant::now());
    }
}

#[cfg(test)]
impl Call {
    /// The modem service said nothing for too long.
    pub fn silence(&mut self) {
        self.heard = self.heard.checked_sub(LOST).unwrap();
    }

    pub fn again(&self) -> u32 {
        self.outputs.again
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct Log {
        did: Vec<String>,
        fail: bool,
        died: bool,
        none: bool,
    }
    struct Fake(Rc<RefCell<Log>>);
    impl Fake {
        fn did(&self, what: &str, s: Settings) -> Result<(), String> {
            let mut l = self.0.borrow_mut();
            l.did.push(format!("{what} {} {}{}", s.output.name(), s.volume, if s.mute { " mute" } else { "" }));
            if l.fail { Err("broken".into()) } else { Ok(()) }
        }
    }
    impl VoicePath for Fake {
        fn missing(&self) -> Option<String> {
            self.0.borrow().none.then(|| "no path".into())
        }
        fn reaches(&self, o: Output) -> bool {
            o != Output::Headset
        }
        fn start(&mut self, s: Settings) -> Result<(), String> {
            self.did("start", s)
        }
        fn set(&mut self, s: Settings) -> Result<(), String> {
            self.did("set", s)
        }
        fn runs(&self) -> Result<(), String> {
            if self.0.borrow().died { Err("died".into()) } else { Ok(()) }
        }
        fn stop(&mut self) {
            self.0.borrow_mut().did.push("stop".into());
        }
    }

    struct Bench {
        call: Call,
        log: Rc<RefCell<Log>>,
        now: Instant,
        playing: Option<Output>,
        allowed: Vec<Output>,
        mic: bool,
        mics_off: bool,
        controls: Option<Controls>,
    }
    impl Bench {
        fn new() -> Self {
            let log = Rc::new(RefCell::new(Log::default()));
            Self { call: Call::new(Box::new(Fake(log.clone()))), log, now: Instant::now(), playing: Some(Output::Earpiece),
                   allowed: OUTPUTS.to_vec(), mic: true, mics_off: true, controls: Some(Controls { mic: true, voice: 60 }) }
        }
        fn told(&mut self, s: State) -> Vec<String> {
            self.call.told("a", s, self.now);
            self.look()
        }
        fn look(&mut self) -> Vec<String> {
            self.call.listen(self.now);
            let allowed = |o: Output| if self.allowed.contains(&o) { Ok(()) } else { Err(format!("{} not allowed", o.name())) };
            self.call.update(&Facts { playing: self.playing, allowed: &allowed, mic: self.mic, mics_off: self.mics_off, controls: self.controls }, self.now);
            std::mem::take(&mut self.log.borrow_mut().did)
        }
        fn after(&mut self, d: Duration) -> Vec<String> {
            self.now += d;
            self.call.heard = self.now;
            self.look()
        }
    }
    const START: [&str; 2] = ["start earpiece 10 mute", "set earpiece 60"];

    #[test]
    fn a_call() {
        let mut b = Bench::new();
        // the network may say something before it rings there; it hears nothing
        assert_eq!(b.told(State::Dialing), ["start earpiece 10 mute", "set earpiece 60 mute"]);
        assert_eq!(b.told(State::Alerting), ["set earpiece 60"]);
        assert!(b.told(State::Active).is_empty());
        // the speaker button: the VM's sound stops for a moment (or both run), then runs on the speaker
        b.playing = None;
        assert!(b.look().is_empty());
        b.playing = Some(Output::Speaker);
        assert_eq!(b.look(), ["set speaker 60"]);
        b.playing = Some(Output::Headset); // the path doesn't reach it: nowhere else instead
        assert_eq!(b.look(), ["stop"]);
        b.playing = Some(Output::Speaker);
        assert_eq!(b.look(), ["start speaker 10 mute", "set speaker 60"]);
        b.controls = Some(Controls { mic: false, voice: 60 });
        assert_eq!(b.look(), ["set speaker 60 mute"]);
        // mute stays over a switch and a restart
        b.playing = Some(Output::Earpiece);
        assert_eq!(b.look(), ["set earpiece 60 mute"]);
        assert_eq!(b.told(State::Held), ["stop"]);
        assert_eq!(b.told(State::Active), ["start earpiece 10 mute", "set earpiece 60 mute"]);
        b.controls = Some(Controls { mic: true, voice: 80 });
        assert_eq!(b.look(), ["set earpiece 80"]);
        assert_eq!(b.told(State::Idle), ["stop"]);
    }

    #[test]
    fn starts_on_the_earpiece() {
        let mut b = Bench::new();
        b.playing = None;
        assert_eq!(b.told(State::Active), START);
        b.told(State::Idle);
        // the ringtone ran on the loudspeaker
        b.playing = Some(Output::Speaker);
        assert!(b.told(State::Ringing).is_empty());
        assert!(b.told(State::Answering).is_empty());
        assert_eq!(b.told(State::Active), START);
        assert!(b.after(Duration::from_secs(1)).is_empty());
        b.playing = Some(Output::Earpiece);
        assert!(b.after(Duration::from_secs(1)).is_empty());
        b.playing = Some(Output::Speaker); // now it is the user's wish
        assert_eq!(b.look(), ["set speaker 60"]);
        // the next call doesn't start on the last one's output; one that stays on the loudspeaker is meant so
        b.told(State::Idle);
        assert_eq!(b.told(State::Active), START);
        assert!(b.after(LOUD / 2).is_empty());
        assert_eq!(b.after(LOUD / 2), ["set speaker 60"]);
    }

    #[test]
    fn only_what_the_vm_holds() {
        let mut b = Bench::new();
        b.mic = false;
        assert_eq!(b.told(State::Active), ["start earpiece 10 mute", "set earpiece 60 mute"]);
        b.mic = true;
        assert_eq!(b.look(), ["set earpiece 60"]);
        // the microphones are taken away in the call
        b.mic = false;
        assert_eq!(b.look(), ["set earpiece 60 mute"]);
        // the output is taken away, or its protection is lost: never another one in its place
        b.allowed = vec![Output::Speaker];
        assert_eq!(b.look(), ["stop"]);
        assert_eq!(b.call.why, "earpiece not allowed");
        assert!(b.look().is_empty() && b.call.waits());
        b.allowed = vec![Output::Earpiece];
        assert_eq!(b.look(), ["start earpiece 10 mute", "set earpiece 60 mute"]);
    }

    #[test]
    fn a_vm_that_cannot_say_mute_is_not_heard() {
        let mut b = Bench::new();
        b.controls = None;
        assert!(b.told(State::Active).is_empty());
        assert!(b.call.why.contains("mute"));
        b.controls = Some(Controls { mic: false, voice: 5 });
        assert_eq!(b.look(), ["start earpiece 5 mute", "set earpiece 5 mute"]);
        b.controls = None; // its sound backend died
        assert_eq!(b.look(), ["stop"]);
    }

    #[test]
    fn not_knowing_is_silence() {
        let mut b = Bench::new();
        b.told(State::Active);
        b.now += LOST / 2;
        assert!(b.told(State::Active).is_empty()); // said again
        b.now += LOST - Duration::from_secs(1);
        assert!(b.look().is_empty());
        b.now += Duration::from_secs(1);
        assert_eq!(b.look(), ["stop"]);
        assert!(b.call.up() && b.call.cuts("a", "speaker", b.now)); // the VM may still play its side of it
        assert_eq!(b.told(State::Active), START); // the modem service is back
        assert_eq!(b.told(State::Unknown), ["stop"]);
        // its stream still runs after minutes: it may be the call's noise
        for _ in 0..600 {
            b.now += Duration::from_secs(1);
            b.call.plays_on(Some(&[Output::Earpiece]), b.now);
            assert!(b.look().is_empty() && b.call.cuts("a", "earpiece", b.now) && b.call.cuts("a", "speaker", b.now));
        }
        assert_eq!(b.call.why, LOST_TEXT);
        // it can't be seen, or stops for a moment only
        for on in [Some(&[][..]), None, Some(&[]), Some(&[Output::Speaker]), Some(&[])] {
            b.now += STILL - Duration::from_secs(1);
            b.call.plays_on(on, b.now);
            assert!(b.call.up());
        }
        // stopped: the next thing it plays is heard again
        b.now += STILL;
        b.call.plays_on(Some(&[]), b.now);
        b.now += TAIL;
        b.call.plays_on(Some(&[]), b.now);
        b.call.plays_on(Some(&[Output::Earpiece]), b.now);
        assert!(!b.call.up() && !b.call.cuts("a", "speaker", b.now) && !b.call.cuts("a", "earpiece", b.now));
        // a call that is known isn't over because the VM is silent; one of a VM that ended is
        b.told(State::Dialing);
        b.now += STILL * 2;
        b.call.plays_on(Some(&[]), b.now);
        b.call.vm_ended(b.now);
        assert!(b.call.up());
        b.told(State::Unknown);
        b.call.plays_on(Some(&[]), b.now);
        assert!(b.call.up());
        b.call.vm_ended(b.now);
        assert!(!b.call.up() && b.call.cutting(b.now).is_none() && b.call.restores(b.now));
        let log = b.log.clone();
        b.told(State::Active);
        drop(b);
        assert_eq!(log.borrow().did.last().map(String::as_str), Some("stop"));
    }

    #[test]
    fn what_the_status_says() {
        let mut b = Bench::new();
        let s = b.call.status(b.now);
        assert!(["vm", "reported_ago", "wanted", "done", "last_error"].iter().all(|k| s[k].is_null()));
        b.mics_off = false;
        b.told(State::Active);
        b.now += Duration::from_millis(2500);
        let (s, ear) = (b.call.status(b.now), json!({"output": "earpiece", "volume": 60, "mute": false}));
        assert!(s["state"] == "active" && s["reported_ago"] == 2.5 && s["wanted"] == ear && s["done"].is_null() && s["why"] != "");
        b.mics_off = true;
        b.look();
        let s = b.call.status(b.now);
        assert!(s["wanted"] == ear && s["done"] == ear && s["why"] == "");
        b.log.borrow_mut().died = true;
        b.look();
        b.told(State::Idle);
        b.now += Duration::from_secs(3);
        let s = b.call.status(b.now);
        assert!(s["wanted"].is_null() && s["done"].is_null() && s["last_error"] == "died" && s["last_error_ago"] == 3.0);
        b.log.borrow_mut().died = false;
        b.told(State::Active);
        b.now += LOST;
        b.look();
        assert!(b.call.status(b.now)["last_error"].as_str().unwrap().contains("modem service"));
    }

    #[test]
    fn a_broken_path() {
        let mut b = Bench::new();
        // it doesn't start: tried again later, not for ever
        b.log.borrow_mut().fail = true;
        assert_eq!(b.told(State::Active), ["start earpiece 10 mute", "stop"]);
        assert!(b.look().is_empty());
        for _ in 1..TRIES {
            assert_eq!(b.after(AGAIN), ["start earpiece 10 mute", "stop"]);
        }
        assert!(b.after(AGAIN).is_empty() && b.call.why == "broken");
        b.log.borrow_mut().fail = false;
        assert!(b.after(AGAIN).is_empty());
        b.told(State::Idle);
        assert_eq!(b.told(State::Active), START); // the next call
        // a change it refuses ends it: a mute that fails must not leave the microphone open
        b.log.borrow_mut().fail = true;
        b.controls = Some(Controls { mic: false, voice: 60 });
        assert_eq!(b.look(), ["set earpiece 60 mute", "stop"]);
        b.log.borrow_mut().fail = false;
        assert!(b.after(AGAIN * 9).is_empty());
        // it ends by itself
        b.told(State::Idle);
        b.told(State::Active);
        b.log.borrow_mut().died = true;
        assert_eq!(b.look(), ["stop"]);
        assert!(b.after(AGAIN * 9).is_empty() && b.call.why == "died");
    }

    #[test]
    fn the_vms_own_sound() {
        let mut b = Bench::new();
        let cuts = |b: &Bench, o: &str| b.call.cuts("a", o, b.now);
        assert!(!cuts(&b, "earpiece") && b.call.due(b.now).is_none());
        b.told(State::Ringing);
        assert!(!cuts(&b, "speaker") && !cuts(&b, "headset") && cuts(&b, "earpiece")); // its ringtone
        for s in [State::Answering, State::Dialing, State::Alerting, State::Active, State::Held, State::Unknown] {
            b.told(s);
            for o in OUTPUTS {
                assert!(cuts(&b, o.name()) && b.call.cuts("b", o.name(), b.now), "{s:?}");
            }
        }
        b.told(State::Idle);
        assert!(cuts(&b, "speaker") && b.call.due(b.now).is_some());
        b.now += TAIL;
        assert!(b.call.restores(b.now) && !b.call.restores(b.now));
        // its stream on the earpiece may still be the call's
        b.call.plays_on(Some(&[Output::Earpiece, Output::Speaker]), b.now);
        assert!(!cuts(&b, "speaker") && cuts(&b, "earpiece") && b.call.cutting(b.now) == Some("a"));
        b.call.plays_on(None, b.now);
        assert!(cuts(&b, "earpiece"));
        b.call.plays_on(Some(&[Output::Speaker]), b.now);
        assert!(!b.call.closed(&[("earpiece", true)]));
        b.now += SILENT + RISE;
        b.call.turned(false, b.now);
        assert!(!cuts(&b, "earpiece") && b.call.due(b.now).is_none());
        // the end of a call of another VM doesn't end this one's
        b.told(State::Active);
        assert!(!b.call.told("b", State::Idle, b.now) && b.call.vm() == Some("a"));
        // the modem goes to another VM
        assert!(b.call.told("b", State::Active, b.now));
        assert_eq!(b.log.borrow().did, ["stop"]);
    }

    #[test]
    fn microphones() {
        let mut b = Bench::new();
        for (s, off) in [(State::Idle, false), (State::Ringing, false), (State::Answering, true), (State::Alerting, true), (State::Active, true), (State::Held, true),
                         (State::Unknown, true), (State::Dialing, true), (State::Ringing, false), (State::Active, true), (State::Idle, false)] {
            b.told(s);
            assert_eq!(b.call.mutes(), off, "{s:?}");
        }
        // the speech waits for them, and isn't stopped by them
        b.log.borrow_mut().did.clear();
        b.mics_off = false;
        assert!(b.told(State::Active).is_empty() && b.call.why.contains("microphones") && b.call.failed.0 == 0);
        b.mics_off = true;
        assert_eq!(b.look(), START);
        b.mics_off = false;
        assert!(b.look().is_empty());
        // nobody says how the call is: as long as the VM may be in it
        b.now += LOST;
        assert_eq!(b.look(), ["stop"]);
        for on in [Some(&[Output::Speaker][..]), None, Some(&[])] {
            b.now += STILL * 2;
            b.call.plays_on(on, b.now);
            assert!(b.call.mutes());
        }
        b.now += STILL;
        b.call.plays_on(Some(&[]), b.now);
        assert!(!b.call.mutes());
        // a VM that doesn't run speaks in no call, also in one the network still has; it comes back into it
        b.told(State::Active);
        b.call.vm_runs(false, b.now);
        assert!(!b.call.mutes() && b.call.up());
        b.call.vm_runs(true, b.now);
        assert!(b.call.mutes());
        b.told(State::Unknown);
        b.call.vm_runs(false, b.now);
        assert!(!b.call.mutes() && !b.call.up());
        b.told(State::Dialing);
        assert!(b.call.mutes());
    }

    #[test]
    fn a_phone_without_a_path() {
        let mut b = Bench::new();
        b.log.borrow_mut().none = true;
        assert!(b.told(State::Active).is_empty());
        assert!(b.call.why == "no path" && b.call.cuts("a", "earpiece", b.now));
    }

    #[test]
    fn controls() {
        assert_eq!(Controls::parse("mic=1 voice=57\n"), Some(Controls { mic: true, voice: 57 }));
        assert_eq!(Controls::parse("mic=0 voice=0"), Some(Controls { mic: false, voice: 0 }));
        for t in ["", "mic=1", "voice=5", "mic=2 voice=5", "mic=1 voice=101", "mic=1 voice=x"] {
            assert_eq!(Controls::parse(t), None, "{t}");
        }
    }
}
