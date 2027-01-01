//! The way to the phone: the program there in /run and gone again, and a first description of a phone.
//!
//! The way is `mship-dev`, or the command in `AUDIO_SCOPE_VIA`, which needs two verbs of the same form:
//! `sh COMMAND SECONDS` runs a command as root and prints its output, `push FILE TO` copies a file. The verb takes the place of
//! `{}`, or stands behind the command if it has none. A failed command must not be hidden: what has to succeed here says so
//! itself, so the way needn't pass on an exit code.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

/// Gone after a restart of the phone in any case.
const ON: &str = "/run/audio-scope";
const FOR_INIT: &str = "/run/audio-scope-init";
/// Split where it is sent, so that an echo of the command doesn't count.
const DONE: &str = "echo audio-scope:''done";
const SAID: &str = "audio-scope:done";

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

/// mothershipOS's folder, if this runs in it.
fn tree() -> Option<PathBuf> {
    [std::env::current_exe().ok()?, std::env::current_dir().ok()?].iter().flat_map(|p| p.ancestors()).find(|p| p.join("crates/mship-dev/Cargo.toml").is_file() && p.join("devices").is_dir()).map(Path::to_path_buf)
}

/// Where the programs' neighbours are: the bundle's folder, or this tool's in mothershipOS.
fn home() -> Result<PathBuf> {
    let beside = std::env::current_exe()?.parent().context("no folder")?.to_path_buf();
    if beside.join("phones").is_dir() {
        return Ok(beside);
    }
    beside.ancestors().find(|p| p.join("phones").is_dir() && p.join("crates/scope-phone").is_dir()).map(Path::to_path_buf).with_context(|| format!("no folder \"phones\" beside {}", beside.display()))
}

/// The phone's program, built for this PC.
pub fn own_program() -> Result<PathBuf> {
    let p = std::env::current_exe()?.with_file_name("scope-phone");
    ensure!(p.is_file(), "{} is missing", p.display());
    Ok(p)
}

/// The same for the phone.
fn phones_program() -> Result<PathBuf> {
    if let Some(p) = env("AUDIO_SCOPE_PROGRAM") {
        return Ok(p.into());
    }
    let h = home()?;
    [h.join("scope-phone-arm64"), h.join("out/scope-phone-arm64")].into_iter().find(|p| p.is_file()).context("the phone's program is missing: ./audio-scope build")
}

pub fn address() -> Result<SocketAddr> {
    env("AUDIO_SCOPE_PHONE").unwrap_or_else(|| "10.42.0.2:8020".into()).parse().context("AUDIO_SCOPE_PHONE")
}

/// One word of a shell.
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[derive(Debug, Clone)]
pub struct Way {
    words: Vec<String>,
}

impl Way {
    pub fn find() -> Result<Way> {
        if let Some(v) = env("AUDIO_SCOPE_VIA") {
            return Ok(Way { words: v.split_whitespace().map(String::from).collect() });
        }
        let beside = std::env::current_exe()?.with_file_name("mship-dev");
        let built = tree().map(|t| t.join("target/release/mship-dev"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let p = std::iter::once(beside).chain(built).chain(std::env::split_paths(&path).map(|p| p.join("mship-dev"))).find(|p| p.is_file())
            .context("no way to the phone: mship-dev isn't here (in mothershipOS: cargo build --release -p mship-dev) and AUDIO_SCOPE_VIA names nothing else")?;
        Ok(Way { words: vec![p.to_str().context("odd path")?.into()] })
    }

    fn all(&self, verb: &str, more: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = self.words.iter().map(|w| if w == "{}" { verb.into() } else { w.clone() }).collect();
        if !self.words.iter().any(|w| w == "{}") {
            v.push(verb.into());
        }
        v.extend(more.iter().map(|m| m.to_string()));
        v
    }

    fn call(&self, verb: &str, more: &[&str]) -> Result<(bool, String)> {
        let all = self.all(verb, more);
        let o = Command::new(&all[0]).args(&all[1..]).stdin(std::process::Stdio::null()).output().with_context(|| all[0].clone())?;
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let wrong = String::from_utf8_lossy(&o.stderr);
        Ok((o.status.success(), if wrong.trim().is_empty() { text } else { format!("{text}\n{}", wrong.trim()) }))
    }

    /// The output of a command that has to come to its end.
    fn sh(&self, command: &str, seconds: u32) -> Result<String> {
        let (_, text) = self.call("sh", &[&format!("{command}; {DONE}"), &seconds.to_string()])?;
        let Some((said, _)) = text.split_once(SAID) else { bail!("on the phone: {}", if text.trim().is_empty() { "no answer" } else { text.trim() }) };
        Ok(said.replace('\r', ""))
    }

    fn push(&self, file: &Path, to: &str) -> Result<()> {
        let (ok, text) = self.call("push", &[file.to_str().context("odd path")?, to])?;
        ensure!(ok, "{} doesn't get onto the phone: {}", file.display(), text.trim());
        Ok(())
    }

    /// Ends the phone's program and takes it away.
    pub fn unload(&self) -> Result<()> {
        let left = self.sh(&format!("systemctl stop audio-scope 2>/dev/null; rm -rf {ON} {FOR_INIT}; ls -d {ON} 2>/dev/null"), 6).context("audio-scope may still be on the phone")?;
        ensure!(!left.contains(ON), "{ON} is still on the phone");
        Ok(())
    }

    /// The phone's names, from its device tree: phone, chip. With MSHIP_PORT it must be that one.
    fn names(&self) -> Result<Vec<String>> {
        let text = self.sh("tr '\\0' '\\n' < /proc/device-tree/compatible", 2)?;
        names(&text, env("MSHIP_PORT").as_deref())
    }
}

fn names(compatible: &str, wanted: Option<&str>) -> Result<Vec<String>> {
    // a name becomes part of a path
    let good = |n: &&str| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_+.".contains(c)) && !n.starts_with('.');
    let mut v: Vec<String> = compatible.lines().filter_map(|l| l.trim().split_once(',')).map(|c| c.1).filter(good).map(String::from).collect();
    ensure!(!v.is_empty(), "the phone doesn't say what it is: {:?}", compatible.trim());
    if let Some(w) = wanted {
        // the port's repository can be called <maker>_<device>
        let i = v.iter().position(|n| n == w || w.ends_with(&format!("_{n}"))).with_context(|| format!("the phone is {}, not {w} (MSHIP_PORT)", v[0]))?;
        let n = v.remove(i);
        v.insert(0, n);
    }
    Ok(v)
}

fn places(name: &str) -> Result<Vec<PathBuf>> {
    Ok(tree().map(|t| t.join("devices").join(name).join("tools/audio-scope.json")).into_iter().chain([home()?.join("phones").join(format!("{name}.json"))]).collect())
}

fn describes(names: &[String]) -> Result<Option<PathBuf>> {
    for n in names {
        if let Some(p) = places(n)?.into_iter().find(|p| p.is_file()) {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

pub fn check(file: &Path) -> Result<String> {
    let o = Command::new(own_program()?).arg("check").arg(file).output()?;
    ensure!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr).trim());
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Everything that is needed, found and checked before the phone is touched.
pub struct Start {
    program: PathBuf,
    file: Option<PathBuf>,
    clip: Option<PathBuf>,
    at: SocketAddr,
}

impl Start {
    pub fn new(way: &Way, file: Option<PathBuf>, clip: Option<PathBuf>) -> Result<Start> {
        let (program, at) = (phones_program()?, address()?);
        let names = way.names()?;
        let file = match file {
            Some(f) => Some(f),
            None => describes(&names)?,
        };
        match &file {
            Some(f) => {
                check(f)?;
                eprintln!("{}: described by {}", names[0], f.display());
            }
            None => eprintln!("{}: no description yet, showing what can be found by itself (audio-scope init writes a first one)", names[0]),
        }
        if let Some(c) = &clip {
            ensure!(c.is_file(), "{} isn't there", c.display());
        }
        Ok(Start { program, file, clip, at })
    }

    pub fn go(&self, way: &Way) -> Result<SocketAddr> {
        way.sh(&format!("systemctl stop audio-scope 2>/dev/null; rm -rf {ON}; mkdir -m 700 {ON}"), 6)?;
        way.push(&self.program, &format!("{ON}/scope-phone"))?;
        if let Some(f) = &self.file {
            way.push(f, &format!("{ON}/audio-scope.json"))?;
        }
        if let Some(c) = &self.clip {
            way.push(c, &format!("{ON}/clip.wav"))?;
        }
        let what = if self.file.is_some() { format!("{ON}/audio-scope.json") } else { "auto".into() };
        let said = way.sh(&format!(
            "chmod 700 {ON}/scope-phone; systemd-run -q --collect --unit=audio-scope --nice=5 -p StandardOutput=append:{ON}/log -p StandardError=append:{ON}/log {ON}/scope-phone run {what} {}; sleep 1; cat {ON}/log",
            quoted(&self.at.to_string())
        ), 6)?;
        ensure!(said.contains("listening on"), "the phone's program didn't start: {}", said.trim());
        Ok(self.at)
    }
}

/// The description in what the phone's shell printed.
fn cut(said: &str) -> Option<&str> {
    let (a, b) = (said.find("{\n")?, said.rfind("\n}")?);
    said.get(a..b + 2)
}

pub fn init(file: Option<PathBuf>, this_pc: bool) -> Result<()> {
    let (way, names) = if this_pc {
        (None, vec!["this-pc".to_string()])
    } else {
        let w = Way::find()?;
        let n = w.names()?;
        (Some(w), n)
    };
    let to = match file {
        Some(f) => f,
        None => {
            if let Some(f) = describes(&names[..1])? {
                bail!("{} is there already; `audio-scope init FILE` writes a new one beside it", f.display());
            }
            let mut p = places(&names[0])?;
            // only a device that has its folder
            p.retain(|p| p.parent().and_then(Path::parent).is_some_and(Path::is_dir));
            p.into_iter().next().context("where to?")?
        }
    };
    ensure!(!to.exists(), "{} is there already", to.display());
    let text = match way {
        None => String::from_utf8(Command::new(own_program()?).args(["describe", "this PC"]).output()?.stdout)?,
        Some(w) => {
            let program = phones_program()?;
            w.sh(&format!("rm -rf {FOR_INIT}; mkdir -m 700 {FOR_INIT}"), 2)?;
            let said = w.push(&program, &format!("{FOR_INIT}/scope-phone")).and_then(|()| w.sh(&format!("chmod 700 {FOR_INIT}/scope-phone; {FOR_INIT}/scope-phone describe {}", quoted(&names[0])), 8));
            w.sh(&format!("rm -rf {FOR_INIT}"), 2)?;
            said?
        }
    };
    let text = cut(&text).with_context(|| format!("no description came: {}", text.trim()))?;
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&to, format!("{text}\n")).with_context(|| to.display().to_string())?;
    check(&to)?;
    println!("{}\nNext: README.md, \"A new phone\": the reference values, names, and the protection's data.", to.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verbs_place() {
        let w = |s: &str| Way { words: s.split(' ').map(String::from).collect() }.all("push", &["a b", "/run/x"]).join("|");
        assert_eq!(w("mship-dev"), "mship-dev|push|a b|/run/x");
        assert_eq!(w("lock {} me"), "lock|push|me|a b|/run/x");
    }

    #[test]
    fn which_phone() {
        let c = "maker,device\nchips,sm1\n";
        assert_eq!(names(c, None).unwrap(), ["device", "sm1"]);
        assert_eq!(names(c, Some("maker_device")).unwrap()[0], "device");
        assert!(names(c, Some("other")).is_err() && names("", None).is_err() && names("a,../../x", None).is_err());
    }

    #[test]
    fn a_description_among_other_words() {
        assert_eq!(cut("warning\n{\n  \"a\": [\n    {}\n  ]\n}\n~ #"), Some("{\n  \"a\": [\n    {}\n  ]\n}"));
        assert_eq!(cut("nothing"), None);
    }
}
