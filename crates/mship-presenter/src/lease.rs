//! The display from mship-screen: asked for as soon as the VM's handles name one, got when mothershipd says it is the VM's turn.

use std::os::fd::AsFd;

use mship_screen::client::{Borrower, Event};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction};

use crate::{State, log};

pub struct Lease {
    pub screen: Borrower,
    /// the connection the loop listens to
    heard: Option<u32>,
    /// it came dark, so we switched the VM's screen off; not for longer than that lease (mothershipd's SIGUSR1 stays its own)
    dark: bool,
}

impl Lease {
    pub fn new(vm: &str) -> Lease {
        Lease { screen: Borrower::new(vm), heard: None, dark: false }
    }
}

/// What mship-screen said, and a connection to it that the loop listens to.
pub fn follow(st: &mut State) {
    for e in st.lease.screen.events() {
        match e {
            Event::Lease { fd, on } => {
                // the power key came before us: nothing is lit until it is pressed again, or the VM's turn comes anew
                if std::mem::replace(&mut st.lease.dark, !on) || !on {
                    st.host_off(!on);
                }
                st.lease_granted(fd);
            }
            Event::Gone => st.lease_finished(),
            Event::Shot => st.lease.screen.picture(Err("a VM's screen is the VM's".into())),
            Event::Power(on) => {
                st.lease.dark = !on;
                st.host_off(!on);
            }
            // a VM's panel is switched by its own power key and its guest
            Event::Kept { .. } => {}
        }
    }
    let link = st.lease.screen.link();
    if link == st.lease.heard {
        return;
    }
    st.lease.heard = None;
    let Some(fd) = st.lease.screen.fd().and_then(|f| f.as_fd().try_clone_to_owned().ok()) else { return };
    let r = st.lh.insert_source(Generic::new(fd, Interest::READ, Mode::Level), move |_, _, st: &mut State| {
        if st.lease.screen.link() == link {
            follow(st);
        }
        Ok(if st.lease.screen.link() == link { PostAction::Continue } else { PostAction::Remove })
    });
    match r {
        Ok(_) => st.lease.heard = link,
        Err(e) => log(format!("mship-screen: {e}")),
    }
}
