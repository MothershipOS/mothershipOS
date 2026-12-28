//! What the network classes (net-shared, wifi, bt) share on the host side.

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Outcome;

/// A step's failure is the case's outcome.
pub type Step<T> = Result<T, Outcome>;

pub fn fail(what: impl Into<String>, look_at: impl Into<String>) -> Outcome {
    Outcome::Fail { what: what.into(), look_at: look_at.into() }
}

pub fn done(r: Step<String>) -> Outcome {
    match r {
        Ok(evidence) => Outcome::Pass { evidence },
        Err(o) => o,
    }
}

/// A command's output; Err with what it said when it fails or isn't there.
pub fn sh(cmd: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
    }
}

/// Ask `f` every 100 ms until it says yes or the time is over.
pub fn until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

/// Bytes nobody can guess.
pub fn random<const N: usize>() -> [u8; N] {
    use std::io::Read;
    let mut b = [0u8; N];
    let _ = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    b
}

pub fn handle<'a>(all: &'a [Value], id: &str) -> Option<&'a Value> {
    all.iter().find(|h| h["id"] == id && h["present"].as_bool().unwrap_or(true))
}

/// Attach a group; the refusal is the case's failure.
pub fn attach(c: &mut dyn crate::Ctx, group: &str, look_at: &str) -> Step<()> {
    c.attach(group).map_err(|e| fail(format!("lending {group} to the test VM: {e}"), look_at))
}
