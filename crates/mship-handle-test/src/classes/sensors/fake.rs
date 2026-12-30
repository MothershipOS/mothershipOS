//! A fake phone and a fake guest for the unit tests of the radio and sensor cases. A test sets the answers; every case
//! must go red when one of them is wrong.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::phone::{Phone, Recording};
use crate::{Ctx, Outcome};

type Guest = Box<dyn FnMut(&str, &Value, &mut World) -> Result<Value, String>>;
type Control = Box<dyn FnMut(&str, &str, &mut World) -> Result<String, String>>;

/// What both sides see.
#[derive(Default)]
pub struct World {
    pub attached: bool,
    pub now: u64,
    pub restarted: u32,
    pub killed: bool,
    /// anything a test's closures keep
    pub v: BTreeMap<String, Value>,
}

#[derive(Default)]
pub struct Shared(pub std::rc::Rc<std::cell::RefCell<World>>);

impl Clone for Shared {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

pub struct FakeCtx {
    pub w: Shared,
    pub handles: Vec<Value>,
    pub guest: Guest,
    pub attach_fails: bool,
    pub ported: bool,
    /// detaching does nothing: the runner holds the attachment (lifecycle.rs)
    pub keeps: bool,
}

impl Ctx for FakeCtx {
    fn handles(&self, _: &str) -> Vec<Value> {
        self.handles.clone()
    }
    fn ported(&self, _: &str) -> bool {
        self.ported
    }
    fn guest(&mut self, command: &str, args: Value) -> Result<Value, String> {
        (self.guest)(command, &args, &mut self.w.0.borrow_mut())
    }
    fn attach(&mut self, _: &str) -> Result<(), String> {
        if self.attach_fails {
            return Err("refused".into());
        }
        self.w.0.borrow_mut().attached = true;
        Ok(())
    }
    fn detach(&mut self, _: &str) -> Result<(), String> {
        let keeps = self.keeps;
        self.w.0.borrow_mut().attached &= keeps;
        Ok(())
    }
    fn restart_service(&mut self, _: &str) -> Result<(), String> {
        self.w.0.borrow_mut().restarted += 1;
        Ok(())
    }
    fn kill_vm(&mut self) -> Result<(), String> {
        let mut w = self.w.0.borrow_mut();
        (w.killed, w.attached) = (true, false);
        Ok(())
    }
    fn start_vm(&mut self) -> Result<(), String> {
        self.w.0.borrow_mut().killed = false;
        Ok(())
    }
}

pub struct FakePhone {
    pub w: Shared,
    pub control: Control,
    pub qmi: BTreeMap<u32, Vec<(u32, u32)>>,
    pub qmi_read: BTreeMap<(u32, u16), BTreeMap<u8, Vec<u8>>>,
    pub dsp: Vec<&'static str>,
    pub recording: Recording,
    pub files: BTreeMap<String, Vec<String>>,
    pub asked: BTreeMap<String, String>,
    pub received: Vec<u8>,
    pub nci: Vec<Vec<u8>>,
}

impl FakePhone {
    pub fn new(w: &Shared) -> Self {
        Self { w: w.clone(), control: Box::new(|_, _, _| Ok("{}".into())), qmi: Default::default(), qmi_read: Default::default(), dsp: vec![],
               recording: Default::default(), files: Default::default(), asked: Default::default(), received: vec![], nci: vec![] }
    }
}

impl Phone for FakePhone {
    fn control(&mut self, socket: &str, msg: &str) -> Result<String, String> {
        (self.control)(socket, msg, &mut self.w.0.borrow_mut())
    }
    fn open(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn send(&mut self, b: &[u8]) -> Result<(), String> {
        self.w.0.borrow_mut().v.insert("sent".into(), json!(String::from_utf8_lossy(b)));
        Ok(())
    }
    fn receive(&mut self, ms: u64) -> Result<Vec<u8>, String> {
        self.w.0.borrow_mut().now += ms;
        Ok(self.received.clone())
    }
    fn close(&mut self) {
        self.w.0.borrow_mut().v.insert("sent".into(), json!("closed"));
    }
    fn qmi(&mut self, service: u32) -> Result<Vec<(u32, u32)>, String> {
        Ok(self.qmi.get(&service).cloned().unwrap_or_default())
    }
    fn qmi_read(&mut self, service: u32, msg: u16) -> Result<BTreeMap<u8, Vec<u8>>, String> {
        self.qmi_read.get(&(service, msg)).cloned().ok_or("no answer".into())
    }
    fn nci(&mut self, _: &[u8], _: u64) -> Result<Vec<Vec<u8>>, String> {
        Ok(self.nci.clone())
    }
    fn dsp_has(&mut self, t: &str) -> Result<bool, String> {
        Ok(self.dsp.contains(&t))
    }
    fn record(&mut self, _: &[&str], _: f32) -> Result<(), String> {
        Ok(())
    }
    fn record_stop(&mut self) -> Result<Recording, String> {
        Ok(self.recording.clone())
    }
    fn list(&self, dir: &str) -> Vec<String> {
        self.files.get(dir).cloned().unwrap_or_default()
    }
    fn sleep(&mut self, ms: u64) {
        self.w.0.borrow_mut().now += ms;
    }
    fn utc_ms(&self) -> i64 {
        0
    }
    fn asked(&self, name: &str) -> Option<String> {
        self.asked.get(name).cloned()
    }
    fn random(&mut self, max: u32) -> u32 {
        4321 % max
    }
}

#[track_caller]
pub fn passes(o: Outcome) -> String {
    match o {
        Outcome::Pass { evidence } => evidence,
        o => panic!("should pass: {o:?}"),
    }
}

/// It fails, and says `about`.
#[track_caller]
pub fn fails(o: Outcome, about: &str) {
    match o {
        Outcome::Fail { what, .. } if what.contains(about) => {}
        o => panic!("should fail about {about:?}: {o:?}"),
    }
}
