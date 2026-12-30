//! Handle tests: a handle that says "lent" must be shown to work. Each class of handle has cases, written from its
//! contract (docs/contracts/) and the lifecycle table (docs/hardware-handles.md §2a).
//!
//! A case passes only on evidence from the far end: the frame read back from the panel's framebuffer, the byte that
//! came out of the other side. "The call returned ok" and "the service runs" are not evidence.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

pub mod classes;
pub mod coverage;
pub mod guest;
pub mod lifecycle;
pub mod phone;
pub mod realvm;
pub mod report;
pub mod runner;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// no VM: the handle, its service, its devices and its contract's caps
    Host,
    /// the test guest runs with the slot: data goes through, in the contract's directions
    Data,
    /// attach, detach, re-attach, a restarted service, a killed VM: what the guest and the host see (§2a)
    Lifecycle,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Outcome {
    /// what was measured
    Pass { evidence: String },
    /// expected against measured, and the likely place to look
    Fail { what: String, look_at: String },
    /// this phone doesn't have the hardware or the port doesn't offer it (from the handles or device.json)
    NotHere { why: String },
    /// it needs a person or equipment (a SIM, a paired headset, open sky): what to do
    Manual { todo: String },
}

pub struct Case {
    pub name: &'static str,
    /// what a user loses when it fails, in plain words
    pub what: &'static str,
    pub level: Level,
    pub run: fn(&mut dyn Ctx) -> Outcome,
}

/// The test VM as the host sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestVm {
    /// its directory name under /var/lib/mothership/vms (what `attach <vm>` gets, node names `mship-vm-<name>.*`)
    pub name: String,
    pub dir: PathBuf,
    /// its vsock CID; its cards are `mship_core::vmnet::load(name)`
    pub cid: u32,
}

impl Default for TestVm {
    fn default() -> Self {
        let name = "handle-test".to_string();
        TestVm { dir: PathBuf::from("/var/lib/mothership/vms").join(&name), name, cid: 77 }
    }
}

const NO_VM: &str = "this Ctx has no VM";

/// What a case may use. The runner implements it on the phone; unit tests use a fake.
///
/// How the runner uses the cases:
/// - Each case runs in a process of its own and is killed at its level's timeout (Host 20 s, Data 60 s, Lifecycle
///   180 s): a hang or a panic fails that case only. Between cases every group goes back to the host and the guest's
///   server starts afresh (its static state and open devices are gone).
/// - The generic lifecycle cases (`lifecycle`) run a class's Data cases again as the proof that data flows after a
///   re-attach, a restarted service and a VM restart. For a group they take the first Data case whose name contains
///   the group's name (`speaker: a tone ...`), else the class's first one: put a quick one first. While they do,
///   `attach` and `detach` of a group they hold do nothing, so the proof runs on the attachment under test.
/// - Everything from `vm` on has a default, so a fake implements only what it needs.
pub trait Ctx {
    /// The published descriptors of a class (schema 1), empty when there are none.
    fn handles(&self, class: &str) -> Vec<Value>;
    /// Ask the test guest: `<class>.<command>` with arguments (its side: crates/mship-testguest).
    fn guest(&mut self, command: &str, args: Value) -> Result<Value, String>;
    /// Lend a group to the test guest / take it back, through mothershipd, as the UI does.
    fn attach(&mut self, group: &str) -> Result<(), String>;
    fn detach(&mut self, group: &str) -> Result<(), String>;

    /// The VM the cases run in (the same names on every phone).
    fn vm(&self) -> TestVm {
        TestVm::default()
    }
    /// Who holds a group now, by mothershipd: "host" or a VM's name.
    fn holder(&mut self, _group: &str) -> Result<String, String> {
        Err(NO_VM.into())
    }
    /// How far a lent group got in its VM, as mothershipd publishes it (it asks every 2 s).
    fn state(&mut self, _group: &str) -> Result<mship_core::handle::Report, String> {
        Err(NO_VM.into())
    }
    /// The host has the group back by itself, not only in mothershipd's books: its service no longer has it lent to the
    /// test VM; the panel shows the host's session. What was seen, or what is wrong.
    fn host_default(&mut self, _group: &str) -> Result<String, String> {
        Err(NO_VM.into())
    }
    /// A device service's `status` (its control socket).
    fn service_status(&mut self, _socket: &str) -> Result<Value, String> {
        Err(NO_VM.into())
    }
    /// The port says that this phone has what the handle stands for (device.json, `hardware`).
    fn ported(&self, _id: &str) -> bool {
        true
    }
    /// Why no handle of a class is published: not on this phone, or its service failed.
    fn unpublished(&mut self, _class: &str) -> Outcome {
        Outcome::NotHere { why: NO_VM.into() }
    }
    /// Restart a device service by the name it publishes its handles under ("gnss" = mship-gnss.service); returns once
    /// its new process has published them.
    fn restart_service(&mut self, _service: &str) -> Result<(), String> {
        Err(NO_VM.into())
    }
    /// Kill the VM's crosvm (SIGKILL), as a crash; returns once mothershipd sees it stopped.
    fn kill_vm(&mut self) -> Result<(), String> {
        Err(NO_VM.into())
    }
    /// The same with its launcher, which then can't clean up after the VM.
    fn kill_launcher(&mut self) -> Result<(), String> {
        self.kill_vm()
    }
    /// Start the VM (again) and wait for its guest. Nothing to do while it runs.
    fn start_vm(&mut self) -> Result<(), String> {
        Err(NO_VM.into())
    }
}
