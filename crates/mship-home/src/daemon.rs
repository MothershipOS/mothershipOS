//! mothershipd as the UI sees it: requests go out without waiting, answers and the state of topics come back as
//! [`Incoming`], read once per turn of the event loop.

use std::os::fd::BorrowedFd;
use std::sync::Arc;

use mship_core::api::{Op, Topic};
use serde_json::Value;

use crate::gauge::Gauges;
use crate::sample::{Reading, Want};

/// Which request an answer belongs to.
pub type Ticket = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// a topic's state: on every change, and once after connecting
    Topic(Topic, Value),
    /// the answer to a request
    Answer(Ticket, Result<Value, String>),
    Connected,
    /// mothershipd went away: every topic is unknown again, open requests have been answered with an error
    Lost,
}

pub trait Daemon {
    fn request(&mut self, op: Op) -> Ticket;

    /// What came since the last call. `now`: the program's clock (seconds).
    fn poll(&mut self, now: f64) -> Vec<Incoming>;

    /// Readable when [`Daemon::poll`] has something.
    fn fd(&self) -> Option<BorrowedFd<'_>>;

    /// When to poll although the fd says nothing (the simulation's next event).
    fn due(&self) -> Option<f64>;

    /// Nobody sees the screen (a VM has it, or it is off), or somebody does again: the topics mothershipd has to read
    /// again and again for us are only subscribed while someone looks.
    fn seen(&mut self, seen: bool);

    /// A VM's vm.json, for what it has a place for (Null: none, or broken).
    fn manifest(&self, vm: &str) -> Value {
        let text = std::fs::read_to_string(std::path::Path::new(crate::model::VMS).join(vm).join("vm.json"));
        text.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// What the phone itself says, beside mothershipd ([`crate::sample`]). None: there is no phone to read.
    fn sample(&mut self, _want: Want) -> Option<Reading> {
        None
    }

    /// What is to be measured from now on, and whether one of its graphs is seen or only the page; None: nothing. `now`: the
    /// program's clock. Said when it changes.
    fn gauge(&mut self, _what: Option<(&Arc<Gauges>, bool)>, _now: f64) {}
}
