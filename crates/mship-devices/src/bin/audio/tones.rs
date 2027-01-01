//! The host's own tones in a call. The VMs' sound is off the ear then, so the host says what the user must know: another
//! call waits, an alarm rings in some VM, the call's VM has a notification. The tones are made here; no sound of a VM is in
//! them, and a VM decides only that there is one, and not how often.
//!
//! Each is as loud as Android makes the same sound in a call ([`peak`]), and the call's volume, which the phone applies to all that
//! plays beside the speech, comes on top. Nothing else that they are played through may make them louder. A tone counts only when it was seen to play. An alarm without one is made known after the call ([`Kind::Missed`]);
//! the record of it outlives a restart of this service ([`Tones::record`]).

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

pub const NODE: &str = "mship-tone";
const RATE: f64 = 48_000.0;
/// silence before a tone (the stream starts, an amplifier opens, its volume is checked: [`crate::Service::follows`]) and after
/// it
const LEAD: f64 = 0.4;
const TAIL: f64 = 0.1;
/// a tone starts and ends this softly
const RAMP: f64 = 0.03;
/// between any two tones, and between two of one kind
const GAP: Duration = Duration::from_secs(2);
const WAITING_GAP: Duration = Duration::from_secs(10);
const ALARM_GAP: Duration = Duration::from_secs(4);
const NOTE_GAP: Duration = Duration::from_secs(10);
/// a VM that had MANY tones within WINDOW gets one every SELDOM
const MANY: usize = 10;
const WINDOW: Duration = Duration::from_secs(300);
const SELDOM: Duration = Duration::from_secs(30);
/// a waiting call is told this often
const WAITING: u32 = 6;
/// a notification that couldn't be told for this long is old
const STALE: Duration = Duration::from_secs(20);
/// after the call: how often an alarm is tried to be made known, and how long between
const TRIES: u32 = 30;
const RETRY: Duration = Duration::from_secs(10);
/// and how long after the call's end at the earliest: the user has just put the phone down. Also not before the VMs' sound is
/// back
const AFTER: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Waiting,
    Alarm,
    Notification,
    /// after the call: an alarm rang, and nobody could be told
    Missed,
}

/// The highest sample, before the call's volume: Android's own level for the same sound in a call, on every output.
pub fn peak(kind: Kind) -> f64 {
    match kind {
        // -10.9 dBFS: ToneGenerator's sine (0.9) at Telecom's relative volume of 80 (-10 dB)
        Kind::Waiting => 0.285,
        // -18 dBFS: DeskClock's IN_CALL_VOLUME
        Kind::Alarm => 0.125,
        // -20 dBFS: config_inCallNotificationVolume
        Kind::Notification => 0.1,
        // -15 dBFS, without a call's volume: about a notification's at its default volume
        Kind::Missed => 0.178,
    }
}

/// One channel.
pub fn samples(kind: Kind) -> Vec<f32> {
    // (frequency, seconds of tone and pause in turn)
    let (hz, times): (f64, &[f64]) = match kind {
        Kind::Waiting => (425.0, &[0.15, 0.15, 0.15]),
        Kind::Alarm => (880.0, &[0.12, 0.08, 0.12]),
        Kind::Notification => (660.0, &[0.12]),
        Kind::Missed => (660.0, &[0.2, 0.15, 0.2, 0.15, 0.2]),
    };
    let peak = peak(kind);
    let silence = |s: f64| std::iter::repeat_n(0.0, (s * RATE) as usize);
    let mut all: Vec<f64> = silence(LEAD).collect();
    for (n, s) in times.iter().enumerate() {
        if n % 2 == 1 {
            all.extend(silence(*s));
            continue;
        }
        let len = (s * RATE) as usize;
        let soft = |i: usize| 0.5 - 0.5 * (PI * (i as f64 / (RAMP * RATE)).min(1.0)).cos();
        all.extend((0..len).map(|i| peak * soft(i).min(soft(len - 1 - i)) * (2.0 * PI * hz * i as f64 / RATE).sin()));
    }
    all.extend(silence(TAIL));
    all.into_iter().map(|x| x as f32).collect()
}

/// What a VM says it plays (`<vm>/audio/sounds`, from the sound backend).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sounds {
    pub alarm: bool,
    /// how often one has started
    pub alarms: u64,
    pub notifications: u64,
}

impl Sounds {
    /// None: it doesn't say, or not clearly: then all it plays counts as media.
    pub fn parse(text: &str) -> Option<Self> {
        let of = |k: &str| text.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('='));
        let now = of("now")?;
        Some(Self { alarm: now.split(',').any(|k| k == "alarm"), alarms: of("alarm")?.parse().ok()?, notifications: of("notification")?.parse().ok()? })
    }
}

/// An alarm that rings, or rang, in one VM.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Alarm {
    /// the user heard of it
    told: bool,
    /// it has ended
    over: bool,
}

#[derive(Debug, Default)]
struct Vm {
    seen: Option<Sounds>,
    alarm: Option<Alarm>,
    /// its next alarm tone, not before this: also for an alarm that is a new one
    next: Option<Instant>,
    /// a notification since then, not told yet
    note: Option<Instant>,
    /// its latest tones
    had: Vec<Instant>,
}

impl Vm {
    fn gap(&self, usual: Duration, now: Instant) -> Duration {
        let had = self.had.iter().filter(|t| now.saturating_duration_since(**t) < WINDOW).count();
        if had < MANY { usual } else { SELDOM }
    }
}

/// What the user couldn't be told of in a call.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Missed {
    alarms: u64,
    /// the user was told after the call
    told: bool,
    /// it played something and doesn't say what
    unknown: bool,
}

#[derive(Default)]
pub struct Tones {
    /// a call, or its end: the VMs are looked at
    pub on: bool,
    vms: BTreeMap<String, Vm>,
    /// another call waits: told how often, and when again
    waiting: Option<(u32, Instant)>,
    last: Option<Instant>,
    last_alarm: Option<Instant>,
    last_note: Option<Instant>,
    playing: Option<(Kind, String)>,
    missed: BTreeMap<String, Missed>,
    tries: u32,
    retry: Option<Instant>,
    /// when a call was last there
    call: Option<Instant>,
}

impl Tones {
    /// A call begins: what the VMs play from now on. What is still to be told stays.
    pub fn begin(&mut self) {
        let missed = std::mem::take(&mut self.missed).into_iter().filter(|(_, m)| !m.told && m.alarms > 0).collect();
        *self = Self { on: true, missed, ..Self::default() };
    }

    /// A call is there.
    pub fn talks(&mut self, now: Instant) {
        self.call = Some(now);
    }

    pub fn waits(&mut self, yes: bool, now: Instant) {
        match (yes, &self.waiting) {
            (true, None) => self.waiting = Some((0, now)),
            (false, _) => self.waiting = None,
            _ => {}
        }
    }

    /// What `vm` plays. `call`: the call is its. `heard`: its own sound reaches the user.
    pub fn look(&mut self, vm: &str, sounds: Option<Sounds>, call: bool, heard: bool, now: Instant) {
        let v = self.vms.entry(vm.into()).or_default();
        // it says nothing (any more): what it had is over
        let s = sounds.unwrap_or(Sounds { alarm: false, ..v.seen.unwrap_or_default() });
        // a count that got smaller: the VM was started again
        let before = v.seen.filter(|b| b.alarms <= s.alarms && b.notifications <= s.notifications).unwrap_or(Sounds { alarm: false, ..s });
        if sounds.is_some() {
            v.seen = sounds;
        }
        if s.notifications > before.notifications && call && !heard {
            v.note.get_or_insert(now);
        }
        // one that came and went since the last look counts too
        if (s.alarm || s.alarms > before.alarms) && v.alarm.is_none() {
            v.alarm = Some(Alarm { told: false, over: false });
            v.next.get_or_insert(now);
        }
        if let Some(a) = &mut v.alarm {
            a.over = !s.alarm;
            a.told |= heard && s.alarm;
        }
        self.settle(vm);
    }

    /// An alarm that is over: was the user told? Not while its tone plays.
    fn settle(&mut self, vm: &str) {
        if matches!(&self.playing, Some((Kind::Alarm, v)) if v == vm) {
            return;
        }
        let Some(v) = self.vms.get_mut(vm) else { return };
        if let Some(a) = v.alarm.take_if(|a| a.over)
            && !a.told
        {
            let m = self.missed.entry(vm.into()).or_default();
            (m.alarms, m.told) = (m.alarms + 1, false);
            (self.tries, self.retry) = (0, None);
        }
    }

    /// The VM has ended.
    pub fn gone(&mut self, vm: &str) {
        if let Some(v) = self.vms.get_mut(vm) {
            v.note = None;
            v.alarm.iter_mut().for_each(|a| a.over = true);
        }
        self.settle(vm);
        if self.vms.get(vm).is_some_and(|v| v.alarm.is_none()) {
            self.vms.remove(vm);
        }
    }

    /// It plays something and doesn't say what.
    pub fn unknown(&mut self, vm: &str) {
        self.missed.entry(vm.into()).or_default().unknown = true;
    }

    pub fn vms(&self) -> Vec<String> {
        self.vms.keys().cloned().collect()
    }

    /// The call and its end are over. `silent`: these VMs have no output: an alarm that still rings there isn't heard.
    pub fn end(&mut self, silent: &[String]) {
        for (vm, v) in &mut self.vms {
            if let Some(a) = &mut v.alarm {
                a.told |= !silent.contains(vm);
                a.over = true;
            }
        }
        self.vms().iter().for_each(|vm| self.settle(vm));
        (self.on, self.waiting) = (false, None);
        self.vms.clear();
    }

    /// The tone that is due. `speech`: a call is heard; `free`: there is none, and the VMs' sound is as always.
    pub fn next(&self, speech: bool, free: bool, now: Instant) -> Option<(Kind, String)> {
        let since = |t: Option<Instant>, d: Duration| t.is_none_or(|t| now.saturating_duration_since(t) >= d);
        if self.playing.is_some() || !since(self.last, GAP) {
            return None;
        }
        if free {
            let due = since(self.call, AFTER) && self.tries < TRIES && self.retry.is_none_or(|t| t <= now);
            return self.missed.iter().find(|(_, m)| m.alarms > 0 && !m.told).filter(|_| due).map(|(vm, _)| (Kind::Missed, vm.clone()));
        }
        if !speech {
            return None;
        }
        if self.waiting.is_some_and(|(told, next)| told < WAITING && next <= now) {
            return Some((Kind::Waiting, String::new()));
        }
        let alarm = self.vms.iter().filter_map(|(vm, v)| v.alarm.and(v.next).filter(|t| *t <= now).map(|t| (t, vm))).min();
        if let Some((_, vm)) = alarm.filter(|_| since(self.last_alarm, ALARM_GAP)) {
            return Some((Kind::Alarm, vm.clone()));
        }
        let note = |v: &Vm| v.note.is_some_and(|t| now.saturating_duration_since(t) < STALE) && since(self.last_note, v.gap(NOTE_GAP, now));
        self.vms.iter().find(|(_, v)| note(v)).map(|(vm, _)| (Kind::Notification, vm.clone()))
    }

    /// It counts from here on, whatever becomes of it: a tone that fails isn't tried more often than one that plays.
    pub fn begins(&mut self, kind: Kind, vm: &str, now: Instant) {
        self.playing = Some((kind, vm.into()));
        if let Some(v) = self.vms.get_mut(vm) {
            v.had.retain(|t| now.saturating_duration_since(*t) < WINDOW);
            v.had.push(now);
            let gap = v.gap(ALARM_GAP, now);
            match kind {
                Kind::Alarm => v.next = Some(now + gap),
                _ => v.note = None,
            }
        }
        match kind {
            Kind::Waiting => self.waiting.iter_mut().for_each(|w| *w = (w.0 + 1, now + WAITING_GAP)),
            Kind::Alarm => self.last_alarm = Some(now),
            Kind::Notification => self.last_note = Some(now),
            Kind::Missed => (self.tries, self.retry) = (self.tries + 1, Some(now + RETRY)),
        }
    }

    /// `heard`: it was seen to play to its end.
    pub fn ended(&mut self, heard: bool, now: Instant) {
        let Some((kind, vm)) = self.playing.take() else { return };
        self.last = Some(now);
        match kind {
            Kind::Alarm => {
                if let Some(a) = self.vms.get_mut(&vm).and_then(|v| v.alarm.as_mut()) {
                    a.told |= heard;
                }
                self.settle(&vm);
            }
            Kind::Missed if heard => self.missed.values_mut().for_each(|m| m.told = true),
            _ => {}
        }
    }

    pub fn playing(&self) -> Option<Kind> {
        self.playing.as_ref().map(|p| p.0)
    }

    /// When to look again. None: nothing is to be told.
    pub fn due(&self, now: Instant) -> Option<Duration> {
        if self.playing.is_some() {
            return Some(Duration::from_millis(100));
        }
        let half = Duration::from_millis(500);
        let waits = self.missed.values().any(|m| m.alarms > 0 && !m.told) && self.tries < TRIES;
        if self.on { Some(half) } else { waits.then(|| self.retry.map_or(half, |t| t.saturating_duration_since(now).max(half))) }
    }

    fn missed(&self) -> Value {
        self.missed.iter().map(|(vm, m)| (vm.clone(), json!({"alarms": m.alarms, "told": m.told, "unknown": m.unknown}))).collect::<Map<_, _>>().into()
    }

    /// What must outlive this service: the alarms nobody was told of, and in a call what each VM has said so far: an alarm
    /// that comes and goes while the service is away shows in the counts. None: nothing. `missed` is also for the phone's
    /// interface.
    pub fn record(&self) -> Option<Value> {
        let vms: Map<String, Value> = self.vms.iter().filter_map(|(vm, v)| {
            let s = v.seen?;
            Some((vm.clone(), json!({"alarms": s.alarms, "notifications": s.notifications, "told": v.alarm.map(|a| a.told)})))
        }).collect();
        (self.on || !self.missed.is_empty()).then(|| json!({"on": self.on, "missed": self.missed(), "vms": vms}))
    }

    /// An earlier service's record.
    pub fn recall(&mut self, r: &Value, now: Instant) {
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        self.on = r["on"] == true;
        self.call = self.on.then_some(now); // perhaps it has just ended
        for (vm, m) in r["missed"].as_object().into_iter().flatten() {
            self.missed.insert(vm.clone(), Missed { alarms: n(&m["alarms"]), told: m["told"] == true, unknown: m["unknown"] == true });
        }
        for (vm, v) in r["vms"].as_object().into_iter().flatten() {
            let told = v["told"].as_bool();
            let seen = Sounds { alarm: told.is_some(), alarms: n(&v["alarms"]), notifications: n(&v["notifications"]) };
            self.vms.insert(vm.clone(), Vm { seen: Some(seen), alarm: told.map(|told| Alarm { told, over: false }), next: Some(now), ..Vm::default() });
        }
    }

    pub fn status(&self) -> Value {
        let rings: Vec<&String> = self.vms.iter().filter(|(_, v)| v.alarm.is_some()).map(|(vm, _)| vm).collect();
        let kind = self.playing().map(|k| format!("{k:?}").to_lowercase());
        json!({"playing": kind, "alarms_ring_in": rings, "call_waiting": self.waiting.is_some(), "missed": self.missed()})
    }
}

/// Plays samples into a PipeWire node named [`NODE`] that nobody has linked yet.
pub trait Player {
    fn start(&mut self, samples: &[f32]) -> Result<(), String>;
    /// None: it plays. Did all of it go out?
    fn ended(&mut self) -> Option<bool>;
    fn stop(&mut self);
}

/// pw-cat, with the samples in memory only. It ends with this process.
#[derive(Default)]
pub struct Cat(Option<Child>);

const PROPS: &str = "{ node.name=mship-tone node.autoconnect=false node.dont-reconnect=true state.restore-props=false state.restore-target=false }";

/// Both channels the same, as raw bytes in a file without a name.
fn memory(samples: &[f32]) -> std::io::Result<std::fs::File> {
    use std::io::{Seek, Write};
    use std::os::fd::FromRawFd;
    // SAFETY: a new descriptor, or -1
    let fd = unsafe { libc::memfd_create(c"tone".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(&samples.iter().flat_map(|x| [*x, *x]).flat_map(f32::to_le_bytes).collect::<Vec<u8>>())?;
    f.rewind()?;
    Ok(f)
}

impl Player for Cat {
    fn start(&mut self, samples: &[f32]) -> Result<(), String> {
        self.stop();
        let data = memory(samples).map_err(|e| e.to_string())?;
        let mut c = crate::in_session(Command::new("pw-cat"));
        c.args(["-p", "--raw", "--target", "0", "--rate", "48000", "--channels", "2", "--format", "f32", "--volume", "1.0", "-P", PROPS, "-"]).stdin(data).stdout(Stdio::null());
        // SAFETY: only a system call
        unsafe {
            use std::os::unix::process::CommandExt;
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        self.0 = Some(c.spawn().map_err(|e| format!("pw-cat: {e}"))?);
        Ok(())
    }

    fn ended(&mut self) -> Option<bool> {
        let r = match self.0.as_mut()?.try_wait() {
            Ok(None) => return None,
            Ok(Some(s)) => s.success(),
            Err(_) => false,
        };
        self.0 = None;
        Some(r)
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Cat {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [Kind; 4] = [Kind::Waiting, Kind::Alarm, Kind::Notification, Kind::Missed];

    #[test]
    fn as_loud_as_androids_and_soft_at_its_ends() {
        for (kind, db) in KINDS.into_iter().zip([-10.9, -18.1, -20.0, -15.0]) {
            let s = samples(kind);
            let top = s.iter().fold(0.0f32, |a, b| a.max(b.abs())) as f64;
            assert!((20.0 * top.log10() - db).abs() < 0.1, "{kind:?} {top}");
            // silent before and after, soft in between: no step a sine of this height wouldn't make itself
            let (lead, tail) = ((LEAD * RATE) as usize, (TAIL * RATE) as usize);
            assert!(s[..lead].iter().chain(&s[s.len() - tail..]).all(|x| *x == 0.0));
            assert!(s.windows(2).all(|w| ((w[1] - w[0]).abs() as f64) < top * 2.0 * PI * 900.0 / RATE));
            assert!(s[lead..lead + 240].iter().all(|x| (x.abs() as f64) < top * 0.08));
            assert!(s.len() < (1.5 * RATE) as usize);
        }
    }

    #[test]
    fn a_tone_is_only_in_memory() {
        use std::io::Read;
        let mut b = vec![];
        memory(&[0.5, -0.25]).unwrap().read_to_end(&mut b).unwrap();
        assert_eq!(b, [0.5f32, 0.5, -0.25, -0.25].iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>());
    }
}
