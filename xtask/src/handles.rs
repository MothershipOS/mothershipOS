//! The handles every phone has to provide (handles.json): what goes on a phone isn't built for one that lacks some. Those
//! known to be missing are in the port's yocto/known-gaps.json (`handles`); others can be ignored for one build
//! (`--ignore-handles modem:0,audio:*`, or `MSHIP_IGNORE_HANDLES`). A release (`--release`, or `MSHIP_RELEASE=1`) isn't
//! built with handles whose tests on the phone didn't pass with these sources. What is ignored or untested is warned
//! about. The rule is one program, the Yocto images' too: yocto/meta-mothership/lib/mothership/handles.py.

use crate::util::*;
use anyhow::{Context, Result, bail, ensure};
use std::process::Command;

fn rule(what: &str) -> Command {
    let mut c = Command::new("python3");
    c.arg("-B").arg(root().join("yocto/meta-mothership/lib/mothership/handles.py")).arg(what).arg(root()).arg(port_name());
    c
}

/// What this tree builds, as test results name it: (boot, system)
pub fn stamp() -> Result<(String, String)> {
    let o = rule("stamp").output().context("python3")?;
    ensure!(o.status.success(), "handles.py stamp: {}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8(o.stdout)?;
    let (boot, system) = text.trim().split_once(' ').context("handles.py stamp")?;
    Ok((boot.into(), system.into()))
}

/// `--ignore-handles <names>` (any number of times) and `--release`
fn options(args: impl Iterator<Item = String>) -> Result<(String, bool)> {
    let (mut ignore, mut release, mut args) = (String::new(), false, args);
    while let Some(a) = args.next() {
        let v = match a.strip_prefix("--ignore-handles") {
            Some("") => args.next().context("--ignore-handles: which")?,
            Some(v) if v.starts_with('=') => v[1..].into(),
            _ if a == "--release" => {
                release = true;
                continue;
            }
            _ => bail!("unknown argument {a}"),
        };
        ignore = format!("{ignore} {v}");
    }
    Ok((ignore, release))
}

/// Build something for the phone, if its handles allow it.
pub fn with_handles<T>(build: impl FnOnce() -> Result<T>) -> Result<T> {
    let (ignore, release) = options(std::env::args().skip(2))?;
    let ignore = format!("{} {ignore}", std::env::var("MSHIP_IGNORE_HANDLES").unwrap_or_default());
    let run = |what: &str| -> Result<bool> {
        let mut c = rule(what);
        c.env("MSHIP_IGNORE_HANDLES", &ignore);
        if release {
            c.env("MSHIP_RELEASE", "1");
        }
        Ok(c.status().context("python3")?.success())
    };
    ensure!(run("check")?, "not built");
    let out = build()?;
    ensure!(run("warn")?, "handles.py warn failed");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let o = |s: &str| options(s.split_whitespace().map(String::from));
        assert_eq!(o("--ignore-handles a:0,b:* --release --ignore-handles=c:0").unwrap(), (" a:0,b:* c:0".into(), true));
        assert!(o("--ignore-handles").is_err() && o("mic").is_err());
    }

    #[test]
    fn a_stamp_is_there() {
        let (b, s) = stamp().unwrap();
        assert!(b.len() == 12 && s.len() == 12 && b != s, "{b} {s}");
    }
}
