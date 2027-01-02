//! The way home: holding the home key (device.json home_key, default KEY_SEARCH: the nio's assist key) for 3 s switches
//! the panel between mothershipOS and the VM: a VM shown -> its screen hardware back to mothershipOS; mothershipOS
//! shown -> lent to the running VM (inside a page or a terminal: back to the home screen first). A short press does nothing.
//! A phone without a spare key: volume up and volume down held together for 1 s (mship-inputd keeps the pair from the VM).
//!
//! The keys are read here, not grabbed (the home screen leaves them alone; grabbing their devices would also take the volume
//! keys from the VMs' input bridges), whoever has the screen.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mship_core::hold::Hold;

use crate::handover::Handover;
use crate::hub::Hub;
use crate::keys;

const EV_KEY: u16 = 1;

fn home(handover: &Handover, hub: &Hub) {
    let host = handover.holders().get("display").is_none_or(|h| h == "host");
    // a page or a terminal lies over the home screen: it goes back to that first
    if host && handover.display().state().is_some_and(|s| s.inside) {
        return keys::say(hub, keys::HOME);
    }
    handover.toggle();
}

/// The devices with these keys, open; None while one of the keys is missing.
fn open(keys: &[u16]) -> Option<Vec<File>> {
    let devs: Vec<_> = mship_core::device::inputs().into_iter().filter(|i| i.is_keys() && keys.iter().any(|k| i.has_key(*k))).collect();
    if !keys.iter().all(|k| devs.iter().any(|d| d.has_key(*k))) {
        return None;
    }
    devs.iter().map(|d| File::open(&d.node).ok()).collect()
}

/// One open of the devices: until one goes away (its driver rebound).
fn watch(mut files: Vec<File>, keys: &[u16], handover: &Handover, hub: &Hub) {
    let mut hold = Hold::new(keys.to_vec(), Duration::from_secs(mship_core::device::home_hold_s()));
    let mut ev = [0u8; 24]; // struct input_event (64-bit): timeval, type u16, code u16, value i32
    loop {
        // rounded up: not woken just before it is due
        let wait = hold.left(Instant::now()).map_or(-1, |l| l.as_millis() as i32 + 1);
        let mut p: Vec<libc::pollfd> = files.iter().map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, wait) };
        for (f, p) in files.iter_mut().zip(&p) {
            if p.revents == 0 {
                continue;
            }
            if f.read_exact(&mut ev).is_err() {
                return;
            }
            if u16::from_ne_bytes([ev[16], ev[17]]) == EV_KEY {
                let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                hold.event(Instant::now(), u16::from_ne_bytes([ev[18], ev[19]]), value);
            }
        }
        if hold.fired(Instant::now()) {
            println!("home key held {} s: home", hold.time.as_secs());
            home(handover, hub);
        }
    }
}

pub fn start(handover: Arc<Handover>, hub: Arc<Hub>) {
    std::thread::Builder::new()
        .name("homekey".into())
        .spawn(move || {
            let mut last = vec![];
            loop {
                let keys = mship_core::device::home_keys();
                if let Some(files) = open(&keys) {
                    if keys != last {
                        println!("home key: {}, held {} s", mship_core::device::home_key_name().unwrap_or_default(), mship_core::device::home_hold_s());
                        last = keys.clone();
                    }
                    watch(files, &keys, &handover, &hub);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .unwrap();
}
