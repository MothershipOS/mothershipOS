//! The panel's brightness follows the display: while a VM holds it, the VM's own brightness, else mothershipOS's
//! (the Phone page's Display setting, saved in /etc/mothership/display.json). This is the one place that decides the
//! level; the fades around it (screen on/off, boot) keep or restore what it set.
//!
//! A VM's brightness comes from its lights HAL's backlight, in Cuttlefish's lights protocol: the guest listens on
//! vsock port 6900, the host connects (its vsock CID) and reads updates, each a 4-byte little-endian length and
//! JSON `{"event": "VIRTUAL_DEVICE_LIGHTS_UPDATE", "lights": [{"id", "color", "light_type"}]}` (light_type 0 =
//! backlight; its brightness: colour 0x01000000 | level = 16 bits (PixelOS's framework patch), else the colour's
//! low byte, 0..255; written at the panel's full resolution). The guest queues updates while no host is
//! connected and sends them on connect, so the newest one arrives late too. Brightness 0 (Android's screen off) is
//! ignored: the panel's power is mship.display-power's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mship_core::backlight;
use mship_host::power as hpower;
use mship_host::util::{Error, Result};

const LIGHTS_PORT: u32 = 6900;
const BACKLIGHT: u64 = 0;

const HOST: &str = "host";

/// Whom the panel follows and what it was told.
#[derive(Debug)]
struct Panel {
    /// the display's holder: "host" or a VM directory's name
    holder: String,
    /// VM -> its backlight (0..65535 of the range), as last reported
    vm: HashMap<String, u32>,
    /// for whom the panel was last set, and to what raw level; None: mothershipd just started
    set: Option<(String, u64)>,
    /// the last write failed
    error: Option<String>,
}

impl Panel {
    fn new() -> Self {
        Self { holder: HOST.into(), vm: HashMap::new(), set: None, error: None }
    }

    /// The raw level to write now, if one is due. `own`: mothershipOS's.
    fn due(&self, own: u64, max: u64) -> Option<u64> {
        let (who, at) = self.set.as_ref()?;
        match self.vm.get(&self.holder) {
            Some(l) => {
                let l = ((*l as u64 * max + 32767) / 65535).max(1);
                (*who != self.holder || *at != l).then_some(l)
            }
            // mothershipOS (its own changes: set_host), or a VM that hasn't said: once, when it takes over
            None => (*who != self.holder).then_some(own),
        }
    }
}

pub struct Brightness {
    panel: Mutex<Panel>,
    /// the running VMs (their connections run while they do)
    running: Mutex<HashSet<String>>,
    /// VMs with a connection thread
    conns: Mutex<HashSet<String>>,
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Brightness {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { panel: Mutex::new(Panel::new()), running: Mutex::default(), conns: Mutex::default() })
    }

    /// The handover changed: the panel follows the display's holder.
    pub fn follow(&self, holders: &BTreeMap<String, String>) {
        let mut p = self.panel.lock().unwrap();
        p.holder = holders.get("display").map_or(HOST, |h| base(h)).into();
        if p.set.is_none() {
            // mothershipd just started: whoever has the panel has its level on it (or the boot splash is fading in)
            p.set = Some((p.holder.clone(), backlight::get()));
        }
        Self::apply(&mut p);
    }

    /// mothershipOS's own brightness: saved, and on the panel while mothershipOS has it.
    pub fn set_host(&self, percent: u32) -> Result<u32> {
        let percent = percent.clamp(1, 100);
        let mut p = self.panel.lock().unwrap();
        hpower::save_brightness(percent)?;
        if p.holder == HOST {
            Self::write(&mut p, backlight::saved());
            if let Some(e) = &p.error {
                return Err(Error(e.clone()));
            }
        }
        Ok(percent)
    }

    /// What is wrong with the brightness of `vm`, which has the display: the panel isn't where the VM wants it.
    pub fn trouble(&self, vm: &str) -> Option<String> {
        let p = self.panel.lock().unwrap();
        if p.error.is_some() {
            return p.error.clone();
        }
        let (Some((who, want)), true) = (&p.set, p.holder == vm) else { return None };
        let (now, max) = (backlight::get(), backlight::max());
        let pct = |l: u64| l * 100 / max;
        (who == vm && p.vm.contains_key(vm) && now != *want).then(|| format!("the panel's brightness is at {} %, the VM set {} %", pct(now), pct(*want)))
    }

    /// Every tick: a connection to each running VM's lights.
    pub fn tick(self: &Arc<Self>, running: Vec<String>) {
        let set: HashSet<String> = running.into_iter().collect();
        self.panel.lock().unwrap().vm.retain(|d, _| set.contains(d));
        *self.running.lock().unwrap() = set.clone();
        for d in set {
            let Some(cid) = mship_core::vmnet::cid(&d) else { continue };
            if self.conns.lock().unwrap().insert(d.clone()) {
                let me = self.clone();
                std::thread::Builder::new().name(format!("lights-{d}")).spawn(move || me.session(d, cid)).ok();
            }
        }
    }

    /// One VM's lights while it runs (reconnecting: the guest's server starts some time after the VM).
    fn session(self: Arc<Self>, d: String, cid: u32) {
        while self.running.lock().unwrap().contains(&d) {
            if let Ok(mut s) = vsock::VsockStream::connect_with_cid_port(cid, LIGHTS_PORT) {
                println!("brightness: {d}: lights connected");
                loop {
                    let mut len = [0u8; 4];
                    if s.read_exact(&mut len).is_err() {
                        break;
                    }
                    let n = u32::from_le_bytes(len) as usize;
                    if n > 1 << 16 {
                        break;
                    }
                    let mut buf = vec![0u8; n];
                    if s.read_exact(&mut buf).is_err() {
                        break;
                    }
                    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&buf) else { continue };
                    for l in v["lights"].as_array().into_iter().flatten() {
                        if l["light_type"].as_u64() != Some(BACKLIGHT) {
                            continue;
                        }
                        let c = l["color"].as_u64().unwrap_or(0);
                        let level = if c >> 24 == 0x01 { c & 0xffff } else { (c & 0xff) * 65535 / 255 };
                        if level == 0 {
                            continue;
                        }
                        let mut p = self.panel.lock().unwrap();
                        p.vm.insert(d.clone(), level as u32);
                        Self::apply(&mut p);
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        self.conns.lock().unwrap().remove(&d);
    }

    /// Write the panel's brightness for whom it follows now (only when that changed).
    fn apply(p: &mut Panel) {
        if let Some(level) = p.due(backlight::saved(), backlight::max()) {
            Self::write(p, level);
        }
    }

    fn write(p: &mut Panel, level: u64) {
        let r = backlight::set(level).map_err(|e| format!("the panel's brightness can't be set: {e}"));
        if let Err(e) = &r
            && p.error.as_ref() != Some(e)
        {
            println!("brightness: {e}");
        }
        p.error = r.err();
        p.set = Some((p.holder.clone(), level));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: u64 = 4095;
    const OWN: u64 = 2047;

    /// Follow `holder`: what is written for it.
    fn give(p: &mut Panel, holder: &str) -> Option<u64> {
        p.holder = holder.into();
        let due = p.due(OWN, MAX);
        if let Some(l) = due {
            p.set = Some((holder.into(), l));
        }
        due
    }

    #[test]
    fn the_holders_level_over_the_whole_range() {
        let mut p = Panel::new();
        assert_eq!(p.due(OWN, MAX), None);
        p.set = Some((HOST.into(), 0)); // the boot splash is fading in
        assert_eq!(give(&mut p, HOST), None);
        for (l, raw) in [(1, 1), (0x0ccd, 205), (0xe4d4, 3660), (0xffff, MAX)] {
            p.vm.insert("a".into(), l);
            assert_eq!(give(&mut p, "a"), Some(raw), "{l:#x}");
            assert_eq!(give(&mut p, "a"), None); // once
        }
        assert_eq!(give(&mut p, HOST), Some(OWN));
        assert_eq!(give(&mut p, "a"), Some(MAX)); // and the VM's again
        assert_eq!(give(&mut p, "b"), Some(OWN)); // one that says nothing doesn't get the last VM's
    }

    #[test]
    fn a_restarted_mothershipd_leaves_the_panel_until_the_vm_says_more() {
        let mut p = Panel { holder: "a".into(), set: Some(("a".into(), 3661)), ..Panel::new() };
        assert_eq!(p.due(OWN, MAX), None);
        p.vm.insert("a".into(), 0x0ccd);
        assert_eq!(p.due(OWN, MAX), Some(205));
        assert_eq!(give(&mut p, HOST), Some(OWN)); // the saved one, not what the panel had
    }
}
