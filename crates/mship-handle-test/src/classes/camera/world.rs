//! A simulated phone with cameras and a guest, with faults to inject: every case must go red on its fault.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    Healthy,
    NoFrames,
    Black,
    /// the camera at this place sees no light: black at the most it can expose
    Covered(usize),
    /// no light either, but the noise shows once the exposure has risen
    Dim,
    Grey,
    Frozen,
    Leans,
    /// each frame's lines are shifted by another amount
    OutOfStep,
    HalfRate,
    /// the first dozen frames come faster, then the rate is right
    QuickStart,
    WrongCamera,
    StaysOn,
    SwappedColours,
    /// the mode is ignored: the picture stays 1280 wide
    IgnoresSize,
    FocusSilent,
    /// the last picture stays when the cameras are taken
    NoBlack,
    ManyBlack,
    GoesOn,
    AlwaysOpen,
    NotRunning,
    StreamEnds,
    OneMissing,
    WrongSide,
    FewerModes,
    KeepsLent,
    NoCameras,
}
use Fault::*;

struct Stream {
    cam: usize,
    args: Value,
    start: u64,
    stop: Option<u64>,
}

struct World {
    fault: Fault,
    now: u64,
    lent: Vec<(u64, Option<u64>)>,
    streams: Vec<Stream>,
    handle: Value,
}

const NAMES: [&str; 3] = ["back", "back 2", "front"];
const MODES: [&str; 4] = ["1280x720@30", "1080x1440@30", "1920x1080@30", "4608x3464@15"];

impl World {
    fn new(fault: Fault) -> Self {
        let caps: Vec<Value> = NAMES.iter().map(|n| json!({"name": n, "facing": n.split(' ').next(), "width": 1280, "height": 720})).collect();
        World { fault, now: 1000, lent: vec![], streams: vec![], handle: json!({"id": "camera:all", "present": true, "caps": {"cameras": caps}}) }
    }

    fn held(&self) -> bool {
        self.lent.last().is_some_and(|l| l.1.is_none())
    }

    fn running(&self) -> Vec<usize> {
        self.streams.iter().filter(|s| self.held() && (s.stop.is_none() || self.fault == StaysOn))
            .map(|s| if self.fault == WrongCamera { (s.cam + 1) % 3 } else { s.cam }).collect()
    }

    /// One frame's figures as the guest gives them.
    fn frame(&self, s: &Stream, t: f64, black: bool, n: usize) -> Value {
        let xr = s.args["fourcc"] == "XR24";
        let dark = black || self.fault == Black || self.fault == Covered(s.cam) || self.fault == Dim && n < 60;
        let floor = if xr { 0 } else { 16 };
        let (min, max) = if dark { (floor, floor) } else if self.fault == Grey { (90, 90) } else { (20, 230) };
        let rgb = if xr && self.fault == SwappedColours { [60.0, 90.0, 120.0] } else { [120.0, 90.0, 60.0] };
        let mut v = json!({"seq": n, "ts": t, "bytes": 1000, "min": min, "max": max, "mean": if dark { floor } else { 90 }, "rgb": rgb,
            "hash": if self.fault == Frozen || dark { 0 } else { n }, "after_ms": (t as u64).saturating_sub(s.start), "skew": match self.fault { Leans => -8, OutOfStep => [12, -4, 0, 20, -28][n % 5], _ => 0 }});
        if !xr {
            v["u"] = json!(128.0);
            v["v"] = json!(128.0);
        }
        v
    }

    fn frames(&self, s: &Stream) -> Vec<Value> {
        let end = s.stop.unwrap_or(self.now);
        let step = 1000.0 / (s.args["fps"].as_f64().unwrap_or(30.0) * if self.fault == HalfRate { 0.5 } else { 1.0 });
        let mut out: Vec<Value> = vec![];
        if self.fault == NoFrames {
            return out;
        }
        let always = vec![(0, None)];
        for (a, b) in if self.fault == AlwaysOpen { &always } else { &self.lent } {
            if self.fault == NotRunning && *a > s.start {
                continue;
            }
            let late = if self.fault == GoesOn { 600 } else { 30 };
            let until = b.map_or(end, |b| (b + late).min(end)) as f64;
            let mut t = (*a).max(s.start) as f64 + 400.0;
            while t < until {
                out.push(self.frame(s, t, false, out.len()));
                t += if self.fault == QuickStart && out.len() < 12 { step * 0.8 } else { step };
            }
            if b.is_some_and(|b| b > s.start && b < end) && self.fault != NoBlack && t < end as f64 {
                for _ in 0..if self.fault == ManyBlack { 5 } else { 1 } {
                    out.push(self.frame(s, t, true, out.len()));
                    t += 1.0;
                }
            }
        }
        out
    }
}

struct Fake(Rc<RefCell<World>>);

impl Ctx for Fake {
    fn handles(&self, _: &str) -> Vec<Value> {
        vec![self.0.borrow().handle.clone()]
    }

    fn guest(&mut self, command: &str, a: Value) -> Result<Value, String> {
        let mut w = self.0.borrow_mut();
        let id = a["id"].as_u64().unwrap_or(0) as usize;
        Ok(match command {
            "camera.list" => NAMES.iter().enumerate().take(if w.fault == OneMissing { 2 } else { 3 }).map(|(i, n)| {
                let modes = if w.fault == FewerModes { &MODES[..2] } else { &MODES[..] };
                let sizes: Vec<Value> = modes.iter().map(|m| mode(m).unwrap()).map(|(w, h, f)| json!({"width": w, "height": h, "fps": [f]})).collect();
                let side = if n.starts_with("front") && w.fault != WrongSide { 0 } else { 1 };
                json!({"node": format!("/dev/video{i}"), "name": format!("{n} camera"), "formats": ["NV12", "XR24"], "sizes": sizes, "now": {"width": 1280, "height": 720},
                       "controls": {"orientation": {"value": side}, "rotation": {"value": 90}, "focus_auto": {"value": 1, "active": i == 0}}})
            }).collect(),
            "camera.start" => {
                let cam = a["node"].as_str().unwrap().trim_start_matches("/dev/video").parse().unwrap();
                let width = if w.fault == IgnoresSize { json!(1280) } else { a["width"].clone() };
                let format = json!({"width": width, "height": a["height"], "fourcc": a["fourcc"], "stride": a["stride"].as_u64().unwrap_or(1280)});
                let start = w.now;
                w.streams.push(Stream { cam, args: a, start, stop: None });
                json!({"id": w.streams.len() - 1, "format": format})
            }
            "camera.frames" => {
                let f = w.frames(&w.streams[id]);
                let from = (a["from"].as_u64().unwrap_or(0) as usize).min(f.len());
                let ended = w.fault == StreamEnds && w.lent.iter().any(|l| l.1.is_some());
                json!({"frames": f[from..], "streams": !ended})
            }
            "camera.control" => json!({"value": if w.fault == FocusSilent { 0 } else { 2 }}),
            "camera.stop" => {
                let now = w.now;
                w.streams[id].stop = Some(now);
                json!({"frames": [], "error": null})
            }
            _ => return Err("not a command".into()),
        })
    }

    fn attach(&mut self, _: &str) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.now += 20;
        let t = w.now;
        w.lent.push((t, None));
        Ok(())
    }

    fn detach(&mut self, _: &str) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.now += 20;
        let t = w.now;
        if let Some(l) = w.lent.last_mut() {
            l.1.get_or_insert(t);
        }
        Ok(())
    }
}

struct FakeRig(Rc<RefCell<World>>);

impl Rig for FakeRig {
    fn sleep(&mut self, ms: u64) {
        self.0.borrow_mut().now += ms;
    }

    fn status(&mut self) -> Result<Value, String> {
        let w = self.0.borrow();
        if w.fault == NoCameras {
            return Ok(json!({"cameras": [], "running": [], "lent": null, "vms": {}}));
        }
        let cams: Vec<Value> = NAMES.iter().enumerate().map(|(i, n)| json!({"name": n, "modes": MODES, "lens": if i == 0 { json!("/dev/x") } else { Value::Null }})).collect();
        let nodes: Vec<Value> = NAMES.iter().enumerate().map(|(i, n)| {
            let m = w.streams.iter().rev().find(|s| s.cam == i && !s.args["width"].is_null())
                .map_or("1280x720@30".into(), |s| format!("{}x{}@{}", s.args["width"], s.args["height"], s.args["fps"]));
            json!({"camera": n, "mode": m, "streaming": false})
        }).collect();
        let most = !matches!(w.fault, Black);
        let light: serde_json::Map<_, _> = w.running().iter()
            .map(|i| (NAMES[*i].to_string(), json!({"exposure": if most { 3000 } else { 600 }, "exposure_max": 3100, "gain": 480, "gain_max": 480}))).collect();
        let lent = if w.fault == KeepsLent || w.held() { json!("handle-test") } else { Value::Null };
        Ok(json!({"cameras": cams, "running": w.running().iter().map(|i| NAMES[*i]).collect::<Vec<_>>(), "lent": lent,
                  "vms": {"handle-test": nodes}, "focus": {"back": {"position": 300}}, "light": light}))
    }

    fn declared(&self) -> Value {
        Value::Null
    }
}

type Run = fn(&mut dyn Ctx, &mut dyn Rig) -> Outcome;

fn run_in(w: World, case: Run) -> Outcome {
    let w = Rc::new(RefCell::new(w));
    case(&mut Fake(w.clone()), &mut FakeRig(w))
}

/// The case passes on a good phone and fails on each fault, with a text that has `word`.
fn red(case: Run, faults: &[(Fault, &str)]) {
    let good = run_in(World::new(Healthy), case);
    assert!(matches!(good, Outcome::Pass { .. }), "{good:?}");
    for (f, word) in faults {
        match run_in(World::new(*f), case) {
            Outcome::Fail { what, .. } => assert!(what.contains(word), "{f:?}: {what}"),
            o => panic!("{f:?}: {o:?}"),
        }
    }
}

const PICTURES: &[(Fault, &str)] = &[(NoFrames, "no frame came"), (Black, "black"), (Grey, "even colour"), (Frozen, "frozen"), (Leans, "(a wrong stride"), (OutOfStep, "out of step"),
    (HalfRate, "frames a second"), (WrongCamera, "the host runs"), (StaysOn, "still runs")];

#[test]
fn pictures() {
    red(first, PICTURES);
    red(turns, PICTURES);
}

#[test]
fn a_covered_camera_is_no_broken_one() {
    let todo = |f, case: Run| match run_in(World::new(f), case) {
        Outcome::Manual { todo } => todo,
        o => panic!("{f:?}: {o:?}"),
    };
    assert!(todo(Covered(0), first).starts_with("The back camera sees no light"));
    let t = todo(Covered(2), turns);
    assert!(t.starts_with("The front camera sees no light") && t.contains("The others work: back 2") && !t.contains("The back"), "{t}");
    // black although it could expose more
    red(first, &[(Black, "it isn't for want of light: exposure at 19 %, gain at 100 %")]);
    assert!(matches!(run_in(World::new(Dim), first), Outcome::Pass { .. }));
    assert!(matches!(dark("x", "", &Value::Null), Outcome::Fail { .. }));
}

#[test]
fn guest_devices() {
    red(devices, &[(OneMissing, "expected 3 cameras"), (WrongSide, "orientation"), (FewerModes, "modes")]);
}

#[test]
fn sizes_and_formats() {
    red(modes, &[(SwappedColours, "different colours"), (IgnoresSize, "the VM got"), (Leans, "stride")]);
}

#[test]
fn focus_state() {
    red(focus, &[(FocusSilent, "stayed 0")]);
}

#[test]
fn handovers() {
    red(playing, &[(NoBlack, "last picture"), (ManyBlack, "5 black"), (GoesOn, "more pictures"), (AlwaysOpen, "without the handle"), (NotRunning, "already open"),
                   (StreamEnds, "ended by itself"), (KeepsLent, "still lends"), (HalfRate, "frames a second"), (Leans, "stride")]);
    assert!(matches!(run_in(World::new(QuickStart), playing), Outcome::Pass { .. }));
}

#[test]
fn handles() {
    let h: Run = |c, r| handle(c, r);
    red(h, &[(NoCameras, "offered with nothing behind them")]);
    assert!(matches!(run_in(World::new(NoCameras), first), Outcome::NotHere { .. }));
    let hidden = |fault: Fault| {
        let mut w = World::new(fault);
        w.handle["present"] = json!(false);
        run_in(w, h)
    };
    assert!(matches!(hidden(NoCameras), Outcome::NotHere { .. }));
    // cameras that were found after the handle was published
    assert!(matches!(hidden(Healthy), Outcome::Fail { .. }));
    let k: Run = |c, r| caps(c, r);
    assert!(matches!(run_in(World::new(Healthy), k), Outcome::Pass { .. }));
    let mut w = World::new(Healthy);
    w.handle["caps"] = Value::Null;
    assert!(matches!(run_in(w, k), Outcome::Fail { .. }));
}
