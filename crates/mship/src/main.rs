//! mship: the mothershipOS command line. Everything goes through mothershipd (root, or the session user mship);
//! results are printed as JSON.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mship_core::api::{Op, TOPICS, Topic};
use mship_core::client::{Client, ClientError};
use serde_json::Value;

#[derive(Parser)]
#[command(name = "mship", version = mship_core::RELEASE, about = "mothershipOS: VMs, hardware, screen, power and settings")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// mothershipd's release and topics
    Hello,
    /// self check: is everything there to install and run VMs and to give them hardware (JSON; exit code 1 when
    /// something blocks)
    Check,
    /// host status (Wi-Fi, CPU, battery, SSH)
    Status,
    /// VMs
    Vm {
        #[command(subcommand)]
        cmd: VmCmd,
    },
    /// the hardware handles mothershipOS knows (discovered from the device services): direction, sharing, lending
    Handles {
        /// the registry as JSON (handles and groups)
        #[arg(long)]
        json: bool,
    },
    /// hardware handover: who holds each group (a VM's page › Hardware), lend and take
    Handover {
        #[command(subcommand)]
        cmd: HandoverCmd,
    },
    /// the phone's screen
    Screen {
        #[command(subcommand)]
        cmd: ScreenCmd,
    },
    /// a picture of the home screen, as a PNG (root and the session's user only; not of a VM, nor while a password is to be read)
    Screenshot { file: std::path::PathBuf },
    /// mship.power: participants, votes, floors, whether the phone may sleep
    Power,
    /// CPU temperature guard
    Guard,
    /// per-VM CPU, memory and GPU use
    Resources,
    /// print events as they happen (all topics if none given; `meter` only when named)
    Watch { topics: Vec<String> },
    /// any API request: `mship call wifi.connect '{"ssid": "x", "password": "y"}'`
    Call { op: String, args: Option<String> },
    /// stop every VM, then power off
    Poweroff,
    /// stop every VM, then reboot
    Reboot,
}

#[derive(Subcommand)]
enum VmCmd {
    List,
    Start { vm: String },
    Stop { vm: String },
    /// bring it to the front
    Show { vm: String },
    /// freeze it (it wakes on a key, a click or `mship vm wake`)
    Sleep { vm: String },
    Wake { vm: String },
    /// give it a name of your own ("" for its package's again); its id stays
    Rename { vm: String, name: String },
    /// delete a stopped VM for good, with all its data (apps, files, accounts)
    Remove {
        vm: String,
        /// don't ask
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum HandoverCmd {
    /// who holds each item now
    Status,
    /// what became of each item a VM has or is assigned: working, waiting for its driver, refused and why
    States {
        #[arg(long)]
        json: bool,
    },
    /// who each item is assigned to (a VM's page › Hardware)
    Assoc,
    /// lend items to a VM (all assigned to it if none given)
    Give { vm: String, items: Vec<String> },
    /// take items back (all if none given)
    Take { items: Vec<String> },
    /// a VM stopped: take back what it holds
    Release { vm: String },
    Toggle,
    /// assign an item to "host" or a VM
    Assign { item: String, owner: String },
}

#[derive(Subcommand)]
enum ScreenCmd {
    On,
    Off,
    Toggle,
    Status,
}

fn topic(s: &str) -> Result<Topic, String> {
    serde_json::from_value(Value::String(s.into())).map_err(|_| format!("unknown topic {s}"))
}

/// What `watch` subscribes to. Not `meter` unasked: mothershipd counts for it up to 30 times a second.
fn watched(topics: &[String]) -> Result<Vec<Topic>, String> {
    if topics.is_empty() {
        return Ok(TOPICS.iter().filter(|t| **t != Topic::Meter).cloned().collect());
    }
    topics.iter().map(|t| topic(t)).collect()
}

/// From the home screen itself, through mship-screen. For nobody else to read.
fn screenshot(file: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let no = |e: std::io::Error| format!("{}: {e}", file.display());
    let png = mship_screen::client::Client::connect().map_err(|e| format!("mship-screen: {e}"))?.shot()?;
    let mut to = std::fs::File::options().write(true).create(true).truncate(true).mode(0o600).open(file).map_err(no)?;
    use std::io::Seek;
    let mut from = std::fs::File::from(png);
    from.rewind().map_err(no)?;
    std::io::copy(&mut from, &mut to).map_err(no)?;
    Ok(())
}

fn run(cmd: Cmd) -> Result<Value, String> {
    let op = match cmd {
        Cmd::Screenshot { file } => return screenshot(&file).map(|_| Value::Null),
        Cmd::Watch { topics } => {
            let topics = watched(&topics)?;
            let err = |e: ClientError| e.to_string();
            let mut c = Client::connect().map_err(err)?;
            c.subscribe(&topics).map_err(err)?;
            loop {
                let e = c.event().map_err(err)?;
                println!("{}", serde_json::to_string(&e).unwrap());
            }
        }
        Cmd::Call { op, args } => {
            let mut req = match args {
                Some(a) => serde_json::from_str::<Value>(&a).map_err(|e| format!("args: {e}"))?,
                None => Value::Object(Default::default()),
            };
            let obj = req.as_object_mut().ok_or("args must be a JSON object")?;
            obj.insert("op".into(), Value::String(op));
            serde_json::from_value::<Op>(req).map_err(|e| format!("bad request: {e}"))?
        }
        Cmd::Hello => Op::Hello,
        Cmd::Status => return host_status(),
        Cmd::Check => return check().map(|r| serde_json::to_value(r).unwrap_or_default()),
        Cmd::Vm { cmd } => match cmd {
            VmCmd::List => Op::VmList,
            VmCmd::Start { vm } => Op::VmStart { vm },
            VmCmd::Stop { vm } => return stop_vm(vm),
            VmCmd::Show { vm } => Op::VmShow { vm },
            VmCmd::Sleep { vm } => Op::VmSleep { vm, by_guest: false, alarm_ms: None },
            VmCmd::Wake { vm } => Op::VmWake { vm, reason: Default::default() },
            VmCmd::Rename { vm, name } => Op::VmRename { vm, name },
            VmCmd::Remove { vm, yes } => return remove_vm(vm, yes),
        },
        Cmd::Handles { json } => {
            let v = mship_core::client::call(Op::HandlesList).map_err(|e| e.to_string())?;
            if json {
                return Ok(v);
            }
            let list: mship_core::api::HandleList = serde_json::from_value(v).map_err(|e| e.to_string())?;
            println!("{:<22} {:<14} {:<13} {:<20} SHARING · DIRECTION", "HANDLE", "GROUP", "SERVICE", "CONTRACT");
            for i in &list.handles {
                let h = &i.handle;
                println!("{:<22} {:<14} {:<13} {:<20} {}{}", h.id, h.group.as_deref().unwrap_or("-"), i.service,
                         format!("{} {}", h.contract, h.versions.join(",")), h.summary(), if h.present { String::new() } else { format!(" (not present{})", h.why.as_ref().map(|w| format!(": {w}")).unwrap_or_default()) });
            }
            return Ok(Value::Null);
        }
        Cmd::Handover { cmd } => match cmd {
            HandoverCmd::Status => Op::HandoverStatus,
            HandoverCmd::States { json: true } => Op::HandoverStates,
            HandoverCmd::States { json: false } => {
                let states: std::collections::BTreeMap<String, mship_core::handle::GroupState> = serde_json::from_value(mship_core::client::call(Op::HandoverStates).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                for (g, s) in states {
                    println!("{g:<14} {:<16} {}", s.vm, s.text());
                }
                return Ok(Value::Null);
            }
            HandoverCmd::Assoc => Op::HandoverAssoc,
            HandoverCmd::Give { vm, items } => Op::HandoverGive { vm, items, when: None },
            HandoverCmd::Take { items } => Op::HandoverTake { items },
            HandoverCmd::Release { vm } => Op::HandoverRelease { vm },
            HandoverCmd::Toggle => Op::HandoverToggle,
            HandoverCmd::Assign { item, owner } => Op::HandoverAssign { item, owner },
        },
        Cmd::Screen { cmd } => match cmd {
            ScreenCmd::On => Op::ScreenSet { on: true },
            ScreenCmd::Off => Op::ScreenSet { on: false },
            ScreenCmd::Toggle => Op::ScreenToggle,
            ScreenCmd::Status => Op::ScreenStatus,
        },
        Cmd::Power => Op::PowerGet,
        Cmd::Guard => Op::CpuGuard,
        Cmd::Resources => Op::Resources,
        Cmd::Poweroff => Op::PowerOff,
        Cmd::Reboot => Op::Reboot,
    };
    mship_core::client::call(op).map_err(|e| e.to_string())
}

/// Remove a VM, once its name was typed again (or with --yes).
fn remove_vm(vm: String, yes: bool) -> Result<Value, String> {
    use std::io::{BufRead, IsTerminal, Write};
    let call = |op| mship_core::client::call(op).map_err(|e| e.to_string());
    let name = vm.trim_end_matches('/').rsplit('/').next().unwrap_or(&vm).to_string();
    let size: mship_core::api::VmSize = serde_json::from_value(call(Op::VmSize { vm: vm.clone() })?).map_err(|e| e.to_string())?;
    let size = mship_core::vmdata::size_text(size.bytes);
    if !yes {
        if !std::io::stdin().is_terminal() {
            return Err(format!("this deletes {name} and all its data: say so with --yes"));
        }
        print!("{name} is deleted for good, with everything in it: its apps, files and accounts. {size} come free.\nType {name} to remove it: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
        if line.trim() != name {
            return Err("not removed".into());
        }
    }
    call(Op::VmRemove { vm })?;
    println!("{name}: removed, {size} came free");
    Ok(Value::Null)
}

/// Stop a VM, wait for it, and say how it ended: only a guest that shut itself down is a success.
fn stop_vm(vm: String) -> Result<Value, String> {
    let call = |op| mship_core::client::call(op).map_err(|e| e.to_string());
    call(Op::VmStop { vm: vm.clone() })?;
    let name = vm.trim_end_matches('/').rsplit('/').next().unwrap_or(&vm).to_string();
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let list: mship_core::api::VmList = serde_json::from_value(call(Op::VmList)?).map_err(|e| e.to_string())?;
        let Some(v) = list.vms.into_iter().find(|v| v.vm == name) else { return Err(format!("{name}: no such VM")) };
        if v.busy.is_some() {
            continue;
        }
        return match v.last_stop.as_deref() {
            Some("clean") => {
                println!("{name}: shut down");
                Ok(Value::Null)
            }
            Some("unplugged") => Err(format!("{name}: did not shut down, its plug was pulled (unsaved data is lost)")),
            Some("killed") => Err(format!("{name}: did not shut down and was killed (unsaved data is lost)")),
            _ => Err(format!("{name}: stop failed (journalctl -u mothershipd)")),
        };
    }
    Err(format!("{name}: still stopping"))
}

/// mothershipd's self check (it is root: it sees everything); without mothershipd this process looks itself.
fn check() -> Result<mship_core::check::Report, String> {
    match mship_core::client::call(Op::CheckRun) {
        Ok(v) => serde_json::from_value(v).map_err(|e| e.to_string()),
        Err(e) => {
            eprintln!("mship: mothershipd: {e}; checking without it");
            Ok(mship_check::run())
        }
    }
}

/// The host topic's current data (the daemon pushes it on subscribe).
fn host_status() -> Result<Value, String> {
    let err = |e: ClientError| e.to_string();
    let mut c = Client::connect().map_err(err)?;
    c.subscribe(&[Topic::Host]).map_err(err)?;
    Ok(c.event().map_err(err)?.data)
}

fn main() -> ExitCode {
    let cmd = Cli::parse().cmd;
    let checking = matches!(cmd, Cmd::Check);
    match run(cmd) {
        Ok(Value::Null) => ExitCode::SUCCESS,
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            let blocked = checking && v["items"].as_array().is_some_and(|i| i.iter().any(|i| i["blocks"] == true));
            if blocked { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Err(e) => {
            eprintln!("mship: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_counts_the_meter_only_when_it_is_named() {
        let all = watched(&[]).unwrap();
        assert!(!all.contains(&Topic::Meter));
        assert_eq!(all.len(), TOPICS.len() - 1);
        assert_eq!(watched(&["meter".into(), "vms".into()]).unwrap(), [Topic::Meter, Topic::Vms]);
        assert!(watched(&["nothing".into()]).is_err());
    }
}
