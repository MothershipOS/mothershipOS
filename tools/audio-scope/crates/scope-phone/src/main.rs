//! `scope-phone run FILE ADDRESS`: waits for the PC, then reads what the file names and streams it, until the PC is gone.
//! Without a PC nothing is read and nothing runs. FILE can be `auto`, what can be found here, or `simulated`.
//! `scope-phone describe NAME` prints what can be found here as such a file, `scope-phone check FILE` checks one.
//!
//! It listens on this machine or the phone's USB link only, and does only what [`command`] lists. It has no switch for the
//! speaker protection and never goes above a volume of 1; the amplifiers' own gains are only shown.

mod amplifiers;
mod config;
mod describe;
mod mixer;
mod out;
mod sim;
mod sound;
mod state;

use std::io::Write;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use config::{Config, Kind};
use out::{Out, now};

fn ours(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_loopback() || v.octets()[..3] == [10, 42, 0],
        IpAddr::V6(v) => v.is_loopback(),
    }
}

/// The connection there is, for the end of the program.
static NOW: Mutex<Option<TcpStream>> = Mutex::new(None);
static BUSY: AtomicU32 = AtomicU32::new(0);

/// On SIGTERM: first ends everything that was started, then the program.
fn end_well() {
    // SAFETY: plain sets of signals, blocked before any other thread starts
    let set = unsafe {
        let mut set = std::mem::zeroed::<libc::sigset_t>();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::spawn(move || {
        let mut s = 0;
        // SAFETY: a valid set, and a place for the answer
        unsafe { libc::sigwait(&set, &mut s) };
        if let Some(c) = NOW.lock().expect("ok").take() {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
        for _ in 0..200 {
            if BUSY.load(Relaxed) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::process::exit(0);
    });
}

fn main() -> Result<()> {
    end_well();
    let a: Vec<String> = std::env::args().skip(1).collect();
    let load = |file: &str| -> Result<Config> {
        let mut c = Config::read(&std::fs::read_to_string(file).with_context(|| file.to_string())?).with_context(|| file.to_string())?;
        let beside = std::path::Path::new(file).with_file_name("clip.wav");
        if c.clip.is_none() && beside.is_file() {
            c.clip = Some(beside.display().to_string());
        }
        Ok(c)
    };
    let (config, at) = match a.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["check", file] => return load(file).map(|c| println!("{}: {file} is fine", c.name)),
        ["describe", name] => {
            println!("{}", describe::text(&describe::describe(name)));
            return Ok(());
        }
        ["run", file, at] => (file, at),
        _ => bail!("scope-phone run FILE|auto|simulated ADDRESS | describe NAME | check FILE"),
    };
    let c = match config {
        "auto" => Config::read(&describe::describe(&describe::name()).to_string())?,
        "simulated" => Config::read(include_str!("../../../phones/simulated.json"))?,
        file => load(file)?,
    };
    let at: SocketAddr = at.parse().context("the address")?;
    ensure!(ours(at.ip()), "{at}: only this computer or the USB link");
    let l = TcpListener::bind(at).with_context(|| at.to_string())?;
    println!("listening on {}", l.local_addr()?);
    let c = Arc::new(c);
    let mut before: Option<(TcpStream, std::thread::JoinHandle<()>)> = None;
    for s in l.incoming().flatten() {
        if !s.peer_addr().is_ok_and(|a| ours(a.ip())) {
            continue;
        }
        // one PC at a time; the newest counts
        if let Some((s, t)) = before.take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
            let _ = t.join();
        }
        let (c, own) = (c.clone(), s.try_clone()?);
        *NOW.lock().expect("ok") = s.try_clone().ok();
        BUSY.fetch_add(1, Relaxed);
        before = Some((own, std::thread::spawn(move || {
            if let Err(e) = connection(&c, s) {
                eprintln!("{e:#}");
            }
            BUSY.fetch_sub(1, Relaxed);
        })));
    }
    Ok(())
}

/// Without the PC for so long, everything ends.
const ALONE: Duration = Duration::from_millis(1500);

struct Phone {
    c: Arc<Config>,
    out: Arc<Out>,
    mics: Arc<AtomicBool>,
    /// reads of the amplifiers per 1000 s
    hz: AtomicU32,
    /// ends the test sound that plays
    playing: Mutex<Option<Arc<AtomicBool>>>,
    sim: Option<Arc<sim::Sim>>,
}

/// The hello's list, and where the amplifiers' values start in it.
fn signals(c: &Config) -> (Vec<Value>, usize) {
    let mut v: Vec<Value> = c.pcms.iter().map(|p| json!({"name": format!("{} waiting in the buffer", p.name), "of": p.of, "unit": "ms", "series": ["waiting"], "group": "streams"})).collect();
    let n = v.len();
    v.extend(c.amplifiers.iter().flat_map(amplifiers::signals));
    (v, n)
}

fn hello(c: &Config) -> Vec<u8> {
    let real = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as i64;
    let sources: Vec<Value> = c.sources.iter().map(|s| json!({
        "id": s.id, "name": s.name, "kind": if s.kind == Kind::Mic { "mic" } else { "output" }, "node": s.node, "channels": s.channels, "rate": s.rate, "block": s.block, "marks": s.marks
    })).collect();
    let controls: Vec<Value> = c.controls.iter().map(|k| json!({"key": format!("gain:{}:{}", k.of, k.label), "name": k.name, "label": k.label, "of": k.of, "unit": k.unit, "range": k.range, "choices": k.choices, "marks": k.marks})).collect();
    let hz = c.amplifiers.as_ref().map(|a| json!({"hz": a.hz, "most": a.hz_max}));
    wire::json(wire::HELLO, now(), &json!({
        "version": wire::VERSION, "phone": c.name, "reference": c.reference, "simulated": c.simulated, "real_ns": real, "sources": sources, "controls": controls, "signals": signals(c).0, "amplifiers": hz, "clip": c.clip.is_some()
    }))
}

fn connection(c: &Arc<Config>, s: TcpStream) -> Result<()> {
    s.set_nodelay(true)?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    // the PC asks for the time twice a second: when that stays away, it is gone, and our sound ends
    s.set_read_timeout(Some(ALONE))?;
    let out = Arc::new(Out::default());
    out.put(hello(c));
    let p = Arc::new(Phone {
        c: c.clone(),
        out: out.clone(),
        mics: Arc::default(),
        hz: AtomicU32::new(c.amplifiers.as_ref().map_or(1000, |a| (a.hz * 1000.0) as u32)),
        playing: Mutex::default(),
        sim: c.simulated.then(|| Arc::new(sim::Sim::new(c))),
    });
    let mut all = vec![];
    let mut go = |f: Box<dyn FnOnce(&Phone) + Send>| {
        let p = p.clone();
        all.push(std::thread::spawn(move || f(&p)));
    };
    let mut w = s.try_clone()?;
    go(Box::new(move |p| {
        while let Some(b) = p.out.take() {
            if w.write_all(&b).is_err() {
                break;
            }
        }
        p.out.end();
        let _ = w.shutdown(std::net::Shutdown::Both);
    }));
    let first = signals(c).1;
    if let Some(sim) = p.sim.clone() {
        go(Box::new(move |p| sim.run(&p.c, &p.out, &p.mics)));
    } else {
        for i in 0..c.sources.len() {
            go(Box::new(move |p| sound::listen(&p.c, i, &p.out, &p.mics)));
        }
        go(Box::new(|p| state::pcms(&p.c, 0, &p.out)));
        go(Box::new(|p| state::kernel(&p.c, &p.out)));
        go(Box::new(|p| state::graph(&p.c, &p.out)));
        go(Box::new(|p| mixer::watch(&p.c, &p.out)));
    }
    if c.amplifiers.is_some() {
        go(Box::new(move |p| {
            let a = p.c.amplifiers.as_ref().expect("checked");
            amplifiers::watch(a, first, &p.hz, &p.out, &|| if let Some(s) = &p.sim { Ok(s.amplifier()) } else { amplifiers::file(&a.path) });
        }));
    }
    go(Box::new(|p| {
        while p.out.sleep(Duration::from_secs(1)) {
            // SAFETY: plain numbers, and a valid place for the answer
            let u = unsafe {
                let mut u = std::mem::zeroed::<libc::rusage>();
                libc::getrusage(libc::RUSAGE_SELF, &mut u);
                u
            };
            let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
            p.out.json(wire::STATS, &json!({"dropped": p.out.dropped.load(Relaxed), "bytes": p.out.sent.load(Relaxed), "cpu_s": s(u.ru_utime) + s(u.ru_stime), "amplifier_hz": f64::from(p.hz.load(Relaxed)) / 1000.0, "mics": p.mics.load(Relaxed)}));
        }
    }));

    let mut r = s;
    while let Ok((h, b)) = wire::read(&mut r) {
        match h.kind {
            wire::PING => out.put(wire::frame(wire::PONG, 0, now(), &b)),
            wire::COMMAND => {
                if let Err(e) = serde_json::from_slice(&b).context("no JSON").and_then(|v| command(&p, &v)) {
                    out.event("command", "error", &format!("{e:#}"));
                }
            }
            _ => (),
        }
    }
    p.quiet();
    out.end();
    all.into_iter().for_each(|t| drop(t.join()));
    Ok(())
}

impl Phone {
    /// Ends our own sound.
    fn quiet(&self) {
        if let Some(s) = self.playing.lock().expect("ok").take() {
            s.store(true, Relaxed);
        }
        if let Some(s) = &self.sim {
            s.stop();
        }
    }

    fn output(&self, v: &Value) -> Result<usize> {
        let id = v["source"].as_str().context("which output?")?;
        let i = self.c.sources.iter().position(|s| s.id == id).with_context(|| format!("no source {id:?}"))?;
        ensure!(self.c.sources[i].kind == Kind::Output, "{} isn't an output", self.c.sources[i].name);
        Ok(i)
    }

    /// `wpctl` wants a number for the node.
    fn wpctl(&self, i: usize, what: &str, value: &str) -> Result<()> {
        let node = &self.c.sources[i].node;
        let id = state::id(node).with_context(|| format!("{node} isn't there"))?;
        let ok = sound::command(&self.c, "wpctl").args([what, &id.to_string(), value]).status().context("wpctl")?.success();
        ensure!(ok, "wpctl {what} {node} failed");
        Ok(())
    }

    fn mute(&self, on: bool) -> Result<()> {
        let mut result = Ok(());
        for i in (0..self.c.sources.len()).filter(|i| self.c.sources[*i].kind == Kind::Output) {
            if let Some(s) = &self.sim {
                s.volume.lock().expect("ok")[i].1 = on;
            } else if let Err(e) = self.wpctl(i, "set-mute", if on { "1" } else { "0" }) {
                result = Err(e);
            }
        }
        if let Some(s) = &self.sim {
            s.graph(&self.c, &self.out);
        }
        result
    }
}

/// Everything the PC can have done here.
fn command(p: &Arc<Phone>, v: &Value) -> Result<()> {
    let n = |k: &str, or: f64| v[k].as_f64().unwrap_or(or);
    match v["do"].as_str().context("do what?")? {
        // the outputs stay muted until "unmute"
        "stop" => {
            p.quiet();
            p.mute(true)?;
            p.out.event("command", "warning", "everything silenced");
        }
        "quiet" => p.quiet(),
        "unmute" => {
            p.mute(false)?;
            p.out.event("command", "info", "outputs on again");
        }
        "mics" => {
            let on = v["on"].as_bool().context("on or off?")?;
            p.mics.store(on, Relaxed);
            p.out.event("command", "info", if on { "microphones on" } else { "microphones off" });
        }
        "volume" => {
            let i = p.output(v)?;
            let to = v["value"].as_f64().filter(|x| (0.0..=1.0).contains(x)).context("a volume from 0 to 1")?;
            if let Some(s) = &p.sim {
                s.volume.lock().expect("ok")[i].0 = to as f32;
                s.graph(&p.c, &p.out);
            } else {
                // wpctl's number is the cube root of the amplitude
                p.wpctl(i, "set-volume", &format!("{:.4}", to.cbrt()))?;
            }
        }
        // only one of the choices the phone's file gives; the test sound ends first
        "choose" => {
            let name = v["control"].as_str().context("which control?")?;
            let k = p.c.controls.iter().find(|k| k.name == name && !k.choices.is_empty()).with_context(|| format!("{name:?} has no choices"))?;
            let i = v["value"].as_u64().filter(|i| (*i as usize) < k.choices.len()).context("which choice?")?;
            ensure!(p.sim.is_none(), "not on a simulated phone");
            p.quiet();
            let ok = std::process::Command::new("amixer").args(["-q", "-c", &p.c.card.to_string(), "cset", &format!("name={name}"), &i.to_string()]).status().context("amixer")?.success();
            ensure!(ok, "{name} can't be set");
            p.out.event("command", "info", &format!("{}: {}", k.label, k.choices[i as usize]));
        }
        "amplifier_hz" => {
            let a = p.c.amplifiers.as_ref().context("no amplifiers to read here")?;
            let hz = v["value"].as_f64().filter(|x| *x >= 0.2 && *x <= a.hz_max).with_context(|| format!("0.2 to {} times a second", a.hz_max))?;
            p.hz.store((hz * 1000.0) as u32, Relaxed);
        }
        "play" => {
            let i = p.output(v)?;
            let what = v["sound"].as_str().context("which sound?")?.to_string();
            let db = n("db", -45.0);
            let sound = sound::make(&what, n("hz", 1000.0), n("seconds", 3.0), db, p.c.clip.as_deref())?;
            p.quiet();
            let stop = Arc::new(AtomicBool::new(false));
            *p.playing.lock().expect("ok") = Some(stop.clone());
            p.out.event("test", "info", &format!("{what} at {db} dB on {}", p.c.sources[i].name));
            if let Some(s) = &p.sim {
                s.play(i, sound);
                return Ok(());
            }
            let p = p.clone();
            std::thread::spawn(move || match sound::play(&p.c, &p.c.sources[i], &sound, &stop) {
                Ok(()) => p.out.event("test", "info", "test sound over"),
                Err(e) => p.out.event("test", "error", &format!("{e:#}")),
            });
        }
        w => bail!("no command {w:?}"),
    }
    Ok(())
}
