//! What there is to read on one phone: its `audio-scope.json` (README.md explains the keys). Loaded along with the program; the PC
//! can't change it.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub name: String,
    /// the name of the system the reference marks are from, e.g. the stock system's
    #[serde(default)]
    pub reference: Option<String>,
    /// how a program gets to PipeWire, e.g. as another user
    #[serde(default)]
    pub run_as: Vec<String>,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub controls: Vec<Control>,
    #[serde(default)]
    pub card: u32,
    #[serde(default)]
    pub pcms: Vec<Pcm>,
    #[serde(default)]
    pub amplifiers: Option<Amplifiers>,
    /// kernel messages with one of these in them, small letters
    #[serde(default)]
    pub kernel: Vec<String>,
    /// a WAV file for the test sound "clip"; without it `clip.wav` beside this file
    #[serde(default)]
    pub clip: Option<String>,
    /// everything made up, for trying the page
    #[serde(default)]
    pub simulated: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// PipeWire's node.name; none: a group for volumes only
    #[serde(default)]
    pub node: String,
    pub channels: Vec<String>,
    #[serde(default = "rate")]
    pub rate: u32,
    /// frames per block
    #[serde(default = "block")]
    pub block: u32,
    /// marks for the volume of the node itself, see [`Control::marks`]
    #[serde(default)]
    pub marks: Vec<Value>,
}

fn rate() -> u32 {
    48_000
}

fn block() -> u32 {
    480
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Output,
    Mic,
}

/// A number of the sound card, reported when it changes. Only ones whose reading costs nothing.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub name: String,
    pub label: String,
    /// the source it belongs to, if it is known
    #[serde(default)]
    pub of: String,
    /// another sound card than the file's
    #[serde(default)]
    pub card: Option<u32>,
    #[serde(default)]
    pub unit: String,
    /// shown is the card's number times `step` plus `add`
    #[serde(default = "one")]
    pub step: f64,
    #[serde(default)]
    pub add: f64,
    /// lowest and highest value drawn
    pub range: [f64; 2],
    /// names of the values 0, 1, ...: then the page has a button for each, and may set it
    #[serde(default)]
    pub choices: Vec<String>,
    /// `{"name": "...", "use": "music", "value": 15, "source": "..."}`, passed on to the page; no value: unknown. A mark with the
    /// name in `reference` (or `"reference": true`) is the reference, any other a limit
    #[serde(default)]
    pub marks: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pcm {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub of: String,
}

impl Pcm {
    /// Its state's key.
    pub fn key(&self) -> String {
        format!("pcm:{}", if self.of.is_empty() { &self.name } else { &self.of })
    }
}

/// The snapshots of the amplifiers' driver: text, `name: values`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Amplifiers {
    pub path: String,
    /// snapshots a second, at most
    pub hz: f64,
    pub hz_max: f64,
    #[serde(default)]
    pub samples: Samples,
    #[serde(default)]
    pub speakers: Vec<Speaker>,
    /// numbers of the snapshot that are shown as they are
    #[serde(default)]
    pub values: Vec<Plain>,
}

/// How the snapshot writes samples.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Samples {
    /// 32 bit with a sign, hexadecimal, 80000000 is -1
    #[default]
    Hex32,
    /// decimal, 1 is full scale
    Number,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plain {
    pub name: String,
    /// its name in the snapshot
    pub key: String,
    #[serde(default)]
    pub of: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default = "one")]
    pub step: f64,
    #[serde(default)]
    pub add: f64,
    #[serde(default)]
    pub limits: Vec<Value>,
}

fn one() -> f64 {
    1.0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Speaker {
    pub name: String,
    pub of: String,
    /// place in the snapshot's `gain_db`; none: the voltage's scale doesn't follow the gain
    #[serde(default)]
    pub gain: Option<usize>,
    /// where the protection acts, for the page, by the end of the signal's name: `{"value": 75, "name": "limit", "source": "..."}`;
    /// "warm" instead of "value" on a resistance: the coil warmer by so many degrees
    #[serde(default)]
    pub limits: std::collections::BTreeMap<String, Vec<Value>>,
    /// signal in, and what the DSP sends out; `sent_factor` to full scale
    #[serde(default)]
    pub sent: Option<String>,
    #[serde(default = "one")]
    pub sent_factor: f64,
    #[serde(default)]
    pub out: Option<String>,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub voltage: Option<String>,
    /// full scale to ampere and volt, the voltage at `volt_gain_db`
    #[serde(default)]
    pub ampere: f64,
    #[serde(default)]
    pub volt: f64,
    #[serde(default)]
    pub volt_gain_db: f64,
    /// below this current (A, rms) resistance is noise
    #[serde(default)]
    pub least_ampere: f64,
}

impl Config {
    pub fn read(text: &str) -> Result<Config> {
        let c: Config = serde_json::from_str(text)?;
        c.check()?;
        Ok(c)
    }

    /// What the types don't say.
    fn check(&self) -> Result<()> {
        for (i, s) in self.sources.iter().enumerate() {
            ensure!(!s.id.is_empty() && self.sources[..i].iter().all(|o| o.id != s.id), "source {:?}: its id must be its own", s.id);
            ensure!((1..=8).contains(&s.channels.len()), "source {:?}: 1 to 8 channels", s.id);
            ensure!((8_000..=192_000).contains(&s.rate) && s.rate.is_multiple_of(1000) && (16..=8192).contains(&s.block), "source {:?}: rate 8000 to 192000 in whole thousands, block 16 to 8192", s.id);
        }
        let known = |what: &str, of: &str| {
            ensure!(of.is_empty() || self.sources.iter().any(|s| s.id == of), "{what}: there is no source {of:?}");
            Ok(())
        };
        for (i, k) in self.controls.iter().enumerate() {
            known(&k.name, &k.of)?;
            ensure!(k.range[0] < k.range[1] && k.step != 0.0, "{}: range from low to high, step not 0", k.name);
            ensure!(self.controls[..i].iter().all(|o| (&o.of, &o.label) != (&k.of, &k.label)), "{}: another control of {:?} has the label {:?}", k.name, k.of, k.label);
        }
        self.pcms.iter().try_for_each(|p| known(&p.name, &p.of))?;
        let Some(a) = &self.amplifiers else { return Ok(()) };
        ensure!(a.hz >= 0.2 && a.hz <= a.hz_max && a.hz_max <= 100.0, "amplifiers: 0.2 <= hz <= hz_max <= 100");
        a.values.iter().try_for_each(|v| known(&v.name, &v.of))?;
        for s in &a.speakers {
            known(&s.name, &s.of)?;
            ensure!(s.current.is_none() || s.ampere > 0.0, "{}: ampere, the current at full scale, is missing", s.name);
            ensure!(s.voltage.is_none() || s.volt > 0.0, "{}: volt, the voltage at full scale, is missing", s.name);
            let is: Vec<&str> = crate::amplifiers::shown(s).iter().map(|x| x.0).collect();
            for k in s.limits.keys() {
                Some(()).filter(|()| is.contains(&k.as_str())).with_context(|| format!("{}: limits for {k:?}, which isn't shown; there are: {}", s.name, is.join("; ")))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SIMULATED: &str = include_str!("../../../phones/simulated.json");

    #[test]
    fn a_file_is_checked() {
        assert!(Config::read(SIMULATED).unwrap().simulated);
        assert!(Config::read(r#"{"name": "new"}"#).is_ok(), "nothing is needed but the name");
        for (from, to) in [("\"id\": \"mic\"", "\"id\": \"speaker\""), ("\"of\": \"earpiece\"", "\"of\": \"ear\""), ("\"range\": [0, 15]", "\"range\": [15, 0]"), ("\"ampere\": 1.5,", ""), ("\"resistance\"", "\"resistence\""), ("\"hz\"", "\"herz\"")] {
            assert!(SIMULATED.contains(from), "{from}");
            assert!(Config::read(&SIMULATED.replace(from, to)).is_err(), "{from}");
        }
    }
}
