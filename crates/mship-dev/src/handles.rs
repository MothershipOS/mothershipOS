//! `handles`: run the handle tests (crates/mship-handle-test) on the phone, and keep what they found in the device's
//! handle-results.json, which the build reads (yocto/meta-mothership/lib/mothership/handles.py).
//!
//! That file is public: it has each case and its result, not what was measured (that can name networks, addresses,
//! places). The full result stays in target/handle-tests/.
//!
//! A result belongs to the sources it was made with. The phone says which it runs: the kernel in /proc/version
//! (`mship-<stamp>@`), the system in /usr/share/mothership/build.json, both written by `cargo xtask`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{deploy, shell};

const LOG: &str = "/var/log/handle-test.log";
const DETAIL: &str = "/var/lib/mothership/handle-tests-detail.json";

#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Put the tests and their VM on the phone (`cargo xtask handle-test` makes them)
    Install { tar: Option<PathBuf> },
    /// Run them (arguments: mship-handle-test's, e.g. `--level host`, `battery`), then collect the results
    Run { #[arg(trailing_var_arg = true, allow_hyphen_values = true)] args: Vec<String> },
    /// Take the phone's results over into the device's handle-results.json
    Collect,
    /// You did by hand what a case asks for, and it worked: `confirm modem "calls"` (the case's name, or its start)
    Confirm { class: String, case: String },
    /// Take the tests off the phone
    Remove,
}

fn sh(cmd: &str, secs: u64) -> Result<String> {
    let (out, rc) = shell::run(cmd, Duration::from_secs(secs))?;
    ensure!(rc == Some(0), "on the phone: {}", if out.is_empty() { "no answer" } else { &out });
    Ok(out)
}

/// The phones share an address: only the one MSHIP_PORT names.
fn right_phone() -> Result<()> {
    let is = sh("tr '\\0' ' ' < /proc/device-tree/compatible; echo", 10)?;
    ensure!(is.split_whitespace().any(|c| c.split_once(',').is_some_and(|(_, d)| d == crate::port_name())),
        "the phone on the dev link is {}, not {} (MSHIP_PORT)", is.trim(), crate::port_name());
    Ok(())
}

fn install(tar: &Path) -> Result<()> {
    let data = std::fs::read(tar).with_context(|| format!("{} (cargo xtask handle-test)", tar.display()))?;
    let port = deploy::serve(data)?;
    let o = sh(&format!("T=/var/tmp/handle-test; rm -rf $T; mkdir -p $T && cd $T && wget -q -O - http://10.42.0.1:{port}/ | tar -xf - \
                         && sh on-phone.sh install $T; R=$?; cd /; rm -rf $T; [ $R = 0 ]"), 180)?;
    println!("{o}");
    Ok(())
}

fn start(args: &[String]) -> Result<()> {
    let args: Vec<String> = args.iter().map(|a| format!("'{}'", a.replace('\'', ""))).collect();
    // a unit of its own: a dropped link doesn't end it, and stopping it puts everything back
    sh(&format!("rm -f {LOG}; systemctl reset-failed handle-test-run 2>/dev/null; systemd-run -q --unit=handle-test-run -p KillMode=process \
                 -p TimeoutStopSec=240 -p StandardOutput=file:{LOG} -p StandardError=file:{LOG} /usr/local/bin/mship-handle-test {}", args.join(" ")), 15)?;
    let (t, mut seen, mut lost) = (Instant::now(), 0, 0);
    loop {
        std::thread::sleep(Duration::from_secs(5));
        // a case may take the link down for a while
        match shell::run(&format!("tail -n +{} {LOG}; echo \"state $(systemctl is-active handle-test-run)\"", seen + 1), Duration::from_secs(10)) {
            Ok((o, Some(0))) => {
                lost = 0;
                let (text, state) = o.rsplit_once("state ").context("no state")?;
                for l in text.lines() {
                    println!("{l}");
                    seen += 1;
                }
                // the first word: the shell's prompt can follow it
                if !matches!(state.split_whitespace().next().unwrap_or("active"), "active" | "activating" | "deactivating") {
                    return Ok(());
                }
            }
            _ => {
                lost += 1;
                ensure!(lost < 24, "the phone hasn't answered for minutes; the run may go on there (journalctl -u handle-test-run)");
            }
        }
        ensure!(t.elapsed() < Duration::from_secs(3 * 3600), "still running after 3 hours");
    }
}

/// The phone's result with the sources it was made with. `before`: the device's file. `since`: when what runs now was
/// booted and installed; an older result was made with something else, unless it was already collected.
fn merge(detail: &Value, before: &Value, boot: &str, system: &str, since: u64) -> Vec<Value> {
    let empty = vec![];
    let old = before["cases"].as_array().unwrap_or(&empty);
    detail["cases"].as_array().unwrap_or(&empty).iter().map(|r| {
        let key = |r: &Value| [r["class"].clone(), r["level"].clone(), r["case"].clone(), r["at"].clone()];
        if let Some(o) = old.iter().find(|o| key(o) == key(r)) {
            return o.clone();
        }
        let at = r["at"].as_u64().unwrap_or(0);
        let now = at == 0 || at >= since; // 0: never run
        json!({"class": r["class"], "level": r["level"], "case": r["case"], "own": r["own"], "result": r["result"], "at": at,
               "boot": if now { boot } else { "" }, "system": if now { system } else { "" }})
    }).collect()
}

fn file() -> PathBuf {
    crate::port().join("handle-results.json")
}

fn load() -> Value {
    std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// One case a line, so that a change can be read in git
fn save(release: &Value, cases: &[Value]) -> Result<()> {
    let rows: Vec<String> = cases.iter().map(|c| format!("    {c}")).collect();
    let text = format!("{{\n  \"_doc\": \"What the handle tests found on this phone, by `mship-dev handles` (mothershipOS docs/ports.md). Not edited by hand.\",\n  \"release\": {release},\n  \"cases\": [\n{}\n  ]\n}}\n", rows.join(",\n"));
    serde_json::from_str::<Value>(&text)?;
    std::fs::write(file(), text).with_context(|| file().display().to_string())
}

fn collect() -> Result<()> {
    let detail: Value = serde_json::from_str(&sh(&format!("cat {DETAIL}"), 30)?).context("the phone's results")?;
    let version = sh("cat /proc/version", 10)?;
    let boot = version.split_once("(mship-").and_then(|(_, r)| r.split_once('@')).map(|(s, _)| s.to_string());
    let build: Value = serde_json::from_str(&sh("cat /usr/share/mothership/build.json 2>/dev/null || echo {}", 10)?)?;
    let (Some(boot), Some(system)) = (boot, build["system"].as_str()) else {
        bail!("the phone doesn't say which sources it runs (boot image and release older than the stamps): install this tree's boot image and release, then test again");
    };
    ensure!(build["device"] == crate::port_name().as_str(), "the phone's release was built for {}", build["device"]);
    let since = sh("echo $(( $(date +%s) - $(cut -d. -f1 /proc/uptime) )) $(stat -c %Z /usr/share/mothership/build.json)", 10)?;
    let since = since.split_whitespace().filter_map(|s| s.parse::<u64>().ok()).max().context("the phone's clock")?;
    let full = crate::repo().join("mothershipOS/target/handle-tests").join(format!("{}-{}.json", crate::port_name(), detail["time"]));
    std::fs::create_dir_all(full.parent().unwrap())?;
    std::fs::write(&full, serde_json::to_string_pretty(&detail)?)?;
    let cases = merge(&detail, &load(), &boot, system, since);
    save(&detail["release"], &cases)?;
    println!("{}: {} cases ({} with what was measured)", file().display(), cases.len(), full.display());
    status()
}

/// What the build will say
fn status() -> Result<()> {
    let top = crate::repo().join("mothershipOS");
    let st = std::process::Command::new("python3").arg("-B").arg(top.join("yocto/meta-mothership/lib/mothership/handles.py")).arg("warn").arg(&top)
        .arg(crate::port_name()).status()?;
    ensure!(st.success(), "handles.py: {st}");
    Ok(())
}

fn confirm(class: &str, case: &str) -> Result<()> {
    let mut v = load();
    let release = v["release"].clone();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let cases = v["cases"].as_array_mut().context("no results yet: mship-dev handles run")?;
    let mine: Vec<&mut Value> = cases.iter_mut().filter(|r| r["class"] == class && r["result"] == "manual" && r["case"].as_str().is_some_and(|c| c.starts_with(case))).collect();
    ensure!(!mine.is_empty(), "{class} has no case {case:?} that waits for a person");
    for r in mine {
        r["confirmed"] = now.into();
        println!("confirmed: {class} › {}", r["case"].as_str().unwrap_or_default());
    }
    let cases = cases.clone();
    save(&release, &cases)?;
    status()
}

pub fn main(cmd: Cmd) -> Result<i32> {
    if !matches!(cmd, Cmd::Confirm { .. }) {
        right_phone()?;
    }
    match cmd {
        Cmd::Install { tar } => install(&tar.unwrap_or_else(|| crate::repo().join("mothershipOS/target/handle-test.tar")))?,
        Cmd::Run { args } => {
            start(&args)?;
            collect()?;
        }
        Cmd::Collect => collect()?,
        Cmd::Confirm { class, case } => confirm(&class, &case)?,
        Cmd::Remove => {
            let script = std::fs::read_to_string(crate::repo().join("mothershipOS/crates/mship-handle-test/phone/on-phone.sh"))?;
            let port = deploy::serve(script.into_bytes())?;
            println!("{}", sh(&format!("wget -q -O /tmp/on-phone.sh http://10.42.0.1:{port}/ && sh /tmp/on-phone.sh remove; R=$?; rm -f /tmp/on-phone.sh; [ $R = 0 ]"), 90)?);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_belongs_to_the_build_it_was_made_with() {
        let row = |case: &str, at: u64, result: &str| json!({"class": "bt", "level": "data", "case": case, "own": true, "result": result, "at": at, "text": "AA:BB"});
        let detail = json!({"cases": [row("new", 200, "pass"), row("before the update", 50, "pass"), row("collected", 60, "pass"), row("never", 0, "not_run")]});
        let mut old = row("collected", 60, "pass");
        old["boot"] = "b0".into();
        let m = merge(&detail, &json!({"cases": [old.clone(), row("new", 10, "fail")]}), "b1", "s1", 100);
        assert_eq!(m.iter().map(|r| r["boot"].as_str().unwrap()).collect::<Vec<_>>(), ["b1", "", "b0", "b1"]);
        assert_eq!(m[0]["result"], "pass");
        assert!(m[0].get("text").is_none(), "what was measured isn't published");
    }
}
