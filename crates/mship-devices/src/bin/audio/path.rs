//! A speech path made of a sound card's PCM and controls, as audio.json's `voice` names them. The PCM carries no speech:
//! while both its directions run, the modem and the DSP exchange it.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use mship_core::protection::{self, Cards, Controls, Voice};

use crate::call::{Output, Settings, VoicePath};

/// What the path needs of ALSA.
pub trait Alsa {
    fn there(&self, pcm: &str) -> bool;
    /// Both directions, ready to start.
    fn open(&mut self, pcm: &str) -> Result<(), String>;
    fn start(&mut self) -> Result<(), String>;
    fn close(&mut self);
    fn set(&mut self, control: &str, value: i64) -> Result<(), String>;
    fn choose(&mut self, control: &str, item: &str) -> Result<(), String>;
    fn item(&self, control: &str) -> Result<String, String>;
}

pub struct CardPath<A> {
    /// Err: why this phone has none
    pub voice: Result<Voice, String>,
    pub alsa: A,
}

impl<A: Alsa> CardPath<A> {
    fn item(&self, o: Output) -> Option<&String> {
        let v = &self.voice.as_ref().ok()?.output;
        match o {
            Output::Earpiece => v.earpiece.as_ref(),
            Output::Speaker => v.speaker.as_ref(),
            Output::Headset => v.headset.as_ref(),
        }
    }

    fn apply(&mut self, s: Settings) -> Result<(), String> {
        let v = self.voice.clone()?;
        let item = self.item(s.output).cloned().ok_or_else(|| format!("no speech on the {}", s.output.name()))?;
        let steps = match s.output {
            Output::Earpiece => &v.volume.earpiece,
            Output::Speaker => &v.volume.speaker,
            Output::Headset => &v.volume.headset,
        };
        let volume = steps.as_ref().and_then(|t| protection::voice_step(t, s.volume)).ok_or_else(|| format!("no call volumes for the {}", s.output.name()))?;
        // off comes first, on last
        if s.mute {
            self.alsa.set(&v.mic, 0)?;
        }
        self.alsa.set(&v.volume.control, volume)?;
        self.alsa.choose(&v.output.control, &item)?;
        if s.mute { Ok(()) } else { self.alsa.set(&v.mic, 1) }
    }
}

impl<A: Alsa> VoicePath for CardPath<A> {
    fn missing(&self) -> Option<String> {
        match &self.voice {
            Err(e) => Some(e.clone()),
            Ok(v) => (!self.alsa.there(&v.pcm)).then(|| format!("no speech path in this kernel (no PCM {})", v.pcm)),
        }
    }

    fn reaches(&self, o: Output) -> bool {
        self.item(o).is_some()
    }

    fn start(&mut self, s: Settings) -> Result<(), String> {
        let v = self.voice.clone()?;
        // the controls go back to their defaults when a session ends: what counts is set between opening and starting
        let r = self.alsa.open(&v.pcm).and_then(|()| self.apply(s)).and_then(|()| self.alsa.start()).and_then(|()| self.runs());
        if r.is_err() {
            self.stop();
        }
        r
    }

    fn set(&mut self, s: Settings) -> Result<(), String> {
        self.apply(s)
    }

    fn runs(&self) -> Result<(), String> {
        let v = self.voice.as_ref().map_err(Clone::clone)?;
        match self.alsa.item(&v.state)?.as_str() {
            "Active" => Ok(()),
            other => Err(format!("\"{}\" says {other:?}", v.state)),
        }
    }

    fn says(&self) -> Option<String> {
        self.alsa.item(&self.voice.as_ref().ok()?.state).ok()
    }

    fn stop(&mut self) {
        self.alsa.close();
    }
}

// ---------------------------------------------------------------- the kernel's

/// The sound card's; the PCM is open while it holds its files (playback, capture).
#[derive(Default)]
pub struct Card(Vec<File>);

const HW_PARAMS: usize = 608;
const SW_PARAMS: usize = 136;
const fn ioc(dir: libc::c_ulong, nr: u8, size: usize) -> libc::c_ulong {
    (dir << 30) | ((size as libc::c_ulong) << 16) | ((b'A' as libc::c_ulong) << 8) | nr as libc::c_ulong
}
const PREPARE: libc::c_ulong = ioc(0, 0x40, 0);
const START: libc::c_ulong = ioc(0, 0x42, 0);
const DROP: libc::c_ulong = ioc(0, 0x43, 0);

fn ask(f: &File, req: libc::c_ulong, arg: Option<&mut [u64]>, what: &str) -> Result<(), String> {
    let p = arg.map_or(std::ptr::null_mut(), |a| a.as_mut_ptr());
    // SAFETY: a buffer has the size its request number names
    if unsafe { libc::ioctl(f.as_raw_fd(), req as _, p) } < 0 {
        return Err(format!("{what}: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

fn put(b: &mut [u64], at: usize, v: u32) {
    let shift = at % 8 * 8;
    b[at / 8] = b[at / 8] & !(0xffff_ffff << shift) | (v as u64) << shift;
}

/// struct snd_pcm_hw_params: interleaved S16_LE, 48 kHz, two channels; everything else as the driver likes.
fn hw_params() -> [u64; HW_PARAMS / 8] {
    let mut b = [0u64; HW_PARAMS / 8];
    // masks of 32 bytes from 4: access (3: interleaved read/write), format (2: S16_LE), subformat (0)
    for (n, bit) in [3u32, 2, 0].into_iter().enumerate() {
        put(&mut b, 4 + 32 * n, 1 << bit);
    }
    // intervals of 12 bytes (min, max, flags) from 260, the first is sample bits (8), channels 10, rate 11
    for n in 8..=19 {
        let (min, max, flags) = match n {
            10 => (2, 2, 4),
            11 => (48000, 48000, 4),
            _ => (0, u32::MAX, 0),
        };
        for (i, v) in [min, max, flags].into_iter().enumerate() {
            put(&mut b, 260 + 12 * (n - 8) + 4 * i, v);
        }
    }
    put(&mut b, 512, u32::MAX); // rmask: look at all of them
    b
}

/// struct snd_pcm_sw_params: starts only when told, and never stops for want of samples (nobody reads or writes any).
fn sw_params() -> [u64; SW_PARAMS / 8] {
    let mut b = [0u64; SW_PARAMS / 8];
    put(&mut b, 4, 1); // period_step
    b[16 / 8] = 1; // avail_min
    b[32 / 8] = i64::MAX as u64; // start_threshold
    b[40 / 8] = i64::MAX as u64; // stop_threshold
    b
}

/// (card, device) of the PCM with this name and both directions, in /proc/asound/pcm.
fn find(list: &str, name: &str) -> Option<(u32, u32)> {
    list.lines().find_map(|l| {
        let mut f = l.split(':').map(str::trim);
        let (card, device) = f.next()?.split_once('-')?;
        let id = f.next()?;
        let rest: Vec<&str> = f.collect();
        let is = |s: &str| s.trim_end_matches("(*)").trim_end() == name;
        let both = ["playback", "capture"].iter().all(|d| rest.iter().any(|r| r.starts_with(d)));
        ((is(id) || rest.first().is_some_and(|n| is(n))) && both).then_some((card.parse().ok()?, device.parse().ok()?))
    })
}

fn list() -> String {
    std::fs::read_to_string("/proc/asound/pcm").unwrap_or_default()
}

impl Alsa for Card {
    fn there(&self, pcm: &str) -> bool {
        find(&list(), pcm).is_some()
    }

    fn open(&mut self, pcm: &str) -> Result<(), String> {
        self.close();
        let (card, device) = find(&list(), pcm).ok_or_else(|| format!("no PCM {pcm}"))?;
        for (dir, what) in [('p', "playback"), ('c', "capture")] {
            let path = format!("/dev/snd/pcmC{card}D{device}{dir}");
            // O_NONBLOCK: one that is in use says so
            let f = File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(&path).map_err(|e| format!("{path}: {e}"))?;
            ask(&f, ioc(3, 0x11, HW_PARAMS), Some(&mut hw_params()), &format!("{pcm} {what}: hw_params"))?;
            ask(&f, ioc(3, 0x13, SW_PARAMS), Some(&mut sw_params()), &format!("{pcm} {what}: sw_params"))?;
            self.0.push(f);
        }
        self.0.iter().try_for_each(|f| ask(f, PREPARE, None, &format!("{pcm}: prepare")))
    }

    fn start(&mut self) -> Result<(), String> {
        self.0.iter().try_for_each(|f| ask(f, START, None, "start"))
    }

    fn close(&mut self) {
        for f in self.0.drain(..) {
            let _ = ask(&f, DROP, None, "drop");
        }
    }

    fn set(&mut self, control: &str, value: i64) -> Result<(), String> {
        protection::set(control, value)
    }

    fn choose(&mut self, control: &str, item: &str) -> Result<(), String> {
        protection::choose(control, item)
    }

    fn item(&self, control: &str) -> Result<String, String> {
        Cards.item(control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        did: Vec<String>,
        /// the step that fails
        fail: &'static str,
        state: &'static str,
    }
    impl Fake {
        fn did(&mut self, s: String) -> Result<(), String> {
            let r = if !self.fail.is_empty() && s.starts_with(self.fail) { Err("no".into()) } else { Ok(()) };
            self.did.push(s);
            r
        }
    }
    impl Alsa for Fake {
        fn there(&self, pcm: &str) -> bool {
            pcm == "P"
        }
        fn open(&mut self, pcm: &str) -> Result<(), String> {
            self.did(format!("open {pcm}"))
        }
        fn start(&mut self) -> Result<(), String> {
            self.did("start".into())
        }
        fn close(&mut self) {
            let _ = self.did("close".into());
        }
        fn set(&mut self, c: &str, v: i64) -> Result<(), String> {
            self.did(format!("{c}={v}"))
        }
        fn choose(&mut self, c: &str, i: &str) -> Result<(), String> {
            self.did(format!("{c}={i}"))
        }
        fn item(&self, _: &str) -> Result<String, String> {
            Ok(self.state.into())
        }
    }

    fn path() -> CardPath<Fake> {
        let v = serde_json::json!({"voice": {"pcm": "P", "output": {"control": "O", "earpiece": "L", "speaker": "R"},
                                             "volume": {"control": "V", "earpiece": [37, 38, 40, 42, 45, 47, 50, 52, 55, 57, 60], "speaker": [30, 33, 36, 39, 42, 45, 48, 51, 54, 57, 60]}, "mic": "M", "state": "S"}});
        CardPath { voice: protection::Audio::parse(&v.to_string()).voice().cloned(), alsa: Fake { state: "Active", ..Fake::default() } }
    }

    const QUIET: Settings = Settings { output: Output::Earpiece, volume: 10, mute: true };

    #[test]
    fn settings_come_between_opening_and_starting() {
        let mut p = path();
        assert!(p.missing().is_none() && p.reaches(Output::Speaker) && !p.reaches(Output::Headset));
        p.start(QUIET).unwrap();
        assert_eq!(p.alsa.did, ["open P", "M=0", "V=38", "O=L", "start"]);
        p.alsa.did.clear();
        p.set(Settings { output: Output::Speaker, volume: 100, mute: false }).unwrap();
        assert_eq!(p.alsa.did, ["V=60", "O=R", "M=1"]);
        p.alsa.did.clear();
        // 0 is the lowest step; the same volume is another value on the other side
        p.set(Settings { volume: 0, ..QUIET }).unwrap();
        p.set(Settings { volume: 0, output: Output::Speaker, mute: true }).unwrap();
        assert_eq!(p.alsa.did, ["M=0", "V=37", "O=L", "M=0", "V=30", "O=R"]);
        assert_eq!(p.says().as_deref(), Some("Active"));
    }

    #[test]
    fn a_start_that_fails_leaves_nothing_open() {
        for fail in ["open", "M=", "V=", "O=", "start"] {
            let mut p = path();
            p.alsa.fail = fail;
            assert!(p.start(QUIET).is_err());
            assert_eq!(p.alsa.did.last().unwrap(), "close");
            assert_eq!(p.alsa.did.contains(&"start".to_string()), fail == "start");
        }
        let mut p = path();
        p.alsa.state = "Failed";
        assert!(p.start(QUIET).unwrap_err().contains("Failed") && p.alsa.did.last().unwrap() == "close");
        assert!(p.set(Settings { output: Output::Headset, ..QUIET }).is_err());
        p.voice.as_mut().unwrap().pcm = "Q".into();
        assert!(p.missing().unwrap().contains("Q"));
    }

    #[test]
    fn finds_the_pcm() {
        let l = "00-00: MultiMedia1 (*) :  : playback 1 : capture 1\n00-05: VoiceMMode1 (*) :  : playback 1 : capture 1\n00-06: Half (*) :  : playback 1\n01-02: x : Named : playback 1 : capture 1\n";
        assert_eq!(find(l, "VoiceMMode1"), Some((0, 5)));
        assert_eq!(find(l, "Named"), Some((1, 2)));
        assert_eq!((find(l, "Half"), find(l, "Voice"), find("", "x")), (None, None, None));
    }

    #[test]
    fn the_kernels_structs() {
        // as <sound/asound.h> has them on 64 bits
        assert_eq!((ioc(3, 0x11, HW_PARAMS), ioc(3, 0x13, SW_PARAMS), PREPARE, START, DROP), (0xc260_4111, 0xc088_4113, 0x4140, 0x4142, 0x4143));
        let h = hw_params();
        let at = |o: usize| (h[o / 8] >> (o % 8 * 8)) as u32;
        assert_eq!((at(4), at(36), at(68), at(284), at(288), at(296), at(300), at(512)), (8, 4, 1, 2, 2, 48000, 48000, u32::MAX));
    }
}
