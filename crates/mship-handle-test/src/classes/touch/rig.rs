//! What the touch and key scenarios run on: a private mship-inputd fed by stand-in devices, read as crosvm reads it (no
//! VM), or the phone's own nodes with the test guest at the far end. Each scenario is written once.

use std::io::Read;
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mship_core::device;
use serde_json::{Value, json};

use super::evdev::*;
use crate::{Ctx, Outcome};

pub const INPUTD: &str = "crates/mship-inputd/src/main.rs";
/// nothing new for this long: the far end has everything
const QUIET: Duration = Duration::from_millis(150);

pub fn fail(what: impl Into<String>, look_at: &str) -> Outcome {
    Outcome::Fail { what: what.into(), look_at: look_at.into() }
}

pub trait Rig {
    /// the handle's size, pixels
    fn size(&self) -> (i32, i32);
    /// contacts at once, from the handle
    fn fingers(&self) -> usize;
    /// touch frames in panel pixels
    fn touch(&mut self, ev: &[Ev]) -> Result<(), String>;
    /// a key of the phone goes down (1) or up (0)
    fn key(&mut self, code: u16, value: i32) -> Result<(), String>;
    /// the key's device repeats a held key by itself (a port's choice)
    fn repeats(&self, code: u16) -> bool;
    /// a group ("display", "buttons") to the VM / back
    fn lend(&mut self, group: &str, on: bool) -> Result<(), String>;
    /// what the guest's touch device did since the last call; `tracker()` has the contacts
    fn touched(&mut self) -> Result<Vec<Ev>, String>;
    fn tracker(&mut self) -> &mut Tracker;
    /// the guest's key events since the last call
    fn keyed(&mut self) -> Result<Vec<(u16, i32)>, String>;
    /// what the host's other readers of the touchscreen got since the last call (None: can't be told)
    fn host_saw(&mut self) -> Option<Vec<Ev>>;
}

/// The touch handle's size and contacts.
pub fn caps(ctx: &dyn Ctx) -> Result<(i32, i32, usize), Outcome> {
    let Some(h) = ctx.handles("touch").into_iter().next() else {
        return Err(Outcome::NotHere { why: "no touch handle".into() });
    };
    let n = |k: &str| h["caps"][k].as_i64().unwrap_or(0) as i32;
    let (w, hh, c) = (n("width"), n("height"), n("max_contacts"));
    if w < 2 || hh < 2 || c < 1 {
        return Err(fail(format!("{} has caps {}, expected width, height and max_contacts", h["id"], h["caps"]), "crates/mothershipd/src/handles.rs builtins(); mship_core::device::panel()"));
    }
    Ok((w, hh, c as usize))
}

// ---------------------------------------------------------------- the bridge alone

/// Stand-in devices aren't the session's business: libinput and logind leave them alone.
struct Hidden(bool);
const RULE: &str = "/run/udev/rules.d/99-mship-handle-test.rules";

fn udevadm(a: &[&str]) {
    let _ = Command::new("udevadm").args(a).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

impl Hidden {
    fn new() -> Self {
        if !Path::new("/run/udev").exists() {
            return Self(false);
        }
        let _ = std::fs::create_dir_all("/run/udev/rules.d");
        let ok = std::fs::write(RULE, "ATTRS{name}==\"mship-test-*\", ENV{LIBINPUT_IGNORE_DEVICE}=\"1\", ENV{ID_INPUT}=\"\", TAG-=\"power-switch\"\n").is_ok();
        udevadm(&["control", "--reload"]);
        Self(ok)
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        if self.0 {
            let _ = std::fs::remove_file(RULE);
            udevadm(&["control", "--reload"]);
        }
    }
}

/// The bridge's process and its directory, both gone when dropped.
struct Running {
    dir: PathBuf,
    child: Option<Child>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub struct Bridge {
    size: (i32, i32),
    fingers: usize,
    run: Running,
    ctl: UnixDatagram,
    conn: [UnixStream; 2],
    touch: Option<Node>,
    keys: Node,
    power: Node,
    screen: Option<Virtual>,
    _keys: [Virtual; 2],
    tracker: Tracker,
    /// the display is lent
    display: bool,
    /// the keys the guest's kernel has down: it drops a press or release that changes nothing
    pressed: std::collections::BTreeSet<u16>,
    _hidden: Hidden,
}

fn touchscreen(name: &str, w: i32, h: i32, fingers: usize) -> Result<Virtual, String> {
    Virtual::new(name, &[BTN_TOUCH], &[(ABS_X, w - 1), (ABS_Y, h - 1), (SLOT, fingers as i32 - 1), (POS_X, w - 1), (POS_Y, h - 1), (TOOL, 2), (TRACKING, 65535)], true)
}

impl Bridge {
    pub fn new(w: i32, h: i32, fingers: usize) -> Result<Self, String> {
        let bin = std::env::var("MSHIP_INPUTD").unwrap_or_else(|_| "/usr/local/bin/mship-inputd".into());
        let hidden = Hidden::new();
        let me = std::process::id();
        let screen = touchscreen(&format!("mship-test-touch-{me}"), w, h, fingers)?;
        // the phone's home key too, if it has one: it must stay here
        let mut codes = vec![device::KEY_VOLUMEUP, device::KEY_VOLUMEDOWN];
        codes.extend(device::home_keys().into_iter().filter(|k| !codes.contains(k)).collect::<Vec<_>>());
        let keys = Virtual::new(&format!("mship-test-keys-{me}"), &codes, &[], false)?;
        let power = Virtual::new(&format!("mship-test-power-{me}"), &[device::KEY_POWER, device::KEY_WAKEUP], &[], false)?;
        let dir = PathBuf::from(format!("/run/mship-handle-test-{me}"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut run = Running { dir: dir.clone(), child: None };
        let child = Command::new(&bin).arg(&dir).args([&screen.node, &keys.node, &power.node]).stdout(Stdio::null()).spawn().map_err(|e| format!("{bin}: {e}"))?;
        run.child = Some(child);
        let ctl = UnixDatagram::unbound().map_err(|e| e.to_string())?;
        let connect = |n: &str| {
            let t = Instant::now();
            loop {
                match UnixStream::connect(dir.join(n)) {
                    Ok(s) => return s.set_nonblocking(true).map(|_| s).map_err(|e| e.to_string()),
                    Err(e) if t.elapsed() > Duration::from_secs(3) => return Err(format!("mship-inputd's {n}: {e}")),
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        };
        let conn = [connect("touch.sock")?, connect("keys.sock")?];
        // the control socket comes last
        let t = Instant::now();
        while ctl.connect(dir.join("input.ctl")).is_err() {
            if t.elapsed() > Duration::from_secs(3) {
                return Err("mship-inputd has no input.ctl".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(Self { size: (w, h), fingers, run, ctl, conn, touch: Some(Node::open(&screen.node)?), keys: Node::open(&keys.node)?, power: Node::open(&power.node)?,
                  screen: Some(screen), _keys: [keys, power], tracker: Tracker::default(), display: false, pressed: Default::default(), _hidden: hidden })
    }

    /// What the VM's launcher writes when the guest asks for its wake gestures.
    pub fn gesture(&self, on: bool) -> Result<(), String> {
        mship_core::gesture::save(&self.run.dir, on).map_err(|e| e.to_string())
    }

    fn wire(&mut self, i: usize) -> Vec<Ev> {
        let (mut raw, mut last) = (vec![], Instant::now());
        while last.elapsed() < QUIET {
            let mut b = [0u8; 4096];
            match self.conn[i].read(&mut b) {
                Ok(n) if n > 0 => {
                    raw.extend_from_slice(&b[..n]);
                    last = Instant::now();
                }
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        // virtio_input_event: le16 type, le16 code, le32 value
        raw.chunks_exact(8).map(|e| (u16::from_le_bytes([e[0], e[1]]), u16::from_le_bytes([e[2], e[3]]), i32::from_le_bytes([e[4], e[5], e[6], e[7]]))).collect()
    }

    /// The touchscreen's driver is rebound: its node goes away and comes back.
    pub fn rebind(&mut self) -> Result<(), String> {
        let name = self.screen.take().map(|s| s.name.clone()).unwrap_or_default();
        self.touch = None;
        std::thread::sleep(Duration::from_millis(300));
        let s = touchscreen(&name, self.size.0, self.size.1, self.fingers)?;
        let n = Node::open(&s.node)?;
        if self.display && !n.wait_taken(true, Duration::from_secs(3)) {
            return Err("3 s after the touchscreen came back it is not grabbed for the VM".into());
        }
        (self.screen, self.touch) = (Some(s), Some(n));
        Ok(())
    }

    /// The VM is killed and a new crosvm connects.
    pub fn reconnect(&mut self) -> Result<(), String> {
        for (i, n) in ["touch.sock", "keys.sock"].iter().enumerate() {
            let _ = self.conn[i].shutdown(std::net::Shutdown::Both);
            let s = UnixStream::connect(self.run.dir.join(n)).map_err(|e| format!("{n}: {e}"))?;
            s.set_nonblocking(true).map_err(|e| e.to_string())?;
            self.conn[i] = s;
        }
        self.tracker = Tracker::default();
        Ok(())
    }
}

impl Rig for Bridge {
    fn size(&self) -> (i32, i32) {
        self.size
    }
    fn fingers(&self) -> usize {
        self.fingers
    }
    fn touch(&mut self, ev: &[Ev]) -> Result<(), String> {
        self.touch.as_mut().ok_or("no touchscreen")?.inject(ev)
    }
    fn key(&mut self, code: u16, value: i32) -> Result<(), String> {
        let n = if code == device::KEY_POWER || code == device::KEY_WAKEUP { &mut self.power } else { &mut self.keys };
        n.inject(&[(EV_KEY, code, value), SYN])
    }
    fn repeats(&self, _: u16) -> bool {
        true // the bridge must be right for every port
    }
    fn lend(&mut self, group: &str, on: bool) -> Result<(), String> {
        std::thread::sleep(Duration::from_millis(50)); // what was pressed before is read before
        self.ctl.send(format!("{group} {}", if on { "on" } else { "off" }).as_bytes()).map_err(|e| format!("input.ctl: {e}"))?;
        if group == "display" {
            self.display = on;
            let t = self.touch.as_ref().ok_or("no touchscreen")?;
            if !t.wait_taken(on, Duration::from_secs(2)) {
                return Err(format!("2 s after \"display {}\" the touchscreen is {}grabbed", if on { "on" } else { "off" }, if on { "not " } else { "still " }));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
        Ok(())
    }
    fn touched(&mut self) -> Result<Vec<Ev>, String> {
        let e = self.wire(0);
        self.tracker.feed(&e);
        Ok(e)
    }
    fn tracker(&mut self) -> &mut Tracker {
        &mut self.tracker
    }
    fn keyed(&mut self) -> Result<Vec<(u16, i32)>, String> {
        let e = self.wire(1);
        let p = &mut self.pressed;
        Ok(e.into_iter()
            .filter(|e| e.0 == EV_KEY && match e.2 {
                0 => p.remove(&e.1),
                1 => p.insert(e.1),
                _ => true,
            })
            .map(|e| (e.1, e.2))
            .collect())
    }
    fn host_saw(&mut self) -> Option<Vec<Ev>> {
        self.touch.as_mut().map(Node::read)
    }
}

/// Run a scenario on the bridge alone.
pub fn on_bridge(ctx: &mut dyn Ctx, f: fn(&mut Bridge) -> Result<Outcome, String>) -> Outcome {
    let (w, h, n) = match caps(ctx) {
        Ok(c) => c,
        Err(o) => return o,
    };
    if !Path::new("/dev/uinput").exists() {
        return Outcome::NotHere { why: "no /dev/uinput in this kernel (CONFIG_INPUT_UINPUT): the bridge can't be tried without a VM".into() };
    }
    Bridge::new(w, h, n).and_then(|mut b| f(&mut b)).unwrap_or_else(|e| fail(e, INPUTD))
}

// ---------------------------------------------------------------- the phone and the test guest

pub struct Phone<'a> {
    ctx: &'a mut dyn Ctx,
    size: (i32, i32),
    fingers: usize,
    touch: Option<Node>,
    /// the devices the launcher gives the VM's bridge (power key and wake gesture, volume keys), then the others
    keys: Vec<(device::Input, Node)>,
    tracker: Tracker,
    lent: Vec<String>,
    down: Vec<u16>,
}

fn events(v: &Value) -> Vec<Ev> {
    v["events"].as_array().into_iter().flatten().filter_map(|e| Some((e[0].as_u64()? as u16, e[1].as_u64()? as u16, e[2].as_i64()? as i32))).collect()
}

impl<'a> Phone<'a> {
    /// Who holds a group, by mothershipd: "host" or the VM.
    pub fn holder(&mut self, group: &str) -> Result<String, String> {
        self.ctx.holder(group)
    }

    /// How far a group got, by mothershipd.
    pub fn state(&mut self, group: &str) -> Result<mship_core::handle::Report, String> {
        self.ctx.state(group)
    }

    /// The test VM's platform, by its manifest.
    pub fn platform(&self) -> String {
        let m = std::fs::read_to_string(self.ctx.vm().dir.join("vm.json")).unwrap_or_default();
        serde_json::from_str::<Value>(&m).ok().and_then(|m| Some(m["platform"]["id"].as_str()?.to_string())).unwrap_or_default()
    }

    /// Ask the test guest something.
    pub fn guest(&mut self, command: &str, args: Value) -> Result<Value, String> {
        self.ctx.guest(command, args)
    }

    pub fn new(ctx: &'a mut dyn Ctx, size: (i32, i32), fingers: usize) -> Result<Self, String> {
        let touch = device::touchscreen().map(|t| Node::open(&t.node)).transpose()?;
        let mut keys = vec![];
        let bridged = device::power_keys().into_iter().chain(device::volume_keys());
        for i in bridged.chain(device::inputs().into_iter().filter(|i| i.is_keys())) {
            if let Ok(n) = Node::open(&i.node) {
                keys.push((i, n));
            }
        }
        // awake, as an OS is that people type into: a guest without a picture gets a power key press 2 s after it is
        // shown (mothershipd's wake_shown), in the middle of the keys a case presses
        crate::classes::display::first_picture(ctx).map_err(|o| match o {
            crate::Outcome::Fail { what, .. } => format!("the guest shows no picture: {what}"),
            o => format!("the guest shows no picture: {o:?}"),
        })?;
        let st = ctx.guest("touch.start", json!({}))?;
        ctx.guest("keys.start", json!({}))?;
        let pos: Vec<(i32, i32)> = st["slots"].as_array().into_iter().flatten().map(|s| (s[0].as_i64().unwrap_or(0) as i32, s[1].as_i64().unwrap_or(0) as i32)).collect();
        let tracker = Tracker::at(st["slot"].as_u64().unwrap_or(0) as usize, &pos);
        Ok(Self { ctx, size, fingers, touch, keys, tracker, lent: vec![], down: vec![] })
    }
}

/// Panel pixels in the touchscreen's own units.
pub fn to_raw(px: i32, size: i32, range: (i32, i32)) -> i32 {
    range.0 + (px as i64 * (range.1 - range.0 + 1) as i64 / size as i64) as i32
}

impl Drop for Phone<'_> {
    /// Nothing stays pressed and nothing stays lent.
    fn drop(&mut self) {
        for k in std::mem::take(&mut self.down) {
            let _ = self.key(k, 0);
        }
        for s in 0..self.fingers {
            let _ = self.touch(&[(EV_ABS, SLOT, s as i32), (EV_ABS, TRACKING, -1)]);
        }
        let _ = self.touch(&[(EV_ABS, SLOT, 0), (EV_KEY, BTN_TOUCH, 0), SYN]);
        for g in std::mem::take(&mut self.lent) {
            let _ = self.ctx.detach(&g);
        }
    }
}

impl Rig for Phone<'_> {
    fn size(&self) -> (i32, i32) {
        self.size
    }
    fn fingers(&self) -> usize {
        self.fingers
    }
    fn touch(&mut self, ev: &[Ev]) -> Result<(), String> {
        let t = self.touch.as_mut().ok_or("no touchscreen found (mship_core::device::touchscreen)")?;
        let (rx, ry) = (t.range(POS_X).unwrap_or((0, self.size.0 - 1)), t.range(POS_Y).unwrap_or((0, self.size.1 - 1)));
        let raw: Vec<Ev> = ev.iter().map(|&(ty, c, v)| match c {
            POS_X if ty == EV_ABS => (ty, c, to_raw(v, self.size.0, rx)),
            POS_Y if ty == EV_ABS => (ty, c, to_raw(v, self.size.1, ry)),
            _ => (ty, c, v),
        }).collect();
        t.inject(&raw)
    }
    fn key(&mut self, code: u16, value: i32) -> Result<(), String> {
        let (_, n) = self.keys.iter_mut().find(|(i, _)| i.has_key(code)).ok_or(format!("no device with key {code}"))?;
        // on the host the power key switches the screen off
        if code == device::KEY_POWER && value == 1 && !n.taken() {
            return Err(format!("the display is lent, but the power key ({}) is not grabbed for the VM: not pressed", n.path));
        }
        n.inject(&[(EV_KEY, code, value), SYN])?;
        self.down.retain(|k| *k != code);
        if value == 1 {
            self.down.push(code);
        }
        Ok(())
    }
    fn repeats(&self, code: u16) -> bool {
        self.keys.iter().find(|(i, _)| i.has_key(code)).is_some_and(|(_, n)| n.repeats())
    }
    fn lend(&mut self, group: &str, on: bool) -> Result<(), String> {
        self.lent.retain(|g| g != group);
        std::thread::sleep(Duration::from_millis(50)); // what was pressed before is read before
        if on {
            self.lent.push(group.into());
            self.ctx.attach(group)?;
        } else {
            self.ctx.detach(group)?;
        }
        if let Some(t) = self.touch.as_ref().filter(|_| group == "display")
            && !t.wait_taken(on, Duration::from_secs(3))
        {
            return Err(format!("3 s after the display was {} the touchscreen ({}) is {}grabbed", if on { "lent" } else { "taken back" }, t.path, if on { "not " } else { "still " }));
        }
        std::thread::sleep(Duration::from_millis(100));
        Ok(())
    }
    fn touched(&mut self) -> Result<Vec<Ev>, String> {
        let e = events(&self.ctx.guest("touch.take", json!({"quiet_ms": QUIET.as_millis() as u64}))?);
        self.tracker.feed(&e);
        Ok(e)
    }
    fn tracker(&mut self) -> &mut Tracker {
        &mut self.tracker
    }
    fn keyed(&mut self) -> Result<Vec<(u16, i32)>, String> {
        let v = self.ctx.guest("keys.take", json!({"quiet_ms": QUIET.as_millis() as u64}))?;
        Ok(events(&v).into_iter().filter(|e| e.0 == EV_KEY).map(|e| (e.1, e.2)).collect())
    }
    fn host_saw(&mut self) -> Option<Vec<Ev>> {
        self.touch.as_mut().map(Node::read)
    }
}

/// Run a scenario from the phone's own nodes to the test guest.
pub fn on_phone(ctx: &mut dyn Ctx, f: fn(&mut Phone) -> Result<Outcome, String>) -> Outcome {
    let (w, h, n) = match caps(ctx) {
        Ok(c) => c,
        Err(o) => return o,
    };
    Phone::new(ctx, (w, h), n).and_then(|mut p| f(&mut p)).unwrap_or_else(|e| fail(e, "the test guest, the handover (crates/mothershipd/src/handover.rs), <vm dir>/inputd log"))
}
